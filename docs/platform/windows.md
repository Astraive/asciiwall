# Windows wallpaper and interaction adapter

## Native placement

The supported Windows wallpaper-management interface manages image/slideshow settings; it is not a documented API for a custom continuously rendered GPU wallpaper. [S01](../research/source-register.md#s01) The practical live approach is a native window attached into the Explorer desktop hierarchy, commonly involving Progman/WorkerW/DefView. This is an explicitly shell-sensitive integration, not a stable public wallpaper contract. [S03](../research/source-register.md#s03) [S50](../research/source-register.md#s50)

Implement a small adapter that discovers current desktop windows, validates their relationships, and chooses a tested attach strategy. Never assume a hard-coded parent, one WorkerW layout, one magic-message sequence, or a numeric window handle remains valid after Explorer restarts. Use bounded discovery timeouts. Keep all unsafe Win32 calls inside reviewed modules.

Before attach, establish the intended DPI-awareness context, styles, non-activation behavior, and ownership. `SetParent` alone does not fix incompatible styles or DPI-awareness modes. [S02](../research/source-register.md#s02) Do not inject code into Explorer, patch its memory, subclass foreign processes, or require administrator privileges.

## Surface lifecycle

The `ascii-platform` crate exposes `WindowsHost` as an experimental library adapter, not an application or a supported Windows wallpaper route. The caller keeps the host on its owner thread, pumps it with `HostAdapter::poll`, and uses `displays`, `attach`, `present`, and `detach`. Attach takes a current `DisplayInfo`, and present/detach require the exact active `SurfaceLease`. A retired lease cannot be reused; a replacement arrives through `SurfaceAttached` or reconciliation. Dropping the host stops recovery and releases its owned windows.

Attach first checks the unchanged read-only [WND-001 probe](../../tests/platform/host-probe.md). The host independently requires an unambiguous raised Explorer hierarchy: shell-owned Progman with `WS_EX_NOREDIRECTIONBITMAP`, a layered DefView, and a unique shell-owned WorkerW below the owned wallpaper window band. Attach or recovery may request a missing WorkerW slot once per discovery via the undocumented message `0x052c` with a 250 ms timeout, then rescan. It does not send the message during read-only checks or when the hierarchy is ambiguous. A missing or invalid slot fails closed.

The host creates a hidden, disabled, nonactivating popup, converts it to a layered Progman child, and presents a valid first frame while hidden. It positions the surface below DefView and above WorkerW and verifies ownership, geometry, DPI context, Z-order, and nonactivation before revealing it. Reveal requires a fresh `Presented` frame before the lease is published. Failure destroys only the attempt's owned resources; the host has no topmost fallback.

If Explorer's process handle signals exit during the initial probe, discovery, or attachment, the host invalidates the shell, retires existing leases, and schedules bounded recovery for already desired outputs when the session permits it. This normally returns `ShellUnavailable`; a secure-desktop or cancellation error still blocks the attempt. The failed attempt adds no desired output and publishes no lease. A hierarchy change or failed placement check without confirmed process exit retains its own error.

The host re-enumerates the full physical-pixel topology instead of trusting display-change message dimensions. [S58](../research/source-register.md#s58) It discards stale shell references, retries with capped exponential backoff, and opens the recovery circuit after five failed attempts. Canonical [WPH-001 health](../architecture/capabilities-and-fallbacks.md#implemented-contract-boundary-wph-001) retires active leases on non-presentable transitions. Recovery creates new leases; an application can explicitly retry or stop by dropping the host. This adapter does not mutate or restore static wallpaper settings.

If Explorer changes wallpaper placement during presentation, the desktop app waits for the host's recovery instead of exiting. A failed display enumeration invalidates the topology; the host never attaches to the old snapshot. Topology refresh and Explorer attachment share the five-attempt recovery budget, and a blocked session does not spend an attempt. After exhaustion, **Retry wallpaper** starts a fresh bounded cycle from an unlocked, connected session. It does not reset a fatal adapter fault or re-enable pointer observation. The control window supports Tab and Shift+Tab to move among controls and Space to activate the focused button.

The desktop controls select the existing Particles scene or the Matrix, Starfield, Wave, and Noise scenes. Selection prepares the replacement runtime and its first color frame under the shared resource budgets before releasing the current scene; if preparation fails or wallpaper surfaces are unavailable, the current scene remains selected. The scenes share the configured glyph table and fixed output grid. Selecting a scene does not enable input observation; no click ripple is synthesized. The controls operate while paused, and a selected scene begins at its initial simulation step.

The desktop Matrix configuration uses full column density and ten cells per simulated second rather than prewarming on the control thread. Streams start above the grid, so the initial frame may be empty, especially while paused. A consumer test samples for non-space glyphs over seven simulated seconds on a source-generated font; this is not a measured wall-clock or native appearance guarantee.

This integration still requires native visual and interaction verification on a named Windows tuple. It does not establish accepted font mapping, a scene registry, qualified interaction, or issue acceptance.

A device loss or GPU out-of-memory while presenting, including the hidden or revealed attachment frame, closes recovery for that host and hides its owned surfaces. A shell retry cannot repair that device.

If no outputs are desired after a shell loss, a successful topology refresh and fresh session check return an unavailable host to degraded health, unless the recovery circuit is open or the device is lost. This permits a new attach attempt; it does not assert that the Explorer hierarchy is valid, which attach checks independently.

## Pointer and window feeds

`ascii_platform::WindowsObserver` is Windows-only and separate from wallpaper-surface ownership. Consent is disabled by default; the application must explicitly grant pointer/button or window-metadata observation. Desktop-click classification requires both grants. Revocation synchronously stops this observer, unregisters only its own raw-input registration, removes its hooks, and clears retained observations; it does not stop wallpaper rendering.

A consent-gated `WindowsObserver` offers passive Raw Input mouse-button state and separately sampled absolute cursor coordinates. It never captures or suppresses input, logs coordinates, or retains host positions after normalization. The desktop app starts with observation disabled; the user must explicitly enable it in the visible control window. Revocation, lock, stale/unavailable feeds, or topology changes clear the pointer effect. Motion is normalized independently of button state, and the cyan halo does not require a click.

The cyan halo is drawn only on the lease for the routed monitor. On a monitor crossing, the app submits a clean frame to the previous output before submitting the halo to the new output. If the previous output cannot accept that frame, the new halo waits. Explorer recovery and new displays always start with the pointer-neutral shared selected scene, not another output's overlay.

The observer requires successful Windows session-notification registration, active WTS connectivity, and the default input desktop before installing input hooks or sampling. The worker rechecks session availability at a 250 ms polling interval, before processing or sampling when that check is due; the desktop name alone does not prove connectivity. An unavailable session or a lock, logoff, or disconnect notification withdraws observations before worker teardown and reports `Unavailable/SessionUnavailable`. The desktop app clears consent and displays the reason; restarting requires one new explicit Enable action. Ordinary absent or stale position samples clear the halo without changing consent.

Mouse buttons use passive `RIDEV_INPUTSINK` registration only. Existing process mouse Raw Input registration prevents a second registration; capture, `RIDEV_NOLEGACY`, suppression, and input replay are never used. Raw Input supplies button transitions. The independently sampled physical cursor position uses `GetPhysicalCursorPos` on the bounded worker and is associated with a known output; unavailable coordinates remain unavailable. Native window procedures and WinEvent callbacks enqueue bounded data only. An initial window snapshot and subsequent out-of-context WinEvent updates use a functioning message loop.

Window metadata excludes own-process windows and shell windows only when their process identity is known. Hidden, minimized, and reliably cloaked windows retain state-only observations; uncertain cloak or virtual-desktop status does not fabricate exclusion. Bounds prefer DWM extended-frame coordinates; `GetWindowRect` is used only when per-monitor-v2 thread DPI context is verified. Each local snapshot labels its bounds source. Window identities rotate on reuse and overflow invalidates stale identities before resynchronization. Fullscreen candidates are per-output overlap heuristics, not universal game detection.

## Desktop-only clicks

Desktop-click classification is a Windows-local passive observation, not an instruction to deliver input. Only a verified empty-wallpaper hit is positive; occupied, stale, failed, timed-out, or ambiguous hit tests suppress reaction. No click is captured, changed, or replayed. Pointer-bearing list-view messages are not sent to foreign processes, so an Explorer icon-list hit that cannot be checked safely remains unknown.

## Session and recovery constraints

The observer requires successful current-session notification registration and an active WTS session before installing observation hooks or sampling. It periodically rechecks connectivity and the input desktop, and responds to current-session lock/disconnect notifications. A registration failure, disconnected or unverifiable session, detected lock, disconnect/logoff, non-default desktop, or inability to verify the default desktop stops observation and clears retained observations. Consented feeds report `Unavailable` with reason `SessionUnavailable`; ungranted feeds remain permission-required. A received protected-session notification takes priority over queued native events, gates further callback collection, and makes public reads withdraw retained observations before worker teardown. Polling and notification delivery are not proof that every transition is detected before observation; native lock and secure-desktop validation remain required. The observer does not publish a shared session-lock feed, resume itself, or control wallpaper rendering. An application may create a new observer only after its consent policy permits it.

Automated Windows observer tests do not establish native acceptance. Original icon/menu/application input delivery, high-rate input/event storms, mixed-DPI calibration, lock/secure-desktop transitions, Explorer restart, and revocation while wallpaper rendering continues remain native validation blockers; issue #172 remains open pending these gates, and no native support claim is made here.

The host checks both the current session's [`WTSConnectState`](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsquerysessioninformationw) (`WTSActive` required) and the default input desktop. [`OpenInputDesktop`](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop) alone cannot prove connectivity: in a disconnected session it can return the desktop that would become active on reconnect. The owner-thread poll refreshes connectivity on session wake notifications or at the 250 ms polling interval. Frame presentation checks the input desktop but does not query WTS. Once the owner observes a disconnect, lock, failed query, or an observation at least 500 ms old, it blocks rendering and retires existing leases before accepting a fresh session observation. Attachment checks the session before the hidden frame, around reveal, and before publishing the new lease.

Session availability and lock state are independent. Only explicit WTS lock/unlock notifications supply `SessionLock` values. Reconciliation returns the original observation time, not the snapshot time. Disconnect/logoff clears the lock observation, but a previously observed lock continues to block recovery until an explicit unlock; reconnect or desktop-ready alone cannot clear it. Controllers on the same owner thread share this barrier while any controller is registered. When the last controller unregisters, its observations are discarded because an unlock could occur before another controller starts. This latch does not establish the initial lock state. Stale connectivity, query failures, and a non-default desktop block rendering without reporting a lock.

The host retains desired displays and the last known topology while blocked. Resume requires a successful full enumeration and a fresh session check before committing it. If enumeration fails, the owner-thread poll retries; even an unchanged topology can resume recovery. Recovery creates replacement leases only for desired outputs actually present in the refreshed topology.

**Native RDP lifecycle acceptance remains unverified.** On the named Windows tuple, disconnect an active remote session, verify the old lease is retired and continued polling does not recreate or reveal a surface, then reconnect. Verify no recovery on a locked or secure desktop, exactly one current replacement lease per desired output after the default desktop is active, and rejection of the old lease. Keep the production host draft until that and the remaining native gates pass.

On normal exit, destroy only owned surfaces and restore only settings the app actually changed. If the user changed static wallpaper independently, do not overwrite their newer choice. Forced termination cannot guarantee an exit animation or restoration callback. Keep a safe static background configured only with explicit user consent.

## Acceptance gate

### Historical evidence (not acceptance of this restack)

- [WND-002 runner evidence](https://github.com/Astraive/asciiwall/pull/371) records a visible **static diagnostic frame** behind the icons in one Windows 11 x64 build 26300 session. Earlier runs on that host included a failed visible-background attempt and a 20-cycle attach/detach run without an independent HWND leak count. One process-level Explorer recovery was logged, but visible desktop recovery was not confirmed. The runner sources, binaries, hashes, and limitations are linked in [issue #171](https://github.com/Astraive/asciiwall/issues/171) and the [probe evidence report](../../tests/platform/host-probe.md).
- A later [INT-001 application build](https://github.com/Astraive/asciiwall/pull/380) showed animated ASCII and a visible cursor response on that host. It has additional host and renderer changes; that observation does not verify this restack, virtual-desktop switching, focus/input preservation, or visible recovery.

### Checks required on the restack

The Windows `ascii-platform` suite covers portable lease/capability contracts, the read-only probe, and the host's helper and isolated hidden-window tests. To check WGPU presentation on hidden layered HWNDs, run this opt-in test from a Windows session with a compatible adapter:

```powershell
cargo test --locked -p ascii-platform --test layered_wgpu_compat -- --ignored --nocapture --test-threads=1
```

To exercise the host's real attachment, retirement and recovery paths with injected session observations, run the opt-in `session_lease_` unit tests on an interactive Windows session with a compatible GPU, Explorer hierarchy and two active outputs. These tests briefly show wallpaper and do not simulate actual RDP disconnect/reconnect.

```powershell
cargo test --locked -p ascii-platform --lib session_lease_ -- --ignored --nocapture --test-threads=1
```

The isolated test does not attach to Explorer, reveal wallpaper, or prove application behavior. On a named interactive Windows tuple, record the OS/build, session, GPU/driver/backend, monitors/DPI, and exact source, lockfile, runner, and fixture hashes. Record pass/fail for visible placement below the icons, focus/typing, icon clicks/menus/drag-selection, normal-app input, Win+D/Show Desktop, Task View and virtual-desktop changes, icon toggling, taskbar auto-hide, desktop refresh, Explorer restart and visible recovery, topology/hotplug/mixed DPI, lock and secure desktop, disconnect/reconnect, native surface/device loss, and circuit exhaustion. Run 20 attach/detach cycles, rapid Apply, and application Stop with independent owned HWND/resource counts and no topmost frame. No new native acceptance or support promotion is claimed.
