//! Shared HDR lightmap plumbing used by every bake path and every loader.
//!
//! Lightmap values are *outgoing radiance in lightmap units* — linear RGB
//! where `1.0` means "this surface shows its full base colour". Since v16 a
//! bake is three maps per surface, which the toon shaders combine with the
//! time of day at runtime ([`super::baked`] has the layout and the equation,
//! `docs/archive/SUN_ARC_PLAN.md` the design): the placed lights' direct light, the
//! **sun map** (when each texel is lit along the day's arc) and the indirect
//! terms split by what lit them. This module holds what every map shares: the
//! lighting model ([`BakeLighting`]), the `f32` texel buffer the bakers work
//! in ([`LightmapBuffer`]), paths, storage and loading. Texels are HDR (f16)
//! so overlapping lights can exceed 1.0 without clipping on disk; the shader
//! clamps when it bands.
//!
//! On disk: one OpenEXR per surface, one named f16 RGBA layer per map layer,
//! ZIP16. [`LIGHTMAP_FORMAT_VERSION`] is part of
//! the file name, so a bake from an older lighting model is never loaded by
//! mistake — the surface just looks unbaked and [`warn_stale_lightmaps`]
//! says why.

use bevy::{
    asset::RenderAssetUsages,
    image::ImageSampler,
    prelude::*,
    render::render_resource::{Extent3d, TextureDimension, TextureFormat},
};
use half::f16;
use rayon::prelude::*;
use std::path::{Path, PathBuf};

use super::BakeConfig;
pub use super::baked::{BakedLightmap, LightmapHandles, LightmapImages};
use crate::game::world::objects::{CHUNK_WORLD_SIZE, PlacedKind};
use crate::game::world::terrain::storage::EnvironmentData;

/// Bump whenever the *meaning* of a lightmap texel changes (new light types
/// folded in, different units, …). Old files are then ignored, not misread.
///
/// - v1: 8-bit single-channel PNG, sun occlusion only (never had a version).
/// - v2: f16 RGB EXR radiance: sun + ambient×AO (+ terrain bounce).
/// - v3: terrain texels placed on the true chunk footprint
///   (`CHUNK_WORLD_SIZE`); object lightmaps are per sub-mesh.
/// - v4: per-triangle atlas UVs replace the overlapping triplanar
///   projection, so object lightmap texels mean something different.
/// - v5: placed point and spot lights are baked in too.
/// - v6: object texels are positioned with each sub-mesh's own transform
///   (v5 used the placed root's, so scaled/offset glTF nodes baked wrong).
/// - v7: ambient occlusion is distance-weighted (an occluder at distance `t`
///   counts `1 - t / ao_radius`, not 1), so the ambient term means
///   something different under anything large.
/// - v8: object texels receive indirect terrain bounce, as terrain texels
///   always have (v7 objects had none, so they sat darker than the ground
///   they stood on).
/// - v9: AO rotates its hemisphere sample set per texel, as the bounce
///   already did. The fixed set was a quadrature whose error is a smooth
///   function of position, so the blur could not remove it — it biased the
///   ambient term by up to 8% of its range in a pattern that follows the
///   sample directions, not the geometry.
/// - v10: scenery re-emits indirect bounce, where only terrain did. An
///   enclosed interior previously received no indirect light at all — every
///   bounce ray from inside a building hit the building and the path ended
///   there — and probe gathering returned a flat constant for any scenery
///   hit, which left objects lit from an indoor probe completely unshaded.
/// - v11: placed lights re-emit too, so a lamp lights the room off the
///   surfaces it falls on and not only the ones it shines on. Indirect
///   light became a colour rather than a scalar times `sun_rgb`, since a
///   lamp's colour is its own. Object atlases also gained a shaded margin
///   around each triangle, so the blur is no longer one-sided at triangle
///   edges (it was biasing them by ~5% of the lighting range, in opposite
///   directions across a shared edge).
/// - v12: two fixes that both move radiance around in shade.
///   * Re-emission includes the **sky**, through the single shared
///     [`BakeLighting::reemitted`]. The probe gather already did and the
///     lightmap bounce did not, so a sunlit-but-shaded wall lit a passing
///     character and not the ground it stood on, and static scenery read
///     consistently darker in shade than the dynamic objects on top of it.
///   * The object bake marches the heightmap from an origin lifted 0.5 up,
///     as the terrain and probe bakes already did. Object texels sitting at
///     ground level — a building floor, a prop on a slope — were having the
///     sun and every local light killed on the DDA's first step.
/// - v13: a terrain hit re-emits the painted ground's colour (the bounce
///   albedo follows the paint map).
/// - v14: the direct sun moves out of RGB into **alpha** as the bare term
///   `ndotl × visibility`; RGB keeps indirect + ambient×AO + placed lights.
///   The shader multiplies by the scene's `sun_rgb`, so the sun's colour and
///   intensity are runtime settings for lightmapped geometry.
/// - v15: alpha is the bare sun **visibility**; `ndotl` moved to the shader,
///   evaluated against the time of day's sun, so form shading turns with the
///   sun (sun arc phase 0).
/// - v16: the sun-arc bake (phases 1–4). Three maps in one multi-layer EXR —
///   placed lights' direct light; the sun map of lit intervals along the
///   day; indirect split into lights / sky / sun-at-three-key-times bounce
///   plus AO — see [`super::baked`].
pub const LIGHTMAP_FORMAT_VERSION: u32 = 16;

pub(crate) fn lightmap_file_name(stem: &str) -> String {
    format!("{stem}_lightmap.v{LIGHTMAP_FORMAT_VERSION}.exr")
}

/// Path of a terrain chunk's lightmap inside a world directory.
pub fn terrain_lightmap_path(world_path: &Path, cx: i32, cy: i32) -> PathBuf {
    world_path
        .join("chunks")
        .join(lightmap_file_name(&format!("chunk_{cx}_{cy}")))
}

/// OPFS key of a terrain chunk's lightmap.
///
/// OPFS has no notion of a world *directory* on disk, so the wasm side
/// addresses everything by `world_id` under a `worlds/` prefix — exactly the
/// key layout `terrain/save.rs` and `streaming.rs` already use for `.terrain`
/// and `.objects`. Defined on every platform so the native test suite can
/// hold it to the same file name as [`terrain_lightmap_path`].
///
/// Only wasm calls this outside tests — the same shape as `storage/native.rs`,
/// where one half of a platform abstraction looks dead on the other platform.
#[allow(dead_code)]
pub fn terrain_lightmap_key(world_id: &str, cx: i32, cy: i32) -> String {
    format!(
        "worlds/{world_id}/chunks/{}",
        lightmap_file_name(&format!("chunk_{cx}_{cy}"))
    )
}

/// Where a lightmap is *stored*, in whichever namespace this platform's
/// storage backend speaks: a filesystem path natively, an OPFS key on wasm.
#[cfg(not(target_arch = "wasm32"))]
pub type LightmapLocation = PathBuf;
#[cfg(target_arch = "wasm32")]
pub type LightmapLocation = String;

/// What a loader needs in order to produce an `Image`.
///
/// Natively this is the file's location, read on the spot inside whatever
/// task is doing the loading. On wasm it is the bytes *already* fetched: OPFS
/// reads are async and `!Send`, so the fetch has to have happened earlier,
/// off in a `spawn_local` future, and all that reaches the decoder is a
/// buffer.
#[cfg(not(target_arch = "wasm32"))]
pub type LightmapSource = PathBuf;
#[cfg(target_arch = "wasm32")]
pub type LightmapSource = Vec<u8>;

/// Storage location of a terrain chunk's lightmap, so call sites don't need
/// their own `#[cfg]` to pick between a path and an OPFS key.
pub fn terrain_lightmap_location(
    world: &crate::game::world::terrain::storage::TerrainWorld,
    cx: i32,
    cy: i32,
) -> LightmapLocation {
    #[cfg(not(target_arch = "wasm32"))]
    {
        terrain_lightmap_path(&world.world_path, cx, cy)
    }
    #[cfg(target_arch = "wasm32")]
    {
        terrain_lightmap_key(&world.metadata.world_id, cx, cy)
    }
}

// ============================================================================
// Lighting model
// ============================================================================

