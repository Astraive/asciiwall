# Desktop application information architecture

## Primary navigation

Library contains installed packages, user imports, favorites, tags, compatibility filters, and optional online catalog. Editor contains preview, source/conversion, style, scene/effects, interaction, transitions, and export. Displays contains assignments, mirror/span/sync, scale diagnostics, and per-output status. Settings contains performance/power, permissions, storage, accessibility, startup, and advanced diagnostics.

Keep ordinary users on sensible presets while making detailed controls searchable. A large settings surface is useful only if the current effective behavior is explainable.

## Persistent status

Show the selected output, active package/version, playback state, effective FPS/profile, pause reasons, missing capabilities, and unsaved changes. Do not use a green 'running' label when the host is in preview-only mode or a static fallback.

The system tray/menu bar offers Open, Pause/Resume, Next local playlist entry where supported, Display assignments, Refresh/Repair, and Quit. Tray availability is platform-dependent; relaunching the executable must always reopen controls, even on tray-less desktops. [S51](../research/source-register.md#s51)

## Main flows

First launch: explain local operation; choose a built-in safe scene; preview; select display; Apply. No account, network permission, global-input prompt, or library download is required.

Advanced reactive flow: choose an effect; see its needed capability and scope; preview with local synthetic input; explicitly enable observation where supported; apply. Permission denial leaves the rest of the app usable.

Import flow: inspect; validate; add to library; optionally open editor; Apply separately. Export flow: resolve assets; review rights/size/privacy; choose destination; package and revalidate.

## Error design

Separate invalid media, unsupported capability, missing file, denied permission, decoder crash, graphics failure, and package conflict. Each message includes a safe short explanation and one useful action. Avoid raw native stack traces in the main interface.

Show progress for long work with cancel. Progress is phase-based when exact duration is unknown; never fabricate a percentage from an untrusted media duration. Keep the last valid wallpaper while a candidate loads.

## Navigation and state

Closing a panel preserves a draft only after explaining that it is not applied. Switching output in the editor should prompt to save/discard an unsaved assignment draft, not apply it to the next output accidentally. Keyboard shortcuts have visible labels and never require global keyboard monitoring.

No remote webview is required. The selected UI stack is native Rust egui with explicit accessibility testing; use shared engine previews rather than a separate web-only ASCII renderer.

## Implementation status (UIX-006)

`crates/ascii-ui` contains portable view models for the Settings, Editor-inspector and Displays pages; there is no native egui rendering or desktop app binding yet, and no manual walkthrough on a named host has been run. Verified by `cargo test -p ascii-ui --test editor_model -- --nocapture` on the Windows development host (9 tests; macOS and Linux runs are deferred by user decision):

- **Settings sections.** Every descriptor of the composed registry (172 keys in the test) appears exactly once, grouped into performance/power, permissions, storage, accessibility, startup, diagnostics and interface, plus Displays, Editor and a "planned for later releases" group. Each control explains source, requested and effective values, the overriding rule and the missing capability.
- **Per-control capability limits.** A control whose descriptor needs an unavailable feature names that feature, its state, confidence and scope (for example `battery-state` unsupported, high confidence, this user session). Other controls stay editable; one missing observer does not gray out the page.
- **Reactive flow.** `ReactiveFlow` explains the needed capability, previews from deterministic synthetic input in every permission state, and offers a grant only when the host reports the feature as needing permission. Only an accepted, single-use confirmation emits `UiCommand::Run(SideEffect::ObserverGrant)`. Denied, unsupported and unknown features never offer a grant, and navigation and editing keep working after a denial.
- **Package suggestions.** `screen_package_suggestions` accepts only portable (P) values. App rules, output assignment, autostart, network, consent and storage policy are rejected before any layer is built.
- **Enforced and later controls.** `privacy.crash-upload = false` and `power.pause-on-lock = true` are shown read-only as enforced v1 policy, not as opt-out switches. Audio, CPU signal and playlist controls are planning-only, and edits to them are refused.
- **Separate side effects.** Observer grants and revocation, autostart, network, cache clear, factory reset and diagnostic export each need their own confirmation and are never part of the draft, undo or reset. A full diagnostic export needs fresh consent each time, because confirmations are single use and a new request supersedes an older one.
- **Displays.** Independent, mirror, span and synchronized modes each have their own explanation. The host-reported and manual diagnostic scale is shown apart from the UI scale. An assignment to a disconnected or unknown output is listed as unresolved together with the disconnect policy, and is never applied to a different output. Apply targets must be connected outputs.
- **App rules.** These are editable only through runtime-supplied `AppRuleDescriptor`s with declared all-output or per-output scope and visibility confidence. The runtime currently supplies none, so the UI states that no app rules are supported and does not claim platform support. Labels with control characters are refused, and the UI never handles window titles or screenshots.
- **Portable data.** `portable_values` keeps only P-scope values, so display, app-rule, application and session data never enter exports.

Not verified: native rendering and accessibility of these controls, real host capability mapping from `ascii-platform`, and the manual consent walkthrough named in the UIX-006 test plan.
