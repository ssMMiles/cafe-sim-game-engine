# Graphics pipeline: technical reference

Written 2026-11-04, **brought up to date 2026-12-10** (Bevy 0.20, `webgpu`
on the web, engine-api ABI 22, lightmaps v16, probes v15). This is the map
of the whole graphics stack: every camera, target, material, pass and the
data that feeds them. Where a subsystem has its own reference, this doc
summarises it and links to it rather than repeating it. For the plain-English
version, see the renderer chapter of [`ENGINE_GUIDE.md`](ENGINE_GUIDE.md) §7.

Paths are relative to the repo root. Line numbers drift; the names don't, so
this revision cites names rather than lines.

**Contents**
- §1 Doc map
- §2 The frame
- §3 Cameras and layers
- §4 Render target and presentation
- §5 Materials
- §6 Light at runtime
- §7 Geometry
- §8 Post-processing
- §9 Atmosphere
- §10 Editor-only visuals
- §11 Debug toggles
- §12 The bake (offline)
- §13 Streaming and when things appear
- §14 Native vs web
- §15 Shader inventory
- §16 Measured costs
- §17 Things that don't do what they look like
- §18 Stale docs and comments

---

## 1. Doc map

| Topic | Reference | Status |
|-------|-----------|--------|
| Plain-English tour of the whole engine | [`ENGINE_GUIDE.md`](ENGINE_GUIDE.md) | Current (2026-12-10) |
| Everything lighting: units, the bake equation, the sun arc, the toon curve, knobs, invariants, defects | [`LIGHTING.md`](LIGHTING.md) | As-built at lightmaps v16 |
| Outline pass | [`EDGE_DETECTION.md`](EDGE_DETECTION.md) | As-built |
| Fog + god rays | [`ATMOSPHERE.md`](ATMOSPHERE.md) | As-built |
| Reading frame cost | [`PERFORMANCE.md`](PERFORMANCE.md), [`SCENE_PASS_BASELINE.md`](SCENE_PASS_BASELINE.md) | Current |
| Tracing the web build; measured hitches | [`WEB_PROFILING.md`](WEB_PROFILING.md) | Current |
| Known perf costs and bugs | [`REVIEW_PERFORMANCE.md`](REVIEW_PERFORMANCE.md), [`REVIEW_BUGS.md`](REVIEW_BUGS.md) | 2026-12-10 |
| How the scene pass, probes, transparency, sun arc, painting were designed | [`archive/`](archive/README.md) (`SCENE_PASS_PLAN`, `DYNAMIC_LIGHTING_PLAN`, `TRANSPARENCY_PLAN`, `SUN_ARC_PLAN`, `TERRAIN_PAINTING_PLAN`, `BEVY_0_20_UPGRADE_PLAN`) | Historical |

The Bevy 0.17 render-graph guides (`RENDER_GRAPH.md`,
`BEVY_RENDER_GRAPH_NODES.md`) were deleted on 2026-12-10: that API no longer
exists. They are in git history.

---

## 2. The frame

```
MAIN WORLD (Update / PostUpdate)
  streaming: chunk meshes + lightmaps + probes arrive      (§13)
  glTF scenes → toon conversion (on_scene_ready)           (§5.4)
  ToonLook follows the environment + TimeOfDay             (§6)
  probe volume: fill newly exposed slab within budget       (§6.2)
  editor: egui pass (EguiPrimaryContextPass), gizmos
        │ extract
        ▼
RENDER WORLD, gameplay Camera3d → GameRenderTarget (Rgba16Float, MSAA ×4, window- or tab-sized)
  probe uploads  write_texture into the 4 volume textures   (RenderSystems::PrepareResources)
  scene pass     extract → queue (per view, grouped by material+mesh) → prepare
                 (instance buffer, joint buffer, SceneUniform, bind group 0)
  Core3d:
    Prepass slot  scene_pass (before bevy's early_prepass, which is suppressed):
                  ONE render pass — colour + depth + world normals (2nd colour target)
                  opaque (terrain, toon) → background (sky dome) → transparent
                  (glass, blob shadows, ghost, brush disc; back to front)
                  then copy depth → ViewPrepassTextures.depth
                  gizmo lines (scene_pass::gizmos)
    PostProcess   tonemapping (Linear) → edge detection (per MSAA sample) → atmosphere
    upscaling
        ▼
RENDER WORLD, Camera2d → window
  gameplay: the target as a full-window sprite (layer 1), bevy_ui on top
  editor:   egui dock; the viewport tab draws the target as an egui texture
```

Nothing lights a surface at runtime. Every pixel's brightness is baked
numbers — a lightmap's three maps, or a probe sample — combined with the time
of day from the scene uniform. That goes through the per-world **toon curve**
(5 bands by default) and is multiplied by the base colour. The outline pass
then draws lines from the depth and normal targets.

Bevy's own `early_prepass` / `main_opaque_pass_3d` / transparent passes would
still begin and resolve a full MSAA render pass each frame with nothing in
them, so `suppress_bevy_core3d_phases` removes their phase entries for every
view the scene pass draws (after `prepare_prepass_textures`, before the camera
driver). See `src/game/gfx/scene_pass/mod.rs`.

---

## 3. Cameras and layers

