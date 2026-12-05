# Events and coordinate spaces

## Event envelope

The `ascii-core::events::EventEnvelope` carries a source ID, receiving-process monotonic instant and epoch, per-source sequence, captured generation, capability scope, and typed payload. `EventQueue<N>` is fixed-capacity and allocation-free: it replaces only adjacent motion from the same source/generation/scope, can evict motion to admit a critical event, and returns a full/out-of-order critical event to the producer for FIFO retry. Saturating counters report coalesced/dropped/evicted motion, critical backpressure, and out-of-order arrivals; critical edges are never silently discarded.

Payload variants distinguish pointer motion, button press/release, enter, leave, window snapshot, topology replacement, power policy, source invalidation, and user Start/Pause/Resume/Stop commands. `Observation<T>` exposes `Option<T>` plus a required `MissingReason` whenever the value is absent; a missing position or window rectangle is never fabricated as `(0, 0)` or an empty geometry/list.

## Coordinate domains

| Domain | Meaning |
| --- | --- |
| Native desktop coordinates | OS-defined global or logical positions; may not exist on Wayland |
| Output-local logical units | Coordinates relative to a monitor/output before physical scaling |
| Surface pixels | Actual render-target pixels after scale/rotation |
| Scene normalized coordinates | Fitted scene positions in [0, 1], including geometric outer-edge points |
| Character coordinates | Half-open column/row cells plus optional sub-cell offsets |

`ascii-core::coordinates::OutputTransform` names each conversion between signed desktop logical, output-local logical, surface-pixel, normalized fitted-scene, and character-cell coordinates. Output scale has independent positive x/y factors, and rotation is explicit. `FittedContent` names `Letterbox`, `Crop`, or `Stretch`; crop carries its visible normalized scene rectangle. Rectangles retain half-open ownership for routing and gaps. Point transforms accept the selected output/content rectangle's exact closed outer edges, and `ScenePoint` represents the closed unit-square boundary so rotated inverses remain round-trippable. Points beyond those bounds are rejected, never clamped; the exclusive right/bottom scene edge has no character cell. Each transform checks the caller's current `Generation`.

The deterministic regression assertion for desktop-position round trips is an absolute tolerance of `1e-9` desktop-logical units; character-cell/sub-cell round trips use `1e-12` normalized-scene units. These are numeric contract tolerances, not claims about native cursor precision.

## Multi-display policies

`TopologySnapshot<N>` routes per-display positions only to an intersecting output; a span can preserve desktop gaps or explicitly collapse horizontal/vertical gaps for aligned rows/columns, while points in uncovered gaps remain unrouted. Mirror mode routes to every matching output under one caller-selected clock-group ID, but each output keeps its own transform and local cursor coordinates. A topology event is enveloped in its previous generation, then the freshness gate advances to the event's new generation; cached transforms reject that new generation rather than observing partial geometry. Monitor enumeration, topology matching, and native routing are deliberately outside Core.

## Time and ordering

`ClockDomainMapping` translates one source clock epoch to the receiver's monotonic epoch with checked rational scaling and origin adjustment. A source restart/discontinuity requires `ClockEpochTracker` to advance; old-epoch events reject. `EventQueue<N>` accepts nondecreasing mapped timestamps, and `FixedStepScheduler` assigns nondecreasing time buckets while preserving queue order within a step. `EventFreshnessGate` rejects stale generations and clicks older than the latest Resume boundary or the configured click-age budget.

`WindowForceFreshness` updates only from a known geometry observation, holds full force through its freshness budget, then linearly fades to zero over the configured fade duration. Missing or cross-epoch observations do not refresh the last-good timestamp.

## Implemented portable boundary and verification

Because the exact WPH-001 #370 base has no `ascii-runtime` crate (COR-005 #311 remains separate), the event and coordinate contracts live in the existing `ascii-core` crate: `crates/ascii-core/src/events.rs` and `crates/ascii-core/src/coordinates.rs`. No new runtime package or workspace member is introduced. Deterministic synthetic coverage is in `crates/ascii-core/tests/event_coordinates.rs`; run `cargo test -p ascii-core --test event_coordinates` on Windows x64. This test command is pending verification.

INT-001's Windows-only consumer lives in `crates/ascii-platform/src/pointer.rs`. It immediately converts observer physical desktop points through the current `TopologySnapshot<MAX_WINDOWS_HOST_DISPLAYS>::output_transform` and `OutputTransform::desktop_to_scene`, then retains only normalized Q0.16 scene positions, a `MonitorId` from the Windows host topology, confidence, and bounded typed transitions. The WND-003 observer's display ID is deliberately ignored because it belongs to another adapter instance. `WindowsObserver::now_ms()` supplies barriers on consent, pause, lock, and topology transitions; samples older than the barrier or tied to a stale generation are rejected. Movement is latest-only, transitions are bounded to 32 FIFO entries, and overflow/unavailability clears state. Relative Raw Input never enters the coordinate mapper. No raw coordinate logging or global adapter is added for Linux/macOS.

The GUI scene snapshot path passes approved normalized pointer positions to the existing `ParticleFieldGenerator`; its fixed-step runtime, not the observer, determines physics update rate. Deterministic interaction tests cover latest-sample coalescing, output changes, stale/unknown input, consent-off preview, ordered/missed button transitions, overflow, teleport reset, and feed withdrawal. They are added but not yet executed. No live-desktop evidence or Windows support tier is claimed.

Native event installation, observer hook lifecycle, desktop topology discovery, GUI consent presentation, and visual reaction remain Windows-specific and unverified on a live desktop. The shared coordinate and reducer contracts are portable for deterministic tests only; no Linux/macOS input adapter or native support claim is part of INT-001.
