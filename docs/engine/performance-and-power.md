# Performance budgets and power policy

All numbers here are **initial design targets**, not measured product claims. Benchmark results must name hardware, OS, graphics backend, display resolution/refresh, source codec, grid, scene, and measurement method.

## Work categories

Account separately for decoding, preprocessing, glyph matching, simulation, GPU upload, drawing, composition, IPC, and background monitoring. A low glyph count does not imply low energy use if a 4K decoder or a high-rate global event poll continues running.

## Proposed profiles

| Profile | Animation cap | Typical starting grid width | Behavior |
| --- | --- | --- | --- |
| Quiet | 20 FPS | 160 columns | minimal effects, aggressive offscreen/idle suppression |
| Balanced | 30 FPS | 240 columns | default quality, bounded structural matching |
| Performance | 60 FPS | 320 columns | higher cost with explicit user choice |
| Battery | 10 FPS or static | 120 columns | reduce optional effects and monitoring |
| Static | event-driven | chosen image grid | no continuous animation timer |

Rows derive from actual content/cell aspect, not a square-grid assumption. Limit total cells, texture sizes, particles, and decoder instances in addition to column count.

## First benchmark budgets

On a chosen baseline integrated-GPU machine, target an end-to-end 30 FPS frame deadline of 33.3 ms with headroom. A provisional split might reserve 8 ms p95 for conversion at the documented baseline grid and 4 ms p95 for rendering, leaving decode/scheduling overhead. These are engineering goals to validate, not a promise for any image, codec, or computer.

Record CPU time per frame, p50/p95/p99 latency, dropped/late frames, wakeups, resident memory, GPU memory, and incremental power where instrumentation permits. A single Task Manager percentage is insufficient, especially across different core counts.

## Adaptation

Reduce only marked adaptive controls: presentation FPS, analysis resolution, quality candidate count, optional postprocessing, and monitoring frequency. Apply hysteresis to avoid oscillation. Show effective settings separately from requested settings. Never silently alter the source palette, semantic scene parameters, or saved preset.

### Implemented policy (`ascii_runtime::quality`, PERF-005)

`QualityPolicy::update(&RuntimeMetrics) -> QualityDecision` (and `update_with` for per-output, static-source and power-ceiling context) implements the adaptation rules above. Tuning windows are proposed implementation values in `QualityConfig`, to be evidence-tuned; they are not source policy and no benchmark has validated them.

- One `update` call is one evaluation window. Cost is the largest of the `cpu_time_per_frame` p95 and the sum of per-category p95 values (so decode and monitoring cost cannot hide behind a small glyph count), raised further by the summed cost of outputs that do work.
- Overload (cost above the declared deadline, or >= 200 per mille late/dropped frames) for 3 consecutive windows degrades one control by one step (`max(1, v/4)`). Order: postprocessing, monitoring frequency, candidate count, analysis columns, presentation FPS. At most one step per 3 windows.
- Recovery (cost <= 80% of the deadline and <= 50 per mille late/dropped) for 10 consecutive windows restores one control one step toward its requested value, in reverse order, never above the requested value or an external ceiling.
- Between 80% and 100% of the deadline the policy holds and resets both streaks, so alternating near-threshold metrics cannot oscillate. Every change resets both streaks.
- Missing metrics hold the current values (no degradation, no recovery) with reason `MissingMetrics`; unavailable is never treated as zero.
- Only controls marked in `AdaptiveControls` change. Palette, seed and semantic parameters travel as `PinnedSettings` and are echoed unchanged; requested values are exposed beside effective values and a per-decision reason.
- Trustworthy occlusion removes an output from the global cost; unknown or transparent visibility counts as visible. Non-live modes (paused, static, suspended) and static sources yield zero scheduled FPS and no continuous work; quality recovery never changes pause state, which stays with the power arbiter.
- Decisions are kept in a bounded 128-entry numeric trace (`QualityPolicy::trace`) with no content capture.
- `QualityProfile::caps()` carries the profile FPS and column numbers above plus proposed, unmeasured cell, texture, particle and decoder ceilings; `rows_for` derives rows from content/cell aspect.

Limits: windows and ceilings are unmeasured defaults; no native or battery benchmark evidence exists yet. macOS/Linux are deferred by user decision.

Pause/throttle policies operate per display when reliable visibility exists. Fully covered opaque windows can justify reduced work; transparent/unknown windows cannot prove total occlusion. Retain conservative behavior rather than pausing incorrectly.

## Resource ceilings

Use bounded frame queues, one shared decoder for genuinely synchronized identical streams, atlas reuse, and cancellation on invalidation. Limit simultaneous exports and imports. Warn before high-resolution dual-scene transitions because they temporarily increase memory.

Do not advertise '0% CPU/GPU' as an absolute. Even a paused process can have event handling and bookkeeping overhead. The practical requirement is no unnecessary animation/decoding work and measured low idle wakeups.
