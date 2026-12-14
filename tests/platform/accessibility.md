# Localization and accessibility text model [ACC-003]

Evidence index for `docs/ui/accessibility-and-localization.md` ("Text and Unicode", "Display
scaling", "Privacy and previews"). Scope: Windows and portable crates; macOS/Linux deferred by
user decision.

## Implemented and verified (automated)

`cargo test -p ascii-ui --test accessibility_model -- --nocapture` (8 tests) exercises
`ascii_ui::locale` and `ascii_ui::accessibility`:

- Message keys (`MessageKey::id`, dotted English identifiers) are stable and unique; only human
  text is localized (`en`, `de`, `ar` fixtures and the `en-XA` pseudo-locale).
- Plural forms (English/German one-other, Arabic six categories), grouped numbers, decimals and
  dates per locale, including Arabic-Indic digits.
- `ui.language` resolution via `ascii_config::resolve_language`: unsupported or unsupported-system
  locales fall back to `en` with a visible notice; the request is never rewritten, the effective
  locale is always supported, and malformed tags are rejected by settings validation.
- User names (`validate_name`): Unicode incl. RTL accepted; control and bidi-format characters,
  empty and over-64-character names are rejected and the input is not modified. Names are only
  ever template values (single-pass substitution), never keys, paths or markup.
- Announcement and error templates accept only `ValidName` and locale-tag arguments; there is no
  path or window-title argument.
- `wrap_label`/`effective_columns` keep long, pseudo-localized and RTL labels fully readable at
  narrow width and 200 percent scale; `visual_index` keeps focus order logical under RTL.
- `explain_artwork_glyph` explains v1 artwork limits without restricting translated UI text.

## ACC-001 model checks (automated)

`cargo test -p ascii-ui --test accessibility_model -- --nocapture` also runs the `semantics::*` tests
(17 tests total): `UiAccessibilityModel::validate` detects removed name/role/value/bounds/focus/keyboard
metadata per control class, colour-only state, disabled controls without help and paths/window titles in
accessible text; `FocusManager` shows a modal traps focus only while open and restores the invoker. This is
model completeness, not screen-reader certification.

## Not verified (draft)

| Item | Status |
| --- | --- |
| Native keyboard-only import/edit/apply/export at 200 percent and narrow width (ACC-001 receipt) | NOT RUN |
| Screen-reader transcript of missing-file, denied-observer and sample-rectangle flows | NOT RUN |
| Binding of the model to the egui accessibility tree | Not landed |
| Screen-reader announcement transcript and host captures | NOT RUN |
| Complete translations; the catalogs are small in-source fixtures | Draft |
| Wiring of the catalog into the native front end | Not landed |

No assistive-technology or host-capture evidence exists; none is claimed.
