# Performance review — 2026-12-10

A read-through of the engine for CPU, GPU and memory cost, done alongside
[`ENGINE_GUIDE.md`](ENGINE_GUIDE.md) at `main` `59d0f01`. Companion:
[`REVIEW_BUGS.md`](REVIEW_BUGS.md).

**How to read this.** Every finding here was found by reading the code, not
by running it: the review environment had no GPU, no `sccache` and no nightly
toolchain, so nothing was built or profiled. Numbers marked *estimate* are
arithmetic from the code (vertex layouts, texture sizes, loop bounds);
numbers marked *measured* are quoted from earlier measurements in the docs
named beside them. Before acting on any item, price it with the inspector's
Performance section (A/B, the thread breakdown, the Systems table in a
`cargo run-profiling` build) — `docs/PERFORMANCE.md`.

Ranked by expected payoff against effort.

---

## Summary

| # | Finding | Cost lands on | Effort |
|---|---------|---------------|--------|
| P1 | Terrain never leaves full detail at the default LOD distances | GPU vertex work, every frame | Trivial (a default) |
| P2 | Every terrain LOD is kept twice (main world + GPU), with a dummy UV channel | RAM and VRAM | Small–medium |
| P3 | Baked terrain lighting is ~11 MB of VRAM per chunk | VRAM, web especially | Medium |
| P4 | The editor's cursor ray tests terrain triangles by brute force every frame | Main thread, editor | Small |
| P5 | Any write to `TerrainWorld` refills the whole probe volume and rewrites every terrain material | Main thread + uploads, esp. web | Small |
| P6 | Settings changes rewrite every toon and terrain material; the View menu does it every frame it is open | Main + render thread hitch | Small |
| P7 | `HeightmapData` is a SipHash `HashMap` with one entry per tile, filled unbudgeted on the main thread | Main thread at chunk arrival | Medium |
| P8 | Undo history pins chunks for the whole session | RAM/VRAM while editing big worlds | Small (a cap) |
| P9 | Saves: object files written synchronously on the main thread; terrain always stored as full height grids | Main thread on save; disk | Small |
| P10 | Per-pixel cost is all at native resolution with MSAA ×4 | GPU fill, HiDPI and web | Measure first |
| P11 | Scene-pass extraction rebuilds everything each frame | Render-world CPU at scale | Later |
| P12 | Smaller per-frame churn (hydration retries, blob-shadow writes) | Main thread | Trivial |

What is already in good shape is at the end, so nobody undoes it.

---

## P1. Terrain draws at full detail everywhere

`TerrainLodSettings::default()` (`src/game/world/terrain/lod.rs`) is
`[500, 1000, 2500]` m. The load ring is 4 chunks (±~290 m on an axis,
~400 m to a corner), and chunks unload past 6. So the coarser meshes only
appear on corner chunks lingering near the unload edge; the comment on the
default already says so.

A LOD0 chunk is 256 × 256 vertices, **~130k triangles** plus skirts
(*estimate*: 255² × 2). A 9 × 9 ring is ~10.5M triangles before frustum
culling; with a typical 70° view roughly a third survives, so ~3–4M
triangles a frame of terrain alone. Ground 60 m and 250 m away get the same
0.25 m tessellation.

**Do:** pick defaults inside the ring — something like `[80, 160, 240]` m —
and check for popping. Skirts already hide cracks between LODs. It is a user
setting in `editor_settings.json`, so existing users need their file's
`lod` entry reset (or the default bumped with a version).
**Then:** the LOD check only re-runs after 15 m of camera movement, which is
fine at these distances.

## P2. Terrain meshes are held twice, all four LODs

`terrain/mesh.rs` builds every LOD with
`RenderAssetUsages::MAIN_WORLD | RENDER_WORLD`. Bevy prepares every mesh
asset with `RENDER_WORLD`, used or not, so all four LODs are on the GPU
**and** stay in main-world RAM.

*Estimate* per chunk: positions + normals + UV0 + UV1 = 40 B a vertex;
LOD0 ≈ 2.7 MB vertices + 1.6 MB `u32` indices, all four LODs ≈ **5.6 MB**,
on each side. The resident set is not 81 chunks: with load radius 4 and
unload radius 6, after moving around up to **13 × 13 = 169** chunks stay
loaded — ~0.5–0.95 GB of RAM and the same in VRAM, for terrain geometry.

UV0 is all zeros, present only to satisfy the `VERTEX_UVS_A` shader path
(GRAPHICS.md §7.1): 20% of every terrain vertex.

**Do, in order of ease:**
1. Drop UV0 from terrain meshes and give the terrain pipeline a variant
   without it (terrain has its own pipeline already).
