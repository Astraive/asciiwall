# Capabilities and graceful fallbacks

## Capability contract

A capability record is not a boolean. It carries a stable name, availability state, scope, reason code, permission state, freshness policy, and adapter version. Examples include `wallpaper.surface`, `input.pointer-global`, `input.pointer-local`, `input.buttons-passive`, `windows.geometry`, `windows.fullscreen-state`, `session.lock-state`, `display.power-state`, and `presentation.static-fallback`.

The host computes effective capabilities from native support, granted permission, running session, sandbox limits, and adapter health. The engine does not infer availability from an OS name. A package can require basic render features and request optional signal capabilities, but it cannot grant itself permission.

## Implemented contract boundary (WPH-001)

`ascii-platform` defines the portable v1.2 capability contract: an allocation-free snapshot with 11 baseline capability records and a total capacity of 32 records, including explicit unknown/denied/unsupported/available states, freshness, confidence, adapter identity/version, health, and host restrictions. Feature dependencies are resolved narrowly; only declared dependents become ineffective after a feed is revoked. Fixed-capacity event batches and queues report the revision required for reconciliation. A host reconciliation snapshot carries capability metadata, latest distinct feed values, and active leases at one revision; feed and lease capacities are bounded, and truncation is explicit. `ShellFrameGlyphPresenter` is an independent capability from a leased native surface, so shell/toolkit presenters can be selected without wgpu embedding.

The `SurfaceLeaseRegistry` owns one canonical capability snapshot. Its `update_host_health(health)` operation advances canonical health and revision together with lease retirement; `replace_capability_record(record)` and `advance_revision()` likewise mutate only that canonical state. The `capabilities()` accessor is read-only. Any copied snapshot is a point-in-time historical value with its revision, not a mutation target that can be passed back into the registry. The operations are fixed-capacity and allocation-free. Only `Healthy` or `Degraded` host health permits native lease attachment or validation; every other health, including `Starting`, rejects presentation and retires active leases. `NO_NATIVE_SURFACE`, `SHELL_OWNS_PRESENTATION`, and `STATIC_WALLPAPER_ONLY` each deny native lease attachment and presentation. The first two may select `ShellOwnedFrameGlyph` only when its independent `ShellFrameGlyphPresenter` capability is available, and that shell-owned route is not a `SurfaceLease`. `STATIC_WALLPAPER_ONLY` forbids live routes; static wallpaper is selected only when its capability is available. Recovery never reactivates retired leases, and requires a new attachment. Native handles remain private to the adapter; stale leases fail after retirement/recreation even if the operating system reuses a handle.

The WPH-001 contract and deterministic lifecycle model are portable. WND-002 adds an experimental Windows `WindowsHost` implementation that reports the session-lock feed and a low-confidence wallpaper-surface capability after structural checks; it does not establish support for any named OS/session/GPU tuple. Below-icon placement, focus preservation, Win+D, Explorer restart/recovery, icon interaction, and application-level Stop remain unverified or unavailable. No Linux or macOS adapter is included.

INT-001 adds a portable bounded `PointerInteraction` reducer and wires the Windows desktop GUI to the consent-gated WND-003 observer. Global observation remains disabled until the UI action explicitly labeled passive pointer position and mouse-button observation; revocation stops the observer and clears retained interaction state. The Windows adapter's per-instance display IDs are not used for output lookup: absolute physical desktop coordinates are routed through the current MON-001 topology and generation-checked `OutputTransform`. Missing/stale points fail closed. Synthetic `PreviewOnly` input remains usable with global observation denied and is distinguished from observer input. This is an experimental interaction path, not a native support claim.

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