/// One placed point or spot light, flattened for baking.
///
/// `#[repr(C)]` and POD because the GPU terrain bake uploads these verbatim —
/// the layout must match `BakedLight` in `lightmap_bake.wgsl`. 16 floats keeps
/// every field `vec4`-aligned.
#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct BakedLight {
    pub position: [f32; 3],
    /// `1 / range²`, precomputed for the falloff.
    pub inv_range_sq: f32,
    /// Colour × intensity, in lightmap units.
    pub color: [f32; 3],
    pub range: f32,
    /// Spot axis (unit). Unused by point lights.
    pub direction: [f32; 3],
    /// Cone terms, precomputed so the cone test is branchless:
    /// `spot = clamp(cos_angle * spot_scale + spot_offset, 0, 1)`.
    /// A point light stores `scale = 0, offset = 1`, i.e. "always lit".
    pub spot_scale: f32,
    pub spot_offset: f32,
    /// Exponent on the range window: `atten = (1 − d²/r²)^falloff`.
    pub falloff: f32,
    pub _pad: [f32; 2],
}

impl BakedLight {
    pub fn point(position: Vec3, color: Vec3, intensity: f32, range: f32) -> Self {
        Self {
            position: position.into(),
            inv_range_sq: 1.0 / range.max(1e-4).powi(2),
            color: (color * intensity).into(),
            range: range.max(1e-4),
            direction: [0.0, -1.0, 0.0],
            spot_scale: 0.0,
            spot_offset: 1.0,
            falloff: PlacedKind::DEFAULT_FALLOFF,
            _pad: [0.0; 2],
        }
    }

    /// The falloff exponent — see `PlacedKind::PointLight::falloff`.
    pub fn with_falloff(mut self, falloff: f32) -> Self {
        self.falloff = falloff.max(0.05);
        self
    }

    pub fn spot(
        position: Vec3,
        direction: Vec3,
        color: Vec3,
        intensity: f32,
        range: f32,
        inner_angle: f32,
        outer_angle: f32,
    ) -> Self {
        let cos_outer = outer_angle.cos();
        // Guard the degenerate inner == outer cone, which would divide by zero.
        let scale = 1.0 / (inner_angle.cos() - cos_outer).max(1e-4);
        Self {
            direction: direction.normalize_or_zero().into(),
            spot_scale: scale,
            spot_offset: -cos_outer * scale,
            ..Self::point(position, color, intensity, range)
        }
    }

    /// Build from a placed entity, or `None` if it isn't a light.
    pub fn from_placed(kind: &PlacedKind, transform: &GlobalTransform) -> Option<Self> {
        match kind {
            PlacedKind::PointLight {
                color,
                intensity,
                range,
                falloff,
                ..
            } => Some(
                Self::point(
                    transform.translation(),
                    Vec3::from(*color),
                    *intensity,
                    *range,
                )
                .with_falloff(*falloff),
            ),
            PlacedKind::SpotLight {
                color,
                intensity,
                range,
                falloff,
                inner_angle,
                outer_angle,
                ..
            } => Some(
                Self::spot(
                    transform.translation(),
                    transform.forward().as_vec3(),
                    Vec3::from(*color),
                    *intensity,
                    *range,
                    *inner_angle,
                    *outer_angle,
                )
                .with_falloff(*falloff),
            ),
            _ => None,
        }
    }

    /// Radiance this light delivers to a surface *before* shadowing, with the
    /// direction and distance a shadow ray would need.
    ///
    /// `None` when the surface is out of range, facing away, or outside the
    /// cone — which lets the caller skip casting a ray that cannot matter.
    #[inline]
    pub fn sample(&self, world_pos: Vec3, normal: Vec3) -> Option<(Vec3, Vec3, f32)> {
        let to_light = Vec3::from(self.position) - world_pos;
        let dist_sq = to_light.length_squared();
        if dist_sq >= self.range * self.range || dist_sq < 1e-8 {
            return None;
        }
        let dist = dist_sq.sqrt();
        let dir = to_light / dist;

        let ndotl = normal.dot(dir);
        if ndotl <= 0.0 {
            return None;
        }

        // Smooth range window in [0, 1] rather than physical inverse-square,
        // matching the bounded, art-directable look the toon shading wants;
        // `falloff` shapes it (2 is the original squared curve).
        let window = (1.0 - dist_sq * self.inv_range_sq).max(0.0);
        let attenuation = window.powf(self.falloff);

        let cos_angle = (-dir).dot(Vec3::from(self.direction));
        let spot = (cos_angle * self.spot_scale + self.spot_offset).clamp(0.0, 1.0);

        let radiance = Vec3::from(self.color) * (ndotl * attenuation * spot);
        if radiance.max_element() <= 0.0 {
            return None;
        }
        Some((radiance, dir, dist))
    }
}

/// Re-emitted (or gathered) radiance split by source: placed lights
/// (constant), the sky (scales with `sky_light(t)`) and the sun at each of
/// `K` directions (scales with `daylight(t)`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reemission<const K: usize> {
    pub lights: Vec3,
    pub sky: Vec3,
    pub sun: [Vec3; K],
}

impl<const K: usize> Default for Reemission<K> {
    fn default() -> Self {
        Self {
            lights: Vec3::ZERO,
            sky: Vec3::ZERO,
            sun: [Vec3::ZERO; K],
        }
    }
}

impl<const K: usize> Reemission<K> {
    #[cfg(test)]
    pub fn total(&self) -> Vec3 {
        self.lights + self.sky + self.sun.iter().copied().sum::<Vec3>()
    }

    /// Every source scaled by `k` (a path's throughput).
    pub fn scaled(self, k: Vec3) -> Self {
        Self {
            lights: self.lights * k,
            sky: self.sky * k,
            sun: self.sun.map(|s| s * k),
        }
    }

    pub fn add(&mut self, o: Self) {
        self.lights += o.lights;
        self.sky += o.sky;
        for (a, b) in self.sun.iter_mut().zip(o.sun) {
            *a += b;
        }
    }
}

/// Everything the bakers need to know about the lights, resolved once per
/// bake so the CPU terrain, CPU object, and GPU terrain paths all shade with
/// identical numbers.
#[derive(Clone, Debug)]
pub struct BakeLighting {
    /// Unit vector pointing from a surface *toward* the sun.
    pub sun_dir: Vec3,
    /// Sun colour × intensity, in lightmap units.
    pub sun_rgb: Vec3,
    /// Ambient colour × intensity, in lightmap units.
    pub ambient_rgb: Vec3,
    /// Every placed point/spot light in the world — including ones outside
    /// the bake region, since a light just outside it still shines in.
    pub lights: Vec<BakedLight>,
    /// The sun's path through the day (`docs/archive/SUN_ARC_PLAN.md`). `sun_dir` is
    /// its noon; the sun map is swept along it and the sun's bounce is
    /// evaluated at its `BOUNCE_KEY_TIMES`.
    pub arc: engine_api::SunArc,
}

impl BakeLighting {
    pub fn new(env: &EnvironmentData, sun_dir: Vec3, lights: Vec<BakedLight>) -> Self {
        Self {
            sun_dir,
            sun_rgb: env.sun_radiance(),
            ambient_rgb: env.ambient_radiance(),
            lights,
            arc: engine_api::SunArc::from_noon(sun_dir),
        }
    }

    /// Summed contribution of every placed light at a point.
    ///
    /// `visibility(dir_to_light, distance)` casts the shadow ray and returns
    /// 0 (occluded) or 1 (clear); it is only called for lights that actually
    /// reach the surface. Also used at bounce hits, so a lamp lights the
    /// wall it faces *and* the room that wall faces.
    #[inline]
    pub fn local_lights(
        &self,
        world_pos: Vec3,
        normal: Vec3,
        mut visibility: impl FnMut(Vec3, f32) -> f32,
    ) -> Vec3 {
        let mut total = Vec3::ZERO;
        for light in &self.lights {
            if let Some((radiance, dir, dist)) = light.sample(world_pos, normal) {
                total += radiance * visibility(dir, dist);
            }
        }
        total
    }

