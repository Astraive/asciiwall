# Events and coordinate spaces

## Event envelope

`ascii-core::events::EventEnvelope` carries source ID, receiving-process monotonic time and epoch, sequence, generation, capability scope, and typed payload. The fixed-capacity `EventQueue<N>` coalesces adjacent motion from the same source, generation, and scope. It can evict motion for critical events and returns critical events it cannot admit for FIFO retry. Counters report coalescing, eviction, overflow, and out-of-order arrival.

Payloads distinguish pointer motion, button edges, enter/leave, window state, topology, power, source invalidation and user commands. `Observation<T>` distinguishes missing data with a `MissingReason`; it does not fabricate geometry or coordinates.

## Coordinate domains

| Domain | Meaning |
| --- | --- |
| Native desktop coordinates | OS-defined global or logical positions; may not exist on Wayland |
| Output-local logical units | Coordinates relative to a monitor/output before physical scaling |
| Surface pixels | Actual render-target pixels after scale/rotation |
| Scene normalized coordinates | Fitted scene positions in the closed unit square |
| Character coordinates | Half-open column/row cells with sub-cell offsets |

`ascii-core::coordinates::OutputTransform` requires the current topology generation. It handles signed origins, explicit rotation, positive independent axis scales, crop, letterbox, and stretch. The numeric round-trip tolerances are `1e-9` desktop-logical units and `1e-12` normalized-scene units; these are not claims about OS accuracy. [S05](../research/source-register.md#s05) [S07](../research/source-register.md#s07) [S15](../research/source-register.md#s15)

The transform rejects points outside fitted content instead of clamping. Point transforms accept the exact outer edges for rotated round trips, but the exclusive right and bottom edges have no character cell. Relative mouse motion is not an absolute desktop position.

## Multi-display policies

`TopologySnapshot<N>` routes per-display events only to matching outputs. Span routing preserves physical gaps or explicitly collapses aligned rows/columns; uncovered gaps remain unrouted. Mirror mode shares a clock group but retains each output's own transform and local cursor. Replacing a topology generation invalidates all older transforms.

## Time and ordering

`ClockDomainMapping` maps a source epoch to the receiver's monotonic clock with checked rational scaling. `ClockEpochTracker` rejects obsolete epochs. `FixedStepScheduler` preserves ordering within each simulation bucket; `EventFreshnessGate` rejects stale generations and clicks from before Resume or beyond the configured age budget.

`WindowForceFreshness` refreshes only from known geometry, then fades forces to zero after a freshness budget. Missing or cross-epoch observations do not extend that budget.

## Pointer normalization and scene reactions

`ascii_platform::normalize_pointer(event: HostPointerEvent, transform: &OutputTransform) -> Option<PointerEvent>` maps one host sample through one output transform. It returns `None` instead of a guessed location when the sample's topology generation differs from the transform's, when the sample names another output, when motion or output entry has only relative raw motion (`HostPointerPosition::RelativeOnly`) or an unknown position, or when the position falls outside the output's content. Button and leave events keep `position: None` when no absolute position maps. `PointerInteraction` coalesces motion to the latest sample per simulation step and keeps at most `MAX_POINTER_TRANSITIONS` ordered button transitions.

`ascii_scene::PointerReactions` consumes one drained step per fixed simulation step, so a 1000 Hz feed never raises the simulation rate. Velocity is integrated over the fixed step and clamped; a stall, teleport, output change, feed resumption or explicit reset (pause, lock, reattach, feed withdrawal) clears the fixed-size trail so no interpolation spans the gap. A repeated press of a held button recovers the missed release. Effects come from a token bucket refilled by simulation time, so click storms create a bounded number of effects. Synthetic editor-local preview input works without global observation and is labeled `preview_only`. Coverage: `cargo test -p ascii-scene --test pointer_reactions` and `cargo test -p ascii-platform --test pointer_normalization`.

## Implementation boundary

These are portable Core contracts, tested by the synthetic fixture `crates/ascii-core/tests/event_coordinates.rs` (SHA-256 `c0179469b46a09c16029179aad99a445064cb2c48245841961d67d96dd004e59`). Monitor discovery, native event routing, and OS clock calibration remain adapter work. No native desktop behavior is inferred from these tests.
