# Reactions to windows above the wallpaper

## What the feature means

Applications remain above the wallpaper. The engine can make particles avoid their estimated rectangles, produce a ripple when a window moves, dim exposed areas near a window, or pause while the desktop is covered. It does not draw over applications, read their content, or modify their windows.

Window geometry is platform dependent. Wayland toplevel lists do not universally provide global rectangles; compositor bridges require separate support. [S15](../research/source-register.md#s15) [S17](../research/source-register.md#s17) [S18](../research/source-register.md#s18) Windows bounds also require DPI/border normalization. [S05](../research/source-register.md#s05) [S06](../research/source-register.md#s06)

## Metadata model

Maintain an ephemeral handle, output intersections, bounds, minimized/cloaked/fullscreen/workspace state when available, z-order when available, and timestamp/confidence. IDs are local to the current session and may be reused after a window is destroyed. Do not persist titles or document names.

Snapshot initially, then reconcile event deltas with periodic low-frequency repair where supported. Filter own windows and shell chrome. Every remove/move event validates object generation. When metadata expires, fade its visual influence rather than freezing a permanent invisible obstacle.

## Effects

`avoid-rectangles` uses inflated rectangles with configurable margin and rounded-distance approximation. `window-wake` leaves short-lived flow behind a moved rectangle. `edge-glow` colors nearby glyphs in the wallpaper plane only. `open-close-ripple` triggers on qualified lifecycle events. `focus-mood` changes a global palette based on focus state, not app content. All default off until enabled.

Compute forces from signed distance fields or nearby spatial bins rather than testing every cell against every historical window. Bound observed windows, event rate, influence radius, and simulation cost. A resize storm should update the latest shape, not spawn thousands of particles.

## Occlusion and pause

Estimate covered area from the union of eligible rectangles clipped to the output. Summing areas double-counts overlaps. Bounds do not describe transparency, rounded corners, holes, shadows, or actual occlusion precisely, so label the result estimated coverage.

Suggested default: pause after at least 98 percent estimated coverage sustained for 1000 ms; resume below 90 percent for 300 ms. These are proposed tunable heuristics, not OS guarantees. Unknown geometry must not be interpreted as fully visible or fully covered; use a user-selected conservative policy.

Fullscreen pause is a separate signal and may work without rectangles. Support per-output pause and a separate 'pause all outputs when an app rule matches' option. Never resume over a manual pause or lock reason.

These signals feed `ascii_runtime::power::PauseArbiter` (PWR-001) as the per-output `Fullscreen` and `Coverage` reasons and the global `ApplicationRule` reason; they rank below user pause, lock, suspend, and host safety, so clearing them cannot resume a manually paused or locked output. See [Power, lock, session, and shutdown policy](../platform/power-lock-and-session.md#priority-model).

## Permission and state transitions

When a window feed disappears, remove its capability, decay obstacles over a short interval, and keep the underlying animation functional. On lock, clear the snapshot immediately. On workspace switch, rebuild membership before generating move effects to avoid a burst of fake window motion.

## Runtime metadata model (WIN-001)

`ascii_runtime::windows::WindowTracker` implements the portable metadata model above. It is a pure state machine: native adapters feed it, and no native window feed is wired to it yet.

- **Identity.** Each record is keyed by an adapter-local token plus an object generation (`WindowKey`, the same semantics as the platform observer's `WindowIdentity`). Move, state, z-order and destroy events must name the tracked generation (`StaleGeneration` otherwise). Removed generations leave a bounded tombstone (`max_tombstones`), so a late create or a snapshot entry cannot resurrect a destroyed window or update the window that reused its handle. Events older than the record's latest observation are rejected as `OutOfOrder`.
- **Snapshots and repair.** `apply_snapshot(entries, captured_at, now)` replaces membership without producing effects. Records updated after `captured_at` keep their newer values, and windows created after the query survive it, so query races cannot roll state back. `needs_repair` requests a low-frequency re-query (default 1 s) and after rate-limit drops, capacity refusals, loss, unlock and workspace changes.
- **Unknown is not zero.** Bounds, minimized, cloaked, fullscreen, workspace, output membership and z-order are each optional. Missing or out-of-range geometry (`max_coordinate`, `max_extent`) is stored as unknown and never becomes an obstacle; a first move from unknown geometry produces no wake effect.
- **Filtering.** Own-process windows and shell chrome are dropped at the boundary. Records carry no title, document name, process path or content, and the types do not implement serialization.
- **Decay.** A record not confirmed within `stale_after_ns` (default 3 s, longer than the repair interval) fades linearly over `stale_fade_ns` (1 s) and is then expired. Feed loss (`feed_lost`, `Denied` for permission revocation, `Unavailable` otherwise) clears the capability at once and fades the remaining influence over the declared `loss_fade_ns` (500 ms). The animation itself never depends on window metadata. `lock()` clears every record immediately.
- **Workspaces.** `workspace_changed` recomputes membership (windows on another known workspace stop being obstacles) and suppresses move and lifecycle effects until the next repair snapshot, or for at most `rebuild_settle_ns` (500 ms). Unlock uses the same rebuild.
- **State-only feeds.** With `WindowFeedCapability::StateOnly` (for example a Wayland toplevel list), `fullscreen()` can report a per-output signal from reported output membership, but `obstacles()` is always empty and no move effects are produced.
- **Per-output geometry.** `obstacles(transform, generation, now)` clips each visible rectangle with the typed `OutputTransform::clip_desktop_rect_to_surface` (scale and rotation aware) and rejects a stale topology generation. Window count, output membership (16), event rate (token bucket, default 240/s with a burst of 480), rectangle size and per-window move-effect spacing (33 ms) are all bounded. A resize storm updates the latest shape only.

Known limitations: no native Windows, macOS or Linux feed is connected, and confidence is reported only as native or estimated. Native adapter runs, the named OS/session tuple and binary/fixture hashes are not recorded here; macOS and Linux adapters are deferred by user decision.

## Coverage and pause model (WIN-002)

`ascii_runtime::occlusion` turns tracker snapshots into the per-output `Coverage` and `Fullscreen` pause reasons. It is portable and pure: no native feed is wired to it yet.

- **Union, not sum.** `coverage(tracker, transform, generation, now)` (the D09 `coverage` contract, with the tracker standing in for the window snapshot and the typed `OutputTransform` for the output rectangle) unions the eligible rectangles that `obstacles()` clips to the output, using coordinate compression with merged intervals (`union_coverage`). Overlaps count once, so two overlapping 60 percent windows report 100 percent, never 120; results are clamped to `[0, 1]` and are scale- and rotation-invariant. Tests compare it against a clipped integer-grid reference on 300 deterministic fixtures.
- **Always estimated.** `CoverageStatus::Estimated` carries the fraction plus a `basis` that is `Native` only when every counted rectangle was reported natively with known minimized, cloaked and (when a workspace is active) workspace state; otherwise it is `Estimated` and `uncertain_windows` counts the doubtful rectangles. Transparency, corners, holes and shadows are never detected.
- **Unknown is explicit.** No feed, a state-only feed, lock, feed loss and a workspace or unlock rebuild report `CoverageStatus::Unknown(reason)`, which is neither covered nor visible. Unknown never acquires a pause; `UnknownPolicy` decides only how long an existing pause is held (`Release` at once, or `HoldCurrent { max_hold_ns }`, default 2 s) before it is released. `OutputVisibility::held_by_unknown_policy` makes that state visible to status views.
- **Decay.** Rectangles whose tracker weight is below 1 (stale or fading after feed loss) are excluded from the union and counted in `decaying_windows`, so data that is no longer confirmed releases the pause after the normal resume delay instead of holding it forever.
- **Hysteresis.** `CoverageHysteresis` pauses after the estimate stays at or above `pause_at` (default 0.98) for `pause_after_ns` (1000 ms) and resumes after it stays below `resume_below` (0.90) for `resume_after_ns` (300 ms). Values between the thresholds keep the current state, so oscillation around either boundary cannot flap. A clock-epoch change restarts the timers. Thresholds are validated (`0 < resume_below <= pause_at <= 1`) and are tunable heuristics, not OS guarantees.
- **Fullscreen.** Fullscreen uses `WindowTracker::fullscreen`, which works on state-only feeds with output membership. `FullscreenMode::PerOutput` (default) pauses only the affected output, `AnyOutput` pauses every evaluated output while any output reports fullscreen (still as output-scoped reasons), and `Disabled` turns it off. The separate global "pause all outputs when an app rule matches" option is `PauseReason::ApplicationRule`, owned by the rule engine.
- **Composition.** `OcclusionPolicy::evaluate` is the single producer of the output-scoped `Coverage` and `Fullscreen` reasons in `PauseArbiter` (PWR-001), with strictly increasing sequences. It releases them when an output leaves evaluation and never touches user, lock, suspend, power or safety reasons, so clearing coverage or fullscreen cannot resume a manual or lock pause. Outputs are bounded (`max_outputs`, default 16) and duplicates are rejected.

## Test scenarios

Unit coverage: `cargo test -p ascii-runtime --test window_snapshot` (initial snapshot filtering, destroyed/reused handles, missing properties, stale fade and expiry, query races, permission loss versus lock, workspace rebuild without effect bursts, state-only feeds, rotated per-output clipping, stale topology, resize storms, count and rate bounds) and `cargo test -p ascii-runtime --test window_policy` (overlapping 60 percent rectangles, clipping, grid-reference fixtures, empty/unknown/state-only status, stale decay, feed loss, workspace rebuild, timed threshold sequences, unknown-policy bounds, fullscreen modes and composition with manual and lock pause).

Native scenarios: overlapping windows, maximized versus borderless fullscreen, translucent terminal, always-on-top app, desktop switch, rapid minimize/restore, drag across outputs, destroyed/reused handles, monitor rotation, stale data, and permission revocation. Pixel-perfect detection of every third-party application's shape is explicitly not promised.