    /// Radiance a surface sends back when somebody else's ray lands on it:
    /// what it receives, times its albedo — split by source, because each
    /// scales differently with the time of day (`docs/archive/SUN_ARC_PLAN.md` §7).
    ///
    /// **The one definition of re-emission**, shared by the lightmap bounce
    /// (`raycast::compute_indirect_split`), the probe environment gather
    /// (`probes::ProbeContext`) and — by hand — the WGSL
    /// `compute_bounce_split`. They used to differ: the probe path added the
    /// sky here and the lightmap path did not, so a wall lit a passing
    /// character but not the ground it stood on, and a dynamic object was
    /// noticeably brighter in shade than the static scenery around it.
    ///
    /// The sun's share is evaluated for each of `sun_dirs` (the bounce wants
    /// three times of day, a probe one); `sun_visibility(dir)` casts its
    /// shadow ray and is only called for directions the surface faces.
    ///
    /// The sky term is unoccluded, which is a deliberate approximation: the
    /// honest answer needs this surface's own AO, and that is a second
    /// hemisphere of rays at every hit of every bounce ray of every texel.
    /// It makes an enclosed room brighter than it physically should be, in
    /// the same direction and for the same reason the receiving texel's own
    /// `ambient × ao` already does.
    #[inline]
    pub fn reemitted<const K: usize>(
        &self,
        world_pos: Vec3,
        normal: Vec3,
        albedo: Vec3,
        sun_dirs: [Vec3; K],
        mut sun_visibility: impl FnMut(Vec3) -> f32,
        light_visibility: impl FnMut(Vec3, f32) -> f32,
    ) -> Reemission<K> {
        Reemission {
            lights: self.local_lights(world_pos, normal, light_visibility) * albedo,
            sky: self.ambient_rgb * albedo,
            sun: sun_dirs.map(|dir| {
                let ndotl = normal.dot(dir).max(0.0);
                if ndotl <= 0.0 {
                    return Vec3::ZERO;
                }
                self.sun_rgb * (ndotl * sun_visibility(dir)) * albedo
            }),
        }
    }
}

// ============================================================================
// Texel buffer
// ============================================================================

/// One square HDR map layer held as `f32` RGBA while it is being baked,
/// blurred, or dilated — whatever four values the layer stores
/// ([`super::baked`]). Converted to f16 only at the edges (GPU upload, EXR).
pub struct LightmapBuffer {
    pub res: usize,
    /// Row-major, `res × res`.
    pub texels: Vec<Vec4>,
}

/// How [`LightmapBuffer::dilate_with`] combines written neighbours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dilate {
    /// Per-channel maximum: radiance, where a brighter tap is the safe one.
    Max,
    /// The first written neighbour, whole: values that must stay together.
    Copy,
}

/// The texel grid a terrain chunk is baked on: its `res × res` lightmap plus
/// `margin` extra texels on every side.
///
/// Chunks are baked one at a time, and the blur that follows can only see
/// the chunk's own texels. At a chunk edge the kernel window is clamped,
/// which biases the result towards the edge texel by the local gradient
/// times about half the radius — in *opposite* directions on the two sides
/// of a seam. In a shadow penumbra or a light's falloff that was a ~20%
/// brightness step along the seam, which the toon quantiser turned into band
/// edges that visibly jumped wherever a shadow crossed from one chunk into
/// the next (the spawn area sits on the corner of four chunks).
///
/// Baking `margin >= blur_radius` texels past the edge gives the kernel real
/// neighbour data instead; the margin is cropped away before the lightmap is
/// stored. With [`Self::texel_seed`] keyed by *world* texel rather than
/// chunk-local index, two chunks sharing a seam then bake identical texels
/// there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkBakeGrid {
    /// Resolution of the finished lightmap.
    pub res: usize,
    /// Extra texels baked on each side, cropped before storage.
    pub margin: usize,
}

impl ChunkBakeGrid {
    pub fn new(config: &BakeConfig) -> Self {
        Self {
            res: config.terrain_resolution as usize,
            margin: config.blur_radius as usize,
        }
    }

    /// Side length of the grid actually baked.
    pub fn padded(self) -> usize {
        self.res + 2 * self.margin
    }

    /// World XZ of the (possibly fractional) padded texel `(px, py)` of chunk
    /// `(chunk_x, chunk_y)`. Texel `margin` sits on the chunk's origin and
    /// texel `margin + res - 1` on its far edge — the same `res - 1` spacing
    /// the terrain mesh's UV1 uses — so the margin lies in the neighbours.
    ///
    /// Computed from the texel's index in the *world* grid rather than a
    /// chunk origin plus a local offset, so a texel two chunks share
    /// evaluates to bit-identical coordinates in both bakes (a shadow ray is
    /// binary; one ulp can flip it). The GPU shader does the same.
    pub fn world_xz(self, chunk_x: i32, chunk_y: i32, px: f32, py: f32) -> Vec2 {
        let span = (self.res - 1).max(1);
        let global = |chunk: i32, p: f32| (chunk * span as i32) as f32 + p - self.margin as f32;
        Vec2::new(global(chunk_x, px), global(chunk_y, py)) / span as f32 * CHUNK_WORLD_SIZE
    }

    /// Hemisphere-sampling seed for padded texel `(px, py)` of chunk
    /// `(chunk_x, chunk_y)`.
    ///
    /// Derived from the texel's index in the *world* grid, so the texel a
    /// seam's two chunks share — and every overlapping margin texel — draws
    /// the same ray directions from both sides. The GPU shader computes the
    /// same value.
    pub fn texel_seed(self, chunk_x: i32, chunk_y: i32, px: usize, py: usize) -> u32 {
        let span = (self.res - 1) as i32;
        let local = |p: usize| p as i32 - self.margin as i32;
        let gx = chunk_x.wrapping_mul(span).wrapping_add(local(px));
        let gy = chunk_y.wrapping_mul(span).wrapping_add(local(py));
        (gx as u32)
            .wrapping_mul(1_000_003)
            .wrapping_add((gy as u32).wrapping_mul(2_654_435_761))
    }
}

impl LightmapBuffer {
    /// The central `(res - 2·margin)²` texels: the finished chunk lightmap
    /// once the bake margin has served its purpose (see [`ChunkBakeGrid`]).
    pub fn crop(&self, margin: usize) -> Self {
        let n = self.res;
        let inner = n.saturating_sub(2 * margin);
        let texels = (0..inner * inner)
            .map(|i| self.texels[(i / inner + margin) * n + (i % inner + margin)])
            .collect();
        Self { res: inner, texels }
    }

    /// A black buffer of `res × res`.
    ///
    /// Test-only: every bake path now builds its texels in one pass and
    /// constructs the struct directly, so allocating zeroes first would just
    /// be a wasted pass over the atlas.
    #[cfg(test)]
    pub fn new(res: usize) -> Self {
        Self {
            res,
            texels: vec![Vec4::ZERO; res * res],
        }
    }

    /// Rebuild from `Rgba16Float` texel bytes (little-endian, 8 bytes per
    /// texel) — the layout the GPU bake writes and `to_rgba16_bytes` produces.
    #[cfg(test)]
    pub fn from_rgba16_bytes(res: usize, bytes: &[u8]) -> Option<Self> {
        Self::from_rgba16_bytes_len(res * res, bytes).map(|texels| Self { res, texels })
    }

    /// [`Self::from_rgba16_bytes`] for `stride` interleaved layers: texel `i`
    /// of layer `k` is the `(i·stride + k)`-th 8-byte entry — how a GPU pass
    /// that writes several layers per texel lays its output out.
    pub fn from_rgba16_bytes_strided(res: usize, stride: usize, bytes: &[u8]) -> Option<Vec<Self>> {
        let all = Self::from_rgba16_bytes_len(res * res * stride, bytes)?;
        Some(
            (0..stride)
                .map(|k| Self {
                    res,
                    texels: all.iter().skip(k).step_by(stride).copied().collect(),
                })
                .collect(),
        )
    }

    fn from_rgba16_bytes_len(texels: usize, bytes: &[u8]) -> Option<Vec<Vec4>> {
        if bytes.len() != texels * 8 {
            return None;
        }
        Some(
            bytes
                .as_chunks::<8>()
                .0
                .iter()
                .map(|px| {
                    let ch = |i: usize| f16::from_le_bytes([px[i], px[i + 1]]).to_f32();
                    Vec4::new(ch(0), ch(2), ch(4), ch(6))
                })
                .collect(),
        )
    }

