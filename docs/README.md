# Docs

Start with **[`ENGINE_GUIDE.md`](ENGINE_GUIDE.md)**: a plain-English tour of
the whole engine, from launch to pixels, with links into everything below.
Day-to-day working rules (build configurations, invariants, gotchas) are in
`CLAUDE.md` at the repo root.

Updated 2026-12-10.

## Current references

These describe the engine as it is. Keep them true when you change the code
they cover.

| Doc | Covers |
|-----|--------|
| [`ENGINE_GUIDE.md`](ENGINE_GUIDE.md) | Everything, in English: startup, Bevy usage, world data, streaming, renderer, baking, physics, editor, plugins, web |
| [`GRAPHICS.md`](GRAPHICS.md) | The renderer at file-and-binding level: cameras, targets, materials, bind groups, passes, shaders |
| [`LIGHTING.md`](LIGHTING.md) | The lighting model: units, the bake equation, the sun arc, the toon curve, knobs, invariants, known defects |
| [`EDGE_DETECTION.md`](EDGE_DETECTION.md) | The outline post-process: the maths, knobs and symptoms |
| [`ATMOSPHERE.md`](ATMOSPHERE.md) | Distance fog and god rays |
| [`PERFORMANCE.md`](PERFORMANCE.md) | The editor's Performance panel: frame vs work time, vsync and caps, A/B, GPU timers |
| [`SCENE_PASS_BASELINE.md`](SCENE_PASS_BASELINE.md) | How to take a renderer measurement, and the tables taken during the scene-pass work |
| [`WEB_PROFILING.md`](WEB_PROFILING.md) | Tracing the browser build and the hitches measured there |
| [`WORLD_SHARING.md`](WORLD_SHARING.md) | World zips: native export, browser import |
| [`BUILD_TIMES.md`](BUILD_TIMES.md) | Why builds are slow and what was done about it |
| [`PLUGIN_LEVEL_ENTITY_CONTRACT.md`](PLUGIN_LEVEL_ENTITY_CONTRACT.md) | Who owns what between plugins and level entities |

## Reviews (2026-12-10)

Read from the code at `59d0f01`, not measured or reproduced. Each item says
what to check before fixing it.

| Doc | Covers |
|-----|--------|
| [`REVIEW_BUGS.md`](REVIEW_BUGS.md) | Correctness: one data-corruption bug in streaming, save robustness, settings side effects, smaller issues |
| [`REVIEW_PERFORMANCE.md`](REVIEW_PERFORMANCE.md) | CPU, GPU and memory costs, ranked by payoff, plus what is already good |

## Plans still in progress

| Doc | State |
|-----|-------|
| [`CAFE_DRINK_MINIGAMES_PLAN.md`](CAFE_DRINK_MINIGAMES_PLAN.md) | Phases 1–4 built, phase 5 (parallel steps) not started. §12 is the current reference for the brew lab |
| [`STATIC_PLUGINS_PLAN.md`](STATIC_PLUGINS_PLAN.md) | Steps 1–3 landed, step 4 open |

## Archive

[`archive/`](archive/README.md) holds plans and designs whose work is done,
plus the old development log. They explain *why* things are the way they
are, but their details may have moved on since; the current references above
win where they disagree.
