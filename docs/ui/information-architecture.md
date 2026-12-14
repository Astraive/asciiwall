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

## Typed Settings page controls (CFG-010 to CFG-016)

`ascii_ui::settings_page` (`crates/ascii-ui/src/settings_page.rs`) is the registry-driven Settings page model. `SettingsPage` reads the standard registry, the `SettingsController`'s published snapshot, this session's `S`-scope values and the host capability facts, and builds one `SettingsField` per descriptor for the seven families `display.*` (CFG-010), `performance.*`/`power.*`/`visibility.*` (CFG-011), `accessibility.*`/`ui.*` (CFG-012), `storage.*`/`library.*` (CFG-013), `startup.*`/`recovery.*`/`diagnostics.*` (CFG-014), `export.*` (CFG-015) and `audio.*`/`signals.*`/`playlist.*` (CFG-016), 82 keys in total. Behaviour verified by `cargo test -p ascii-ui --test settings_page -- --nocapture` (15 tests against the real controller in a temporary directory; each prints `CFG-0xx receipt` lines):

- **Every field** has a human label (machine keys never appear as labels), the control kind with exact bounds or options or text limit, a unit for every numeric value, the source-owned default with a default marker, what Reset would expose (default or a lower layer), requested value with its source, effective value with the overriding reason, rule and missing capability, and where the value is kept: `O` values are saved for this display only, `A` values on this computer only, `S` values for this session only; none of these families is exportable (only `P` is).
- **Explanations without altering requests.** Capability-limited controls (battery, lock, window state and rectangles) name the feature, state, scope and confidence and keep the request; the effective value comes from the CFG-011 policy fallback. Enforced policy (`power.pause-on-lock`), later-release controls and separate confirmed actions (`startup.autostart`, `library.online-catalog`) are read-only with their reason. Values that have no effect in the current combination say so: manual scale in automatic output-scale mode, battery FPS unless the battery policy is `reduce`, coverage thresholds and delays while pause-when-covered is off, preview debounce while auto-update is off, watch debounce while watching is off, and the recovery window while max retries is 0.
- **Domain notes.** Each field carries the domain facts the settings reference requires next to it, for example that mirror/span are never inferred from equal resolution, that safe margin is explicit clipping and not a guessed taskbar, that a missing battery sensor is unknown rather than zero, the effective UI language with a visible fallback, the close behaviour on a desktop with or without a tray, that import never activates a wallpaper by itself, and that export settings never change the live grid or frame rate.
- **Editing.** Typed entry is parsed for every kind with bounds, options, length and control-character checks; sliders share the editor's keyboard semantics (arrows, Page Up/Down, Home/End clamped to the bounds). Values that are invalid on their own are refused; cross-field problems (resume threshold not below covered threshold) are staged and flagged on both fields so a pair can be edited one value at a time, and Commit is refused until they agree.
- **Commit.** All persistent changes go to `SettingsController::apply_batch` as one batch with the expected revision. A stale revision shows a conflict with the current revision and keeps the draft; nothing is written until the user chooses Reload or Keep my edits. Writer failures (external modification on disk, read-only future schema) change neither the published snapshot, the session values nor the draft. `S` values change in memory only after the batch succeeds and never reach the file. Restart-class changes (`performance.cpu-workers`) are reported in the receipt.
- **Accessibility metadata.** `SettingsField::access_nodes` gives each control a node with name (label and unit), role, current value, bounds, description and focus order, a typed numeric entry for sliders and a Reset button; disabled controls carry their reason as help, and default/changed/pending markers are stated in text. `UiAccessibilityModel::validate` is empty for all 82 keys (198 nodes) with capabilities available, unknown and denied.

Not implemented or not verified: native rendering of these fields, a real screen reader, the desktop application binding (it does not host `SettingsPage` yet) and the runtime consumers of these values (display hot-plug and missing-source handling, power and visibility observers, cache/watcher/log rotation, autostart registration, crash-loop restore, export encoders). Those belong to their own tickets.

## Implementation status (UIX-001)

`crates/ascii-ui` now holds portable models for the application shell. They are not yet bound to a native window: the Windows desktop binary (`asciiwall-desktop`) still uses its own Win32 control window and does not depend on `ascii-ui`. Verified by `cargo test -p ascii-ui --test editor_model shell -- --nocapture` on the Windows development host (11 tests in `crates/ascii-ui/tests/editor_model/shell.rs`; macOS and Linux runs are deferred by user decision):

- **Navigation and keyboard.** `shell::Shell` exposes Library, Editor, Displays and Settings with the subareas listed under "Primary navigation" (the online catalog is marked optional and off until enabled). Tab and Shift+Tab cycle through the four navigation entries, settings search, the persistent status and the page content; Enter activates a navigation entry; Ctrl+1 to Ctrl+4 and Ctrl+F are visible window-local shortcuts. `ShortcutScope` has only a focused-window scope, so no shortcut needs global keyboard monitoring.
- **Searchable settings.** `Inspector::search` matches key segments and section titles (case-insensitive, all terms must match). Results are ordinary controls that still explain source, requested and effective values. The search text is bounded and typing a query opens Settings.
- **Truthful status.** `status::StatusModel` shows display, content and version, playback, measured frame rate and profile, pause reasons, missing capabilities, a candidate being prepared and the editor's unsaved draft. Only controller reports change it; an Apply request does not, and an older report cannot replace a newer one. The "Running live" tone requires a live host surface that is playing with no pause reason. Preview-only, static-fallback and unavailable hosts have their own wording and report 0 fps. While a candidate prepares, the status names the current content as staying on screen.
- **Offline first run.** `first_run::FirstRun` explains local operation, preselects a built-in scene that needs no capability (particles, starfield, wave, noise), previews it, lets the user choose a display and applies. It drives `EditorModel::dispatch`, and the test checks that only preview and single-output Apply commands are emitted: no side effect, observer grant, network, account or download. It finishes as live only after the controller commits and reports a live, playing surface; otherwise it ends as saved-but-not-live or as a categorized failure.
- **Tray, close and relaunch.** The tray menu exists only when the host reports a tray: Open, Pause/Resume (label follows the controller's reported pause, disabled without a report), Next playlist entry (only when the controller reports a local playlist that supports it), Display assignments, Refresh and repair, Quit. Closing the controls follows the close behaviour: keep running explains how to reopen (from the tray, or by starting AsciiWall again on tray-less desktops) and quit explains that the wallpaper stops. A dirty draft is retained through the editor's `ClosePanel` and explained as not applied. Relaunch always returns `ShowControls`.
- **Errors.** `errors::ErrorCategory` separates invalid media, unsupported capability, missing file, denied permission, decoder crash, graphics failure and package conflict, each with its own short explanation and one action. Native text such as a panic message or backtrace is sanitized, cut to its first line and bounded, and kept only for the diagnostics view. Controller Apply failures map to these categories.
- **Progress.** `progress::LongTask` reports "Step n of m" phases with Cancel. A percentage exists only for counts the application measured itself (local items or local file bytes); there is no way to build one from a media duration. Cancel is emitted once and later reports are ignored.

Not verified: native rendering and accessibility-tool traversal of these models, the desktop binary's use of them (tray icon, close behaviour, single-instance relaunch), and the manual offline clean-profile walkthrough on a named host from the UIX-001 test plan.
