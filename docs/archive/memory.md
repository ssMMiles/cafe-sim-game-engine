# Memory

## Object Placement System Update - January 2025

Added a feature to cycle through different objects to place in edit mode:

- **New PlacementObjectType enum**: Added to settings.rs with variants: Table, Cooker, Fridge, CuttingBoard
- **Settings Integration**: Added current_placement_object field to UserSettings and cycle_placement_object() method
- **Keybind**: Shift+R cycles through placement objects, displayed in the keybinds UI
- **Object Types**: Currently all use the same table mesh but with different colors:
  - Table: Brown wood (0.6, 0.4, 0.2)
  - Cooker: Bright red (0.9, 0.2, 0.2) with slight metallic finish
  - Fridge: Blue (0.2, 0.4, 0.8) with metallic finish
  - Cutting Board: Green (0.2, 0.8, 0.3)
- **Marker Components**: Added CookerMarker, FridgeMarker, CuttingBoardMarker components for identifying object types
- **Material System**: Updated override_table_materials to override_object_materials to handle all object types

The system is designed to be easily extended - when proper 3D models are available for each object type, only the asset loading in handle_edit_mode_click needs to be updated.

## Green Transparent Placement Preview - January 2025

Added a visual preview system that shows where objects will be placed in edit mode:

- **PlacementPreview Component**: Marks the preview entity
- **PlacementPreviewEntity Resource**: Tracks the current preview entity 
- **Preview Systems**:
  - `setup_placement_preview`: Creates preview entity when entering edit mode
  - `cleanup_placement_preview`: Removes preview when exiting edit mode  
  - `update_placement_preview`: Updates preview position to follow mouse cursor
  - `apply_preview_material`: Applies green transparent material to preview meshes
- **Visual Features**:
  - Green semi-transparent material (50% alpha) for clear preview indication
  - Slightly elevated (+0.05 units) to prevent z-fighting with ground
  - Hidden when no valid placement position available
  - Uses same mesh as actual objects for accurate preview
- **Integration**: Preview position is used by `handle_edit_mode_click` for precise placement alignment
## Level Save System — approved design, October 2026

Design doc: `docs/archive/LEVEL_SAVE_DESIGN.md` (approved 2026-10-21; Phases 0–2 implemented, Phase 3 — cafe-sim migration — outstanding).

Locked decisions, do not reopen:
- Plugin script components go **directly on the placed entity**; the host records the `ComponentId`s a factory inserted (archetype diff) and strips them on plugin unload/reload.
- Script props are a **typed `PropValue` bag**, not opaque bytes.
- Keep the **`.objects`** extension; the record generalises to `PlacedEntityRecord` with a `kind` (Mesh / PointLight / SpotLight / Empty).
- `required_plugins` in `world.meta` **only warns**; never auto-add plugins to the project manifest.

Implementation order: Phase 0 formats (v2 → v3 with legacy parsers) → Phase 1 `ScriptRegistry` + hydration in `engine-api` / `script_host.rs` (bump `ENGINE_SCRIPTS_ABI_VERSION`) → Phase 2 editor → Phase 3 migrate cafe-sim.

### Phase 0 status (formats) — complete

- `.objects` is **v3**: `ChunkObjectsFile.entities: Vec<PlacedEntityRecord>` (was `objects: Vec<PlacedObjectRecord>`), each with a `PlacedKind` (Mesh / PointLight / SpotLight / Empty) and `scripts: Vec<ScriptBindingRecord>`. v2 files read via `objects::legacy` and upgrade in memory.
- `world.meta` is **v3**: adds `environment: EnvironmentData`, `required_plugins`, `plugin_data`. v2 read via `storage::legacy`.
- **The two version constants are now separate**: `CHUNK_FORMAT_VERSION = 2` (`.terrain` payload unchanged) and `WORLD_FORMAT_VERSION = 3`. Don't re-merge them.
- `PlacedObject` component now carries `kind`, `name`, and `scripts` so a load→save round trip can't drop authored data. `save_placed_objects` rebuilds records via `PlacedObject::to_record`.
- One `spawn_entity_record` replaces the old duplicated `spawn_placed_object` / `spawn_chunk_objects` bodies. It does **not** mark the chunk dirty — the editor caller does, so streaming can't dirty a chunk merely by loading it.
- Light markers are immediate-mode `Gizmos` (`draw_light_gizmos`), deliberately **not** child mesh entities: the lightmap baker walks mesh descendants of every `PlacedObject`, so a gizmo mesh would cast baked shadows and get an atlas. Keep it that way.
- `save_terrain` no longer early-returns on an empty dirty set — `world.meta` must be rewritten for environment/plugin-only edits.

