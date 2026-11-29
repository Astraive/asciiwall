# Multi-monitor geometry, identity, and scaling

## Coordinate spaces

Maintain explicit transforms between OS-desktop coordinates, output-local logical coordinates, physical framebuffer pixels, scene-normalized coordinates, and character-cell coordinates. Every event states its space and display identity. Never pass an unlabelled `(x, y)` across an adapter boundary.

Support negative origins, mixed DPI, rotation, portrait monitors, mirrored outputs, and fractional scale. A cursor crossing displays must not jump due to double-applied scaling. Keep physical pixel rounding at presentation boundaries and use floating-point scene coordinates for interaction.

## Windows adapter boundary

The Windows adapter accepts complete, bounded output descriptors and converts them into shared `ascii-core` topology/transform types. IDs must be nonzero and unique; explicit scale percentages from 50% through 500% are represented directly, while invalid scales, geometry, generations, ambiguous mappings, and over-budget input fail closed. Negative virtual-desktop origins and rotation are preserved.

Native capture requires one caller-owned output HWND, its current core `MonitorIdentity`, and prepared character-grid dimensions per active HMONITOR. It verifies that each identity's fallback geometry matches current `GetMonitorInfoW` bounds and reuses the caller's `MonitorId` verbatim, so desktop-point routing selects the same ID as host events. Both the calling thread and HWND must be per-monitor-aware. `GetDpiForWindow` is queried and range-checked only as per-monitor scale evidence; its DPI is not stored as `OutputScale`. Because monitor bounds and per-monitor-aware HWND surfaces are both in physical pixels, the native `OutputScale` remains 100% (1:1), with no DPI multiplier. Full target device paths are retained privately for exact duplicate checks and two-read equality; paths, labels, HWNDs, and raw DPI are never returned or logged. No-HWND scale/identity guessing is unsupported. The current `WindowsHost` does not expose these surface HWNDs, so this capture API is not wired into PRJ-001.

Native clone targets that share a source GDI name are grouped as one logical desktop source/HMONITOR, with one caller HWND and one core `MonitorIdentity`; every active target path is still privately captured and compared across the two bounded reads. Windows performs clone fan-out and target rotation, so the adapter does not fabricate per-target surfaces or IDs. A one-source clone topology is represented with the core `PerDisplay` mode; the core `Mirror` mode still requires at least two independent source outputs and is rejected for that one-source shape. The portable core mirror contract is tested from synthetic descriptors. Physical multi-monitor calibration, marker visibility, and native desktop acceptance remain unverified.

## Assignment modes

| Mode | Semantics |
|---|---|
| Independent | Different package/settings/timeline per output |
| Mirror | Same source/time; fit independently, not necessarily identical grids |
| Span | One virtual scene over a selected rectangle; account for gaps and negative origins |
| Synchronized | Separate scenes sharing a monotonic phase/clock |

Span across mixed refresh-rate/GPU outputs is best-effort, not perfectly synchronized scanout. Letterbox/crop rules must be shown in preview. Missing outputs do not stretch the remaining scene unless the user selected that policy.

## Identity and persistence

Use a local composite match of platform identifiers and remembered user labels. Hardware identifiers can be missing or duplicated. Never use an EDID serial as an exported portable assignment identity. Present a remapping screen when two candidates are ambiguous.

Disconnect parks the assignment, cancels its surface work, and releases resources after a short configured grace period. Reconnect revalidates scale, backend, and package availability. A dock appearing under a new connector name should not permanently discard the user's settings.

## Resource sharing

Share decoders and conversions only when source, timeline, settings, font metrics, and grid are compatible. Different resolutions may share decoded media but require different cell grids. Different GPUs can require separate devices/atlases and copies; sharing a Rust Arc does not share a native GPU allocation across devices.

One slow output must not block presentation everywhere. Use per-output pacing and bounded queues. Aggregate all outputs when enforcing memory, decoder, and export budgets.

## Wallpaper geometry versus application geometry

Window rectangles are clipped to each output before mapping into scene space. An overlapping application can affect multiple wallpapers. Fullscreen pause is per-output where confidence permits; global game mode is an explicit separate user policy.

Coverage uses the union of relevant rectangles, not the sum of their areas. Transparent windows, rounded corners, shadows, and unknown workspace membership make exact occlusion uncertain. Never advertise exact visibility when only rectangles are available.

## Test patterns

Use `ascii_scene::render_calibration` from `ascii-scene` for deterministic diagnostic patterns: numbered cells, corner markers, a phase line, optional pointer crosshair, and opt-in `CalibrationDiagnostics.monitor_label` (non-ASCII/control characters are replaced with `?`). This renders character storage only and is not evidence of native desktop presentation. Test 100/125/150/200 percent scale, a monitor left of primary, portrait rotation, hotplug during Apply, laptop-lid closure, and mirrored outputs. Physical marker visibility, multi-monitor calibration, and native desktop acceptance remain unverified.