    /// `Rgba16Float` texel bytes, all four channels.
    pub fn to_rgba16_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.texels.len() * 8);
        for t in &self.texels {
            for c in t.to_array() {
                out.extend_from_slice(&f16::from_f32(c).to_le_bytes());
            }
        }
        out
    }

    /// GPU image ready to be bound as a material's lightmap.
    ///
    /// Every lightmap in the game — terrain CPU and GPU bakes, object bakes,
    /// and both load-from-EXR paths — is built here, so this is the one place
    /// the sampler has to be right.
    ///
    /// **The sampler is set explicitly and must stay that way.** `Image::new`
    /// leaves it as `ImageSampler::Default`, which resolves to whatever
    /// `ImagePlugin` was configured with, and `lib.rs` sets
    /// `ImagePlugin::default_nearest()` for the game's pixel-art look. A
    /// point-sampled lightmap returns a piecewise-*constant* value, so every
    /// toon band edge snaps to square texel blocks — and nothing downstream
    /// can recover from it: the shader's `fwidth` band antialiasing measures a
    /// rate of change that is zero inside every texel, the bake-side blur just
    /// produces a staircase of flat blocks instead of one hard edge, and extra
    /// resolution only makes the blocks smaller. The gutter-and-dilation
    /// machinery in `uv_unwrap` is likewise written for bilinear taps at
    /// triangle edges and is pointless without them.
    pub fn into_image(self) -> Image {
        let res = self.res as u32;
        let mut image = Image::new(
            Extent3d {
                width: res,
                height: res,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            self.to_rgba16_bytes(),
            TextureFormat::Rgba16Float,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.sampler = ImageSampler::linear();
        image
    }

    /// Separable box blur. Removes per-texel Monte Carlo variance so the toon
    /// band quantiser sees smooth gradients instead of "lines of light".
    /// `radius == 0` returns a copy.
    ///
    /// For a terrain chunk the whole texture is one continuous surface, so
    /// the kernel may run anywhere. Object atlases are not — see
    /// [`Self::blur_cells`].
    pub fn blur(&self, radius: u32) -> Self {
        self.blur_impl(radius, self.res, None)
    }

    /// Box blur confined to `cell` × `cell` blocks, and to texels some
    /// triangle actually covered.
    ///
    /// An object atlas gives every triangle its own cell, so neighbouring
    /// texels in the atlas are usually *not* neighbours on the surface.
    /// [`Self::blur`] would smear one triangle's lighting into an unrelated
    /// one across the cell boundary. Confining the kernel keeps the blur
    /// within a single triangle, where texel adjacency does mean surface
    /// adjacency.
    ///
    /// `written` masks out the gutter: it is still empty at this point
    /// (dilation runs afterwards), and averaging black into a triangle's
    /// edge texels would draw a dark rim around every triangle.
    pub fn blur_cells(&self, radius: u32, cell: usize, written: &[bool]) -> Self {
        debug_assert_eq!(written.len(), self.texels.len());
        self.blur_impl(radius, cell, Some(written))
    }

    fn blur_impl(&self, radius: u32, cell: usize, written: Option<&[bool]>) -> Self {
        let n = self.res;
        if radius == 0 || cell == 0 {
            return Self {
                res: n,
                texels: self.texels.clone(),
            };
        }
        let r = radius as usize;
        let covered = |i: usize| written.is_none_or(|w| w[i]);

        // Window around `i` clamped to both the kernel radius and `i`'s cell.
        let window = |i: usize| {
            let cell_lo = (i / cell) * cell;
            let cell_hi = (cell_lo + cell).min(n);
            (i.saturating_sub(r).max(cell_lo), (i + r + 1).min(cell_hi))
        };

        // Horizontal pass, then vertical. Each accumulates only over covered
        // texels and leaves uncovered ones untouched, so the mask survives
        // both passes. Each output texel is a pure function of the previous
        // buffer, so both passes parallelise the way the bakers do.
        let blur_axis = |src: &[Vec4], horizontal: bool| -> Vec<Vec4> {
            (0..n * n)
                .into_par_iter()
                .map(|idx| {
                    if !covered(idx) {
                        return src[idx];
                    }
                    let (row, col) = (idx / n, idx % n);
                    let (lo, hi) = window(if horizontal { col } else { row });
                    let (mut sum, mut count) = (Vec4::ZERO, 0u32);
                    for k in lo..hi {
                        let j = if horizontal { row * n + k } else { k * n + col };
                        if covered(j) {
                            sum += src[j];
                            count += 1;
                        }
                    }
                    if count > 0 {
                        sum / count as f32
                    } else {
                        src[idx]
                    }
                })
                .collect()
        };

        let temp = blur_axis(&self.texels, true);
        Self {
            res: n,
            texels: blur_axis(&temp, false),
        }
    }

    /// Flood lit values outward into texels no triangle covered, `passes`
    /// texels at a time, so bilinear sampling near a triangle's edge can't
    /// pull in the black of an empty texel.
    ///
    /// Each pass takes the per-channel max of already-written neighbours and
    /// marks what it fills as written, so successive passes keep spreading.
    /// `passes` should cover the UV gutter — see `uv_unwrap::GUTTER_FRAC`.
    #[cfg(test)]
    pub fn dilate(&mut self, written: &mut [bool], passes: u32) {
        self.dilate_with(written, passes, Dilate::Max);
    }

    /// [`Self::dilate`] with a choice of how neighbours combine. The sun map
    /// needs [`Dilate::Copy`]: its channels are interval *times*, and a
    /// per-channel max would pick the latest sunrise and the latest sunset of
    /// different neighbours — a shadow that grows into the gutter.
    pub fn dilate_with(&mut self, written: &mut [bool], passes: u32, mode: Dilate) {
        debug_assert_eq!(written.len(), self.texels.len());
        let n = self.res as i32;

        for _ in 0..passes {
            // Each pass reads the *previous* state only — a texel filled by
            // this pass must not seed it, or the flood would run further in
            // +x/+y than elsewhere. Computing the whole pass into a fresh
            // buffer gives that for free and makes it parallel, where
            // snapshotting via clone cost two full-buffer copies per pass.
            let filled: Vec<Option<Vec4>> = (0..(n * n) as usize)
                .into_par_iter()
                .map(|idx| {
                    if written[idx] {
                        return None;
                    }
                    let (x, y) = ((idx as i32) % n, (idx as i32) / n);
                    let mut best = Vec4::ZERO;
                    let mut any = false;
                    let copy = matches!(mode, Dilate::Copy);
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            let (nx, ny) = (x + dx, y + dy);
                            if nx < 0 || ny < 0 || nx >= n || ny >= n {
                                continue;
                            }
                            let ni = (ny * n + nx) as usize;
                            if written[ni] {
                                if !copy {
                                    best = best.max(self.texels[ni]);
                                } else if !any {
                                    best = self.texels[ni];
                                }
                                any = true;
                            }
                        }
                    }
                    any.then_some(best)
                })
                .collect();

            let mut filled_any = false;
            for (idx, value) in filled.into_iter().enumerate() {
                if let Some(value) = value {
                    self.texels[idx] = value;
                    written[idx] = true;
                    filled_any = true;
                }
            }

            if !filled_any {
                break;
            }
        }
    }
}

// ============================================================================
// Storing
// ============================================================================

/// Persist a finished lightmap to wherever this platform keeps them.
///
/// Native: a synchronous write, safe to call from a task-pool thread (which
/// is where the object bake calls it from, to keep EXR encoding off the main
/// thread).
///
/// Wasm: OPFS is async *and* `!Send`, so this encodes synchronously, hands the
/// bytes to a `spawn_local` future and returns immediately — a write failure
/// is logged from inside the future, not reported back here. That makes it
/// fire-and-forget, the same bargain `terrain/save.rs` already strikes for
/// chunk data. It must therefore be called from the main thread; bevy's wasm
/// task pool runs its futures there too, so a bake task qualifies.
pub fn store_lightmap(
    location: &LightmapLocation,
    baked: &BakedLightmap,
) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = baked.to_exr_bytes()?;

    #[cfg(not(target_arch = "wasm32"))]
    {
        if let Some(dir) = location.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(location, bytes)?;
    }

    #[cfg(target_arch = "wasm32")]
    {
        let key = location.clone();
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = crate::storage::wasm::WasmStorage.save(&key, &bytes).await {
                bevy::log::error!("OPFS lightmap save failed for {key}: {e}");
            }
        });
    }

    Ok(())
}