Caveat: the v2→v3 readers are validated by synthetic round-trip tests only; this worktree has no `worlds/` data (it's gitignored). Loading the real `cafe` / `default` worlds is still the live check.

Note: `docs/` was removed from `.gitignore` so `docs/archive/LEVEL_SAVE_DESIGN.md` is tracked.

### Phase 1 status (registry + hydration) — complete

- `crates/engine-api/src/script.rs` owns the shared script vocabulary: `ScriptBinding`, `ScriptProp`, `PropValue`, `ScriptBindings` (Component), `PropDef`/`PropDefault`, `ScriptSchema`, `ScriptHydrateFn`, `LevelDataHooks`, `ScriptRegistry`. **engine-api now depends on rkyv** — `ScriptBinding` is simultaneously the runtime component payload and the on-disk record, deliberately one type so the two can't drift.
- `ENGINE_SCRIPTS_ABI_VERSION` is now **3**. Host and plugins must be rebuilt together.
- Hydration lives in `script_host.rs`: `hydrate_script_bindings` snapshots the entity archetype, calls the plugin's `fn` factory, and diffs to learn which `ComponentId`s were inserted; `dehydrate_plugin` removes exactly those via `remove_by_ids`. Called from `unload_one` and `reload_plugin` **before** teardown, while the dylib's drop glue is still mapped.
- `NeedsHydration` is never cleared for a binding whose plugin isn't loaded — that's what lets a plugin added via the pause menu adopt already-spawned entities with no reload.
- `required_plugins` is written as a **union**, not a replacement: only loaded chunks have entities, so replacing would drop dependencies living in streamed-out chunks.
- Plugin level data: `collect_plugin_level_data` (ordered `.before(save_terrain)`) and `apply_plugin_level_data` (keyed on world_id so `switch_world` re-applies).
- 7 hydration tests in `script_host.rs` run with **no dylib** — factories are plain `fn` pointers, so the whole hydrate/dehydrate/reload cycle is unit-testable. Keep it that way.

Gap: nothing can *author* a binding until Phase 2, so `spinner` in `plugins/example` is unit-tested only. The level-data hooks are runtime-testable now (Shift+S, reload world). `example` is not in any project's plugin list — add it via the pause menu to try it.

### Phase 2 status (editor) — complete

- Catalog strip (Tab) now lists `CatalogEntry { name, kind: PlacedKind, preset_script }`: manifest meshes + "Point Light" + "Spot Light" + one preset per plugin script with `default_mesh`. Rebuilt when `ScriptRegistry` changes. Selection is **index-based**, not path-based.
- `PlacementConfig` is `{ kind: PlacedKind, scale, rotation, stamp_script: Option<(plugin, script)> }`. A stamp armed from the **scripts panel** is sticky across mesh changes by design. A stamp armed by selecting a **catalog preset** is not: `scroll_mesh_selector` clears it when you step off that preset onto a plain mesh, otherwise every later rock would also get e.g. a `cafe-shell` binding.
- `PlacedPicker` (`editor/object_placement.rs`) is the one way to find "the placed entity under the crosshair": mesh raycast → root via `InteractableParent`, then ray/sphere fallback for mesh-less kinds. Use it rather than re-implementing raycasts — it's what makes lights deletable/attachable.
- Scripts panel is **K** (cafe-sim owns plain B). Enter = attach, Backspace = detach (Delete still deletes the entity). Status line shows bindings + `(awaiting plugin)`.
- Scale/stamp edits use `bypass_change_detection()` on `PlacementConfig` so they don't trigger `rebuild_preview_on_config_change`; only a `kind` change should rebuild the preview.
- `adjust_camera_distance` (gfx/camera.rs) yields scroll when either `MeshSelectorOpen` or `ScriptPanelOpen` is set.
- Scroll modifiers live in `editor/input.rs` (`ScrollMod` / `scroll_modifier`): none = cycle panel, Shift = scale, **Alt/Option = rotate**. Rotation is *not* on Ctrl — `freecam_movement` (gfx/camera.rs) descends on `ControlLeft`, so Ctrl+Scroll in freecam sank the camera while rotating. Every scroll consumer has its own `MessageReader`, so they must all test the modifier through this module or one notch fires two actions.
- Sun/ambient sliders not implemented (were optional).

End-to-end test recipe: add `example` plugin to a project via the pause menu → Shift+E → Tab, place a rock → K, scroll to `example/spinner`, look at the rock, Enter → it spins. Shift+S, exit, re-enter → still spins (hydrated from disk). Backspace → stops. Place a Point Light from the catalog; Delete it while looking at it.

### Gotcha: `cargo run` does NOT build plugin dylibs

Plugin crates under `plugins/` are workspace members the host does **not** depend on, so `cargo run` / `cargo build` build only `game_engine`. The loader then finds no `lib<name>.dylib` next to the exe and logs a single `warn!`, leaving the script registry empty with no visible explanation. **Always `cargo build --workspace` (or `cargo build -p <plugin>`) before running.**

This bit us once: the scripts panel showed only "No stamp" because no plugin dylib had ever been built in the main checkout. Compounding it, the pause menu's Add Plugin list comes from `discover_plugin_ids()`, which scans plugin **source** dirs — so you can add a plugin that was never compiled and it looks fine.

Mitigations now in place: `LoadedPluginIds` resource (actually-loaded ids, vs `ActiveProject.plugins` which is only declared); the scripts panel shows `empty_reason(...)` in red naming declared-but-unloaded plugins; `try_load_plugin` / `reload_plugin` log how many scripts each plugin registered.

Also fixed: both `reload_plugin` failure paths left `loaded_mtime` stale, so a plugin that failed to prepare or set up was retried **every frame**, copying a fresh `.loaded.N.dylib` each time and re-clearing its registry entries. Both paths now bank `new_mtime`.

## Post-commit review of the level save system — October 2026

A three-way review (persistence, script host, editor) after the v3 landing found real bugs. The **critical four are fixed**:

1. Streaming no longer unloads chunks present in either dirty set (`update_streaming_ring`). Before, Shift+S after walking >6 chunks from an edit rebuilt the chunk file from zero live entities / evicted (0.0) heightmap tiles — wiping objects and flattening terrain on disk. Dirty chunks stay resident until a save drains the dirty sets.
2. (same fix covers terrain and objects)
3. `PlacedObjectRegistry.next_id` is seeded by `seed_placed_ids` (`objects.rs`) from `WorldMetadata::next_entity_id` — a persisted high-water counter written on every save (`save_terrain` maxes it with the registry). This bumped **`WORLD_FORMAT_VERSION` 3 → 4**; v3 was never released and is *rejected* (old test worlds are deleted, not migrated — user's explicit call, a first implementation that scanned all `.objects` files at load was dropped as overcomplicated). Placement stays gated on `registry.ids_seeded` so `alloc_id` can't reuse an id from a not-yet-streamed chunk (which collided `obj_{id}_lightmap.png` and `PropValue::EntityRef`). `seed_placed_ids` keys on `TerrainWorld::is_added()`, NOT on `!ids_seeded` — a lingering old `TerrainWorld` during a world switch must not seed the next world's fresh registry.
4. `run_setup` failure paths now call `abort_failed_setup`: `mem::forget` the dylib (it was **dropped** → `dlclose` → dangling registry fn pointers + unmapped drop glue → segfault), remove the plugin's registry entries, despawn its orphaned `ScriptOwned` entities.

## Smooth toon shadow edges — October 2026

### Root cause: lightmaps were point-sampled

`lib.rs` sets `ImagePlugin::default_nearest()` (deliberate, for the game's pixel-art
look). `LightmapBuffer::into_image()` built images with `Image::new`, which leaves
`sampler: ImageSampler::Default` → resolves to that app-wide default → **Nearest**.
`ToonMaterial`'s `#[texture(100)] #[sampler(101)]` takes the sampler from the image, so
*every* lightmap — terrain CPU/GPU, object bake, both EXR load paths, all five call
sites funnel through `into_image()` — was point-sampled. `textureSample` returned a
piecewise-constant value, so band edges snapped to square texel blocks.

Nothing downstream could compensate, which is why three separate rounds of work barely
moved it: the shader's `fwidth` band AA measures a rate of change that is **zero inside
every texel**; the bake-side blur turns one hard edge into a staircase of flat blocks;
extra resolution just makes the blocks smaller. Tell that the baker always assumed
linear: `uv_unwrap`'s gutter + dilation exist *specifically* to feed bilinear taps at
triangle edges.

Fixed by setting `image.sampler = ImageSampler::linear()` explicitly in `into_image()`.
**Do not** flip the global default — other textures want nearest. Locked in by
`baked_lightmaps_carry_an_explicit_linear_sampler`.

Checked before making the change: object texels use `(px + 0.5) / res` (cell centres,
exactly what bilinear wants); terrain uses `tx / (res - 1)` (inclusive endpoints) against
the sampler's `(tx + 0.5) / res`, which agree at the chunk centre and differ by ≤½ texel
(~3 cm at 1024 over 63.75 m) at the edges. Adjacent chunks clamp to the same baked
boundary value, so linear filtering does **not** open chunk seams.

Still outstanding: `camera.rs:67` renders the scene to a fixed 1920×1080 target with
`ImageSampler::nearest()` ("for pixelated look") and blits it to the window, so on a
HiDPI display everything is re-quantised to that grid and point-upscaled. Deliberate art
direction; user wants to revisit it after the scene looks right at full res.

### Secondary: two problems that were real but not the cause

Both of these were genuine defects and both are fixed, but neither produced a visible
improvement on its own — the nearest sampler above was masking them. They only start
paying off now that the lightmap is interpolated.

1. **`toon_band` was a hard `floor(v * 5) / 5`.** A hard threshold on a bilinearly
   filtered texture traces a contour reconstructed at *texel* granularity, which then
   aliases against the pixel grid. Resolution only shrinks the steps — there is always
   exactly one texel of staircase, so it never goes away. Fixed for good by ramping the
   band boundary across `fwidth` of the banded coordinate: a ~1-screen-pixel transition
   independent of lightmap resolution, surface size, and distance. Flat regions have
   `fwidth ≈ 0` so the banded look is untouched. The `if (band <= TOON_FLOOR)` was a
   second hard threshold and is now a `smoothstep` cross-fade.
   - `toon_band`/`toon_shade`/`luminance` are **duplicated verbatim** in
     `toon_lighting.wgsl` and `terrain_toon.wgsl`. There is no shared WGSL import module
     in this project (no `#define_import_path` anywhere; shaders are referenced by asset
     path), so they must be kept in step by hand or terrain and objects disagree where
     they meet.
   - Validate WGSL edits without running the app: extract the functions into a standalone
     file with a dummy `@fragment` entry point and run them through `naga` 27 (the version
     in `Cargo.lock`) from a scratch crate. Catches syntax *and* the uniform-control-flow
     rule that `fwidth` depends on.
2. **Object lightmaps got no blur at all** while terrain got `blur_radius: 4`, so 16-ray
   AO variance landed straight on the band edges as speckle. `LightmapBuffer::blur_cells`
   now blurs objects, confined to each triangle's atlas cell (atlas neighbours are *not*
   surface neighbours — a plain blur smears unrelated triangles together) and masked to
   covered texels (the gutter is empty until dilation runs, so averaging it in would draw
   a dark rim around every triangle). Radius capped at `cell/4`.

## Object lightmap bake performance — October 2026

Terrain already bakes on the GPU (`baking/gpu.rs` + `lightmap_bake.wgsl`); only
**placed objects** are CPU-bound. They were also single-threaded, where the CPU
*terrain* path has always been `into_par_iter()` (`terrain.rs:66`) — objects just
never got it.

`baking/objects.rs` is now split into `rasterize_geometry` (serial, cheap, pure
interpolation → `Vec<Option<TexelGeom>>`) and `shade_geometry` (`par_iter`, where
all the rays are). `BakeStats` prints per-pass timings and coverage at the end of
each bake; per-sub-mesh detail is at `debug` level.

The split is deliberately the same shape the GPU path needs: `TexelGeom` is the
g-buffer it would upload, since the CPU object loop and the compute shader's
`main()` differ *only* in how a texel derives its world position and normal —
everything after that is the same already-written WGSL. See
`docs/archive/GPU_OBJECT_BAKE_PLAN.md`.

Two things to remember if stage 2 happens: objects pass the **same origin twice**
to `cast_shadow_ray` (terrain lifts its DDA origin 0.5 up so the coarse march
can't re-hit the ground it left), and objects take **no bounce term**. Get either
wrong and objects shade differently from the terrain they stand on.

**Measuring immediately found that shading was not the bottleneck.** First real
bake: shade 0.46s, blur+dilate **2.66s**. Cause: `dilate_passes_for_atlas` sized
the pass count to fill the whole atlas gutter — 94 passes for a two-triangle mesh
in a 1024² atlas, ~900M neighbour tests and a GB of cloning. The premise was
wrong: the gutter is *separation* (dead space so one triangle's filtering can't
reach another's texels), and the shader only samples inside a triangle, where a
bilinear tap reaches **one** texel out. So dilation needs a small constant, which
is what `BakeConfig::dilate_passes` already was. Deleted the derived version.

Consequence: a GPU object bake is now poor value — ~0.46s of a ~0.6s bake, against
a permanent fourth copy of the lighting model (the CPU path can't be retired; WASM
has no compute).

The frame stall (bake ran inline in `Update`) is fixed **without** the GPU, via
`AsyncComputeTaskPool`:
- `collect_object_bake_jobs` (main world) — must be here: unwraps meshes mutating
  `Assets<Mesh>`, `unique_material` can *add* an asset, heightmap is a resource.
- `run_object_bake_jobs` (task) — touches **no** ECS. Rasterise → shade → blur →
  dilate → EXR.
- `apply_object_bake` (main world) — `images.add` + bind to the material.

Jobs carry a `MeshSnapshot` (mesh arrays, a few KB) not the rasterised g-buffer
(~40 MB per 1024² atlas), so rasterisation runs inside the task. One task for the
whole pass → a single `ObjectBakeTask` slot makes "already running" trivial, and
dropping it on `OnExit(AppState::InGame)` cancels the bake.

## Plugin ↔ level-entity ownership — October 2026

See `docs/PLUGIN_LEVEL_ENTITY_CONTRACT.md`. Short version: the engine cleans up
exactly two things — entities tagged `ScriptOwned`, and components a *script
factory* inserted (recorded by archetype diff across the `hydrate` call). Anything
a plugin **system** does to a level entity it didn't spawn is invisible to both and
survives unload forever. Not a UAF — unloaded dylibs are `mem::forget`'d so drop
glue stays mapped — but a leak, and the level stays visibly mutated.

- Asset defaults belong in the asset. `Cafe.gltf` now carries its own materials
  (brick `KHR_texture_transform` tiling + tinted floor); `ConvertToToon` clones the
  whole glTF `StandardMaterial`, so textures/`uv_transform` survive into the toon
  material and the shell looks right in the **editor** with cafe-sim stopped.
  `dress_cafe_shell` is deleted. Bevy 0.18 reads glTF samplers → `ImageAddressMode`
  and `KHR_texture_transform` → `StandardMaterial::uv_transform`; `baseColorFactor`
  is **linear** (`Color::linear_rgba`), and glTF defaults metallic/roughness to 1.0,
  so set `metallicFactor: 0.0` explicitly.
- A "have I processed this entity" latch goes in a `Local`, never a marker component
  on the level entity — the `PluginSchedule` is dropped on teardown so `Local`s die
  with it. Plugin-private *resources* are NOT swept by `run_teardown`.
- `Cafe.gltf` is hand-edited JSON now. Re-exporting from Blender will drop the
  materials unless they're authored there too. `Cafe.glb` sits alongside and is stale.
- Brick tiling lives in each wall material's `KHR_texture_transform.scale`: 35×6 on the
  long walls, 21×6 on the short ones (~1.7 tiles/m, square bricks on both). Integers so
  the pattern lands flush at the wall edges rather than wrapping mid-brick.

### Deferred findings (known, not yet fixed)

- **Archetype-diff sharing**: if two bindings' factories insert the same component, only the first records it; detaching the first strips it from under the second. A factory that *replaces* a pre-existing component records nothing.
- **No tracked-insert API** for plugin systems that must write to a level entity (rule 4 of the ownership contract), and **no detector** for violations. Deferred until a second real case appears; `dress_cafe_shell` was the only one and it's gone.
- **Object bake still runs inline in `Update`**, so Shift+B stalls the frame no matter how fast shading gets. Only the GPU path (async readback) fixes that — see `docs/archive/GPU_OBJECT_BAKE_PLAN.md` stage 2, not started.
- **Uniform atlas cells waste a cuboid's budget**: a wall is 12 triangles, two of them big faces and ten slivers down its thickness, yet every cell is sized for the biggest. The cafe's front wall lands at ~2.7 texels/m where its floor gets 7.0. Fixing it properly means area-proportional cells (rectangle packing), not a uniform grid.
- **`PlacedPicker` picks through occluders** (`editor/object_placement.rs`): non-placed ray hits (terrain, walls) are skipped instead of terminating the ray — Delete/attach can act on hidden entities. Ray should stop at first hit of any kind.
- **Stale armed stamp**: `PlacementConfig.stamp_script` is never cleared on plugin unload; panel shows "No stamp" while the status line and placements still use the stale stamp, seeding bindings with *empty* props (schema lookup falls back to default).
- **Catalog highlight vs `config.kind` divergence** after registry-change rebuilds (`mesh_selector.rs` — `config.kind` only corrected when `manifest_changed`).
- **Edit mode + terrain-sculpt both active**: every LMB sculpt stroke also places an object (`handle_edit_mode_click` doesn't check the terrain-edit flag).
- Lower: dirty sets `drain()`ed before I/O (failed write loses dirtiness); `collect_plugin_level_data` not ordered after the Shift+S trigger (one-frame window); camera zoom eats a frame of leftover panel scroll (`camera.rs` reader not drained while inactive); `last_saved` always written 0; unresolvable `NeedsHydration` entities re-scanned every frame (perf only); reload-failure leaves plugin listed as loaded but inert (log-only); `AppliedPluginData` skips re-apply on same-world reload.

## Editor controls overhaul, phase 1 — October 2026

Multi-phase rework of the editor controls (user-driven; phases agreed up front).
Done in phase 1:

- **One bottom "Tool" tab** (`ui/tool_panel.rs`) replaced the Place/Terrain tabs;
  it dispatches to the active tool's settings body (`place.rs` / `terrain.rs`,
  headers stripped — the panel follows the tool, so their "switch to this tool"
  buttons were dead). Select shows nothing *by user decision* ("revisit later").
  `EditorTab::{Place,Terrain}` → `EditorTab::Tool`.
- **Selection/hover boxes are Select-tool-only**: `draw_selection_gizmos` and
  `update_hover` gained `run_if(in_state(EditorTool::Select))`; `clear_hover` runs
  on `OnExit(Select)` so a stale hover box can't linger. `Selection.hovered`'s only
  consumer is the gizmo drawer, so this was safe.
- **FlyLock** (`editor/camera.rs`): a button overlaid in the viewport tab's top-right
  corner locks the cursor and enables RMB-free WASD/QE flight (MacBook trackpad pain).
  Implementation: the viewport tab ORs it into `ViewportInput::look_active`, so the
  fly camera, `sync_look_cursor` and `pointer_free()` all work unchanged; `clicked_px`
  is suppressed while locked (frozen hidden cursor must not select/place); scroll uses
  `hovered || look` because the frozen egui pointer can sit over the overlay. While
  locked only a passive "Flying — Esc exits" text is painted — a live button could be
  re-clicked by a stray LMB at the frozen pointer position. Esc releases it *first* in
  `escape_cancels`' back-out chain; `release_fly_lock` also runs on `OnExit(Editor)`.
  The user explicitly chose a **button over double-click** (double-click's first click
  would fire tools/selection).
- `ActiveControls::rows(flying: bool)` takes the flag as an argument: `editor_ui`
  already holds `ResMut<FlyLock>` through `Panels`, and a `Res<FlyLock>` inside
  `ActiveControls` was a B0002 conflict — caught by
  `editor_systems_have_disjoint_parameters`, which is why that test exists.

Agreed for later phases (user-confirmed decisions):
- Terrain: move `brush_radius` out of `UserSettings` into `BrushSettings` (ABI bump),
  add intensity/radius/falloff settings + flatten/smooth modes.
- Select: hand-rolled XYZ translate arrows, rotation arcs while **Ctrl** held (Ctrl is
  free in Select; the Ctrl=lower conflict is Terrain-only). No third-party gizmo crate
  (bevy_egui 0.39 pinning). Drag state goes in its own resource, never in
  `ViewportInput` (rebuilt every egui pass); writes go through `PlacedEdited{Transform}`.

## Editor controls overhaul, phases 2+3 — October 2026

Both remaining phases landed together (terrain brush expansion + transform gizmo).

**Terrain brush (`terrain_edit.rs`)**
- `brush_radius` moved from `UserSettings` (engine-api) into `BrushSettings`;
  `ENGINE_SCRIPTS_ABI_VERSION` **5 → 6** — host and plugin dylibs must be rebuilt
  together (`cargo build --workspace`).
- `BrushSettings { mode, radius, strength, falloff }`. `BrushMode::{Sculpt, Flatten,
  Smooth}`. Falloff is "fraction of the radius that fades": weight 1 inside the flat
  core, smoothstep to 0 at the rim (`brush_weight`); default 1.0 ≈ the old full-radius
  fade. `strength` doubles as the per-second cap for flatten/smooth
  (`delta.clamp(±strength·weight·dt)`), so all modes share one meaning of strength.
- Flatten targets `TerrainBrushHit.flatten_target`, sampled under the cursor when the
  stroke begins (`!was_painting`) — a moving brush spreads one plateau instead of
  chasing its own output. Smooth averages a 3×3 from a **snapshot** of the brush
  region (+1 margin) taken before any write that frame. Unchanged tiles are skipped
  (no chunk dirtying when flatten has converged). The brush preview also draws a
  gizmo ring where the falloff starts.

**Transform gizmo (`editor/gizmo.rs`)**
- Select tool: world-axis XYZ arrows (translate); holding **Ctrl** swaps to rotation
  arcs live. Screen-constant sizing from camera distance. Hand-rolled math:
  `axis_ray_param` (closest-point between lines) for translate, plane-crossing +
  `signed_angle` for rotate. `EditorGizmoGroup` config group: line width 3,
  `depth_bias = -1` (handles draw through geometry).
- `GizmoInteraction { hovered, drag, cancel_requested }` resource. The update system
  is **chained before `select_on_click`**, which gained `.and(gizmo_pointer_free)` so
  a handle click never (de)selects. Drag writes `Transform` + `PlacedEdited` per
  frame (group member deltas stay correct); drag survives the ray dropping out
  (LMB-held is the authority); drag end on release keeps the transform; **Esc**
  sets `cancel_requested` (slotted into `escape_cancels` after fly lock, before
  grab) and the gizmo system restores the drag's start transform. `reset_gizmo` on
  `OnExit(Select)` so stale hover can't suppress clicks on re-entry.
- `ActiveControls::rows(flying, brush_mode)` — brush mode passed as an argument for
  the same B0002 reason as `flying` (Panels holds `ResMut<BrushSettings>`).
  Terrain hint rows are per-mode (`Ctx::TerrainSculpt/Flatten/Smooth` + shared
  `Ctx::Terrain` for `[ / ]`).

## Bevy 0.18 → 0.20 upgrade — October 2026

Plan + outcome record: `docs/archive/BEVY_0_20_UPGRADE_PLAN.md` (§8 = Phase 1 / 0.19,
§9 = Phase 2+3 / 0.20). **All phases landed 2026-10-27** and were visually
verified by the user. The engine is on bevy 0.20.0 / avian3d 0.8.0 /
bevy_egui 0.43.1 / egui_dock 0.21.1 / egui 0.36.2 / wgpu+naga 30 / wesl 0.6.

- **The invariant for the editor chrome deps is "bevy_egui and egui_dock agree
  on the egui minor"**, not any specific version — that is what to check when
  bumping. The editor builds one root `egui::Ui` per pass
  (`Ui::new(ctx, id, UiBuilder::new())`, defaults to background layer +
  `content_rect`) and threads it through `Panel::top/bottom(..).show(&mut root)`
  and `DockArea::show_inside(&mut root)`. There is no `Context`-based panel API
  any more; `Window` still takes `&Context`.
- **Shaders are WESL.** `import bevy_pbr::render::forward_io::VertexOutput;`,
  module paths mirror crate file layout (`bevy_pbr::render::*`,
  `bevy_pbr::prepass::io`, `bevy_pbr::deferred::functions::deferred_output`),
  `@if(DEF)`/`@else` attach to exactly one declaration/import/statement (so a
  multi-statement conditional branch is written as repeated `@if` lines, the
  way `bevy_pbr/render/pbr.wesl` does), bind group index is
  `@group(constants::MATERIAL_BIND_GROUP)`. Plain WGSL with no directives still
  loads — `lightmap_bake.wgsl` stays `.wgsl` and the `naga` dev-dep must track
  wgpu's major (30 now) for its validation test. The authoritative reference
  for any shader question is the `.wesl` sources in the `bevy_pbr` crate under
  `~/.cargo/registry`, not memory.
- **Render passes are systems.** `post_process.rs`: `Core3d` schedule,
  `Core3dSystems::PostProcess`, `.after(tonemapping)`, pipeline specialized per
  view on `ExtractedView::target_format` via `Variants`/`Specializer` (model:
  `bevy_core_pipeline::fullscreen_material`). `baking/gpu.rs`: compute dispatch
  is a system in the surviving `RenderGraph` *schedule*,
  `RenderGraphSystems::Render`. `ExtractComponentPlugin::<T>` is a
  `bevy_render` alias that already names `RenderApp`; only the derive needs
  `#[extract_app(RenderApp)]`.
- **bevy_ui buttons (0.20 model):** `ui_widgets::Button` + picking
  `Hovered::default()` on the entity (Hovered is only maintained where it is
  present; nodes are pickable by default, no `Pickable` needed). Handlers poll
  `Query<&Marker, Added<Pressed>>` — fires on pointer-down, the same timing the
  old `Changed<Interaction>`/`Pressed` pattern had. `update_interactive_visuals`
  (engine `src/ui/widgets.rs`, duplicated in cafe-sim `ui.rs`) recolours only
  changed entities (`Changed<Hovered>` ∪ `Added<Pressed>` ∪
  `RemovedComponents<Pressed>`) because UI rendering is retained. The old
  `Interaction` enum and `ui::widget::Button` are deprecated aliases being
  removed after 0.20 — never reintroduce them.
- `Tonemapping::Linear` on the game camera, not `None` (0.20 made `None` a
  full passthrough that drops the negative-channel clamp ahead of the 5-band
  quantiser). `#![recursion_limit = "256"]` on `game_engine_lib` and
  `engine_api` is load-bearing (trait-solver overflow, scheduled to become a
  hard error). `ENGINE_SCRIPTS_ABI_VERSION` is 7.
- Behaviour deliberately *not* changed in the migration: button activation
  stays press-down (bevy's own `ui_widgets::Button` convention is release via
  `Activate`); `clear_just_pressed(MouseButton::Left)` calls in cafe-sim
  handlers were left in place.
- **The tree is clippy-clean as of 2026-10-27** (`cargo clippy --workspace
  --all-targets`, 0 warnings) — keep it that way. `too_many_arguments` and
  `type_complexity` are allowed **crate-wide** in `src/lib.rs` and
  `plugins/cafe-sim/src/lib.rs` with a comment explaining why (Bevy system
  signatures *are* their dependency lists); don't re-add per-function
  `#[allow]`s for them, 23 of those were removed. Two deliberate local allows
  remain, both documented at the site: `excessive_precision` on the f16
  packing test (the long literals are exact binary boundary values and the
  digits are the documentation) and `dead_code` on `storage/native.rs` +
  `StorageError` (the native half of a platform abstraction whose only live
  callers are wasm-gated — not actually dead).
- **`src/game/gfx/outline.rs` is an inert stub.** It was built on
  `bevy_mod_outline`; that dep is gone and every `OutlineVolume` insert is
  commented out, so `update_outline` (registered in `gfx/mod.rs`, runs every
  frame) walks entity hierarchies to no effect and `Shift+O` toggles a setting
  nothing reads. Flagged to the user 2026-10-27, left in place as scaffolding.
  Delete the module and its two registrations if no replacement is coming.
- **Process:** this worktree gets reset between sessions. Uncommitted work is
  destroyed — Phase 2 had to be redone once for exactly this reason. Commit
  each chunk as soon as it is green.

## WASM parity: toon shader crashed WebGPU on mesh placement — October 2026

Symptom: web build opened the editor and terrain editing worked, but placing a mesh
crashed to black with `[Invalid ShaderModule] … While validating fragment stage …
CreateRenderPipeline("pbr_opaque_mesh_pipeline")`. Terrain survived because its
material never defines `VERTEX_UVS_A`; the first placed mesh compiled the
`@if(VERTEX_UVS_A)` base-colour-texture branch of `toon_lighting.wesl` for the
first time.

Root cause: that branch tested `pbr_input.material.flags`. `pbr_input` is a `var`
initialised from `pbr_input_from_vertex_output(in, is_front, …)`, i.e. from
non-uniform fragment inputs, and WGSL's uniformity analysis keeps a `var`
dependent on its old value across partial field assignments. So the `if` was
non-uniform control flow and the `textureSampleBias` inside it is a hard error in
Tint: `'textureSampleBias' must only be called from uniform control flow …
builtin 'front' of 'fragment' may be non-uniform`. naga never flags it:
`naga/src/valid/analyzer.rs` has `const DISABLE_UNIFORMITY_REQ_FOR_FRAGMENT_STAGE:
bool = true;` (still so in naga 30), so **native can never catch this class of
bug** — the earlier note above about naga catching the `fwidth` uniformity rule is
wrong for fragment stages. Fix: `let material_flags = pbr_bindings::material.flags;`
and branch on that — exactly what bevy's `pbr_fragment.wesl` does.

Reproduced the Tint error and verified the fix without the app, using headless
Chrome over the DevTools protocol (plain `--dump-dom` snapshots the DOM before the
WebGPU promises settle, and `navigator.gpu` is undefined on `about:blank` — you
must navigate to a `file://` page first):

```
chrome --headless=new --user-data-dir=/tmp/p --remote-debugging-port=9333 \
       --enable-unsafe-webgpu --ignore-gpu-blocklist about:blank
# node ≥22 (built-in WebSocket): GET http://127.0.0.1:9333/json → page.webSocketDebuggerUrl,
# Page.navigate {url:"file:///tmp/blank.html"}, then Runtime.evaluate with
# awaitPromise:true on an async IIFE that does requestAdapter → requestDevice →
# createShaderModule({code}) → getCompilationInfo() and returns the messages.
```

Feed it a reduced WGSL that mirrors the suspicious structure (the full composed
WESL isn't dumpable from bevy). The real adapter works in headless mode on macOS;
the swiftshader flags do not.

That loop is now `tools/tint-check.mjs` (node 22+, Chrome; `CHROME_PATH` to
override). `node tools/tint-check.mjs a.wgsl b.wgsl`, or WGSL on stdin; exits
non-zero if Tint reports an error.

**Why there is no `cargo test` for this.** The tool needs WGSL, but our shaders
are WESL and only become WGSL inside bevy's `ShaderCache`, which drives
`wesl::compile` through a private `ShaderResolver` over shader sources embedded
in bevy_pbr/bevy_render via `load_shader_library!`. Reproducing that outside a
running `App` means re-implementing the resolver; the alternative, hand-written
stubs for the bevy declarations we import, drifts against bevy and would give
false confidence. Considered and rejected 2026-10-27 — revisit if bevy ever
exposes composed WGSL (or capture real composed output via `WGPU_TRACE` from a
native run and check that in as fixtures).

## Lightmaps on WASM: OPFS storage + CPU bake performance — October 2026

### OPFS

Lightmaps were the last level data still going through `std::fs`, so on the web
every bake write failed silently and every read was `#[cfg]`'d out to `None`.
Fixed by splitting the EXR *codec* from the *transport*:
`LightmapBuffer::{to_exr_bytes, from_exr_bytes}` are shared, `save_exr`/`load_exr`
are thin native wrappers, and `store_lightmap()` picks the backend (sync write
natively — still inside the bake task so encoding stays off the main thread — or
a `spawn_local` OPFS save on wasm).

Addressing needs two namespaces because OPFS has no world *directory*:
`terrain_lightmap_key` / `object_lightmap_key` mirror the path builders under the
`worlds/{id}` prefix the chunk save/load already used, and `*_location()` picks
one so call sites need no `#[cfg]`. `opfs_keys_match_the_native_file_names` pins
both to the same file name — a world baked on one platform must stay readable on
the other.

Reads follow the streamer's existing shape: chunk lightmap *bytes* land in a
third pending slot next to terrain and objects, then decode inside the compute
task exactly as the native path decodes the file. Object lightmaps needed a
fetch/apply split (OPFS is async); the material-claiming rules live in one shared
`apply_lightmap_sources` so the platforms can't drift.

Still native-only: the inspector's "has a baked lightmap" hint — a synchronous
`.exists()` with no cheap async equivalent.

### Bake performance

**Measured first** (`cargo test --release terrain_bake_cost_breakdown -- --ignored
--nocapture`, in `raycast.rs`). Per texel, before: sun 329 ns, **AO 3347 ns**,
**bounce 2829 ns** → 6.5 µs/texel → 6.8 s per 1024² chunk → **61 s for a 3×3
region single-threaded**. The sharp term everyone assumes is expensive, the sun
shadow, was 5%.

Two fixes, in order of preference:

1. **Exact** — `BakeHeightCache::max_height` + `above_terrain()`. A ray with
   `dir.y >= 0` whose sample clears the tallest tile can never be occluded by
   terrain again, so the march breaks instead of running all 32/64 steps. AO
   benefits most (hemisphere rays point up). 6505 → 1917 ns, **3.4×, zero
   quality change**. Applied to sun, AO, bounce and local-light marches.
2. **Approximate** — `BakeConfig::cpu_lowfreq_downsample` (default 4). AO and
   bounce are evaluated on a grid 4× coarser and bilinearly interpolated; sun and
   local-light shadows stay per-texel. Justification: `blur_radius: 4` at 16
   texels/m already smears the finished lightmap over ~25 cm, so per-texel AO
   detail was being computed and then destroyed. 12.3× on top → **39× overall**,
   3×3 region ≈ 1.6 s.

Set `cpu_lowfreq_downsample: 1` for texel-exact parity with the GPU path, which
does neither (it is already fast; the lighting *model* is unchanged either way —
only the sampling density of two low-frequency terms differs).

After both, AO is still 80% of what remains, split 1088 ns terrain marching /
538 ns BVH traversal. A sphere-prune ("is any triangle within `ao_radius`?")
would cut the BVH half, but post-downsample it is ~34 ns/texel — not worth it.

### The wasm elephant

`rayon` falls back to a **single-threaded** pool on `wasm32-unknown-unknown`
(rayon-core documents this: `std::thread` returns `Unsupported`, and rather than
panic it configures a fallback), so every `into_par_iter` in the bakers is serial
on the web. Worse, bevy's wasm `TaskPool::spawn` is `wasm_bindgen_futures::spawn_local`
(`single_threaded_task_pool.rs`), so `AsyncComputeTaskPool` does **not** take the
bake off the main thread — the tab is frozen for its whole duration. The 39×
makes that ~1.6 s instead of ~61 s, but it is still a freeze. Fixing it properly
needs `wasm-bindgen-rayon` (cross-origin isolation headers) or a bake that yields
between chunks. Not attempted.

## WASM: GPU bake on WebGPU, and projects in OPFS — October 2026

### The GPU bake was gated on `cfg(not(wasm32))` for no real reason

WebGPU has compute shaders, and the terrain bake fits well inside its
guaranteed limits: 5 storage buffers of the 8 guaranteed, a 16×16 workgroup at
the 256-invocation cap, an 8 MB output buffer against a 128 MiB binding cap.
Bevy's `GpuReadbackPlugin` is registered unconditionally and maps with an async
callback (`map_async`), never a blocking poll, so readback works there as-is.
Removing the gate is most of the fix for the web bake freezing the tab.

**Gate on capability, not target.** One wasm binary gets compute on WebGPU and
not on a WebGL2 fallback, knowable only once the adapter exists.
`gpu::GpuBakeSupported` is an `Arc<AtomicBool>` inserted into both the main app
and the render app (the adapter lives only in the latter), set at
`RenderStartup`. The check copies **both halves** of bevy's own
(`batching::gpu_preprocessing`): the `DownlevelFlags::COMPUTE_SHADERS` flag
*and* `device.limits().max_compute_workgroup_storage_size != 0`, because the
WebGL2 downlevel limit set simulates missing compute by zeroing every
`max_compute_*` while still reporting the flag. Defaults to `false` so a bake
fired before `RenderStartup` falls back rather than dispatching into a pipeline
that may not exist.

`save_exr` is gone — `store_lightmap` duplicated it exactly once the GPU path
switched over.

**Bug introduced and fixed in the same session, worth remembering.** Before the
change, `run_bake`'s terrain phase was `#[cfg(not(wasm32))] if use_gpu { … }
else { cpu }` followed by a *separate* `#[cfg(wasm32)]` unconditional CPU call —
because the whole if/else vanished on wasm. Removing the gate from the if/else
without deleting that second block made wasm run **both** paths: the full CPU
bake (freezing the tab, the exact thing being fixed) and then the GPU bake
overwriting its output. The giveaway in the log is
`terrain.rs: Baked terrain lightmap for chunk (x, y)` (CPU) and
`gpu.rs: GPU bake complete for terrain chunk (x, y)` for the same chunks in one
pass. Only one of those two lines should appear per bake. When un-`cfg`-ing a
branch, check for the sibling block that existed *because* it was `cfg`'d.

Still CPU on every platform: the **object** bake. On wasm that means it is
still serial and still on the main thread.

### Projects and worlds now persist in OPFS

Two symptoms, one cause: `write_manifest` and project discovery were
native-only, so the browser refused to create projects outright, and a world
created in the editor was appended to `ActiveProject.worlds` in memory and
never written — it vanished on refresh. World *content* was never the problem;
`bootstrap.rs` and `terrain/save.rs` already had OPFS paths for `world.meta`.

- `write_manifest` is now one function for both platforms returning
  `Result<(), String>`: a real synchronous write natively, a `spawn_local` OPFS
  save on wasm. **On wasm `Ok` does not mean durably stored** — it is
  fire-and-forget, so the rollback-on-failure in `EditorAction::CreateWorld`
  only ever fires natively.
- Discovery on wasm is an async scan of `projects/*/project.toml` in OPFS.
  `populate_registry` seeds a fallback project synchronously so the menu is
  never empty, then `poll_project_discovery` swaps in the real list if the scan
  finds anything. The fallback is deliberately *not* written to storage; the
  first edit persists it.
- The main menu is built once on `OnEnter(MenuScreen::Main)`, so it needed
  `rebuild_main_menu_on_registry_change` — the async list routinely lands after
  the menu already exists. It skips when the screen query is empty, because on
  the frame `setup_main_menu` runs its spawn is still a queued command and a
  rebuild would duplicate the whole screen.

Manifest round-trip is covered by tests (including quote/backslash escaping in
user-entered names) — on wasm that serialize/parse pair is the only thing
between "created a project" and "still there after a refresh".

## Terrain lightmap seams at chunk edges + Windows thumbnail dropouts — October 2026

**Shadow "line break" around spawn.** Stored lightmaps were checked by stitching the EXRs
(a scratch exr→png tool; `exrheader` is on this machine, no Python EXR libs). Shadows
*matched* across x=0 / z=0 in flat regions, but in the steep gradient next to spawn the
z=0 seam had a 0.093 → 0.112 step (~20%). Cause: `LightmapBuffer::blur` is per chunk,
so its window clamps at the chunk edge and biases each side towards its own edge texel,
in opposite directions. The 5-band quantiser turns that into band edges that jump along
the seam wherever a shadow or light falloff crosses chunks — and spawn is the corner of
four chunks, which is why it looked origin-specific. Fix: `ChunkBakeGrid` (bake
`blur_radius` extra texels per side, blur, crop), positions/seeds keyed by *world* texel
index, cache grown by the margin → seam texels are bit-identical (test in terrain.rs).
Note a residual, pre-existing asymmetry: secondary rays (bounce hit → shadow ray) can
run past one chunk's cache but not the neighbour's; it did not show up in the test.
Things ruled out while looking: heightmap/GPU `floor` for negative tiles (fine), per-strip
uniforms (one buffer per strip, fine), chunk transforms, mesh UV1.

**Thumbnails blank on the Windows box, varying by mesh.** The rig rendered for a fixed 2
frames; a mesh whose material needed a *new pipeline variant* (async compile — slow on
DX12) or whose textures hadn't uploaded is simply skipped those frames, so the cached
image was the clear colour. Metal compiles fast enough to hide it. Fix: wait for
`is_loaded_with_dependencies` on each `WorldAssetRoot`, then keep rendering until a
`Readback::texture` of the target (needs `COPY_SRC`) shows ≥1% non-background pixels,
plus 2 grace frames; 600-frame timeout caches whatever is there with a warning.
`on_thumbnail_readback` is a global observer gated on the rig's current readback entity.

## egui glyphs rendered as boxes on every platform — October 2026

egui rasterises its own embedded fonts, so this was never a platform problem. The
proportional family falls back Ubuntu-Light → NotoEmoji → emoji-icon-font; none has the
geometric-shapes block, and egui's replacement glyph is `◻` — literally the "empty square"
the user saw. Hack (bundled, monospace family only) has the whole block, so `install_fonts`
in `editor/ui/mod.rs` inserts "Hack" at index 1 of the proportional chain (ahead of the
emoji fonts so ○/▣ come from one face too). `✦` is in *no* bundled font → lights use `◉`.
Checking coverage: `Font::has_glyph` is a false negative for everything Hack owns once
Hack is in the chain (it compares against the face that owns `◻`, now Hack) — use
`Font::characters()` (the test does). Scratch tool: `/tmp/exrseam/src/bin/glyphs.rs`
(ttf-parser) prints per-font coverage of a glyph list; fonts live in
`~/.cargo/registry/src/*/epaint_default_fonts-0.36.2/fonts`.

## Baked lighting review + dynamic lighting (probes, blob shadows) — October 2026

Full write-ups: `docs/LIGHTING.md` (reference + review) and
`docs/archive/DYNAMIC_LIGHTING_PLAN.md` (investigation + as-built design). Things
worth remembering that aren't obvious from the code:

- **The toon band bug was a transfer-function problem, not a bake problem.**
  Bands over `[0, 1]` with a 0.18 floor glued underneath made the two darkest
  outputs 0.18 and 0.20, and the hue-preserving rescale tracked colour
  continuously — so a point light in shade *tinted* the shadow without
  brightening it. The floor cross-fade was also non-monotonic (a 26% dark
  dip, one pixel wide, along every shadow edge). Bands now span
  `[TOON_FLOOR, 1]` and the hue mix is between equal-luminance values.
  Diagnose this class of thing by tabulating the shader's transfer function
  before touching the baker.
- **Bevy's `IrradianceVolume` is `cfg!(not(target_arch = "wasm32"))`** —
  off on WebGPU too, and `pub(crate)`. Don't re-investigate it.
- **`WEBGL2` is a compile-time cfg; `webgpu` wins if both features are on.**
  One wasm binary cannot serve both. We build `webgpu` only and WebGL2 is
  not a target (decided 2026-10-28).
- **An L1 probe cannot hold a bright lobe plus a dim opposite term.** A sun
  lobe peaking at L in front is −L/2 behind and cancelled ~90% of the ground
  bounce under the probe (a test caught it). The sun is stored as a
  visibility scalar and evaluated exactly in the shader instead.
- **Bevy rewrites a same-shaped `Image` in place** (`GpuImage::prepare_asset`
  → `write_texture` when descriptor matches and usage has `COPY_DST`), so a
  fixed-size texture shared by every material can be refilled without any
  bind-group churn. The probe volume relies on this; the textures must be
  `MAIN_WORLD | RENDER_WORLD` or `images.get_mut` finds nothing to rewrite.
- **Bevy systems take at most 16 parameters.** `run_bake` hit it; the fix was
  a `SystemParam` bundle (`BakeTasks`), not fewer resources.
- The lightmap's alpha channel is still unused (written as constant 1.0).
  Storing the baked `ndotl * shadow` there is the enabler for any future
  runtime shadow that should subtract only the sun term (plan §5).

### DynamicLit on placed entities (scripts) — 2026-10-30

A script that moves its placed entity marks it by inserting
`engine_api::DynamicLit` in its hydrate factory (`example`'s spinner does) —
being hydrated, the host strips it on detach/unload automatically. Two host
pieces make the marker reliable:

- **`sync_dynamic_lit_source` (gltf_loading.rs)** rewrites
  `shading.source` on the sub-mesh materials under a root whose `DynamicLit`
  toggled *after* `on_scene_ready` already converted the scene (hydration
  landing late, inspector attach/detach, hot-reload). Editor-mode-only by
  decision (authoring traffic; gameplay converts with the marker hydrated).
  Known gap, accepted: a removal while in Gameplay mode is missed
  (`RemovedComponents` buffers two frames) — e.g. removing a plugin from the
  project mid-session leaves that instance probe-lit until it respawns.
- **`is_static_scenery` (baking/bvh.rs)** treats `DynamicLit` anywhere on the
  ancestry path as disqualifying, and it wins over `PlacedObject` /
  `RigidBody::Static` on the same entity — so a scripted placed entity casts
  no baked shadow (BVH feeds sun, AO and bounce rays on both CPU and GPU
  paths).

Not done (deliberately): a `DynamicLit` placed object still gets
`NeedsObjectLightmaps` (its lightmap is baked then ignored — wasted bake
time, nothing more) and keeps its `RigidBody::Static` trimesh collider even
though the script rotates the transform.

### Script schema editor metadata (ABI 9) — 2026-10-30

`ScriptSchema::display_name` + `PropDef {label, doc, range, speed}` — const
builders, optional, editor falls back to raw names/generic widgets. The
inspector's Scripts section keys its egui ids on the stable `plugin/script`
string (never the display name), the attach picker and catalog presets show
titles with the machine id as hover text. The inspector's Lighting section
now says when a mesh is `DynamicLit` (probe-lit, no lightmap, no baked
shadow) instead of reporting lightmap-file state; `Panels.dynamic_lit` is a
`Query<Has<DynamicLit>>` (archetype-only, so it can't conflict with the
mutable `placed` query). Per Miles (2026-10-30) the Lighting section is a
single `Lighting: Dynamic/Baked` line for meshes — no explanation, no bake
button in the inspector (bake lives in the menu / Shift+B; stale state in
the status bar).

### Gotcha: egui_dock split fractions are the left/top child's share

`split_left/right/below(parent, fraction, tabs)` store `fraction`
verbatim into the split node, and rendering gives the **left/top child**
`fraction` of the rect (`midpoint = min + size * fraction`,
dock_area/show/mod.rs). egui_dock's own doc comment ("how much of the
parent's area the old node will occupy") is only true for
`split_right`/`split_below`, where the old node *is* the left/top child —
for `split_left`/`split_above` the **new** tabs land there, so the number
is the new strip's share. The original default passed 0.82 to
`split_left` believing old-keeps, i.e. an 82%-wide outliner.
`the_default_layout_matches_the_curated_one` (ui/layout.rs) pins the
correct interpretation; the default fractions are transcribed from
Miles's hand-arranged editor_settings.json (2026-10-30).

### Dock layout persistence — 2026-10-30

`editor/ui/layout.rs`: the dock layout persists to a user-level
`editor_settings.json` (gitignored; cwd on native, OPFS key on web),
deliberately not tied to any project. JSON on purpose: an `EditorTab`
rename makes the file fail to parse and the default layout take over.
Saves are debounced to 1 s (serialize + string-compare against the disk
copy) and flushed on `OnExit(AppState::InGame)`; writes on web are
fire-and-forget like prefabs/manifests. This pulled `serde` + `serde_json`
in as direct deps and turned on `egui_dock/serde`. The file is a struct
(`EditorSettingsFile { dock }`) so future user-level editor settings can
join as `#[serde(default)]` fields.

## cafe-sim anchored to the shell prefab + plugin lighting investigation — October 2026

- `assets/prefabs/cafe-shell.prefab` was **generated programmatically** (group
  root "Cafe Shell"; member "Shell" = `cafe-sim/Cafe.gltf#Scene0` + `cafe-shell`
  binding at the root's origin; member "Player Spawn" = Empty + `spawn-point`
  binding at local (0, 0, 7.5), identity rotation = facing −Z into the room).
  Written with a throwaway ignored test calling `serialize_prefab`; adjust it in
  the editor (Apply to prefab) rather than by hand. The cafe world (`worlds/cafe`)
  had **no shell placed at all** at the time (only trees, rocks, one group, one
  point light at (−15, 0.85, 8.9)) — the old origin fallback hid that.
- The plugin keys off hydrated markers (`CafeShell`, `CafeSpawnPoint`), never the
  prefab: plugins can't see `PlacedObject`/`PrefabInstanceData` (host-only), and
  the ownership contract's rule 3 (script factory inserts) is the mechanism that
  gets cleaned up on unload. Deliberately **no** engine-api "prefab instance"
  marker was added.
- `CafeAnchor { origin, shell: Option<Entity> }`; `is_resolved()` gates New/Load
  Game in the cafe main menu (status line under the title, `sync_shell_status`)
  and the slot picker backs out to the menu if the shell vanished meanwhile. Why:
  `apply_save` expands saved furniture from grid cells against the anchor at that
  instant — starting unresolved would scatter the cafe around the world origin.
- `sync_cafe_anchor` is chained **before** `apply_phase_transitions` so entering
  `Playing` seats the player against this frame's anchor. Seating sets both
  `PlayerCamera.yaw` and the camera `Transform.rotation` — the look system only
  rewrites the rotation on mouse motion. Yaw convention: `atan2(−fwd.x, −fwd.z)`
  matches `Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0)`.
- `spawn-point` has no default mesh on purpose (an Empty never reaches a bake or
  a collider), so it is *not* a catalog preset: place an Empty, attach in the
  inspector. Empties have no viewport gizmo yet — the outliner is how you find one.
- The furniture grid is **in shell-local space and measured from the shell**
  (2026-10-31, second pass). `CafeAnchor` = shell `GlobalTransform` + `FloorPlan`
  {centre, width, depth} in shell-local units. Facts that drove the design:
  `Cafe.gltf` has a node `Floor` — a unit quad on a node scaled `[10,1,6]`, i.e.
  exactly the 20×12 that used to be `CAFE_WIDTH`/`CAFE_DEPTH` — so the grid is
  derivable, and `cafe_scene::measure_floor` derives it. Bevy's glTF loader names
  the *node* entity from the node (`"Floor"`) and the *primitive* entity
  `"{mesh}.{material}"` (`"Floor.Cafe Floor"`), so the match covers both and takes
  the subtree; `Aabb` is baked onto mesh entities by the loader itself (not
  `calculate_bounds`), so it is there as soon as the scene instance spawns.
  Measuring `shell_inv * mesh_global` makes the plan independent of the shell's
  own placement, and both transforms being one frame stale cancels out.
  `cells_across` rounds **down** with a 1e-3 epsilon — a 20-unit floor measured
  through two matrices comes back 19.999998, and rounding up would overhang.
  Cells are 1 *local* unit so saved cell indices survive a rescale.
- **Two height conventions** in that grid, and picking the wrong one is the easy
  bug: `to_world` (shell-local, scales — drinks on counters) vs `above_floor`
  (world metres along the floor normal — customers/staff, who are the size of the
  engine-spawned player and so do *not* scale with the shell). Movement uses
  `step_along_floor`, projecting onto the floor plane rather than stepping in
  world XZ, which is what makes a rotated shell work.
- Gotcha: `Quat::angle_between` uses glam's `acos_approx`, only ~1e-3 accurate
  near zero — a test asserting `< 1e-4` fails on quaternions that match to 1 ulp.
  Compare rotated basis vectors instead.
- Lighting investigation for plugin-spawned objects: `docs/archive/PLUGIN_LIGHTING_PLAN.md`.
  Headline facts verified in bevy 0.20 source: `ToonMaterial` has no `#[bindless]`,
  and `combined_bind_group::bindless_slot_count` needs *both* halves bindless, so
  every `ExtendedMaterial<StandardMaterial, ToonMaterial>` is its own bind group
  and its own `Opaque3dBatchSetKey` — `convert_to_toon_recursive` making one
  material per mesh entity means one draw per sub-mesh. `ConvertToToon` and
  `on_scene_ready` are host-private and the observer is attached **per entity**
  (`spawn_interactable_scene`, the player, editor previews), so a plugin's
  `WorldAssetRoot` scene can't get converted today at all.
- Implemented 2026-10-31 (`docs/archive/PLUGIN_LIGHTING_PLAN.md` header has the as-built
  summary). Decisions: ABI 10 yes, blob shadows no (also not on characters),
  dedupe lightmapped conversions no. The trap found while doing it: once probe-lit
  materials are shared, `sync_dynamic_lit_source` must **copy** the material
  with the new `source` and rebind, never `get_mut` — a write in place flips
  every sharer (test `toggling_dynamic_lit_rebinds_a_converted_scenes_source`
  has a bystander for exactly this). cafe-sim's `PaintMaterial` grew a
  `PaintShading { Pbr, ProbeLit }`: the ghost (alpha 0.55) and the thumbnail
  rig (own light, private layer) must stay PBR — toon forces opaque, and a
  probe-lit thumbnail at y=−5000-ish would sample an unbaked volume.
- Bindless: `TEXTURE_BINDING_ARRAY`/`BUFFER_BINDING_ARRAY` are documented
  "native only" in wgpu-types 27, so WebGPU never gets bevy's bindless path;
  making `ToonMaterial` bindless would only merge draws on native and needs
  the shader forked behind `@if(BINDLESS)` like `pbr_fragment.wesl`. Deferred.

## Why the cafe interior's baked shadows looked like nonsense — 31 October 2026

Diagnosed from the user's own bake, not from reading code: dump the EXRs with
the `dump_lightmap` ignored test (`LIGHTMAP=<path> ... -- --ignored
--nocapture`, plus `BANDS=1` / `CROP=x,y,w`). Two separate causes, and the
second is the bigger one:

- **`compute_ao` never rotated its hemisphere sample set** (fixed, lightmap
  v9). `compute_indirect_bounce` did, and in `terrain.rs` the seed was even
  computed one line *below* the AO call. A fixed 16-direction set is a
  quadrature, not noise: its error is smooth in position so the bake's blur
  cannot remove it. Measured against a 512-ray reference, blurred: mean error
  0.0159 fixed vs 0.0028 rotated. **A roughness metric shows nothing** — both
  are smooth after blurring — which is how I first talked myself out of the
  fix. Only an accuracy comparison against a reference catches it.
- **Interiors get `ambient × ao` and nothing else**: only terrain re-emits
  bounce, so inside a closed shell every bounce ray is absorbed. AO on a 3 m
  room's floor is ~0.22. The cafe floor's baked median was 0.193 and
  `toon_band` splits its **input** at 0.2/0.4/0.6/0.8 — so the first band
  boundary ran straight through the middle of the floor and its contour
  wandered on sampling bias. Not shadows: the iso-line of a flat, unlit field.
  Open; see LIGHTING.md §7.10.
- Gotcha worth keeping: the toon band numbers quoted everywhere (0.18, 0.34,
  0.51, 0.67, 0.84) are the **output** levels after remapping to
  `[TOON_FLOOR, 1]`. The thresholds a lightmap value is compared against are
  plain fifths: 0.2, 0.4, 0.6, 0.8.

## Scenery re-emits bounce; why the cafe furniture was flat — 31 October 2026

Lightmap v10. Two sites had the same gap, and the *second* is the one that
mattered for the visible symptom:

- `compute_indirect_bounce` ended a path at the first scenery hit
  (`bvh.occluded(..) => break`). Only terrain re-emitted, so an enclosed
  interior received no indirect light at all.
- **`ProbeContext::shade` returned a flat `ambient_rgb * 0.5` for any scenery
  hit** — ignoring the surface's normal and whether the sun reached it.
  Indoors nearly every probe ray hits the building, so the gathered
  environment was the same constant in every direction, and **an L1 fit of a
  constant has no directional term** (`s1 = s2 = s3 = 0`). `probe_radiance`
  then returns the same value for every normal, so probe-lit objects render
  identically whichever way they face. That — not the lightmap bake — is why
  the cafe furniture looked flat. Worth remembering: furniture spawned by
  cafe-sim is `DynamicLit`, so the object *bake* never touches it; chase the
  probe path for anything dynamic.

Both now shade a scenery hit like a terrain hit, against the triangle's own
geometric normal from the new `TriangleBvh::nearest_hit_normal` (winding is
not trusted — the side the ray arrives from is the front). WGSL mirrors it.
Still missing: re-emission carries sun and sky but **not** placed lights, so a
sealed room the daylight never reaches remains flat (LIGHTING.md 7.12).

Process notes worth keeping:

- A regression test for this class must be checked against the *old* code.
  My first probe test passed with the constant restored — the room I built
  was open to sky and terrain, which supplied the directionality by
  themselves. Testing `scenery_radiance` directly (sunlit face vs shaded
  face) discriminates; the whole-probe test did not.
- **`BakeUniformsData` and the shader's `BakeUniforms` must be the same
  size.** I removed a `_pad1` from the Rust side and not the WGSL, which
  would have made the GPU read 160 bytes from a 144-byte binding. Neither the
  vec4-alignment test nor the naga validation test catches that; there is now
  `bake_uniforms_match_the_shader_struct`, which reads the struct's span out
  of the parsed module.
- Re-measured for the GPU question (`interior_bake_cost`, ignored test):
  indoors, per texel, sun 57 ns / AO 1919 ns / bounce 1917 ns. Scenery
  re-emission roughly doubles interior bounce. The cafe shell's ~528k covered
  texels are ~2.1 s of CPU work, spread over cores by rayon and already off
  the main thread. **The GPU port is still not the lever**: AO + bounce are
  98.5% of the cost, and the terrain bake's coarse-grid trick was wrongly
  ruled out for objects — "atlas cells aren't spatially coherent" is true
  *between* cells and false *within* one, and each cell is a single triangle
  mapped linearly (the cafe floor's is 256x256 texels over 20x12 m). A
  per-cell coarse lattice is ~10x for a few lines. See GPU_OBJECT_BAKE_PLAN.md.

## Lights bounce; the object atlas got a bake margin — 31 October 2026 (v11)

- **Placed lights now re-emit** at every bounce hit (`compute_indirect_bounce`,
  `ProbeContext::direct_at`, WGSL `compute_bounce`). The knock-on worth
  remembering: indirect light had to become a **`Vec3`**, because it used to
  be an `f32` the caller multiplied by `sun_rgb` and a lamp's colour is its
  own. `sun_and_ambient` adds `bounce` directly now, and terrain's
  low-frequency grid interpolates `(f32, Vec3)`.
- **Object atlases had no bake margin.** `blur_cells` clamps to the
  triangle's cell *and* to shaded texels, so every triangle edge got a
  one-sided kernel — a linear field came back shifted by gradient x ~r/2, in
  opposite directions across a shared edge. Measured on a unit quad: worst
  edge error 0.0488 (4.9% of the range) without, 0.0095 with. Across a shared
  edge those oppose, so the step was ~10% of the range — about half a toon
  band, drawn as band contours jumping along triangle seams. **This is the
  same bug `ChunkBakeGrid` fixed for terrain chunks, one level down**, and
  the same fix: `rasterize_geometry` shades a `blur_radius` band of
  extrapolated surface around each triangle (the UV-to-world map is affine,
  so extrapolation is just barycentrics outside [0,1]; for two triangles of a
  flat quad it reproduces the neighbour exactly).
- **Probe shadows are smooth because they are coarse, not blurred.** One
  *binary* `sun_vis` sample per 2 m probe, trilinearly interpolated by the
  sampler. There is no blur to tune and no knob; the only lever is
  `PROBE_CELL_SIZE` at cubic cost. Asking baked shadows to match them means
  discarding detail — the right reading of "baked borders look irregular" was
  that they were *wrong* (the margin bug), not that they were too sharp.
- Cost barely moved: interior per texel 3893 ns (v10) -> 4175 ns. Note the
  benchmark has **no placed lights**, so it does not price the new segment
  ray per light per bounce hit.


## Why probe-lit objects looked sharp and oddly shaped — 31 October 2026

I first misread this as "baked edges too irregular" and fixed a real but
different bug (7.13). The user meant the *probe-lit* objects. Lesson: when
the complaint compares two systems, confirm which side is wrong before
diagnosing.

- Cause: the shader read the L1 part linearly, `max(0, c0 + c·n)`. Lamp
  lobes are stored peak-preserving (`¼+¾cos`), negative over a third of the
  sphere → hard planar black edge on objects near a lamp. Measured on the
  user's v11 probes with the new `dump_probes` ignored test: inside the
  cafe `|c_dir|/c0 ≥ 1`, 10–25 % of the sphere clamped, worst probe
  E(+X)=0.017 vs E(−X)=0.551. Outdoors ratio < 0.25, no clamp — only lamps
  ring. The two `#` blobs in the directionality map were lamp 79 (in the
  cafe, 1.28/16.8 m at 2.5 m) and lamp 39 (the campfire, 3.36, orange).
- **Deringing by shrinking the lobe is worse** — measured rms 0.42→0.48:
  it dims the lit side more than it fixes the dark. Don't reach for it.
- Fix (shader + `ProbeSh::eval_l1`, no re-bake): per channel, `a=|c|/c0`;
  linear below ½, `(c0−|c|/3) + (4|c|/3)q³` above 1, smoothstep between.
  Works because `¼+¾cos` has DC = ⅓ of its directional length, so the
  isotropic part is recoverable exactly. Measured rms 0.42→0.22, dark side
  0.43→0.14; broad light unchanged to 1e-3. `l1_fit_error_indoors` is the
  harness (LAMP=intensity,range env var).
- `dump_objects` (ignored test in objects.rs) prints a chunk's placed
  records — the fastest way to find where a placed light or the shell is.

## The toon curve became a per-world setting — 2 November 2026 (v12, world v6, ABI 11)

The user's complaint: "the lighting floor is way too high at 0.18, but with
that lowered down to 0 we get very weird behaviour around ambient/sun light."
Both halves were real and had different causes.

- **Floor 0 returned NaN.** The hue fade was
  `smoothstep(0.0, TOON_FLOOR, band)`, and `smoothstep(low, high, x)` with
  `low == high` is *undefined* in WGSL — naga lowers it to a divide. Not
  just dark pixels: every fragment. The fade is a distance in **band**
  units, not in floor units; they only ever shared the number by accident.
  It is `smoothstep(0, 1/bands, band)` now and the floor is free.
- **Linear bands had nowhere to put a dark value.** At gamma 1 the
  boundaries are 0.2/0.4/0.6/0.8; sunlit is ~1.0 and shaded ~0.1, so
  *everything in shade* was band 0. The floor wasn't the darkest corner's
  colour, it was every shadow's colour, which is why it had to be 0.18.
  Quantising `(lum/white)^(1/gamma)` moves the boundaries to
  `white·(k/bands)^gamma`. Measured over 2.87 M object texels in the cafe:
  band occupancy 67/21/8/4/0/0 at gamma 1 → 14/35/35/12/4/0 at gamma 2.2.
- **The user had been fighting the curve with the light intensities.**
  `dump_world_meta` on the cafe: sun radiance luminance 0.128 against
  ambient 0.130 — a sun *dimmer than the sky*, dialled down ~5× to stop
  everything clipping at the top band. Its terrain lightmap has
  p25 = p50 = p75 = 0.219: half the world is one value, 9 % of it on the
  wrong side of a band boundary. That is the whole of "weird behaviour
  around ambient/sun light". **Exposure is `white`; intensities are
  physical bake inputs.** The cafe world needs its sun put back up.
- `ToonCurve { bands, floor, white, gamma }` now lives in the material
  uniform and in `EnvironmentData`, tunable live in the inspector — there
  is no shader hot-reload in this build (no `file_watcher` feature), so a
  compiled-in constant meant a full rebuild per iteration. `white` only
  ever touches the *input*; `level` runs floor→1.0 whatever it is (I got
  that wrong first and `levels()` went overbright).
- Two measurement tools, both ignored tests: `band_occupancy`
  (`WORLD=`, `V=` for an older bake) and `dump_world_meta`.

### Audit findings fixed alongside (v12, needs a re-bake)

- **Re-emission disagreed between the two halves of the world.**
  `ProbeContext::direct_at` added `ambient_rgb` at a bounce hit and
  `compute_indirect_bounce` did not, so a sky-lit wall filled a passing
  character but not the ground under them. One `BakeLighting::reemitted`
  now, called by both and mirrored in the WGSL.
- **The object bake marched the heightmap from the surface**, not 0.5 up
  (the open §7.5). Object texels at ground level — the cafe's floor quad —
  had `terrain_h > sample.y` fire on the DDA's first step, killing the sun
  *and* every local light. The terrain and probe bakes always lifted; the
  bounce walk inside `compute_indirect_bounce` already lifted at each hit.

### Still open, recorded in docs/LIGHTING.md §6

- **The sky dome is hardcoded** and reads nothing from `EnvironmentData` —
  not the ambient colour, not the sun's direction. Probably the biggest
  remaining "lighting looks odd" factor outdoors: the brain reads the dome
  as the light source and the shading disagrees with it.
- `bounce_strength` is applied to lightmaps but not to probes (latent at
  the default 1.0).
- Dynamic objects still have no AO and no self-shadowing.

## Why a lamp's pool on probe-lit furniture was a diamond — 2 November 2026

Reported as "the pattern of the spot light in the cafe almost turns into a
diamond on the tops of furniture leaving sharp points in each direction".
(It is a *point* light, id 79, warm, 1.28/16.8 m at y = 2.5 — `dump_objects`;
the cafe has no spot lights.)

- **Cause: trilinear filtering is C0 but not C1.** Its gradient jumps at
  every probe plane, so an iso-contour of the reconstructed field kinks
  there. A smooth gradient hides it; the toon quantiser draws a hard contour
  per band boundary, and with a pool only 2-3 cells across those kinks are
  four visible corners. Confirmed by profiling the real baked field along
  +X from the lamp: the falloff is **piecewise linear with slope breaks at
  d = 0.19, 2.19, 4.19 m**, which is exactly where the probe columns are
  (lamp x = -21.19, probes at odd x).
- Dead ends, all measured before being dropped — each looked right on paper:
  - *Lattice phase.* Guessed the lamp sitting on a probe column was the
    trigger; it is slightly **better** than sitting between columns.
  - *Interpolating coefficients then reconstructing* (`probe_channel` is
    non-linear in `c_dir`, so interpolated lobes partially cancel). Real
    effect, but only ±3% — reconstructing per corner and interpolating the
    results has the same kinks.
  - *Smoothstep-warping the sample coordinate* (free C1 via the hardware's
    own lerp). Trades the kink for a **plateau** at every probe plane — a
    staircase. kink% barely moved.
  - *Catmull-Rom.* Interpolating so it keeps the peak, but C1 only and its
    negative lobes overshoot: one band got measurably worse.
- **Fix: cubic B-spline (C2), 8 hardware trilinear taps** via Sigg &
  Hadwiger pairing. Shader only — no re-bake, no format bump, and it works
  across chunk boundaries for free because the volume is already assembled
  and toroidal. Measured on the user's own v12 probes: contour kink
  1.34→0.09, 4.04→1.10, 1.64→0.03; axis/diagonal anisotropy 0.896→0.989.
  Costs ~25% of a narrow pool's peak (it is a low-pass) — that is the price
  of smoothing a 2 m lattice, and it also softens the stored sun visibility.
- **Why it surfaced now:** the new perceptual toon curve put the pool across
  bands 1-4 where the old linear ramp had it in 0-1, so four contours are
  drawn where one used to be. Shape errors that were hidden inside a flat
  band became visible. Worth remembering generally — widening the ramp
  exposes every upstream defect.
- Tooling: `dump_probe_plane` (ignored) reconstructs a world's baked probes
  over a horizontal plane and prints the band map plus per-contour
  anisotropy and "kink%" (rms second difference of r(theta) / mean). That
  metric is what separated the four candidates; contour *radius* along two
  directions did not — it said band 4 was circular when the map clearly
  showed a polygon.

## Probe lattice 1 m; the sky dome follows the lights — 2 November 2026

- **Halving `PROBE_CELL_SIZE` is not just a slower bake.** Every per-cell
  quantity is 8×: probes baked (a small share of a bake), bytes per chunk
  file (0.36 → 2.9 MB measured), `ProbeStore` memory for a full 81-chunk
  ring (29 → ~230 MB), and the volume textures *for the same coverage*. I kept the
  vertical 48 m and trimmed horizontal coverage to ±96 m
  (`PROBE_VOLUME_DIMS` 192×48×192) — 56.6 MB per copy and there are three
  (volume buffers, `Image` data, GPU) — rather than 100 MB per copy for the
  old ±128 m. A window re-centre now rewrites ~57 MB. If this hitches, the
  `image.data = Some(buffer.clone())` in `update_probe_volume` is the first
  thing to remove (write into the image's buffer directly).
- Gave probes their own `PROBE_FORMAT_VERSION` (13). They shared the lightmap
  version while every change was a lighting-model change; a lattice change
  alters what a stored cell index means and nothing about a lightmap, and
  forcing the (slow, CPU) object-atlas re-bake to retire probe files was
  waste. `is_stale_lightmap_name` checks each family against its own
  version. Lighting-model changes still bump both.
- Tests that silently encoded the 2 m cell: `chunk_cell_range` expected
  31–32 cells (now derived from `CHUNK_WORLD_SIZE / PROBE_CELL_SIZE`), and
  `open_air_probe_matches_the_lightmap_model` took "the probe at 1.0 m" as
  the lowest open one (now cell 0 by index). Grep for literal cell counts
  before changing the lattice again.
- **Sky dome**: `SkyColors::from_environment` in `world/sky.rs` — zenith
  0.9×ambient, horizon 1.6×ambient + 0.12×sun while the sun is up
  (`smoothstep(-0.1, 0.25, sun_dir.y)`), hard sun disc (~2°) + halo, ground
  0.45×ambient, all × 1/`white`. Direction is `normalize(world_normal)`: a
  bevy UV sphere's normals are radial (checked in bevy_mesh sphere.rs), so
  that is the view direction from the dome's centre — the old
  `world_position.y / 900` tilted the horizon with camera height. The five
  gains are unviewed guesses; the physical anchor is "sky radiance ≈ the
  ambient it delivers", several times dimmer than sunlit white. Sky hue is
  the ambient's — a blue sky needs a bluer `ambient_color`.
- WGSL trap again: `smoothstep(low, high, x)` needs `low < high`; a fade
  "downward" is written as `smoothstep(0.0, 0.08, -dir.y)`, not
  `smoothstep(0.0, -0.08, dir.y)`.

## Light falloff exponent — 2 November 2026 (.objects v7, prefabs v2)

- `PlacedKind::{PointLight,SpotLight}` gained `falloff: f32`;
  attenuation is `(1 − (d/r)²)^falloff`, default 2 (= the old curve, so
  upgraded worlds bake identically). `BakedLight.falloff` took one of the
  three pad floats (still 64 bytes; WGSL `_pad0` → `falloff`). The probe
  bake goes through the same `sample`, so dynamic and static agree.
  `BakedLight::with_falloff` is a builder so the dozen test call sites of
  `point()/spot()` didn't change.
- **Adding a field inside a `PlacedKind` variant is a format change for
  every record that holds a kind**: rkyv lays variant fields out
  positionally. That meant `.objects` v7 *and* prefabs v2, with a
  `legacy::PlacedKindV6` that the V4/V5/V6 object records and the V1
  prefab record all use (plus V6 copies of `PrefabOverride` /
  `PrefabInstanceData`, because `prefab: Option<PrefabInstanceData>` on the
  record carries overrides carrying kinds). Worth remembering before the
  next "small" field on a light — `shadows: bool` is still there unused.
- Inspector: a Falloff row in `light_common` (0.25..=8). Half-brightness
  radius is `r·√(1 − 0.5^(1/k))`: 0.54 r at 2, 0.71 r at 1, 0.41 r at 4.
- **A full window rebuild is 1.77 M cells.** At the 1 m lattice that measured
  17.8 ms single-threaded, inline in `Update`, on every re-centre (~32 m of
  movement) — a guaranteed dropped frame. `ProbeVolume::rebuild` is now
  parallel over the texture's **z layers**, which is only sound because the
  mapping is toroidal (cell z → layer z mod dims.z, so one layer has exactly
  one writer): 3.0 ms. `rebuild_cost` (ignored) is the measurement. The real
  fix, if it ever matters again, is to fill only the slab a move exposes
  rather than the whole window.

## World sharing: zip bundles from the native editor into the browser — 3 November 2026

The OPFS keys the web build uses are byte-for-byte the native repo-relative paths
(`worlds/{id}/…`, `projects/{id}/project.toml`, `assets/prefabs/{name}.prefab`), so a
"world bundle" is a plain zip of those files and `index.html` unpacks it into OPFS
with its own JavaScript before `init()` — no engine import code at all.
`docs/WORLD_SHARING.md` is the reference.

- `editor/world_export.rs` (File ▸ Export world as zip, `EditorAction::ExportWorld`)
  packs only *current-version* lightmaps/probes: the cafe world was 115 MB on disk /
  563 files; the bundle is 92 files, 45 MB raw, 26 MB zipped (469 stale `.v{n}` files
  skipped). The `zip` crate is native-only with `default-features = false,
  features = ["deflate-flate2"]` — the bare `deflate` feature silently pulls zopfli.
- The page's zip reader / layout mapping / manifest parse+serialise are pure functions
  between `@bundle-logic-start/end` markers; `tools/bundle-check.mjs` evaluates that
  slice (via `new Function`) so the logic is tested without a browser and never
  duplicated. It also accepts a hand-zipped `{id}/world.meta` folder (synthesising a
  project), which is what the user's `worlds/cafe.zip` was.
- Manifests are merged, not replaced (worlds union; existing name/plugins/start kept);
  removing a world on the page prunes it from manifests. Importing while the engine
  runs reloads the page — project discovery only happens at startup.
- Landing page now needs an **Enter** click (user gesture; also where the world list
  and import live); `?play` restores the old auto-start, `?world=<url>` imports first.
- `export_world_fixture` (ignored test) exports a real world into a temp dir through a
  symlink so nothing under `worlds/` is overwritten; `unzip -t` and the node checker
  both read its output.

## Web: "shader uses 144 bytes, layout minBindingSize 128" was a stale cached wasm — 3 November 2026

Reported right after the start-page rewrite, so it looked like a regression. It was not:
`BakeUniformsData` and the WGSL `BakeUniforms` are both 144 bytes (36 × 4) and have been
since 2026-10-28 (`bake_uniforms_match_the_shader_struct` pins them), and every wasm on
disk was built today. A 128-byte *layout* can only come from a pre-Oct-28 binary, i.e.
the browser's HTTP cache: `python -m http.server` sends no `Cache-Control`, so Chrome
applies heuristic freshness (10 % of the file's age) — long for a wasm whose
`Last-Modified` is weeks old — while the shader, touched by the latest commit, was
refetched. Proven by loading the same server in a fresh headless Chrome profile (empty
cache): clean boot, pipeline created. Hard reload fixes a hit browser.

Guards added: `index.html` HEADs the wasm with `cache: 'no-cache'` and keys both engine
files on its `Last-Modified` (`?v=`); `tools/serve.py` serves with `Cache-Control:
no-cache` for everything bevy fetches itself. The headless-console harness was a scratch
script (CDP: Runtime/Log enable → Page.navigate → collect `consoleAPICalled`); the pattern
lives in `tools/tint-check.mjs` if it is needed again.

## Web profiling harness + the walking stutter is the probe volume — 3 November 2026

`web-profile` feature (= `bevy/trace`) + `tools/web-trace.mjs` (headless Chrome via CDP:
navigate, click the bevy_ui menu by coordinate, `focus` the canvas, send keys, record
`toplevel`+`blink.user_timing`, summarise longest tasks with their enclosing bevy spans).
`docs/WEB_PROFILING.md` has the recipe and the measured table.

Lessons that cost time:
- A synthetic CDP click does not focus the canvas for winit's key listeners; one run
  measured a standing player (no rebuilds, no streaming) and looked clean. `focus` step
  + before/after screenshots now guard it.
- Chrome's trace ring buffer kept only the last 5 s of a 30 s run at this build's
  ~80k spans/s (`recordContinuously`); `recordAsMuchAsPossible` + 1.5 GB buffer works,
  a 4 GB request hung collection. A full run is ~5.5 M events → the harness filters
  `check_conditions`/`system_commands` at collection and writes JSON Lines (one
  JSON.stringify / readFileSync of the whole thing overflows V8's string limit).
- Span names from tracing-wasm look like `"system" bevy_ecs::system::function_system
  name = "path::fn";` — note the spaces around `=`.
- Tracing overhead is the dominant cost in a traced wasm frame (~2000 measures/frame;
  avian's substep schedule is ~500 spans per physics step), so a traced headless run
  sits at ~20 fps regardless. Only hitches and relative costs are meaningful.

Result: walking the cafe world, `update_probe_volume` ran 7× in 9 s at 47–101 ms each
(store-dirty rebuilds every 0.5 s cooldown while chunk probe grids stream in, plus
re-centres every ~32 m), with `extract/prepare_assets<GpuImage>` 9–20 ms behind each
(56.6 MB re-upload). Standing still there are no hitches. Secondary: fixed-timestep
catch-up turns each hitch into 2–3 long frames (`run_fixed_main_schedule` 77–82 ms).
Unattributed one-off: a 990 ms task at level load with 743 ms in `PreUpdate` before its
first system — a flush/observer, suspect the shell's scene-ready toon conversion + UV
unwrap. `worlds/cafe-bundle.zip` (gitignored) is the import fixture the runs use.

## Probe volume made incremental; web validation — 3 November 2026

Replaced the full-window rebuild + whole-`Image` re-upload with: window follows the
focus cell by cell (slab = `CellBox::minus`), per-chunk dirty refills
(`ProbeStore::take_dirty`), direct f16 copy (`ChunkProbes::bits_clamped_y`), a
131k-cell per-frame budget, and region `write_texture` from the render world
(`ProbeVolume.uploads` → `ProbeUploadQueue`; images are `RENDER_WORLD` only now).
`update_probe_volume` on web: 101 ms max → 4.7 ms max / 0.2 ms mean. Native full fill
12.8 ms single-threaded (faster than the old rayon rebuild). `Time<Virtual>` max_delta 50 ms.

Validation caveats: a second Claude session (`elm` worktree) ran the same harness at the
same time — same DevTools port (now per-pid), same /tmp log names, and it `pkill`ed my
run; load average 7 during my trace, so frame medians are useless, per-system maxima
are fine. `worlds/cafe.zip` is now the user's own native export (shell placed), used as
the import fixture; `cafe-bundle.zip` is gone.

Next targets (all level-load, not walking): time *outside every span* in the longest
frames = the OPFS `spawn_local` chunk pipeline (EXR/probe decode + meshing) — needs
`info_span!`s to even show up; a 106 ms `FixedMain` step (avian trimesh collider for the
shell); `apply_object_lightmaps` 71 ms; `extract_render_asset<RenderMesh>` 62 ms.
`pkg/` holds the `web-profile` build; a plain `opfs` build needs a full ~18 min rebuild
(different bevy feature set), left for the user to run.

## Build-time research (no measurements) — 3 November 2026

`docs/BUILD_TIMES.md`. Facts found: 689 crates native / 640 wasm; target/ is 68 GB with
**42 distinct `engine` build units** (every profile × target × feature-set × crate-type
combo lives on forever); each worktree has its own cold target dir; `[profile.release]`
is fat LTO + cgu=1 and is what both `wasm-pack --release` and `cargo test --release`
use, and wasm-pack runs `wasm-opt` on the 63 MB result every time; dev deps are
opt-level 3 **with full debuginfo**. Biggest single suspect: the direct
`image = "0.25.6"` dependency is unused (all `image::` hits are `bevy::image`) but its
default features force **avif → ravif → rav1e** (an AV1 encoder) and tiff/webp/gif onto
bevy_image's `image`. Also unused: bevy `audio` (rodio/cpal/lewton), `bevy_gilrs`,
`sysinfo_plugin`, clipboard ×2 (arboard + bevy_clipboard), `webgl2`, ktx2/zstd/luts,
mesh/sprite picking, morph, reflect_auto_register; avian3d `xpbd_joints` (0 joints in
code, yet ~500 joint-solver spans per physics step in the web trace), avian
`bevy_picking`; bevy_egui `open_url`/`picking`; direct `winit`/`argh`/`env_logger`/
`rand`/`getrandom 0.2`. Cranelift component is installed but unused (no wasm32 support
→ needs per-target override). The user measures on a faster machine; do not time builds
here.

## Build-time changes applied — 3 November 2026

All of docs/BUILD_TIMES.md §1–4 except `dynamic_linking` relocation (plugins would get
a static bevy when built alone) and per-config target dirs. Native graph 689 → 596
crates. Gotchas met: `mesh_picking` is required (editor ray casts are `MeshRayCast`);
terrain collider used `avian3d::debug_render::DebugRender` → now `#[cfg(feature =
"physics_debug")]`; rand 0.10 renamed `Rng` → `RngExt`, `thread_rng` → `rng`,
`gen_range` → `random_range`, `SliceRandom::choose` → `IndexedRandom`; a target-specific
`rustflags` table replaces `[build].rustflags`, so `-Zthreads` is listed in both; **cranelift reverted**:
the test binary aborted on `llvm.aarch64.neon.fmaxnmv.f32.v4f32 is not yet supported`
(glam NEON intrinsic inlined into our crate; rustc_codegen_cranelift #171). `cargo test --release` → `cargo test --profile perf`
everywhere. Validation: `cargo check`, `cargo check --workspace`, `cargo test --lib`,
`cargo check --target wasm32 --features opfs` — no wasm-pack build was run (user builds
on a faster machine).

## Fixed build configurations — 3 November 2026

The thrash was feature sets, not profiles: cargo keys artifacts on (profile × target ×
features), and each of `web-profile` / `physics_debug` / `profiling` re-hashes bevy.
Now: four profiles (dev, perf, web-dev, release) and one alias per feature set with its
own `--target-dir` (`cargo perf`, `cargo web-check`, `cargo run-physics-debug`,
`cargo run-profiling`, `tools/web.sh [dev|profile|release]` → target/web*, replacing
wasm-pack locally; CI keeps wasm-pack). Table at the top of `.cargo/config.toml`. Rule
for me: never pass `--features/--profile/--target/--target-dir` by hand. `opfs` is
implied for wasm by the target rustflags. `wasm-bindgen-cli` must match Cargo.lock's
wasm-bindgen (0.2.129 today; `tools/web.sh` checks and says what to install).

## reflect_auto_register is required — 4 November 2026

Dropping it (build-time trims) made every glTF spawn panic in
`bevy_world_serialization::world_asset_spawner`: "world contains the unregistered type
Transform". Restored in the bevy feature list. rust-analyzer is told not to run cargo in
this workspace (`.vscode/settings.json`) — the user doesn't hand-write code here.

## Linkers on macOS — 4 November 2026

**mold**: not possible — brew's mold 3.0.0 emits ELF only and rejects Mach-O input; the
macOS fork (sold) is discontinued. Only matters if a Linux native target appears.

**lld: adopted, ~2x on the edit-rebuild loop.** `-Clink-arg=-fuse-ld=lld` in
`[target.aarch64-apple-darwin]`. touch src/lib.rs + `cargo build`: Apple ld-27037 8.4-10.4 s
(median ~9.2) vs Homebrew LLD 23.1.5 3.5-4.9 s (median ~4.1). I had previously written off
the linker because Apple's new ld is "the fast one" — being faster than old ld64 doesn't make
it faster than lld. **Requires `brew install lld`**; the flag rehashes every crate so each
target dir pays one full rebuild. Verified plugin dylibs still dlopen + report ABI 13 (a
linker change is exactly what could break the dylib plugin system). Note neither linker emits
`LC_RPATH`: `cargo run` supplies `DYLD_FALLBACK_LIBRARY_PATH` for `bevy/dynamic_linking`, so a
bare dlopen from outside cargo needs that env set — that is not an lld regression.

## Editor view toggles, world dropdown, placement names — 4 November 2026

- avian `debug-plugin` is **always on** now; the `physics_debug` feature, `cargo run-physics-debug`
  and `target/physics-debug` are gone. Its draw systems are gated on `PhysicsGizmos` being enabled
  (View ▸ Collision shapes / Shift+P), and the bevy features it asks for were already on, so
  bevy_internal didn't re-hash — only the `bevy` facade's dependents rebuilt.
- Light markers draw through their own `LightGizmos` group (objects.rs); View ▸ Light gizmos flips
  its `GizmoConfigStore` entry (`Panels::gizmo_store`); F8 too (`toggle_light_gizmos`). Not persisted across sessions.
- Toolbar "world:" is a ComboBox sharing `menu::world_list` with File ▸ Worlds.
- Placement names come from `AssetCatalog::selected_index(&config)` (no extra field in
  `PlacementConfig`, whose `kind` has four writers) and go through `PlacedObject::unique_name`
  against loaded entities' display names. Duplicate uses it too. Prefab roots are left alone.

## Edge detection review — 4 November 2026

`docs/EDGE_DETECTION.md` is the reference. Found and fixed: (1) the depth term thresholded raw
reverse-Z depth differences (`0.1·Δ/z²`) and was dead beyond ~2 m, so same-facing silhouettes
(table top over floor from above) never drew. Now a relative second difference, which is zero on
any plane. (2) `UserSettings.edge_*_sensitivity` (0.1) overwrote the camera's 1.5 on the sync's
first run (first-run change detection), so the live crease threshold was ~46° or ~11° depending
on timing. Removed from engine-api, **ABI 12**, and `EdgeStyle` is the single source. (3) The
`dpdx` "AA" faded weak edges next to strong ones. (4) FXAA order was ambiguous; now
`.before(fxaa)`. Tests: naga validation via import substitution, uniform size vs WGSL, plane/step
geometry. `EdgeStyle` is persisted per user in `editor_settings.json` (user's choice over world.meta;
`editor/ui/layout.rs` became `persist.rs`, entries parse independently). An *unrendered*
`DockState` has infinite rects that JSON writes as null and can't read back — real saves are
finite. Open: terrain skirt zero normals in the prepass.

## Graphics overview docs — 4 November 2026

`docs/GRAPHICS.md` (technical, file:line) + `docs/GRAPHICS_OVERVIEW.md` (plain language). Found
while surveying, all verified in code: `VolumetricFog` is a no-op (bevy strips it without a
`VolumetricLight`; no `FogVolume`s exist); `DistanceFog` reaches only StandardMaterial meshes
(no fog in our shaders); `outline.rs` inert; Shift+L misses toon materials created while unlit;
terrain LOD1+ starts at 500 m, beyond the load ring; `Tonemapping::Linear` does clamp negatives
(`max(in.rgb, 0)` at the top of bevy's `tone_mapping`). RENDER_GRAPH.md / BEVY_RENDER_GRAPH_NODES.md
got obsolete banners. §18 of GRAPHICS.md lists stale code comments (not fixed).

## Fog costs nothing today; hover outlines deleted — 4 November 2026

Removed `gfx/outline.rs`, its `GfxSet::Running` registration, Shift+O and
`UserSettings::outline_visible` (**ABI 13**). The edge pass is the only outline.

Fog, read from bevy 0.20 source (not GPU-measured): **both components are free right now.**
`extract_volumetric_fog` early-returns and strips `VolumetricFog` off render views when no
`VolumetricLight` exists, so all three `prepare_*` systems and the pass match nothing — including
`prepare_view_depth_textures_for_volumetric_fog`, which queries the *render* world, so the
depth-usage bump I claimed in GRAPHICS.md §17 never happens (corrected). `DistanceFog` is one
~96-byte uniform write per frame + binding 13 in the view layout; our shaders never read it.
Adding distance fog to the toon/terrain shaders is tens of ALU — the real questions are
before-or-after the toon curve, and leaving the 900 m sky dome unfogged. Bevy's volumetric fog
raymarches 64 steps sampling a **directional shadow map**, which `BakedSun` doesn't have
(`shadow_maps_enabled: false`); enabling it means real-time cascade passes over a fully baked
world. If we want shafts: depth-buffer radial god rays as a post-process next to the edge pass.
See `docs/GRAPHICS.md` §9.1.

## Atmosphere pass: fog + god rays, and in-editor GPU timings — 4 November 2026

`gfx/atmosphere.rs` + `assets/shaders/atmosphere_post.wesl`, `docs/ATMOSPHERE.md`. One fullscreen
pass after the edge pass (ordered by the new `PostProcessPass` set, so outlines fog too), skipped
when both effects are off. Chose a **post-process over material shaders**: no engine-api ABI bump,
no third copy of a duplicated shader block, covers everything that wrote depth, and the sky is
excluded for free. Confirmed in bevy source that the prepass runs the material's own `specialize`
(`prepass/mod.rs` `user_specialize`), so the sky dome's `depth_write_enabled = false` applies
there too — depth stays 0 for sky. World position comes from a full `world_from_clip` unprojection
(not fov/aspect/near), so it can't drift from the real projection. Everything uses `textureLoad`,
so no WebGPU uniformity risk even in the ray loop; verified with `tools/tint-check.mjs`.
Height fog's closed form `ρ(y0)·(1−e^−k)/k·len` is mirrored in Rust and tested against numerical
integration. Removed bevy's `DistanceFog`/`VolumetricFog` from the camera.

**GPU timings in the editor** (inspector → nothing selected): `src/lib.rs` adds
`RenderDiagnosticsPlugin` — bevy only adds it under `tracing-tracy` — and our passes use
`pass_span`. `ctx.diagnostic_recorder()` returns `Option<Res<_>>`; you need `.as_deref()` before
`pass_span` (the impls are on `Option<&T>`/`Option<Arc<T>>`). Timestamps work because bevy's
default `WgpuSettingsPriority::Functionality` requests every adapter feature; without
`TIMESTAMP_QUERY` it silently reports CPU *encode* time instead, which the panel marks `ᶜ`.
`AtmosphereStyle` is persisted per user next to `EdgeStyle`; fog arguably belongs in
`EnvironmentData` (world.meta v7) once the look settles.

## GPU timings don't work on macOS; A/B measurement instead — 4 November 2026

Why the GPU timings panel was empty on macOS (verified in wgpu-hal 30.0.1
`metal/adapter.rs` + bevy's `diagnostic/internal.rs`): bevy's `pass_span` writes timestamps
*inside* the render pass → needs `TIMESTAMP_QUERY_INSIDE_PASSES`, which Metal doesn't set
(Apple GPUs sample counters at stage boundaries only). And because `TIMESTAMP_QUERY` alone
*is* set, wgpu creates a query set, so bevy's recorder takes the GPU path and never falls back
to its CPU timings — result is nothing at all, not even `ᶜ` rows. `GpuTimingSupport`
(`gfx/profiling.rs`, Arc<AtomicU8> mirrored from RenderStartup like `GpuBakeSupported`) now
detects it and the panel explains instead of showing an empty table.

Replacement that works anywhere: **A/B frame-time measurement** — 8 phases alternating the
effect off/on, 20 warm-up frames discarded + 80 measured each, median delta with IQR spread,
"no measurable cost" when inside the noise. Drives `EffectOverride` (read by the two sync
systems) rather than `AtmosphereStyle`, so a run can't dirty editor_settings.json. Unit-tested
by feeding synthetic frame times: recovers an injected 1.25 ms to within 0.05 ms despite
periodic 25 ms spikes. Caveat documented: only sees cost while GPU-bound. Real per-pass GPU
timing on macOS would need our own query set via `RenderPassDescriptor::timestamp_writes`
(stage boundaries, which Metal does support) — noted as future work.

## 60 fps "lock" investigation; frame pacing + breakdown — 4 November 2026

User saw 16-18 ms frames, "used to be pinned 120, now 60". Read through the suspects in source:
bevy's RenderDiagnosticsPlugin readback is `map_async` with no blocking poll (not a stall);
Metal supports Fifo + Immediate (`OsFeatures::display_sync`, macOS ≥ 10.13) so our Immediate
was honoured; bevy falls back gracefully for unsupported modes (`present_mode()` in
`view/window/mod.rs`). Most likely: vsync/compositor pacing + frames just over 8.3 ms at 120 Hz
→ exact halving, or the display really at 60 Hz (Low Power Mode). Can't tell from code, so built
the tool to tell: `gfx/frame_pacing.rs` times main thread (FrameStart/FrameEnd schedules via
`MainScheduleOrder::insert_before(First)/insert_after(Last)`) and render thread split into busy vs
swapchain-acquire wait (systems `.before/.after(prepare_windows)` in `RenderSystems::PrepareViews`;
`bevy::render::view::prepare_windows` is public). Per-field medians over 120 frames,
`FrameSample::limit()` verdict, `vsync_divisor()` spots 1/k-of-refresh. `DisplaySettings`
{vsync, frame_cap} persisted under `display`; refresh rate from `bevy::window::Monitor`
(`refresh_rate_millihertz`, primary only). Frame cap: sleep + 1.5 ms spin, native only, after the
main-thread measurement. **egui trap caught before shipping**: `DragValue` defaults to
`clamp_existing_to_range(true)` and writes back every frame even disabled — the cap field over
0 (=off) would have become a 1 fps cap. Also refactored persist.rs to `Persisted`/`PersistedMut`
SystemParams + a plain `Targets` struct, so adding a setting no longer threads a parameter
through six functions. `docs/PERFORMANCE.md` is the reference (ATMOSPHERE.md §7 now points there).

## Per-system CPU timing: built — 5 November 2026 (plan option (a) below)

`src/game/gfx/system_timing.rs`: a tracing `Layer` handed to `LogPlugin::custom_layer`
(src/lib.rs) times every span named `"system"` (bevy caches one per system; `name` field is the
full path, read via a `Visit` on `on_new_span`, `Instant` stored in span extensions on enter) and
accumulates (Duration, runs) per name into `SpanAccumulator` (Arc<Mutex<HashMap>>, inserted as a
resource by the layer fn). `collect_system_timings` (Last) drains it per frame into
`SystemTimings` — EMA α=0.05 per system, rows sorted by ms, systems that stop running fade out
and are forgotten. Panel: inspector → Performance → "Systems (CPU)", top 20 + "n more" row;
`short_name` shows the last two `::` segments, full path on hover. Render-thread systems are
included (same span name, any thread). Not gated to the profiling build after all — the layer is
registered always but idles without `trace` (plain builds emit no system spans; the panel shows a
run-`cargo run-profiling` hint). `apply_deferred` cost (`"system_commands"` spans) is not counted.
Added top-level dep `tracing` (bevy_log re-exports tracing_subscriber but not tracing). Trap
avoided: `custom_layer` is a plain fn pointer, so shared state goes app-ward via the `&mut App`
argument, not capture.

## Per-system CPU timing: not built yet — 4 November 2026 (superseded by the entry above)

User sees ~16 ms main thread / ~5 ms render thread in the Performance panel → main-thread systems
are the bottleneck. Asked for per-system times in the panel; deferred as not-quick. Facts verified:
- Bevy only emits per-system spans with the `trace` feature (bevy_ecs `function_system.rs`
  `system_span`). Top-level `bevy/trace_chrome = ["trace", "bevy_internal/trace_chrome", "debug"]`,
  so our existing `profiling` feature (`cargo run-profiling`) *does* record every system; output is
  `./trace-<timestamp>.json` (or `$TRACE_CHROME`), finalised on clean exit → open in Perfetto.
- In the profiling build plugins don't load: `script_host::plugin_dll_path` looks next to
  `current_exe()` (target/profiling/debug/), and nothing builds plugins there. Irrelevant for editor
  perf (plugin schedules only tick in Gameplay).
- Our crate's `profile.dev opt-level = 1` predates the 11-03 build trims (unchanged context in
  49e4144), so it is not why 120 fps became 60.
Plan options for the in-editor version: (a) a tracing layer via `LogPlugin::custom_layer`
(`fn(&mut App) -> Option<BoxedLayer>`, bevy_log 0.20) aggregating span durations by name into a
shared map → "top N systems" table; recommend gating it to the profiling build so normal builds
don't pay `trace` overhead. (b) Cheap, no `trace`: per-schedule timing using the same marker-schedule
trick as `frame_pacing.rs` FrameStart/FrameEnd (Update vs PostUpdate/egui etc.), ~1 h.

## update_probe_volume 12 ms/frame standing still — fixed 5 November 2026

Found with the new Systems (CPU) table. Cause: the inspector's environment panel (nothing
selected) did `panels.terrain_world.as_deref_mut()` every frame just to *read* the environment.
A `ResMut` deref marks the resource changed, and `update_probe_volume` treats
`TerrainWorld.is_changed()` as "environment changed" → `enqueue_all()` (the whole 192×48×192
window, ~1.77 M cells) every frame. With a 131k-cell budget the queue never drained, so it always
spent the full budget. The same bogus signal also re-ran `apply_environment` and
`sync_sky_colors` every frame. Fix: read via `as_deref()`, take `as_deref_mut()` only on
write-back. **Rule: never deref `ResMut<TerrainWorld>` without writing**; its change tick is
load-bearing. Still coarse: `TerrainWorld` also holds `chunk_state_map`/`chunk_index`, so a
save result (and anything else touching it) triggers a full probe refill too. It's one-off
(~14 frames), but a dedicated environment change signal would be the clean fix.

## System timing table: self time + schedule runners — 5 November 2026

`run_render_schedule` (bevy_render, the exclusive system in `RenderRecovery` that runs the whole
`Render` schedule), `Main::run_main` and `run_fixed_main_schedule` are *containers*: their spans
enclose other systems' spans, so the first version of the table double-counted and put them on
top (user read run_render_schedule's ~10 ms as render cost). The layer now keeps a thread-local
stack of open system spans and records **self time** (duration − nested children on the same
thread); a span that ever nests another is flagged `nests` (sticky), listed apart as a "schedule
runner" and excluded from the total — its self time is mostly waiting for systems the executor ran
on other threads. Swapchain acquire wait shows up as the `prepare_windows` row.

## Replacing StandardMaterial as the toon/terrain base — investigated, not started (6 Nov 2026)

What the base is actually used for: toon reads `base_color`, `base_color_texture` (+ `uv_transform`)
via `pbr_bindings::material` (flags read as a `let` for Tint uniformity); terrain only `base_color`.
Hidden dependencies a standalone `Material` must re-provide: (1) **culling** — StandardMaterialKey
turns `double_sided` into `cull_mode: None`; robot (7 mats), rock, table2 and all trees are
doubleSided in their glTF. (2) **prepass normals** — ExtendedMaterial falls back to
`pbr_prepass.wesl`, which flips back-face normals of double-sided materials; the default
`prepass.wesl` a plain Material gets does not, so the edge detector would see inverted normals on
leaves. No asset uses normalTexture or alphaMode, so dropping those changes nothing today.
Bevy 0.20 material systems are mostly type-erased (`specialize_material_meshes`,
`queue_material_meshes`) and `extract_mesh_materials::<M>` is change-driven, so the steady-state
CPU win is expected to be small; the per-frame PBR cost (clusters, lights, shadow views, view bind
group) belongs to `MeshPipeline`/`PbrPlugin` and stays with any `Material`. Measure first.

## ToonMaterial / TerrainMaterial are standalone Materials — 6 November 2026

Done (ABI 13 → 14; `ToonMat` alias removed, use `ToonMaterial`). Surface fields on the material
(`base_color`, `base_color_texture`, `uv_transform`, `double_sided`) → struct-level
`#[uniform(0, ToonSurfaceUniform)]` + texture 1/2; lighting bindings unchanged at 100–107.
`ToonMaterialKey { double_sided }` → `specialize` sets cull mode (also runs for the prepass
pipeline: bevy's prepass calls the same `user_specialize`) and pushes `TOON_DOUBLE_SIDED`.
New `toon_prepass.wesl` replaces `pbr_prepass.wesl`'s back-face normal flip. Main pass now
also flips back-face normals for probe lighting (the old shader passed `double_sided = false`
— behaviour change, only visible on probe-lit double-sided meshes like the robot).
`enable_shadows() -> false` on both. Terrain base colour moved into `TerrainShading.base_color`.
Base colour texture is sampled unconditionally (white fallback) — no flags branch.
Shader testing: `gfx/shader_check.rs` uses `wesl` 0.6 (dev-dep; same as bevy_shader) with a
`Resolver` serving our files + stub bevy modules copied verbatim from bevy_pbr 0.20; every def
subset naga-validated; Tint verified all 26 variants on 2026-11-06. Stubs must track bevy
upgrades. Not yet run visually by the user at time of writing.
Also: profiling builds set `TRACE_CHROME` to `$TMPDIR/trace-<µs>.json` in `lib.rs::run` (cfg
`profiling`) unless already set.

## Scene pass replacement: plan written, not started — 6 November 2026 (Phase 1 landed; see the entry below)

`docs/archive/SCENE_PASS_PLAN.md`. Key verified facts it rests on: bevy 0.20's per-view graph is the
**Core3d schedule** (sets Prepass→MainPass→EarlyPostProcess→PostProcess; passes are `ViewQuery` +
`RenderContext` systems — post_process.rs is the in-repo precedent); prepass/depth textures are
bevy_core_pipeline, not bevy_pbr; `extract_meshes_for_gpu_building` is change-driven (static
scenes cheap — the recurring costs are specialize/queue/batch/preprocess/view-bind-group);
`SkinUniforms`/`extract_skins`/`prepare_skins` are pub (keep PbrPlugin → free skinning for the
player); asset WESL shaders get module paths from asset paths (shared toon-curve module is a
spike, V4). Architecture: own extract → instance storage buffer grouped by (pipeline, material,
mesh) → two pass systems in Core3d; authoring components (`MeshMaterial3d<T>`) unchanged;
material types migrate **atomically** (no double-draw) — terrain first, then a per-scene uniform
refactor (ABI 15, kills sync_toon_look's write-every-material), then toon wholesale, sky, then a
*measured* decision on evicting PbrPlugin (default: don't — stragglers/thumbnails/skinning live
there). Open verification items V1–V7 in the doc, most importantly who clears the prepass/colour
attachments when bevy's phases are empty (V2/V3). Phase 0 = capture the Systems-table baseline
before any code.

## Scene pass Phase 1: terrain is off MaterialPlugin — 7 November 2026

`src/game/gfx/scene_pass/` (mod/pipeline/terrain/pass) + `assets/shaders/scene/`. Terrain draws
through our own extract → instance buffer → two `Core3d` pass systems; `MaterialPlugin::<TerrainMaterial>`
replaced by a hand-written `init_asset` + `register_type`. Measurements live in
**`docs/SCENE_PASS_BASELINE.md`**, not here (they get re-taken every phase); the Performance panel
grew a **Save snapshot** button that writes `perf-snapshot-<secs>.md`. Phase 0's tables still need a
`cargo run-profiling` session, and nobody has *run* Phase 1 yet — it compiles, tests and
`web-check` pass, the visual checklist in SCENE_PASS_BASELINE.md §4 is unticked.

V1–V6 all resolved (details in SCENE_PASS_PLAN.md §5). The ones worth remembering:

- **Bevy's `early_prepass` and `main_opaque_pass_3d` early-return on the view's binned phases being
  *absent*, not empty**, and those phases come from bevy_core_pipeline — so they keep running with
  nothing of bevy's to draw. `early_prepass` renders depth into the view's *main* depth texture and
  `copy_texture_to_texture`s it into `ViewPrepassTextures.depth` **at the end of its pass**. So our
  passes run `.before` bevy's: attachments clear on first use (an `AtomicBool` per attachment), we
  clear, bevy loads, and the depth copy sees our geometry. Running after would have been silently
  wrong in two different ways.
- **Asset WESL shaders can import each other** (V4, and Phase 1 depends on it): the module path is
  the asset path (`assets/shaders/scene/terrain_io.wesl` → `package::shaders::scene::terrain_io`)
  and `ShaderLoader` loads every `ShaderImport::AssetPath` as a file dependency, so nothing needs to
  hold a handle. `shader_check.rs`'s resolver now mirrors the asset layout and only stubs bevy's
  modules. The shared toon-curve module is therefore available whenever Phase 2/3 wants it.
- **Per-view visibility without bevy_pbr is `RenderVisibleEntities`**, filled by
  `collect_visible_cpu_culled_entities` (bevy_render `ViewPlugin`, `PrepareAssets`), keyed by
  visibility class — `Mesh3d`'s class is registered by *bevy_camera*. Entities that aren't synced to
  the render world get `Entity::PLACEHOLDER` there but a correct `MainEntity`, which is all we key on.
- **The instance buffer must go through `encase` (`BufferVec`), not `bytemuck`**: glam `Mat3` is 36
  bytes, WGSL `mat3x3<f32>` is 48. Pod would shear every instance past the first.
- `@builtin(instance_index)` is `firstInstance + i` by WebGPU spec, so a draw's instance range *is*
  its slice of the buffer — no per-draw uniform.
- **Two unordered `RenderStartup` systems with a resource between them is a coin flip the loser never
  retries** (the schedule runs once; a missing `Res` just skips the system). The scene bind group
  layout is inserted at plugin build time for that reason. Conversely `chain_weak` *does* insert
  sync points for command-producing systems, so Prepare→Render command visibility is fine.
- Bevy's prepass leaves back-face culling **off** while its opaque pass turns it on; ours culls in
  both. Fixed in passing: the terrain skirt-normal fix-up now reaches the prepass (one vertex shader
  for both passes), closing the open end in GRAPHICS.md §17 / EDGE_DETECTION.md §7.

## Scene pass Phase 3: toon is off MaterialPlugin too — 7 November 2026

Done before Phase 2 (the scene-uniform refactor is simpler on top of our own pipeline, and this keeps
each commit to one kind of change). `scene_pass/terrain.rs` became the generic
`scene_pass/material.rs`: `SceneMaterialPlugin<M>` (M: `SceneMaterial`, i.e. `Material + AsBindGroup`
with a `ScenePipeline<M>` specializer type) does extract / `PreparedMaterial<M>` render asset (bind
group + `M::Data` as pipeline key) / per-view `queue_draws::<M>` grouped by `(material, mesh)`.
`SceneDraw.material` is the prepared `BindGroup` itself, so `pass.rs` knows no material types.

- **Skinning without porting it**: bevy_pbr's `extract_skins`/`prepare_skins` keep running while
  PbrPlugin is in the app; `SkinUniforms.current_buffer` is a storage buffer on every target we ship
  (`skins_use_uniform_buffers` is the WebGL2 path), bound as group 0 binding 2, and
  `SkinUniforms::skin_index(main_entity)` gives the joint offset at queue time → `SceneInstance.skin_index`.
  `prepare_skins` swaps current/prev buffers every frame, which is why our bind group is rebuilt every
  frame (it already was). `scene/toon_vertex.wesl` ports `skin_model` and the inverse-transpose normal.
- The toon pipeline derives `VERTEX_UVS_A` / `VERTEX_UVS_B` / `SKINNED` from the mesh layout under
  bevy's def names so the fragment shaders' `@if`s didn't change; a lightmapped mesh *gains* UV1 at
  bake time and `SpecializedMeshPipelines` keys on the layout, so it re-specializes by itself.
- The double-sided winding test now reads our instance flag (`scene_instance_winds_forward`) instead
  of bevy's `MESH_FLAGS_SIGN_DETERMINANT_MODEL_3X3_BIT`; same polarity.
- `VertexBufferLayout` is `bevy::mesh::VertexBufferLayout`, not in `render_resource`.
- `SpecializedMeshPipelines<P>` needs `P::Key: Send + Sync` for `init_resource` — bound it on the
  `ScenePipeline` trait.
- Engine-api untouched in this phase (its `impl Material for ToonMaterial` is dead code until Phase 2's
  ABI bump cleans it up). Measurements: `docs/SCENE_PASS_BASELINE.md` §3 — Phase 1 came out at
  ≈ −0.15 ms/frame, inside noise, as predicted; the Phase 0 snapshots the user first took were all
  the same build because the branch had been reset under the Phase 1 commit (restored by ff).

## Scene pass Phase 2: per-scene uniform, ABI 15 — 7 November 2026

`scene_pass::SceneUniform { sun_dir, sun_rgb, curve, probe(dims.xyz, cell.w) }` at group 0 binding 3,
filled every frame from `ToonLook` (now `ExtractResource<RenderApp>`, extracted whole — it's `Copy`).
`ToonShading` is `{source, unlit}`, `TerrainShading` lost `curve`, `sync_toon_look` / `ToonLook::apply` /
`ToonShading::set_sun` are gone, and the dead `impl Material for ToonMaterial` body went with them.
Shaders read `scene.curve` / `scene.sun_*` / `scene.probe`; the toon-curve block itself still takes the
curve as a parameter, so `toon_curve_matches_the_shaders` didn't change. Order of landing was 1 → 3 → 2:
doing the uniform on top of our own pipeline was simpler than threading a shared binding through
bevy's `MaterialPlugin`, and it kept each commit to one kind of change. `ExtractResourcePlugin` is
`bevy::render::extract_resource::ExtractResourcePlugin` (bevy_extract underneath; the trait is generic
over the `AppLabel`, so `impl ExtractResource<RenderApp> for T`).

## Timing collector rewritten hash-free; F9 snapshots — 7 November 2026

`collect_system_timings` was 1.2 ms/frame, the second row in its own table: a mutexed
`HashMap<String, _>` entry + `String` clone per span *exit* (~1000/frame), then a sort of 1000
`String`s with hash lookups in the comparator. Now `on_new_span` (once per system, bevy caches the
span) interns an `Arc<Slot>` into the span's extensions and a registry `Vec`; each exit is two
atomic adds; `absorb` works on parallel `Vec`s by slot index. Panel API unchanged. **F9** saves a
snapshot from any mode (heading says `(gameplay)`/`(editor)`), because the editor's `editor_ui`
(~1.8 ms) dominated every table and measurements should be gameplay-only.

Gotcha that bit us: `perf-snapshot-*.md` is written into whichever checkout is running, and a
parallel worktree (`hfi/af456d63…`) implements the same scene pass with different module names
(`scene_pass::toon`, `extract_probe_images`) — the row names are the only way to tell which build a
snapshot is from. Two of the user's "HEAD" snapshots were from that other build.

## Scene pass Phase 4: the sky, and what's left — 7 November 2026

`SkyDomeMaterial` is a third `SceneMaterialPlugin`, in a new `SceneLayer { Opaque, Background }`.
Background = no depth *write*, **no prepass variant at all**, sorted last (`order_scene_draws`). The
missing prepass variant is load-bearing: `atmosphere.rs` reconstructs world position from prepass
depth, so a sky that wrote depth would be fogged as a surface ~900 m away. The sort is about
overdraw, *not* correctness — the prepass has settled depth before the opaque pass, so a sky
submitted first would be rejected anyway, just after being shaded over the whole screen. The sky's
`specialize` is gone; culling (camera inside the sphere) and depth-write come from the layer.
`scene/toon_io|toon_vertex.wesl` renamed `mesh_io|mesh_vertex` — three materials share them now.

**Snapshots carry their build**: `build.rs` stamps `BUILD_COMMIT` (short HEAD hash; re-runs on
`.git/HEAD` and the branch ref file, and handles `.git` being a *file* in a worktree), and it is in
both the heading and the file name. No `-dirty` marker on purpose: build.rs only re-runs on its
watched paths, so the marker would go stale in the misleading direction.

**Measured, gameplay, build 19225e1**: whole scene pass ≈ 0.27 ms of a 7.6 ms frame. But bevy_pbr
still costs **~0.5 ms** with nothing of ours in its phases — `prepare_clusters_for_gpu_clustering`
0.24 (clustered lighting, in a fully baked game), `prepare_preprocess_bind_groups` 0.10, and ~0.15
across eight `write_binned_instance_buffers` instantiations. That is twice our own pass and the
first real argument for Phase 5; a cheaper probe first is to drop the `BakedSun` `DirectionalLight`
(it only lights `StandardMaterial` previews) and see if the clustering row goes with it.

## Scene pass Phase 5: bevy_pbr is out — 8 November 2026

Decided by measurement: on `bc2b5fe` in gameplay, with none of our geometry in bevy's phases,
bevy_pbr still cost ~1.5 ms/frame (`prepare_clusters_for_gpu_clustering` 0.40, `prepare_lights`
0.16, GPU preprocessing ~0.75 across systems, mesh/view bind groups, skins, prev-frame transforms).
Three commits: `4a0e889` (thumbnail rig camera left *active* across F1 → every per-view system ran
2×; `drive_thumbnails` is editor-only so a mid-flight job froze with the camera on), `1879cc0`
Phase 5a (`UnlitMaterial` in engine-api, ABI 16, `SceneLayer::Transparent`; ghosts/disc/blob
shadows/cafe ghost on it; sun cone + cafe thumbnail tints are toon `unlit=1`; thumbnails
`ConvertToToon` → flat; all `DirectionalLight`/`GlobalAmbientLight` gone; cafe thumbnail cameras
switch off after 120 frames), and Phase 5b (`PbrPlugin` + `GizmoRenderPlugin` disabled).

What Phase 5b had to replace and why:
- **Gizmos were the real blocker.** `bevy_gizmos_render` installs its 3D pipeline only if
  `is_plugin_added::<PbrPlugin>()`, builds it on `MeshPipeline`'s view layout, and every type the
  pipeline uses (`GpuLineGizmo`, `DrawLineGizmo`, the uniform bind group) is private. So
  `scene_pass/gizmos.rs` is a from-scratch renderer over the *public* main-world half
  (`GizmoHandles::handles()`, `GizmoAsset::buffer()` with pub `list_/strip_positions/colors`,
  `GizmoConfigStore::get_config_dyn`), with bevy's `lines.wesl` copied to `shaders/gizmos/`. It
  draws in a `Core3d` system `.after(main_transparent_pass_3d)` — no phase items, no
  `RenderCommand`s — reusing our bind group 0 (the shader declares only `view`; a layout with more
  bindings is fine). Joints and retained `Gizmo`s unsupported (unused here); `GizmoLineStyle` is
  `#[non_exhaustive]`, so unknown styles draw solid.
- **Skinning** (`scene_pass/skin.rs`): joint_world × inverse_bindpose per joint of each visible
  `SkinnedMesh`, rebuilt every frame into a `BufferVec<Mat4>` (one player, ~60 joints). Same matrix
  bevy computes.
- **`StandardMaterial` stays as an asset**: `init_asset` + `register_asset_reflect` +
  `register_type::<MeshMaterial3d<StandardMaterial>>` in lib.rs (bevy_world_serialization panics on
  an unregistered component type and glTF scenes carry that component). Nothing renders it.
- Still in `DefaultPlugins` and fine without pbr: `bevy_light::LightPlugin` (separate entry),
  `bevy_gizmos::GizmoPlugin`, bevy_core_pipeline (its `early_prepass`/`main_opaque_pass_3d` still run
  on empty phases and still own the attachment clears when we draw nothing), `GpuPreprocessingSupport`
  (bevy_render), bevy_egui (bevy_pbr is only a dev-dep there), avian (gizmos only).
- `UniformComponentPlugin<C>` works for render-world-spawned components (that is how bevy_gizmos_render
  used it); bevy's tuple `IntoScheduleConfigs` stops at 20 systems — nest.

## Frame pacing after Phase 5; the prepass folded into the colour pass — 8 November 2026

Six gameplay snapshots on `f6fbe43` vs two on `bc2b5fe`: render busy 7.3 → 3.0 ms, main 6.4 → 4.2,
frame 8.75 → 7.3, and the acquire wait went 0.13 → 1–4 ms. **The wait is idle, not work**: the
render thread now reaches `get_current_texture` long before a drawable is free. Two reading traps:
`prepare_windows`' self-time row *contains* the acquire wait (the `frame_pacing` brackets sit around
it), so it is counted in both the header and the table and inflates "system work" by ~3 ms; and no
CPU row can show what paces a 7.3 ms frame when main is 4.2 and render busy 3.0.

What paces it (from evidence I could get without running the app): machine is an **M1 Pro, built-in
ProMotion panel (max 120 Hz = 8.33 ms)**, vsync off (`editor_settings.json`), and wgpu-hal 30
honours Immediate on Metal via `displaySyncEnabled = false` — so a 7.3 ms floor is *faster than any
refresh pacing could give*, which leaves the GPU. The editor shows no wait only because its main
thread (~7.6 ms, `editor_ui`) is the long pole there; the A/B bench can't see GPU cost unless the
frame is GPU-bound *and* the effect is a big share of it. GPU suspects, verified in source:
the camera has **no `Msaa` component → bevy's default `Sample4`** on a 1920×1080 HDR target
(post_process.rs/atmosphere.rs bind the prepass textures as `*_multisampled`); bevy's
`ColorAttachment::get_attachment` always `Store`s the multisampled texture as well as resolving;
and bevy's `early_prepass` / `main_opaque_pass_3d` **begin a render pass even with empty phases**
(their `is_empty` checks only guard the draw calls), i.e. a full load+store of every MSAA
attachment twice more per frame. `main_transparent_pass_3d` does skip when empty.

**Folded the prepass** (user's call): `scene_pass` draws colour + depth + `ViewPrepassTextures.normal`
as colour target 1 (`NORMAL_PREPASS_FORMAT`), in `Core3dSystems::Prepass` `.before(early_prepass)` so
bevy's depth copy still sees our geometry; `toon_prepass.wesl` / `terrain_prepass.wesl` deleted,
`FragmentOutput` gained `@location(1) normal`. Layers that must leave no normal (sky, transparent)
keep the output but get `ColorWrites::empty()` on target 1. Views without `NormalPrepass` (both
thumbnail rigs — plain `Camera3d::default()`) have no normal texture, so `SceneViewKey.normal_target`
(from `Has<NormalPrepass>` on the render view — bevy's `extract_camera_prepass_phase` inserts the
marker, and `prepare_prepass_textures` creates the texture on the same condition) drops target 1 and
sets `SCENE_NORMAL_TARGET`, under which the shaders drop the output: wgpu itself only `log::debug`s an
unmatched fragment output, but WebGPU/Dawn wants outputs and targets to agree. `shader_check` now
toggles that def for every scene fragment shader. Trade-off noted in `order_scene_draws`: on a
desktop (IMR) GPU the prepass bought early-Z against overdraw; opaque draws are not distance-sorted.
Unmeasured — `SCENE_PASS_BASELINE.md` §3.7 says what to look at (frame floor + wait, not the table).

## Bevy's empty 3D passes suppressed; the frame floor is not our geometry — 8 November 2026

Post-fold snapshots (four clean ones on `f6fbe43` + the folded build): render busy 3.0 → 2.8,
frame **unchanged** (7.7–8.1), wait up to ~4.3. Removing GPU work converted 1:1 into acquire wait →
the pacer is not our geometry pass; compositor pacing vs fixed GPU work (post passes / MSAA
traffic / egui) is still undecided, and only a Metal System Trace can split them (per-encoder GPU
track + display track; `xcrun xctrace record --template 'Metal System Trace' --attach game_engine`,
then `xctrace export` to XML for analysis). MSAA stays ON for now — it is the only geometry AA
(4×, bevy's default, the camera sets none; FXAA alone is weaker) and the user doesn't want the look
changed blind.

`suppress_bevy_core3d_phases` (scene_pass/mod.rs): for every view in `SceneDraws` (entries only
exist non-empty), remove its `retained_view_entity` from the five 3D phase maps
(Opaque3dPrepass/AlphaMask3dPrepass/Opaque3d/AlphaMask3d binned + Transparent3d sorted). Verified in
bevy 0.20 source: the pass systems early-return on the entry being *absent* — before
`begin_tracked_render_pass` — while `is_empty` only guards draws, so an empty pass still cost a full
MSAA load+store+resolve ×2. Ordering is load-bearing: must run **after** `PrepareResources`
(`prepare_prepass_textures` keys `ViewPrepassTextures` creation on those same maps;
`prepare_core_3d_depth_textures` reads cameras directly) and **before** the camera driver
(`RenderGraphSystems::Render`) — it sits in `PrepareBindGroups`. The absent-phase return also skips
bevy's depth copy (same function, after its pass), so `scene_pass` now does the
`copy_texture_to_texture` into `ViewPrepassTextures.depth` itself after its render pass. Views
without scene draws keep their phases so bevy's opaque pass still clears them — that is what paints
a thumbnail rig's background while the subject loads (black-until-drawn would fool the readback's
non-background test and cache empty thumbnails).

## First Metal System Trace of gameplay (`gpu.trace`) — 8 November 2026

**`tools/gpu-trace.py` now automates all of this** (exports, cmdbuffer-label join, present-window
detection, per-pass ms/frame table). Read with `xcrun xctrace export --xpath …table[@schema="…"]`; the useful tables are `metal-gpu-intervals`
(per-channel GPU time), `metal-application-command-buffer-submissions` (wgpu makes one command buffer per
bevy pass, so its label names the pass — join on `cmdbuffer-id`), `gpu-performance-state-intervals` and
`ca-client-present-request`. `metal-object-label` ids are **recycled**: a last-label-wins join mislabels.

**Only 1.0–2.3 s of the 16 s trace is real presenting**: after that there are no `Present` command
buffers and no 2D/egui passes, and the 3D passes run at an exact 60 Hz with the GPU at Minimum/Medium
clock — the window was presumably covered (Instruments in front). Check for presents before reading a trace.

Presenting window (165 frames, mean 7.5 ms, GPU at Maximum clock): engine GPU busy 76 %, WindowServer
30 %, union 82 % — **GPU-bound, and the compositor is ~a quarter of the GPU**. Per frame: scene_pass
vertex 2.4 ms (+0.64 frag) — `LOD_DISTANCES_SQ[0]` is 500 m but the load ring reaches ~360 m, so every
terrain chunk is always LOD0 (~130k tris each); atmosphere 1.04; edges 0.79; the presentation Camera2d at
window res 3456×2234 ≈ 1.07 (sprite 0.61 + its own `Fxaa` 0.34 + upscaling 0.12); 3D fxaa 0.18; depth
copy blit 0.23; tonemapping 0.12; egui 0.02. WindowServer ≈ 2.3 ms/frame (not direct-to-display).

## The presentation Camera2d: Msaa::Off, no Fxaa — 8 November 2026

The in-game `Camera2d` (and the menu's) now carries `Msaa::Off` and lost its `Fxaa`. Verified in
bevy 0.20 source: `Camera` *requires* `Msaa`, default `Sample4`, so the 2D passes were drawing the
fullscreen sprite into a 4× multisampled window-size (3456×2234) texture and resolving it; bevy_ui
(`bevy_ui_render/render_pass.rs`) and bevy_egui 0.43 (`render/render_pass.rs`) both render into
`get_unsampled_color_attachment()` with hardcoded 1-sample pipelines, so UI/egui never touched the
MSAA texture and don't care. The sprite pipeline specializes on the view's msaa. Expected ~0.8–1 ms
GPU/frame back (fxaa-at-window-res 0.34 + most of the 2D passes' 0.7); re-measure with
`tools/gpu-trace.py`. The 3D camera keeps `Msaa` default Sample4 deliberately (only geometry AA).

**Dropping the presentation camera entirely was investigated and rejected**: it hosts
`PrimaryEguiContext` + `IsDefaultUiCamera` (plugin HUDs); 3D direct-to-window would shade 7.7 Mpx
instead of 2.07 Mpx in the scene pass *and every post pass* (~3.7×) and lose the fixed-1080p pixel
look; a custom blit node shades the same pixels the sprite does and saves nothing once MSAA is off.
