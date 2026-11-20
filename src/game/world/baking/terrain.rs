//! Baked lightmap generation for terrain chunks (CPU path).
//!
//! The GPU path in `gpu.rs` computes the same maps with the same lighting
//! model; this is the wasm / fallback implementation. A chunk's bake is three
//! maps on three grids ([`TerrainGrids`], the table in `baked`): the placed
//! lights' direct light at full resolution, the sun map at half, and the
//! indirect terms at a quarter — they vary over metres, and the CPU used to
//! evaluate them that coarsely and interpolate anyway.

use bevy::prelude::*;
use rayon::prelude::*;

use super::baked::{self, BakedLightmap, Indirect, TERRAIN_SUN_SLOTS};
use super::bvh::TriangleBvh;
use super::lightmap::{
    BakeLighting, ChunkBakeGrid, LightmapBuffer, store_lightmap, terrain_lightmap_location,
};
use super::{BakeConfig, BakeRegion, raycast, sun_sweep};
use crate::game::world::{
    objects::CHUNK_WORLD_SIZE,
    terrain::{HeightmapData, TerrainChunk, material::TerrainMaterial, storage::TerrainWorld},
};

/// Bake lightmaps for the loaded terrain chunks inside `region`.
///
/// For each chunk: bakes its three maps (`bake_chunk`), saves them as one
/// EXR and swaps them into the chunk's material.
#[allow(clippy::too_many_arguments)]
pub fn bake_terrain_lightmaps(
    heightmap: &HeightmapData,
    terrain_world: &TerrainWorld,
    config: &BakeConfig,
    region: &BakeRegion,
    chunk_query: &Query<(&TerrainChunk, &MeshMaterial3d<TerrainMaterial>)>,
    materials: &mut Assets<TerrainMaterial>,
    images: &mut Assets<Image>,
    lighting: &BakeLighting,
    bvh: &TriangleBvh,
    paint: &crate::game::world::terrain::paint::PaintmapData,
) {
    let palette = &terrain_world.metadata.palette;
    let grids = TerrainGrids::new(config);
    // Maximum horizontal distance any ray can travel.
    let ray_reach = config.ao_radius * 4.0;

    for (chunk, material_handle) in chunk_query.iter() {
        if !region.contains_chunk(chunk.chunk_x, chunk.chunk_y) {
            continue;
        }
        // A flat heightmap cache covering the chunk + full ray reach in
        // every direction. This replaces per-step HashMap lookups with direct
        // Vec indexing, giving a large speedup in the parallel hot loop.
        let cache = grids
            .extract_cache(heightmap, chunk.chunk_x, chunk.chunk_y, ray_reach)
            .with_paint(paint, palette);

        let baked = bake_chunk(
            &cache,
            grids,
            chunk.chunk_x,
            chunk.chunk_y,
            config,
            lighting,
            bvh,
        );

        // A failed write is logged but doesn't stop the live material from
        // picking up the result — the bake is still useful for this session.
        let location = terrain_lightmap_location(terrain_world, chunk.chunk_x, chunk.chunk_y);
        if let Err(e) = store_lightmap(&location, &baked) {
            error!(
                "Failed to save terrain lightmap for chunk ({}, {}): {e}",
                chunk.chunk_x, chunk.chunk_y,
            );
        }

        let handles = baked.into_images().add(images);
        if let Some(mut mat) = materials.get_mut(material_handle.id()) {
            handles.apply_to_terrain(&mut mat);
        }

        info!(
            "Baked terrain lightmap for chunk ({}, {})",
            chunk.chunk_x, chunk.chunk_y
        );
    }
}

/// The grids a terrain chunk's three maps are baked on. Shared by the CPU
/// and GPU paths, so both produce maps of the same size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerrainGrids {
    /// Placed lights' direct light: `terrain_resolution`, with the blur
    /// margin ([`ChunkBakeGrid`]).
    pub radiance: ChunkBakeGrid,
    /// The sun map at half resolution. No margin: it is not blurred —
    /// transition *times* are exact per texel and vary smoothly between
    /// texels, so there is no Monte Carlo noise to remove and bilinear
    /// filtering alone makes the edge slide.
    pub sun: ChunkBakeGrid,
    /// Indirect at a quarter resolution, margin = its blur radius.
    pub indirect: ChunkBakeGrid,
    /// Box blur radius of the indirect map, in its own texels: the old
    /// full-resolution `blur_radius` scaled to the coarser grid.
    pub indirect_blur: u32,
}

impl TerrainGrids {
    pub fn new(config: &BakeConfig) -> Self {
        let radiance = ChunkBakeGrid::new(config);
        let res = radiance.res;
        let indirect_blur = (config.blur_radius / 4).max(1);
        Self {
            radiance,
            sun: ChunkBakeGrid {
                res: (res / 2).max(2),
                margin: 0,
            },
            indirect: ChunkBakeGrid {
                res: (res / 4).max(2),
                margin: indirect_blur as usize,
            },
            indirect_blur,
        }
    }

