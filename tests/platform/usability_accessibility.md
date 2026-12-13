# Usability and accessibility scenarios EC-111 to EC-115 [QA-123]

Native manual procedure index for the "UX and accessibility" scenarios EC-111 to EC-115 in
`docs/quality/edge-case-matrix.md`. Evidence records follow
`tests/evidence/evidence-record.schema.json` and `docs/quality/acceptance-criteria.md`
("Evidence policy").

## Status

No scenario has been executed and no receipt exists under `tests/evidence/`. This file is the
procedure only: the Windows UI surfaces involved are not on `main` and no named
claimed-support host or reviewer was available. Every scenario below is NOT RUN, which is never
a pass. The QA-002 corpus map points EC-111 to EC-115 here so the scenario has a real script
owner; that mapping is a coverage index, not execution. Scope is Windows plus portable
crates; macOS and Linux variants are deferred by user decision.

## Scenarios

### EC-111 (P1) Keyboard-only first run and stop
Procedure `QA123-EC111`. On a named Windows host, complete first run, start a wallpaper, then
stop it using only the keyboard. Require every essential flow to work without a pointer and
focus to stay visible throughout.

### EC-112 (P1) Screen reader on advanced control
Procedure `QA123-EC112`. With a named screen reader, focus each advanced control. Require
name, role, value and bounds to be announced. Record the reader name and version.

### EC-113 (P1) Reduced motion enabled mid-animation
Procedure `QA123-EC113`. Enable the OS reduced-motion setting while an animated scene runs.
Require an immediate switch to the safe reduced behavior without restarting the scene.

### EC-114 (P1) Long translated labels and RTL UI
Procedure `QA123-EC114`. Run the UI with pseudo-localized long labels and an RTL locale.
Require no clipped mandatory controls and a correct reading and focus order.

### EC-115 (P1) UI scale large on small monitor
Procedure `QA123-EC115`. Set the largest UI scale on the smallest supported monitor. Require
a scrollable, usable layout with a visible focus indicator.
