# Windows wallpaper and interaction adapter

## Native placement

The supported Windows wallpaper-management interface manages image/slideshow settings; it is not a documented API for a custom continuously rendered GPU wallpaper. [S01](../research/source-register.md#s01) The practical live approach is a native window attached into the Explorer desktop hierarchy, commonly involving Progman/WorkerW/DefView. This is an explicitly shell-sensitive integration, not a stable public wallpaper contract. [S03](../research/source-register.md#s03) [S50](../research/source-register.md#s50)

Implement a small adapter that discovers current desktop windows, validates their relationships, and chooses a tested attach strategy. Never assume a hard-coded parent, one WorkerW layout, one magic-message sequence, or a numeric window handle remains valid after Explorer restarts. Use bounded discovery timeouts. Keep all unsafe Win32 calls inside reviewed modules.

Before attach, establish the intended DPI-awareness context, styles, non-activation behavior, and ownership. `SetParent` alone does not fix incompatible styles or DPI-awareness modes. [S02](../research/source-register.md#s02) Do not inject code into Explorer, patch its memory, subclass foreign processes, or require administrator privileges.

## Surface lifecycle

Create hidden; configure size and rendering; present a valid first frame; attach; verify placement and non-focusability; then reveal. Failed verification detaches and shows an explanation in the controller. A window must never temporarily appear above normal applications during recovery.

Observe display changes and re-enumerate outputs. The dimensions in a display-change message are not a full multi-monitor topology description. [S58](../research/source-register.md#s58) Explorer termination invalidates shell references; discard them and rediscover. Use a bounded exponential backoff, with a circuit breaker after repeated failures.

Validate Win+D, Show Desktop, Task View, virtual-desktop changes, desktop icon toggling, auto-hide taskbars, custom scale, desktop refresh, shell restarts, and remote-session transitions. Keep a lightweight controller window/message pump alive even when the settings UI is closed.

## Pointer and window feeds

`ascii_platform::WindowsObserver` is Windows-only and separate from wallpaper-surface ownership. Consent is disabled by default; the application must explicitly grant pointer/button or window-metadata observation. Desktop-click classification requires both grants. Revocation synchronously stops this observer, unregisters only its own raw-input registration, removes its hooks, and clears retained observations; it does not stop wallpaper rendering.

Mouse buttons use passive `RIDEV_INPUTSINK` registration only. Existing process mouse Raw Input registration prevents a second registration; capture, `RIDEV_NOLEGACY`, suppression, and input replay are never used. Raw Input supplies button transitions. The independently sampled physical cursor position uses `GetPhysicalCursorPos` on the bounded worker and is associated with a known output; unavailable coordinates remain unavailable. Native window procedures and WinEvent callbacks enqueue bounded data only. An initial window snapshot and subsequent out-of-context WinEvent updates use a functioning message loop.

Window metadata excludes own-process windows and shell windows only when their process identity is known. Hidden, minimized, and reliably cloaked windows retain state-only observations; uncertain cloak or virtual-desktop status does not fabricate exclusion. Bounds prefer DWM extended-frame coordinates; `GetWindowRect` is used only when per-monitor-v2 thread DPI context is verified. Each local snapshot labels its bounds source. Window identities rotate on reuse and overflow invalidates stale identities before resynchronization. Fullscreen candidates are per-output overlap heuristics, not universal game detection.

## Desktop-only clicks

Desktop-click classification is a Windows-local passive observation, not an instruction to deliver input. Only a verified empty-wallpaper hit is positive; occupied, stale, failed, timed-out, or ambiguous hit tests suppress reaction. No click is captured, changed, or replayed. Pointer-bearing list-view messages are not sent to foreign processes, so an Explorer icon-list hit that cannot be checked safely remains unknown.

## Session and recovery constraints

The observer requires successful current-session notification registration and an active WTS session before installing observation hooks or sampling. It periodically rechecks connectivity and the input desktop, and responds to current-session lock/disconnect notifications. A registration failure, disconnected or unverifiable session, detected lock, disconnect/logoff, non-default desktop, or inability to verify the default desktop stops observation and clears retained observations. Consented feeds report `Unavailable` with reason `SessionUnavailable`; ungranted feeds remain permission-required. A received protected-session notification takes priority over queued native events, gates further callback collection, and makes public reads withdraw retained observations before worker teardown. Polling and notification delivery are not proof that every transition is detected before observation; native lock and secure-desktop validation remain required. The observer does not publish a shared session-lock feed, resume itself, or control wallpaper rendering. An application may create a new observer only after its consent policy permits it.

Automated Windows observer tests do not establish native acceptance. Original icon/menu/application input delivery, high-rate input/event storms, mixed-DPI calibration, lock/secure-desktop transitions, Explorer restart, and revocation while wallpaper rendering continues remain native validation blockers; issue #172 remains open pending these gates, and no native support claim is made here.

## Acceptance gate

A Windows release must survive 20 attach/detach cycles, Explorer restart, mixed-DPI monitor movement, lock/unlock, and rapid Apply changes without losing icon interaction, taking focus, leaking windows, or leaving a topmost surface. These are proposed tests, not results already measured.
