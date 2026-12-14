# Accessibility, motion, and localization

## Accessibility is a release gate

Every control needs an accessible name, role, current value, bounds, focus order, and keyboard operation. The settings app is a Tauri 2 app whose WebView2 exposes semantic HTML and ARIA through UI Automation ([ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md), [app design accessibility plan](app-design.md#accessibility-plan)); that integration does not establish that this application works with screen readers without testing. (The earlier plan named egui, whose accessibility notes remain the cited source below.) [S49](../research/source-register.md#s49) Test the selected version and platform combinations with real assistive technology.

Provide a nonanimated list view of the library, keyboard-navigable settings, visible focus, scalable text, high-contrast UI, and numeric alternatives to sliders. Color must not be the only signal for success, incompatibility, or an unsaved change.

## Motion policy

Respect system reduced-motion where available and allow an explicit override. macOS exposes a reduced-motion preference. [S48](../research/source-register.md#s48) Replace spatial/glitch/flash transitions with fade or immediate changes. Disable auto-playing gallery thumbnails by default; a library of dozens of simultaneous animations is wasteful and distracting.

Offer one action to pause all wallpapers and a safe startup mode. A wallpaper package cannot turn reduced-motion off. Avoid medical claims about photosensitivity; use conservative design and test guidance instead.

## Text and Unicode

UI localization is separate from the engine's single-cell glyph support. The interface can support translated/RTL text while the wallpaper's v1 custom charset still restricts unsupported combining, bidi-control, and multi-cell glyph sequences. Do not equate 'Unicode font' with full shaping support.

Use translation keys, parameterized messages, localized numbers/dates, and plural forms. Keep machine-readable CLI/JSON identifiers stable in English-like kebab/dotted keys; human-facing messages can be translated. User-created names remain Unicode text with display-length and control-character validation.

## Display scaling

UI scale and wallpaper cell density are independent. Moving the editor between monitors should update control scaling without changing the active wallpaper grid. Test large text, narrow windows, long translated labels, 200 percent scale, and keyboard-only operation.

## Privacy and previews

Screen-reader announcements should not expose hidden local file paths or window titles. Preview tools describing pointer/window effects use generic sample rectangles. Diagnostics can explain missing permission without pressuring the user to grant it.

## Acceptance tests

Keyboard-only import/apply/pause/export, screen-reader control values, no focus trap in modal dialogs, reduced-motion toggled while a transition runs, high-contrast theme, long translations, and error-message announcements. These are planned tests, not completed accessibility certification.

## Implementation status (ACC-002)

Implemented as pure models in `crates/ascii-ui/src/access_policy.rs`, exercised by `cargo test -p ascii-ui --test access_policy_model`:

- Reduced motion and high contrast resolve `system`/`on`/`off` with explicit user override over the system signal; an unavailable system signal is reported as "not reported, treated as off", never as support. Requested and effective values and the reason are kept side by side. Packages cannot set any `accessibility.*` key (the resolver rejects it).
- Reduced motion replaces every transition with an immediate switch (matching the `ascii-config` policy constraints); with only flashes disabled, glitch becomes a fade. A running transition re-reads the policy on every tick, so a mid-transition toggle ends or replaces it without a stale spatial or glitch frame; the original request is not modified.
- One pause-all control (labelled Pause/Resume, tab stop, `SetUserPaused`) and safe-startup commands (start paused, reduced motion forced for the session, preview motion held off). Thumbnails are static unless `accessibility.preview-motion` is effective and the user opts in per item, bounded to one preview at 12 fps and 5 seconds. Preview rectangles stay generic.
- Control state cues (text plus a distinct shape marker, thicker outlines in high contrast, disabled help always visible) so status and focus are never colour-only; contrast combines with light, dark and system themes and never touches artwork settings.
- UI scale is `accessibility.ui-scale` times the monitor factor and has no input to the wallpaper grid; tests show grid and all other effective settings are identical across UI scales. A layout planner keeps Apply and Cancel pinned (row, then stacked, then overflow menu) at 200 percent and narrow widths, or returns an error rather than clipping.

Desktop binding: the `asciiwall-desktop` Settings, Editor and Gallery windows apply this policy natively. OS high contrast and client-area animation (reduced motion) are probed, size is `accessibility.ui-scale` times the per-monitor DPI with relayout on `WM_DPICHANGED`, and Gallery thumbnails are still by default. See "Desktop pages" in `docs/ui/information-architecture.md`; covered by `desktop_ui::native_tests::page_relayouts_at_200_percent_without_overlap_or_clipping` and `desktop_ui::tests::environment_follows_explicit_high_contrast_system_theme_and_ui_scale`.

Not verified: real assistive-technology (screen reader) behavior, high-contrast rendering on a named host, and the mixed-DPI monitor walkthrough with video or state receipts. The `tests/platform/accessibility.md` walkthrough is a not-run procedure. macOS and Linux are deferred by user decision.

## Implementation status (ACC-001)

Implemented as a pure model in `crates/ascii-ui/src/accessibility/model.rs`, exercised by `cargo test -p ascii-ui --test accessibility_model`:

- `UiAccessibilityModel::validate()` returns `AccessibilityIssue`s for a missing or blank name, missing or wrong role, missing value, missing or invalid bounds (sliders and numeric entries), missing or duplicate focus order, missing keyboard operation for the control class, disabled controls without help, colour-only state, and paths or registered window titles in any accessible text. Tests remove each field for every control class and expect the matching issue.
- `from_controls` builds nodes for every settings control (label carries the unit, value carries the unit and state); each slider also gets a typed numeric entry. `shell()` covers navigation, search and status with the focused-window-only shortcut labels (no global keyboard monitor). `workflow()` declares the library list (nonanimated), filter, import, preview, Apply, pause-all, stop and export controls plus conflict, error and confirm dialogs; `flow_gaps()` reports any missing step.
- `FocusManager` models the modal lifecycle: Tab is confined to the top modal only while it is open, nested modals unwind one level per dismissal, and focus returns to the invoker. Dismissal always works at runtime; a modal declared without Escape/Cancel, a focus-restore target or a parent is a validation issue.
- Helpers for announcements: `exposes_private_text`/`safe_announcement`, `sample_rectangle_description` (generic rectangles) and `neutral_denial_message` (no pressure to grant).

Desktop binding: the `asciiwall-desktop` pages validate every plan with this model before showing it. They create standard Win32 controls in model focus order, and `desktop_ui::native_tests::settings_window_tab_order_names_and_roles_match_the_model` reads the tab order and the MSAA name and role back through `AccessibleObjectFromWindow`.

Not verified: no keyboard-only native run by a person, screen-reader transcript or visible-focus capture exists, and the "Native keyboard-only" and "AT transcript" acceptance items remain open (see `tests/platform/accessibility.md`). macOS and Linux are deferred by user decision.

## Implementation status (ACC-004)

The H04 gate is defined in `tests/platform/accessibility.md`: an environment manifest, a combination table (`win-nvda`, `mac-voiceover`, `linux-orca`) and twelve scenarios (`H04-*`) that must each be recorded with real assistive technology. A claim for a combination requires a receipt at `tests/evidence/acc-004/<combination-id>/receipt.json`; the test `native_claims_require_receipts` rejects a verified status without one.

Not verified: no NVDA run has been performed and no receipt exists, so no native accessibility claim is made for any platform. macOS/VoiceOver and Linux/Orca are deferred by user decision. The ACC-004 ticket stays open until Windows/NVDA receipts exist.
