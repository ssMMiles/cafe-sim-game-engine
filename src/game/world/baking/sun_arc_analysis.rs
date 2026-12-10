//! Diagnostic for the sun-arc bake (`docs/archive/SUN_ARC_PLAN.md` §11): **how many
//! lit intervals ("transition slots") a world actually needs**, and how close
//! a given sweep sample count and slot count come to a dense reference.
//!
//! Tools ▸ Analyse sun arc runs it on the current bake region, against the
//! same heightmap cache, occluder BVH and shadow ray the bake uses. Every
//! surface point is swept at [`AnalysisConfig::reference`] times along the
//! world's arc — the "perfect" answer at that resolution — and then every
//! candidate configuration is *simulated from those reference bits* rather
//! than re-traced: a coarse sweep samples the reference at its own times, and
//! its bisection refinement binary-searches the reference between them. That
//! is exactly what a real bake at that sample count would see (up to the
//! reference's resolution), at no extra ray cost, so every configuration is
//! compared on the same rays.
//!
//! Output (native): `sun-arc-<commit>-<secs>.md`, a report of the interval
//! histogram and the error of each configuration, and `sun-arc-<commit>-
//! <secs>.exr`, a top-down view of the terrain at several times of day —
//! reference | candidate | difference. Both go to the working directory like
//! the F9 perf snapshot; the summary is logged on every platform.
//!
//! ## What "error" means
//!
//! Per point, the share of the day's direct sun energy that the candidate gets
//! wrong: `Σ |ref − cand| · w / Σ w` with `w = max(n·sun, 0) × daylight` at
//! each reference time. Times when the surface faces away from the sun are
//! *don't care* — the runtime multiplies visibility by `ndotl`, so whatever
//! is stored there is never seen — and are filled from their neighbours
//! before intervals are counted ([`fill_dont_care`]), which is also what the
//! real bake should do so as not to spend slots on them.

use bevy::prelude::*;
use rayon::prelude::*;

use super::{
    BakeConfig,
    bvh::TriangleBvh,
    raycast::{self, BakeHeightCache},
};
use crate::game::world::terrain::storage::EnvironmentData;

/// Knobs for one analysis run. The defaults take a few seconds natively on a
/// 3×3-chunk region.
#[derive(Clone, Debug)]
pub struct AnalysisConfig {
    /// Reference sweep: shadow rays per point along the arc.
    pub reference: usize,
    /// Terrain sample spacing, metres.
    pub spacing: f32,
    /// Points sampled on placed-object surfaces (area-weighted).
    pub object_points: usize,
    /// Candidate sweep sample counts to simulate.
    pub candidates: Vec<usize>,
    /// Slot counts to evaluate (intervals kept per texel).
    pub max_slots: usize,
    /// The candidate drawn in the preview image: (samples, slots).
    pub preview: (usize, usize),
    /// Times of day drawn in the preview image, one row each.
    pub preview_times: Vec<f32>,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            reference: 512,
            spacing: 0.5,
            object_points: 20_000,
            candidates: vec![8, 16, 32, 64],
            max_slots: 4,
            preview: (32, 2),
            preview_times: vec![0.08, 0.2, 0.35, 0.5, 0.65, 0.8, 0.92],
        }
    }
}

// ============================================================================
// Pure core
// ============================================================================

pub use super::sun_sweep::{fill_dont_care, intervals, keep_longest, to_bits};

/// What a bake sweeping `n` samples with bisection refinement would record,
/// simulated on the reference bits: sample at `n` evenly spaced reference
/// indices; where two neighbouring samples disagree, binary-search the
/// reference between them for the transition; where they agree, assume
/// nothing happened in between (which is how a coarse sweep misses a shadow
/// shorter than its spacing). Returns the bits and the rays it cost.
pub fn simulate_sweep(reference: &[bool], n: usize) -> (Vec<bool>, usize) {
    let len = reference.len();
    let n = n.clamp(1, len);
    let idx: Vec<usize> = (0..n).map(|k| ((2 * k + 1) * len) / (2 * n)).collect();
    let mut out = vec![false; len];
    let mut rays = n;

    // Before the first sample and after the last: hold the edge value.
    out[..idx[0]].fill(reference[idx[0]]);
    out[idx[n - 1]..].fill(reference[idx[n - 1]]);

    for w in idx.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (va, vb) = (reference[a], reference[b]);
        if va == vb {
            out[a..b].fill(va);
            continue;
        }
        // First index in (a, b] whose value is `vb`, by bisection.
        let (mut lo, mut hi) = (a, b);
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            rays += 1;
            if reference[mid] == va {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        out[a..hi].fill(va);
        out[hi..b].fill(vb);
    }
    (out, rays)
}

