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

`ascii-runtime` owns the portable, serialized assignment lifecycle. `AssignmentController` validates each request before returning a `PreparationJob`; callers run that job on their chosen worker and return its `PreparationCompletion` to the controller. Every job carries the request generation. A newer request or stop invalidates older completions, and successful stale results are dropped so their owned preparation resources are released.

Activation is transactional: validate, prepare a safe first frame, attach a hidden/ready surface, then switch. The previous active resource and identity remain owned until the host's atomic `switch` succeeds. Validation, preparation, attachment, and switch failures preserve that old assignment. The `AssignmentHost::switch` contract requires implementations to leave the previous assignment visible if they return an error; this portable contract does not implement native Apply orchestration.

The snapshot API exposes state, generation, active assignment identity, a fixed-size set of independent blockers, and a bounded `ReasonCode`. Reason codes contain no paths, window titles, input histories, or arbitrary host error strings. Blockers are independently cleared; session lock, display-off, and host loss suspend, resource/power pressure throttles, and user/fullscreen policy pauses. A remaining blocker prevents a return to `running`.

`StopKind::User`, `Security`, and `Forced` distinguish user stop from security/forced shutdown. Stop invalidates outstanding work before detach acknowledgement; completion releases the owned active resource. No animation or native detach behavior is implemented by the portable lifecycle.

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
