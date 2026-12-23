# Daemon efficiency (APP-001)

The always-on `asciiwall-daemon.exe` is held to the budgets E1 to E9 in
[app design](../ui/app-design.md#daemon-efficiency-budgets). This page records how it is measured,
the numbers measured on the development machine before and after APP-001, and which budgets are
met, missed or not yet measured.

## How it is measured

`python scripts/measure-daemon.py --trials 5 --seconds 60 --check` (Python standard library plus
`ctypes`; `scripts/test_measure_daemon.py` covers its aggregation and budget checks):

- Every trial starts a fresh release daemon with its own temporary data root, a private controller
  namespace (`desktop-measure-<pid>`), `--no-tray` and `--measure-surface cloaked`. The daemon then
  renders with the production path (`ascii_render::SoftwareCanvas`, changed cells only) and presents
  through GDI into one cloaked top-level window per display (`DWMWA_CLOAK`), exactly as it presents
  to WorkerW. It never probes, re-parents or repairs WorkerW, never writes
  the registry, sign-in startup or file associations, never reads or restores the static wallpaper
  and never talks to another AsciiWall process, such as a wallpaper running from another folder.
- The state under test is a launch flag, not an IPC override: `--measure-state animating`,
  `paused` (the real user pause path), `covered` (the real hidden-display gate) or `battery` (the
  real battery policy, `power.on-battery = reduce`, `power.battery-fps = 10`), and
  `--measure-scene <package>` picks the scene. Only a cloaked run with its own data root accepts
  these flags.
- Five more states cover the remaining budgets:
  - `static` (E5): battery power with `power.on-battery = static`, the daemon's still wallpaper.
  - `dual` (E6): `--measure-outputs 2` draws a second, simulated 1920 x 1080 output with its own
    cloaked window. Its worst trial is compared with the median of the same scene on one output.
  - `switching` (E7): the next built-in scene every 5 s while the harness polls memory every 10 ms.
    The peak is the highest working set from the switch to 2 s after it, over the median after
    that; memory released only later than 2 s after a switch is reported in MiB.
  - `resuming` (E8): hidden for 2 s, shown for 2 s, with the idle trim after 1 s instead of 30 s, so
    every resume starts from a trimmed working set. The time runs from when the change was due to
    the next presented frame, and the slowest resume of the trial counts.
  - `soak` (E9): 1,000 scene switches, one every 100 ms. Growth compares private bytes after the
    first 60 switches with those at the end.
- The foreground, minimize and location hooks are installed as in a normal run, so what other
  windows cost the daemon is part of the wakeup figure. Only the visibility they report is ignored,
  because the state under test is fixed. (The run of 2026-12-22 at `c7627a1b` installed no hooks;
  its wakeup figures are not evidence for E1.)
- After a 5 s settle, the harness samples `GetProcessTimes`, `GetProcessMemoryInfo`
  (`PrivateUsage`, `WorkingSetSize`, `PeakWorkingSetSize`) and `GetProcessHandleCount` once a
  second for 60 s, and reads the counters the daemon writes at most once a second to
  `<data-root>/data/measure-stats.json`: frames evaluated (scene evaluations on a slot of the fps
  cap), frames presented (only frames whose cells changed), loop wakeups, idle trims and the time
  from process start to the first presented frame.
- CPU % is Task Manager style: Δ(user + kernel) / Δwall / logical cores × 100; the single-core
  figure is Δ(user + kernel) / Δwall × 100. Each scene and state runs five trials; the report gives
  p50 and p95 (nearest rank, so p95 is the worst trial) of the per-trial values, and `--check`
  gates on p95.
- The fps budgets are checked on evaluated frames. A frame whose cells did not change is
  deliberately not presented, so the presented rate of a scene that changes more slowly than the
  cap (matrix rain steps at about 10 Hz) is reported, not gated.
- Evidence: `tests/evidence/daemon-efficiency/<date>-<revision>.json` holds the machine facts, the
  procedure, every trial and every verdict.

Real-desktop numbers (WorkerW attach, Task Manager) are recorded once by a person on their own
desktop; an agent never starts the daemon on the user's desktop.

RESULTS_PLACEHOLDER