/// Share of the weighted sun energy `cand` gets wrong against `reference`.
pub fn weighted_error(reference: &[bool], cand: &[bool], weight: &[f32]) -> f32 {
    let (mut wrong, mut total) = (0.0f32, 0.0f32);
    for ((r, c), w) in reference.iter().zip(cand).zip(weight) {
        total += w;
        if r != c {
            wrong += w;
        }
    }
    if total > 0.0 { wrong / total } else { 0.0 }
}

/// Everything measured at one surface point.
#[derive(Clone, Debug, Default)]
pub struct PointResult {
    /// Lit intervals in the reference (after don't-care filling).
    pub intervals: usize,
    /// Error keeping `k` slots at reference resolution, `k = 1..=max_slots`.
    pub slot_error: Vec<f32>,
    /// Per candidate sample count: (error with the preview's slot count, rays).
    pub sweep: Vec<(f32, usize)>,
    /// Per preview time: (reference, candidate) direct sun as `ndotl × vis`.
    pub preview: Vec<(f32, f32)>,
}

/// Analyse one point from a visibility function over reference indices.
/// `visible(j)` is only called where the surface faces the sun.
pub fn analyse_point(
    cfg: &AnalysisConfig,
    weight: &[f32],
    mut visible: impl FnMut(usize) -> bool,
) -> PointResult {
    let len = weight.len();
    let samples: Vec<Option<bool>> = (0..len)
        .map(|j| (weight[j] > 0.0).then(|| visible(j)))
        .collect();
    let reference = fill_dont_care(&samples);
    let iv = intervals(&reference);

    let slot_error = (1..=cfg.max_slots)
        .map(|k| {
            weighted_error(
                &reference,
                &to_bits(&keep_longest(iv.clone(), k), len),
                weight,
            )
        })
        .collect();

    let slots = cfg.preview.1;
    let mut preview_bits = None;
    let sweep = cfg
        .candidates
        .iter()
        .map(|&n| {
            let (bits, rays) = simulate_sweep(&reference, n);
            let kept = to_bits(&keep_longest(intervals(&bits), slots), len);
            let err = weighted_error(&reference, &kept, weight);
            if n == cfg.preview.0 {
                preview_bits = Some(kept);
            }
            (err, rays)
        })
        .collect();

    let cand = preview_bits.unwrap_or_else(|| {
        let (bits, _) = simulate_sweep(&reference, cfg.preview.0);
        to_bits(&keep_longest(intervals(&bits), slots), len)
    });
    let preview = cfg
        .preview_times
        .iter()
        .map(|&t| {
            let j = ((t * len as f32) as usize).min(len - 1);
            let w = weight[j];
            (w * reference[j] as u8 as f32, w * cand[j] as u8 as f32)
        })
        .collect();

    PointResult {
        intervals: iv.len(),
        slot_error,
        sweep,
        preview,
    }
}

// ============================================================================
// Scene driver
// ============================================================================

/// One surface point: where the bake's two ray origins sit and which way it
/// faces. Same construction as the terrain and object bakers.
#[derive(Clone, Copy)]
struct SurfacePoint {
    dda_origin: Vec3,
    mesh_origin: Vec3,
    normal: Vec3,
}

/// The inputs, gathered on the main thread by `run_sun_arc_analysis`.
pub struct AnalysisInput {
    pub env: EnvironmentData,
    pub config: BakeConfig,
    pub cache: BakeHeightCache,
    pub bvh: std::sync::Arc<TriangleBvh>,
    /// World XZ bounds of the bake region.
    pub bounds: (Vec2, Vec2),
    pub analysis: AnalysisConfig,
}

/// The finished analysis.
pub struct AnalysisReport {
    pub markdown: String,
    /// Preview image: width, height and linear RGB texels, row-major.
    pub image: (usize, usize, Vec<Vec3>),
}

