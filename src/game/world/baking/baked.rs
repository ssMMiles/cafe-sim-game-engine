//! What a sun-arc bake produces for one surface (lightmaps v16,
//! `docs/archive/SUN_ARC_PLAN.md` §8): three maps that the toon shaders combine with
//! the time of day at runtime.
//!
//! | map | layers | terrain res | object res | contents |
//! |---|---|---|---|---|
//! | radiance | 1 | full | atlas | rgb: direct light of every placed light (always on) |
//! | sun | 1 / 2 | ½ | atlas | `(on, off)` day-fraction intervals the sun is visible in, two per layer |
//! | indirect | 3 | ¼ | atlas | lights' bounce + AO · sky bounce + key ratio · sun bounce (mean of the key times) + key ratio |
//!
//! Each map is one `Rgba16Float` image (an array image for the layered
//! ones), and all of a surface's maps go in **one EXR**, one named layer per
//! array layer, so loading, streaming and exporting still move one file per
//! lightmap. The runtime equation, mirrored by [`resolve`]:
//!
//! ```text
//! radiance = lights_direct + lights_bounce
//!          + ambient · sky(t) · ao + sky(t) · sky_bounce
//!          + daylight(t) · (Σ_k w_k(t) r_k) · sun_bounce_mean
//!          + sun_rgb(t) · max(n·sun_dir(t), 0) · visible(t)
//! ```
//!
//! The sun bounce is stored as the **mean** of its three key times plus each
//! key's luminance ratio to that mean: the ratios sum to 3 by construction,
//! so two stored numbers recover all three and the colour of the mean stands
//! in for each key's (bounce colour is the albedo of nearby surfaces, which
//! the time of day barely changes).

use std::ops::{Add, Mul};

use bevy::{
    asset::RenderAssetUsages,
    image::ImageSampler,
    prelude::*,
    render::render_resource::{
        Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
    },
};

use super::lightmap::LightmapBuffer;
#[cfg(test)]
use crate::game::world::terrain::storage::EnvironmentData;

/// Sun intervals a terrain texel keeps. The world analysis
/// (`sun_arc_analysis`) measured 2 at 0.03% mean error on terrain.
pub const TERRAIN_SUN_SLOTS: usize = 2;
/// Sun intervals an object texel keeps: objects need more (foliage, window
/// bars, eaves) — 4 slots took 4% of points over 5% error down to 0.1%.
pub const OBJECT_SUN_SLOTS: usize = 4;
/// An unused interval slot. Chosen so bilinear filtering against a lit
/// neighbour's `(on, off)` shrinks that interval towards noon rather than
/// producing a nonsense one, and so the shader's window reads it as never.
pub const EMPTY_INTERVAL: Vec2 = Vec2::splat(0.5);

/// Raw `f32` layers of an [`Indirect`] buffer (before encoding).
pub const RAW_INDIRECT_LAYERS: usize = 4;

// ============================================================================
// Indirect light at one point
// ============================================================================

/// Everything indirect at one surface point, before encoding: the sky's
/// unoccluded fraction and the bounce split by what lit the surface it came
/// off — each scales differently with the time of day.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Indirect {
    /// Distance-weighted sky visibility (`raycast::compute_ao`).
    pub ao: f32,
    /// Bounce of the placed lights (constant over the day).
    pub lights: Vec3,
    /// Bounce of the sky at the authored ambient (scales with `sky(t)`).
    pub sky: Vec3,
    /// Bounce of the sun at each `BOUNCE_KEY_TIMES` direction, at the
    /// authored sun radiance (scales with `daylight(t)`).
    pub sun: [Vec3; 3],
}

impl Add for Indirect {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self {
            ao: self.ao + o.ao,
            lights: self.lights + o.lights,
            sky: self.sky + o.sky,
            sun: [
                self.sun[0] + o.sun[0],
                self.sun[1] + o.sun[1],
                self.sun[2] + o.sun[2],
            ],
        }
    }
}

impl Mul<f32> for Indirect {
    type Output = Self;
    fn mul(self, k: f32) -> Self {
        Self {
            ao: self.ao * k,
            lights: self.lights * k,
            sky: self.sky * k,
            sun: self.sun.map(|s| s * k),
        }
    }
}

fn luminance(c: Vec3) -> f32 {
    engine_api::toon_curve::luminance(c)
}

impl Indirect {
    /// Every bounce term scaled by `k` (`BakeConfig::bounce_strength`); AO
    /// is not a bounce and stays.
    pub fn scale_bounce(self, k: f32) -> Self {
        Self {
            ao: self.ao,
            lights: self.lights * k,
            sky: self.sky * k,
            sun: self.sun.map(|s| s * k),
        }
    }

