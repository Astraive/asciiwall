# Permissions and privacy by capability

## Principle

Rendering a wallpaper, observing pointer events, reading window rectangles, playing sound, analyzing a chosen audio file, and capturing system audio are separate capabilities. Do not ask for all permissions at first launch. Granting one does not authorize the others.

| Feature | Needed information | Default | Failure behavior |
|---|---|---|---|
| Image/video wallpaper | User-selected local files | Enabled after selection | Explain inaccessible/moved source |
| Pointer attraction | Current pointer position | Off until enabled | Disable reaction only |
| Click ripple | Passive button event and position | Off until enabled | No synthetic replay/capture |
| Window avoidance | Bounds/state, not content | Off until enabled | Disable or fade obstacles |
| Fullscreen pause | Relevant output/window state | Best effort | Configurable conservative fallback |
| File-audio reaction | Chosen audio samples | Later opt-in | Silent visuals continue |
| System audio or microphone | Protected capture stream | Out of v1 baseline | No automatic permission prompt |
| Online catalog | Explicit HTTP download | Off by default | Local library remains available |

## Scope and disclosure

The settings panel shows what is observed, where it is processed, and how to turn it off. Transient cursor/window state stays in memory. Logs contain capabilities and error codes, not coordinates, window titles, document paths, or media contents by default.

On Windows and X11, an API may be technically accessible without a system prompt. That does not remove the need for an application-level consent switch. On macOS, exact permission requirements depend on API/event type and OS version; verify rather than using one blanket permission label. [S11](../research/source-register.md#s11) [S12](../research/source-register.md#s12) On Wayland, absent protocol support is not fixed by repeatedly asking for consent. [S15](../research/source-register.md#s15) [S16](../research/source-register.md#s16)

## Revocation

Changing a permission toggle immediately unsubscribes the feed and clears recent input/window history. OS-level revocation updates the capability state. The UI must not silently retain a granted indicator after the OS rejects calls.

Wallpaper packages may declare optional needs and recommended fallbacks; they cannot grant permissions, enable networking, change autostart, or install a shell extension. Import never initiates an authorization prompt. Applying a package explains optional features before the user elects to enable them.

## Data minimization

No screenshots or OCR are required for window-aware effects. No keystrokes, clipboard, browser history, installed-app inventory, or analytics identifier. Diagnostics exports are previewable and redacted, with full paths available only through a separate explicit action.

A local-only claim is tested with network denied for import, conversion, playback, settings, and export. Dependency behavior and FFmpeg protocols must be included in that test; the absence of an HTTP client in the UI alone does not prove offline operation. [S32](../research/source-register.md#s32)

## Implementation status (INT-005)

Portable enforcement lives in `crates/ascii-platform/src/consent.rs` and `crates/ascii-runtime/src/privacy.rs`; it is verified on the Windows development host and with synthetic fixtures only. macOS and Linux behavior is deferred by user decision and is not claimed.

- `ConsentGate` keeps application consent separate from the OS grant. A feed is effective only when the user requested it, the OS/protocol state allows it, the session is unlocked and the host is healthy; the UI indicator follows the effective state. Pointer position, pointer buttons, window rectangles, window state, file-audio analysis, audio capture and the online catalog are separate switches, all off by default.
- Turning a switch off, an OS denial or revocation, a session lock, or an unhealthy host returns a `ConsentTransition` naming the feeds to unsubscribe, clears only those feeds' transient history, and discards queued private events (including events observed before a re-enable). Other features and wallpaper rendering continue.
- `ConsentGate::take_os_prompt` yields at most one prompt per feature, only after the user enabled it while the OS requires a prompt. Denied, revoked and unsupported (for example missing Wayland protocol) states never prompt again. Import, apply and rendering never call it.
- `plan_apply_disclosure` lists a package's declared optional needs; the result always states that nothing is granted, no network/autostart/extension change is made and no OS prompt is shown.
- `DiagnosticsReport` redacts coordinates, window titles, document paths and media content in previews and default exports. Paths are exported only with a separate `PathInclusionAck`; coordinates, titles and media content are never exportable. `scan_for_sensitive` is the fixture scan used by tests.
- `require_local_source` refuses network URLs, UNC shares and FFmpeg nested-protocol prefixes for import, conversion, playback, settings and export inputs.

- Windows observer wiring: `WindowsObserverConsent::from_consent` derives the native grants from the gate's effective features (pointer position or buttons start Raw Input, window rectangles or state start window metadata, and desktop-click classification needs both buttons and rectangles). `WindowsObserver::start_consented` returns no observer when nothing is effective. `poll_consented` filters each polled batch through `ConsentGate::filter_batch`, so disabled or pre-epoch private events are dropped before the loop reads them, and `drain_desktop_clicks_consented` keeps only classifications observed after both features were last enabled. `restart_clock` moves enable epochs into a replacement observer's clock domain.
- Desktop event loop: the app keeps one gate in `InputPolicy`. The pointer switch, click scope, session lock and host health feed it every iteration. When the effective native consent changes, the running observer is revoked and, if anything remains effective, a new one starts with exactly those grants; nothing effective means no observer, hook or Raw Input registration. Reconciliation snapshots pass the same `admits_at` epoch check. The host report lists `pointer-position`, `pointer-buttons` and `window-rectangles` as `granted` or their disabled-reason code, never observed data. Wallpaper playback continues through every revocation.

Known limits: no live OS permission probe or network-traffic capture was run; offline behavior is enforced by source validation and verified with unit tests, not packet inspection.
