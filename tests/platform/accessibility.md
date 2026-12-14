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

# H04 native assistive-technology matrix [ACC-004]

Release gate for any native accessibility claim. Model and unit results above are supporting
evidence only. Scope is Windows (NVDA) plus portable crates; the macOS/VoiceOver and Linux/Orca
rows are deferred by user decision and stay NOT VERIFIED.

## Claim rule

A platform accessibility claim is allowed only when a receipt for that exact combination exists
under `tests/evidence/acc-004/<combination-id>/receipt.json` with every scenario below marked
`pass`, or when an explicit narrowed support limitation is approved and linked in the receipt.
Failed, unavailable and not-run environments are recorded as such; an unavailable environment is
`not-verified`, never a green pass. Compile-only, headless and model runs never substitute for
the native run. No blocking accessibility defect may be certified away: list each open defect
by issue number in the receipt.

## Environment manifest (one per combination)

Record: combination id; app source revision (git SHA); egui and accesskit versions; OS name and
build; display configuration (monitor count, scale per monitor, high-contrast and reduced-motion
OS settings); AT product and version; fixture ids with SHA-256 hashes; tester and date. Never
include machine paths, window titles or private media in a receipt.

## Combinations

| Id | Host | AT | Status |
| --- | --- | --- | --- |
| `win-nvda` | Windows 11 x64 | NVDA | NOT VERIFIED (not run) |
| `mac-voiceover` | macOS | VoiceOver | NOT VERIFIED (deferred by user decision) |
| `linux-orca` | Named Linux desktop/compositor | Orca | NOT VERIFIED (deferred by user decision) |

## Scenarios (record result `pass`, `fail`, `unavailable` or `not-run` per step)

| Id | Scenario | Observe with the real AT |
| --- | --- | --- |
| `H04-KEYBOARD-FLOW` | Keyboard-only import, preview, apply, pause, export | Every step reachable without a pointer; visible focus throughout |
| `H04-CONTROL-SEMANTICS` | Focus each control incl. sliders | Name, role, current value and bounds announced |
| `H04-NUMERIC-ENTRY` | Numeric entry alternative to each slider | Typed value announced and applied |
| `H04-LIBRARY-LIST` | Nonanimated library list | No animation by default; items announced |
| `H04-MODAL-FOCUS` | Open modal, Escape, return | Focus enters modal, no trap, returns to invoker |
| `H04-STATUS-ERRORS` | Trigger error and status changes | Announcements heard; no paths or window titles spoken |
| `H04-REDUCED-MOTION` | Toggle reduced motion mid-transition | Immediate switch, no stale spatial frame |
| `H04-PAUSE-SAFE-START` | Pause-all and safe startup | Paused state announced; startup paused |
| `H04-HIGH-CONTRAST` | High-contrast theme | State not colour-only; focus visible |
| `H04-SCALING` | Large text, narrow window, 200 percent scale, mixed-DPI editor move | No clipped Apply/Cancel; wallpaper grid unchanged |
| `H04-LOCALE` | Long translations (`en-XA`), RTL (`ar`) | Labels readable; focus order logical |
| `H04-CHARSET` | Unicode UI text versus restricted wallpaper charset | UI text intact; artwork limits explained |

## Harness

The native harness is ignored/feature-gated and not run in CI; follow the table manually on the
named host and attach the AT announcement transcript plus a focus capture per scenario. The
repository check `native_claims_require_receipts` (in
`crates/ascii-ui/tests/accessibility_model.rs`) fails if this file or the UI docs claim a verified
combination without a receipt file.

## Current status

No NVDA run has been performed; no receipt exists. Every combination is NOT VERIFIED and no
native accessibility claim is made.