    /// The 16 floats as four `Vec4`s, the layout blur passes and the GPU
    /// readback work in: `(lights, ao) (sky, s0.r) (s0.gb, s1.rg) (s1.b, s2)`.
    pub fn to_raw(self) -> [Vec4; RAW_INDIRECT_LAYERS] {
        let [s0, s1, s2] = self.sun;
        [
            self.lights.extend(self.ao),
            self.sky.extend(s0.x),
            Vec4::new(s0.y, s0.z, s1.x, s1.y),
            Vec4::new(s1.z, s2.x, s2.y, s2.z),
        ]
    }

    pub fn from_raw(r: [Vec4; RAW_INDIRECT_LAYERS]) -> Self {
        Self {
            ao: r[0].w,
            lights: r[0].truncate(),
            sky: r[1].truncate(),
            sun: [
                Vec3::new(r[1].w, r[2].x, r[2].y),
                Vec3::new(r[2].z, r[2].w, r[3].x),
                r[3].yzw(),
            ],
        }
    }

    /// The three stored layers: `(lights, ao) (sky, r0) (sun_mean, r2)`,
    /// with `r_k = lum(sun_k) / lum(sun_mean)` (so `r1 = 3 − r0 − r2`).
    pub fn encode(self) -> [Vec4; 3] {
        let mean = (self.sun[0] + self.sun[1] + self.sun[2]) / 3.0;
        let lm = luminance(mean);
        let ratio = |s: Vec3| {
            if lm > 1e-6 {
                (luminance(s) / lm).clamp(0.0, 3.0)
            } else {
                1.0
            }
        };
        [
            self.lights.extend(self.ao),
            self.sky.extend(ratio(self.sun[0])),
            mean.extend(ratio(self.sun[2])),
        ]
    }
}

#[cfg(test)]
/// The sun bounce at day fraction `t` from the encoded layers, before
/// `daylight(t)`: the mean scaled by the key ratios' interpolated weight.
pub fn decoded_sun_bounce(layers: [Vec4; 3], t: f32) -> Vec3 {
    let (r0, r2) = (layers[1].w, layers[2].w);
    let r = [r0, 3.0 - r0 - r2, r2];
    let w = engine_api::bounce_key_weights(t);
    layers[2].truncate() * (w[0] * r[0] + w[1] * r[1] + w[2] * r[2])
}

#[cfg(test)]
/// The shader's visibility of the sun at `t` from a texel's stored intervals,
/// with no edge antialiasing (that needs screen derivatives): lit inside any
/// `[on, off)`.
pub fn visible(intervals: &[Vec2], t: f32) -> bool {
    intervals.iter().any(|iv| iv.x <= t && t < iv.y)
}

#[cfg(test)]
/// The radiance the toon shaders reconstruct from one texel's maps at time
/// `t`, for a surface facing `normal`. The CPU mirror of
/// `lightmap_radiance` in `toon_lighting.wesl` / `terrain_toon.wesl`; used by
/// tests and diagnostics.
pub fn resolve(
    lights_direct: Vec3,
    intervals: &[Vec2],
    indirect: [Vec4; 3],
    normal: Vec3,
    env: &EnvironmentData,
    t: f32,
) -> Vec3 {
    let arc = env.sun_arc();
    let (sun_dir, sun_rgb) = env.sun_at(t);
    let sky = arc.sky_light(t);
    let vis = visible(intervals, t) as u8 as f32;
    lights_direct
        + indirect[0].truncate()
        + env.ambient_radiance() * (sky * indirect[0].w)
        + indirect[1].truncate() * sky
        + decoded_sun_bounce(indirect, t) * arc.daylight(t)
        + sun_rgb * (vis * normal.dot(sun_dir).max(0.0))
}

// ============================================================================
// Layer buffers
// ============================================================================

/// Pack per-texel intervals (each texel `slots` long) into sun-map layers,
/// two intervals per `Rgba16Float` layer.
pub fn sun_layers(res: usize, intervals: &[Vec2], slots: usize) -> Vec<LightmapBuffer> {
    debug_assert_eq!(intervals.len(), res * res * slots);
    (0..slots.div_ceil(2))
        .map(|layer| LightmapBuffer {
            res,
            texels: (0..res * res)
                .map(|i| {
                    let at = |k: usize| {
                        intervals
                            .get(i * slots + k)
                            .copied()
                            .filter(|_| k < slots)
                            .unwrap_or(EMPTY_INTERVAL)
                    };
                    let (a, b) = (at(2 * layer), at(2 * layer + 1));
                    Vec4::new(a.x, a.y, b.x, b.y)
                })
                .collect(),
        })
        .collect()
}

