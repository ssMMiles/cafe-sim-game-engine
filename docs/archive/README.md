# Archive

Plans and design documents whose work has shipped, kept for the reasoning
behind the code. **They are history, not references**: each was accurate
when its work landed, and later changes have moved some details on. Where an
archived doc and a current one ([`../README.md`](../README.md)) disagree, the
current one is right.

Moved here on 2026-12-10.

| Doc | What it planned | Landed | Superseded in places by |
|-----|-----------------|--------|--------------------------|
| [`LEVEL_SAVE_DESIGN.md`](LEVEL_SAVE_DESIGN.md) | The level save system: chunk files, placed entities, script bindings | 2026-10-21 | Current formats in `CLAUDE.md` "Level Persistence" and `ENGINE_GUIDE.md` §5 |
| [`EDITOR_CONTROLS_PLAN.md`](EDITOR_CONTROLS_PLAN.md) | Contextual key hints, grab, plugin lifecycle following the editor mode, the cafe shell as a level entity | Oct 2026 | `EDITOR_UI_DESIGN.md` replaced parts of it |
| [`EDITOR_UI_DESIGN.md`](EDITOR_UI_DESIGN.md) | The docked egui editor, all five phases | 2026-10-24 | `ENGINE_GUIDE.md` §10 |
| [`BEVY_0_20_UPGRADE_PLAN.md`](BEVY_0_20_UPGRADE_PLAN.md) | Bevy 0.18 → 0.20 (render graph → `Core3d` systems, naga_oil → WESL) | 2026-10-27 | — |
| [`ASSET_BROWSER_PLAN.md`](ASSET_BROWSER_PLAN.md) | The Assets tab and thumbnails | 2026-10-28 | Thumbnails now wait on a readback; subjects are toon-converted (no `StandardMaterial`) |
| [`PREFABS_PLAN.md`](PREFABS_PLAN.md) | Linked prefab instances | 2026-10-28 | — |
| [`UNDO_REDO_PLAN.md`](UNDO_REDO_PLAN.md) | Undo/redo for level edits | 2026-10-28 | — |
| [`DYNAMIC_LIGHTING_PLAN.md`](DYNAMIC_LIGHTING_PLAN.md) | The probe volume and blob shadows | 2026-10-28 | 1 m lattice, incremental fill, B-spline read, sun intervals — `LIGHTING.md`, `GRAPHICS.md` §6.2 |
| [`PLUGIN_LIGHTING_PLAN.md`](PLUGIN_LIGHTING_PLAN.md) | Lighting plugin-spawned objects (`ConvertToToon`, shared probe-lit materials) | 2026-10-31 | `UnlitMaterial` replaced the PBR ghosts |
| [`GPU_OBJECT_BAKE_PLAN.md`](GPU_OBJECT_BAKE_PLAN.md) | Moving the object bake off the frame / onto the GPU | Stage 1 + the per-cell lattice (2026-11-15); the GPU stage was argued against | — |
| [`SCENE_PASS_PLAN.md`](SCENE_PASS_PLAN.md) | Replacing bevy_pbr's passes with our own | Phases 0–5, 2026-11-06 → 11-08 | `GRAPHICS.md` §2, §5 |
| [`TERRAIN_PAINTING_PLAN.md`](TERRAIN_PAINTING_PLAN.md) | Terrain painting: palette, paint map, rules, bake albedo | Phases 0–4, 2026-11-10 → 11-14 (full-colour layers 11-17) | `GRAPHICS.md` §5.2; `CLAUDE.md` "Terrain painting" |
| [`TRANSPARENCY_PLAN.md`](TRANSPARENCY_PLAN.md) | Lit, alpha-blended glass | Phases 1–2, 2026-11-17 | — |
| [`SUN_ARC_PLAN.md`](SUN_ARC_PLAN.md) | Time of day with baked shadows that move | Phases 0–4, 2026-11-20 (night, phase 5, out of scope) | `LIGHTING.md` (lightmaps v16) |
| [`memory.md`](memory.md) | The development log kept at the repo root until 2026-11-08: findings, gotchas and decisions per feature | — | `CLAUDE.md` carries the rules that still apply |

Deleted rather than archived (in git history if ever needed):
`RENDER_GRAPH.md` and `BEVY_RENDER_GRAPH_NODES.md` (Bevy 0.17's render graph,
which no longer exists) and `GRAPHICS_OVERVIEW.md` (superseded by
`ENGINE_GUIDE.md` §7).
