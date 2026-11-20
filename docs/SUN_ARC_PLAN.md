# Sun arc: baked shadows that move through the day

Status: **phases 0–4 implemented (2026-11-20)**; night (phase 5) is out of
scope for now. §12 records what was built where it differs from the plan
below, and why; the earlier sections are kept as the design reasoning.

## 1. The idea

Fix the sun's path across the sky per world: an **arc**, parameterised by a
day fraction `t ∈ [0, 1]` (sunrise → sunset). For every lightmap texel, cast
sun shadow rays at `N` points along the arc (32–64) and record **the times at
which it turns from shaded to lit and back**. At runtime the shader compares
the current `t` against those times.

What makes this better than baking the sun at a few times of day and
cross-fading (`option 1` in the earlier discussion):

- **Shadows slide instead of fading.** Stored per texel and bilinearly
  filtered, the transition time is a smooth *field* across the surface. At
  time `t` the shadow edge is the contour `t_on(x) = t`, and as `t` advances
  that contour moves continuously over the ground. There is no half-dark
  ghost for the toon quantiser to turn into an extra band.
- **The edge stays crisp.** The shader antialiases `t − t_on` with `fwidth`
  exactly as the band edges already are, so the line is ~1 px wide at any
  distance and any time.
- **Storage is fixed.** Two numbers per interval regardless of `N`. `N` only
  costs bake time.

The trade-off: the arc is fixed per world. Changing it means a rebake (the
same as moving the sun today).

## 2. The arc

**As built (phase 0): the arc is defined by the world's noon sun**, and
needs no new stored fields. A symmetric arc has exactly two degrees of
freedom (where it peaks, and how high), and every world already stores a sun
direction, so that direction *is* the noon sun: `EnvironmentData::sun_arc()`
→ `engine_api::SunArc { noon_azimuth, noon_elevation }`. No `world.meta` bump.
The draft's `rise_azimuth` was dropped for `noon_azimuth`: sunrise is always a
quarter turn before it.

```rust
// engine-api/src/sun_arc.rs
pub struct SunArc { pub noon_azimuth: f32, pub noon_elevation: f32 } // degrees
impl SunArc {
    pub fn dir(&self, t: f32) -> Vec3;  // rise·cos(πt) + noon·sin(πt)
    pub fn daylight(&self, t: f32) -> f32; // 0 below ~-1°, 1 above ~6°
}
#[derive(Resource)] pub struct TimeOfDay { pub t: f32 } // default NOON = 0.5
```

`dir(t)` is the great circle through sunrise (on the horizon, a quarter turn
before the noon azimuth), the noon sun and sunset, at constant angular speed.
It is periodic with period 2: `t` outside `[0, 1]` is night, so `[-0.5, 1.5)`
is a full 24 hours. `EnvironmentData::sun_at(t)` gives the direction and the
authored radiance × `daylight(t)`; `ToonLook` (the scene uniform, so toon,
terrain, probes and god rays) and the sky dome both read it. At `NOON` this is
exactly the authored sun, so a world looks as it did before.

**`TimeOfDay` is a plain engine-api resource the engine never advances**
(ABI 21). The editor's Sun section has a preview slider (not saved, no
rebake), and in gameplay a plugin writes it; cafe-sim is meant to drive it.

**Lightmaps are baked at noon.** The inspector's sun angles are now labelled
*noon azimuth / noon elevation*: the same field, now with a meaning for the
rest of the day.

When the arc bake lands, the WGSL bake needs its own copy of `dir(t)`, and a
test must hold it to the Rust one, the way `toon_curve_matches_the_shaders`
does.

## 3. What a texel stores

A second texture alongside the lightmap, the **sun map** (`Rgba16Float`, same
UV, same resolution):

| Channel | Meaning |
|---|---|
| R, G | `t_on₁`, `t_off₁`: the first lit interval |
| B, A | `t_on₂`, `t_off₂`: a second lit interval, or empty |

The sun is visible at `t` when `t_on ≤ t < t_off` for either interval.

- **Lit all day**: `(0, 1)`.
- **Never lit**: an empty interval. *Which* empty interval matters for
  filtering (§6.2). The proposal is `on = off = 0.5`. Bilinear between that and
  a lit neighbour's `(0.3, 0.7)` gives `(0.4, 0.6)`: the lit window shrinks
  towards noon across the texel, which is the edge sliding in the right
  direction.
