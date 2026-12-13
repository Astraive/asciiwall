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

### Portable reconciliation contract (MON-003)

`ascii_runtime::outputs` implements this policy as portable, single-owner state with no native calls:

- **Input is a full enumeration.** After any display notification (hotplug, lid/clamshell, mirror change, resume reprobe, display-manager/compositor recovery) the host builds a validated `HostSnapshot` (at most 32 outputs, unique native handles, mirror targets naming a present source). `reconcile_outputs(old: &OutputState, new: &HostSnapshot) -> ReconcilePlan` is pure; the recorded `TopologyCause` is diagnostic only and notification dimensions are never interpreted. A snapshot with an already-applied generation is a `Duplicate` no-op and an older one is `Stale`; a plan computed against a state that has since moved is rejected.
- **Matching tiers.** (1) a local `PlatformDisplayId` unique in the snapshot and among remembered displays; (2) a local `HardwareFingerprint` unique on both sides, which preserves the assignment across connector or dock renames; (3) within one host epoch, the same native handle and connector name. Missing or duplicate hardware identifiers never force a match: any leftover output that could be a remembered display with an assignment or label yields a `RemapRequest` (with remembered labels for the UI), and those assignments stay parked as `AwaitingRemap` until `OutputState::resolve_remap` records the user's explicit choice, which the display then learns locally.
- **Private identity.** `PlatformDisplayId`, `HardwareFingerprint` and `UserLabel` are local machine state: no serialization, redacted `Debug`, no byte accessor. Hosts pass salted local digests, never raw EDID serials or device paths. Display IDs are local `MonitorId` values and are not portable assignment identity.
- **Leases.** Each attach allocates a never-reused `LeaseId` with its own cancellation token. Disconnect, becoming a mirror target, a native-handle change and a host-epoch change (compositor recovery) retire the lease and cancel its token before any other state changes. `commit_present` and `accept_completion` reject a `SurfaceWorkTicket` whose lease is not the display's current lease, so preparation or commit racing hotplug cannot present to a retired lease and an old completion cannot target a replacement lease.
- **Parking and grace.** A disconnected or mirrored assignment parks with its resources held for at most the configured grace (bounded to 10 minutes); `expire_parked` releases them and keeps the assignment and its settings parked. Reconnect produces an `Attach` action; the host must re-probe scale, backend and package availability and call `OutputState::attach`, which restores only a valid assignment (otherwise it stays parked as `BackendUnavailable` or `PackageUnavailable`) and returns the topology generation for rebuilding capabilities and transforms.

Known limitations: remembered displays are held in memory only (at most 64) and are not yet persisted; no native adapter feeds `HostSnapshot` yet, so this contract is exercised only by synthetic tests (`cargo test -p ascii-runtime --test display_lifecycle -- --nocapture`). The manual docking/lid/mirror identity matrix has not been run, and no native hotplug evidence is recorded.

## Resource sharing

Share decoders and conversions only when source, timeline, settings, font metrics, and grid are compatible. Different resolutions may share decoded media but require different cell grids. Different GPUs can require separate devices/atlases and copies; sharing a Rust Arc does not share a native GPU allocation across devices.

One slow output must not block presentation everywhere. Use per-output pacing and bounded queues. Aggregate all outputs when enforcing memory, decoder, and export budgets.

### Portable assignment-mode contract (MON-002)

`ascii_runtime::output_modes` implements the assignment modes and sharing rules above as portable, single-owner state with no native calls:

