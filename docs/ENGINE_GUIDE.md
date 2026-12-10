# The engine, start to finish

A plain-English tour of everything in this repository: what happens from the
moment the binary starts to the moment a pixel reaches the screen, which parts
of Bevy we lean on and which we replaced, how the world is stored and
streamed, how the lighting is made, how the editor and the plugins fit on top,
and how the pieces talk to each other.

Written 2026-12-10 against `main` at `59d0f01` (Bevy 0.20, avian3d 0.8,
bevy_egui 0.43, engine-api ABI 22, `world.meta` v9, lightmaps v16, probes v15).
Where a subsystem has its own deep reference this guide summarises it and
links out; it doesn't repeat the maths. File paths are relative to the repo
root. For "what is wrong or slow right now", see the two companion reviews,
[`REVIEW_BUGS.md`](REVIEW_BUGS.md) and [`REVIEW_PERFORMANCE.md`](REVIEW_PERFORMANCE.md).

**Contents**

1. [What the engine is](#1-what-the-engine-is)
2. [The repository](#2-the-repository)
3. [From launch to the first frame](#3-from-launch-to-the-first-frame)
4. [What we use from Bevy, and what we replaced](#4-what-we-use-from-bevy-and-what-we-replaced)
5. [The world: terrain, objects and files](#5-the-world-terrain-objects-and-files)
6. [Streaming: how the world arrives](#6-streaming-how-the-world-arrives)
7. [The renderer](#7-the-renderer)
8. [Baking: where the light comes from](#8-baking-where-the-light-comes-from)
9. [Physics, the player and the camera](#9-physics-the-player-and-the-camera)
10. [The editor](#10-the-editor)
11. [Plugins](#11-plugins)
12. [cafe-sim, the worked example](#12-cafe-sim-the-worked-example)
13. [Native and web](#13-native-and-web)
14. [One frame, in order](#14-one-frame-in-order)
15. [Building, testing and measuring](#15-building-testing-and-measuring)
16. [Where to read next](#16-where-to-read-next)

---

## 1. What the engine is

It is a 3D world editor and game runtime in one binary. You open a
*project*, which names a set of *worlds* (levels) and a set of *plugins*
(game code). You land in a docked editor where you sculpt and paint terrain,
place meshes, lights and plugin objects, bake the lighting, and save. Press
F1 and the same window becomes the game: the editor steps aside, the plugins
start, and you walk around the world you just built.

The look is fixed and deliberate: **flat, banded "toon" shading from
pre-computed light, with dark outlines drawn on top.** Three decisions follow
from that look and explain most of the code:

1. **All light is baked.** The sun, the sky, bounce light and every placed
   lamp are computed offline (Shift+B) into textures. At runtime no shader
   loops over lights, there are no shadow maps and no light clustering. A
   pixel's brightness is a number read from a texture.
2. **The banding is one function.** That number goes through the *toon
   curve*, a per-world setting that snaps it into a handful of bands, and is
   multiplied by the surface colour. That function decides what the game
   looks like more than any light setting does.
3. **Outlines are a screen-space post-process.** After the scene is drawn,
   one fullscreen pass compares neighbouring pixels' depth and surface
   direction and darkens wherever they jump.

Because of (1), Bevy's own physically based renderer has nothing to do, so
we turned it off and draw everything through a small renderer of our own
(§7). That is the single biggest architectural fact about the engine.

It runs natively (macOS, Windows, Linux) and in the browser (WebGPU). The
browser build is the same code with a few platform swaps (§13).

---

## 2. The repository

| Path | What lives there |
|------|------------------|
| `src/` | The engine itself (the `game_engine` binary and `game_engine_lib`) |
| `src/game/` | The runtime: world, streaming, terrain, objects, baking, rendering, physics, animation |
| `src/editor/` | Everything that exists only for authoring: tools, panels, undo, prefabs, thumbnails |
| `src/menu/`, `src/ui/` | The engine's own main menu and the small bevy_ui widget kit plugins can copy |
| `src/script_host.rs` | Loads, runs, hot-reloads and unloads plugins |
| `src/storage/` | One async file API over `std::fs` (native) and OPFS (browser) |
| `crates/engine-api/` | The shared contract between the engine and plugins: types both sides must agree on |
| `plugins/` | Game code: `cafe-sim` (the real game), `example`, `example2` (small demos) |
| `projects/{id}/project.toml` | Which plugins and worlds a project uses, and which world opens first |
| `worlds/{id}/` | Level data on disk (not in git) — §5 |
| `assets/` | Meshes, textures, shaders, prefabs. `build.rs` writes a manifest of it, because the browser cannot list directories |
| `assets/shaders/` | WESL shaders (and one plain WGSL compute shader for the bake) |
| `tools/` | Web build/serve scripts, a Chrome-based shader checker, trace and bundle tools, the brew lab launcher |
| `index.html` | The browser start page: downloads the engine, lists worlds in browser storage, imports world zips |
| `docs/` | References like this one. Finished plans live in `docs/archive/` |

The engine is one large crate (~45k lines). Plugins are separate crates so
that editing game code never rebuilds the engine.

---

## 3. From launch to the first frame

### 3.1 Building the app

`src/main.rs` calls `game_engine_lib::run()` (`src/lib.rs`). On the web the
same function is the wasm entry point. It builds a Bevy `App` in this order:

1. A custom asset source named `world`, pointing at the working directory,
   so chunk files can be loaded as `world://worlds/{id}/chunks/...`.
2. Avian's physics debug renderer (collider wireframes, off by default).
3. Bevy's `DefaultPlugins`, adjusted:
   - the log plugin gets a custom tracing layer that times every system for
     the editor's Performance panel (only populated in profiling builds);
   - images default to *nearest* filtering (the pixel-art look for UI and
     textures — everything that must be smooth sets a linear sampler
     explicitly);
   - the window starts without vsync;
   - **`PbrPlugin` and `GizmoRenderPlugin` are disabled** (§4);
   - on macOS and the web the GPU timestamp-query feature is refused, because
     Metal has only 32 timestamp buffers per GPU and Bevy's diagnostics leak
     them until the device dies during a long bake.
4. Our glTF extension handler, slotted between the glTF plugin's build and
   finish steps, so every loaded mesh carries its authored material in a form
   we can convert (§7.3).
5. Bevy's render diagnostics (per-pass GPU times where the hardware allows),
   avian's physics plugins, and then our own plugins: storage, settings, UI,
   projects, menu, the simulation (which pulls in the world and graphics
   plugins), the editor, and the script host.

### 3.2 The state machine

```
AppState::Starting ──▶ AppState::MainMenu ──▶ AppState::InGame
                                                  │
                         EditorMode::Editor ◀─F1─▶ EditorMode::Gameplay
                         SimulationState::Running ◀──▶ Paused (plugins only)
```

- `AppState` is the big switch. `Starting` exists for one frame; the first
  `Startup` system moves to `MainMenu`.
- `EditorMode` decides who drives the camera and whether plugins run. The
  default is `Editor`.
- `SimulationState::Paused` exists for plugins that want to freeze time. The
  engine never pauses by itself and has no pause menu of its own.

Systems are grouped into sets that carry these conditions (`SimSet`,
`GfxSet`, `WorldSet`, `TerrainSet`, `EditorSet`), so a system only states
which set it belongs to rather than repeating the run conditions.

### 3.3 The main menu

On `MainMenu` a 2D camera and a bevy_ui screen appear. The projects plugin
has already scanned `projects/*/project.toml` (natively a directory walk; on
the web an async listing of browser storage, with a seeded fallback project
until it lands). Each project is a button. Clicking one stores the manifest
as the `ActiveProject` resource and switches to `InGame`. "New project"
writes a fresh manifest.

### 3.4 Entering the game

`OnEnter(AppState::InGame)` fires several systems at once:

- **World choice.** The active project's `start_world` becomes the terrain
  `WorldConfig`, so the right folder under `worlds/` is opened.
- **Simulation setup** (`src/game/simulation.rs`): spawns the player (the
  robot glTF, a kinematic avian body with a capsule collider, marked to be
  toon-converted and lit from the probe volume, with a blob shadow), spawns
  the one 3D camera and its HDR render target sized to the window, and calls
  the world setup, which spawns the `BakedSun` (just a transform the bake
  reads its direction from) and a small debug cone.
- **Sky:** the sky dome is spawned.
- **Animation:** the robot's animation graph (idle, run, jump) is built.
- **Terrain bootstrap** (`src/game/world/terrain/bootstrap.rs`): loads
  `world.meta` asynchronously (or creates a fresh world), then inserts the
  `TerrainWorld` resource with the metadata, palette, environment and chunk
  index. From then on streaming takes over (§6).
- **Plugins:** the script host loads every plugin the project declares and
  calls each one's `register`. Because the editor is the default mode, none
  of them is *started* yet (§11).

A few frames later chunks start arriving, the camera sees terrain, and the
editor's dock is drawn around it.

### 3.5 Leaving the game

`OnExit(InGame)` despawns everything tagged `GameEntity` (terrain, objects,
the player, the camera), unloads every plugin (stripping the components their
scripts added, running their teardown, flushing their save files), and
resets the world resources. The main menu comes back.

---

## 4. What we use from Bevy, and what we replaced

Bevy is used as an ECS, an app framework, an asset system, a window and input
layer, a glTF and animation pipeline, a UI toolkit and a *renderer
framework*. It is not used as a renderer.

### 4.1 Used as-is

| Bevy part | What we use it for |
|-----------|--------------------|
| ECS, schedules, states, messages, observers | Everything. One global observer converts every spawned glTF scene to toon materials |
| `bevy_asset` | Loading meshes, textures, chunk files (custom loaders for `.terrain`, `.objects`, `world.meta`, the asset manifest) |
| `bevy_winit`, input | The window, keyboard and mouse |
| `bevy_gltf`, `bevy_scene` | Loading and spawning glTF scenes (with our own extension handler, §7.3) |
| `bevy_animation` | The player's animation graph and blends |
| `bevy_render` | The render world, extraction, GPU resources, the pipeline cache, `AsBindGroup`, mesh upload and allocation, visibility and frustum culling, render layers, skinned-mesh data, image readback (thumbnails) |
| `bevy_core_pipeline` | The `Core3d` schedule our passes slot into, cameras, the HDR target, MSAA, the depth and normal prepass *textures*, `Tonemapping::Linear`, upscaling to the target |
| `bevy_sprite_render` | One full-window sprite that shows the 3D image in gameplay |
| `bevy_ui` + widgets + UI picking | Player-facing UI: the main menu and every plugin HUD and menu |
| `bevy_gizmos` (main-world half) | Immediate-mode lines: selection boxes, the transform gizmo, light markers, the cafe grid |
| `bevy_picking` `MeshRayCast` | The editor's cursor ray against meshes; the gameplay interaction probe |
| `bevy_light` (plugin only) | Still registered (main-world half); no light entity exists anywhere |
| Diagnostics, log, tracing | Frame times, the Performance panel, Chrome traces in profiling builds |

### 4.2 Turned off or replaced

| Bevy part | Why it is off | What does the job instead |
|-----------|---------------|---------------------------|
| `PbrPlugin` (StandardMaterial, clustered lights, shadow maps, GPU mesh preprocessing, the `mesh_view` bind group) | Nothing reads real-time lighting; it cost ~1.5 ms a frame doing nothing | `src/game/gfx/scene_pass/` — our own extraction, instance buffer, pipelines and one render pass (§7.4) |
| `StandardMaterial` | Does not exist in the app at all | `ToonMaterial` (lit surfaces) and `UnlitMaterial` (translucent overlays), both in engine-api |
| `GizmoRenderPlugin` | Its 3D pipeline is built on `PbrPlugin` | `scene_pass/gizmos.rs`, our own line renderer over Bevy's public gizmo data |
| Bevy's glTF→StandardMaterial handler | Went away with `PbrPlugin` (and silently left every mesh white for a week) | `register_gltf_surface_handler` attaches the authored `GltfMaterial`; conversion builds a `ToonMaterial` from it |
| Bevy lights (directional, point, spot, ambient) | All light is baked | Lightmaps, probes and the per-scene uniform (§7.5) |
| `IrradianceVolume` | Compiled out of every wasm build | Our own probe volume (§7.5.3) |
| `DistanceFog`, `VolumetricFog` | Only reached StandardMaterial / needed real-time sun shadows | Our own atmosphere post-process (§7.6) |
| FXAA, TAA, bloom, SSAO, LUT tonemapping | Not part of the look | MSAA ×4 for geometry; the edge pass antialiases its own lines |
| Audio, gamepads, sysinfo, morph targets, KTX2 | Unused | Left out of the bevy feature list to cut build time (`docs/BUILD_TIMES.md`) |

### 4.3 Third-party crates that matter

- **avian3d 0.8** — physics: static trimesh and heightfield colliders, the
  player's kinematic body, shape casts and ray casts.
- **bevy_egui 0.43 + egui_dock** — the editor chrome. Never add `egui`
  directly; it must match bevy_egui's version.
- **rkyv** — zero-copy binary serialisation for every level file.
- **exr** — reading and writing the baked lightmaps (multi-layer half-float
  OpenEXR).
- **libloading** — opening plugin dylibs natively.
- **wasm-bindgen / web-sys** — browser storage (OPFS) and the wasm entry point.
- **wesl / naga** (tests) — compiling every material shader variant in
  `cargo test`.
- **rayon** — parallel CPU baking (single-threaded on wasm).
- **zip, toml, crc32fast** — world bundles, manifests, file checksums.

---

## 5. The world: terrain, objects and files

### 5.1 The shape of a world

A world is an endless grid of **chunks**. Each chunk is 256 × 256 height
samples ("tiles") at 0.25 m spacing, so 63.75 m on a side; neighbouring
chunks share their edge row of samples. A chunk that was never edited does
not exist on disk and reads as flat ground at height 0.

Each chunk can carry:

- **Heights** — quantised to 16 bits between the chunk's min and max.
- **Paint** — per tile, which ground layer shows (a base layer, an overlay
  layer, how far the overlay is blended in, and flags such as "set by a
  rule"). Four bytes a tile, run-length encoded on disk.
- **Placed entities** — the things you put there (§5.3).
- **Baked lighting** — lightmaps and an irradiance probe grid (§8).

The world as a whole has one `world.meta` file: terrain configuration, the
index of which chunks exist, the **terrain palette** (the list of ground
layers: a texture, an optional tint, tiling, a blend style), automatic paint
rules, the **environment** (sun direction and colour, ambient, the toon
curve), which plugins the world needs, each plugin's own saved data, and the
counter that hands out placed-entity ids.

### 5.2 Files on disk

```
worlds/{id}/
  world.meta                          world metadata (v9)
  chunks/chunk_X_Y.terrain            heights + paint (v3)
  chunks/chunk_X_Y.objects            placed entities (v7)
  chunks/chunk_X_Y_lightmap.v16.exr   terrain lighting: three maps in one EXR
  chunks/chunk_X_Y_probes.v15.bin     probe grid for moving objects
  objects/obj_{id}_{k}_lightmap.v16.exr   per sub-mesh object lighting
assets/prefabs/{name}.prefab          prefab definitions (global, v2)
projects/{project}/saves/{plugin}/    plugin save files (§11.6)
```

Every binary file is an rkyv archive inside a small frame: a magic number, a
format version and a CRC. Older versions of most files are read by `legacy`
modules, upgraded in memory and rewritten as current on the next save.
Lighting files put their version in the *file name*, so a stale bake is
simply not found (with a warning) rather than misread. The project rule is
that format bumps are free in this phase of development: when a cleaner
design needs it, bump the version and recreate old worlds.

On the web these same paths are keys in the browser's origin-private file
system (OPFS), byte for byte. That is what makes world sharing nearly free:
a world zip made natively unpacks straight into browser storage
(`docs/WORLD_SHARING.md`).

### 5.3 Placed entities

Anything you place is a **placed entity** with a stable 64-bit id, a
transform, the chunk it is filed under, and a **kind**:

| Kind | What it is |
|------|-----------|
| Mesh | A glTF scene; optionally with a static trimesh collider |
| PointLight / SpotLight | A bake input only — nothing is spawned for it at runtime; the editor draws a gizmo |
| Empty | A bare transform, usually to carry a plugin script (a spawn point) |
| Group | An organisational folder. Members point at it by id and keep their own world transforms; there is no transform parenting |

An entity can also carry **script bindings** (a plugin name, a script name
and typed properties, §11.4) and, if it is the root of a prefab instance, a
link to the prefab plus its per-member overrides.

**Prefabs** are reusable templates with linked instances. Only the instance
root is stored in a chunk; when it spawns, its members are expanded from the
definition, with a stable mapping between the definition's local ids and the
world ids so re-expanding never shuffles them. Editing the prefab updates
every instance (immediately with Apply, otherwise on next load). Overrides
are recorded per member and per section (transform, name, kind, scripts) by
diffing live state against the definition whenever a snapshot is taken.

### 5.4 Saving

Shift+S (or File ▸ Save) sends one save message that several systems react
to, in order:

1. Each loaded plugin's **level-data hook** is asked for its blob, which goes
   into `world.meta`'s plugin data.
2. **Terrain:** the dirty chunks' heights and paint are copied out and
   written on a background task (natively) or a browser future (web);
   `world.meta` is always rewritten, because the environment and plugin data
   can change without any chunk changing.
3. **Objects:** every dirty chunk's placed entities are serialised (prefab
   members skipped, roots re-diffed for overrides) and written.

Chunks with unsaved edits are never unloaded by streaming, so an edit can't
be lost by flying away from it (but see `REVIEW_BUGS.md` for the gaps).

---

## 6. Streaming: how the world arrives

The world streams around a point called `WorldFocus`: the editor camera while
authoring, the player in gameplay. Every frame (`src/game/world/streaming.rs`):

1. **Decide the ring.** Chunks within 4 chunks of the focus (Chebyshev
   distance, so a 9 × 9 square, about ±290 m) should be loaded; chunks
   beyond 6 are unloaded unless they have unsaved edits or the undo history
   still refers to them.
2. **Start loads**, nearest first. Natively the `.terrain` and `.objects`
   files go through Bevy's asset server; on the web four OPFS reads are
   started per chunk (terrain, objects, lightmap, probes).
3. **Launch meshing.** When a chunk's files have arrived, its heights are
   written into the shared `HeightmapData` (on the main thread, because
   physics and gameplay query it), and a background task builds everything
   heavy at once: four levels of detail of the terrain mesh with skirts, the
   heightfield collider data, the decoded lightmap and the decoded probe
   grid. Chunks without a file are generated flat.
4. **Finalise**, at most two chunks a frame: upload the meshes, spawn the
   chunk entity with its own `TerrainMaterial` (its lightmap and paint map
   bound), attach the collider, hand the probes to the probe store, and spawn
   the chunk's placed entities.

Placed meshes then load their glTF scenes; once a scene spawns, the global
observer converts it to toon materials (§7.3), and a separate system applies
each sub-mesh's baked lightmap when its file has been read.

Terrain level of detail swaps the chunk's mesh by camera distance with
hysteresis, re-checked only after the camera moves 15 m. The default
thresholds (500 / 1000 / 2500 m) sit beyond the load ring, so in practice
almost everything draws at full detail (`REVIEW_PERFORMANCE.md` P1).

---

## 7. The renderer

This is the part that most differs from a stock Bevy game. Read
[`GRAPHICS.md`](GRAPHICS.md) for the file-and-binding level reference,
[`LIGHTING.md`](LIGHTING.md) for the lighting model,
[`EDGE_DETECTION.md`](EDGE_DETECTION.md) and
[`ATMOSPHERE.md`](ATMOSPHERE.md) for the two post passes.

### 7.1 The big picture

```
MAIN WORLD (Update / PostUpdate)
  streaming delivers chunks, lightmaps and probe grids
  glTF scenes are converted to toon materials
  ToonLook follows the environment + time of day
  the probe volume fills the cells that just came into range
  editor: egui builds the dock; gizmos are recorded
        │  extract (copy what the GPU needs into the render world)
        ▼
RENDER WORLD — the one 3D camera → GameRenderTarget (HDR, MSAA ×4, window- or tab-sized)
  probe uploads written into the volume textures
  Core3d schedule:
    scene_pass   ONE pass: colour + depth + normals (for the outline pass)
                 layers: opaque → sky → transparent (back to front)
                 then copy depth for the post passes
    gizmo lines
    tonemapping  (Linear: just a clamp, no curve)
    edge detection   (outlines, per MSAA sample)
    atmosphere       (fog + god rays)
    upscaling to the target
        ▼
PRESENTATION
  gameplay: a 2D camera shows the target as a full-window sprite, bevy_ui on top
  editor:   egui draws the dock; the viewport tab shows the target as a texture
```

### 7.2 Cameras and the render target

There is **one** 3D camera (`PlayerCamera`). It always renders into an
off-screen half-float image, `GameRenderTarget`, never straight to the
window. In gameplay that image is exactly the window's size in physical
pixels and is shown by a sprite on a separate 2D camera, so there is no
resampling. In the editor the image is resized to the viewport tab (after the
size has been stable for two frames) and egui draws it as a texture. bevy_ui
draws above egui, so a plugin's HUD would sit over the editor if one were
visible there.

The camera carries depth and normal *prepass markers* — not because Bevy's
prepass runs (it doesn't), but because those markers make Bevy create the
depth-copy and normal textures our scene pass writes and the post passes
read. It uses `Tonemapping::Linear` (a clamp with no curve — the toon bands
need linear values, and `Tonemapping::None` drops the clamp) and Bevy's
default MSAA ×4.

The same camera has two drivers: the editor's fly camera in Editor mode, the
gameplay follow camera (first or third person) in Gameplay mode.

A few other cameras exist: the main-menu 2D camera, the editor's thumbnail
rig (an offscreen 3D camera on render layer 7, far below the world), and
cafe-sim's shop thumbnail cameras (layers 8+).

### 7.3 Materials, and turning glTF into them

There are four material types, all drawn by the scene pass:

| Material | Used for | Where it is defined |
|----------|----------|---------------------|
| `ToonMaterial` | Every lit object: placed meshes, the player, plugin pieces, glass | `crates/engine-api/src/toon_material.rs` (shared with plugins) |
| `TerrainMaterial` | Terrain chunks: painted layers + baked light | `src/game/world/terrain/material.rs` |
| `SkyDomeMaterial` | The sky sphere that follows the camera | `src/game/world/sky.rs` |
| `UnlitMaterial` | Translucent overlays: placement ghost, brush disc, blob shadows, plugin previews | `crates/engine-api/src/unlit_material.rs` |

A `ToonMaterial` holds a base colour, an optional texture and UV transform,
whether it is double-sided, whether it is alpha-blended glass, which
**light source** it reads (a baked lightmap, or the probe volume for things
that move), and the lighting textures themselves (lightmap, sun map,
indirect map, the four probe volume textures).

**glTF conversion.** Bevy's glTF loader no longer attaches a material on its
own; our extension handler puts a `GltfSurface` (a handle to the authored
glTF material) on every mesh primitive. Nothing draws that. When a scene
finishes spawning, the global `on_scene_ready` observer looks at the root:

- `ConvertToToon` on the root → every sub-mesh's `GltfSurface` becomes a
  `ToonMaterial` with the same colour, texture, UV transform, sidedness and
  blend mode. Features the toon look can't express (normal maps, emissive,
  masks) are dropped with a one-time warning.
- `DynamicLit` beside it → the materials read the probe volume, and every
  instance of the same glTF material **shares one** toon material so
  identical pieces batch into one draw. Without it → lightmap source, one
  material per sub-mesh (each will get its own lightmap).
- No marker → nothing happens, and the mesh is invisible (nothing renders a
  raw `GltfSurface`). That is why every spawn path adds `ConvertToToon`.

Placed meshes get `ConvertToToon` plus a request for their saved lightmaps.
The player and plugin furniture get `ConvertToToon + DynamicLit`.

### 7.4 The scene pass

`src/game/gfx/scene_pass/` replaces everything bevy_pbr did. It is generic
over the material type; each of the four materials plugs in with a pipeline
specialiser and a **layer** (opaque, background, transparent). Per frame, in
the render world:

1. **Extract.** For every visible entity with a mesh and one of our
   materials: its mesh, its material, its transform (as a 4×4 matrix plus the
   normal matrix), a mirrored-or-not flag, and an **outline weight** (0–3,
   from an `OutlineWeight` component on the mesh or an ancestor, otherwise
   from its world-space size, so grass tufts get faint lines).
2. **Queue,** per view. Walk the entities Bevy's visibility system says this
   camera can see (so frustum culling and render layers are Bevy's), sort
   them by (material, mesh), and turn each run of identical pairs into one
   instanced draw. Specialise the pipeline from the view (MSAA, colour
   format, whether it has a normal target), the material's key and the
   mesh's vertex layout (which also decides skinning).
3. **Prepare.** Upload every instance of every view into one storage
   buffer; upload the joint matrices of skinned meshes into another; write
   the **scene uniform** (sun direction and colour for the current time of
   day, the toon curve, the probe lattice, daylight and sky factors, ambient,
   bounce weights). Build bind group 0 from Bevy's view uniform plus those
   three buffers. Material bind groups (group 1) are prepared by Bevy's
   `AsBindGroup` derive as render assets, so changing a material asset (a
   bake landing a lightmap, Shift+L) re-prepares it automatically.
4. **Draw** (`pass.rs`), in `Core3d`, before Bevy's own prepass slot: one
   render pass with the HDR colour target and, for the main camera, the
   normal texture as a second colour target, plus depth. Opaque first, then
   the sky (depth-tested, never depth-writing — which is what keeps fog and
   god rays off it), then translucent draws back to front. Afterwards it
   copies depth into the prepass depth texture the post passes read.

Bevy's own 3D passes would still begin (and resolve) a full-size MSAA render
pass every frame even with nothing in them, so for every view the scene pass
draws, their phase entries are removed after Bevy has created the textures
and before the camera driver runs (`suppress_bevy_core3d_phases`).

Two smaller pieces sit beside it: **skinning** (`skin.rs`, joint × inverse
bind pose per joint per frame) and **gizmos** (`gizmos.rs`, Bevy's line
shader copied verbatim and bound against our bind group).

### 7.5 Lighting at runtime

Nothing lights a surface at runtime. The shaders combine pre-baked numbers
with the time of day and then run the result through the toon curve.

#### 7.5.1 Static surfaces: three baked maps

Terrain chunks and placed meshes each have one multi-layer EXR with three
maps (`src/game/world/baking/baked.rs`):

- **radiance** — direct light from placed lamps (always on);
- **sun map** — for each texel, *when* during the day it can see the sun, as
  up to two (terrain) or four (objects) `(on, off)` intervals along the sun's
  arc;
- **indirect** — ambient occlusion and bounce light, split by where the
  bounce came from (lamps, sky, sun at three key times of day).

At runtime the shader evaluates, for the current time `t`: lamp light +
lamp bounce + ambient × sky(t) × AO + sky bounce × sky(t) + sun bounce
blended between the keys + sun colour(t) × (n·l) × visible(t). "Visible" is
just "is `t` inside one of this texel's intervals", antialiased with
`fwidth`. So shadows sweep across the ground as the day passes without any
shadow map. An unbaked surface binds a 1×1 white texel and renders fully lit.

Object lightmap UVs are generated by `uv_unwrap`: every triangle gets its own
cell in a grid atlas (wasteful but guaranteed non-overlapping), sized by the
triangle's world-space area per placed instance.

#### 7.5.2 Time of day

`TimeOfDay { t }` is an engine-api resource: 0 is sunrise, 0.5 noon, 1
sunset. The authored sun is the *noon* sun and the arc is derived from it, so
no extra data was needed in `world.meta`. **The engine never advances time
by itself**: the inspector has a preview slider, and gameplay plugins are
meant to drive it (cafe-sim doesn't yet). `ToonLook` (`src/game/gfx/toon_material.rs`)
recomputes the sun and sky factors whenever the environment or `t` changes,
and the scene uniform carries them to every shader. Night is not
implemented.

#### 7.5.3 Moving things: the probe volume

Moving objects can't have lightmaps (they move), so the bake also stores an
**irradiance probe** every metre in a 3D lattice: for each cell, how much
light arrives from each direction (a constant plus three directional terms),
when the sun is visible there during the day, and how much of the sky and
bounce is daylight. Each chunk's grid is a file streamed like its lightmap
into `ProbeStore`.

At runtime four 3D textures (192 × 48 × 192 cells, about ±96 m by ±24 m
around the focus) hold the cells near the camera. They wrap around
(toroidally): a cell lives at `index mod size`, so the window can follow the
focus by rewriting only the slab that just came into view, within a fixed
per-frame budget, and the shader needs no origin. A probe-lit fragment reads
the volume with a smooth cubic B-spline filter (8 hardware taps per texture,
32 in all), reads the directional part in a way that can't go negative, and
adds the sun term for the current time.

**Blob shadows** (`src/game/blob_shadow.rs`) give moving things contact: a
soft dark disc, projected down onto whatever avian's ray finds under the
object, drawn as a translucent overlay. Dynamic objects don't shadow each
other or the world.

#### 7.5.4 The toon curve

`ToonCurve { bands, floor, white, gamma }`, per world, edited in the
inspector (nothing selected → Shading). The radiance's luminance is divided
by `white`, put through `^(1/gamma)`, snapped into `bands` steps, put back
through `^gamma`, spread over `[floor, 1]`, and multiplied back onto the
original colour so hues survive. Band edges are antialiased with `fwidth`, so
each is about one screen pixel wide at any distance. The same function exists
three times — in both WESL shaders and in Rust (`engine-api/src/toon_curve.rs`)
— and a test holds them together. Tune exposure with `white`, never by
dimming lights.

#### 7.5.5 Terrain colour

The terrain shader reads the chunk's paint map around each pixel. When the
four nearest tiles agree on their two layers (almost always), it blends those
two layers' colours with the layer's blend profile (soft, hard, height-based,
scatter, stepped); otherwise it shades each corner and mixes. A layer's colour
is its texture (optionally broken up by a "no-tile" stochastic sample) times
its tint. Every texture read uses explicit gradients because the branches are
non-uniform, which WebGPU would otherwise reject.

### 7.6 Post-processing

Three `Core3d` passes after the scene pass, in this order:

1. **Tonemapping, `Linear`.** No curve. It is kept for its clamp of negative
   channels.
2. **Edge detection** (`src/game/gfx/post_process.rs`,
   `assets/shaders/edge_detection_post.wesl`). For each pixel, compare depth
   and normals with the neighbours. Depth uses the *relative second
   difference*, which is exactly zero on any flat surface and large at a
   step, so it neither misses distant edges nor scribbles on slopes. Normals
   use the crease angle. Both fade with distance. The per-instance outline
   weight scales the result, taking the *strongest* weight in the
   neighbourhood so a faint object's silhouette against the ground still
   draws. The test runs once per MSAA sample and averages: that is the only
   antialiasing the lines get. Lines are dark by default; an experimental
   `surface_darken` setting draws them in the surface's own colour, darkened
   instead. Knobs live in `EdgeStyle` (inspector → Edges, saved per user).
3. **Atmosphere** (`src/game/gfx/atmosphere.rs`). Rebuilds each pixel's world
   position from depth, applies Beer–Lambert distance fog with an optional
   height falloff and sun tint (and optional banding), then marches the depth
   buffer towards the sun's screen position for god rays. The sky wrote no
   depth, so it is untouched. Skipped entirely when both effects are off.

Outlines are drawn before fog, so they fog along with the geometry.

### 7.7 Shaders

All shaders are **WESL** (`.wesl`), resolved by Bevy at runtime; our own
shaders import each other by asset path (`package::shaders::scene::...`).
`lightmap_bake.wgsl` is plain WGSL. `cargo test` compiles every material
fragment shader in every combination of its defines against stub Bevy
modules (`src/game/gfx/shader_check.rs`) and validates the compute shader
with naga. WebGPU is stricter than native about texture sampling and
derivatives inside branches; `tools/tint-check.mjs` compiles a WGSL repro
through headless Chrome to catch that class.

---

## 8. Baking: where the light comes from

Shift+B (or the Bake button) bakes a 3 × 3 chunk region around the focus by
default (`src/game/world/baking/`, `docs/LIGHTING.md` §2). In order:

1. **Inputs.** The sun direction (from `BakedSun`), every placed light
   (lights outside the region count too), the environment, and one
   **triangle BVH** over every static, opaque, toon-shaded mesh in reach —
   placed objects and anything under a static rigid body, excluding glass and
   anything marked `DynamicLit`. The BVH is what lets real triangles cast
   shadows (no convex approximations).
2. **Terrain lightmaps.** On the GPU (a compute shader, natively and on
   WebGPU, whenever the adapter has compute) or on the CPU otherwise. Each
   chunk is baked with a margin and cropped so neighbouring chunks agree
   exactly along their shared edge. The three maps are three passes.
3. **Probes.** One background task bakes a grid per chunk in the region and
   writes it.
4. **Objects.** Jobs are gathered on the main thread (unwrapping UVs,
   collecting transforms), then a background task rasterises each sub-mesh's
   triangles into its atlas, shades every texel (rayon), blurs inside each
   triangle's cell, dilates into the gutters and writes the EXR.

The **sun sweep** behind the sun map casts 32 shadow rays along the day's arc
per texel and bisects each lit/shadowed transition to find its time. AO and
bounce are evaluated on a coarser grid and interpolated, since they vary
over metres. Every bake path — CPU terrain, GPU terrain, CPU objects, probes
— uses the same lighting definition, and a surface that a bounce ray lands
on re-emits light by exactly one definition (`BakeLighting::reemitted`). The
bounce colour of painted ground follows the paint.

Results land in the live materials without a reload. The editor shows
"lighting stale" after any edit that would change the bake.

On the web there are no worker threads, so CPU bakes run on the main thread;
they yield a frame between bands of work so the tab stays responsive.

---

## 9. Physics, the player and the camera

Physics is avian3d, configured simply:

- **Terrain:** a heightfield collider per chunk (downsampled 4×), rebuilt
  after a sculpt stroke.
- **Placed meshes:** static rigid bodies with trimesh colliders built from
  their meshes (optional per entity).
- **The player:** a kinematic body with a capsule (radius 0.3 m, height
  1.5 m). `character_physics` (`src/game/physics.rs`) is a hand-written
  controller: WASD relative to the camera's yaw, acceleration and
  deceleration, gravity, jumping, move-and-slide with shape casts, ground
  snapping, wall depenetration with probe directions, and the heightmap as a
  ground fallback. Plugins can freeze movement by holding the `InputLock`.

The gameplay camera (`src/game/gfx/camera.rs`) has first person (72° field of
view, player mesh hidden) and third person (36°, scroll to zoom), toggled
with Shift+V; Shift+M switches to a free camera. The robot's animation graph
blends idle, run and jump by the controller's state (`src/game/animation.rs`).

Interactions: in gameplay a ray from the camera finds the nearest
`Interactable` mesh within reach and shows its name; a click sends an
`InteractableClicked` message. Both are engine-side types (not in
engine-api), so plugins do their own picking — cafe-sim does.

---

## 10. The editor

`src/editor/`, `docs/archive/EDITOR_UI_DESIGN.md` for the design history.

### 10.1 The window

The editor is an egui dock (bevy_egui + egui_dock): a **viewport** tab
showing the 3D camera's image, an **outliner** (the placed entities in loaded
chunks, as a tree of groups), an **inspector** (the selection's properties;
with nothing selected, the world's environment, shading, edges, fog,
performance), a **tool** tab (the active tool's settings), **assets** (a
thumbnail grid of everything placeable), and **history** (undo stack). A menu
bar and toolbar sit on top, key hints and warnings at the bottom, and the
viewport tab's title is the status line. The dock layout and the user's
display preferences are saved in `editor_settings.json` (working directory
natively, browser storage on the web).

egui runs once per frame in `PostUpdate`. It can't hand its results to
systems that already ran, so anything it produces is consumed the next frame
— one frame of latency by design.

### 10.2 Input: who owns the pointer

With the whole window docked, the pointer is always "over egui", so Bevy's
usual "does egui want the mouse" helpers are useless. Instead the viewport
tab writes a `ViewportInput` each frame from its own egui response (hovered,
cursor position in texture pixels, clicks, drags, scroll), and
`compute_editor_ray` turns that into one `EditorRay`. Every tool reads that
ray. Keyboard shortcuts are gated on "no egui text field has focus".

The camera flies with a right-drag (WASD/QE while held, scroll for speed) or
with the viewport's Fly button, which locks the cursor until Esc.

### 10.3 Tools

`EditorTool` is a Bevy state, so each tool's previews are set up and torn
down in its enter/exit hooks:

- **Select (1):** click to select (Alt+click for the outermost group), a
  transform gizmo with translate arrows (Ctrl for rotation arcs), F to focus,
  Delete, R to grab an entity and carry it.
- **Place (2):** what the Assets tab armed follows the cursor as a
  translucent ghost; click to place; Shift/Alt+scroll to scale and rotate.
- **Terrain (3):** sculpt, flatten or smooth with a brush; Ctrl lowers.
- **Paint (4):** paint palette layers, fill, smooth, jitter, replace, or
  apply the automatic rules; Alt+click picks the layer under the cursor.

### 10.4 Edits, undo and the "one path" rule

Every change to level data goes through one choke point (`edits.rs`). Panels
edit live components (so dragging a field feels live) and then send a
`PlacedEdited` message saying what changed and what the old value was.
`commit_placed_edits` does the bookkeeping that's easy to forget: refile the
entity if it crossed a chunk boundary (dirtying both chunks), sync names,
move group members by the group's delta, mark the lighting stale, and record
the change for undo. Script property edits are drafted in the inspector and
committed as one edit when you let go, because applying one re-hydrates the
binding and resets the plugin's state for that entity.

**Undo** (`history.rs`) keeps per-world stacks of transactions. A change is a
before/after pair of plain data keyed by the placed entity's **id**, never a
Bevy `Entity`, because grabbing, respawning and streaming all create new
entities for the same thing. Undo replays through the same messages, flagged
as replays so nothing is recorded twice. Chunks the history refers to are
pinned so streaming can't unload them. Drags coalesce into one transaction
until the pointer is released.

Menu and toolbar commands (save, bake, switch or create a world, add or
remove a plugin, export a world zip) are `EditorAction` messages applied in
`Update`, so panels never call those systems directly.

### 10.5 Assets and thumbnails

`build.rs` writes `assets/asset_manifest.manifest` listing every mesh,
texture and sound under `assets/`. The catalog merges that with the built-in
placeables (lights, empty, group), the prefab library and every plugin
script registered with a default mesh (a "preset"). Thumbnails are rendered
one at a time by an offscreen camera and cached for the session; a
readback confirms the subject actually drew before the image is cached.

### 10.6 Leaving the editor

F1 switches to Gameplay: the editor's systems stop, the image goes back to
full window, the cursor locks, and every loaded plugin is started. F1 again
runs every plugin's teardown — **switching modes resets the game session**.

---

## 11. Plugins

Game code lives in plugins under `plugins/`. Everything a plugin and the
engine both touch is defined in **engine-api** (`crates/engine-api/`), a
small crate both link against.

### 11.1 The contract

A plugin is a type implementing `DynamicPlugin`, exported with the `add!`
macro:

- `register(world, registry)` — runs on every load and every hot reload, in
  **both** modes. Register scripts and level-data hooks here, nothing else.
- `setup(world, schedule)` — runs when the plugin becomes **active** (entering
  Gameplay). Insert resources, spawn things, add systems to the plugin's own
  schedule.
- `teardown(world)` — runs when the plugin stops (leaving Gameplay, before a
  hot reload, on unload). Afterwards the host despawns every entity the
  plugin tagged `ScriptOwned`.

**Loaded is not active.** A plugin is loaded whenever the project names it,
but its schedule only ticks in Gameplay, so its keybinds and HUD can't fight
the editor. The plugin's type is constructed fresh for each call, so state
belongs in resources, not on `self`.

### 11.2 Two ways to arrive

- **Dylib** (native development). The plugin crate builds as a dynamic
  library next to the engine binary. The host copies it to a numbered file
  (so cargo can rebuild the original), opens it, checks
  `ENGINE_SCRIPTS_ABI_VERSION` (currently 22) and the entry points, and calls
  them across a C ABI with panics caught at the boundary. When the file's
  modification time changes, or on Shift+R, it **hot-reloads**: strips the
  old plugin's components while its code is still mapped, tears it down,
  swaps in the new library, registers and restarts it. Old code pages are
  deliberately leaked, never unloaded.
- **Static** (the web, and `cargo run-static`). The plugin is an ordinary
  Rust dependency listed in `src/static_plugins.rs`. Everything after loading
  is shared with the dylib path through `engine_api::lifecycle`.

`cargo run` doesn't build plugins; `cargo build --workspace` does. A
dependency only a plugin uses must be mirrored in the engine's `Cargo.toml`,
or Bevy's feature set differs between the two builds and the dylib is
rejected with a type-id mismatch.

### 11.3 What a plugin can use

Beyond the whole of Bevy, engine-api gives plugins:

| Item | Purpose |
|------|---------|
| `ScriptRegistry`, `ScriptSchema`, `ScriptBinding`, `PropValue` | Declaring scripts the editor can attach to placed entities |
| `LevelDataHooks` | Saving and loading a blob of plugin data inside `world.meta` |
| `PluginFiles` | Save games and settings, synchronous to read on every platform |
| `ScriptOwned` | Tag spawned entities for automatic cleanup on teardown |
| `ConvertToToon`, `DynamicLit` | Ask the host to toon-convert a glTF scene, lit by the probes |
| `ToonMaterial`, `UnlitMaterial` | Build materials by hand (opaque lit, or translucent unlit) |
| `BlobShadow`, `OutlineWeight`, `AutoCollider` | Contact shadow, outline strength override, one-shot trimesh collider |
| `TimeOfDay`, `SunArc` | Drive the sun |
| `InputLock` | Freeze player movement while a menu is open |
| `Player`, `PlayerCamera`, `CharacterState`, `UserSettings`, `AppState`, `SimulationState` | Read and react to the engine's own state |

### 11.4 Scripts and hydration

A plugin's own component types get a different type id every rebuild, so the
engine can never store them. Instead a placed entity stores
`ScriptBindings`: plain data naming a plugin, a script and its properties.
Each frame the host finds bindings not yet realised, calls the plugin's
registered factory on the entity, and records **exactly which components the
factory added** by diffing the entity's archetype before and after. On hot
reload or unload it removes exactly those. Bindings for a plugin that isn't
loaded stay dormant (with one warning) and come alive when it loads.

Bindings stay hydrated in both modes, so plugin objects look right while
authoring. A script registered with a default mesh shows up in the Assets
tab as a one-click preset (mesh + binding). That is how cafe-sim's shell is
a piece of level geometry — baked, collided, saved — which the plugin only
reads. A plugin must not dress level geometry at runtime, because nothing
would undo it on unload (`docs/PLUGIN_LEVEL_ENTITY_CONTRACT.md`).

### 11.5 Level data

A plugin can register `LevelDataHooks`: on save the host asks for a blob and
stores it in `world.meta`; when a world loads (and every time the plugin
starts, since setup resets its resources) the host hands the blob back. The
world also records which plugins it needs; a missing one is a warning, never
an automatic change to the project.

### 11.6 Plugin files

`PluginFiles` mirrors `projects/{project}/saves/{plugin}/` in memory. The
host reads the folder in the background when the plugin loads (reads report
`Loading` until then), writes are fire-and-forget through the engine's
storage layer, and everything pending is flushed on unload. It exists
because browser storage is async-only and plugins want synchronous saves.

---

## 12. cafe-sim, the worked example

`plugins/cafe-sim/` is the game the engine is being built for, and the best
example of every plugin feature at once.

- **Anchored to level geometry.** The editor places the "Cafe Shell" preset
  (`Cafe.glb` + the `cafe-shell` script) and optionally an Empty with
  `spawn-point`. The plugin finds the hydrated markers and measures the
  building's `Floor` node to lay out a furniture **grid in the shell's local
  space**, so the cafe can be moved, turned and scaled in the editor.
- **Its own state machine:** main menu → save-slot picker → playing, with its
  own pause menu, all in bevy_ui.
- **Building:** a shop to buy furniture with footprints and rotation; a
  translucent ghost preview; placed pieces are glTF scenes with
  `ConvertToToon + DynamicLit`, so they share materials and batch.
- **Running the cafe:** a clock, open/close, customers (cubes for now) who
  queue at counters and order drinks, staff you hire who brew and serve,
  money, payroll.
- **Drinks are recipes of minigames** (tamp, scoop, pour, stir, steep,
  froth, latte-art trace) — pure state machines with a drawn overlay. They
  can be run alone with `tools/brew-lab.sh`, in a window or headless off a
  script that writes screenshots.
- **Saves** are four slots in `PluginFiles`, storing furniture as grid cells
  relative to the shell.

The `example` plugin shows a spinning probe-lit object driven by a script;
`example2` shows hand-built toon materials.

---

## 13. Native and web

| | Native | Web (WebGPU) |
|---|---|---|
| Plugins | Dylibs with hot reload (or static) | Always static |
| Files | `std::fs` | OPFS, same keys |
| Threads | Rayon + Bevy task pools | One thread: tasks run on the main thread between frames |
| Chunk loading | Bevy asset server | OPFS futures, four reads per chunk |
| GPU bake | Compute shader | Same compute shader (runtime check, not a compile flag) |
| Project list | Directory scan | OPFS scan + seeded fallback |
| World sharing | File ▸ Export world as zip | `index.html` imports a zip into OPFS |

There is no `cfg` in the graphics code; the differences live in storage,
threading and plugin loading. WebGL2 is not a target. Web stutter shows up as
long main-thread tasks rather than slow averages; profile it with
`tools/web.sh profile` and `tools/web-trace.mjs` (`docs/WEB_PROFILING.md`).

---

## 14. One frame, in order

A simplified timeline of one frame in the editor:

1. **First / PreUpdate:** input, frame pacing starts its timer, `WorldFocus`
   follows the camera.
2. **Update:**
   - editor `Prepare`: build this frame's `EditorRay` from last frame's
     `ViewportInput`; drop dead selections;
   - editor tools and edits: place, sculpt, paint, gizmo drags, commit
     edits, undo/redo, actions (save, bake, switch world);
   - world: streaming ring, chunk tasks, object spawns and lightmap
     application, LOD, probe volume fill, environment and sky follow-up,
     save and bake polling;
   - graphics: `ToonLook`, edge and atmosphere uniforms, blob shadow discs;
   - script host: hot-reload checks, hydration, then each active plugin's
     schedule (in Gameplay only).
3. **Fixed timestep** (Bevy's default 64 Hz, at most ~3 catch-up steps after
   a hitch): avian physics. The player controller itself runs in `Update`.
4. **PostUpdate:** transforms propagate, visibility and AABBs, the egui pass
   builds the dock and writes next frame's `ViewportInput` and messages.
5. **Extract → Render** (render thread): extraction, probe uploads, scene
   pass queue/prepare/draw, post passes, presentation.

In Gameplay, step 2's editor work disappears and the player controller,
camera follow, interaction probe and plugin schedules take its place.

---

## 15. Building, testing and measuring

- **Builds** go through the fixed configurations in `.cargo/config.toml`
  (dev, perf, web, web-profile, web-release, profiling, static). Never pass
  `--features`, `--profile`, `--target` or `--target-dir` by hand: each
  configuration has its own target directory so switching doesn't evict a
  20-minute Bevy build. Native builds need `lld` and `sccache`, and use
  nightly's parallel front end.
- **Tests:** `cargo test` covers formats, the toon curve against the
  shaders, every shader variant, the bake maths, hydration and the plugin
  lifecycle, prefabs and undo. `cargo perf <name> -- --ignored --nocapture`
  runs the benchmarks. `cargo test -p cafe-sim` covers the game.
- **Measuring:** the inspector's Performance section (nothing selected)
  splits frame time into main-thread work, render-thread work and swapchain
  wait, has an A/B toggle that prices one effect, per-pass GPU times where
  supported (not on macOS or the web), a per-system table in profiling
  builds, and F9 writes a snapshot (`docs/PERFORMANCE.md`).

---

## 16. Where to read next

| If you want… | Read |
|--------------|------|
| The renderer at file-and-binding level | [`GRAPHICS.md`](GRAPHICS.md) |
| The lighting model, knobs and defects | [`LIGHTING.md`](LIGHTING.md) |
| Outlines | [`EDGE_DETECTION.md`](EDGE_DETECTION.md) |
| Fog and god rays | [`ATMOSPHERE.md`](ATMOSPHERE.md) |
| Reading frame cost | [`PERFORMANCE.md`](PERFORMANCE.md), [`WEB_PROFILING.md`](WEB_PROFILING.md) |
| What is broken or slow today | [`REVIEW_BUGS.md`](REVIEW_BUGS.md), [`REVIEW_PERFORMANCE.md`](REVIEW_PERFORMANCE.md) |
| Plugin ownership rules | [`PLUGIN_LEVEL_ENTITY_CONTRACT.md`](PLUGIN_LEVEL_ENTITY_CONTRACT.md) |
| Getting a world into a browser | [`WORLD_SHARING.md`](WORLD_SHARING.md) |
| Why builds are slow | [`BUILD_TIMES.md`](BUILD_TIMES.md) |
| How a finished feature was designed | [`archive/`](archive/README.md) |
| Day-to-day rules for working in the repo | `CLAUDE.md` at the repo root |
