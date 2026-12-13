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

Stale successful completions are dropped before their preparation slot is released and never call hidden attachment. Stop and hard blockers cancel without waiting for the worker; even after stop/reset, a new job stays busy until the old completion is released. Hosts must poll the supplied token and make preparation input lightweight rather than preallocating a presentation state. This protocol bounds dispatch, not caller-retained stale request payloads, GPU submission lifetime, or aggregate CPU/GPU reservations; GPU submission lifetime remains a host responsibility; aggregate presentation bytes are admitted by `ApplyTransaction`.

The host classifies failures of both hidden attachment and switch. `NotSwitched` preserves the previous valid resource; `PreviousInvalidated` retires it and leaves no active assignment. `Indeterminate` leaves one candidate owned by the host, hides both active identity and resource from controller consumers, and blocks further Apply until the host resolves the outcome as previous, candidate, neither, or still indeterminate. A candidate is not committed merely because it was revealed. The host must serialize these operations with native lease, session, topology, shell, and device changes; native Apply orchestration remains outside this portable module.

Snapshots expose state, generation, confirmed active and unresolved candidate identities, independent fixed-size blockers, and bounded `ReasonCode` values only. They retain no paths, window titles, input history, or arbitrary host error text. An active identity is not proof of physical visibility. Blockers independently map policy pause, resource throttling, and session/display/host suspension.
Session lock, display off, and host unavailability reject new preparation before host validation, suspend any retained assignment, and leave an empty controller unloaded when canceling its first preparation. Clearing a hard blocker never revives a canceled job. The host owner must separately report authoritative lease retirement through `invalidate_active` with the active assignment generation; delayed retirement cannot invalidate a newer assignment, and clearing a blocker cannot restore an invalidated resource.

`SwitchTransition::UserRequested` permits a host's configured user wallpaper-switch behavior; immediate startup/recovery replacement and `StopKind::Security`/`Forced` are separate paths. Stop invalidates in-flight work before detach acknowledgement and releases the active resource on completion. An unresolved candidate remains host-owned through stop: the caller may acknowledge stop only after the host has stopped and released both candidate and prior resources, or has reconciled first. Reconciliation during stop preserves its token and reason. No native detach or animation is implemented here.

While `Stopping`, `request` rejects new assignments without advancing the generation or changing the stop reason/token, so the authorized detach acknowledgement remains valid.
An in-flight user stop can be superseded by a security or forced stop. Once a security or forced stop is active, later stop requests return its unchanged token instead of replacing its reason or invalidating its detach acknowledgement. An acknowledgement for the superseded user stop does not detach.
Blocker updates continue during stop and detach without changing the stop reason or token. Resetting to `Unloaded` retains the blockers and reports the strongest remaining reason, so detaching and restarting cannot bypass an environmental blocker.

The Windows desktop runner and standalone conversion CLI do not yet consume these snapshots. The WPH-002 Apply owner must drive the controller with native lifecycle facts and feed the desktop status view from the same snapshot that the CLI queries through authenticated per-session IPC (SEC-001). The CLI must report an unavailable owner explicitly rather than construct a fresh controller and report its initial state.

During preparation, a session-lock, display-off, or unavailable-host blocker invalidates the pending generation and suspends the previous committed assignment; its stale completion cannot replace that assignment. A precommit failure still retains the previous active resource, and a later hard blocker suspends it as well. New requests are rejected while any hard blocker remains. Clearing all hard blockers restores the previous assignment to the state derived from remaining blockers.


### Transactional Apply and saved revisions (WPH-002)

`ascii-runtime::ApplyTransaction` wraps the controller with the saved-assignment revision. `apply(candidate, expected_revision, host)` checks the revision first and returns `ApplyError::Conflict { current_revision }` with no side effects: the host does not validate, no generation is consumed, and in-flight work for the current revision continues, so a stale UI cannot overwrite a newer CLI revision. Admission then charges the candidate's declared `prepared_bytes` together with the retained active presentation against `ApplyBudget::aggregate_bytes`, so at most two presentation states are live; when the cosmetic `overlap_bytes` do not fit, the job falls back to an immediate cut (`OverlapMode::Cut`). Each `ApplyJob` carries its generation and `SettingsFingerprint`; a newer Apply, `cancel`, `settings_changed`, a hard blocker, or a stop retires it, and its late completion is `Discarded` after releasing its resources.

`complete` attaches the candidate hidden, then stages the next `CommittedAssignment` with an `AssignmentJournal` before the native switch. The journal publishes the record only after the switch succeeds and aborts it on any failure, so decoder (`DecoderFailed`), font (`FontUnavailable`), GPU (`GpuPreparationFailed`), staging (`PersistenceFailed`), attachment, switch and cancellation failures leave both the old wallpaper and the saved revision active. An indeterminate switch keeps the record staged until `reconcile` confirms the candidate (publish) or the previous/neither outcome (abort). `resume_from` continues revisions from the last published record after restart. `lock` and `begin_stop` take the FX-013 safety path: lock, forced and security stops, and any stop of an unhealthy host release transition scenes immediately; only a healthy user stop may animate its exit. Hosts must still validate display and `SurfaceLease` generations inside `switch`. Coverage: `cargo test -p ascii-runtime --test assignment_transaction`.

## Pause reasons are a set, not one boolean

Reasons include user pause, session lock, display off, fullscreen policy, low battery, battery saver, thermal policy, host unavailable, and export contention. `AssignmentController` stores them as independent `Blockers`; clearing one cause never clears another. COR-004's pure `ascii_runtime::pause` policy maps lifecycle snapshots to explicit simulation, rendering, surface, and stop actions without introducing another lifecycle controller.

`PauseAction::FreezeSimulation` retains the assignment and freezes the approved frame. `PauseAction::ThrottleRender` reduces rendering without describing the simulation as paused. `PauseAction::Suspend` keeps resource release and surface release as explicit consumer policy. `PauseAction::Stop` reflects the controller's stop path: the host must detach, end background work, and acknowledge stop; `AssignmentController::begin_stop` remains the single owner that invalidates pending work.

The portable policy marks lock, display-off, and unavailable-host suspension as transition-bypassing. It performs no native calls. A host consumer must reprobe fresh topology and capabilities after unlock/resume, then call `ResumeClock::resume_after_reprobe`; this resets the monotonic baseline, records the event watermark for discarding queued stale events, and bounds each simulation delta. The source policy selects restoring playback position or realigning to a clock. PWR-001 owns native signal subscriptions and effective platform policy.

## Session events

On lock or display power-off, stop visual work promptly; do not play an exit animation on a security transition. On unlock, reprobe topology and capabilities before displaying a fresh frame. On suspend/resume, reset monotonic baselines, discard stale external events, and clamp simulation catch-up. Never integrate hours of missed physics in one tick.


## Shell and device recovery

Explorer or compositor loss invalidates native handles. Device loss invalidates GPU resources. Neither means the underlying package is corrupt. Retain declarative state, rebuild only the affected host/device resources, and retry with bounded backoff. If safe attachment cannot be established, offer preview-only or an explicit static-image fallback.

## Exit behavior

A user-requested wallpaper switch can run a configured transition. Normal app exit can attempt a short graceful out-animation. Forced termination, OS shutdown, power loss, or a crash cannot guarantee one. Cleanup must not delay security or system shutdown for aesthetics.

State changes are logged as structured reason codes without window titles, input histories, or full file paths. The UI shows the current state and blocking reasons so users do not confuse policy-driven pausing with failure.