- **Plans are pure and exact.** `OutputGroup::plan(present, generation)` maps a validated group (unique members; mirror and synchronized need at least two outputs; at most 16) and the outputs currently present to an `AssignmentPlan`. Each present member gets an integer fit preview: the content rectangle in its surface pixels, the visible scene window and the character grid that covers the content (`floor(content / cell)`). Letterbox centers the whole scene with blank bars, crop fills the surface with a centered scene window, and stretch is used only when selected.
- **Modes.** Independent members each own a scene (source, effective settings, font) and a timeline; pausing or seeking one never moves another. Mirror members share one scene and one timeline but fit independently, so a 1920x1080 and a 1280x1024 output get different grids. Span fits one scene into the selected virtual rectangle, which may have a negative origin and include gaps; each output shows the part of the fitted scene it covers, gap pixels are part of the scene but shown nowhere, and overlapping span outputs are rejected. Synchronized members own their scenes and timelines but derive media time from one shared monotonic phase (`phase mod own duration`); control operations move the shared phase. `ModeClock` reports which outputs a pause, resume or seek affected and rejects non-monotonic instants.
- **Missing outputs.** Absent members are listed in `AssignmentPlan::missing`; the remaining outputs keep their plans unchanged. A span keeps its selected virtual rectangle (`MissingOutputPolicy::KeepLayout`) unless the user explicitly selected `RefitToRemaining` (refit into the bounding rectangle of the remaining outputs, still under the scene's fit policy) or `SuspendGroup` (no content until every output returns). The span preview reports the effective rectangle, the fitted scene rectangle and the uncovered scene pixels.
- **Sharing.** `SharingPlan::from_plan` shares decode only between outputs on the same source and the same timeline, and conversion only when source, timeline, effective settings, font metrics, grid and visible scene window all agree. Glyph atlases are keyed by (adapter, font) and cell buffers by (adapter, conversion), so two adapters always count two native allocations and one upload each per frame; an `Arc` to CPU data is not cross-device GPU sharing.
- **Budgets.** `ResourceLedger` charges the active, prepared and replaced presentation states plus exports against one aggregate CPU, decoder, export, per-adapter and total-GPU budget. At most two presentation states may be held (running plus one prepared or retiring state during an Apply overlap); a third is refused with `ApplyOverlapExceeded` until the replaced state is released, and anything over budget is refused with `BudgetExceeded(resource)` rather than partially admitted. Commits with an unknown generation fail as `StaleGeneration`, role mismatches as `InvalidState`.
- **Pacing.** `OutputPacer` keeps a per-output refresh deadline and a bounded, drop-oldest queue (capacity 1 to 8). Production never waits on a presenter: a stalled presenter fills only its own queue, after which its oldest frames are dropped and counted, while healthy outputs keep advancing. Missed deadlines are skipped, not replayed. Retargeting to a new plan discards queued frames of older generations and drops removed outputs. Span and mirror presentation across mixed refresh rates or adapters is therefore best effort: there is no synchronized scanout, and outputs can show media times up to one refresh interval apart.

Evidence: synthetic fixtures only (`cargo test -p ascii-runtime --test output_modes`), with fake outputs (60 Hz and 50 Hz, one or two adapter IDs), a fake nanosecond clock and a stalled presenter. Known limitations: one group covers one mode, so combining, for example, a mirrored pair with an independent third output needs a caller-side merge of demands; cost figures are caller-supplied estimates, not measured native allocations; no native adapter, Windows presenter or GPU device feeds these types yet. The manual mixed-refresh/two-GPU procedure (apply each mode with aspect-ratio calibration, create span gaps, unplug an output, inspect fit preview and resource metrics) has not been run, and no native tuple, binary hash or physical evidence is recorded.

## Wallpaper geometry versus application geometry

Window rectangles are clipped to each output before mapping into scene space. An overlapping application can affect multiple wallpapers. Fullscreen pause is per-output where confidence permits; global game mode is an explicit separate user policy.

Coverage uses the union of relevant rectangles, not the sum of their areas. Transparent windows, rounded corners, shadows, and unknown workspace membership make exact occlusion uncertain. Never advertise exact visibility when only rectangles are available.

## Test patterns

Use `ascii_scene::render_calibration` from `ascii-scene` for deterministic diagnostic patterns: numbered cells, corner markers, a phase line, optional pointer crosshair, and opt-in `CalibrationDiagnostics.monitor_label` (non-ASCII/control characters are replaced with `?`). Normalized pointer coordinates select equal-sized cell intervals; the inclusive maximum selects the last cell, while corner markers take priority over the crosshair. The renderer only produces character storage; it is not evidence of native desktop presentation. Headless tests cover bounded descriptor validation, topology transforms, and deterministic marker rendering, but do not exercise Windows display capture or prove marker visibility.

### Native acceptance gates

The Windows capture path requires per-monitor-aware caller-owned HWNDs and current `MonitorIdentity` values; the current `WindowsHost` does not expose its HWNDs. PR #387 adds a host with public physical `DisplayInfo` identities, but keeps each owned surface HWND private and does not call `enumerate_active_windows_topology`, so it does not yet provide the inputs needed by this adapter. Do not claim native monitor calibration until that integration point exists.

**Physical calibration procedure (requires that adapter/host integration):**

1. On a named Windows machine, record the Windows build, GPU, connected display arrangement, each display's Windows scale and orientation, and whether any outputs are cloned. Include at least one display left of primary and a mixed-scale arrangement; do not record device paths, HWND values, or raw DPI.
2. Run the host on a per-monitor-aware UI thread. Enumerate the full topology, keep one valid output HWND and its current `MonitorIdentity` per active source HMONITOR, and capture a topology snapshot. Confirm each identity fallback's signed physical bounds match `GetMonitorInfoW`; native output scale must remain 100% because both desktop points and surfaces are physical pixels. For clones, use the single source HMONITOR/HWND and do not treat targets as independent surfaces.
3. Render the calibration pattern into each output surface using that output's prepared grid. Advance the phase line, then route a pointer crosshair from desktop coordinates through the captured transform. Visually confirm A/B/C/D at the four physical surface corners, row-major cell numbering and phase orientation, and that the crosshair follows the pointer on the intended display without a scale jump at display boundaries. The optional label must use an approved non-sensitive label, not a hardware path.
4. Repeat with Windows display orientation set to portrait and back to landscape. Windows already presents native monitor bounds in the selected orientation, so the native descriptor must keep `OutputRotation::None` rather than rotate the physical surface a second time; confirm the captured bounds swap width/height as appropriate and markers remain upright. Repeat after a display reorder/hotplug: refresh the generation, reject stale snapshots, and recapture before continuing. For clones, verify the one source's fan-out visibly reaches the cloned physical panels.
5. Save screenshots or equivalent visual evidence with the recorded configuration and note which output/rotation each image proves. A successful capture/API result, a synthetic descriptor test, or a character buffer alone does not pass this gate.

Do not perform this procedure without a connected physical display session and explicit interactive acceptance. No physical multi-monitor calibration or native desktop acceptance has been recorded.

The separate Windows desktop-host visibility attempt in [host-probe evidence](../../tests/platform/host-probe.md) reported no visible background change; it did not pass below-icon visibility. That result is distinct from monitor topology/calibration. Visible placement, focus/non-activation, icon interaction, and hotplug recovery require their own user-session evidence; do not infer them from synthetic tests, a successful surface attach/present, or a calibration render. No physical multi-monitor calibration or native desktop acceptance has been recorded.