pub fn run(input: &AnalysisInput) -> AnalysisReport {
    let cfg = &input.analysis;
    let arc = input.env.sun_arc();
    let len = cfg.reference.max(2);
    let dirs: Vec<Vec3> = (0..len)
        .map(|j| arc.dir((j as f32 + 0.5) / len as f32))
        .collect();
    let daylight: Vec<f32> = (0..len)
        .map(|j| arc.daylight((j as f32 + 0.5) / len as f32))
        .collect();
    let reach = input.config.ao_radius * 4.0;
    let steps = input.config.shadow_steps;
    let (cache, bvh) = (&input.cache, &*input.bvh);

    let analyse = |p: &SurfacePoint| {
        let weight: Vec<f32> = dirs
            .iter()
            .zip(&daylight)
            .map(|(d, day)| p.normal.dot(*d).max(0.0) * day)
            .collect();
        analyse_point(cfg, &weight, |j| {
            raycast::cast_shadow_ray(
                p.dda_origin,
                p.mesh_origin,
                dirs[j],
                cache,
                bvh,
                reach,
                steps,
            ) > 0.5
        })
    };

    // Terrain: a regular grid over the region.
    let (min, max) = input.bounds;
    let spacing = cfg.spacing.max(0.05);
    let gw = ((max.x - min.x) / spacing).floor().max(1.0) as usize;
    let gh = ((max.y - min.y) / spacing).floor().max(1.0) as usize;
    let terrain: Vec<PointResult> = (0..gw * gh)
        .into_par_iter()
        .map(|i| {
            let (x, z) = (
                min.x + (i % gw) as f32 * spacing + spacing * 0.5,
                min.y + (i / gw) as f32 * spacing + spacing * 0.5,
            );
            let surface = Vec3::new(x, cache.sample_height(x, z), z);
            let (normal, _) = cache.sample_normal(x, z);
            analyse(&SurfacePoint {
                dda_origin: surface + Vec3::Y * 0.5,
                mesh_origin: surface + normal * 0.02,
                normal,
            })
        })
        .collect();

    // Objects: area-weighted points on the occluder triangles inside the
    // region (the BVH also holds triangles up to a ray's reach outside it).
    let object_points = sample_triangles(bvh, input.bounds, cfg.object_points);
    let objects: Vec<PointResult> = object_points.par_iter().map(analyse).collect();

    AnalysisReport {
        markdown: format_report(input, gw, gh, &terrain, &objects),
        image: preview_image(cfg, gw, gh, &terrain),
    }
}

/// Deterministic area-weighted samples on the BVH's triangles whose centroid
/// lies inside `bounds`, facing their winding normal (glTF front faces).
fn sample_triangles(bvh: &TriangleBvh, bounds: (Vec2, Vec2), count: usize) -> Vec<SurfacePoint> {
    let tris: Vec<[Vec3; 3]> = bvh
        .tris
        .iter()
        .map(|t| [Vec3::from(t.v0), Vec3::from(t.v1), Vec3::from(t.v2)])
        .filter(|[a, b, c]| {
            let m = (*a + *b + *c) / 3.0;
            m.x >= bounds.0.x && m.z >= bounds.0.y && m.x < bounds.1.x && m.z < bounds.1.y
        })
        .filter(|[a, b, c]| (*b - *a).cross(*c - *a).length_squared() > 1e-12)
        .collect();
    if tris.is_empty() || count == 0 {
        return Vec::new();
    }
    let mut cumulative = Vec::with_capacity(tris.len());
    let mut total = 0.0f32;
    for [a, b, c] in &tris {
        total += (*b - *a).cross(*c - *a).length() * 0.5;
        cumulative.push(total);
    }
    // A fixed low-discrepancy sequence, so two runs on one world agree.
    let r2 = |i: usize| {
        let g: f64 = 1.324_718;
        (
            (0.5 + i as f64 / g).fract() as f32,
            (0.5 + i as f64 / (g * g)).fract() as f32,
        )
    };
    (0..count)
        .map(|i| {
            let pick = ((i as f32 + 0.5) / count as f32) * total;
            let k = cumulative
                .partition_point(|&c| c < pick)
                .min(tris.len() - 1);
            let [a, b, c] = tris[k];
            let (mut u, mut v) = r2(i);
            if u + v > 1.0 {
                (u, v) = (1.0 - u, 1.0 - v);
            }
            let p = a + (b - a) * u + (c - a) * v;
            let normal = (b - a).cross(c - a).normalize();
            // The object baker's origins (`objects::ray_origins`).
            let origin = p + normal * 0.02;
            SurfacePoint {
                dda_origin: origin + Vec3::Y * 0.5,
                mesh_origin: origin,
                normal,
            }
        })
        .collect()
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[((sorted.len() - 1) as f32 * p).round() as usize]
}