// ============================================================================
// Loading helpers
// ============================================================================

/// Decode a saved lightmap into GPU-ready images.
///
/// `None` if there is nothing to load; decode failures are logged and also
/// yield `None`, so the surface falls back to the default (unbaked) lightmap
/// rather than failing the whole chunk or object.
///
/// Safe to call off the main thread — the terrain streamer decodes chunk
/// lightmaps inside its compute task on both platforms. See
/// [`LightmapSource`] for why the input is a path natively and bytes on wasm.
pub fn try_load_lightmap(src: &LightmapSource) -> Option<LightmapImages> {
    #[cfg(not(target_arch = "wasm32"))]
    let decoded = {
        if !src.exists() {
            return None;
        }
        load_baked(src)
    };
    #[cfg(target_arch = "wasm32")]
    let decoded = BakedLightmap::from_exr_bytes(src);

    match decoded {
        Ok(baked) => Some(baked.into_images()),
        Err(e) => {
            warn!("Ignoring unreadable lightmap: {e}");
            None
        }
    }
}

/// [`try_load_lightmap`] plus registration in `Assets<Image>`.
pub fn try_load_lightmap_image(
    src: &LightmapSource,
    images: &mut Assets<Image>,
) -> Option<LightmapHandles> {
    try_load_lightmap(src).map(|maps| maps.add(images))
}

/// Read a lightmap file written by [`store_lightmap`]. Native only.
#[cfg(not(target_arch = "wasm32"))]
pub fn load_baked(path: &Path) -> Result<BakedLightmap, Box<dyn std::error::Error>> {
    BakedLightmap::from_exr_bytes(&std::fs::read(path)?)
}

/// True for a file name that is a lightmap from some *older* bake format.
fn is_stale_lightmap_name(name: &str) -> bool {
    let current = |v: u32| format!(".v{v}.");
    if name.contains("_lightmap") {
        !name.contains(&current(LIGHTMAP_FORMAT_VERSION))
    } else if name.contains("_probes") {
        !name.contains(&current(super::probes::PROBE_FORMAT_VERSION))
    } else {
        false
    }
}

fn warn_stale_count(stale: usize, world: &str) {
    if stale > 0 {
        warn!(
            "World '{world}' has {stale} lightmap file(s) from an older bake format; they are \
             ignored. Press Shift+B to re-bake."
        );
    }
}