| Camera | Where | Target | Layers | Notable components |
|--------|-------|--------|--------|--------------------|
| Gameplay `Camera3d` (`PlayerCamera`) | `src/game/gfx/camera.rs`, spawned `OnEnter(InGame)` | `GameRenderTarget` image | 0 | `Hdr`, `Msaa::Sample4` (bevy's default — `Camera` requires `Msaa`), `DepthPrepass`, `NormalPrepass`, `Tonemapping::Linear`, `EdgeDetectionSettings`, `AtmosphereSettings` (no `Fxaa` since 2026-11-17) |
| Presentation `Camera2d` | `camera.rs` | window | 1 | `PrimaryEguiContext`, `IsDefaultUiCamera`, `Msaa::Off` (it only blits an already-antialiased image) |
| Main-menu `Camera2d` | `src/menu/mod.rs` | window | 0 (default) | despawned on leaving the menu |
| Editor thumbnail rig | `src/editor/thumbnails.rs` | 128 px `Rgba8UnormSrgb` per job | 7 | `is_active: false` until a job; `Tonemapping::Linear`; no light (subjects render flat: lightmap source, no lightmap) |
| cafe-sim thumbnails | `plugins/cafe-sim/src/thumbnails.rs` | 256² `Bgra8UnormSrgb` each | 8 + i | `Tonemapping::Linear` |

**Projection.** Perspective, `near` 0.1 and `far` 1000 (Bevy defaults; the
depth buffer is reverse-Z infinite, so depth = `0.1 / distance`). The fov
spawns at π/5. In gameplay, `camera_follow` sets it every frame: π/2.5
(72°) in first person, π/5 (36°) in third (`FOV_FIRST_PERSON` / `FOV_THIRD_PERSON` in `camera.rs`). The
editor keeps whatever the camera has.

**Layers.**

| Layer | Contents |
|-------|----------|
| 0 | The world, plus the default for everything unlabelled (gizmos too) |
| 1 | The presentation sprite and its `Camera2d` |
| 7 | The editor thumbnail rig and its subjects (the layer is stamped onto meshes as they appear; it isn't inherited) |
| 8+ | cafe-sim thumbnails |

**One camera, two drivers.** The gameplay `Camera3d` is the only 3D view.
In the editor, `editor_fly_camera` drives it; in gameplay, `camera_follow`
does. `WorldFocus` (the camera in the editor, the player in gameplay) is
what streaming, the probe window and the bake centre on.

---

## 4. Render target and presentation

`GameRenderTarget` (`src/game/gfx/camera.rs`):
- `Rgba16Float`, usage `TEXTURE_BINDING | COPY_DST | RENDER_ATTACHMENT`.
- **Always the size it is displayed at, in physical pixels**, so nothing
  resamples between the 3D image and the screen.
- **Linear sampler**, set explicitly: the app default is
  `ImagePlugin::default_nearest()`, so leaving it alone would inherit the
  pixel-art filter. At 1:1 the filter never fires; it only covers the frame
  or two a resize is in flight.

Until 2026-11-17 it was a fixed 1920×1080 with a *nearest* sampler,
point-sampled up to the window by the presentation sprite. On a HiDPI
window that re-quantised every pixel and was the largest aliasing source in
the image — bigger than anything MSAA or FXAA could answer — and it
stretched a 16:9 image over a window of any other aspect ratio. The
`FALLBACK_TARGET_SIZE` constant is all that is left of it: the size used if
the primary window can't be read at spawn.

| | Gameplay | Editor |
|---|---|---|
| Size | the window's physical pixel size, every frame (`resize_render_texture_sprite`) | the viewport tab's physical pixel size, after it holds for 2 egui passes (`sync_render_target`, `src/editor/camera.rs`) |
| Shown by | `Sprite` on layer 1, `custom_size` = window logical size every frame — logical for the sprite, physical for the texture, which is what makes it 1:1 | `egui::Image` of the texture (bevy_egui binds float textures and does its own linear→sRGB, so the colours match) |
| Switch | `OnExit(EditorMode::Editor)` → `restore_render_target` (sprite visible, resized to the window) | `sync_render_target` hides the sprite each frame |

Both paths resize through `camera::resize_render_target`, which compares via
`Assets::get` before `get_mut`: `get_mut` flags the asset modified, which
re-uploads the texture and rebuilds the sprite material
(`refresh_sprite_materials_after_image_change`).

**Consequences of the target following the window.** Everything priced per
pixel — the MSAA ×4 attachments, the prepass depth copy, the three
fullscreen post passes — now scales with the window. On a Retina display
that is roughly 2.8× the pixels of the old 1080p target. The edge pass's
`thickness` is in *pixels*, so outlines read finer on a HiDPI window, and
its `grazing_bias` term measures a per-pixel slope, so the same scene finds
slightly more grazing edges at higher resolution; `EdgeStyle` may want
retuning. The editor viewport always worked this way, so this makes
gameplay match it rather than introducing the behaviour.

egui is configured with `UiRenderOrder::BevyUiAboveEgui` (`src/editor/ui/mod.rs`).

---

## 5. Materials

Four material types, all standalone Bevy `Material`s, all drawn by our own
scene pass (`src/game/gfx/scene_pass/`) — **none** through `MaterialPlugin`,
and bevy_pbr isn't loaded at all. The `impl Material` on each survives only
because `MeshMaterial3d<M>` is bounded on it. Every material bind group is
**group 1**; group 0 is the scene pass's (§5.0). All lighting is baked, so
the surface data they need is small: a colour, an optional texture, sidedness
and the baked inputs.

### 5.0 Bind group 0 (shared by every scene-pass draw)

`assets/shaders/scene/bindings.wesl`, built in `prepare_scene_bind_group`:

| Binding | What |
|---------|------|
| 0 | Bevy's `View` uniform (dynamic offset — what makes the group per-view) |
| 1 | `SceneInstance` storage array: `world_from_local`, `normal_from_local` (inverse transpose), flags (bit 0 = positive determinant; bits 1–2 = outline weight level), `skin_index` |
| 2 | Joint matrices for skinned meshes (`skin.rs`), indexed from `skin_index` |
| 3 | `SceneUniform`: `sun_dir`, `sun_rgb` (for the current time of day), `curve` (toon curve), `probe` (volume dims + cell size), `day` (t, daylight, sky light), `ambient`, `bounce_keys` — seven `vec4`s, rewritten every frame from `ToonLook` |

A draw is one `(material, mesh)` run; `@builtin(instance_index)` indexes the
instance array directly (`firstInstance + i`), so there is no per-draw
uniform.

### 5.1 `ToonMaterial`

Placed meshes, the player, plugin pieces, glass.
- Types: `crates/engine-api/src/toon_material.rs` (shared with plugin dylibs; ABI-gated).
- Host side: `src/game/gfx/toon_material.rs` (`ToonLook`, shared default images).
- Shaders: vertex `scene/mesh_vertex.wesl` (instance transform, or the
  `SKINNED` joint blend), fragment `toon_lighting.wesl` (colour, plus the
  facing normal and outline weight into the normal target).
- Pipeline key: `ToonMaterialKey { double_sided, alpha_blend }`. Double-sided
  → no culling and the `TOON_DOUBLE_SIDED` def, which flips back-face normals
  (winding-corrected for mirrored instances) for both shading and the edge
  detector. `alpha_blend` (glTF `alphaMode: BLEND`) → the transparent layer:
  alpha-blended, depth-tested, no depth or normal write (no outline, no fog
  on the pane), still lit, and skipped by the bake's occluder BVH so light
  passes through (`archive/TRANSPARENCY_PLAN.md`). The view adds MSAA, the
  target format and whether a normal target exists (`SCENE_NORMAL_TARGET`).

| Binding | What |
|---------|------|
| 0 | `ToonSurfaceUniform { base_color (linear), uv_transform }` |
| 1/2 | `base_color_texture` + sampler (Bevy's white fallback when `None`) |
| 100/101 | `lightmap` (the **radiance** map: placed lights' direct light) + linear sampler; 1×1 white `DefaultToonLightmap` until baked |
| 102 | `ToonShading { source (1 lightmap / 2 probes), unlit, baked, _pad }` |
| 103/104 | probe `c0` 3D texture + its repeat/linear sampler |
| 105–107 | probe `c1`–`c3` |
| 108 | `sun_map` (`2d_array`): the texel's lit `(on, off)` day intervals |
| 109 | `indirect` (`2d_array`): AO + bounce split by source |

Fragment logic (`toon_lighting.wesl`):
- **Colour.** `base_color` × the base colour texture on UV0 through
  `uv_transform`. Vertex colours, normal maps, emissive and
  metallic/roughness don't exist on the material; the glTF conversion warns
  once when it drops one (§5.4).
- **Radiance.** Unlit → white. Probe source → `probe_radiance(world_pos, n)`
  (§6.2). Lightmap source → `scene_baked_radiance` (in `bindings.wesl`):
  the three maps combined with the time of day (§6.1); `baked = 0` → flat.
- **Output.** `base × toon_shade(radiance, curve)`; the normal target gets
  `facing * 0.5 + 0.5` with the instance's outline weight in the 2-bit alpha.
- Branches test uniforms read into a `let`, which WebGPU's uniformity rule
  requires (§14).

### 5.2 `TerrainMaterial`

`src/game/world/terrain/material.rs`. Vertex `scene/terrain_vertex.wesl`
(instance transform, UV1 lightmap coordinates, skirt normals flipped to
straight down), fragment `terrain_toon.wesl` (painted colour × the same baked
shading and toon curve, plus the world normal into the normal target). Back
faces culled — terrain is never double-sided.

| Binding | What |
|---------|------|
| 100/101 | `layers`: the palette's full-colour textures as one `2d_array` (`paint::build_palette_array`, repeat, trilinear), shared by every chunk |
| 102/103 | the chunk's radiance `lightmap` |
| 104 | `TerrainShading { use_lightmap, debug, baked, _pad }` (note: `use_lightmap` = 1 is *lit*, the opposite polarity of `ToonShading::unlit`; `debug` = the View ▸ paint debug views) |
| 105 | `paint`: the chunk's paint map (`Rgba8Unorm`, texel = tile, `textureLoad` only — no sampler) |
| 106 | `TerrainPaletteGpu { layer_count, layers: [tint+strength, 1/tiling+no_tile+profile+param, redirect; 32] }` |
| 107 | the chunk's `sun_map` (`2d_array`, half resolution, 2 interval slots) |
| 108 | the chunk's `indirect` (`2d_array`, quarter resolution) |

- **Painted layers** (`docs/archive/TERRAIN_PAINTING_PLAN.md`, since 2026-11-10).
  A tile's paint sample is base id / overlay id / blend / flags. The shader
  loads the four tiles around the pixel (UV1 × (dims − 1) is the tile-space
  position); if all four share a layer pair it blends two layer colours by
  the bilinear blend amount, else it shades each corner's pair and mixes.
  The overlay's share of the pixel comes from its layer's **blend profile**
  (`blend_amount`: Soft linear; Hard step at ½ with a one-pixel edge;
  Height, the overlay first where its pattern is lighter than the base's;
  Scatter, overlay where the blend exceeds a value-noise field; Stepped,
  2–8 bands), each resolved over ~one pixel from `fwidth` of the
  interpolated blend taken at the top of `fragment`. Ids pass through the
  slot's `redirect` so a removed layer shows its fallback.
  A layer's colour is `tint × mix(white, texture, strength)` — a
  full-colour texture times an optional tint (since 2026-11-17; it was a
  greyscale darkening pattern before) — sampled at `world.xz / tiling`,
  through the *stochastic no-tile* blend (four randomly offset lattice
  cells, smoothstep weights) when the layer asks for it. Every tap is `textureSampleGrad` with the
  world-xz gradients taken once at the top of `fragment`: the branches are
  all paint-dependent and therefore non-uniform, which Tint would reject
  for implicit-LOD sampling (`tools/tint-check.mjs` passes both variants).
  Back faces culled — terrain is never double-sided.
- **Lighting.** The three baked maps on UV1 (a planar 0–1 mapping across
  the chunk), combined with the time of day exactly as for toon (§6.1).
- **Toon curve.** Identical to the toon shader's. The block is duplicated
  verbatim and `toon_curve_matches_the_shaders` holds both copies and the
  Rust mirror together.

Each chunk gets its own clone of the base material, carrying its own
lightmaps and paint map, so every chunk is its own draw.

### 5.3 `SkyDomeMaterial`

`src/game/world/sky.rs`, `sky_dome.wesl`.
- **Mesh.** A 900 m UV sphere (32×16) that follows the camera's translation.
- **Pipeline.** Scene pass, `SceneLayer::Background`: no culling, depth test
  but **no depth write and no normal write**, drawn after the opaque layer
  (so it is depth-rejected behind terrain instead of shaded and overdrawn).
  Writing no depth is what keeps fog and god rays off it.
- **Shader.** A gradient from `horizon` to `zenith` (`pow(dir.y, 0.6)`), a
  sun disc plus a halo, blending to `ground` below the horizon.
- **Colours.** `SkyColors::from_environment` derives them from the ambient,
  the sun at the current time of day and `1/white`, re-derived when the
  environment or `TimeOfDay` changes. LIGHTING.md §6.1 flags those gains as a
  guess at a look.

### 5.4 glTF → toon conversion

`src/game/gltf_loading.rs`.
- **The observer.** One global observer, `on_scene_ready`, handles every
  `WorldAssetRoot` scene instance, placed or plugin-spawned alike.
- **What the loader gives us.** Bevy 0.20's glTF loader attaches no
  material component itself: it produces a `GltfMaterial` asset per material
  and leaves the rest to glTF *extension handlers*. `PbrPlugin`'s handler was
  what used to create `StandardMaterial`s and put `MeshMaterial3d` on every
  primitive; without `PbrPlugin` (§5.1) our own handler
  (`gltf_loading::register_gltf_surface_handler`) puts engine-api's
  `GltfSurface(Handle<GltfMaterial>)` there instead. Nothing renders it.
- **What converts.** A root carrying `ConvertToToon` (engine-api) has each
  mesh's `GltfSurface` replaced by a `ToonMaterial` built with
  `with_surface_of`: colour, base colour texture, `uv_transform` and
  sidedness (`cull_mode: None` → double-sided) survive. Anything visible
  that doesn't — normal maps, emissive, `MASK` alpha, unlit, a base colour on
  UV1 (`dropped_gltf_features`) — is logged as a warning once per source
  material. `BLEND` alpha survives as `alpha_blend` (§5.1).
- **Source.** `DynamicLit` on the root picks the probe source; otherwise it
  is the lightmap source.
- **Sharing.**
  - Probe-lit conversions share one `ToonMaterial` per glTF material
    (`ProbeToonMaterials`), so identical moving pieces batch.
  - Lightmapped conversions get one material per mesh entity, since each
    has its own lightmap.
- **Toggling.** `sync_dynamic_lit_source` (editor only) swaps a private
  copy in when `DynamicLit` is added or removed after conversion.

| Who | Markers |
|-----|---------|
| Placed mesh objects | `ConvertToToon` + `NeedsObjectLightmaps` (`objects.rs`) |
| Player (`meshes/character/…`) | `ConvertToToon` + `DynamicLit` + `BlobShadow` (`simulation.rs`) |
| cafe-sim furniture | `ConvertToToon` + `DynamicLit` (`plugins/cafe-sim/src/placement.rs`) |
| Some plugin pieces | hand-built probe-source `ToonMaterial`s (`cafe-sim/src/shading.rs`, `example2`) |

### 5.5 `UnlitMaterial` (translucent overlays)

`crates/engine-api/src/unlit_material.rs`, `unlit.wesl`. `StandardMaterial`
doesn't exist in the app any more; everything drawn *over* the world uses
this instead: base colour × an optional texture, alpha-blended, in the scene
pass's transparent layer (depth test, no depth or normal write, back to front
per draw).

| Binding | What |
|---------|------|
| 0 | `UnlitUniform { base_color }` |
| 1/2 | optional texture + sampler |

Users: the placement ghost (via `PendingMaterial`), the terrain brush disc,
blob shadows, cafe-sim's placement ghost. The opaque flat colour (sun debug
cone, cafe-sim's shop swatches) is a `ToonMaterial` with `shading.unlit = 1`.

### 5.6 Blob shadows

`src/game/blob_shadow.rs`.
- **The disc.** A `BlobShadow { radius, fade_height }` on a root gets a
  separate, unparented disc: a shared unit circle with a shared
  `UnlitMaterial`, black at 0.55 alpha, through a 64² radial falloff
  texture with a linear sampler.
- **Placement.** Each frame an avian ray is cast down from the caster
  (lifted 0.3 m, reach 40 m, excluding the caster's own hierarchy). The
  disc sits 2 cm above the hit, aligned to the hit normal, and is scaled
  and faded by height.
- **Edges.** Because it's blended, it isn't in the prepass, so the outline
  pass never draws round it.

---

## 6. Light at runtime

[`LIGHTING.md`](LIGHTING.md) is the reference. This is the runtime half in
brief.

### 6.1 Static surfaces: three baked maps

Since lightmaps v16 (`src/game/world/baking/baked.rs`, LIGHTING.md §1) every
baked surface has one multi-layer half-float EXR holding:

| Map | Layers | Terrain res | Object res | Contents |
|-----|--------|-------------|------------|----------|
| radiance | 1 | full | atlas | placed lights' direct light (lights are always on) |
| sun map | slots | ½, 2 slots | atlas, 4 slots | per texel, the `(on, off)` day fractions during which it sees the sun |
| indirect | 3 | ¼ | atlas | AO and bounce by source: lights, sky, sun at the three key times (stored as their mean + two ratios) |

At runtime (`scene_baked_radiance`; `baked::resolve` is the CPU mirror):
`lights + lights_bounce + ambient·sky(t)·ao + sky(t)·sky_bounce +
daylight(t)·Σ w_k(t)·sun_bounce_k + sun_rgb(t)·ndotl·visible(t)`, where
`visible(t)` tests `t` against the texel's intervals with the edge
antialiased by `fwidth`.

- **Terrain:** one EXR per chunk, decoded in the chunk's meshing task.
  ~11 MB of VRAM per baked chunk.
- **Objects:** one EXR per toon sub-mesh, on a UV2 set `uv_unwrap` generates
  (every triangle its own atlas cell; the shared mesh asset is mutated once,
  `LightmapUvCache`).
- **Sampler.** Always an explicit **linear** sampler. The app default is
  nearest, which would staircase every band edge.
- **Unbaked.** The radiance binding is a 1×1 white texel and `baked = 0`, so
  the surface renders flat (fully lit).

### 6.2 Moving things: the probe volume
- **What it stores.** Irradiance on a world lattice of **1 m** cells
  (`PROBE_CELL_SIZE`), baked per chunk and streamed into `ProbeStore`.
- **The textures.** Four `Rgba16Float` 3D textures (192×48×192 cells,
  ±96 m × ±24 m around `WorldFocus`). They are **toroidal**: cell `i` lives
  at texel `i mod dims`, and the repeat sampler does the wrapping, so the
  shader needs no origin.
- **What a texel holds.** 16 half floats per cell across the four
  textures: the constant and linear-basis L1 terms of the sky/bounce/lamp
  light, the sun's lit `(on, off)` interval along the day, and two daylight
  shares of the L1 part (`ProbeSh::eval_at`, probes v15).
- **The read** (`toon_lighting.wesl`):
  - A **cubic B-spline**, as 8 hardware-trilinear taps per texture, 32 in all.
  - The L1 is read non-linearly: linear below `|c|/c0 = ½`, an isotropic
    + `q³` lobe above 1, blended in between, so it is never negative.
  - Then `+ sun_rgb(t) × visible(t) × max(n·sun, 0)`.
- **Filled incrementally** (`src/game/world/probe_volume.rs`). When the
  window moves, only the newly exposed slab is enqueued; a chunk arriving
  enqueues its own cells; an environment change enqueues everything.
- **Budget.** 131 072 cells per frame. The render world `write_texture`s
  just those regions, and no CPU copy of the textures is kept.
- **Uncovered cells.** Cells no chunk covers get ambient with visibility 1.

### 6.3 The toon curve
`x = (lum / white)^(1/gamma)` is quantised into `bands`, then mapped back
through `^gamma` and spread over `[floor, 1]`. Band boundaries are
antialiased with `fwidth`, and hue is preserved. It is per world
(`EnvironmentData::toon_curve`) and edited in the inspector → Shading.
`ToonLook` (`gfx/toon_material.rs`) is the one path from the environment
and `TimeOfDay` to the GPU: it is extracted every frame into the scene
uniform (§5.0), so no material is touched by an environment edit.

### 6.4 Time of day, and the lights that don't exist

`TimeOfDay { t }` (engine-api; 0 sunrise, 0.5 noon, 1 sunset) picks a point
on the world's `SunArc`, which is derived from the authored sun as its noon.
The engine never advances it: the inspector's Sun section has a preview
slider and gameplay plugins are meant to drive it. `ToonLook` and
`SkyColors` follow it.

**There are no Bevy lights in the app** (since 2026-11-08). `BakedSun` is a
bare `Transform` the bake reads its direction from; the ambient lives in
`EnvironmentData` and reaches the shaders through the scene uniform. Placed
point and spot lights are bake inputs only: no Bevy light component is ever
spawned for them. No shadow maps, no clustered lights.

---

## 7. Geometry

### 7.1 Terrain chunks
- **Size.** 256×256 vertices at 0.25 m, so a chunk is 63.75 m on a side.
  `Mesh3d` per chunk, with a per-chunk material (§5.2), an `Aabb`, and a
  child heightfield collider (64×64).
- **LODs.** Four, built off-thread together. Strides are 1/2/4/8, giving
  65 536 / 16 384 / 4 096 / 1 024 surface vertices.
- **Skirts.** Each LOD has skirts round the edge, `stride × 1 m` deep,
  with zero normals that the vertex shader turns into "down".
- **Attributes.** POSITION, NORMAL (central differences), UV0 (all zero,
  only there to satisfy `VERTEX_UVS_A`), UV1 (planar 0–1 for the lightmap).
- **LOD switching** (`terrain/lod.rs`):
  - Swaps the `Mesh3d` handle by camera distance to the chunk's AABB centre.
  - Coarsening happens at the threshold; refining happens below 0.9× it.
  - At most one step per check, and it only re-checks after 15 m of camera
    movement.
  - The distances are a user setting (`TerrainLodSettings`, saved in
    `editor_settings.json`), default `[500, 1000, 2500]` m.
  - In practice most chunks stay at LOD0 (`REVIEW_PERFORMANCE.md` P1).

### 7.2 Placed objects
- Each is a glTF scene (`WorldAssetRoot`), converted to toon (§5.4), with an
  optional static trimesh collider.
- Lights, empties and groups spawn nothing visible. Lights are drawn as
  editor gizmos (§10).

### 7.3 The player
- The `meshes/character/` glTF, kinematic, toon + probe-lit, with a 0.54 m
  blob shadow.
- Skinning is ours: `scene_pass/skin.rs` writes joint × inverse-bind-pose
  matrices for every visible `SkinnedMesh` into bind group 0 binding 2 each
  frame, and the toon pipeline picks the `SKINNED` vertex variant from the
  mesh layout.
- An `AnimationGraph` with Idle / Jump / Run, 200 ms blends
  (`src/game/animation.rs`).
- Hidden in first person, shown in third (`camera_follow`).

---

## 8. Post-processing

`Core3d`, in `Core3dSystems::PostProcess`, on the gameplay camera only:

1. **`tonemapping`, `Tonemapping::Linear`.** This is no tone curve, but
   Bevy's `tone_mapping` still starts with `max(color, 0)`. That clamp is
   needed: the 5-band quantiser can produce slightly negative channels.
   `Tonemapping::None` is a full passthrough since 0.20, so never use it here.
2. **Edge detection.** Relative second difference of prepass depth, plus the
   crease angle between prepass normals. Its own doc is
   [`EDGE_DETECTION.md`](EDGE_DETECTION.md). `.after(tonemapping)`. Evaluated
   once per MSAA sample of the prepass textures and averaged — running after
   the colour resolve, that is the only antialiasing the lines can get, and
   what let FXAA go.
3. **Atmosphere.** Distance fog, then god rays, from the depth prepass.
   Its own doc is [`ATMOSPHERE.md`](ATMOSPHERE.md). Ordered after the edge
   pass through the `PostProcessPass` set, so outlines fog with the
   geometry they trace; skipped entirely when both effects are off.
4. Then `upscaling` to the target.

The presentation `Camera2d` runs its own Linear tonemapping over the sprite
and UI (`Msaa::Off`, no FXAA).

**Not present:** FXAA (removed 2026-11-17 — MSAA covers geometry, the edge
pass antialiases its own lines, and all FXAA added was a blur over texture
detail), bloom, SSAO, SSR, TAA, SMAA, colour grading overrides, environment
maps, skybox, and shadow maps. `bevy_anti_alias`, `bevy_post_process` and
`tonemapping_luts` aren't compiled in (`Cargo.toml`).

---

## 9. Atmosphere

- **Sky dome** (§5.3).
- **Distance fog and god rays** are one fullscreen pass of our own,
  `gfx::atmosphere`, driven from the depth prepass and ordered
  `.after(edge detection)` through the `PostProcessPass` set.
  Fog is Beer–Lambert with an optional exponential height profile, a sun
  tint and optional quantisation into flat bands; god rays march the depth
  buffer towards the sun's screen position. Both are switched on
  independently by `AtmosphereStyle` (inspector → nothing selected), and
  the pass is skipped entirely when both are off. The sky writes no depth,
  so it is excluded for free. Full reference: **`docs/ATMOSPHERE.md`**.
- **Bevy's `DistanceFog` and `VolumetricFog` are gone** from the camera
  (2026-11-04). Neither was doing anything: the volumetric one is stripped
  by bevy whenever no `VolumetricLight` exists, and `DistanceFog` only
  reached `StandardMaterial` meshes because our shaders never called bevy's
  fog function. Bevy's volumetric fog also needs a real-time cascaded
  shadow map from the sun, which `BakedSun` deliberately does not have —
  `docs/ATMOSPHERE.md` §5.

---

## 10. Editor-only visuals

| Visual | Mechanism |
|--------|-----------|
| Transform gizmo | `EditorGizmoGroup`: line width 3, `depth_bias -1` (draws over geometry), `src/editor/gizmo.rs` |
| Selection / hover boxes, placement preview outline, brush ring, cafe grid | default `Gizmos` group |
| Light markers | `LightGizmos` group; spheres for point lights, line + circle for spot lights; F8 / View ▸ Light gizmos |
| Collision shapes | avian `PhysicsGizmos` (green, colliders only; the terrain heightfield is excluded with `DebugRender::none()`); Shift+P / View ▸ Collision shapes |
| Placement preview | the real glTF, translucent `UnlitMaterial` (§5.5) |
| Brush disc | blended unlit disc on the terrain |
| Asset thumbnails | the offscreen rig on layer 7: renders until a readback shows the subject (CLAUDE.md, *Assets Browser*) |

Gizmos are drawn by our own line renderer (`scene_pass/gizmos.rs`: Bevy's
line shader copied verbatim, bound against bind group 0; solid / dotted /
dashed, depth bias, render layers; no line joints, no retained `Gizmo`).
They render on layer 0 through the gameplay camera after the scene pass's
depth copy, so they never get outlines.

---

## 11. Debug toggles

All of these keys work **only in the editor** (they're in
`EditorSet::InGame`, behind `keyboard_free`). The View menu has matching
checkboxes.

| Key | Effect | Applied by |
|-----|--------|-----------|
| Shift+L | baked lighting ↔ flat unlit (`ToonShading.unlit`, `TerrainShading.use_lightmap`) | `sync_lightmap_mode`, on any `UserSettings` change (see `REVIEW_BUGS.md` B4) |
| F2 | edge pass on/off | `sync_edge_detection_settings` |
| Shift+P | collision shapes | `sync_physics_debug` |
| F8 | light markers | `toggle_light_gizmos` (the gizmo config directly) |
| Shift+T | 4 px white crosshair (bevy_ui node) | `update_crosshair_display` |

Fog and god rays have no keybind; they are checkboxes in the inspector
(`docs/ATMOSPHERE.md` §6). Per-pass GPU timings are in the same panel —
§16 and `ATMOSPHERE.md` §7 explain how to read them.

---

## 12. The bake (offline)

[`LIGHTING.md`](LIGHTING.md) §2 has the detail. The flow, from
`src/game/world/baking/mod.rs` `run_bake`:

1. **Trigger.** Shift+B, the Bake button or File ▸ Bake send a
   `BakeMessage`. The region defaults to 3×3 chunks round `WorldFocus`.
2. **Shared inputs.** One `TriangleBvh` over the static, opaque occluders
   (placed objects and `RigidBody::Static` ancestry, minus `DynamicLit` and
   `alpha_blend` glass). The sun direction comes from `BakedSun` (the noon
   sun), and every loaded placed light is collected.
3. **Terrain.** GPU compute (`lightmap_bake.wgsl`, three passes per chunk —
   radiance, sun sweep, indirect) when `GpuBakeSupported`.
   That is a runtime flag set at `RenderStartup` from compute support plus
   a workgroup-storage canary, so it works on native and on WebGPU alike.
   Otherwise the CPU path runs, synchronously in `Update`, using rayon.
4. **Probes.** One `AsyncComputeTaskPool` task that bakes and writes each
   chunk's grid in turn, yielding between chunks on the web.
5. **Objects.** Jobs are collected on the main thread, then an async task
   rasterises them into the UV2 atlas, shades (rayon), blurs, dilates and
   writes the EXR.
6. **Applying results.** These land in the live materials without a reload:
   - GPU terrain: `handle_bake_complete` (a readback observer).
   - Objects: `apply_object_bake`.
   - Probes: `apply_probe_bake` → `ProbeStore`.

| Output | Name | Version constant |
|--------|------|------------------|
| Terrain lightmap | `worlds/{id}/chunks/chunk_X_Y_lightmap.v16.exr` | `LIGHTMAP_FORMAT_VERSION` 16 |
| Object lightmap | `worlds/{id}/objects/obj_{id}_{k}_lightmap.v16.exr` | same |
| Probe grid | `worlds/{id}/chunks/chunk_X_Y_probes.v15.bin` | `PROBE_FORMAT_VERSION` 15 |

The version is part of the file name, so older bakes are skipped (with a
warning), never misread. On the web, the same strings are OPFS keys.

---

## 13. Streaming and when things appear

From `src/game/world/streaming.rs`:
- **Rings.** The load ring is Chebyshev radius 4 (about ±255 m) and the
  unload ring is 6. Loads go closest first, with up to 9 new loads and 2
  spawns per frame. Dirty and undo-pinned chunks never unload.
- **Native.**
  - A chunk's 4 LOD meshes, heightfield collider, decoded lightmap and
    decoded probe grid are all built in **one** async task. Terrain is
    therefore lit the frame it appears.
  - Its probes enter the volume over the next couple of frames (budget).
- **Web.**
  - Four OPFS reads per chunk: terrain, objects, lightmap and probes.
  - Meshing waits for **all four**, so on the web a chunk appears already
    lit, just later.
- **Objects.** A placed object's lightmaps arrive after its glTF loads and
  converts: native polls in `apply_object_lightmaps`, the web adds an async
  fetch step. So an object can show unlit (white radiance) for a frame or more.

---

## 14. Native vs web

There is no `cfg` anywhere in `src/game/gfx/` or in the shaders. The
differences are elsewhere:

| | Native | Web (WebGPU) |
|---|---|---|
| Build | — | `bevy/webgpu`; WebGL2 is not a target (it is a compile-time cfg, and one binary can't serve both) |
| GPU terrain bake | yes | yes (runtime flag, not a cfg) |
| Threads | rayon + task pools | **one**: rayon falls back to one thread and `AsyncComputeTaskPool` is `spawn_local` on the main thread, so CPU bakes, meshing, EXR/probe decode and probe fills are all main-thread long tasks |
| Bake/chunk I/O | `std::fs`, `AssetServer` | OPFS futures |
| Bindless / binding arrays | available, unused | unavailable |
| Bevy `IrradianceVolume` | available, unused | `cfg`'d out, which is why the probe volume is hand-rolled |
| Shader uniformity | naga skips the fragment uniformity check | **Tint enforces it**: `textureSample`, `textureSampleBias`, `dpdx`/`fwidth` must be in uniform control flow, or pipeline creation fails (black screen). Branch on a `let` read from the uniform. Check with `node tools/tint-check.mjs` (WGSL repro) |

---

## 15. Shader inventory

All are WESL except the compute bake.

| File | Stage | Used by | Tested by |
|------|-------|---------|-----------|
| `scene/mesh_io.wesl` | module | scene-pass varyings (toon, sky, unlit) | `shader_check` (via its importers) |
| `scene/mesh_vertex.wesl` | vertex | `ToonMaterial`, `SkyDomeMaterial`, `UnlitMaterial`; `SKINNED` variant | `shader_check` (every variant) |
| `toon_lighting.wesl` | fragment (colour + normal target) | `ToonMaterial` | `toon_curve_matches_the_shaders` (curve block); `the_normal_target_gets_the_facing_normal`; `shader_check` (every variant, with and without `SCENE_NORMAL_TARGET`) |
| `scene/bindings.wesl` | module | scene pass (view + instance bind group) | `shader_check` (via its importers) |
| `scene/terrain_io.wesl` | module | terrain vertex/fragment varyings | `shader_check` (via its importers) |
| `scene/terrain_vertex.wesl` | vertex | `TerrainMaterial` | `shader_check` |
| `terrain_toon.wesl` | fragment (colour + normal target) | `TerrainMaterial` | `toon_curve_matches_the_shaders`; `shader_check` |
| `sky_dome.wesl` | fragment | `SkyDomeMaterial` (scene pass, background layer) | `shader_check` |
| `unlit.wesl` | fragment | `UnlitMaterial` (scene pass, transparent layer) | `shader_check` (every variant) |
| `gizmos/lines.wesl` | vertex + fragment | `scene_pass::gizmos` (Bevy's line shader, verbatim) | — |
| `atmosphere_post.wesl` | fragment (Bevy fullscreen vertex) | `AtmospherePlugin` | uniform layout + the fog closed form in Rust (`atmosphere.rs` tests) |
| `edge_detection_post.wesl` | fragment (Bevy fullscreen vertex) | `EdgeDetectionPlugin` | naga validation via import substitution; uniform size; plane/step geometry (`post_process.rs` tests) |
| `lightmap_bake.wgsl` | compute 16×16 | GPU terrain bake | naga validation, uniform size, f16 packing (`gpu.rs` tests) |

The material shaders import a few `bevy_pbr` modules, so they only compile
inside a WESL resolver. `gfx/shader_check.rs` runs the same `wesl::compile`
bevy does against verbatim stand-ins for those modules and naga-validates
every combination of the defs each shader branches on, so a broken material
fragment shader fails `cargo test`. naga skips WebGPU's uniformity rule:
`DUMP_WGSL=<dir> cargo test shader_check` writes each variant out for
`tools/tint-check.mjs`. Module paths in the test resolver mirror the asset
layout (`package::shaders::scene::terrain_io` and so on), because that is how
the runtime derives them — so our shaders' imports of *each other* are real,
and only bevy's modules are stubbed. Terrain's vertex shader is covered now
that it imports our modules instead of bevy's.

---

## 16. Measured costs

Web numbers are from 2026-11-03, cafe world, headless Chrome on an M-series
Mac ([`WEB_PROFILING.md`](WEB_PROFILING.md)).

| What | Cost |
|------|------|
| Probe volume, old full rebuild | 47–101 ms per rebuild on web (the walking stutter) |
| Probe volume, incremental fill | ≤ 4.7 ms max / 0.9 ms p95 per frame on web; native: full window 12.8 ms, one chunk 1.4 ms, one-cell step 0.15 ms |
| Probe volume memory | 56.6 MB GPU (4 × 14.2 MB); probe file about 2.9–3.4 MB per chunk; a full 81-chunk ring about 230 MB in `ProbeStore` |
| Load-time hitches on web, no span | OPFS chunk futures (frames of 327–600 ms), trimesh collider build in `FixedMain` (106 ms), `apply_object_lightmaps` (71 ms), first `extract_render_asset<RenderMesh>` (62 ms), first egui pass (267 ms) |
| Terrain EXR / VRAM | about 11 MB of VRAM per baked chunk since lightmaps v16 (was 8) |
| CPU terrain bake | sun 329 / AO 3347 / bounce 2829 ns per texel; a 3×3 region about 1.6 s single-threaded after the two-pass split (was about 61 s), before the sun sweep added ~35 shadow rays per half-res texel |
| Object bake (cafe) | shading about 0.46 s of about 0.6 s |

`Time<Virtual>::set_max_delta(50 ms)` caps fixed-step catch-up after a hitch.

**For live numbers, don't guess from this table**: the inspector's
*Performance* section (nothing selected) has a frame-time trace, an A/B
measurement that prices one effect by switching it off and on, and per-pass
GPU times where the adapter can produce them. Per-pass timings are empty on
macOS — Metal has no `TIMESTAMP_QUERY_INSIDE_PASSES`, which is what bevy's
spans need — so the A/B measurement is the one to use there. It also
splits each frame into main-thread work, render-thread work and time spent
waiting for a swapchain image, which is how to tell a slow frame from one
pinned to the display. `docs/PERFORMANCE.md`.

---

## 17. Things that don't do what they look like

Each item was read from the code; none was observed on screen. Re-checked
2026-12-10; open items are tracked in `REVIEW_BUGS.md` /
`REVIEW_PERFORMANCE.md`.

1. ~~Volumetric fog is a no-op.~~ Fixed 2026-11-04 (removed).
2. ~~Distance fog doesn't touch the world.~~ Fixed 2026-11-04: our own
   post-process (`docs/ATMOSPHERE.md`).
3. ~~`outline.rs` is inert.~~ Fixed 2026-11-04 (deleted, ABI 13).
4. **Shift+L doesn't reach new toon materials, and overwrites deliberately
   unlit ones.** Still open — `REVIEW_BUGS.md` B4.
5. **Terrain LOD > 0 is nearly unused** at the default distances. Still
   open — `REVIEW_PERFORMANCE.md` P1.
6. ~~Skirt normals in the prepass.~~ Fixed 2026-11-07.
7. **The blob shadow doesn't check its caster's visibility.** Still open —
   `REVIEW_BUGS.md` B8.
8. ~~cafe-sim's thumbnail cameras use `TonyMcMapface` without LUTs.~~ Fixed:
   both thumbnail rigs use `Tonemapping::Linear`.
9. ~~The gameplay image is a fixed 1920×1080 with a nearest sampler.~~ Fixed
   2026-11-17 (§4).
10. ~~The depth prepass is paid even with both post passes off.~~ Superseded
    2026-11-08: there is no separate prepass; the scene pass writes depth
    once and copies it.
11. **`DepthPrepass` / `NormalPrepass` on the camera don't mean Bevy's
    prepass runs.** They make Bevy *create* `ViewPrepassTextures` (the depth
    copy destination and the normal target); the scene pass writes them, and
    Bevy's own prepass is suppressed (§2).

## 18. Stale docs and comments

Docs were reorganised on 2026-12-10: finished plans moved to `docs/archive/`
(with a README saying which parts are history), the obsolete Bevy 0.17
render-graph guides and `GRAPHICS_OVERVIEW.md` were deleted (the latter is
superseded by `ENGINE_GUIDE.md` §7), and this file was brought up to date.

Remaining stale **code comments** are listed in `REVIEW_BUGS.md` ("Stale
comments in code").