/// `| mean | p50 | p95 | p99 | max | >1% | >5% |` cells for a set of errors.
fn error_cells(mut errs: Vec<f32>) -> String {
    errs.sort_by(f32::total_cmp);
    let n = errs.len().max(1) as f32;
    let mean = errs.iter().sum::<f32>() / n;
    let over = |x: f32| 100.0 * errs.iter().filter(|&&e| e > x).count() as f32 / n;
    format!(
        "{:.2}% | {:.2}% | {:.2}% | {:.2}% | {:.1}% | {:.1}% | {:.1}%",
        mean * 100.0,
        percentile(&errs, 0.5) * 100.0,
        percentile(&errs, 0.95) * 100.0,
        percentile(&errs, 0.99) * 100.0,
        errs.last().copied().unwrap_or(0.0) * 100.0,
        over(0.01),
        over(0.05),
    )
}

fn section(out: &mut String, label: &str, cfg: &AnalysisConfig, results: &[PointResult]) {
    use std::fmt::Write;
    let n = results.len();
    let _ = writeln!(out, "\n## {label} ({n} points)\n");
    if n == 0 {
        let _ = writeln!(out, "None in the region.");
        return;
    }

    let _ = writeln!(out, "### Lit intervals per point (reference)\n");
    let _ = writeln!(out, "| intervals | points | share |\n|---|---|---|");
    let mut hist = [0usize; 7];
    for r in results {
        hist[r.intervals.min(6)] += 1;
    }
    for (k, &c) in hist.iter().enumerate() {
        let label = if k == 6 {
            "6+".to_string()
        } else {
            k.to_string()
        };
        let _ = writeln!(
            out,
            "| {label} | {c} | {:.2}% |",
            100.0 * c as f32 / n as f32
        );
    }

    let header = "| mean | p50 | p95 | p99 | max | points >1% | points >5% |";
    let _ = writeln!(
        out,
        "\n### Slots needed (reference resolution, {} samples)\n\n| slots {header}\n|---|---|---|---|---|---|---|---|",
        cfg.reference
    );
    for k in 0..cfg.max_slots {
        let errs = results.iter().map(|r| r.slot_error[k]).collect();
        let _ = writeln!(out, "| {} | {} |", k + 1, error_cells(errs));
    }

    let _ = writeln!(
        out,
        "\n### Sweep sample count ({} slots, bisection refinement)\n\n| samples | rays/point {header}\n|---|---|---|---|---|---|---|---|---|",
        cfg.preview.1
    );
    for (c, &samples) in cfg.candidates.iter().enumerate() {
        let errs = results.iter().map(|r| r.sweep[c].0).collect();
        let rays = results.iter().map(|r| r.sweep[c].1).sum::<usize>() as f32 / n as f32;
        let _ = writeln!(out, "| {samples} | {rays:.1} | {} |", error_cells(errs));
    }
}

