# Runtime state machine and lifecycle

## Assignment lifecycle

```text
unloaded -> validating -> preparing -> attaching -> running
                |            |            |          |
                +---------- failed <-------+          |
                                                     v
                                  paused / throttled / suspended
                                                     |
                                                     v
                                    stopping -> detached -> unloaded
```

Transitions are serialized by the controller. Heavy work occurs asynchronously and reports a generation-tagged result. A stale preparation cannot replace a newer requested wallpaper. Activation is transactional: validate, prepare a safe first frame, attach a hidden/ready surface, then switch. Keep the old assignment active until the new one can be shown.
`ascii-runtime::AssignmentController` owns the portable, serialized lifecycle. `request` validates before returning a lightweight `PreparationJob`. The caller retains only the newest job and calls `try_execute` on its chosen worker. A busy dispatch returns the job for retry after the prior completion is submitted or dropped. Cancellation and dispatch start are atomically ordered: cancellation that wins prevents the host call; once start wins, the host may be called with a token that has since been cancelled and must check it on entry. At most one preparation owns the slot, including completed output awaiting acknowledgement. A newer validated request cancels the previous worker through its core cancellation token, but cancellation alone does not release its slot: the host must release its intermediate resources before error, and the caller must consume or drop a completion before dispatching the newest job. Invalid input leaves pending valid work current.

Stale successful completions are dropped before their preparation slot is released and never call hidden attachment. Stop and hard blockers cancel without waiting for the worker; even after stop/reset, a new job stays busy until the old completion is released. Hosts must poll the supplied token and make preparation input lightweight rather than preallocating a presentation state. This protocol bounds dispatch, not caller-retained stale request payloads, GPU submission lifetime, or aggregate CPU/GPU reservations; those remain host and WPH-002 responsibilities.

The host classifies failures of both hidden attachment and switch. `NotSwitched` preserves the previous valid resource; `PreviousInvalidated` retires it and leaves no active assignment. `Indeterminate` leaves one candidate owned by the host, hides both active identity and resource from controller consumers, and blocks further Apply until the host resolves the outcome as previous, candidate, neither, or still indeterminate. A candidate is not committed merely because it was revealed. The host must serialize these operations with native lease, session, topology, shell, and device changes; native Apply orchestration remains outside this portable module.

Snapshots expose state, generation, confirmed active and unresolved candidate identities, independent fixed-size blockers, and bounded `ReasonCode` values only. They retain no paths, window titles, input history, or arbitrary host error text. An active identity is not proof of physical visibility. Blockers independently map policy pause, resource throttling, and session/display/host suspension.
Session lock, display off, and host unavailability reject new preparation before host validation, suspend any retained assignment, and leave an empty controller unloaded when canceling its first preparation. Clearing a hard blocker never revives a canceled job. The host owner must separately report authoritative lease retirement through `invalidate_active` with the active assignment generation; delayed retirement cannot invalidate a newer assignment, and clearing a blocker cannot restore an invalidated resource.

`SwitchTransition::UserRequested` permits a host's configured user wallpaper-switch behavior; immediate startup/recovery replacement and `StopKind::Security`/`Forced` are separate paths. Stop invalidates in-flight work before detach acknowledgement and releases the active resource on completion. An unresolved candidate remains host-owned through stop: the caller may acknowledge stop only after the host has stopped and released both candidate and prior resources, or has reconciled first. Reconciliation during stop preserves its token and reason. No native detach or animation is implemented here.

While `Stopping`, `request` rejects new assignments without advancing the generation or changing the stop reason/token, so the authorized detach acknowledgement remains valid.
An in-flight user stop can be superseded by a security or forced stop. Once a security or forced stop is active, later stop requests return its unchanged token instead of replacing its reason or invalidating its detach acknowledgement. An acknowledgement for the superseded user stop does not detach.
Blocker updates continue during stop and detach without changing the stop reason or token. Resetting to `Unloaded` retains the blockers and reports the strongest remaining reason, so detaching and restarting cannot bypass an environmental blocker.

The Windows desktop runner and standalone conversion CLI do not yet consume these snapshots. The WPH-002 Apply owner must drive the controller with native lifecycle facts and feed the desktop status view from the same snapshot that the CLI queries through authenticated per-session IPC (SEC-001). The CLI must report an unavailable owner explicitly rather than construct a fresh controller and report its initial state.


## Pause reasons are a set, not one boolean

Reasons include user pause, session lock, display off, fullscreen policy, low battery, battery saver, thermal policy, host unavailable, and export contention. Clearing one reason must not resume while another remains. Distinguish a paused simulation from a throttled renderer and a released graphics surface.

A `user-stop` detaches wallpaper surfaces and ends background work. A `user-pause` freezes the approved frame but retains the assignment. A `suspend` releases expensive resources according to policy. Resume may restore the playback position or realign to a clock; that choice belongs to the source settings.

## Session events

On lock or display power-off, stop visual work promptly; do not play an exit animation on a security transition. On unlock, reprobe topology and capabilities before displaying a fresh frame. On suspend/resume, reset monotonic baselines, discard stale external events, and clamp simulation catch-up. Never integrate hours of missed physics in one tick.

## Shell and device recovery

Explorer or compositor loss invalidates native handles. Device loss invalidates GPU resources. Neither means the underlying package is corrupt. Retain declarative state, rebuild only the affected host/device resources, and retry with bounded backoff. If safe attachment cannot be established, offer preview-only or an explicit static-image fallback.

## Exit behavior

A user-requested wallpaper switch can run a configured transition. Normal app exit can attempt a short graceful out-animation. Forced termination, OS shutdown, power loss, or a crash cannot guarantee one. Cleanup must not delay security or system shutdown for aesthetics.

State changes are logged as structured reason codes without window titles, input histories, or full file paths. The UI shows the current state and blocking reasons so users do not confuse policy-driven pausing with failure.