/// Split [`Indirect`] texels into their four raw layers (to blur each).
pub fn raw_indirect_layers(
    res: usize,
    texels: &[Indirect],
) -> [LightmapBuffer; RAW_INDIRECT_LAYERS] {
    std::array::from_fn(|k| LightmapBuffer {
        res,
        texels: texels.iter().map(|t| t.to_raw()[k]).collect(),
    })
}

/// Encode four raw layers (as from [`raw_indirect_layers`], after any blur)
/// into the three stored ones.
pub fn encode_indirect(raw: &[LightmapBuffer; RAW_INDIRECT_LAYERS]) -> [LightmapBuffer; 3] {
    let res = raw[0].res;
    let encoded: Vec<[Vec4; 3]> = (0..res * res)
        .map(|i| Indirect::from_raw(std::array::from_fn(|k| raw[k].texels[i])).encode())
        .collect();
    std::array::from_fn(|k| LightmapBuffer {
        res,
        texels: encoded.iter().map(|e| e[k]).collect(),
    })
}

// ============================================================================
// The baked lightmap
// ============================================================================

/// One surface's finished bake: the three maps of the module table.
pub struct BakedLightmap {
    pub radiance: LightmapBuffer,
    /// One layer per two sun slots.
    pub sun: Vec<LightmapBuffer>,
    pub indirect: [LightmapBuffer; 3],
}

const RADIANCE_LAYER: &str = "radiance";
const SUN_LAYER: &str = "sun";
const INDIRECT_LAYER: &str = "indirect";

impl BakedLightmap {
    /// Every map with its EXR layer name, in file order.
    fn named_layers(&self) -> Vec<(String, &LightmapBuffer)> {
        let mut out = vec![(RADIANCE_LAYER.to_string(), &self.radiance)];
        out.extend(
            self.sun
                .iter()
                .enumerate()
                .map(|(i, b)| (format!("{SUN_LAYER}{i}"), b)),
        );
        out.extend(
            self.indirect
                .iter()
                .enumerate()
                .map(|(i, b)| (format!("{INDIRECT_LAYER}{i}"), b)),
        );
        out
    }

    /// Encode as one multi-layer OpenEXR (f16 RGBA per layer, ZIP16).
    pub fn to_exr_bytes(&self) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        use exr::prelude::*;
        let layers = self.named_layers();
        let largest = layers.iter().map(|(_, b)| b.res).max().unwrap_or(1);
        let layers: Vec<_> = layers
            .into_iter()
            .map(|(name, buf)| {
                let res = buf.res;
                Layer::new(
                    (res, res),
                    LayerAttributes::named(name.as_str()),
                    Encoding::SMALL_LOSSLESS,
                    SpecificChannels::rgba(move |pos: Vec2<usize>| {
                        let [r, g, b, a] = buf.texels[pos.1 * res + pos.0]
                            .to_array()
                            .map(f16::from_f32);
                        (r, g, b, a)
                    }),
                )
            })
            .collect();
        let image = Image::from_layers(
            ImageAttributes::new(IntegerBounds::from_dimensions((largest, largest))),
            layers,
        );
        let mut cursor = std::io::Cursor::new(Vec::new());
        image.write().to_buffered(&mut cursor)?;
        Ok(cursor.into_inner())
    }

    /// Decode an EXR written by [`Self::to_exr_bytes`].
    pub fn from_exr_bytes(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error>> {
        // The builder methods live on these traits.
        use exr::image::read::{image::ReadLayers, layers::ReadChannels};
        let image = exr::prelude::read()
            .no_deep_data()
            .largest_resolution_level()
            .all_channels()
            .all_layers()
            .all_attributes()
            .from_buffered(std::io::Cursor::new(bytes))?;

        let mut radiance = None;
        let mut sun: Vec<(usize, LightmapBuffer)> = Vec::new();
        let mut indirect: Vec<(usize, LightmapBuffer)> = Vec::new();
        for layer in &image.layer_data {
            let name = layer
                .attributes
                .layer_name
                .as_ref()
                .map(|n| n.to_string())
                .unwrap_or_default();
            let (w, h) = (layer.size.width(), layer.size.height());
            if w != h {
                return Err(format!("lightmap layer {name} is not square ({w}×{h})").into());
            }
            let channel = |c: &str| -> Result<Vec<f32>, String> {
                layer
                    .channel_data
                    .list
                    .iter()
                    .find(|ch| ch.name.to_string() == c)
                    .map(|ch| ch.sample_data.values_as_f32().collect())
                    .ok_or_else(|| format!("lightmap layer {name} has no {c} channel"))
            };
            let (r, g, b, a) = (channel("R")?, channel("G")?, channel("B")?, channel("A")?);
            let buf = LightmapBuffer {
                res: w,
                texels: (0..w * h)
                    .map(|i| Vec4::new(r[i], g[i], b[i], a[i]))
                    .collect(),
            };
            if name == RADIANCE_LAYER {
                radiance = Some(buf);
            } else if let Some(i) = name.strip_prefix(SUN_LAYER).and_then(|n| n.parse().ok()) {
                sun.push((i, buf));
            } else if let Some(i) = name
                .strip_prefix(INDIRECT_LAYER)
                .and_then(|n| n.parse().ok())
            {
                indirect.push((i, buf));
            }
        }
        sun.sort_by_key(|(i, _)| *i);
        indirect.sort_by_key(|(i, _)| *i);
        let radiance = radiance.ok_or("lightmap has no radiance layer")?;
        if sun.is_empty() {
            return Err("lightmap has no sun layer".into());
        }
        let indirect: [LightmapBuffer; 3] = indirect
            .into_iter()
            .map(|(_, b)| b)
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| "lightmap needs exactly three indirect layers")?;
        let sun: Vec<LightmapBuffer> = sun.into_iter().map(|(_, b)| b).collect();
        if sun.iter().any(|b| b.res != sun[0].res)
            || indirect.iter().any(|b| b.res != indirect[0].res)
        {
            return Err("lightmap array layers differ in size".into());
        }
        Ok(Self {
            radiance,
            sun,
            indirect,
        })
    }

    /// GPU images for the three material bindings.
    pub fn into_images(self) -> LightmapImages {
        LightmapImages {
            radiance: self.radiance.into_image(),
            sun: array_image(&self.sun),
            indirect: array_image(&self.indirect),
        }
    }
}

