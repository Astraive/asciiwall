# Windows wallpaper and interaction adapter

## Native placement

The supported Windows wallpaper-management interface manages image/slideshow settings; it is not a documented API for a custom continuously rendered GPU wallpaper. [S01](../research/source-register.md#s01) The practical live approach is a native window attached into the Explorer desktop hierarchy, commonly involving Progman/WorkerW/DefView. This is an explicitly shell-sensitive integration, not a stable public wallpaper contract. [S03](../research/source-register.md#s03) [S50](../research/source-register.md#s50)

Implement a small adapter that discovers current desktop windows, validates their relationships, and chooses a tested attach strategy. Never assume a hard-coded parent, one WorkerW layout, one magic-message sequence, or a numeric window handle remains valid after Explorer restarts. Use bounded discovery timeouts. Keep all unsafe Win32 calls inside reviewed modules.

Before attach, establish the intended DPI-awareness context, styles, non-activation behavior, and ownership. `SetParent` alone does not fix incompatible styles or DPI-awareness modes. [S02](../research/source-register.md#s02) Do not inject code into Explorer, patch its memory, subclass foreign processes, or require administrator privileges.

## Surface lifecycle

The `ascii-platform` crate exposes `WindowsHost` as an experimental library adapter, not an application or a supported Windows wallpaper route. The caller keeps the host on its owner thread, pumps it with `HostAdapter::poll`, and uses `displays`, `attach`, `present`, and `detach`. Attach takes a current `DisplayInfo`, and present/detach require the exact active `SurfaceLease`. A retired lease cannot be reused; a replacement arrives through `SurfaceAttached` or reconciliation. Dropping the host stops recovery and releases its owned windows.

Attach first checks the unchanged read-only [WND-001 probe](../../tests/platform/host-probe.md). The host independently requires an unambiguous raised Explorer hierarchy: shell-owned Progman with `WS_EX_NOREDIRECTIONBITMAP`, a layered DefView, and a unique shell-owned WorkerW below the owned wallpaper window band. Attach or recovery may request a missing WorkerW slot once per discovery via the undocumented message `0x052c` with a 250 ms timeout, then rescan. It does not send the message during read-only checks or when the hierarchy is ambiguous. A missing or invalid slot fails closed.

The host creates a hidden, disabled, nonactivating popup, converts it to a layered Progman child, and presents a valid first frame while hidden. It positions the surface below DefView and above WorkerW and verifies ownership, geometry, DPI context, Z-order, and nonactivation before revealing it. Reveal requires a fresh `Presented` frame before the lease is published. Failure destroys only the attempt's owned resources; the host has no topmost fallback.

The host re-enumerates the full physical-pixel topology instead of trusting display-change message dimensions. [S58](../research/source-register.md#s58) It discards stale shell references, retries with capped exponential backoff, and opens the recovery circuit after five failed attempts. Canonical [WPH-001 health](../architecture/capabilities-and-fallbacks.md#implemented-contract-boundary-wph-001) retires active leases on non-presentable transitions. Recovery creates new leases; an application can explicitly retry or stop by dropping the host. This adapter does not mutate or restore static wallpaper settings.

## Pointer and window feeds

A passive raw-input registration is a candidate for background mouse button observation. Do not use flags that suppress normal legacy delivery or capture the device. Raw relative movement is not a global cursor location; obtain and transform desktop coordinates separately. [S07](../research/source-register.md#s07) [S08](../research/source-register.md#s08)

Use an out-of-context WinEvent hook plus an initial snapshot to maintain window metadata. Callbacks enqueue bounded events and return immediately; they never perform conversion or GPU work. The observer needs a functioning message loop. [S04](../research/source-register.md#s04)

Normalize window rectangles deliberately: `GetWindowRect` can be DPI-virtualized and include invisible resize borders; DWM attributes offer different bounds. [S05](../research/source-register.md#s05) [S06](../research/source-register.md#s06) Exclude own windows, shell chrome, cloaked/minimized/off-desktop windows where reliably detectable. Fullscreen is a heuristic over output overlap/state, not an infallible game detector.

## Desktop-only clicks

Passive observation sees more than the wallpaper. A desktop-only reaction requires a trustworthy hit-policy result. Desktop icons, context menus, drag-selection, and app windows must still receive their original input. Never capture then replay clicks to emulate pass-through. When hit testing is uncertain, suppress the reaction; do not guess that the click was on empty wallpaper.

## Session and recovery constraints

Stop observation/rendering at lock, suspend, secure-desktop transitions where detectable, and session disconnect. Do not attempt to render into UAC/login desktops. Power events inform the scheduler; the app must not keep the computer awake. [S59](../research/source-register.md#s59)

**Production merge blocker — session disconnect:** The current host can treat a successful default-desktop poll as an unlock after a remote disconnect. Microsoft documents that [`OpenInputDesktop`](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-openinputdesktop) can return the desktop that would become active on reconnect, so the desktop name alone does not prove connectivity. Before resuming, require a separate active-state observation for the process's local session ([`WTSQuerySessionInformationW`](https://learn.microsoft.com/en-us/windows/win32/api/wtsapi32/nf-wtsapi32-wtsquerysessioninformationw), `WTS_CURRENT_SESSION` / `WTSConnectState` → `WTSActive`) and successful default-input-desktop verification. Unknown and disconnected states must keep rendering and lease recovery stopped. Verify that polling cannot reveal a new surface while disconnected, and that reconnect only resumes with a new lease on the default desktop.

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

The isolated test does not attach to Explorer, reveal wallpaper, or prove application behavior. On a named interactive Windows tuple, record the OS/build, session, GPU/driver/backend, monitors/DPI, and exact source, lockfile, runner, and fixture hashes. Record pass/fail for visible placement below the icons, focus/typing, icon clicks/menus/drag-selection, normal-app input, Win+D/Show Desktop, Task View and virtual-desktop changes, icon toggling, taskbar auto-hide, desktop refresh, Explorer restart and visible recovery, topology/hotplug/mixed DPI, lock and secure desktop, disconnect/reconnect, native surface/device loss, and circuit exhaustion. Run 20 attach/detach cycles, rapid Apply, and application Stop with independent owned HWND/resource counts and no topmost frame. No new native acceptance or support promotion is claimed.