2. Make LOD1–3 `RENDER_WORLD` only. The main-world copy exists for the
   editor's mesh ray casts (P4) and nothing in the bake reads it (the bake
   uses `HeightmapData`).
3. Once P4 is done, LOD0 can be `RENDER_WORLD` only too.
4. Consider tightening the unload radius to 5: the hysteresis is there to
   stop thrashing, and one chunk of it (64 m) is plenty for a camera.

## P3. Baked lighting is the biggest VRAM user

`CLAUDE.md` records ~11 MB of VRAM per baked terrain chunk since lightmaps
v16 (three maps: full-res radiance, half-res sun map, quarter-res indirect —
*measured*, 2026-11-20). A fully baked 9 × 9 ring is ~0.9 GB; at the 169-chunk
worst case of P2, ~1.9 GB. On the web that will not fit on most machines.

**Do:**
- Skip writing (and binding) the radiance layer for chunks with no placed
  light in reach — it is all zeros and falls back to a 1×1 texel. Most open
  terrain has no lamps.
- Revisit the radiance resolution: it is the only full-resolution map, and
  lamp light is soft.
- If that's not enough, stream lightmaps on a smaller radius than geometry
  (distant chunks fall back to flat or to a tiny per-chunk average).

## P4. Editor cursor rays brute-force terrain triangles

Three systems cast a Bevy `MeshRayCast` every frame the cursor is over the
viewport: the Select tool's hover (`PlacedPicker::pick`, `editor/picking.rs`,
**unfiltered**), the Place tool's preview and the Terrain/Paint brush
(`object_placement.rs`, `terrain_edit.rs`, filtered to terrain). Bevy's mesh
ray cast tests every triangle of every mesh whose AABB the ray crosses, in
AABB order, with no acceleration structure. A chunk is ~130k triangles, and a
ray towards the horizon crosses several chunk AABBs before it hits.

**Do:** answer "where does the ray hit the ground" with a heightmap march —
`baking/raycast.rs` already has a DDA over `HeightmapData` — and exclude
terrain chunks from `PlacedPicker`'s ray cast with a filter (it only wants
placed objects; the terrain march gives the occluding distance). This also
unblocks P2's step 3.

## P5. Any write to `TerrainWorld` refills the probe volume

`update_probe_volume` (`world/probe_volume.rs`) treats
`TerrainWorld::is_changed()` as "the environment changed" and enqueues the
whole window: 192 × 48 × 192 ≈ 1.77M cells, drained at 131k cells a frame —
about 14 frames of the full fill budget (*measured* budget: ~1 ms native, a
few ms on the web, `WEB_PROFILING.md`) plus the matching texture uploads.
`sync_palette` likewise rewrites every chunk material's palette uniform on
any change, re-preparing every terrain bind group.

`TerrainWorld` changes for many reasons that are not the environment:
- every save completion (`apply_save_result` writes `chunk_state_map` and
  the chunk index);
- plugin level data being collected on save;
- paint requests and palette edits (legitimate for `sync_palette`, not for
  probes).

**Do:** gate the probe refill on the environment itself — keep the last
`EnvironmentData` (or a hash) in the volume and compare — and move runtime
bookkeeping like `chunk_state_map` out of the change-detected resource (or
write it with `bypass_change_detection`, as `sync_palette` already does for
its own write).

## P6. Settings changes rewrite every material

`sync_lightmap_mode` (`editor/lightmap_toggle.rs`) runs whenever
`UserSettings` changed — which includes F2 (edges), Shift+T (crosshair),
third-person zoom and camera-view toggles, not only Shift+L — and walks
`Assets<ToonMaterial>::iter_mut()` and `Assets<TerrainMaterial>::iter_mut()`.
`iter_mut` marks every material modified, so every material bind group in
the world is re-prepared on the render thread. (It also has a correctness
side, `REVIEW_BUGS.md` B4.)

`sync_terrain_debug_view` does the same for terrain on any change to
`TerrainDebugMode`, and the View menu takes `&mut *panels.terrain_debug`
every frame it is open, which counts as a change: **every terrain material is
re-prepared every frame the View menu is open.**

**Do:** keep the last-applied value in a `Local` and only write when it
differs; write individual materials only when their field differs (compare
via `Assets::get` before `get_mut`, the pattern `resize_render_target`
already uses); read `panels.terrain_debug` immutably and assign only on a
checkbox change.

## P7. `HeightmapData` is a per-tile hash map

`terrain/types.rs`: `HashMap<(i32, i32), f32>` from `std`, so SipHash, one
entry per tile — 65,536 per chunk. Consequences:

- `apply_chunk_to_heightmap` inserts 65k entries per chunk **on the main
  thread** in `launch_chunk_tasks`, for *every* chunk that became ready that
  frame (the 2-per-frame budget only applies to finalising). The initial
  load of a world does dozens in a frame or two.