/// Count lightmaps in a world that don't match the current format version and
/// warn once. Stale bakes are silently skipped by the loaders; this is what
/// tells the user *why* the world looks unbaked.
///
/// On wasm the enumeration is an async OPFS directory walk, so the warning
/// arrives a few frames after the world loads rather than inline.
pub fn warn_stale_lightmaps(world: &crate::game::world::terrain::storage::TerrainWorld) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let world_path = &world.world_path;
        let mut stale = 0usize;
        for dir in ["chunks", "objects"] {
            let Ok(entries) = std::fs::read_dir(world_path.join(dir)) else {
                continue;
            };
            for entry in entries.flatten() {
                if is_stale_lightmap_name(&entry.file_name().to_string_lossy()) {
                    stale += 1;
                }
            }
        }
        warn_stale_count(stale, &world_path.display().to_string());
    }

    #[cfg(target_arch = "wasm32")]
    {
        let world_id = world.metadata.world_id.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let storage = crate::storage::wasm::WasmStorage;
            let mut stale = 0usize;
            for dir in ["chunks", "objects"] {
                let prefix = format!("worlds/{world_id}/{dir}");
                let Ok(keys) = storage.list_keys(&prefix).await else {
                    continue;
                };
                stale += keys
                    .iter()
                    .filter(|k| is_stale_lightmap_name(k.rsplit('/').next().unwrap_or(k)))
                    .count();
            }
            warn_stale_count(stale, &world_id);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(res: usize) -> LightmapBuffer {
        let mut buf = LightmapBuffer::new(res);
        for y in 0..res {
            for x in 0..res {
                // Includes values > 1.0 to prove HDR survives the round trip,
                // and a sun term in alpha that must survive too.
                buf.texels[y * res + x] =
                    Vec4::new(x as f32 * 0.5, y as f32 * 0.25, 1.5, (x + y) as f32 / 16.0);
            }
        }
        buf
    }

    #[test]
    fn rgba16_bytes_round_trip() {
        let buf = gradient(4);
        let bytes = buf.to_rgba16_bytes();
        assert_eq!(bytes.len(), 4 * 4 * 8);
        let back = LightmapBuffer::from_rgba16_bytes(4, &bytes).unwrap();
        for (a, b) in buf.texels.iter().zip(&back.texels) {
            assert!((*a - *b).abs().max_element() < 1e-2, "{a} vs {b}");
        }
        assert!(LightmapBuffer::from_rgba16_bytes(4, &bytes[1..]).is_none());
    }

    #[test]
    fn crop_keeps_the_central_texels_in_order() {
        let padded = gradient(8);
        let inner = padded.crop(2);
        assert_eq!(inner.res, 4);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(
                    inner.texels[y * 4 + x],
                    padded.texels[(y + 2) * 8 + (x + 2)]
                );
            }
        }
        assert_eq!(padded.crop(0).texels, padded.texels);
    }

    /// The margin texels must land exactly on the neighbour chunk's texels,
    /// and the texel on a seam must get the same position and seed from both
    /// chunks — that is what makes the two sides bake identically.
    #[test]
    fn bake_grid_margin_and_seeds_line_up_across_a_seam() {
        let grid = ChunkBakeGrid { res: 16, margin: 3 };
        assert_eq!(grid.padded(), 22);
        assert_eq!(grid.world_xz(0, 0, 3.0, 3.0), Vec2::ZERO);
        assert_eq!(
            grid.world_xz(0, 0, 18.0, 18.0),
            Vec2::splat(CHUNK_WORLD_SIZE)
        );
        // Chunk 0's first real texel is chunk -1's last real texel, and chunk
        // 0's left margin overlaps chunk -1's interior — bit for bit.
        assert_eq!(
            grid.world_xz(0, 0, 3.0, 7.0),
            grid.world_xz(-1, 0, 18.0, 7.0)
        );
        assert_eq!(
            grid.world_xz(0, 0, 1.0, 7.0),
            grid.world_xz(-1, 0, 16.0, 7.0)
        );
        assert_eq!(grid.texel_seed(0, 0, 3, 7), grid.texel_seed(-1, 0, 18, 7));
        assert_eq!(grid.texel_seed(0, 0, 2, 7), grid.texel_seed(-1, 0, 17, 7));
        assert_ne!(grid.texel_seed(0, 0, 3, 7), grid.texel_seed(0, 0, 4, 7));
    }

    /// A whole bake with every layer a gradient (HDR values included).
    fn baked_gradient(res: usize) -> BakedLightmap {
        BakedLightmap {
            radiance: gradient(res),
            sun: vec![gradient(res / 2)],
            indirect: [gradient(res / 4), gradient(res / 4), gradient(res / 4)],
        }
    }

    fn assert_close(a: &LightmapBuffer, b: &LightmapBuffer) {
        assert_eq!(a.res, b.res);
        for (x, y) in a.texels.iter().zip(&b.texels) {
            assert!((*x - *y).abs().max_element() < 1e-2, "{x} vs {y}");
        }
    }

    #[test]
    fn exr_round_trip_preserves_hdr() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("lm.v2.exr");
        let baked = baked_gradient(8);
        store_lightmap(&path, &baked).unwrap();
        let back = load_baked(&path).unwrap();
        assert_close(&baked.radiance, &back.radiance);
        assert_close(&baked.sun[0], &back.sun[0]);
        assert_close(&baked.indirect[1], &back.indirect[1]);
    }

    /// Lightmaps must carry their own sampler rather than inheriting the
    /// app-wide one. `lib.rs` sets `ImagePlugin::default_nearest()`, and a
    /// point-sampled lightmap is piecewise-constant: band edges land on
    /// square texel blocks, and no amount of bake resolution, blur, or
    /// shader-side antialiasing can smooth a signal that does not vary.
    /// This is the regression that made every shadow edge pixelated.
    #[test]
    fn baked_lightmaps_carry_an_explicit_linear_sampler() {
        use bevy::image::{ImageFilterMode, ImageSampler};

        let image = LightmapBuffer::new(4).into_image();
        match &image.sampler {
            ImageSampler::Default => panic!(
                "lightmap inherited the app default sampler — that is \
                 `default_nearest()`, which point-samples it"
            ),
            ImageSampler::Descriptor(d) => {
                assert_eq!(d.mag_filter, ImageFilterMode::Linear, "mag filter");
                assert_eq!(d.min_filter, ImageFilterMode::Linear, "min filter");
            }
        }
    }

    #[test]
    fn blur_zero_is_identity_and_blur_preserves_flat() {
        let buf = gradient(4);
        assert_eq!(buf.blur(0).texels, buf.texels);

        let mut flat = LightmapBuffer::new(5);
        flat.texels.fill(Vec4::splat(0.3));
        for t in flat.blur(2).texels {
            assert!((t - Vec4::splat(0.3)).abs().max_element() < 1e-6);
        }
    }

    /// An object atlas puts unrelated triangles in adjacent cells, so a blur
    /// that crosses a cell boundary smears one triangle's lighting onto
    /// another's. Two 2×2 cells, one fully lit and one fully dark: neither
    /// may move.
    #[test]
    fn blur_cells_does_not_leak_across_cell_boundaries() {
        let mut buf = LightmapBuffer::new(4);
        for row in 0..4 {
            for col in 0..4 {
                // Left half is cell column 0, right half cell column 1.
                buf.texels[row * 4 + col] = if col < 2 {
                    Vec4::splat(1.0)
                } else {
                    Vec4::ZERO
                };
            }
        }
        let written = vec![true; 16];
        let out = buf.blur_cells(2, 2, &written);

        for row in 0..4 {
            for col in 0..4 {
                let expected = if col < 2 { 1.0 } else { 0.0 };
                let got = out.texels[row * 4 + col].x;
                assert!(
                    (got - expected).abs() < 1e-6,
                    "texel ({row},{col}) = {got}, expected {expected} — blur crossed a cell edge"
                );
            }
        }
    }

    /// The gutter is still empty when the blur runs (dilation comes after),
    /// so uncovered texels must neither contribute to nor receive an average
    /// — otherwise every triangle picks up a dark rim.
    #[test]
    fn blur_cells_ignores_uncovered_texels() {
        let mut buf = LightmapBuffer::new(4);
        buf.texels.fill(Vec4::splat(1.0));
        let mut written = vec![true; 16];
        // Mark the last column of each 2-wide cell as gutter, and zero it.
        for row in 0..4 {
            for col in [1usize, 3] {
                written[row * 4 + col] = false;
                buf.texels[row * 4 + col] = Vec4::ZERO;
            }
        }

        let out = buf.blur_cells(2, 2, &written);

        for row in 0..4 {
            for col in 0..4 {
                let i = row * 4 + col;
                if written[i] {
                    assert!(
                        (out.texels[i].x - 1.0).abs() < 1e-6,
                        "covered texel ({row},{col}) was darkened to {} by the empty gutter",
                        out.texels[i].x
                    );
                } else {
                    assert_eq!(
                        out.texels[i],
                        Vec4::ZERO,
                        "uncovered texel ({row},{col}) must be left for dilation"
                    );
                }
            }
        }
    }

    /// With one cell covering the whole atlas and no mask, the cell-confined
    /// blur is the plain blur.
    #[test]
    fn blur_cells_matches_plain_blur_for_a_single_cell() {
        let buf = gradient(8);
        let written = vec![true; 64];
        assert_eq!(buf.blur_cells(2, 8, &written).texels, buf.blur(2).texels);
    }

    #[test]
    fn dilate_fills_only_unwritten_neighbours() {
        let mut buf = LightmapBuffer::new(3);
        let mut written = vec![false; 9];
        buf.texels[4] = Vec4::new(1.0, 0.5, 0.0, 0.25);
        written[4] = true;
        buf.texels[0] = Vec4::splat(9.0); // unwritten garbage that must be overwritten
        buf.dilate(&mut written, 1);
        assert_eq!(buf.texels[4], Vec4::new(1.0, 0.5, 0.0, 0.25));
        for (i, texel) in buf.texels.iter().enumerate() {
            assert_eq!(*texel, Vec4::new(1.0, 0.5, 0.0, 0.25), "texel {i}");
        }
        assert!(written.iter().all(|w| *w));
    }

    /// One pass reaches one texel; more passes keep spreading, which is what
    /// lets a lit triangle fill the whole gutter around its atlas cell.
    #[test]
    fn dilate_spreads_one_texel_per_pass() {
        let lit = Vec4::new(0.0, 2.0, 0.0, 1.0);
        let make = || {
            let mut buf = LightmapBuffer::new(7);
            let mut written = vec![false; 49];
            buf.texels[3 * 7 + 3] = lit;
            written[3 * 7 + 3] = true;
            (buf, written)
        };

        let (mut one, mut w1) = make();
        one.dilate(&mut w1, 1);
        assert_eq!(one.texels[3 * 7 + 4], lit, "adjacent filled");
        assert_eq!(one.texels[3 * 7 + 5], Vec4::ZERO, "two away untouched");

        let (mut three, mut w3) = make();
        three.dilate(&mut w3, 3);
        assert_eq!(three.texels[3 * 7 + 6], lit, "three away filled");

        // Dilation stops early once everything is written.
        let (mut many, mut wm) = make();
        many.dilate(&mut wm, 99);
        assert!(many.texels.iter().all(|t| *t == lit));
    }

    /// The GPU terrain bake uploads `BakedLight` verbatim, so its layout must
    /// match the WGSL `BakedLight` exactly. WGSL aligns `vec3` to 16 bytes,
    /// which is why the padding is three scalars rather than a `vec3`.
    #[test]
    fn baked_light_matches_the_wgsl_layout() {
        use std::mem::{align_of, size_of};
        assert_eq!(size_of::<BakedLight>(), 64);
        assert_eq!(align_of::<BakedLight>(), 4);

        let l = BakedLight::point(Vec3::ZERO, Vec3::ONE, 1.0, 1.0);
        let base = &l as *const _ as usize;
        let offset = |p: *const f32| p as usize - base;
        // Every vec3 member must start on a 16-byte boundary.
        assert_eq!(offset(l.position.as_ptr()), 0);
        assert_eq!(offset(&l.inv_range_sq), 12);
        assert_eq!(offset(l.color.as_ptr()), 16);
        assert_eq!(offset(&l.range), 28);
        assert_eq!(offset(l.direction.as_ptr()), 32);
        assert_eq!(offset(&l.spot_scale), 44);
        assert_eq!(offset(&l.spot_offset), 48);
        assert_eq!(offset(&l.falloff), 52);
    }

    /// `falloff` reshapes the curve between the fixed endpoints: full at the
    /// lamp, nothing at the range. Lower spreads the light out, higher pulls
    /// it in, and 2 is exactly what every light did before it was a knob.
    #[test]
    fn falloff_reshapes_the_curve_without_moving_its_ends() {
        let at = |k: f32, d: f32| {
            BakedLight::point(Vec3::ZERO, Vec3::ONE, 1.0, 10.0)
                .with_falloff(k)
                .sample(Vec3::new(0.0, -d, 0.0), Vec3::Y)
                .map(|(r, _, _)| r.x)
                .unwrap_or(0.0)
        };
        for k in [0.5, 1.0, 2.0, 4.0] {
            assert!((at(k, 0.01) - 1.0).abs() < 1e-3, "k={k} at the lamp");
            assert_eq!(at(k, 10.0), 0.0, "k={k} at the range");
        }
        let mid = 5.0;
        assert!(
            at(0.5, mid) > at(1.0, mid)
                && at(1.0, mid) > at(2.0, mid)
                && at(2.0, mid) > at(4.0, mid)
        );
        let window: f32 = 1.0 - 0.25;
        assert!(
            (at(2.0, mid) - window * window).abs() < 1e-5,
            "2 is the old curve"
        );
    }

    #[test]
    fn point_light_falls_off_to_nothing_at_its_range() {
        let light = BakedLight::point(Vec3::new(0.0, 5.0, 0.0), Vec3::ONE, 2.0, 10.0);
        let up = Vec3::Y;

        // Directly below and close: bright, pointing straight at the light.
        let (near, dir, dist) = light.sample(Vec3::new(0.0, 4.0, 0.0), up).unwrap();
        assert_eq!(dir, Vec3::Y);
        assert!((dist - 1.0).abs() < 1e-5);
        assert!(near.x > 1.0, "{near}");

        // Further away is dimmer.
        let (far, _, _) = light.sample(Vec3::new(0.0, 0.0, 0.0), up).unwrap();
        assert!(far.x < near.x, "{far} should be dimmer than {near}");

        // Beyond the range, and facing away, contribute nothing at all.
        assert!(light.sample(Vec3::new(0.0, -6.0, 0.0), up).is_none());
        assert!(light.sample(Vec3::new(0.0, 4.0, 0.0), -up).is_none());
    }

    #[test]
    fn spot_light_is_bounded_by_its_cone() {
        // Points straight down from 5 units up, 0.4 rad inner / 0.7 outer.
        let light = BakedLight::spot(
            Vec3::new(0.0, 5.0, 0.0),
            Vec3::NEG_Y,
            Vec3::ONE,
            1.0,
            20.0,
            0.4,
            0.7,
        );
        let up = Vec3::Y;
        let on_axis = light.sample(Vec3::ZERO, up).unwrap().0;

        // Just inside the inner cone is at full cone strength; between inner
        // and outer is attenuated; outside the outer cone is dark.
        let inner_edge = Vec3::new(5.0 * 0.35_f32.tan(), 0.0, 0.0);
        let between = Vec3::new(5.0 * 0.55_f32.tan(), 0.0, 0.0);
        let outside = Vec3::new(5.0 * 0.9_f32.tan(), 0.0, 0.0);

        assert!(light.sample(inner_edge, up).unwrap().0.x > 0.0);
        let mid = light.sample(between, up).map(|s| s.0.x).unwrap_or(0.0);
        assert!(mid > 0.0 && mid < on_axis.x, "mid={mid} on_axis={on_axis}");
        assert!(light.sample(outside, up).is_none());
    }

    /// A point light must be lit in every direction — the cone terms are
    /// chosen so the same branchless spot maths yields exactly 1.0.
    #[test]
    fn point_light_has_no_cone() {
        let light = BakedLight::point(Vec3::ZERO, Vec3::ONE, 1.0, 10.0);
        for dir in [Vec3::X, Vec3::NEG_X, Vec3::Y, Vec3::NEG_Y, Vec3::Z] {
            let probe = dir * 2.0;
            let sample = light.sample(probe, -dir).expect("lit from {dir}");
            let expected = (1.0f32 - 4.0 / 100.0).powi(2);
            assert!(
                (sample.0.x - expected).abs() < 1e-5,
                "dir {dir}: {} vs {expected}",
                sample.0.x
            );
        }
    }

    #[test]
    fn local_lights_sums_and_applies_visibility() {
        let lighting = BakeLighting {
            sun_dir: Vec3::Y,
            sun_rgb: Vec3::ZERO,
            ambient_rgb: Vec3::ZERO,
            arc: engine_api::SunArc::from_noon(Vec3::Y),
            lights: vec![
                BakedLight::point(Vec3::new(0.0, 2.0, 0.0), Vec3::X, 1.0, 10.0),
                BakedLight::point(Vec3::new(0.0, 3.0, 0.0), Vec3::Y, 1.0, 10.0),
            ],
        };

        let lit = lighting.local_lights(Vec3::ZERO, Vec3::Y, |_, _| 1.0);
        assert!(lit.x > 0.0 && lit.y > 0.0, "both lights contribute: {lit}");

        // Shadowing every light kills the contribution entirely.
        let shadowed = lighting.local_lights(Vec3::ZERO, Vec3::Y, |_, _| 0.0);
        assert_eq!(shadowed, Vec3::ZERO);

        // The closure only runs for lights that actually reach the surface,
        // so a surface facing away costs no shadow rays.
        let mut calls = 0;
        lighting.local_lights(Vec3::ZERO, Vec3::NEG_Y, |_, _| {
            calls += 1;
            1.0
        });
        assert_eq!(calls, 0);
    }

    #[test]
    fn paths_carry_format_version() {
        let p = terrain_lightmap_path(Path::new("w"), -1, 2);
        assert!(p.ends_with(format!(
            "chunks/chunk_-1_2_lightmap.v{LIGHTMAP_FORMAT_VERSION}.exr"
        )));
        let p = super::super::object_lightmaps::object_lightmap_path(Path::new("w"), 7, 3);
        assert!(p.ends_with(format!(
            "objects/obj_7_3_lightmap.v{LIGHTMAP_FORMAT_VERSION}.exr"
        )));
    }

    /// The native path and the wasm OPFS key must name the *same file*, or a
    /// world baked on one platform reads as unbaked on the other. Only the
    /// directory prefix may differ: a real world directory natively, a
    /// `worlds/{id}` key prefix on OPFS (which has no such directory).
    #[test]
    fn opfs_keys_match_the_native_file_names() {
        use super::super::object_lightmaps::{object_lightmap_key, object_lightmap_path};

        let key = terrain_lightmap_key("my-world", -1, 2);
        let path = terrain_lightmap_path(Path::new("/worlds/my-world"), -1, 2);
        // Only the version is interpolated: the rest of the layout is what
        // this test is for, and spelling it out is the point.
        let v = LIGHTMAP_FORMAT_VERSION;
        assert_eq!(
            key,
            format!("worlds/my-world/chunks/chunk_-1_2_lightmap.v{v}.exr")
        );
        assert_eq!(
            key.rsplit('/').next(),
            path.file_name().and_then(|n| n.to_str())
        );

        let key = object_lightmap_key("my-world", 7, 3);
        let path = object_lightmap_path(Path::new("/worlds/my-world"), 7, 3);
        assert_eq!(
            key,
            format!("worlds/my-world/objects/obj_7_3_lightmap.v{v}.exr")
        );
        assert_eq!(
            key.rsplit('/').next(),
            path.file_name().and_then(|n| n.to_str())
        );
    }

    /// The wasm path never touches the filesystem: it encodes to bytes, ships
    /// them to OPFS, and decodes whatever comes back. That codec has to be
    /// the same one `store_lightmap`/`load_exr` use, so a world stays readable
    /// across platforms.
    #[test]
    fn exr_byte_round_trip_matches_the_file_round_trip() {
        let baked = baked_gradient(8);
        let bytes = baked.to_exr_bytes().unwrap();
        let back = BakedLightmap::from_exr_bytes(&bytes).unwrap();
        assert_close(&baked.radiance, &back.radiance);

        // And the bytes are exactly what the file path writes.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lm.exr");
        store_lightmap(&path, &baked).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    /// A truncated or garbage payload (a half-written OPFS record, say) must
    /// degrade to "unbaked", not panic the chunk task.
    #[test]
    fn corrupt_exr_bytes_are_rejected_not_panicked() {
        assert!(BakedLightmap::from_exr_bytes(b"not an exr at all").is_err());
        let truncated = baked_gradient(8).to_exr_bytes().unwrap();
        assert!(BakedLightmap::from_exr_bytes(&truncated[..truncated.len() / 2]).is_err());
    }
}

