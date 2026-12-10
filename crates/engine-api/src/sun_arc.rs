//! The sun's path across the sky, and the time of day that picks a point on
//! it (`docs/archive/SUN_ARC_PLAN.md`).
//!
//! A world's arc is defined by its **noon sun**: the sun direction authored in
//! the environment, which is also the direction lightmaps are baked under. The
//! arc is the great circle that rises on the horizon a quarter turn before the
//! noon azimuth, passes through the noon sun at `t = 0.5`, and sets opposite
//! where it rose at `t = 1`. Two numbers, both already in every world, so
//! adding the arc needed no file format change.
//!
//! [`TimeOfDay`] is a plain resource. **The engine never advances it**: the
//! editor has a slider, and gameplay code (a plugin) drives it however its
//! game wants.

use bevy::prelude::*;

/// Day fraction of solar noon: the time at which the arc passes through the
/// authored sun.
pub const NOON: f32 = 0.5;

/// The times of day the bake evaluates the sun's *indirect* light at
/// (`docs/archive/SUN_ARC_PLAN.md` §7). Bounce varies over metres and minutes, so
/// three keys blended linearly are indistinguishable from more; direct sun
/// is swept densely instead (the sun map).
pub const BOUNCE_KEY_TIMES: [f32; 3] = [0.25, NOON, 0.75];

/// How bright the sky (ambient) is at sunrise and sunset relative to midday.
/// The sky term follows [`SunArc::sky_light`] between this and 1.
pub const TWILIGHT_SKY: f32 = 0.35;

/// The current time of day, as a day fraction along the world's [`SunArc`]:
/// 0 = sunrise, [`NOON`] = noon, 1 = sunset.
///
/// Values outside `[0, 1]` are night: the arc continues below the horizon
/// (it is periodic with period 2, so `[-0.5, 1.5)` is one whole cycle) and
/// [`SunArc::daylight`] is zero there.
///
/// Not saved with the world: it is a preview control in the editor and game
/// state in gameplay. Defaults to [`NOON`], which reproduces the look a world
/// had before time of day existed.
#[derive(Resource, Clone, Copy, Debug, PartialEq)]
pub struct TimeOfDay {
    pub t: f32,
}

impl Default for TimeOfDay {
    fn default() -> Self {
        Self { t: NOON }
    }
}

/// The sun's path: a great circle through the horizon and the noon sun.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunArc {
    /// Compass direction of the sun at noon, degrees. Same convention as the
    /// editor's sun azimuth: `atan2(x, z)` of the direction *toward* the sun.
    pub noon_azimuth: f32,
    /// Elevation of the sun at noon, degrees.
    pub noon_elevation: f32,
}

impl SunArc {
    /// The arc whose noon is `to_sun` (a direction toward the sun).
    pub fn from_noon(to_sun: Vec3) -> Self {
        let d = to_sun.normalize_or(Vec3::Y);
        Self {
            noon_azimuth: d.x.atan2(d.z).to_degrees(),
            noon_elevation: d.y.clamp(-1.0, 1.0).asin().to_degrees(),
        }
    }

    /// Unit direction toward the sun at noon.
    pub fn noon(&self) -> Vec3 {
        let (az, el) = (
            self.noon_azimuth.to_radians(),
            self.noon_elevation.to_radians(),
        );
        Vec3::new(az.sin() * el.cos(), el.sin(), az.cos() * el.cos())
    }

    /// Unit direction toward the sun as it rises: on the horizon, a quarter
    /// turn before the noon azimuth. Perpendicular to [`Self::noon`].
    pub fn rise(&self) -> Vec3 {
        let az = (self.noon_azimuth - 90.0).to_radians();
        Vec3::new(az.sin(), 0.0, az.cos())
    }

    /// Unit direction toward the sun at day fraction `t` ([`TimeOfDay`]).
    ///
    /// `rise` and `noon` are perpendicular unit vectors, so this is the great
    /// circle through both, at constant angular speed: half a turn from
    /// sunrise (`t = 0`) through noon to sunset (`t = 1`).
    pub fn dir(&self, t: f32) -> Vec3 {
        let angle = std::f32::consts::PI * t;
        (self.rise() * angle.cos() + self.noon() * angle.sin()).normalize()
    }

    /// How much of the sun is up at `t`: 1 once it is a few degrees above the
    /// horizon, 0 once it has set. Scales the sun's radiance, so a setting
    /// sun fades instead of switching off and night has no direct light.
    pub fn daylight(&self, t: f32) -> f32 {
        // About -1° to +6° of elevation.
        smoothstep(-0.02, 0.1, self.dir(t).y)
    }

