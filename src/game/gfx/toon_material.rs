//! Host-side half of the toon material: the shared resources every toon
//! material binds, and the systems that keep their sun uniform in step with
//! the level.
//!
//! The types themselves live in `engine-api` so plugin dylibs can build toon
//! materials (`ToonMaterial::new`) against the same `TypeId`s.

pub use engine_api::toon_material::{
    DefaultToonLightmap, ProbeVolumeImages, ToonMaterial, ToonSource, create_default_toon_lightmap,
    create_probe_volume_images,
};

pub use engine_api::toon_curve::ToonCurve;

use bevy::{prelude::*, render::RenderApp, render::extract_resource::ExtractResource};

use crate::game::world::terrain::storage::{EnvironmentData, TerrainWorld};

/// Everything a toon surface needs from the level that isn't baked into its
/// lightmap: the sun (which probe-lit surfaces evaluate per pixel) and the
/// [`ToonCurve`] (which every surface is quantised through).
///
/// One resource for both because they must reach *every* toon surface,
/// terrain and objects alike, in the same frame: a curve that differed
/// between the two would draw a step along every place they meet. It reaches
/// them as the scene pass's per-scene uniform (`scene_pass::SceneUniform`,
/// extracted from this each frame) — not by writing materials, which under
/// the scene pass would rebuild every material bind group on each edit.
#[derive(Resource, Debug, Clone, Copy, PartialEq)]
pub struct ToonLook {
    /// Unit direction *toward* the sun.
    pub sun_dir: Vec3,
    /// Sun colour × intensity, in lightmap units (already faded by
    /// `daylight`).
    pub sun_rgb: Vec3,
    pub curve: ToonCurve,
    /// The time of day (`engine_api::TimeOfDay`), for the sun map.
    pub time: f32,
    /// `SunArc::daylight` and `SunArc::sky_light` at `time`: what the sun's
    /// bounce and the sky term are scaled by.
    pub daylight: f32,
    pub sky: f32,
    /// Authored ambient radiance (before `sky`), for the baked AO term.
    pub ambient: Vec3,
    /// `engine_api::bounce_key_weights(time)`.
    pub bounce_keys: [f32; 3],
}

impl Default for ToonLook {
    fn default() -> Self {
        Self::from_environment(&EnvironmentData::default(), engine_api::NOON)
    }
}

impl ToonLook {
    /// The look at day fraction `t` (`engine_api::TimeOfDay`): the sun where
    /// the world's arc puts it, faded near the horizon. At `NOON` this is the
    /// authored sun, which is what the lightmaps were baked under.
    pub fn from_environment(env: &EnvironmentData, t: f32) -> Self {
        let (sun_dir, sun_rgb) = env.sun_at(t);
        let arc = env.sun_arc();
        Self {
            sun_dir,
            sun_rgb,
            curve: env.toon_curve(),
            time: t,
            daylight: arc.daylight(t),
            sky: arc.sky_light(t),
            ambient: env.ambient_radiance(),
            bounce_keys: engine_api::bounce_key_weights(t),
        }
    }
}

impl ExtractResource<RenderApp> for ToonLook {
    type Source = Self;
    fn extract_resource(source: &Self) -> Self {
        *source
    }
}

