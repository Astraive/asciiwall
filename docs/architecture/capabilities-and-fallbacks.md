# Capabilities and graceful fallbacks

## Capability contract

A capability record is not a boolean. It carries a stable name, availability state, scope, reason code, permission state, freshness policy, and adapter version. Examples include `wallpaper.surface`, `input.pointer-global`, `input.pointer-local`, `input.buttons-passive`, `windows.geometry`, `windows.fullscreen-state`, `session.lock-state`, `display.power-state`, and `presentation.static-fallback`.

The host computes effective capabilities from native support, granted permission, running session, sandbox limits, and adapter health. The engine does not infer availability from an OS name. A package can require basic render features and request optional signal capabilities, but it cannot grant itself permission.

## Implemented contract boundary (WPH-001)

`ascii-platform` provides a portable v1.2 capability snapshot with explicit unknown, denied, unsupported and available states. Declared feature dependencies determine which effects are revoked. Events, feeds and active leases use fixed-capacity queues and snapshots. Overflow requests reconciliation; a stale or truncated snapshot is not successful reconciliation.

`SurfaceLeaseRegistry` owns canonical capability and health state. Only `Healthy` and `Degraded` permit native leases. Other health transitions retire active leases, and recovery requires a new generation. `NO_NATIVE_SURFACE`, `SHELL_OWNS_PRESENTATION` and `STATIC_WALLPAPER_ONLY` prohibit native leases. A separate effective capability is required for shell-owned frame/glyph presentation. These are contract guarantees, not native host or compositor acceptance.

Verification: Windows x64 (`x86_64-pc-windows-msvc`, Rust 1.100.0) passed 37 platform tests and strict Clippy on the main-target integration. The synthetic contract fixture `crates/ascii-platform/tests/capabilities.rs` (SHA-256 `7b69ede6e88a9398a0147c9c98194c00facd479cb8c417049430900ccdc178ca`) covers denied pointer input, state without geometry, stale generations, and bounded overflow reconciliation. The [WND-001 report](../../tests/platform/host-probe.md) records the named host, probe binaries, and visual limitations separately; WPH-001 does not ship a native executable.

The experimental [Windows wallpaper host](../platform/windows.md#surface-lifecycle) uses this registry as its only health and capability state. Session or host loss retires native leases; resuming requires new attachments. This does not establish native support.

## Fallback order

For pointer effects, prefer approved passive observation; otherwise use host-forwarded/local events where compatible with desktop input; otherwise use a documented idle animation or disable the node. Do not create an invisible input-catching overlay to fake click-through interaction.

For window awareness, prefer a coarse geometry feed with quality markers; otherwise use a host-supported fullscreen/visibility signal; otherwise use user-configured policies or remain active conservatively. A missing window list must not be treated as proven total visibility.

For desktop hosting, fall back to a static exported image through a supported OS path where practical, or preview-only mode. Never fall back by placing a normal always-on-top window over the user's applications. Windows and macOS expose supported image-wallpaper paths distinct from the proposed live host. [S01](../research/source-register.md#s01) [S14](../research/source-register.md#s14)

## Package compatibility

Validate required capabilities before activation. Optional capabilities use per-node fallbacks declared in the scene. Unsupported optional data never causes a permission prompt at import time. The UI shows a compatibility summary such as: 'Runs on this desktop; window-collision effect disabled; pointer effect available after explicit opt-in.'

## Debuggability

`asciiwall doctor --json` should report observed capabilities and reasons, not just a platform string. Include which probe failed and safe next steps. Do not include hardware serials, full window names, or sensitive process command lines in a default support bundle.

## Regression protection

Adapters can quarantine a failed feature independently. A broken window-geometry bridge should not stop image wallpapers; a missing tray should not terminate the engine; denied audio capture should not affect a non-audio scene. Keep fallback behavior covered by the same golden and integration tests as the preferred path.