- **More than two intervals** (dappled light under foliage, a sun moving past
  several window bars): keep the two longest and drop the rest. The bake
  reports how many texels it truncated and the total lit time it lost, so this
  stays measured rather than assumed.

Why f16: 8 bits would give 256 steps across the day, and the edge would visibly
step texel by texel as `t` advances. f16 has ~1/2048 precision near 1.0, finer
than the bake can resolve. The texture goes into the same EXR as extra
channels (`R,G,B,A` lightmap + `on1,off1,on2,off2`). That keeps one file per
texel grid and one load path.

The lightmap's alpha (v14's sun term) becomes unused. `ndotl` moves to the
shader (§5), and visibility lives in the sun map. Alpha stays reserved; §8
proposes a use for it.

## 4. The bake

Per texel, in place of today's single `cast_shadow_ray`:

1. **Coarse sweep.** Cast the shadow ray at `N` uniform times
   `t_k = (k + ½)/N`. This gives a bit string of visibility.
2. **Refine each transition.** Between every pair of samples that disagree,
   bisect with 4–6 extra rays. Transitions are rare, so this is cheap, and it
   brings precision to ~`1/(N·2⁶)` (1/2048–1/4096 at `N` = 32–64), on par
   with f16.
3. **Reduce to at most two intervals** (§3).

`ndotl` is *not* baked. A surface facing away from the sun at noon is facing
it at dawn, and the shader has the normal (§5).

### 4.1 Cost

From CLAUDE.md's CPU breakdown: 329 ns/texel sun, 3347 AO, 2829 bounce, so
~6.5 µs/texel today.

| `N` | sun rays/texel | sun cost | total vs today |
|---|---|---|---|
| 16 + refine | ~20 | ~6.6 µs | ~2× |
| 32 + refine | ~36 | ~12 µs | ~2.8× |
| 64 + refine | ~68 | ~22 µs | ~4.4× |

These are upper bounds. Many sun rays early-out on `BakeHeightCache::max_height`,
and the 329 ns average already includes those. Mitigations if it hurts:

