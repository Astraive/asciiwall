# Power, lock, session, and shutdown policy

## Priority model

Maintain a set of active pause reasons rather than one mutable pause flag. User pause, lock, suspend, display sleep, policy, fullscreen, battery, and error can overlap. Clearing fullscreen must not resume a manually paused wallpaper.

Priority order: safety/invalid host, lock or suspend, user pause, explicit application rule, power policy, visibility optimization, normal playback. Policy may choose static instead of fully stopping. Explain the effective reason in the tray and diagnostics.

`ascii_runtime::power::PauseArbiter` (PWR-001) implements this model as a portable, I/O-free reason set. Each reason (host fault/error, invalid host, lock, suspend, display sleep, user pause, application rule, power saver, battery, thermal, fullscreen, coverage) is an independent `(reason, scope)` key with its own producer sequence: stale or duplicated notifications are ignored, and acquiring or releasing one key never touches another reason or another output. Lock, suspend, and power facts are global only; fullscreen and coverage are per-output only; the "pause all outputs when an app rule matches" option is the separate global `ApplicationRule` reason. `PauseArbiter::decision(output)` returns the effective mode (the most restrictive mode any active reason requests, so a lower-priority reason can never resume a higher one), the highest-priority reason with its tier, origin, scope, and sanitized `ReasonCode`, the reason that set the mode, every contributing reason, and the requested power response (`Throttle`, `Static`, or `Pause`) so tray and diagnostics can show requested versus effective behavior. Safety and lifecycle reasons bypass cosmetic transitions and direct observers to stop and clear. `statuses()` yields the global decision plus one per tracked output, and `sync_controller` projects the reasons onto an `AssignmentController`'s blockers, inserting before removing so it never passes through a less restrictive state. Status values are `Copy` enum codes and opaque monitor IDs; they carry no window titles, process names, or other private window content. `ascii_runtime::session::SessionLifecycle` translates lock, unlock, suspend, resume, display-off, and display-on notifications and keeps the suspend reason after wake until the host reports a completed reprobe.

Evidence (Windows 11 x64, Rust 1.100): `cargo test -p ascii-runtime --test pause_policy` (`arbitration::*`: every ordered reason pair in six add/remove interleavings under three power-response sets, every lock+user+fullscreen+battery subset released in every order, stale/duplicate signals, output independence, static power policy, and a two-output integration with simultaneous host fault, application rule, battery, and coverage driving real assignment controllers). Fixtures are inline synthetic monitor IDs. Committed (LF) SHA-256: `power.rs` `e27cdceb96bff39ab8e13252c6bd650035bf00beef39c806aa823841341b03bf`, `session.rs` `68ab32bc5c3645ce987d4994603b8a9efc87fa4a264f1ed7abc527ef09d4350f`, `tests/pause_policy.rs` `e8287ec098d350ffe74ba94760448cdb9f47a5a0e2a18a12c286e4e2791113fb`. Known limitations: no native session, power, or display subscriptions are wired (PWR-002 owns the Windows host), the tray surface that renders these decisions is not built, and the assignment controller has no distinct static state (a static power response is reported by the decision but freezes the controller like a pause). macOS and Linux are deferred by user decision.

## Suspend and resume

On suspend: stop new decode requests, cancel nonessential jobs, persist bounded state, release fragile surfaces where required, and stop observer feeds. Do not block OS sleep to finish a transition or render. Windows exposes power notifications for this lifecycle. [S59](../research/source-register.md#s59)

On resume: refresh topology and capabilities; verify handles; rebase clocks; seek/restart media according to the selected resume policy; reset stale temporal history. Clamp simulation delta and never integrate hours of missed frames.

Lock screen is out of scope for v1. Wallpaper is for the logged-in desktop, not login/UAC/secure desktops. No capture or input data should cross the lock boundary. Session switching keeps assignments per user and avoids shared writable IPC endpoints.

## Battery and thermal behavior

Default battery profile reduces FPS and grid density, with an option to use a static snapshot. Low-battery threshold and hysteresis prevent rapid on/off oscillation. A missing battery or thermal sensor is unknown, not a zero reading. Do not require privileged sensors.

A hidden static image needs no continuous conversion/render loop. An animated source paused by policy should release or idle its decoder rather than silently decode and discard indefinitely. Depending on source/resume mode, retaining a bounded last frame is acceptable.

## Shutdown and exit animations

A user-requested stop may play a bounded exit animation while the host is healthy. OS shutdown, forced termination, crash, or permission loss takes the immediate safety path. Never delay logout for cosmetic effects. State this limitation in UI descriptions.

Restoring prior static wallpaper is conditional on ownership and consent. If AsciiWall never changed the OS wallpaper setting, destroying its surface should reveal the existing background without rewriting configuration.

## Autostart

Opt-in per-user startup only. Start after the desktop is ready, retry attach with a bounded backoff, and expose a safe-mode launch that loads no last wallpaper. Linux uses the desktop's user startup mechanism rather than a root service. [S47](../research/source-register.md#s47)

Detect repeated startup failures and suppress automatic loading until the user repairs or chooses another wallpaper. Never trap a user in a crash loop at login. Installation, removal, and autostart disabling must be testable independently of the current scene.
