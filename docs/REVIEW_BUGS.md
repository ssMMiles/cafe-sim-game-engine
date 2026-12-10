# Bug review — 2026-12-10

Correctness problems found while reviewing the engine for
[`ENGINE_GUIDE.md`](ENGINE_GUIDE.md), at `main` `59d0f01`. Companion:
[`REVIEW_PERFORMANCE.md`](REVIEW_PERFORMANCE.md).

**How these were found.** By reading the code; nothing was built, run or
reproduced (the review environment had no GPU and could not build the
project). Each entry names the code path it follows and the scenario that
triggers it, so it can be confirmed with a test or a session before fixing.
Lighting-model defects are tracked in [`LIGHTING.md`](LIGHTING.md) §6 and are
not repeated here.

Severity: **High** = can silently corrupt or lose saved level data in normal
use. **Medium** = wrong behaviour a user will hit, or data loss in a less
common case. **Low** = edge cases, leaks, inconsistencies.

---

## Summary

| # | Severity | Finding |
|---|----------|---------|
| B1 | High | Unloading a chunk wipes the shared edge heights of its still-loaded neighbours; saving a dirty neighbour then writes zeros along its edges |
| B2 | Medium | A save clears the dirty flags before the write; a failed write loses the edit silently |
| B3 | Medium | Saving while a terrain save is in flight writes objects but not `world.meta` |
| B4 | Medium | Shift+L (and any other settings change) overwrites deliberately unlit materials, and misses materials created later |
| B5 | Medium | Level files are written in place, not atomically |
| B6 | Low | Leaving the game from gameplay mode leaves `EditorMode::Gameplay` set for the next session |
| B7 | Low | Cancelled chunk loads leave their heights in `HeightmapData` for good |
| B8 | Low | The blob shadow ignores whether its caster is visible |
| B9 | Low | cafe-sim has no teardown, so its resources outlive it |
| B10 | Low | Nothing advances `TimeOfDay` in gameplay |
| B11 | Low | The player controller integrates in `Update` with the frame's delta |
| — | Docs | Stale comments in code (list at the end) |

---

## B1 (High). Chunk unload wipes neighbours' edge heights

**Where.** `HeightmapData::remove_chunk_tiles`
(`src/game/world/terrain/types.rs`), called from `update_streaming_ring`
(`src/game/world/streaming.rs`) when a chunk unloads.

**What happens.** Chunks are 256 samples wide with a stride of 255, so each
chunk's first and last row and column are *shared* with its neighbours.
`remove_chunk_tiles` removes the inclusive range `start ..= start + 255` on
both axes, i.e. all four shared edges. `HeightmapData` has one entry per
tile, not per chunk, so those tiles are gone for the neighbours too, and
`get_tile` returns 0.0 (flat) for them.

Neighbours of an unloading chunk are routinely still loaded: a chunk unloads
at distance 7 while the chunks one step closer, at distance 6, stay. And a
**dirty** chunk is never unloaded, however far away, while its clean
neighbours are — so every chunk you edit and then fly away from has all four
edges zeroed as its neighbours leave.

**Scenario.** Sculpt a hill in chunk B. Fly more than 7 chunks away. Press
Shift+S. `extract_chunk_data` reads B's heights from `HeightmapData`,
including the zeroed edges, and writes them. On reload B has a trench or wall
along every edge (and the neighbours, read from their own files, disagree
with it along the seam).

Also affected while the edges are missing: `sample_height` (player ground
fallback, brush placement) and anything else reading those tiles.

**Fix.** Remove only the tiles no other *loaded* chunk shares — simplest is
to skip the last row and column unless the neighbour across them is also
unloaded, and likewise the first row and column. Better, store heights per
chunk (`REVIEW_PERFORMANCE.md` P7), which makes the problem impossible.
Worth a regression test: load two adjacent chunks, unload one, assert the
other's edge heights are intact.

## B2 (Medium). Save clears dirty flags before writing

**Where.** `save_terrain` (`terrain/save.rs`) drains
`TerrainChunkRegistry::dirty_chunks` and `save_placed_objects`
(`world/objects.rs`) drains `PlacedObjectRegistry::dirty_chunks` *before*
the files are written. A write that fails is logged
(`Failed to save chunk …`) and the chunk is no longer dirty.

