# Windows wallpaper and interaction adapter

## Native placement

The supported Windows wallpaper-management interface manages image/slideshow settings; it is not a documented API for a custom continuously rendered GPU wallpaper. [S01](../research/source-register.md#s01) The practical live approach is a native window attached into the Explorer desktop hierarchy, commonly involving Progman/WorkerW/DefView. This is an explicitly shell-sensitive integration, not a stable public wallpaper contract. Lively's merged PR #2050 documents a Windows 11 layout where `WorkerW` can be a `Progman` child and calls for Task View/app-switcher and Explorer-restart validation instead of build-number assumptions. [S03](../research/source-register.md#s03) [S50](../research/source-register.md#s50) [S63](../research/source-register.md#s63)

Implement a small adapter that discovers current desktop windows, validates their relationships, and chooses a tested attach strategy. Never assume a hard-coded parent, one WorkerW layout, one magic-message sequence, or a numeric window handle remains valid after Explorer restarts. Use bounded discovery timeouts. Keep all unsafe Win32 calls inside reviewed modules.

Before attach, establish the intended DPI-awareness context, styles, non-activation behavior, and ownership. `SetParent` alone does not fix incompatible styles or DPI-awareness modes. [S02](../research/source-register.md#s02) Do not inject code into Explorer, patch its memory, subclass foreign processes, or require administrator privileges.

## Surface lifecycle

`ascii-platform` contains an experimental `WindowsHost` library adapter. The Windows-only `asciiwall-desktop` GUI wires it to a bounded scene runtime; native visual acceptance remains incomplete.

The desktop GUI creates a visible `AsciiWall Desktop` controls window and starts `ParticleFieldGenerator` with `SceneParameters::DEFAULT` (60 Hz background motion). Its loop advances and presents changed glyph frames; pointer attraction requires the explicit opt-in described below. `wnd002-manual-check.exe` is a separate console diagnostic with a synthetic frame, not the animated GUI.

The control window sizes its client area before adding the Windows frame, leaving room for the full privacy notice and buttons. Wallpaper surfaces still cover the display; the presenter fits each glyph mask without stretching it. The app reads cached display geometry after applying lease events rather than triggering another topology refresh mid-frame.

`WindowsHost::new` requires the caller's UI thread, confirms the input desktop is `Default`, validates the initial frame, creates a hidden disabled controller HWND, and requests a WGPU device compatible with a temporary surface for that HWND. No wallpaper surface is created until `attach`.

`displays` performs a complete bounded `EnumDisplayMonitors` pass under per-monitor DPI awareness. The fixed-capacity public snapshot reports physical-pixel geometry and opaque local monitor identities, not HWNDs or OS device names. Topology is re-enumerated periodically and on display-change messages; message dimensions alone are never treated as a topology.

`attach` accepts only a bounded, unambiguous Explorer hierarchy containing `SHELLDLL_DefView` with a direct `Progman`/`WorkerW` parent in the same shell process and a per-monitor-aware DPI context. Unsupported or ambiguous hierarchies, inaccessible shell state, and incompatible DPI contexts fail closed. The adapter creates a disabled, nonactivating, non-topmost owned window hidden at the output bounds, creates a Win32 WGPU surface, configures an sRGB/FIFO/opaque target, and presents the initial valid frame while hidden. It then changes only that owned HWND to a disabled child, attaches it to the verified shell parent, and checks exact parent/process/class, bottom sibling order, output geometry, styles, and visibility. It revalidates shell hierarchy and the `Default` input desktop, checks that foreground ownership did not change, then reveals with `SW_SHOWNOACTIVATE`. These checks establish structural Win32 state only; they do not prove that the surface is visibly below icons or preserves desktop interaction.

`present` requires the exact active `SurfaceLease` and rechecks visible placement before rendering. Surface loss, outdated surfaces, and suboptimal presentation retire the affected lease before bounded recreation. The host polls WTS/session messages and checks the input desktop; lock, disconnect, or a non-`Default` desktop hides owned surfaces and stops presentation. Unlock triggers a full topology and shell revalidation, a hidden current-frame presentation, and only then a nonactivating reveal. Topology changes retire and rebuild affected outputs. Shell recovery backs off from 100 ms to 1.6 s, stops after five failed attempts, and requires an explicit `retry_recovery` call to reset the circuit. `Drop` releases each WGPU surface before destroying only its token-verified owned HWND; Explorer-owned windows are never destroyed.

The adapter reports `session.lock-state` and a low-confidence `wallpaper.surface` capability; the latter means structural checks succeeded, not that user-visible placement is accepted. The separate consent-gated `WindowsObserver` supplies passive pointer/button feeds only after an application-level grant. INT-001 wires this feed into `asciiwall-desktop`'s bounded scene input; it does not change wallpaper-surface ownership or establish native support.

## Native acceptance status

Native/manual acceptance is **INCOMPLETE**. The first user-run diagnostic found that the probe treated an empty `WorkerW`'s unused `EnumChildWindows` BOOL as an error; that defect is fixed. The newest corrected-GUI screenshot then reported `Unavailable/WorkBudgetExceeded` despite one shell-owned view directly under Progman. Commit `a173acc` fixes unrelated top-level roots exhausting the read-only probe's budget. The rebuilt GUI has not been run; no Windows support claim is promoted.

A relevant Lively report on Windows 11 26100 describes the static system wallpaper briefly appearing during a virtual-desktop switch before the live wallpaper returns; its maintainer attributes the flash to Windows and suggests enabling the Windows “Desktop picture” option. This is a plausible explanation for a brief background flash, not evidence of AsciiWall behavior or a remedy for the separate console diagnostic. Verify the actual GUI before attributing the report. [S64](../research/source-register.md#s64)

## Passive pointer and window observation

`ascii_platform::WindowsObserver` is a Windows-only observer, separate from wallpaper-surface ownership. `WindowsObserverConsent::default()` is disabled and starts no worker or hooks. The application must obtain explicit user consent before granting pointer/button or window-metadata observation; desktop-click classification additionally requires both grants. `revoke()` synchronously stops this observer, unregisters only its own raw-input registration, unhooks, and clears retained observations. It does not stop or own wallpaper rendering.

When consented, mouse buttons use `RIDEV_INPUTSINK` only. Registration is refused if the process already has a mouse Raw Input registration; `RIDEV_NOLEGACY`, mouse capture, suppression, and input replay are never used. The observer samples `GetPhysicalCursorPos` on its worker at most once per 16 ms, independently of Raw Input. It associates each usable point with a known output, publishes changes and a stationary heartbeat, and withdraws the position when sampling fails. Raw Input supplies only button transitions; the optional click classifier separately captures its event-time point. WinEvent and enumeration callbacks only enqueue bounded events or copy bounded metadata. `HostAdapter` publishes only the existing pointer-position, pointer-button, window-rectangle, and window-state feeds. No output-scale or session-lock feed is published. The queues and snapshots are fixed-capacity (128 native events, 32 host events, 32 click observations, 10 windows, and 8 outputs). Overflow is reported through reconciliation or an explicit click-batch overflow flag; consumers must discard hit-sensitive history on click overflow.
Button state remains unknown until a raw-input event or overflow prompts a safe `GetAsyncKeyState` sample on the default input desktop; motion without a known baseline is never published as an all-released state.

The desktop GUI starts with global observation disabled. Its explicit control names both passive pointer position and mouse-button state; `.approve_pointer_buttons()` grants both. Opt-out, lock, and session resume boundaries reset interaction state; lock revokes the observer, and global observation requires a fresh UI opt-in after unlock. The app ignores the observer adapter's display identity and routes absolute physical desktop coordinates through the current Windows host topology and its current `OutputTransform`; stale barriers/generations and points outside known outputs never produce a scene location. Relative Raw Input is used only for button transitions, never as cursor position. The GUI's opt-in enables only passive pointer-position and mouse-button observation; it does not perform keyboard capture, take screenshots, inject input, or replay input.

`ascii-platform::PointerInteraction` is a bounded portable reducer. It coalesces pointer movement to one latest position per scene step, retains at most 32 ordered button/output transitions, and fails closed on overflow or unavailable feeds. Synthetic editor-local input uses the separate `PreviewOnly` source and can produce a scene preview while the global capability remains disabled.
Only the normalized pointer position currently affects `ParticleFieldGenerator` snapshots and produces the visible particle response; ordered button transitions are carried in approved snapshots for consumers, but this scene has no click-triggered visual effect. `SceneRuntime::advance` reuses the supplied snapshots for every fixed step in a catch-up batch; the current generator ignores button edges, so no click response is claimed, but a future click consumer would need one-shot edge semantics. Preview input is rejected while global observation is enabled. Output crossings and teleports reset spatial interpolation without inventing button releases; missed releases are reconciled from later bounded button-state samples.

The desktop GUI also draws a bright cyan ASCII ring around the approved cursor position, so the response is visible even when particle motion is subtle. The ring disappears on pause, opt-out, or loss of the position feed; it does not intercept input or react to clicks. When the same scene is mirrored to multiple displays, the ring is mirrored at the same normalized position.

The desktop refreshes the host display revision on a bounded one-second timer and on surface lifecycle events. Reconciliation admits fresh position and button samples independently. Missing button state discards button history; it does not hide a valid cursor position. A stale, unmappable, or unavailable position clears the cursor effect.

An out-of-context WinEvent hook set and initial `EnumWindows` snapshot maintain metadata. If the complete hook set is unavailable, the window feeds are unavailable and no initial snapshot is exposed. Own-process windows are excluded; shell-process windows are excluded only when Windows reports their process identity. Hidden, minimized, and reliably DWM-cloaked windows are retained as state-only entries. If the cloak query fails, geometry is retained with `WindowState::Other`; windows are not discarded based on an unavailable virtual-desktop query. No title or process name is collected or logged.
Object-create events establish a new window identity, owner changes rotate it, and queue-overflow resynchronization invalidates retained identities before rebuilding the snapshot. A destroy notification refreshes a currently valid HWND instead of removing its replacement.

Bounds prefer DWM extended-frame coordinates. `GetWindowRect` is used only when the worker can verify its per-monitor-v2 thread DPI context; otherwise missing bounds remain missing. The Windows-local `windows_snapshot()` retains each rectangle's source (`DwmExtendedFrame` or `GetWindowRectPerMonitorV2`), while `HostAdapter` publishes only the existing handle-free pointer/button/rectangle/state feeds. This adapter does not publish output-scale values or promote its extra observations into shared capability/feed fields. Fullscreen candidates are Windows-local and per-output: at least 98% overlap is required and confidence is medium, not an infallible game/fullscreen detector. Output association is left unknown on a tie.

## Desktop-only click observations

Click classification is a Windows-local passive observation, not a shared capability claim or an instruction to deliver input. A positive empty-wallpaper result requires a shell-process `Progman`/`WorkerW` target or a verified same-process desktop-list hit test that finds no item. Pointer-bearing list-view messages are never sent to foreign processes; a foreign-process Explorer icon list therefore classifies as unknown. Icon hits, menus, taskbar surfaces, and non-shell windows are occupied. Failed, timed-out, stale, or ambiguous hit tests are unknown; unknown and occupied results must suppress wallpaper reactions. This observation is enabled only by explicit opt-in and does not intercept, suppress, alter, inject, or replay input; the normal icon/menu/application click path remains owned by Windows. Consumers should use `drain_desktop_clicks()` and discard the batch's hit-sensitive history if `overflowed` is set.

## Lock and secure-desktop boundaries

The observer registers for current-session WTS notifications and independently checks the input desktop every 250 ms. A reported lock, disconnect/logoff, non-default input desktop, or inability to verify the default desktop stops the observer and clears pointer, window, output, and click observations. Lock notifications are used only to revoke/clear observations; this adapter does not publish a shared session-lock feed or resume itself after a boundary. It does not observe UAC/login desktops and does not control or stop wallpaper rendering. An application may create a new observer only after its own consent policy permits it.

## Acceptance evidence

The Windows x64 baseline suite below passed before the hierarchy-diagnostic and false-return fixes. For the current source, the focused regression, format, strict `ascii-platform` Clippy, and corrected release GUI build pass. Automation has not launched the corrected GUI.

```text
PASS cargo +1.100.0 fmt --all -- --check
PASS cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p ascii-platform pointer::tests (11 passed)
PASS cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p ascii-platform observer::windows::tests (11 passed)
PASS cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p asciiwall-windows --bin asciiwall-desktop (6 passed)
PASS cargo +1.100.0 clippy --locked --target x86_64-pc-windows-msvc -p ascii-platform -p ascii-scene -p asciiwall-windows --all-targets -- -D warnings
PASS cargo +1.100.0 build --locked --release --target x86_64-pc-windows-msvc -p asciiwall-windows --bin asciiwall-desktop
```

Initial diagnostic source before the empty-WorkerW fix (user-run binary; not accepted):

```text
PASS cargo +1.100.0 fmt --all -- --check
PASS cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p ascii-platform windows_host::tests::hierarchy_attach_errors_identify_probe_and_native_discovery_stages (1 passed)
PASS cargo +1.100.0 build --locked --release --target x86_64-pc-windows-msvc -p asciiwall-windows --bin asciiwall-desktop
```

Current source after the false-return fix:

```text
PASS cargo +1.100.0 fmt --all -- --check
PASS cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p ascii-platform probe::windows::tests::zero_child_enumeration_return_only_continues_without_callback_failure (1 passed)
PASS cargo +1.100.0 clippy --locked --target x86_64-pc-windows-msvc -p ascii-platform --all-targets -- -D warnings
PASS cargo +1.100.0 build --locked --release --target x86_64-pc-windows-msvc -p asciiwall-windows --bin asciiwall-desktop
```

The user's initial diagnostic GUI run reported `Unavailable/NativeEnumerationFailed; shell-owned views 1; Progman parents 1; WorkerW parents 0; other parents 0`. Screenshot SHA-256: `93ffafa0ea846d061d39a64f8b331647195c9b9d8c6d852d9cab2d7e10ffb4ac`. A hidden read-only scan found the direct same-process `Progman`/`SHELLDLL_DefView` candidate with per-monitor DPI awareness; empty same-process `WorkerW` enumeration returned false. [Microsoft documents that EnumChildWindows' return value is not used](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-enumchildwindows). The probe now uses callback-recorded failures and bounds instead. That diagnostic established only the read-only preflight, not successful attach. Later probe and production-scanner bound failures, and the corrected build still awaiting user validation, are recorded below. Task View/switch behavior, lock/recovery, icon interactions/click delivery, native 1000-Hz event-storm behavior, mixed-DPI calibration and monitor movement, Explorer restart, and a complete named OS/GPU/session/monitor acceptance tuple remain unverified.

### INT-001: Windows wallpaper attach and first presentation (PR #380)

**Native/manual/visible acceptance: INCOMPLETE.** Earlier corrected-GUI dialogs reported read-only probe `WorkBudgetExceeded` (SHA-256 `dfa46d0af8bdd2ce8be9758edae692608f7d48a94be8fb71cefb07b5a6c75c31`) and production `HierarchyBoundExceeded` (SHA-256 `1d7c52683d34e5731f87641d5eeab90b94cc00d94b9f4ce39cf72478288f3a38`). The renderer-budget popup (SHA-256 `3594d2b760b0f751fc2e0b8e32dcb27b645dad662bafd325cb22f650b4a310c2`) was fixed by commit `543c24e414e347c3395947c4ccb54322248d5455`. The user later reported `surface lease failed: HostNotPresentable` (SHA-256 `3de52858bcd7b9e1ddaf440ec6164bc28ee1d1b985d89c3fd95e6486b936c0dc`); source fix `1b38ca31cb` followed. On the next retest attempt the user said the popup remained and nothing happened, but did not include the exact dialog text or executable hash. The health fix is therefore not accepted as resolving the visible failure.

Root cause: `WindowsHost` kept its own capability/health snapshot separate from `SurfaceLeaseRegistry`'s canonical snapshot. Startup changed only the host snapshot to `Starting`, then `Degraded`; the lease registry remained `Unknown`, so attach returned `HostNotPresentable`. Fix `1b38ca31cb85f2e057032adc9236acaad91a2009` removes that duplicate snapshot, updates health through the registry, retires native surfaces on non-presentable transitions, and restores `Degraded` before recovery retries. Luna's read-only review found no actionable issues. Native visibility, desktop-switch recovery, terminal behavior, and visible animation remain unverified.

Production scanner fix: commit `ec7037386b935d271dc8d9675f46d7e0b9afa5cf`, `crates/ascii-platform/src/windows_host/native.rs` SHA-256 `b65ea722d84368f52594af9c5b90303a615e177b950fd850c1ccd5d15cb6d8f4`. Frame-budget fix: commit `543c24e414e347c3395947c4ccb54322248d5455`, `apps/asciiwall/src/bin/asciiwall-desktop.rs` SHA-256 `5584acaa52a31950bb41864fc70709185ccdfb51e2d984c93f6b30bf3b636f9e`. The frame-budget regression passed. After lease-health fix `1b38ca31cb`, `cargo +1.100.0 fmt --all -- --check`, `CARGO_HOME=D:/tmp/asciiwall-frame-budget.nggILS/cargo-home cargo +1.100.0 test --locked --target x86_64-pc-windows-msvc -p ascii-platform`, and strict all-target `ascii-platform` Clippy passed. After contextual-diagnostic change `a5fb568551`, Windows desktop binary tests (7 passed), workspace formatting, strict all-target Clippy, and release build passed. Luna's first diagnostic review found the animated-frame present path lacked error context; that path is now wrapped too. A post-fix review attempt was unavailable.

Earlier health-fix GUI build: `D:/tmp/asciiwall-lease-fix.H2Lkw3/asciiwall-desktop.exe`, SHA-256 `b5cd19b0488dc674fdfcfd063991d8ff8e069dc0cd444941932443febc932023` (PE32+ x86-64 GUI; superseded for diagnostics). Latest contextual-diagnostic build from `a5fb568551`: `D:/tmp/asciiwall-host-diagnostics.ks6RvF/asciiwall-desktop.exe`, SHA-256 `1f847176429714d2eb643f86a884fccc73e045cd06fa40b3cfcdab9eb746a548`, confirmed PE32+ x86-64 Windows GUI subsystem. Built, not launched by the assistant. Initial attach and both runtime presentation error paths now include operation stage, host health, capability revision, executable path, and original cause. The user's “popup but nothing happened” report lacks the exact message/hash, so it is not tied to either artifact.

The product opens a visible `AsciiWall Desktop` control window with Pause, Stop and `Enable global passive pointer + mouse-button observation`; it is a GUI control panel, not a terminal. The animation loop advances the default scene and presents changed frames, but visible desktop motion has not been user-confirmed. The console `wnd002-manual-check.exe` is a separate diagnostic, not this product.

The subsequent desktop screenshot showed the control panel but only the original Windows wallpaper. Pointer consent does not control wallpaper visibility. The older product host verified a child at `HWND_BOTTOM`; that check could succeed with the child below Explorer's wallpaper layer. The product now uses the raised `Progman` placement from [WND-002](https://github.com/Astraive/asciiwall/pull/371): place the owned surface below `SHELLDLL_DefView` and above the verified `WorkerW`, then require a fresh presentation after revealing it. If that presentation fails, hide the surface and retire its lease before publishing it. The lease registry remains the single source of host health.

To verify the replacement GUI, stop the old instance, launch the new build, and minimize its control panel. First check that ASCII moves behind the icons **without** enabling pointer observation. Then opt in and check that motion responds to the pointer. Finally switch virtual desktops and back, and use **Stop and exit** to check that the original wallpaper returns. An attached HWND or successful GPU presentation alone is not proof of visible pixels.

Replacement GUI: `D:/tmp/asciiwall-raised-wallpaper/asciiwall-desktop.exe`, SHA-256 `d4a4db4b543f6fe5f2721cae8d86b43b84e4ce6a9c3192e7fd93cd24af0201ad`. Windows x64 `ascii-platform` library tests (70), desktop binary tests (7), and the optimized build passed. The replacement was not launched on the user's desktop.

The user confirmed that the raised-placement build displayed the wallpaper on their desktop, but could not distinguish the cursor response. Treat visible placement as confirmed on that host; the new cursor ring and virtual-desktop recovery still require a native retest.

Cursor retest GUI: `D:/tmp/asciiwall-cursor-halo/asciiwall-desktop.exe`, SHA-256 `a3f74dd0431d46a1a5e8c862af2152e636efe7495ee57368a00a918d88db9910`. Eight Windows desktop tests, strict Clippy, and the optimized build passed. Enable pointer observation and move over the desktop: the cyan ring should follow the pointer. Pause or disable observation: the ring should disappear.

The user reported no cursor response with the ring build. That version depended on incoming Raw Input messages for absolute coordinates and discarded valid positions when the separate button feed was unavailable. The independent physical-position sampler and per-feed admission remove those dependencies. The native cause on the user's machine was not measured.

Independent cursor sampler build: `D:/tmp/asciiwall-cursor-sampling/asciiwall-desktop.exe`, SHA-256 `15ed940bfbc9c1efd859f934cc0b204ff245a20a6cba1e39ea84ab16e2830f80`. Windows x64 platform and desktop tests (79 total), strict Clippy, and the optimized build passed. The user confirmed cursor response and shared a screenshot showing the cyan ring behind the desktop icons. The same screenshot showed clipped privacy copy; it did not establish live resolution-switch, mixed-DPI, or multi-monitor recovery.

Resolution retest GUI: `D:/tmp/asciiwall-resolution/asciiwall-desktop.exe`, SHA-256 `4ae13abe0e94e387664381dba8def4ab72d6985475965731552393c1d075abe2`. The hidden Win32 control test measured the actual privacy label, and Vulkan pixel readback validated glyph fitting on wide and tall targets. Windows platform and desktop tests (80 total), strict Clippy, and the optimized build passed. Live resolution changes and mixed-DPI monitor moves still need a desktop retest.

The user accepted the resolution build after the cursor retest. This confirms the tested desktop experience, not a separately observed live mode switch, mixed-DPI monitor move, or virtual-desktop recovery. The cursor screenshot SHA-256 is `64517cd35a30e6089436a3fb8ddacf188210ba2aa6ba2511265e98833b564a4e`.

This artifact is a standalone Windows x64 GUI, not Setup. Windows SDK SignTool `verify /pa /v` returned `No signature found`; the default startup uses the system `Consolas` font or an explicit licensed font path. No clean-account install/uninstall or production signing was exercised. The per-user installer and portable release are tracked in [REL-003](https://github.com/Astraive/asciiwall/issues/101), gated by [protected release signing](https://github.com/Astraive/asciiwall/issues/36) and [redistribution inventory](https://github.com/Astraive/asciiwall/issues/69).

## INT-001 implementation record (not native acceptance)

Read-only host inventory for this report: Windows 11 Home Single Language, version `10.0.26300` / build `26300`, 64-bit; the PowerShell process used for inventory was in session ID `2` (console vs. remote session not determined); display reported as `1920x1080`; adapters present: Intel(R) UHD Graphics driver `32.0.101.7026` and NVIDIA GeForce RTX 3050 6GB Laptop GPU driver `32.0.16.2124`. The desktop GUI was not launched for this inventory, so the WGPU-selected adapter, monitor DPI/calibration, and pointer-response timing remain unknown. The diagnostic screenshot records a failed preflight; the read-only structure probe is not app attach acceptance.

SHA-256 source/test evidence:

- `apps/asciiwall/src/bin/asciiwall-desktop.rs`: `a905e9eac9ab37eb1e32932264d2bbc0b6d0612262043972c91a83b9062854c5`
- `crates/ascii-platform/src/pointer.rs` (reducer and inline deterministic topology/test fixture): `73e63b14ade976258bb36bf1844e0d1d64879e83ef80667afcd4a4e5061d3c19`
- `crates/ascii-platform/src/observer/windows.rs`: `20dd0bd67b9126fac44f79afc96d1a15364f955f5191465937cf11214e4f5cda`
- `crates/ascii-platform/src/lib.rs`: `6055d27f6fed5e28bf3459793d75d1015fe8f2c6e8e0f061d7f3ab0920f1203a`

- `crates/ascii-platform/src/windows_host.rs` (stage-specific attach diagnostics and regression): `1e86643a32d432922c774247d0fd598a6a6f19a3c10b8db4c1ab84387a9e633d`

- `crates/ascii-platform/src/probe/windows.rs` (ignores undocumented child-enumeration BOOL; bounded callback failures retained): `178d40f8d8ddeeaa135f7daea5249e44316de70213d0391255bd5cb7fe32ee52`
- `crates/ascii-platform/src/probe/windows.rs` (skips irrelevant top-level roots before work/record budget accounting; callback deadline and relevant-root bounds retained): `7bb6b4c9acbaf0223f62b73361c8aadcb4c69363e7ddab867890489a52055647`

Previously documented pre-diagnostic GUI binary: `D:/tmp/asciiwall-int001-manual.TEb74x/asciiwall-desktop.exe`, SHA-256 `b8a143db1492a274db9ae2eca02abfeb8ee58c1a8986e0c31ff42ee4d790fb26`. Initial diagnostic binary (user-run, before the fix): `D:/tmp/target-cor008-acl-20261127/x86_64-pc-windows-msvc/release/asciiwall-desktop.exe`, SHA-256 `bdfa880237249f9ab1376889fe3e64846714ba8b6012a6d00de98e95f4aefc7c` (superseded). Corrected diagnostic binary: same path, SHA-256 `e818217f5f4557a5314c24547ddfce779b7391d3a2633ac77e72c19e81d83876`; built from the fixed source, not launched by automation. Pointer position is the only input currently producing a visible particle response; ordered click/button transitions are carried through snapshots, but no click-triggered visual effect is claimed. Preview is a synthetic API tested through the desktop scene snapshot path; this GUI has no separate editor surface/control. Native opt-in UX and visual response, lock/recovery, icon interactions, mixed-DPI behavior, and complete named-tuple acceptance remain manual gates.
