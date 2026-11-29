# Windows wallpaper and interaction adapter

## Native placement

The supported Windows wallpaper-management interface manages image/slideshow settings; it is not a documented API for a custom continuously rendered GPU wallpaper. [S01](../research/source-register.md#s01) The practical live approach is a native window attached into the Explorer desktop hierarchy, commonly involving Progman/WorkerW/DefView. This is an explicitly shell-sensitive integration, not a stable public wallpaper contract. [S03](../research/source-register.md#s03) [S50](../research/source-register.md#s50)

Implement a small adapter that discovers current desktop windows, validates their relationships, and chooses a tested attach strategy. Never assume a hard-coded parent, one WorkerW layout, one magic-message sequence, or a numeric window handle remains valid after Explorer restarts. Use bounded discovery timeouts. Keep all unsafe Win32 calls inside reviewed modules.

Before attach, establish the intended DPI-awareness context, styles, non-activation behavior, and ownership. `SetParent` alone does not fix incompatible styles or DPI-awareness modes. [S02](../research/source-register.md#s02) Do not inject code into Explorer, patch its memory, subclass foreign processes, or require administrator privileges.

## Surface lifecycle

`ascii-platform` now contains an experimental `WindowsHost` library adapter; it is not wired to an application/runtime owner. `WindowsHost::new` requires the caller's UI thread, confirms the input desktop is `Default`, validates the initial frame, creates a hidden disabled controller HWND, and requests a WGPU device compatible with a temporary surface for that HWND. No wallpaper surface is created until `attach`.

`displays` performs a complete bounded `EnumDisplayMonitors` pass under per-monitor DPI awareness. The fixed-capacity public snapshot reports physical-pixel geometry and opaque local monitor identities, not HWNDs or OS device names. Topology is re-enumerated periodically and on display-change messages; message dimensions alone are never treated as a topology.

`attach` accepts only a bounded, unambiguous Explorer hierarchy containing `SHELLDLL_DefView` with a direct `Progman`/`WorkerW` parent in the same shell process and a per-monitor-aware DPI context. Unsupported or ambiguous hierarchies, inaccessible shell state, and incompatible DPI contexts fail closed. The adapter creates a disabled, nonactivating, non-topmost owned window hidden at the output bounds, creates a Win32 WGPU surface, configures an sRGB/FIFO/opaque target, and presents the initial valid frame while hidden. It then changes only that owned HWND to a disabled child, attaches it to the verified shell parent, and checks exact parent/process/class, bottom sibling order, output geometry, styles, and visibility. It revalidates shell hierarchy and the `Default` input desktop, checks that foreground ownership did not change, then reveals with `SW_SHOWNOACTIVATE`. These checks establish structural Win32 state only; they do not prove that the surface is visibly below icons or preserves desktop interaction.

`present` requires the exact active `SurfaceLease` and rechecks visible placement before rendering. Surface loss, outdated surfaces, and suboptimal presentation retire the affected lease before bounded recreation. The host polls WTS/session messages and checks the input desktop; lock, disconnect, or a non-`Default` desktop hides owned surfaces and stops presentation. Unlock triggers a full topology and shell revalidation, a hidden current-frame presentation, and only then a nonactivating reveal. Topology changes retire and rebuild affected outputs. Shell recovery backs off from 100 ms to 1.6 s, stops after five failed attempts, and requires an explicit `retry_recovery` call to reset the circuit. `Drop` releases each WGPU surface before destroying only its token-verified owned HWND; Explorer-owned windows are never destroyed.

The adapter currently reports `session.lock-state` and a low-confidence `wallpaper.surface` capability; the latter means that the adapter's structural checks succeeded, not that user-visible wallpaper placement is accepted. It does not implement pointer, window-geometry, power-state, or static-wallpaper feeds/fallbacks. The host has no application/runtime lifecycle owner, so this library implementation does not close COR-005 or provide a usable product-level Stop/controller path.

## Native acceptance status

Native/manual acceptance is **NOT RUN**. No evidence is available for visible below-icon placement, the 20-cycle requirement, icon clicks/selection/context menus, focus preservation, Win+D/Show Desktop/Task View, Explorer restart recovery, mixed-DPI hotplug, lock/disconnect behavior on a named Windows/GPU tuple, or stopping from an application controller. The implementation remains experimental; no Windows support tier or production placement claim is promoted. Do not run these gates on an unattended or unrelated user desktop.

## Passive pointer and window observation

`ascii_platform::WindowsObserver` is a Windows-only observer, separate from wallpaper-surface ownership. `WindowsObserverConsent::default()` is disabled and starts no worker or hooks. The application must obtain explicit user consent before granting pointer/button or window-metadata observation; desktop-click classification additionally requires both grants. `revoke()` synchronously stops this observer, unregisters only its own raw-input registration, unhooks, and clears retained observations. It does not stop or own wallpaper rendering.

When consented, mouse buttons use `RIDEV_INPUTSINK` only. Registration is refused if the process already has a mouse Raw Input registration; `RIDEV_NOLEGACY`, capture, suppression, and input replay are never used. Raw Input supplies button transitions; global screen coordinates are sampled separately with `GetCursorPos` in the native window procedure and associated with the monitor under that point. The procedure copies fixed-size button fields and enqueues them; WinEvent callbacks only enqueue bounded events; enumeration callbacks only copy bounded native handles/rectangles. `HostAdapter` publishes only the existing pointer-position, pointer-button, window-rectangle, and window-state feeds. No output-scale or session-lock feed is published. The queues and snapshots are fixed-capacity (128 native events, 32 host events, 32 click observations, 10 windows, and 8 outputs). Overflow is reported through reconciliation or an explicit click-batch overflow flag; consumers must discard hit-sensitive history on click overflow.
Button state remains unknown until a raw-input event or overflow prompts a safe `GetAsyncKeyState` sample on the default input desktop; motion without a known baseline is never published as an all-released state.

An out-of-context WinEvent hook set and initial `EnumWindows` snapshot maintain metadata. If the complete hook set is unavailable, the window feeds are unavailable and no initial snapshot is exposed. Own-process windows are excluded; shell-process windows are excluded only when Windows reports their process identity. Hidden, minimized, and reliably DWM-cloaked windows are retained as state-only entries. If the cloak query fails, geometry is retained with `WindowState::Other`; windows are not discarded based on an unavailable virtual-desktop query. No title or process name is collected or logged.
Object-create events establish a new window identity, owner changes rotate it, and queue-overflow resynchronization invalidates retained identities before rebuilding the snapshot. A destroy notification refreshes a currently valid HWND instead of removing its replacement.

Bounds prefer DWM extended-frame coordinates. `GetWindowRect` is used only when the worker can verify its per-monitor-v2 thread DPI context; otherwise missing bounds remain missing. The Windows-local `windows_snapshot()` retains each rectangle's source (`DwmExtendedFrame` or `GetWindowRectPerMonitorV2`), while `HostAdapter` publishes only the existing handle-free pointer/button/rectangle/state feeds. This adapter does not publish output-scale values or promote its extra observations into shared capability/feed fields. Fullscreen candidates are Windows-local and per-output: at least 98% overlap is required and confidence is medium, not an infallible game/fullscreen detector. Output association is left unknown on a tie.

## Desktop-only click observations

Click classification is a Windows-local passive observation, not a shared capability claim or an instruction to deliver input. A positive empty-wallpaper result requires a shell-process `Progman`/`WorkerW` target or a verified same-process desktop-list hit test that finds no item. Pointer-bearing list-view messages are never sent to foreign processes; a foreign-process Explorer icon list therefore classifies as unknown. Icon hits, menus, taskbar surfaces, and non-shell windows are occupied. Failed, timed-out, stale, or ambiguous hit tests are unknown; unknown and occupied results must suppress wallpaper reactions. The click queue never captures, changes, or replays input, so the normal icon/menu/application click path remains owned by Windows. Consumers should use `drain_desktop_clicks()` and discard the batch's hit-sensitive history if `overflowed` is set.

## Lock and secure-desktop boundaries

The observer registers for current-session WTS notifications and independently checks the input desktop every 250 ms. A reported lock, disconnect/logoff, non-default input desktop, or inability to verify the default desktop stops the observer and clears pointer, window, output, and click observations. Lock notifications are used only to revoke/clear observations; this adapter does not publish a shared session-lock feed or resume itself after a boundary. It does not observe UAC/login desktops and does not control or stop wallpaper rendering. An application may create a new observer only after its own consent policy permits it.

## Acceptance evidence

Windows x64 formatting, focused observer tests, and strict Clippy passed on this branch after the lifetime/state fixes. The focused observer run passed 10 tests.

```text
cargo +1.100.0 fmt --all -- --check
cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p ascii-platform observer::windows::tests
cargo +1.100.0 clippy --locked --target x86_64-pc-windows-msvc -p ascii-platform --all-targets -- -D warnings
```

Native acceptance remains unverified: original icon/menu/application click delivery, 1000-Hz/event-storm behavior, mixed-DPI calibration and monitor movement, lock/secure-desktop transitions, Explorer restart, and revocation while wallpaper rendering continues. Do not treat automated package tests as evidence these native/manual gates passed.
