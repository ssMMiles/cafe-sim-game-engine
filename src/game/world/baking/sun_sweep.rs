//! The sun sweep (`docs/archive/SUN_ARC_PLAN.md` §4): when along the day's arc a
//! point can see the sun, as at most a few `(on, off)` day-fraction
//! intervals. Shared by the terrain, object and probe bakers, and — its pure
//! half — by the `sun_arc_analysis` diagnostic that chose its constants.
//!
//! A sweep casts the shadow ray at [`SWEEP_SAMPLES`] evenly spaced times,
//! then bisects every pair of neighbouring samples that disagree
//! [`SWEEP_REFINE`] times, so a transition lands within
//! `1 / (SWEEP_SAMPLES · 2^SWEEP_REFINE)` of the day (≈ 1/2048) — finer than
//! f16 resolves near 1. Times when the surface faces away from the sun are
//! *don't care* ([`fill_dont_care`]): the shader multiplies visibility by
//! `ndotl`, so nothing stored there is ever seen, and filling them from their
//! neighbours keeps them from costing a slot.

use bevy::prelude::*;

use super::raycast::BakeHeightCache;
use super::{BakeConfig, bvh::TriangleBvh, raycast};
use crate::game::world::baking::baked::EMPTY_INTERVAL;

/// Shadow rays per sweep before refinement. The world analysis measured 32
/// and 64 within a hair of each other once the slot count is the limit.
pub const SWEEP_SAMPLES: usize = 32;
/// Bisection steps per transition.
pub const SWEEP_REFINE: u32 = 6;
/// The most sweep samples [`sweep`] accepts (it works in fixed arrays).
pub const MAX_SWEEP_SAMPLES: usize = 64;
/// The most slots any surface stores.
pub const MAX_SLOTS: usize = 4;

// ============================================================================
// Pure core
// ============================================================================

/// Resolve *don't care* samples (`None`: the surface faces away from the sun)
/// to whatever minimises transitions, into `out`: each takes the last known
/// value before it, and leading ones the first known value. All unknown →
/// never lit.
pub fn fill_dont_care_into(samples: &[Option<bool>], out: &mut [bool]) {
    let mut last = samples.iter().flatten().next().copied().unwrap_or(false);
    for (o, s) in out.iter_mut().zip(samples) {
        if let Some(v) = s {
            last = *v;
        }
        *o = last;
    }
}

/// [`fill_dont_care_into`] into a new vector.
pub fn fill_dont_care(samples: &[Option<bool>]) -> Vec<bool> {
    let mut out = vec![false; samples.len()];
    fill_dont_care_into(samples, &mut out);
    out
}

/// Lit runs as half-open index ranges `[start, end)`, in order.
pub fn intervals(bits: &[bool]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, &b) in bits.iter().enumerate() {
        match (b, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                out.push((s, i));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, bits.len()));
    }
    out
}