    /// The heightmap cache every grid's rays need: the widest margin (in
    /// metres) of the three, plus `ray_reach`.
    pub fn extract_cache(
        &self,
        heightmap: &HeightmapData,
        chunk_x: i32,
        chunk_y: i32,
        ray_reach: f32,
    ) -> raycast::BakeHeightCache {
        let metres =
            |g: &ChunkBakeGrid| g.margin as f32 * CHUNK_WORLD_SIZE / (g.res - 1).max(1) as f32;
        let widest = [self.radiance, self.sun, self.indirect]
            .into_iter()
            .max_by(|a, b| metres(a).total_cmp(&metres(b)))
            .unwrap_or(self.radiance);
        extract_bake_cache(heightmap, widest, chunk_x, chunk_y, ray_reach)
    }
}

/// World-space origin of chunk `(chunk_x, chunk_y)`. The mesh's lightmap UVs
/// span exactly the chunk footprint, so texels are placed over the same
/// `CHUNK_SIZE - 1` tiles the mesh covers.
pub fn chunk_origin(chunk_x: i32, chunk_y: i32) -> (f32, f32) {
    (
        chunk_x as f32 * CHUNK_WORLD_SIZE,
        chunk_y as f32 * CHUNK_WORLD_SIZE,
    )
}

/// Extract the heightmap cache a chunk bake needs: the padded texel grid
/// (chunk plus bake margin) grown by `ray_reach` in every direction, so no
/// texel's rays run off the cached terrain.
pub fn extract_bake_cache(
    heightmap: &HeightmapData,
    grid: ChunkBakeGrid,
    chunk_x: i32,
    chunk_y: i32,
    ray_reach: f32,
) -> raycast::BakeHeightCache {
    let (ox, oz) = chunk_origin(chunk_x, chunk_y);
    let reach = ray_reach + grid.margin as f32 * CHUNK_WORLD_SIZE / (grid.res - 1).max(1) as f32;
    raycast::BakeHeightCache::extract(
        heightmap,
        ox - reach,
        oz - reach,
        ox + CHUNK_WORLD_SIZE + reach,
        oz + CHUNK_WORLD_SIZE + reach,
    )
}