fn format_report(
    input: &AnalysisInput,
    gw: usize,
    gh: usize,
    terrain: &[PointResult],
    objects: &[PointResult],
) -> String {
    use std::fmt::Write;
    let cfg = &input.analysis;
    let arc = input.env.sun_arc();
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Sun arc analysis\n\nBuild {}. Arc: noon azimuth {:.1}°, noon elevation {:.1}°. \
         Region x {:.1}..{:.1}, z {:.1}..{:.1} m. Reference {} samples per point; terrain \
         grid {gw}×{gh} at {} m; {} object points. Shadow reach {:.0} m (the bake's), so \
         long shadows near sunrise and sunset are cut there in the reference too.\n\n\
         Error = share of a point's direct-sun energy over the day the candidate gets \
         wrong (times facing away from the sun don't count). See \
         `docs/archive/SUN_ARC_PLAN.md` §11.",
        crate::game::gfx::system_timing::BUILD_COMMIT,
        arc.noon_azimuth,
        arc.noon_elevation,
        input.bounds.0.x,
        input.bounds.1.x,
        input.bounds.0.y,
        input.bounds.1.y,
        cfg.reference,
        cfg.spacing,
        objects.len(),
        input.config.ao_radius * 4.0,
    );
    section(&mut out, "Terrain", cfg, terrain);
    section(&mut out, "Objects", cfg, objects);
    let _ = writeln!(
        out,
        "\n## Preview image\n\nTop-down terrain, x to the right, z down. One row per time of day \
         ({:?}); columns: reference | {} samples, {} slots | difference (red: candidate \
         lit where the reference is shaded, blue: the opposite). Brightness is `ndotl × \
         visibility`.",
        cfg.preview_times, cfg.preview.0, cfg.preview.1
    );
    out
}

/// Rows of `[reference | candidate | difference]` panels, one per time.
fn preview_image(
    cfg: &AnalysisConfig,
    gw: usize,
    gh: usize,
    terrain: &[PointResult],
) -> (usize, usize, Vec<Vec3>) {
    const GAP: usize = 4;
    let rows = cfg.preview_times.len().max(1);
    let (w, h) = (3 * gw + 2 * GAP, rows * gh + (rows - 1) * GAP);
    let mut img = vec![Vec3::splat(0.2); w * h];
    for (row, _) in cfg.preview_times.iter().enumerate() {
        for (i, r) in terrain.iter().enumerate() {
            let Some(&(reference, cand)) = r.preview.get(row) else {
                continue;
            };
            let (x, y) = (i % gw, row * (gh + GAP) + i / gw);
            let diff = cand - reference;
            let panels = [
                Vec3::splat(reference),
                Vec3::splat(cand),
                if diff > 0.0 {
                    Vec3::new(diff, 0.0, 0.0)
                } else {
                    Vec3::new(0.0, 0.0, -diff)
                },
            ];
            for (p, value) in panels.into_iter().enumerate() {
                img[y * w + p * (gw + GAP) + x] = value;
            }
        }
    }
    (w, h, img)
}

/// Write the report and image next to the F9 snapshots. Native only.
#[cfg(not(target_arch = "wasm32"))]
pub fn write_files(report: &AnalysisReport) -> std::io::Result<(String, String)> {
    use exr::prelude::{Encoding, Image as ExrImage, SpecificChannels, WritableImage};
    use half::f16;

    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = format!(
        "sun-arc-{}-{secs}",
        crate::game::gfx::system_timing::BUILD_COMMIT
    );
    let md = format!("{stem}.md");
    std::fs::write(&md, &report.markdown)?;

    let (w, h, texels) = &report.image;
    let exr_path = format!("{stem}.exr");
    let channels = SpecificChannels::rgb(|pos: exr::math::Vec2<usize>| {
        let t = texels[pos.1 * w + pos.0];
        (f16::from_f32(t.x), f16::from_f32(t.y), f16::from_f32(t.z))
    });
    ExrImage::from_encoded_channels((*w, *h), Encoding::SMALL_LOSSLESS, channels)
        .write()
        .to_file(&exr_path)
        .map_err(std::io::Error::other)?;
    Ok((md, exr_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(s: &str) -> Vec<bool> {
        s.chars().map(|c| c == '1').collect()
    }

    #[test]
    fn dont_care_samples_never_add_a_transition() {
        // Shaded, then a stretch facing away, then lit: the gap takes the
        // value before it, so there is one transition, not two.
        let s = [Some(false), None, None, Some(true), None];
        assert_eq!(fill_dont_care(&s), bits("00011"));
        assert_eq!(fill_dont_care(&[None, Some(true)]), bits("11"));
        assert_eq!(fill_dont_care(&[None, None]), bits("00"));
    }

    #[test]
    fn intervals_are_the_lit_runs() {
        assert_eq!(
            intervals(&bits("0110011101")),
            vec![(1, 3), (5, 8), (9, 10)]
        );
        assert_eq!(intervals(&bits("1111")), vec![(0, 4)]);
        assert!(intervals(&bits("000")).is_empty());
    }

    #[test]
    fn keeping_slots_drops_the_shortest_runs_and_keeps_time_order() {
        let iv = intervals(&bits("1100111110001"));
        assert_eq!(keep_longest(iv.clone(), 2), vec![(0, 2), (4, 9)]);
        assert_eq!(keep_longest(iv, 5).len(), 3);
    }

    #[test]
    fn a_sweep_with_refinement_finds_a_single_edge_exactly() {
        // One sunrise-side shadow ending at index 300 of 512.
        let mut reference = vec![false; 512];
        reference[300..].fill(true);
        let (got, rays) = simulate_sweep(&reference, 16);
        assert_eq!(got, reference);
        // 16 samples plus log2(512 / 16) = 5 bisection steps for the one edge.
        assert_eq!(rays, 16 + 5);
    }

    #[test]
    fn a_coarse_sweep_misses_a_shadow_shorter_than_its_spacing() {
        // A lamp post's shadow passing over at noon, 10 of 512 samples wide.
        let mut reference = vec![true; 512];
        reference[250..260].fill(false);
        let (coarse, _) = simulate_sweep(&reference, 8);
        assert!(coarse.iter().all(|&b| b), "8 samples step over it");
        let (fine, _) = simulate_sweep(&reference, 64);
        assert_eq!(
            fine, reference,
            "64 samples land in it and refine both edges"
        );
    }

    #[test]
    fn error_weights_by_sun_energy_and_ignores_the_back_side() {
        let reference = bits("1100");
        let cand = bits("1000");
        // The wrong sample carries a third of the weight.
        let w = [2.0, 1.0, 0.0, 0.0];
        assert!((weighted_error(&reference, &cand, &w) - 1.0 / 3.0).abs() < 1e-6);
        // A disagreement where the surface faces away costs nothing.
        assert_eq!(weighted_error(&bits("1101"), &bits("1100"), &w), 0.0);
    }

    /// End to end on real rays: a point beside a wall on flat ground is lit
    /// in the morning and shaded once the sun passes behind the wall — one
    /// interval, which one slot captures exactly.
    #[test]
    fn a_wall_gives_one_interval_on_real_rays() {
        use crate::game::world::terrain::HeightmapData;
        let mut hm = HeightmapData::new((0.25, 0.25));
        for tx in -200..200 {
            for tz in -200..200 {
                hm.set_tile(tx, tz, 0.0);
            }
        }
        let cache = BakeHeightCache::extract(&hm, -40.0, -40.0, 40.0, 40.0);
        // A 10 m tall wall along z, just to the -x side of the origin.
        let (a, b, c, d) = (
            Vec3::new(-1.0, 0.0, -20.0),
            Vec3::new(-1.0, 0.0, 20.0),
            Vec3::new(-1.0, 10.0, 20.0),
            Vec3::new(-1.0, 10.0, -20.0),
        );
        let bvh = TriangleBvh::build(vec![[a, b, c], [a, c, d]]);
        // Noon azimuth 0 puts sunrise at azimuth -90°, i.e. the sun rises in
        // -x, behind the wall...
        let arc = engine_api::SunArc {
            noon_azimuth: 0.0,
            noon_elevation: 60.0,
        };
        let cfg = AnalysisConfig {
            reference: 256,
            ..default()
        };
        let len = cfg.reference;
        let dirs: Vec<Vec3> = (0..len)
            .map(|j| arc.dir((j as f32 + 0.5) / len as f32))
            .collect();
        let weight: Vec<f32> = dirs.iter().map(|d| d.y.max(0.0)).collect();
        let p = Vec3::ZERO;
        let r = analyse_point(&cfg, &weight, |j| {
            raycast::cast_shadow_ray(
                p + Vec3::Y * 0.5,
                p + Vec3::Y * 0.02,
                dirs[j],
                &cache,
                &bvh,
                80.0,
                64,
            ) > 0.5
        });
        assert_eq!(r.intervals, 1, "{r:?}");
        assert!(r.slot_error[0] < 1e-6);
        // ...so the morning is in shadow and the afternoon lit: the one
        // interval runs to sunset.
        let ray = |t: f32| {
            raycast::cast_shadow_ray(
                p + Vec3::Y * 0.5,
                p + Vec3::Y * 0.02,
                arc.dir(t),
                &cache,
                &bvh,
                80.0,
                64,
            )
        };
        assert_eq!(ray(0.1), 0.0, "morning sun is behind the wall");
        assert_eq!(ray(0.9), 1.0, "afternoon sun is clear");
    }
}