/// The `k` longest intervals, back in time order: what a texel with `k`
/// slots keeps when the sun crosses more shadow edges than that.
pub fn keep_longest<T>(mut iv: Vec<(T, T)>, k: usize) -> Vec<(T, T)>
where
    T: Copy + PartialOrd + std::ops::Sub<Output = T>,
{
    if iv.len() > k {
        iv.sort_by(|a, b| {
            (b.1 - b.0)
                .partial_cmp(&(a.1 - a.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        iv.truncate(k);
        iv.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    }
    iv
}

/// Expand index intervals back into `len` bits.
pub fn to_bits(iv: &[(usize, usize)], len: usize) -> Vec<bool> {
    let mut bits = vec![false; len];
    for &(s, e) in iv {
        bits[s..e].fill(true);
    }
    bits
}

/// Sweep a visibility function over the day `[0, 1]` and return its lit
/// intervals in day fractions, `slots` of them at most (the longest), padded
/// with [`EMPTY_INTERVAL`].
///
/// `cares(t)` is whether the surface faces the sun at `t`; `visible(t)` casts
/// the shadow ray and is only called where it does. A run lit from the first
/// sample starts at 0 (sunrise) and one lit through the last ends at 1.
pub fn sweep(
    samples: usize,
    refine: u32,
    slots: usize,
    cares: impl Fn(f32) -> bool,
    mut visible: impl FnMut(f32) -> bool,
) -> [Vec2; MAX_SLOTS] {
    let n = samples.clamp(1, MAX_SWEEP_SAMPLES);
    let slots = slots.min(MAX_SLOTS);
    let t_of = |k: usize| (k as f32 + 0.5) / n as f32;

    let mut raw = [None; MAX_SWEEP_SAMPLES];
    for (k, r) in raw.iter_mut().enumerate().take(n) {
        let t = t_of(k);
        if cares(t) {
            *r = Some(visible(t));
        }
    }
    let mut out = [EMPTY_INTERVAL; MAX_SLOTS];
    if raw[..n].iter().all(Option::is_none) {
        // Never faces the sun: nothing it stores can be seen.
        return out;
    }
    let mut bits = [false; MAX_SWEEP_SAMPLES];
    fill_dont_care_into(&raw[..n], &mut bits[..n]);

    // Bisect between two samples whose filled values differ; `left` is the
    // earlier one's value, which a don't-care midpoint also takes.
    let mut edge = |lo_k: usize, left: bool| {
        let (mut lo, mut hi) = (t_of(lo_k), t_of(lo_k + 1));
        for _ in 0..refine {
            let m = 0.5 * (lo + hi);
            let v = if cares(m) { visible(m) } else { left };
            if v == left {
                lo = m;
            } else {
                hi = m;
            }
        }
        0.5 * (lo + hi)
    };

    let mut found: Vec<(f32, f32)> = Vec::with_capacity(4);
    for (s, e) in intervals(&bits[..n]) {
        let on = if s == 0 { 0.0 } else { edge(s - 1, false) };
        let off = if e == n { 1.0 } else { edge(e - 1, true) };
        found.push((on, off));
    }
    for (slot, (on, off)) in out.iter_mut().zip(keep_longest(found, slots)) {
        *slot = Vec2::new(on, off);
    }
    out
}

// ============================================================================
// Against the scene
// ============================================================================

/// The sun intervals of one point: swept along `arc` with the bake's own
/// shadow ray from `dda` (terrain march) and `mesh_origin` (BVH). `normal`
/// is the surface's, or `None` for a probe, which sees the sun from every
/// side whenever it is above the horizon.
#[allow(clippy::too_many_arguments)]
pub fn point_intervals(
    dda: Vec3,
    mesh_origin: Vec3,
    normal: Option<Vec3>,
    arc: &engine_api::SunArc,
    cache: &BakeHeightCache,
    bvh: &TriangleBvh,
    config: &BakeConfig,
    slots: usize,
) -> [Vec2; MAX_SLOTS] {
    let reach = config.ao_radius * 4.0;
    sweep(
        SWEEP_SAMPLES,
        SWEEP_REFINE,
        slots,
        |t| {
            let d = arc.dir(t);
            d.y > 0.0 && normal.is_none_or(|n| n.dot(d) > 0.0)
        },
        |t| {
            raycast::cast_shadow_ray(
                dda,
                mesh_origin,
                arc.dir(t),
                cache,
                bvh,
                reach,
                config.shadow_steps,
            ) > 0.5
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shadow edge at an arbitrary time is found to within one refinement
    /// step, and the far side of the interval runs to sunset.
    #[test]
    fn the_sweep_refines_a_transition_finely() {
        let edge = 0.3137;
        let got = sweep(32, 6, 2, |_| true, |t| t >= edge);
        let step = 1.0 / (32.0 * 64.0);
        assert!((got[0].x - edge).abs() <= step, "{:?}", got[0]);
        assert_eq!(got[0].y, 1.0);
        assert_eq!(got[1], EMPTY_INTERVAL);
    }

    #[test]
    fn lit_all_day_is_one_whole_interval_and_never_facing_is_none() {
        assert_eq!(sweep(32, 6, 2, |_| true, |_| true)[0], Vec2::new(0.0, 1.0));
        assert_eq!(
            sweep(32, 6, 2, |_| false, |_| true),
            [EMPTY_INTERVAL; MAX_SLOTS]
        );
    }

    /// A pole's shadow crossing at noon splits the day in two.
    #[test]
    fn a_noon_shadow_gives_two_intervals_in_time_order() {
        let got = sweep(32, 6, 2, |_| true, |t| !(0.45..0.55).contains(&t));
        assert!((got[0].x - 0.0).abs() < 1e-6 && (got[0].y - 0.45).abs() < 1e-3);
        assert!((got[1].x - 0.55).abs() < 1e-3 && (got[1].y - 1.0).abs() < 1e-6);
        // With one slot only the longer half survives.
        let one = sweep(32, 6, 1, |_| true, |t| !(0.3..0.4).contains(&t));
        assert!((one[0].x - 0.4).abs() < 1e-3 && one[0].y == 1.0);
        assert_eq!(one[1], EMPTY_INTERVAL);
    }

    /// Times facing away from the sun never add a transition: a wall that
    /// only faces the afternoon sun stores one interval ending at sunset.
    #[test]
    fn facing_away_is_dont_care() {
        let got = sweep(32, 6, 2, |t| t > 0.5, |_| true);
        assert_eq!(got[0], Vec2::new(0.0, 1.0));
    }

    #[test]
    fn keep_longest_works_on_times_too() {
        let kept = keep_longest(vec![(0.0f32, 0.1f32), (0.2, 0.9), (0.95, 1.0)], 2);
        assert_eq!(kept, vec![(0.0, 0.1), (0.2, 0.9)]);
    }
}