/// An `Rgba16Float` 2D-array image of equally sized layers, sampled linearly
/// (see `LightmapBuffer::into_image` for why that must be explicit). The view
/// is pinned to `D2Array`: a one-layer array would otherwise default to a
/// plain 2D view and fail to bind to the shader's `texture_2d_array`.
pub fn array_image(layers: &[LightmapBuffer]) -> Image {
    let res = layers.first().map_or(1, |l| l.res) as u32;
    let mut data = Vec::with_capacity(layers.len() * (res * res) as usize * 8);
    for layer in layers {
        data.extend_from_slice(&layer.to_rgba16_bytes());
    }
    let mut image = Image::new(
        Extent3d {
            width: res,
            height: res,
            depth_or_array_layers: layers.len().max(1) as u32,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::RENDER_WORLD,
    );
    image.sampler = ImageSampler::linear();
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::D2Array),
        ..default()
    });
    image
}

/// A bake as GPU images, before they are added to `Assets<Image>`.
pub struct LightmapImages {
    pub radiance: Image,
    pub sun: Image,
    pub indirect: Image,
}

/// A bake's three images, registered.
#[derive(Clone)]
pub struct LightmapHandles {
    pub radiance: Handle<Image>,
    pub sun: Handle<Image>,
    pub indirect: Handle<Image>,
}

impl LightmapImages {
    pub fn add(self, images: &mut Assets<Image>) -> LightmapHandles {
        LightmapHandles {
            radiance: images.add(self.radiance),
            sun: images.add(self.sun),
            indirect: images.add(self.indirect),
        }
    }
}

impl LightmapHandles {
    pub fn apply_to_toon(&self, material: &mut engine_api::ToonMaterial) {
        material.set_baked_maps(
            self.radiance.clone(),
            self.sun.clone(),
            self.indirect.clone(),
        );
    }

