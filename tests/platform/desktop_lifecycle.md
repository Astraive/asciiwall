# Desktop lifecycle scenarios EC-046 to EC-050 [QA-110]

This is the native manual procedure and receipt index for the desktop lifecycle
scenarios in `docs/quality/edge-case-matrix.md` ("Desktop lifecycle"). Evidence
records follow `tests/evidence/evidence-record.schema.json` and
`docs/quality/acceptance-criteria.md` ("Evidence policy").

## Status

No scenario has been executed. The Windows host/tray/session integration that
these scenarios exercise (WND-002, PWR-002) is not present on `main`, so each
scenario has a `not-run` receipt in `tests/evidence/qa-110/` recording the
absent environment. A `not-run` receipt is never a pass and does not satisfy
the scenario. Scope is Windows plus portable crates; macOS and Linux are
deferred by user decision.

Receipt hash fields: `source_hash` is the SHA-256 of this file at the commit that
produced the receipt; `binary_hash` and `fixture_hash` are the SHA-256 of empty
input (`e3b0c442...b855`) because no binary or fixture was exercised.

## Common procedure

1. Name the claimed-support host (Windows 11 build, session type, GPU/driver).
2. Prepare a synthetic, rights-cleared fixture; record its SHA-256, license and
   source revision. Never use personal media.
3. Capture a baseline (placement, icon visibility, input passthrough, process list).
4. Trigger the condition during an active wallpaper workflow.
5. Verify the required outcome, save a sanitized trace
   (`python scripts/evidence.py sanitize-log`) and record the result with
   `python scripts/evidence.py record` (level `native-manual`, a `procedure_id`).
6. A scenario passes only on its own recorded outcome, never inferred from
   implementation status. P0 file escape, unauthorized observation,
   destructive loss and unrecoverable desktop failures cannot be waived.

## Scenarios

### EC-046 (P0) Fast user switch or remote disconnect
Procedure `QA110-EC046`. With a wallpaper running in session A, fast-switch to
session B (and separately disconnect an RDP session). Require: per-session
isolation (session B never sees or controls A's wallpaper, no capture or input
data crosses sessions) and a bounded pause (pause reason set within the
documented bound, resume after return, no busy decode while inactive).

### EC-047 (P0) App killed during exit transition
Procedure `QA110-EC047`. Start a user-requested stop with an exit animation and
kill the process mid-transition (`taskkill /F`). Require: no promise of the
animation, the native surface and handles disappear safely, the previous
desktop is revealed, no topmost/fullscreen remnant, relaunch recovers.

### EC-048 (P0) GNOME/Plasma extension disabled repeatedly
Procedure `QA110-EC048`. Linux shell extension scenario: out of scope on this
machine (macOS/Linux deferred by user decision). Receipt is `not-run`.

### EC-049 (P1) Unsupported shell/compositor version
Procedure `QA110-EC049`. Windows variant: run on an unsupported/unknown shell
or build and require an explained "unsupported adapter" result with preview and
export still usable. The GNOME/Plasma variant is deferred by user decision.

### EC-050 (P0) Tray unavailable
Procedure `QA110-EC050`. With the notification area unavailable (Explorer not
running or tray icon creation failing), require that relaunching the app or the
CLI can open the controls and stop all wallpapers.

## QA-109 scenarios EC-041 to EC-045

Status: procedures authored; no scenario executed. macOS/Linux variants deferred by user decision.

### QA-109 common setup (EC-041 to EC-045)

- Host: Windows 11 x64 claimed-support host; record OS build, session type, GPU/driver, output count, DPI.
- Fixture: synthetic rights-cleared scene or clip with license, source revision and SHA-256 recorded; no personal media.
- Build under test: record source tree hash, binary SHA-256 and fixture SHA-256.
- Permissions: record the state of every capability used (observation, media, notification).
- Baseline: capture wallpaper visible behind icons, focus owner (foreground window), and `asciiwall` diagnostics before the trigger.
- Output: sanitize the log with `python scripts/evidence.py sanitize-log`, store the record with `python scripts/evidence.py record` (level `native-manual`, execution `manual`, `ec_ids` set to the scenario) under `tests/evidence/`. Fill source/binary/fixture hashes, host/GPU/permission state, observed outcome, pass/fail, reviewer, date, evidence link.
- Unavailable capability: verify the safe fallback and record the capability as unavailable; do not claim parity.
- P0 failures (file escape, unauthorized observation, destructive loss, unrecoverable desktop) cannot be waived.

### EC-041 Explorer or shell restarts (P0)

Required: rediscover adapter references; no stale parent reuse.
1. Start an animated wallpaper; note the host parent window handle and shell process id from diagnostics.
2. Restart Explorer (Task Manager > Restart, or `taskkill /f /im explorer.exe` then start `explorer.exe`) during playback. Repeat three times, including once during attach.
3. Verify the host reports shell loss, re-resolves WorkerW/Progman references, attaches to a new parent (different handle/pid than the baseline), never draws into the stale parent, and the desktop shows no orphan window.
4. Verify behavior with Explorer left stopped: bounded retry, then a recoverable stopped state with the wallpaper removed.

### EC-042 Win+D, Task View (P0)

Required: no topmost wallpaper; no focus steal.
1. Focus a normal application window. Press Win+D, then again; open Task View (Win+Tab), cancel and select a window.
2. Verify the wallpaper window never becomes topmost or foreground, the foreground window is unchanged by the host, the wallpaper is not in Alt+Tab, and no extra taskbar entry appears.
3. Record foreground window handle and `GetWindowLong` topmost state before and after each trigger.

### EC-043 Desktop icons hidden/shown (P0)

Required: layering and interactions remain correct, or fallback.
1. Toggle right-click > View > Show desktop icons off and on during playback.
2. Verify icons render above the wallpaper when shown, the wallpaper remains visible when hidden, desktop clicks/right-clicks still reach Explorer, and no flicker leaves a blank surface. If layering cannot be kept correct, verify the documented fallback engages and is diagnosed.

### EC-044 Permission revoked while running (P0)

Required: unsubscribe and clear sensitive transient history.
1. Grant an observation permission (for example media or window-title observation) used by a fixture scene and confirm samples arrive.
2. Revoke the permission in Windows settings (or the app) while running.
3. Verify the host unsubscribes promptly, no further samples are delivered, buffered transient history is cleared (inspect diagnostics and process memory-backed caches via the debug dump), and the scene degrades to its fallback.

### EC-045 Lock / UAC / secure desktop (P0)

Required: no observation or rendering attempt into the protected session.
1. Lock the workstation (Win+L), unlock; trigger a UAC prompt (secure desktop) while the wallpaper runs.
2. Verify from the trace that, while the input desktop is not the default desktop, no capture/observation call and no present is attempted, rendering is paused, and it resumes on the default desktop only after unlock/UAC dismissal without attempting to attach to the secure desktop.

### QA-109 execution records (all NOT RUN; no receipts claimed, no native result or acceptance)

| ID | Status | Host | Source/binary/fixture hashes | Reviewer/date | Evidence |
|---|---|---|---|---|---|
| EC-041 | NOT RUN | none | none | none | none |
| EC-042 | NOT RUN | none | none | none | none |
| EC-043 | NOT RUN | none | none | none | none |
| EC-044 | NOT RUN | none | none | none | none |
| EC-045 | NOT RUN | none | none | none | none |
