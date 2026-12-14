# UX and accessibility scenarios EC-116 to EC-120 [QA-124]

Procedure and receipt index for `docs/quality/edge-case-matrix.md` ("UX and
accessibility"). Evidence records follow `tests/evidence/evidence-record.schema.json`
and `docs/quality/acceptance-criteria.md` ("Evidence policy").

## Status

| ID | Level | Outcome | Receipt |
| --- | --- | --- | --- |
| EC-116 | native-manual | NOT RUN | `tests/evidence/qa-124/ec-116.json` |
| EC-117 | native-manual | NOT RUN | `tests/evidence/qa-124/ec-117.json` |
| EC-118 | native-manual | NOT RUN | `tests/evidence/qa-124/ec-118.json` |
| EC-119 | integration (automated, plan-level) | pass | `tests/evidence/qa-124/ec-119.json` |
| EC-120 | native-manual | NOT RUN (automated support: pass) | `tests/evidence/qa-124/ec-120.json` |

Model-level automated coverage now exists for EC-116, EC-117 and EC-118 (portable
`ascii-ui` models, no native window). It is supporting evidence only: the rows above stay
NOT RUN until the native procedures below are executed on a named claimed-support Windows
host with a reviewer. The REL-003 uninstaller now exists and EC-120 has automated
end-to-end support (see below), which is likewise not the native receipt.

| ID | Model | Command | Result |
| --- | --- | --- | --- |
| EC-116 | `ascii_ui::gallery::Gallery` | `cargo test -p ascii-ui --test ux_scenarios ec_116 -- --nocapture` | pass: 1000 animated entries drawn still by default; at most 4 still decodes in flight and 32 decodes for a 24-entry screen; scrolling cancels off-screen decodes; motion refused while preview motion is off; when opted in, one bounded preview (12 fps, 5000 ms) at a time, stopped by reduced motion or scrolling |
| EC-117 | `ascii_ui::reaction::ReactionStatus` | `cargo test -p ascii-ui --test ux_scenarios ec_117 -- --nocapture` | pass: pointer reaction requested `attract` (package) shown with effective `none`, rule `uix.reaction.pointer-position` and the missing capability; request kept; no grant offered when unsupported, a separate grant when permission is required; Apply still emitted |
| EC-118 | `ascii_ui::editor::EditorPanel` over `EditorModel` | `cargo test -p ascii-ui --test editor_model panel_switch -- --nocapture` | pass: the switch prompt offers Apply then switch / Discard / Keep as draft / Stay, Apply is blocked while it is open, Apply then switch targets only the draft's own output through the WPH-002 transaction, Keep as draft never applies |

The native scenarios need a named claimed-support Windows host and reviewer, which this run
does not have, and the desktop application does not host these models yet. `not-run` receipts are never a pass. EC-119 passes only at the plan level:
`tests/quality/ux_accessibility.rs` executes the `remove_managed_library` plan against a real
temporary tree and shows the referenced original stays byte-identical; there is no gallery
"delete entry" action to drive yet. P0 loss/escape cannot be waived. macOS/Linux variants are
deferred by user decision.

Run: `cargo test -p ascii-runtime --test ux_accessibility -- --nocapture`. The test prints
one `QA-124 receipt` line with the fixture SHA-256. Receipt hashes: `source_hash` is the
SHA-256 of `tests/quality/ux_accessibility.rs` (EC-119) or of this file (others);
`binary_hash` is the test executable (EC-119) or of empty input (others); `fixture_hash` is
the printed digest (EC-119) or of empty input (others).

## Scenarios

### EC-116 (P1) Many animated gallery entries
Procedure `QA124-EC116`. Populate the gallery with 200+ synthetic animated entries on a
named Windows host. Require static thumbnails by default and bounded preview work (record
CPU/memory and decoder counts with the gallery idle, scrolling and with one preview hovered).

### EC-117 (P1) Unsupported optional reaction
Procedure `QA124-EC117`. Request a reaction the host cannot provide (no observation feed).
Require the UI to show requested and effective state separately with one explanation, and
no repeated permission prompt. Related policy: `ascii-platform` `reaction_scope`.

### EC-118 (P1) Unsaved draft then switch output
Procedure `QA124-EC118`. Edit a draft on output A without saving, then switch to output B.
Require a save/discard prompt and that nothing is applied to the wrong output; check the
draft on A is either saved or explicitly discarded.

### EC-119 (P0) Delete managed entry referencing original media
Automated plan-level pass (above). Native follow-up: delete a managed gallery entry that
references an original outside the library and confirm the original file hash is unchanged.

### EC-120 (P0) Uninstall with active wallpaper/autostart
Procedure `QA124-EC120`. Install, set an active wallpaper and enable autostart, then
uninstall. Require owned surfaces and startup entries removed, the desktop restored, and
explicit separate keep/remove choices for settings, library and cache. Supporting
plan-level test `ec_120_support_uninstall_plan_requires_explicit_retention_choices` checks only
that choices default to keep and startup removal is planned. Automated end-to-end support
(REL-003): `cargo test -p asciiwall-windows --test setup_lifecycle` installs the real
`asciiwall-setup.exe` with consented association and autostart into a temporary root and a
private registry hive, starts a process from the install root, and uninstalls: the running
process is stopped, owned startup/association/uninstall entries are removed (a replaced
association is restored, a taken-over startup entry is left), cache is removed only because it was
chosen, settings are kept, and the uninstaller never sets a wallpaper. A crash variant passes too.
This is supporting evidence, not the native receipt: a named Windows host with a real active
wallpaper changed externally and a reviewer is still required, so EC-120 stays NOT RUN.