/// Follow the level's environment and the time of day into [`ToonLook`].
pub fn update_toon_look(
    terrain_world: Option<Res<TerrainWorld>>,
    time: Res<engine_api::TimeOfDay>,
    mut look: ResMut<ToonLook>,
) {
    let Some(world) = terrain_world else {
        return;
    };
    if !world.is_changed() && !time.is_changed() {
        return;
    }
    let next = ToonLook::from_environment(&world.metadata.environment, time.t);
    if *look != next {
        *look = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OBJECT_SHADER: &str = include_str!("../../../assets/shaders/toon_lighting.wesl");
    const TERRAIN_SHADER: &str = include_str!("../../../assets/shaders/terrain_toon.wesl");

    /// `fn facing_normal` through its closing brace.
    fn facing_normal(src: &str) -> Option<&str> {
        let start = src.find("fn facing_normal(")?;
        let end = src[start..].find("\n}\n")? + start;
        Some(&src[start..end])
    }

    /// Probe lighting and the edge detector's normal target must describe the
    /// same surface: both come from `facing_normal`, which flips a
    /// double-sided back face towards the viewer. (They used to be two copies
    /// of the function in two shaders; since the prepass was folded into the
    /// colour pass there is one, and what the test guards is that the normal
    /// output is fed from it rather than from the raw vertex normal.)
    #[test]
    fn the_normal_target_gets_the_facing_normal() {
        let flip = facing_normal(OBJECT_SHADER).expect("toon_lighting.wesl has facing_normal");
        assert!(flip.contains(&format!("@if({})", engine_api::TOON_DOUBLE_SIDED_DEF)));
        assert!(OBJECT_SHADER.contains("let facing = facing_normal("));
        // The normal write itself, however it is formatted: xyz from the
        // facing normal, the 2-bit alpha from the instance's outline weight.
        let start = OBJECT_SHADER
            .find("out.normal = ")
            .expect("toon_lighting.wesl writes out.normal");
        let write = &OBJECT_SHADER[start..];
        let write = &write[..write.find(';').expect("statement ends")];
        assert!(write.contains("facing * 0.5"), "{write}");
        assert!(write.contains("scene_instance_outline_weight"), "{write}");
    }

    const BEGIN: &str = "// ─── TOON CURVE";
    const END: &str = "// ─── END TOON CURVE";

    /// The toon curve between the markers, or `None` if a marker is missing.
    fn curve_block(src: &str) -> Option<&str> {
        let start = src.find(BEGIN)?;
        let end = src[start..].find(END)? + start;
        Some(&src[start..end])
    }

    /// The transfer function exists three times — twice in WESL (asset-path
    /// shaders have no shared import module) and once in Rust so it can be
    /// tested and tabulated. Terrain and the objects standing on it meet
    /// along every contact shadow, so a ramp that differs between them draws
    /// a step right at the join, and a Rust copy that has drifted makes
    /// every number in docs/LIGHTING.md a lie.
    #[test]
    fn toon_curve_matches_the_shaders() {
        let object = curve_block(OBJECT_SHADER).expect("toon_lighting.wesl has the curve markers");
        let terrain = curve_block(TERRAIN_SHADER).expect("terrain_toon.wesl has the curve markers");
        assert_eq!(
            object, terrain,
            "the toon curve block has drifted between the two shaders"
        );

        // The WESL has no constants left to compare — the curve travels in
        // the scene uniform — so what must match is the *shape*: every operation
        // the Rust mirror performs has to appear in the shader.
        for needle in [
            "pow(clamp(lum / toon_white(curve), 0.0, 1.0), inv_gamma)",
            "pow(clamp(toon_floor(curve), 0.0, 1.0), inv_gamma)",
            "pow(floor_x + (1.0 - floor_x) * band, toon_gamma(curve))",
            "smoothstep(0.0, 1.0 / bands, band)",
            "vec3<f32>(0.2126, 0.7152, 0.0722)",
        ] {
            assert!(
                object.contains(needle),
                "the shader no longer performs `{needle}`; \
                 engine-api's ToonCurve mirrors it and must change too"
            );
        }
    }

    /// `ToonLook` is the one place a world's ramp reaches the GPU, and it
    /// must sanitise: the values arrive from an inspector drag and from
    /// disk, and a zero `bands` would divide by zero in the neutral fade.
    #[test]
    fn the_look_sanitises_what_it_reads_from_the_level() {
        let env = EnvironmentData {
            toon_curve: [0.0, -1.0, 0.0, 0.0],
            ..default()
        };
        let look = ToonLook::from_environment(&env, engine_api::NOON);
        assert!(look.curve.bands >= 1.0);
        assert!(look.curve.floor >= 0.0);
        assert!(look.curve.white > 0.0);
        assert!(look.curve.gamma > 0.0);
    }
}