- Every `get_tile` hashes; `sample_height` does four lookups. The player
  controller, brushes, bake cache extraction and the paint rules all go
  through it.
- Unloading removes 65k keys one by one (and has a correctness bug,
  `REVIEW_BUGS.md` B1).

**Do:** store a dense `Vec<f32>` (or the quantised `u16`s) per chunk in a
`HashMap<(i32, i32), ChunkHeights>`; `get_tile` becomes one small hash plus
an index. Shared edges are simply duplicated per chunk, which also makes B1
impossible. A stop-gap is switching the map to `bevy::platform::collections`'
faster hasher.

## P8. Undo pins chunks for the whole session

`History::pinned` keeps every chunk any transaction refers to resident, and
nothing clears the stacks (by design: they survive saves and world switches,
capped at 200 transactions). Editing across a large world therefore keeps a
growing set of chunks loaded, with their meshes (P2) and lightmaps (P3).

**Do:** cap pinning separately from the history — e.g. pin only chunks
referenced by the last N transactions, and let an undo whose chunk was
unloaded fall back to the existing "skipped, chunk not loaded" notice (or
reload it).

## P9. Saving

- Natively, `save_placed_objects` (`world/objects.rs`) calls `fs::write` for
  each dirty object chunk **inside the system**, on the main thread, while
  terrain saving uses a background task. Move it onto the same task.
- `extract_chunk_data` (`terrain/save.rs`) always writes
  `HeightData::Full` (128 KB of heights per chunk). The `UseBase` / `Delta`
  modes the format supports are never written. Not a frame-time issue, but
  it makes every save and every world zip bigger than it needs to be, and
  re-quantises unchanged heights on each save.

## P10. Per-pixel cost

Not a defect, a budget to watch: the render target is the window's
*physical* size (2.8× the pixels of 1080p on a Retina display, *measured* in
GRAPHICS.md §4), with MSAA ×4 colour, depth and normal attachments, then a
depth copy and two fullscreen passes, the edge pass looping over every MSAA
sample. A probe-lit fragment does 32 trilinear taps (8 per volume texture);
a lightmapped one reads radiance, a sun-map array and an indirect array.

**Do (measure first with A/B):** offer MSAA ×2 on the web; consider running
the atmosphere pass at half resolution; skip the god-ray march when the sun
is behind the camera.

## P11. Scene-pass extraction is rebuilt every frame

`extract_instances` (`gfx/scene_pass/material.rs`) rebuilds every visible
instance from scratch each frame: transform, `Mat3` inverse-transpose, and
an ancestor walk for `OutlineWeight`. `queue_draws` sorts each view's
instances and specialises a pipeline per run (cached, but still a hash
lookup). The opaque layer is not sorted front to back (fine on tile-based
GPUs; desktop GPUs pay overdraw that the old separate prepass used to absorb).
The code already notes "retained maps are the upgrade if the Systems table
ever says otherwise". At today's scene sizes that is right: leave it until a
profile shows it.

## P12. Small per-frame churn

- `hydrate_script_bindings` retries every entity whose plugin isn't loaded,
  every frame, cloning its `ScriptBindings` each time. Cheap per entity; it
  adds up in a world full of objects for a missing plugin. Could skip
  entities until `LoadedPlugins` changes.
- `update_blob_shadow_discs` writes `Transform` and `Visibility` every frame
  for every disc, changed or not, which keeps them in transform propagation
  and visibility work.
- `update_toon_look` is correctly gated; no action.

---

## Already good — keep it

- **Our own scene pass** removed ~1.5 ms a frame of bevy_pbr overhead and a
  second full rasterisation (*measured*, `SCENE_PASS_BASELINE.md` §3.4–3.6).
- **Bevy's empty 3D passes are suppressed**, so they don't load and resolve
  full MSAA attachments for nothing.
- **The probe volume fills incrementally** on a budget; the old full rebuild
  was the web's walking stutter (47–101 ms → ≤4.7 ms, *measured*).
- **Probe-lit pieces share materials** and batch into instanced draws.
- **The scene uniform** makes an environment edit one buffer write.
- **Fixed-step catch-up is capped at 50 ms**, so one hitch doesn't become
  three.
- **The object bake and probe bake are async** and yield on the web.
- **Timestamp queries are refused on Metal**, which stopped a device-lost
  crash during long bakes.

## Known web hitches (from `WEB_PROFILING.md`)

Still open as of that doc: OPFS chunk futures (EXR/probe decode and meshing on
the main thread), avian trimesh collider construction inside a fixed step
(106 ms seen), `apply_object_lightmaps` (71 ms), first egui pass (267 ms).
P2, P3 and P7 all reduce the first of these.