    pub fn apply_to_terrain(
        &self,
        material: &mut crate::game::world::terrain::material::TerrainMaterial,
    ) {
        material.set_baked_maps(
            self.radiance.clone(),
            self.sun.clone(),
            self.indirect.clone(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_indirect() -> Indirect {
        Indirect {
            ao: 0.75,
            lights: Vec3::new(0.3, 0.1, 0.0),
            sky: Vec3::new(0.05, 0.06, 0.08),
            sun: [
                Vec3::new(0.10, 0.08, 0.06),
                Vec3::new(0.30, 0.24, 0.18),
                Vec3::new(0.20, 0.16, 0.12),
            ],
        }
    }

    #[test]
    fn raw_layers_round_trip() {
        let i = sample_indirect();
        assert_eq!(Indirect::from_raw(i.to_raw()), i);
    }

    /// When every key shares one colour (the common case: bounce colour is
    /// the albedo nearby), the encoding recovers each key exactly.
    #[test]
    fn the_key_encoding_recovers_each_key_of_one_colour() {
        let layers = sample_indirect().encode();
        for (k, t) in engine_api::BOUNCE_KEY_TIMES.into_iter().enumerate() {
            let got = decoded_sun_bounce(layers, t);
            let want = sample_indirect().sun[k];
            assert!(
                (got - want).abs().max_element() < 1e-5,
                "key {k}: {got} vs {want}"
            );
        }
        // Between keys it interpolates.
        let mid = decoded_sun_bounce(layers, 0.375);
        let want = (sample_indirect().sun[0] + sample_indirect().sun[1]) * 0.5;
        assert!((mid - want).abs().max_element() < 1e-5);
    }

    #[test]
    fn no_sun_bounce_encodes_to_nothing() {
        let i = Indirect {
            sun: [Vec3::ZERO; 3],
            ..sample_indirect()
        };
        assert_eq!(decoded_sun_bounce(i.encode(), 0.3), Vec3::ZERO);
    }

    #[test]
    fn sun_layers_pack_two_slots_per_layer_and_pad_with_empty() {
        let iv = [
            Vec2::new(0.1, 0.4),
            Vec2::new(0.6, 0.9),
            Vec2::new(0.0, 1.0),
        ];
        let layers = sun_layers(1, &iv, 3);
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[0].texels[0], Vec4::new(0.1, 0.4, 0.6, 0.9));
        assert_eq!(layers[1].texels[0], Vec4::new(0.0, 1.0, 0.5, 0.5));
        assert!(
            !visible(&[EMPTY_INTERVAL], 0.5),
            "an empty slot is never lit"
        );
    }

    fn baked(res: usize) -> BakedLightmap {
        let buf = |k: f32| LightmapBuffer {
            res,
            texels: (0..res * res)
                .map(|i| Vec4::splat(i as f32 * 0.25 + k))
                .collect(),
        };
        let half = |k: f32| LightmapBuffer {
            res: res / 2,
            texels: (0..res * res / 4)
                .map(|i| Vec4::splat(i as f32 + k))
                .collect(),
        };
        BakedLightmap {
            radiance: buf(0.0),
            sun: vec![half(0.1), half(0.2)],
            indirect: [buf(1.0), buf(2.0), buf(3.0)],
        }
    }

    /// Every layer survives the EXR, including layers smaller than the file's
    /// largest — terrain stores its sun and indirect maps at reduced size.
    #[test]
    fn a_multi_layer_exr_round_trips() {
        let original = baked(4);
        let back = BakedLightmap::from_exr_bytes(&original.to_exr_bytes().unwrap()).unwrap();
        let close = |a: &LightmapBuffer, b: &LightmapBuffer| {
            assert_eq!(a.res, b.res);
            for (x, y) in a.texels.iter().zip(&b.texels) {
                assert!((*x - *y).abs().max_element() < 1e-2, "{x} vs {y}");
            }
        };
        close(&original.radiance, &back.radiance);
        assert_eq!(back.sun.len(), 2);
        close(&original.sun[1], &back.sun[1]);
        close(&original.indirect[2], &back.indirect[2]);
    }

    #[test]
    fn array_images_are_bound_as_arrays_with_a_linear_sampler() {
        let img = array_image(&baked(4).sun[..1]);
        assert_eq!(img.texture_descriptor.size.depth_or_array_layers, 1);
        assert_eq!(
            img.texture_view_descriptor.as_ref().unwrap().dimension,
            Some(TextureViewDimension::D2Array)
        );
        assert!(matches!(img.sampler, ImageSampler::Descriptor(_)));
    }

    /// At noon on a surface square to the sun, the resolve is the old single
    /// equation: lights + bounce + ambient·ao + sun.
    #[test]
    fn at_noon_the_maps_resolve_to_the_shading_equation() {
        let env = EnvironmentData::default();
        let i = sample_indirect();
        let (sun_dir, sun_rgb) = env.sun_at(engine_api::NOON);
        let got = resolve(
            Vec3::new(0.2, 0.0, 0.0),
            &[Vec2::new(0.0, 1.0)],
            i.encode(),
            sun_dir,
            &env,
            engine_api::NOON,
        );
        let want = Vec3::new(0.2, 0.0, 0.0)
            + i.lights
            + env.ambient_radiance() * i.ao
            + i.sky
            + i.sun[1]
            + sun_rgb;
        assert!((got - want).abs().max_element() < 1e-4, "{got} vs {want}");
    }
}