**Consequence.** Streaming only keeps dirty chunks resident, so the chunk can
now unload, and its unsaved edits are gone. The next Shift+S won't retry it
either.

**Fix.** On failure, put the chunk back in the dirty set
(`apply_save_result` already receives the list of chunks that *did* save, so
the difference is known), and surface the failure in the status bar rather
than only the log.

## B3 (Medium). A second save during an in-flight save is half-applied

**Where.** `save_terrain` returns early with "Terrain save already in
progress" if the previous terrain task hasn't finished; `save_placed_objects`
and `collect_plugin_level_data` react to the same message regardless.

**Consequence.** Object files are written but `world.meta` (environment,
plugin data, and `next_entity_id`) isn't. If the app then exits before a
later save, `world.meta` can hold an id counter lower than ids already on
disk. `PlacedObjectRegistry::observe_id` only bumps the counter for chunks that are
*loaded*, so new placements in a later session can reuse an id stored in an
unloaded chunk — two entities with one id, which breaks undo, prefab member
mapping and grouping.

**Fix.** Make save one transaction: either queue the request and run it when
the in-flight save finishes, or have all three systems refuse together
(check `PendingTerrainSave` in `save_placed_objects` too).

## B4 (Medium). Shift+L overwrites deliberately unlit materials

**Where.** `sync_lightmap_mode` (`editor/lightmap_toggle.rs`).