#[cfg(test)]
mod diag {
    use super::*;
    use engine_api::toon_curve::{ToonCurve, luminance};

    /// How a whole world's baked lightmaps are distributed across the toon
    /// ramp, for each of several candidate curves.
    ///
    /// This is the measurement behind the defaults in [`ToonCurve`]: the
    /// quantiser is the entire runtime lighting model, so the only question
    /// that matters is whether the radiance a bake actually produces lands
    /// spread across the levels or pinned at one end. Terrain and object
    /// lightmaps are reported separately — they occupy very different ranges,
    /// and a curve that suits one can crush the other.
    ///
    /// `WORLD=worlds/cafe cargo test band_occupancy -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn band_occupancy() {
        let world = std::env::var("WORLD").unwrap_or_else(|_| "worlds/cafe".into());
        let root = std::path::Path::new(&world);
        // `V=` reads an older bake, which is the only way to compare what a
        // change to the lighting model did to the distribution — the new
        // files don't exist until someone re-bakes.
        let version = std::env::var("V")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(LIGHTMAP_FORMAT_VERSION);
        let suffix = format!("_lightmap.v{version}.exr");
        let env = world_env(root);

        let collect = |dir: &str| -> Vec<f32> {
            let mut out = Vec::new();
            let Ok(entries) = std::fs::read_dir(root.join(dir)) else {
                return out;
            };
            for e in entries.flatten() {
                let path = e.path();
                if !path.to_string_lossy().ends_with(&suffix) {
                    continue;
                }
                let Ok(baked) = load_baked(&path) else {
                    continue;
                };
                // Uncovered atlas texels are exactly zero and are never
                // sampled by a fragment; counting them would drown the
                // histogram in black.
                out.extend(
                    resolved_at_noon(&baked, &env)
                        .into_iter()
                        .map(luminance)
                        .filter(|&l| l > 0.0),
                );
            }
            out
        };