- **Hierarchical sweep:** 16 samples, then densify only around texels or
  intervals where neighbours disagree. This misses an occluder thinner than
  1/16 of the day (a lamp post's shadow at noon). That needs measuring before
  it's adopted.
- **The GPU bake** (§7, phase 2) already parallelises texels, and its cost per
  ray is far lower.

### 4.2 Things the current sun ray gets away with that the arc won't

- **Reach.** The sun DDA marches `ao_radius × 4` (80 m). At low sun, shadows are
  longer than that, so dawn and dusk shadows would be cut off at 80 m. Reach
  should scale with `1 / tan(elevation)`, capped at the bake margin. Shadows
  beyond the region's heightmap cache are lost either way, which is an
  existing limit of the bake region.
- **Grazing rays near the horizon.** These are slow (long marches) and prone to
  acne. Starting the arc's useful range at a small elevation (say 2°) and
  treating `t` outside it as "below horizon" avoids both.

### 4.3 Blur and dilation must change

Both are written for radiance, and neither is right for times:

- **Dilation** takes the per-channel max of neighbours. On `t_on` that picks the
  *latest* sunrise and on `t_off` the latest sunset, which makes shadows bigger
  in the gutter. The sun map needs nearest-texel copy dilation (copy the whole
  texel, never mix channels).
- **Blur.** Blurring transition times is actually desirable where the field is
  continuous: it removes the texel staircase from binary per-texel sampling,
  the same job the blur does for radiance today. It is wrong across
  *topology* changes (a texel with two intervals next to one with one), where
  averaging pairs slot by slot mixes unrelated occluders. The rule: blur a
  texel only over neighbours with the same interval count. This needs a
  test that proves a straight shadow edge stays straight (§9).

## 5. The runtime

`SceneUniform` gains `time: f32` and a sun colour that follows `t` (a gradient
on the arc, authored per world: warm at the ends, white at the peak). `ToonLook`
derives both from `EnvironmentData` + the time of day, as it does the sun today.

The toon and terrain fragments:

```wgsl
let s   = textureSample(sun_map, sun_sampler, in.uv_b);        // uniform control flow
let w   = fwidth(scene.time - s.x) + scene.sun_softness;       // ditto: take it up front
let vis = max(window(scene.time, s.xy, w), window(scene.time, s.zw, w));
let ndl = max(dot(n, scene.sun_dir.xyz), 0.0);
radiance = lm.rgb + scene.sun_rgb.rgb * (ndl * vis);

fn window(t: f32, iv: vec2<f32>, w: f32) -> f32 {
    return saturate((t - iv.x) / w) * saturate((iv.y - t) / w);
}
```

- `fwidth` of the transition time gives a one-pixel edge, independent of how
  fast the shadow is moving. `sun_softness` (time units) is an optional
  penumbra on top.
- Both the sample and `fwidth` must sit in uniform control flow (the WebGPU
  rule in CLAUDE.md), so they go at the top of the fragment, before any
  `source`/`unlit` branch. That needs a `tools/tint-check.mjs` repro once
  written.
- **ndotl from the shader's normal.** Today `ndotl` is baked and blurred with
  everything else. Computed per fragment it follows the sun, so the terminator
  on a rounded object turns through the day as well. That is what makes
  form shading change with time and not only shadows.

`ToonMaterial` and `TerrainMaterial` each gain the sun map binding: an
engine-api ABI bump (21). A material with no sun map, such as an unbaked chunk,
falls back to "lit all day", the same way a missing lightmap falls back to
white.

## 6. Correctness concerns

### 6.1 Filtering is the whole trick, and where it goes wrong

Bilinear filtering of transition times is what makes the edge slide. It also
produces nonsense in two places:

- **Across an empty-interval sentinel.** Handled by choosing a sentinel that
  degrades gracefully (§3). This needs measuring on real scenes, and the
  alternative (fill never-lit texels with the nearest lit neighbour's midpoint)
  is noted as a fallback.
- **Across topology changes.** Two intervals blending into one: slot 2 of one
  texel blends with the "empty" slot 2 of the other. Where the second interval
  is short, the error is a short flicker near the boundary. Measure it before
  designing around it.

### 6.2 Atlas cells (objects)

Object lightmaps are per-triangle atlas cells, and bilinear taps near a cell
edge read the gutter. The nearest-copy dilation (§4.3) is what keeps those
taps sensible. The existing per-triangle `blur_radius` margin of extrapolated
surface (`rasterize_geometry`'s `margin`) extends to the sun map unchanged:
the margin texels are shaded by the same arc sweep.

### 6.3 Chunk seams

Terrain chunks bake with a margin and per-world-texel seeds, so neighbours
agree bit for bit (`neighbouring_chunks_agree_along_their_shared_edge`). The
arc sweep is deterministic (no random seed), so the same property holds. The
test extends to the sun map.

## 7. Things that change with the time of day but aren't the direct sun

| Term | Today | With the arc |
|---|---|---|
| Direct sun | alpha × `sun_rgb` | sun map × runtime `ndotl` × `sun_rgb(t)` |
| Ambient / sky | baked `ambient × ao` in RGB | colour should follow `t`: bake `ao` alone and multiply by `ambient_rgb(t)` at runtime. Needs `ao` in a channel of its own, which is the use proposed for the freed alpha |
| Bounce | baked in RGB under one sun | still frozen. Phase 4: bake at 3–4 key times on the existing low-frequency grid and blend. Bounce varies over metres and minutes, so cross-fading it is invisible, unlike cross-fading shadows |
| Placed lights | baked in RGB | unchanged. Switching lamps on at night needs them in their own channel; out of scope |
| Probes | 1 sun visibility per cell | the same interval pair per cell (`PROBE_FORMAT_VERSION` 15). B-spline filtering of times behaves like bilinear for the purpose of sliding |
| Sky dome | derived from the environment | derived from `t` too; `SkyColors::from_environment` gains the time |

Without phase 4, nights keep daytime bounce: walls glow faintly in the dark.
Until then, the cheap stopgap is to scale bounce by `sun_intensity(t) /
sun_intensity(bake)` at runtime. That's wrong in colour and direction but
right in overall level.

## 8. Proposed texel layout (v15)

| Texture | R | G | B | A |
|---|---|---|---|---|
| lightmap | `bounce + lights` (R) | (G) | (B) | `ao` (multiplied by `ambient_rgb(t)` at runtime) |
| sun map | `t_on₁` | `t_off₁` | `t_on₂` | `t_off₂` |

Both are f16, in one EXR of eight channels. Old worlds need a rebake.

## 9. Phases

0. **Arc + time of day — done (2026-11-20).** `SunArc` + `TimeOfDay`
   (engine-api, ABI 21), the slider, the sun's direction, radiance and the sky
   following `t`. Lightmap alpha became bare visibility (v15) with `ndotl` in
   the shader, so form shading turns with the sun. Shadows stay where they
   were baked at noon. A surface facing away from the noon sun baked as
   shadowed, so it stays dark when the sun comes round to it: the sweep is
   what fixes that. Plus the Tools ▸ Analyse sun arc diagnostic (§11).
1. **CPU bake of intervals + shader.** The arc sweep with refinement, the sun
   map channels, nearest-copy dilation, topology-aware blur, runtime
   reconstruction, and the ABI bump. Terrain and objects.
2. **GPU bake.** The same sweep in `lightmap_bake.wgsl`, with a Rust
   transliteration tested against it.
3. **Probes.** Interval pair per cell; dynamic objects follow the shadows.
4. **Ambient and bounce over time.** `ao` in its own channel; bounce at key
   times.
5. *(Optional)* **Night.** A moon is a second arc and a second sweep (a second
   sun map, or the second interval pair repurposed). Decide after phase 4.

### Tests (in step with each phase)

- `sun_arc_matches_the_shader`: the Rust and WGSL `dir(t)` agree.
- **Brute-force comparison:** analytic scenes (a wall, a pole, a box on a
  plane). Reconstruct `vis(t)` from the stored intervals and compare it with
  1024 direct rays per texel. Report the mean time error and the fraction
  misclassified.
- **A straight edge stays straight:** a wall's shadow on flat ground, sampled at
  several `t`, should be a straight line within half a texel. Run with and
  without blur.
- **Seams:** neighbouring chunks agree along their shared edge, sun map
  included.
- **Truncation is reported:** a synthetic texel with three intervals keeps the
  two longest.

## 10. Open questions

1. **Day length and arc shape.** Is a fixed arc per world acceptable, or do you
   want seasons (which would need a second axis of samples)?
2. **`N`.** The proposal is 32 with refinement, which roughly triples CPU bake
   time. Is that acceptable, or should the hierarchical 16-sample sweep be
   measured first?
3. **Two intervals.** Enough for this art style? Foliage is where it would
   show.
4. **Night.** Moonlight in phase 5, or fade to the ambient alone?
5. **Lamps at night.** Is switching placed lights on and off in scope? It
   would need them in their own channel, so it's cheaper to decide before the
   v15 layout is fixed.

## 11. Measuring what a world needs: Tools ▸ Analyse sun arc

Built with phase 0, so §10's questions about `N` and the slot count get
answered from real worlds rather than guessed. `baking/sun_arc_analysis.rs`.

- **What it runs on.** The bake region and the bake's own inputs: the same
  heightmap cache, occluder BVH (`occluder_bvh`, shared with `run_bake`),
  shadow ray, reach and step count. It needs the running editor because a
  world's occluders only exist once its meshes have loaded; the pure core is
  unit-tested on its own, including one end-to-end scene on real rays.
- **Points.** Terrain on a 0.5 m grid over the region, plus 20 000
  area-weighted points on placed-object triangles (winding normal). Not
  texels: phase 0 has no sun-map atlas to sample, and what's being measured
  is the shadow signal, which doesn't depend on the atlas.
- **The reference.** 512 shadow rays per point along the arc. Times the
  surface faces away from the sun are *don't care* and are filled from their
  neighbours before intervals are counted, since the runtime multiplies by
  `ndotl` and never sees them. The real bake should do the same, so as not to
  spend slots on them.
- **Candidates are simulated, not re-traced.** A sweep of `N` samples reads
  the reference at its own times, and its bisection refinement binary-searches
  the reference between them. That is what a bake at `N` would record, at the
  reference's resolution, and every configuration is scored on the same rays.
- **Error.** Per point, the share of its day's direct-sun energy (`ndotl ×
  daylight`) the candidate gets wrong.
- **Output.** `sun-arc-<commit>-<secs>.md` in the working directory, holding,
  separately for terrain and objects:
  - a histogram of lit intervals per point;
  - the error from keeping 1–4 slots at reference resolution;
  - the error and rays per point for `N` = 8/16/32/64 with 2 slots.

  Also `sun-arc-<commit>-<secs>.exr`: top-down terrain at 7 times of day,
  reference | candidate (32 samples, 2 slots) | difference. Logged on every
  platform; files are native only.
- **Known limit, shared with the bake.** Reach is the bake's 80 m, so long
  dawn and dusk shadows are cut in the reference too (§4.2).

## 12. As built: phases 1–4 (2026-11-20)

The world analysis (§11) on the cafe world settled §10's questions 2 and 3:
terrain is 93% single-interval and **2 slots** leave a 0.03% mean error;
objects are 47% never-lit (interiors, undersides) and need more — 2 slots
left 4% of points over 5% error, **4 slots** 0.1%. **32 samples** with
bisection was within a hair of 64 once the slot count is the limit. Placed
lights stay on all day (question 5); night is left out (question 4).

**Layout (lightmaps v16, `baking/baked.rs`).** Three maps per surface, all in
one multi-layer EXR (one file per lightmap, as before):

| map | terrain | objects | contents |
|---|---|---|---|
| `radiance` | full res | atlas | placed lights' direct light |
| `sun` | ½ res, 1 layer (2 slots) | atlas, 2 layers (4 slots) | `(on, off)` intervals |
| `indirect` | ¼ res, 3 layers | atlas, 3 layers | `(lights_bounce, ao)`, `(sky_bounce, r0)`, `(sun_bounce_mean, r2)` |

This differs from §8's draft in three ways:

- **Separate maps, not two textures of eight channels.** The terms vary at
  very different rates, so terrain stores them at different resolutions:
  ~11 MB of VRAM per chunk against the old 8, where full resolution
  throughout would have been 40.
- **The sun's bounce is three key times stored as one mean colour plus two
  luminance ratios.** The three ratios sum to 3 by construction, so two
  stored numbers give all three. The mean colour stands in for each key's,
  since bounce colour is the albedo of nearby surfaces, which the time of day
  barely changes. That saves two RGBA layers per map.
- **The sun map is not blurred.** Its values are exact per-texel transition
  times that vary smoothly between texels. There is no Monte Carlo noise to
  remove, and bilinear filtering alone makes the edge slide. It is dilated by
  whole-texel copy (`Dilate::Copy`), per §4.3.

**One bounce walk scores every source**: `raycast::compute_indirect_split`
accumulates lights / sky / sun-at-each-key along the same hits, with
`BakeLighting::reemitted` (now returning a `Reemission<K>`) still the one
definition of re-emission. Only the sun's shadow ray is repeated per key. The
WGSL mirrors it as `compute_bounce_split`.

**The sweep** (`sun_sweep.rs`): 32 samples, 6 bisections per transition
(≈ 1/2048 of a day), don't-care where the surface faces away, the longest
`slots` intervals kept. It is shared by terrain, objects and probes; the GPU
mirrors it as `sweep_sun` (`the_shader_sweeps_the_same_arc_as_the_cpu` holds
the arc formula and the slot count together).

**GPU bake (phase 2)**: each terrain chunk is three queued passes
(`gpu::BakePass`, selected by a `pass_mode` uniform), each on its own grid
(`terrain::TerrainGrids`, shared with the CPU path). `GpuBakeAssembly` joins
the three readbacks; the indirect pass writes the raw 16 values, which are
blurred and encoded on the CPU exactly as the CPU path does.

**Probes (phase 3, probes v15)**: sixteen values per probe, which is exactly
the four RGBA volume textures. The L1 part is the sum of three gathers
(lights, sky, sun's noon bounce). The fourth alphas carry the sun's interval
(`c0.a`, `c1.a`), the daylight share of the constant term (`c2.a`) and the
sun's share of that (`c3.a`). The runtime scales the whole L1 by
`1 − day + day·((1 − sun)·sky(t) + sun·daylight(t))`. It is one scale for
every coefficient, which is the approximation that kept it to four textures.

**Runtime (phase 4)**: `scene_baked_radiance` / `scene_sun_window` in
`scene/bindings.wesl`, mirrored by `baked::resolve`. The scene uniform
carries `day = (t, daylight, sky_light, 0)`, the authored ambient and the
bounce key weights (`bounce_key_weights`, computed on the CPU per frame).
The sky term follows `SunArc::sky_light`, which falls to `TWILIGHT_SKY` (0.35)
with the sun on the horizon, and the dome follows it too. Materials gain
`sun_map` / `indirect` (`Option`, the fallback until baked) and
`shading.baked`; an unbaked surface shades flat.

**Not done**: night and a moon (phase 5); reach still the bake's 80 m (§4.2),
so very long dawn shadows are cut; no hierarchical sweep (the full 32 is
affordable: ~35 shadow rays per half-res terrain texel).