**What happens.** It runs whenever `UserSettings` changed — including F2,
Shift+T, third-person zoom and camera toggles, and the resource's first
frame — and sets `shading.unlit = 1 - use_lightmap` on **every**
`ToonMaterial`. Materials that are unlit on purpose (the sun debug cone in
`world/mod.rs`, cafe-sim's flat swatch tints in `shading::flat`) become lit.
Because they are lightmap-sourced with no bake, the visible change depends on
the world's toon curve: with `white` other than 1 they shift band.

The older half of the issue is still open too (GRAPHICS.md §17): a toon
material created while the unlit view is on starts lit, because the system
only reacts to a settings change.

**Fix.** Make the debug view a scene-uniform flag instead of a per-material
field: one value in `SceneUniform`, read by both shaders alongside the
material's own `unlit`. That fixes both halves and removes the
rewrite-every-material cost (`REVIEW_PERFORMANCE.md` P6). Short of that,
remember the last applied value in a `Local`, act only when `use_lightmap`
itself changes, and leave materials whose `unlit` was set by their creator
alone.

## B5 (Medium). Level files are written in place

**Where.** `save_world`, `save_chunk` (`terrain/storage.rs`),
`save_placed_objects` (`world/objects.rs`), prefab saves
(`world/prefabs.rs`), `NativeStorage::save` (`storage/native.rs`, used by
plugin files), lightmap and probe writers — all `fs::write` straight onto
the final path.

**Consequence.** A crash, kill or full disk mid-write leaves a truncated
file. The frame's CRC catches it on load, but what happens next is lossy: a
bad `.terrain` spawns the chunk flat ("Failed to load terrain … spawning
flat"), a bad `.objects` spawns nothing, and the next save of that chunk
overwrites the file with the flat or empty state. A bad `world.meta` loses
the environment, palette and plugin data at once.

**Fix.** Write to `path.tmp` and `rename` over the target (atomic on every
native filesystem). OPFS has no rename, but writing a new key and swapping a
pointer, or keeping the previous file as `.bak`, gives the same safety on the
web.

## B6 (Low). Gameplay mode leaks into the next session

**Where.** `EditorMode` is a global state that only F1 changes
(`toggle_editor_mode`, `editor/mod.rs`). Nothing resets it on
`OnExit(AppState::InGame)`.

**Scenario.** In gameplay, open cafe-sim's pause menu and choose Exit (it
sets `AppState::MainMenu`). Pick a project again: the session starts in
**Gameplay**, not the documented default Editor — the cursor locks in
`simulation::setup`, and every plugin is activated the moment it loads, in
the same `OnEnter(InGame)` schedule as the world setup with no ordering
between them.

**Fix.** Decide which is intended. If the editor should always come first,
set `EditorMode::Editor` on `OnExit(AppState::InGame)`.

## B7 (Low). Cancelled chunk loads leave heights behind

**Where.** `launch_chunk_tasks` writes a chunk's heights into
`HeightmapData` when it launches its meshing task;
`update_streaming_ring` cancels tasks that fall out of range by dropping
them. The chunk was never added to `StreamingState::loaded`, so it never
goes through the unload path that evicts its tiles.

**Consequence.** 65k orphan entries per cancelled chunk (a memory leak while
flying fast), and height queries there return the stored terrain even though
no chunk is loaded. Harmless visually; worth fixing with B1.

## B8 (Low). Blob shadow ignores caster visibility

**Where.** `update_blob_shadow_discs` (`game/blob_shadow.rs`). Carried over
from GRAPHICS.md §17 #7, still open. In first person the player's mesh is
hidden but its disc is still drawn under the camera. **Fix:** hide the disc
when the caster's `InheritedVisibility` is false.

## B9 (Low). cafe-sim leaves its resources behind

**Where.** `CafeSimPlugin` (`plugins/cafe-sim/src/lib.rs`) has no
`teardown`; `setup` inserts ~25 resources. The host only despawns
`ScriptOwned` entities.

**Consequence.** After leaving gameplay the resources stay in the world
(harmless while the schedule is stopped, since the next `setup` overwrites
them). After a **hot reload** the new dylib's types have new `TypeId`s, so
the old resources can never be overwritten or removed: they accumulate, one
set per reload, with drop glue in leaked code pages. **Fix:** remove them in
`teardown`; consider documenting "remove what you insert" in the
`DynamicPlugin` docs.

## B10 (Low). Nothing drives the time of day in gameplay

`TimeOfDay` defaults to noon and only the inspector's preview slider writes
it (`docs/archive/SUN_ARC_PLAN.md`; CLAUDE.md says cafe-sim "is meant to").
cafe-sim has its own `GameTime` clock and doesn't touch `TimeOfDay`, so the
baked sun arc is never seen in play. Whatever the slider was left at in the
editor carries into gameplay, since the resource isn't reset. Not a bug in
the engine, but the feature is unreachable for players today.

## B11 (Low). Player controller uses the frame delta

`character_physics` runs in `Update` with `Time::delta_secs()`, while avian
steps on the fixed timestep. Acceleration, gravity and jump arcs are
integrated per rendered frame, so they vary slightly with frame rate, and a
long frame can move the capsule far in one sweep. Moving it to the fixed
schedule (with interpolation for the camera) is the conventional fix; low
priority while movement feels right.

---

## Previously reported, re-checked

From GRAPHICS.md §17 (2026-11-04):

| Item | Status |
|------|--------|
| #4 Shift+L misses new toon materials | **Still open** — B4 |
| #5 Terrain LOD > 0 nearly unused | **Still open** — `REVIEW_PERFORMANCE.md` P1 |
| #7 Blob shadow ignores caster visibility | **Still open** — B8 |
| #8 cafe-sim thumbnails use `TonyMcMapface` without LUTs | **Fixed**: both thumbnail rigs use `Tonemapping::Linear` |
| #10 Depth prepass paid even with both post passes off | Superseded: there is no separate prepass; the scene pass copies depth once |

## Stale comments in code

None of these change behaviour; they mislead the next reader.

| Where | Says | Actually |
|-------|------|----------|
| `gfx/scene_pass/mod.rs` module docs | Bevy's `early_prepass` and `main_opaque_pass_3d` "still run" and make the depth copy | Both are suppressed for every view we draw (`suppress_bevy_core3d_phases`); `scene_pass` makes the copy |
| `gfx/scene_pass/mod.rs` (`SceneUniform` docs, `prepare_scene_instances`) and CLAUDE.md | The scene uniform is "64 bytes" | Seven `vec4`s, 112 bytes, since the sun arc |
| `assets/shaders/toon_lighting.wesl` (~line 226) | "one binary sample per 2 m cell" | 1 m since probes v15 |
| `engine-api/src/toon_material.rs` (~line 397) | probe volume "~170 MB in all" of CPU copies | The images are render-world only; no CPU copy is kept |
| `baking/gpu.rs` line 27 | a "Render graph node (`BakeComputeNode`)" | A system; Bevy 0.19 removed the render graph |
| `baking/gpu.rs` line 442 | "Called … only on non-wasm targets" | Called on every target (the GPU bake runs on WebGPU) |