        for (label, mut lums) in [
            ("terrain", collect("chunks")),
            ("objects", collect("objects")),
        ] {
            if lums.is_empty() {
                println!("\n== {label}: no v{version} lightmaps under {world}");
                continue;
            }
            lums.sort_by(f32::total_cmp);
            let pct = |p: f32| lums[((lums.len() as f32 - 1.0) * p) as usize];
            println!(
                "\n== {label}: {} texels  p01={:.3} p05={:.3} p25={:.3} p50={:.3} \
                 p75={:.3} p95={:.3} p99={:.3} max={:.3}",
                lums.len(),
                pct(0.01),
                pct(0.05),
                pct(0.25),
                pct(0.50),
                pct(0.75),
                pct(0.95),
                pct(0.99),
                lums[lums.len() - 1],
            );

            let candidates = [
                (
                    "linear (shipped)",
                    ToonCurve {
                        gamma: 1.0,
                        ..default()
                    },
                ),
                (
                    "gamma 1.6",
                    ToonCurve {
                        gamma: 1.6,
                        ..default()
                    },
                ),
                (
                    "gamma 2.0",
                    ToonCurve {
                        gamma: 2.0,
                        ..default()
                    },
                ),
                ("gamma 2.2 (default)", ToonCurve::default()),
                (
                    "gamma 2.2, white 1.3",
                    ToonCurve {
                        gamma: 2.2,
                        white: 1.3,
                        ..default()
                    },
                ),
                (
                    "gamma 2.6",
                    ToonCurve {
                        gamma: 2.6,
                        ..default()
                    },
                ),
            ];
            for (name, curve) in candidates {
                let n = curve.bands as usize;
                let mut hist = vec![0usize; n + 1];
                for &l in &lums {
                    hist[(curve.band(l) * curve.bands).round() as usize] += 1;
                }
                let share: Vec<String> = hist
                    .iter()
                    .map(|&c| format!("{:4.0}%", 100.0 * c as f32 / lums.len() as f32))
                    .collect();
                let thresholds: Vec<String> = (1..=n as u32)
                    .map(|k| format!("{:.3}", curve.threshold(k)))
                    .collect();
                let levels: Vec<String> =
                    curve.levels().iter().map(|l| format!("{l:.3}")).collect();
                println!(
                    "  {name:<22} occupancy [{}]  boundaries [{}]  levels [{}]",
                    share.join(" "),
                    thresholds.join(" "),
                    levels.join(" "),
                );
            }
        }
    }

    /// The environment a world's lightmaps were baked under, from its
    /// `world.meta` (the default one if there is none).
    fn world_env(root: &std::path::Path) -> EnvironmentData {
        use crate::game::world::terrain::storage::parse_world_meta_from_bytes;
        std::fs::read(root.join("world.meta"))
            .ok()
            .and_then(|bytes| parse_world_meta_from_bytes(&bytes).ok())
            .map(|meta| meta.environment)
            .unwrap_or_default()
    }

    /// Every radiance texel of a bake resolved at noon, the smaller maps read
    /// at the nearest texel. The EXR carries no normals, so each surface is
    /// taken to **face the sun**: an upper bound on every sunlit texel,
    /// exact on surfaces square to it.
    fn resolved_at_noon(baked: &BakedLightmap, env: &EnvironmentData) -> Vec<Vec3> {
        use super::super::baked::resolve;
        let (sun_dir, _) = env.sun_at(engine_api::NOON);
        let res = baked.radiance.res;
        let nearest = |buf: &LightmapBuffer, i: usize| {
            let (x, y) = (i % res * buf.res / res, i / res * buf.res / res);
            buf.texels[y * buf.res + x]
        };
        (0..res * res)
            .map(|i| {
                let intervals: Vec<Vec2> = baked
                    .sun
                    .iter()
                    .flat_map(|l| {
                        let t = nearest(l, i);
                        [t.xy(), t.zw()]
                    })
                    .collect();
                let indirect = std::array::from_fn(|k| nearest(&baked.indirect[k], i));
                resolve(
                    baked.radiance.texels[i].truncate(),
                    &intervals,
                    indirect,
                    sun_dir,
                    env,
                    engine_api::NOON,
                )
            })
            .collect()
    }

    /// Dump a baked lightmap as an ASCII luminance map. Diagnostic only:
    /// `LIGHTMAP=path [WORLD=worlds/x] cargo test dump_lightmap -- --ignored --nocapture`
    /// (`WORLD` supplies the sun the texels are resolved under).
    #[test]
    #[ignore]
    fn dump_lightmap() {
        let path = std::env::var("LIGHTMAP").expect("set LIGHTMAP=<path to .exr>");
        let baked = load_baked(std::path::Path::new(&path)).unwrap();
        let res = baked.radiance.res;
        let world = std::env::var("WORLD").unwrap_or_else(|_| "worlds/cafe".into());
        let resolved = resolved_at_noon(&baked, &world_env(std::path::Path::new(&world)));
        let lum = |i: usize| luminance(resolved[i]);

        let covered: Vec<f32> = (0..res * res).map(lum).filter(|&l| l > 0.0).collect();
        let n = covered.len();
        let mean = covered.iter().sum::<f32>() / n.max(1) as f32;
        let mut sorted = covered.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let pct = |p: f32| sorted[((sorted.len() as f32 - 1.0) * p) as usize];
        println!(
            "res={res} covered={n}/{} ({:.0}%) min={:.4} p05={:.4} p50={:.4} p95={:.4} max={:.4} mean={:.4}",
            (res * res),
            100.0 * n as f32 / (res * res) as f32,
            sorted.first().unwrap_or(&0.0),
            pct(0.05),
            pct(0.50),
            pct(0.95),
            sorted.last().unwrap_or(&0.0),
            mean,
        );

        // Which of the 5 toon bands each texel lands in. `toon_band`
        // quantises the *input* luminance, so the boundaries are at
        // 0.2/0.4/0.6/0.8 (the output is then remapped to [0.18, 1]).
        let band = |l: f32| (l.clamp(0.0, 0.999) * 5.0) as usize;
        let mut hist = [0usize; 5];
        for &l in &covered {
            hist[band(l)] += 1;
        }
        println!("toon bands (0=darkest): {hist:?}");

        // Downsample to an ASCII grid; '.' is an uncovered texel.
        // CROP=x,y,w renders that window at 1:1 instead of the whole atlas.
        let crop: Option<(usize, usize, usize)> = std::env::var("CROP").ok().map(|v| {
            let p: Vec<usize> = v.split(',').map(|n| n.parse().unwrap()).collect();
            (p[0], p[1], p[2])
        });
        let (ox, oy, span) = crop.unwrap_or((0, 0, res));
        let cols = 150usize.min(span);
        let step = span.div_ceil(cols);
        let ramp = b" .:-=+*#%@";
        for y in (oy..(oy + span).min(res)).step_by(step) {
            let mut line = String::new();
            for x in (ox..(ox + span).min(res)).step_by(step) {
                let mut sum = 0.0;
                let mut cnt = 0;
                for yy in y..(y + step).min(res) {
                    for xx in x..(x + step).min(res) {
                        let l = lum(yy * res + xx);
                        if l > 0.0 {
                            sum += l;
                            cnt += 1;
                        }
                    }
                }
                if cnt == 0 {
                    line.push(' ');
                } else {
                    let l = (sum / cnt as f32).clamp(0.0, 1.0);
                    if std::env::var("BANDS").is_ok() {
                        line.push(b"01234"[band(l)] as char);
                    } else {
                        line.push(ramp[(l * 9.0) as usize] as char);
                    }
                }
            }
            println!("{line}");
        }
    }
}