    /// How bright the sky is at `t`, as a factor on the authored ambient:
    /// [`TWILIGHT_SKY`] with the sun on the horizon, 1 once it is ~20° up.
    /// There is no night yet, so below the horizon it stays at the twilight
    /// floor.
    pub fn sky_light(&self, t: f32) -> f32 {
        // sin(20°) ≈ 0.34.
        TWILIGHT_SKY + (1.0 - TWILIGHT_SKY) * smoothstep(0.0, 0.34, self.dir(t).y)
    }

    /// Directions toward the sun at the [`BOUNCE_KEY_TIMES`].
    pub fn bounce_key_dirs(&self) -> [Vec3; 3] {
        BOUNCE_KEY_TIMES.map(|t| self.dir(t))
    }
}

/// Weights of the three [`BOUNCE_KEY_TIMES`] at `t`: piecewise linear
/// between neighbouring keys, held at the end keys outside them. Sums to 1.
pub fn bounce_key_weights(t: f32) -> [f32; 3] {
    let [k0, k1, k2] = BOUNCE_KEY_TIMES;
    if t <= k0 {
        [1.0, 0.0, 0.0]
    } else if t < k1 {
        let f = (t - k0) / (k1 - k0);
        [1.0 - f, f, 0.0]
    } else if t < k2 {
        let f = (t - k1) / (k2 - k1);
        [0.0, 1.0 - f, f]
    } else {
        [0.0, 0.0, 1.0]
    }
}

fn smoothstep(lo: f32, hi: f32, x: f32) -> f32 {
    let x = ((x - lo) / (hi - lo)).clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    #[test]
    fn noon_is_the_authored_sun() {
        let to_sun = Vec3::new(0.4, 0.8, -0.3).normalize();
        let arc = SunArc::from_noon(to_sun);
        assert!(close(arc.noon(), to_sun));
        assert!(close(arc.dir(NOON), to_sun));
    }

    #[test]
    fn the_arc_rises_and_sets_on_the_horizon_opposite_each_other() {
        let arc = SunArc {
            noon_azimuth: 30.0,
            noon_elevation: 55.0,
        };
        assert!(arc.rise().dot(arc.noon()).abs() < 1e-6);
        assert!(arc.dir(0.0).y.abs() < 1e-6);
        assert!(arc.dir(1.0).y.abs() < 1e-6);
        assert!(close(arc.dir(1.0), -arc.dir(0.0)));
        // Symmetric about noon, below the horizon at night.
        assert!((arc.dir(0.3).y - arc.dir(0.7).y).abs() < 1e-6);
        assert!(arc.dir(-0.25).y < 0.0 && arc.dir(1.25).y < 0.0);
        // Periodic: one full cycle is two day fractions.
        assert!(close(arc.dir(-0.5), arc.dir(1.5)));
    }

    #[test]
    fn daylight_is_full_by_day_and_zero_by_night() {
        let arc = SunArc {
            noon_azimuth: 0.0,
            noon_elevation: 60.0,
        };
        assert_eq!(arc.daylight(NOON), 1.0);
        assert_eq!(arc.daylight(-0.25), 0.0);
        assert_eq!(arc.daylight(1.25), 0.0);
        let dusk = arc.daylight(0.99);
        assert!(dusk > 0.0 && dusk < 1.0, "fades at the horizon: {dusk}");
    }

    #[test]
    fn the_sky_dims_to_twilight_at_the_horizon() {
        let arc = SunArc {
            noon_azimuth: 0.0,
            noon_elevation: 60.0,
        };
        assert_eq!(arc.sky_light(NOON), 1.0);
        assert!((arc.sky_light(0.0) - TWILIGHT_SKY).abs() < 1e-6);
        assert!((arc.sky_light(-0.3) - TWILIGHT_SKY).abs() < 1e-6);
    }

    #[test]
    fn bounce_key_weights_interpolate_and_sum_to_one() {
        assert_eq!(bounce_key_weights(0.1), [1.0, 0.0, 0.0]);
        assert_eq!(bounce_key_weights(NOON), [0.0, 1.0, 0.0]);
        assert_eq!(bounce_key_weights(0.9), [0.0, 0.0, 1.0]);
        let w = bounce_key_weights(0.375);
        assert!((w[0] - 0.5).abs() < 1e-6 && (w[1] - 0.5).abs() < 1e-6);
        for t in [-0.2, 0.0, 0.3, 0.6, 1.2] {
            assert!((bounce_key_weights(t).iter().sum::<f32>() - 1.0).abs() < 1e-6);
        }
    }
}