/// Bake one chunk's three maps from a heightmap cache that covers the chunk
/// plus the full ray reach ([`TerrainGrids::extract_cache`]).
pub fn bake_chunk(
    cache: &raycast::BakeHeightCache,
    grids: TerrainGrids,
    chunk_x: i32,
    chunk_y: i32,
    config: &BakeConfig,
    lighting: &BakeLighting,
    bvh: &TriangleBvh,
) -> BakedLightmap {
    // Geometry at a texel of `grid`: the two ray origins and the normal. The
    // terrain march starts 0.5 up so the coarse DDA (~1.25-unit steps) can't
    // re-hit the ground it left, while the exact triangle test starts right
    // at the surface so a crate resting on the ground still shadows it.
    let surface_at = |grid: ChunkBakeGrid, px: usize, py: usize| {
        let Vec2 { x: wx, y: wz } = grid.world_xz(chunk_x, chunk_y, px as f32, py as f32);
        let surface = Vec3::new(wx, cache.sample_height(wx, wz), wz);
        let (normal, _slope) = cache.sample_normal(wx, wz);
        (surface + Vec3::Y * 0.5, surface + normal * 0.02, normal)
    };
    let per_texel = |grid: ChunkBakeGrid| {
        let n = grid.padded();
        (0..n * n).into_par_iter().map(move |i| (i % n, i / n))
    };

    // ── Placed lights, direct: the sharp term, full resolution ──
    // Each light is occluded only by geometry between the texel and the
    // light itself. Alpha is unused.
    let g = grids.radiance;
    let radiance = if lighting.lights.is_empty() {
        LightmapBuffer {
            res: g.padded(),
            texels: vec![Vec4::new(0.0, 0.0, 0.0, 1.0); g.padded() * g.padded()],
        }
    } else {
        LightmapBuffer {
            res: g.padded(),
            texels: per_texel(g)
                .map(|(px, py)| {
                    let (origin, mesh_origin, normal) = surface_at(g, px, py);
                    lighting
                        .local_lights(mesh_origin, normal, |dir, dist| {
                            raycast::cast_shadow_ray_segment(
                                origin,
                                mesh_origin,
                                dir,
                                dist,
                                cache,
                                bvh,
                                config.light_shadow_steps(dist),
                            )
                        })
                        .extend(1.0)
                })
                .collect(),
        }
    };
    // Blur away per-texel shadow-ray aliasing before the toon quantiser
    // sees it, then drop the margin.
    let radiance = radiance.blur(config.blur_radius).crop(g.margin);

    // ── The sun map: when each texel sees the sun along the day ──
    let g = grids.sun;
    let intervals: Vec<Vec2> = per_texel(g)
        .flat_map_iter(|(px, py)| {
            let (origin, mesh_origin, normal) = surface_at(g, px, py);
            let iv = sun_sweep::point_intervals(
                origin,
                mesh_origin,
                Some(normal),
                &lighting.arc,
                cache,
                bvh,
                config,
                TERRAIN_SUN_SLOTS,
            );
            iv.into_iter().take(TERRAIN_SUN_SLOTS)
        })
        .collect();
    let sun = baked::sun_layers(g.padded(), &intervals, TERRAIN_SUN_SLOTS);

    // ── Indirect: AO and the split bounce, quarter resolution ──
    // Per-texel hemisphere rotation keyed by world texel
    // (`ChunkBakeGrid::texel_seed`), so neighbouring chunks agree at seams.
    let g = grids.indirect;
    let texels: Vec<Indirect> = per_texel(g)
        .map(|(px, py)| {
            let (origin, mesh_origin, normal) = surface_at(g, px, py);
            let seed = g.texel_seed(chunk_x, chunk_y, px, py);
            raycast::indirect_at(
                origin,
                mesh_origin,
                normal,
                cache,
                bvh,
                lighting,
                config,
                seed,
            )
        })
        .collect();
    let raw = baked::raw_indirect_layers(g.padded(), &texels)
        .map(|layer| layer.blur(grids.indirect_blur).crop(g.margin));
    let indirect = baked::encode_indirect(&raw);

    BakedLightmap {
        radiance,
        sun,
        indirect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two chunks must bake the same texels along their shared edge, in
    /// every map.
    ///
    /// Without the bake margin the blur's clamped window biased each side
    /// towards its own edge texel, and in a steep gradient the toon bands
    /// jumped at the seam — the "line break" in the shadows around spawn,
    /// which sits on the corner of four chunks.
    #[test]
    fn neighbouring_chunks_agree_along_their_shared_edge() {
        use super::super::lightmap::BakedLight;
        use crate::game::world::terrain::{HeightmapData, storage::EnvironmentData};

        let config = BakeConfig {
            terrain_resolution: 32,
            blur_radius: 4,
            ao_radius: 5.0,
            ao_rays: 4,
            ao_steps: 8,
            shadow_steps: 16,
            bounce_rays: 2,
            ..Default::default()
        };
        let reach = config.ao_radius * 4.0;

        // Rolling hills straddling x = 0, so the seam crosses slopes and
        // shadows from a low sun.
        let mut hm = HeightmapData::new((0.25, 0.25));
        let span_tiles = ((CHUNK_WORLD_SIZE + reach) / 0.25).ceil() as i32 + 2;
        for tx in -span_tiles..=span_tiles {
            for tz in -(reach / 0.25).ceil() as i32 - 2..=span_tiles {
                let (x, z) = (tx as f32 * 0.25, tz as f32 * 0.25);
                hm.set_tile(tx, tz, 6.0 * (x * 0.15).sin() * (z * 0.09).cos());
            }
        }
        let sun_dir = Vec3::new(0.7, 0.35, 0.2).normalize();
        // A lamp right on the seam, so the radiance map has something in it.
        let lamp = BakedLight::point(Vec3::new(0.0, 8.0, 20.0), Vec3::ONE, 2.0, 30.0);
        let lighting = BakeLighting::new(&EnvironmentData::default(), sun_dir, vec![lamp]);
        let bvh = TriangleBvh::build(Vec::new());

        let bake = |chunk_x: i32, grids: TerrainGrids| {
            let cache = grids.extract_cache(&hm, chunk_x, 0, reach);
            bake_chunk(&cache, grids, chunk_x, 0, &config, &lighting, &bvh)
        };
        let seam_gap = |left: &LightmapBuffer, right: &LightmapBuffer| {
            let res = left.res;
            (0..res)
                .map(|y| {
                    (left.texels[y * res + res - 1] - right.texels[y * res])
                        .abs()
                        .max_element()
                })
                .fold(0.0_f32, f32::max)
        };

        let grids = TerrainGrids::new(&config);
        let (l, r) = (bake(-1, grids), bake(0, grids));
        assert!(seam_gap(&l.radiance, &r.radiance) < 1e-5, "radiance seam");
        assert!(seam_gap(&l.sun[0], &r.sun[0]) < 1e-5, "sun map seam");
        for k in 0..3 {
            let gap = seam_gap(&l.indirect[k], &r.indirect[k]);
            assert!(gap < 1e-5, "indirect layer {k} seam differs by {gap}");
        }

        // The margin is what buys that: baked bare, the blurred maps
        // disagree.
        let bare = TerrainGrids {
            radiance: ChunkBakeGrid {
                margin: 0,
                ..grids.radiance
            },
            ..grids
        };
        let (l, r) = (bake(-1, bare), bake(0, bare));
        let bare_gap = seam_gap(&l.radiance, &r.radiance);
        assert!(
            bare_gap > 1e-3,
            "expected a visible seam without the margin, got {bare_gap}"
        );
    }

    #[test]
    fn the_maps_come_out_at_full_half_and_quarter_size() {
        let config = BakeConfig {
            terrain_resolution: 64,
            ..Default::default()
        };
        let g = TerrainGrids::new(&config);
        assert_eq!((g.radiance.res, g.sun.res, g.indirect.res), (64, 32, 16));
        assert_eq!(g.sun.margin, 0);
        assert_eq!(g.indirect.margin, g.indirect_blur as usize);
    }
}
