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
  procedure, every trial and every verdict. During a run, a `.partial.json` receipt preserves
  completed cases if the run is interrupted. It is not a verdict on the full requested matrix.

Real-desktop numbers (WorkerW attach, Task Manager) are recorded once by a person on their own
desktop; an agent never starts the daemon on the user's desktop.

## Recorded results

The December 22 runs used Windows 11 build 26300, a Core i7-13650HX (20 logical cores),
Intel UHD Graphics driver `32.0.101.7026` and NVIDIA RTX 3050 Laptop driver `32.0.16.2124`,
with one 1920 × 1080 display. These were cloaked-surface runs, not WorkerW measurements.
Memory columns show the largest case-level p95 in each receipt.

| Receipt | Peak working set (MiB) | Peak private bytes (MiB) | Budget result |
| --- | ---: | ---: | --- |
| [`d26375cb`](../../tests/evidence/daemon-efficiency/2026-12-22-d26375cb0f72.json) | 24.64 | 13.32 | E2: Wave reached 18.93% of one core (limit 16%). |
| [`f0fbd607`](../../tests/evidence/daemon-efficiency/2026-12-22-f0fbd6072d29.json) | 25.55 | 14.33 | E1: Particles woke 11.89 times/s paused and 20.11 times/s covered (limit 1/s). |
| [`c7627a1b`](../../tests/evidence/daemon-efficiency/2026-12-22-c7627a1b2f2d.json) | 25.46 | 14.67 | No failing verdicts in this subset; its E1 wakeup figures are not qualifying because the foreground hooks were absent. |
| [`11be0a8d`](../../tests/evidence/daemon-efficiency/2026-12-31-11be0a8d3b83.json) | 32.55 | 22.46 | Five 60-second trials per state: Particles E2 and all measured E5–E8 budgets passed. Peak memory includes the simulated second output. |
| [`11be0a8d` E9 soak](../../tests/evidence/daemon-efficiency/2027-01-01-11be0a8d3b83.json) | 23.88 | 13.42 | Five trials passed on the same binary. Each completed at least 1,000 switches; worst private-memory growth was 0.1562 MiB and the maximum handle-count spread was 2. |
| [`11be0a8d` hidden and battery](../../tests/evidence/daemon-efficiency/2027-01-01-11be0a8d3b83-hidden-battery.json) | 24.26 | 14.13 | Five 60-second trials per case passed E1 and E4. Paused and covered presented no frames, with 0.4061 and 0.5470 wakeups/s at p95. Particles and Matrix both evaluated 10 fps on simulated battery power. |

The December 31 receipt records the binary SHA-256 and machine facts. It used the same Windows
build, CPU and driver versions on AC power. Static mode used 0.0104% CPU at p95, woke 0.4024
times per second and presented no frames in the measurement windows. The second output
added 0.1614 percentage points of CPU and 10.26 MiB of peak private bytes. Switching peaked
at 1.0296 times steady working set; private memory released after the two-second deadline
was 0.91 MiB. The slowest recorded post-trim resume was 37.89 ms.

The earlier desktop build's roughly 720 MB working set is a historical baseline, not a
matched comparison with these daemon trials. The current receipts do not establish AC animation
budgets E2 for scenes other than Particles or E3 for Event Horizon. They do not verify
real-desktop behavior; APP-001 requires a person's desktop validation.
