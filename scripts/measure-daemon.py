#!/usr/bin/env python3
"""APP-001 daemon efficiency harness (docs/ui/app-design.md#daemon-efficiency-budgets).

Launches the release `asciiwall-daemon.exe` in its measurement mode and samples it from outside,
using only the Python standard library and `ctypes`:

    python scripts/measure-daemon.py --trials 5 --seconds 60 --check

Every trial runs a fresh daemon with its own temporary data root, a private controller namespace
and `--measure-surface cloaked`: frames are rendered by the real renderer and presented through
GDI into cloaked top-level windows, so the harness never attaches to WorkerW, never changes the
real desktop, registry, sign-in startup or file associations, and never touches another
AsciiWall process (such as a wallpaper running from another folder). Scene and state are chosen
with launch flags (`--measure-scene`, `--measure-state`) instead of IPC overrides, so a measuring
build exposes no test-only control surface.

The fps budgets are checked on evaluated frames (scene evaluations on a slot of the cap): a frame
whose cells did not change is evaluated but deliberately not presented, so presented fps of a
scene that changes more slowly than the cap (matrix rain steps at about 10 Hz) is reported, not
gated.

Besides the steady states, `static` keeps a still on screen (`power.on-battery = static`, E5),
`dual` draws a second, simulated 1080p output and is compared with the same scene on one output
(E6), `switching` applies the next built-in scene every 5 s while memory is polled every 10 ms
(E7), `resuming` hides and shows the wallpaper every 2 s with the idle trim after 1 s, so every
resume starts from a trimmed working set (E8), and `soak` applies 1,000 scenes (E9).

Per second the harness samples `GetProcessTimes`, `GetProcessMemoryInfo` (`PrivateUsage`,
`WorkingSetSize`, `PeakWorkingSetSize`), `GetProcessHandleCount` and the counters the daemon
writes to `<data-root>/data/measure-stats.json` (frames presented, loop wakeups, idle trims,
first-frame time). The report gives p50 and p95 of the per-trial values; `--check` exits 1 when
any E-budget is exceeded.
"""

from __future__ import annotations

import argparse
import ctypes
import datetime as _dt
import hashlib
import json
import math
import os
import platform
import shutil
import subprocess
import sys
import tempfile
import time
from ctypes import wintypes
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parent.parent
DEFAULT_EXE = REPO / "target" / "release" / "asciiwall-daemon.exe"
EVIDENCE_DIR = REPO / "tests" / "evidence" / "daemon-efficiency"
MIB = 1024 * 1024

#: Built-in scenes of budget E2 and the heaviest built-in of budget E3.
E2_SCENES = ("scene.particles", "scene.matrix", "scene.starfield", "scene.wave", "scene.noise")
E3_SCENE = "scene.event-horizon"
STATES = (
    "animating",
    "paused",
    "covered",
    "battery",
    "static",
    "dual",
    "switching",
    "resuming",
    "soak",
)
#: Daemon flags of the states that are not simply `--measure-state <state>`.
STATE_FLAGS = {
    "dual": ("--measure-state", "animating", "--measure-outputs", "2"),
    "soak": ("--measure-state", "switching", "--measure-cycle-ms", "100"),
}
SOAK_SWITCHES = 1000
#: Switches before the soak baseline: every built-in scene ran several times by then.
SOAK_WARMUP_SWITCHES = 60
SOAK_TIMEOUT_SECONDS = 900
MEMORY_POLL_SECONDS = 0.01
#: E7: old scene resources are released within this time after a switch.
RELEASE_SECONDS = 2.0
DEFAULT_FPS = 30
BATTERY_FPS = 10

#: The default matrix: every built-in animating; hidden states and battery on representative
#: scenes (hidden states present nothing, so the scene does not change what they measure).
DEFAULT_RUNS = tuple(
    [(scene, "animating") for scene in (*E2_SCENES, E3_SCENE)]
    + [
        ("scene.particles", "paused"),
        ("scene.particles", "covered"),
        ("scene.particles", "battery"),
        ("scene.matrix", "battery"),
        ("scene.particles", "static"),
        ("scene.particles", "dual"),
        ("scene.particles", "switching"),
        ("scene.particles", "resuming"),
        ("scene.matrix", "resuming"),
        ("scene.particles", "soak"),
    ]
)

# Budgets (docs/ui/app-design.md). CPU in percent of all logical cores, memory in MiB.
E1_CPU = 0.05
E1_TRIMMED_WORKING_SET = 32.0
E1_WAKEUPS_PER_SECOND = 1.0
E2_CPU = 2.0
E2_SINGLE_CORE = 16.0
E2_PRIVATE = 64.0
E2_WORKING_SET = 96.0
E2_FPS_TOLERANCE = 0.05
E3_CPU = 5.0
E4_CPU = 0.8
E4_FPS_TOLERANCE = 1.0
E6_CPU = 1.0
E6_PRIVATE = 12.0
E7_PEAK_RATIO = 1.5
#: Memory still released later than RELEASE_SECONDS after a switch (allocator noise allowance).
E7_UNRELEASED = 1.0
E8_FIRST_FRAME_MS = 1500.0
E8_RESUME_MS = 100.0
E9_PRIVATE_GROWTH = 2.0
E9_HANDLE_SPREAD = 32  # stable within +/-16


# --- Win32 process sampling ---------------------------------------------------------------


class FILETIME(ctypes.Structure):
    _fields_ = [("low", wintypes.DWORD), ("high", wintypes.DWORD)]

    def ticks(self) -> int:
        return (self.high << 32) | self.low


class PROCESS_MEMORY_COUNTERS_EX(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD),
        ("PageFaultCount", wintypes.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
    ]


class SYSTEM_POWER_STATUS(ctypes.Structure):
    _fields_ = [
        ("ACLineStatus", ctypes.c_ubyte),
        ("BatteryFlag", ctypes.c_ubyte),
        ("BatteryLifePercent", ctypes.c_ubyte),
        ("SystemStatusFlag", ctypes.c_ubyte),
        ("BatteryLifeTime", wintypes.DWORD),
        ("BatteryFullLifeTime", wintypes.DWORD),
    ]


@dataclass
class Sample:
    wall: float
    cpu_seconds: float
    working_set: int
    peak_working_set: int
    private: int
    handles: int
    stats: dict[str, Any]


class Process:
    """Read-only sampling of a child process through the handle `subprocess` already holds."""

    def __init__(self, popen: subprocess.Popen[bytes]) -> None:
        self.handle = wintypes.HANDLE(int(popen._handle))  # type: ignore[attr-defined]
        self.kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        self.psapi = ctypes.WinDLL("psapi", use_last_error=True)

    def cpu_seconds(self) -> float:
        creation, exited, kernel, user = FILETIME(), FILETIME(), FILETIME(), FILETIME()
        if not self.kernel32.GetProcessTimes(
            self.handle,
            ctypes.byref(creation),
            ctypes.byref(exited),
            ctypes.byref(kernel),
            ctypes.byref(user),
        ):
            raise ctypes.WinError(ctypes.get_last_error())
        return (kernel.ticks() + user.ticks()) / 10_000_000

    def memory(self) -> PROCESS_MEMORY_COUNTERS_EX:
        counters = PROCESS_MEMORY_COUNTERS_EX()
        counters.cb = ctypes.sizeof(counters)
        if not self.psapi.GetProcessMemoryInfo(self.handle, ctypes.byref(counters), counters.cb):
            raise ctypes.WinError(ctypes.get_last_error())
        return counters

    def handle_count(self) -> int:
        count = wintypes.DWORD()
        if not self.kernel32.GetProcessHandleCount(self.handle, ctypes.byref(count)):
            raise ctypes.WinError(ctypes.get_last_error())
        return int(count.value)


def read_stats(path: Path) -> dict[str, Any]:
    try:
        value = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return value if isinstance(value, dict) else {}


def sample(process: Process, stats_path: Path) -> Sample:
    memory = process.memory()
    return Sample(
        wall=time.perf_counter(),
        cpu_seconds=process.cpu_seconds(),
        working_set=int(memory.WorkingSetSize),
        peak_working_set=int(memory.PeakWorkingSetSize),
        private=int(memory.PrivateUsage),
        handles=process.handle_count(),
        stats=read_stats(stats_path),
    )


# --- Trials ---------------------------------------------------------------------------------


@dataclass
class Trial:
    scene: str
    state: str
    cpu_percent: float
    single_core_percent: float
    working_set_avg_mib: float
    working_set_max_mib: float
    working_set_final_mib: float
    peak_working_set_mib: float
    private_max_mib: float
    handles_min: int
    handles_max: int
    fps: float | None
    evaluated_fps: float | None
    frames_in_window: int | None
    wakeups_per_second: float | None
    idle_trims: int | None
    first_frame_ms: float | None
    fps_cap: int | None
    samples: int
    # Frame slots the daemon skipped because a frame ran more than one period late, and the
    # longest frame pass (slot to housekeeping) seen in the window: they attribute a shortfall
    # against the cap to the daemon (slow frames) or to the system (late wakeups).
    slots_skipped: int | None = None
    slowest_frame_ms: float | None = None
    # Hidden or pause reasons the daemon reported that the measured state did not ask for, such
    # as a session lock while the person at the machine stepped away. Such a trial does not
    # measure its state and is retried.
    imposed_reasons: list[str] = field(default_factory=list)
    exit_code: int | None = None
    displays: int | None = None
    resumes: int | None = None
    slowest_resume_ms: float | None = None
    scene_switches: int | None = None
    # E7: highest working set around a switch over the steady one after it, and private bytes
    # released only later than RELEASE_SECONDS after a switch (worst switch of the trial).
    switch_peak_ratio: float | None = None
    switch_unreleased_mib: float | None = None
    # E9: private bytes at the end of the soak over those after its warm-up.
    private_growth_mib: float | None = None

    def as_json(self) -> dict[str, Any]:
        return {key: _round(value) for key, value in self.__dict__.items()}


def _round(value: Any) -> Any:
    return round(value, 4) if isinstance(value, float) else value


def stats_rate(first: dict[str, Any], last: dict[str, Any], key: str) -> float | None:
    try:
        elapsed = (int(last["uptime_ms"]) - int(first["uptime_ms"])) / 1000
        delta = int(last[key]) - int(first[key])
    except (KeyError, TypeError, ValueError):
        return None
    return delta / elapsed if elapsed > 0 else None


# What each measured state legitimately reports (APP-001 stats `hidden_reasons`/`pause_reasons`).
EXPECTED_REASONS = {
    "animating": set(),
    "battery": set(),
    "paused": {"pause:user"},
    "covered": {"hidden:measure_override"},
    "resuming": {"hidden:measure_override"},
}


def imposed_reasons(state: str, stats: list[dict[str, Any]]) -> list[str]:
    seen: set[str] = set()
    for snapshot in stats:
        seen.update(f"hidden:{name}" for name in snapshot.get("hidden_reasons") or [])
        seen.update(f"pause:{name}" for name in snapshot.get("pause_reasons") or [])
    return sorted(seen - EXPECTED_REASONS.get(state, set()))


def summarize(scene: str, state: str, samples: list[Sample], cores: int) -> Trial:
    """Per-trial figures from one-second samples taken after the settle period."""
    if len(samples) < 2:
        raise ValueError("a trial needs at least two samples")
    first, last = samples[0], samples[-1]
    wall = last.wall - first.wall
    cpu = last.cpu_seconds - first.cpu_seconds
    single = cpu / wall * 100 if wall > 0 else 0.0
    # The daemon writes its counters at most once a second, and only every housekeeping period
    # while idle: rates use the daemon's own uptime between the first and last snapshots.
    stats = [s.stats for s in samples if s.stats.get("uptime_ms") is not None]
    fps = evaluated = wakeups = None
    frames = trims = first_frame = cap = None
    if len(stats) >= 2 and stats[-1]["uptime_ms"] > stats[0]["uptime_ms"]:
        fps = stats_rate(stats[0], stats[-1], "frames_presented")
        evaluated = stats_rate(stats[0], stats[-1], "frames_evaluated")
        wakeups = stats_rate(stats[0], stats[-1], "wakeups")
        frames = int(stats[-1]["frames_presented"]) - int(stats[0]["frames_presented"])
    if stats:
        trims = stats[-1].get("idle_trims")
        first_frame = stats[-1].get("first_frame_ms")
        cap = stats[-1].get("fps_cap")
    growth = soak_growth(samples) if state == "soak" else None
    # The soak's handle range starts after its warm-up; every other state uses the whole window.
    handles = growth[1:] if growth else (min(s.handles for s in samples), max(s.handles for s in samples))
    latest = stats[-1] if stats else {}
    return Trial(
        scene=scene,
        state=state,
        cpu_percent=single / max(cores, 1),
        single_core_percent=single,
        working_set_avg_mib=sum(s.working_set for s in samples) / len(samples) / MIB,
        working_set_max_mib=max(s.working_set for s in samples) / MIB,
        working_set_final_mib=last.working_set / MIB,
        peak_working_set_mib=max(s.peak_working_set for s in samples) / MIB,
        private_max_mib=max(s.private for s in samples) / MIB,
        handles_min=handles[0],
        handles_max=handles[1],
        fps=fps,
        evaluated_fps=evaluated,
        frames_in_window=frames,
        wakeups_per_second=wakeups,
        idle_trims=trims,
        first_frame_ms=float(first_frame) if first_frame is not None else None,
        fps_cap=cap,
        samples=len(samples),
        imposed_reasons=imposed_reasons(state, stats),
        displays=latest.get("displays"),
        resumes=latest.get("resumes"),
        slowest_resume_ms=latest.get("slowest_resume_ms"),
        scene_switches=latest.get("scene_switches"),
        private_growth_mib=growth[0] if growth else None,
        slots_skipped=(
            int(stats[-1]["slots_skipped"]) - int(stats[0]["slots_skipped"])
            if len(stats) >= 2 and "slots_skipped" in stats[0] and "slots_skipped" in stats[-1]
            else None
        ),
        slowest_frame_ms=max(
            (float(snapshot["slowest_frame_ms"]) for snapshot in stats[1:] if "slowest_frame_ms" in snapshot),
            default=None,
        ),
    )


def median(values: list[float]) -> float:
    return percentile(values, 0.5)


def switch_figures(
    trace: list[tuple[float, int, int]], switches: list[float]
) -> tuple[float, float] | None:
    """E7 from a (time, working set, private) trace and the times scenes were applied.

    Returns the worst peak ratio and the worst late release in MiB. Only switches with a full
    release window before the next one (or the end of the trace) count.
    """
    ratios, late = [], []
    ends = [*switches[1:], trace[-1][0] if trace else 0.0]
    for at, end in zip(switches, ends):
        around = [ws for t, ws, _ in trace if at - 0.1 <= t < at + RELEASE_SECONDS]
        steady = [(ws, private) for t, ws, private in trace if at + RELEASE_SECONDS <= t < end - 0.1]
        if not around or len(steady) < 10:
            continue
        ratios.append(max(around) / median([ws for ws, _ in steady]))
        late.append((steady[0][1] - min(private for _, private in steady)) / MIB)
    return (max(ratios), max(late)) if ratios else None


def soak_growth(samples: list[Sample]) -> tuple[float, int, int] | None:
    """E9: private growth in MiB from after the warm-up to the end, and the handle range."""
    warm = [s for s in samples if int(s.stats.get("scene_switches") or 0) >= SOAK_WARMUP_SWITCHES]
    if len(warm) < 20:
        return None
    first = median([s.private for s in warm[:10]])
    last = median([s.private for s in warm[-10:]])
    handles = [s.handles for s in warm]
    return (last - first) / MIB, min(handles), max(handles)


def applied_at(stats_path: Path, stats: dict[str, Any]) -> float | None:
    """Wall-clock time of the last scene switch the daemon reported."""
    try:
        age = (int(stats["uptime_ms"]) - int(stats["last_switch_uptime_ms"])) / 1000
        return stats_path.stat().st_mtime - age
    except (KeyError, TypeError, ValueError, OSError):
        return None


def run_trial(
    exe: Path, scene: str, state: str, settle: float, seconds: int, cores: int
) -> Trial:
    root = Path(tempfile.mkdtemp(prefix="asciiwall-measure-"))
    stats_path = root / "data" / "measure-stats.json"
    if state == "soak":
        seconds = SOAK_TIMEOUT_SECONDS
    lifetime = math.ceil(settle + seconds) + 4
    command = [
        str(exe),
        "--data-root",
        str(root),
        "--no-tray",
        "--measure-surface",
        "cloaked",
        *STATE_FLAGS.get(state, ("--measure-state", state)),
        "--measure-scene",
        scene,
        "--measure-seconds",
        str(lifetime),
    ]
    popen = subprocess.Popen(command, stdin=subprocess.DEVNULL)
    try:
        process = Process(popen)
        deadline = time.perf_counter() + settle
        while time.perf_counter() < deadline:
            if popen.poll() is not None:
                raise RuntimeError(f"daemon exited during settle with {popen.returncode}")
            time.sleep(0.05)
        samples = [sample(process, stats_path)]
        trace: list[tuple[float, int, int]] = []
        switches: list[float] = []
        for _ in range(seconds):
            next_sample = samples[0].wall + len(samples)
            while state == "switching" and time.perf_counter() < next_sample:
                memory = process.memory()
                trace.append((time.time(), int(memory.WorkingSetSize), int(memory.PrivateUsage)))
                time.sleep(MEMORY_POLL_SECONDS)
            time.sleep(max(0.0, next_sample - time.perf_counter()))
            if popen.poll() is not None:
                raise RuntimeError(f"daemon exited while sampling with {popen.returncode}")
            samples.append(sample(process, stats_path))
            stats = samples[-1].stats
            if state == "switching":
                at = applied_at(stats_path, stats)
                if at is not None and (not switches or at - switches[-1] > 1.0):
                    switches.append(at)
            if state == "soak" and int(stats.get("scene_switches") or 0) >= SOAK_SWITCHES:
                break
        trial = summarize(scene, state, samples, cores)
        if state == "switching":
            trial.switch_peak_ratio, trial.switch_unreleased_mib = switch_figures(
                trace, switches
            ) or (None, None)
        if state == "soak":
            # The run ends with its thousandth switch, not with the lifetime of the daemon.
            popen.kill()
            popen.wait()
            return trial
        try:
            trial.exit_code = popen.wait(timeout=lifetime)
        except subprocess.TimeoutExpired:
            popen.kill()
            trial.exit_code = popen.wait()
        return trial
    finally:
        if popen.poll() is None:
            popen.kill()
            popen.wait()
        shutil.rmtree(root, ignore_errors=True)


# --- Aggregation and budgets ----------------------------------------------------------------


def percentile(values: list[float], fraction: float) -> float:
    """Nearest-rank percentile; with five trials p95 is the worst trial."""
    ordered = sorted(values)
    if not ordered:
        raise ValueError("no values")
    rank = max(1, math.ceil(fraction * len(ordered)))
    return ordered[rank - 1]


AGGREGATED = (
    "cpu_percent",
    "single_core_percent",
    "working_set_avg_mib",
    "working_set_max_mib",
    "working_set_final_mib",
    "private_max_mib",
    "fps",
    "evaluated_fps",
    "wakeups_per_second",
    "first_frame_ms",
    "slots_skipped",
    "slowest_frame_ms",
    "slowest_resume_ms",
    "switch_peak_ratio",
    "switch_unreleased_mib",
    "private_growth_mib",
)
#: Counters that must reach a number in every trial: the report keeps the lowest.
LOWEST = ("displays", "resumes", "scene_switches", "idle_trims")


def aggregate(trials: list[Trial]) -> dict[str, dict[str, float]]:
    result: dict[str, dict[str, float]] = {}
    for key in AGGREGATED:
        values = [getattr(t, key) for t in trials if getattr(t, key) is not None]
        if values:
            result[key] = {"p50": percentile(values, 0.5), "p95": percentile(values, 0.95)}
    for key in LOWEST:
        counts = [getattr(t, key) for t in trials]
        if counts and all(count is not None for count in counts):
            result[key] = {"min": min(counts), "p50": percentile(counts, 0.5)}
    handles = [t.handles_max - t.handles_min for t in trials]
    result["handle_spread"] = {"p50": percentile(handles, 0.5), "p95": percentile(handles, 0.95)}
    frames = [t.frames_in_window for t in trials if t.frames_in_window is not None]
    if frames:
        result["frames_in_window"] = {"p50": percentile(frames, 0.5), "p95": max(frames)}
    return result


@dataclass
class Verdict:
    budget: str
    metric: str
    value: float | None
    limit: str
    passed: bool

    def as_json(self) -> dict[str, Any]:
        return {**self.__dict__, "value": _round(self.value)}


@dataclass
class Group:
    scene: str
    state: str
    trials: list[Trial] = field(default_factory=list)


def evaluate(
    scene: str,
    state: str,
    summary: dict[str, dict[str, float]],
    single: dict[str, dict[str, float]] | None = None,
) -> list[Verdict]:
    """The E-budget checks for one scene and state, on p95 (the worst of five trials).

    `single` is the summary of the same scene animating on one output, which E6 compares with.
    """

    def p95(key: str) -> float | None:
        return summary.get(key, {}).get("p95")

    def at_most(budget: str, key: str, limit: float) -> Verdict:
        value = p95(key)
        return Verdict(budget, key, value, f"<= {limit}", value is not None and value <= limit)

    def within(budget: str, key: str, target: float, tolerance: float) -> Verdict:
        low = summary.get(key, {}).get("p50")
        values = [v for v in (summary.get(key, {}).get("p50"), p95(key)) if v is not None]
        passed = bool(values) and all(abs(v - target) <= tolerance for v in values)
        return Verdict(budget, key, low, f"{target} +/- {round(tolerance, 3)}", passed)

    def at_least(budget: str, key: str, limit: int) -> Verdict:
        value = summary.get(key, {}).get("min")
        return Verdict(budget, key, value, f">= {limit}", value is not None and value >= limit)

    def added(key: str, limit: float) -> Verdict:
        # The worst trial with two outputs against the typical one with a single output.
        value, base = p95(key), (single or {}).get(key, {}).get("p50")
        extra = None if value is None or base is None else value - base
        return Verdict(
            "E6", f"added {key}", extra, f"<= {limit}", extra is not None and extra <= limit
        )

    verdicts: list[Verdict] = []
    if state == "static":
        return [
            at_most("E5", "cpu_percent", E1_CPU),
            at_most("E5", "wakeups_per_second", E1_WAKEUPS_PER_SECOND),
            at_most("E5", "frames_in_window", 0),
            at_most("E5", "private_max_mib", E2_PRIVATE),
            at_most("E5", "working_set_max_mib", E2_WORKING_SET),
            at_most("E8", "first_frame_ms", E8_FIRST_FRAME_MS),
        ]
    if state == "dual":
        return [
            at_least("E6", "displays", 2),
            added("cpu_percent", E6_CPU),
            added("private_max_mib", E6_PRIVATE),
            within("E6", "evaluated_fps", DEFAULT_FPS, DEFAULT_FPS * E2_FPS_TOLERANCE),
        ]
    if state == "switching":
        return [
            at_least("E7", "scene_switches", 6),
            at_most("E7", "switch_peak_ratio", E7_PEAK_RATIO),
            at_most("E7", "switch_unreleased_mib", E7_UNRELEASED),
        ]
    if state == "resuming":
        return [
            at_least("E8", "resumes", 5),
            at_least("E8", "idle_trims", 5),
            at_most("E8", "slowest_resume_ms", E8_RESUME_MS),
        ]
    if state == "soak":
        return [
            at_least("E9", "scene_switches", SOAK_SWITCHES),
            at_most("E9", "private_growth_mib", E9_PRIVATE_GROWTH),
            at_most("E9", "handle_spread", E9_HANDLE_SPREAD),
        ]
    if state in ("paused", "covered"):
        verdicts += [
            at_most("E1", "cpu_percent", E1_CPU),
            at_most("E1", "working_set_final_mib", E1_TRIMMED_WORKING_SET),
            at_most("E1", "wakeups_per_second", E1_WAKEUPS_PER_SECOND),
            at_most("E1", "frames_in_window", 0),
        ]
        return verdicts
    memory = "E3" if scene == E3_SCENE and state == "animating" else "E2"
    verdicts += [
        at_most(memory, "private_max_mib", E2_PRIVATE),
        at_most(memory, "working_set_max_mib", E2_WORKING_SET),
    ]
    if state == "battery":
        if scene in E2_SCENES:
            verdicts.append(at_most("E4", "cpu_percent", E4_CPU))
        verdicts.append(within("E4", "evaluated_fps", BATTERY_FPS, E4_FPS_TOLERANCE))
    elif scene == E3_SCENE:
        verdicts.append(at_most("E3", "cpu_percent", E3_CPU))
        verdicts.append(
            within("E3", "evaluated_fps", DEFAULT_FPS, DEFAULT_FPS * E2_FPS_TOLERANCE)
        )
    else:
        verdicts.append(at_most("E2", "cpu_percent", E2_CPU))
        verdicts.append(at_most("E2", "single_core_percent", E2_SINGLE_CORE))
        verdicts.append(
            within("E2", "evaluated_fps", DEFAULT_FPS, DEFAULT_FPS * E2_FPS_TOLERANCE)
        )
    verdicts.append(at_most("E8", "first_frame_ms", E8_FIRST_FRAME_MS))
    return verdicts


# --- Machine facts and report ---------------------------------------------------------------


def power_state() -> dict[str, Any]:
    status = SYSTEM_POWER_STATUS()
    if not ctypes.windll.kernel32.GetSystemPowerStatus(ctypes.byref(status)):
        return {"available": False}
    return {
        "ac_line": {0: "offline", 1: "online"}.get(status.ACLineStatus, "unknown"),
        "battery_percent": None
        if status.BatteryLifePercent == 255
        else int(status.BatteryLifePercent),
        "energy_saver": bool(status.SystemStatusFlag & 1),
    }


def displays() -> list[dict[str, int]]:
    """Physical bounds of every display (the harness opts into per-monitor DPI awareness so
    Windows does not report scaled coordinates)."""
    user32 = ctypes.windll.user32
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    found: list[dict[str, int]] = []
    proc = ctypes.WINFUNCTYPE(
        wintypes.BOOL, wintypes.HMONITOR, wintypes.HDC, ctypes.POINTER(wintypes.RECT), wintypes.LPARAM
    )

    def visit(_monitor: Any, _hdc: Any, rect: Any, _data: Any) -> bool:
        r = rect.contents
        found.append({"width": r.right - r.left, "height": r.bottom - r.top})
        return True

    user32.EnumDisplayMonitors(None, None, proc(visit), 0)
    return found


def cim_lines(query: str) -> list[str]:
    """Lines from a read-only CIM query; empty when unavailable."""
    try:
        output = subprocess.run(
            ["powershell", "-NoProfile", "-NonInteractive", "-Command", query],
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return []
    return [line.strip() for line in output.splitlines() if line.strip()]


def gpu_names() -> list[str]:
    return cim_lines(
        "Get-CimInstance Win32_VideoController | "
        "ForEach-Object { $_.Name + ' | driver ' + $_.DriverVersion }"
    )


def cpu_name() -> str:
    names = cim_lines("(Get-CimInstance Win32_Processor).Name")
    return names[0] if names else platform.processor() or "unknown"


def git_revision() -> str:
    try:
        return subprocess.run(
            ["git", "rev-parse", "--short=12", "HEAD"],
            cwd=REPO,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return "unknown"


def machine_facts(exe: Path) -> dict[str, Any]:
    return {
        "os": platform.platform(),
        "cpu": cpu_name(),
        "logical_cores": os.cpu_count() or 1,
        "gpus": gpu_names(),
        "displays": displays(),
        "power": power_state(),
        "thermal_state": "not available to user-mode sampling; runs were back to back",
        "python": platform.python_version(),
        "executable": exe.name,
        "executable_bytes": exe.stat().st_size,
        "executable_sha256": hashlib.sha256(exe.read_bytes()).hexdigest(),
    }


def markdown_table(groups: list[dict[str, Any]]) -> str:
    lines = [
        "| Scene | State | CPU % p50 / p95 | 1 core % p95 | WS avg MiB p50 | WS max MiB p95 | "
        "WS final MiB p95 | Private max MiB p95 | evaluated / presented fps p50 | wakeups/s p95 | "
        "first frame ms p95 | skipped slots p95 / slowest frame ms p95 "
        "| Budgets |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]

    def cell(summary: dict[str, Any], key: str, which: str, digits: int = 1) -> str:
        value = summary.get(key, {}).get(which)
        return "-" if value is None else f"{value:.{digits}f}"

    for group in groups:
        s = group["summary"]
        verdicts = group["verdicts"]
        failed = [f"{v['budget']} {v['metric']}" for v in verdicts if not v["passed"]]
        extra = ", ".join(
            f"{v['metric']} {_round(v['value'])}"
            for v in verdicts
            if v["budget"] in ("E6", "E7", "E9") or v["metric"] in ("resumes", "slowest_resume_ms")
        )
        status = ("pass" + (f" ({extra})" if extra else "")) if not failed else "FAIL: " + ", ".join(failed)
        lines.append(
            f"| {group['scene']} | {group['state']} | {cell(s, 'cpu_percent', 'p50', 3)} / "
            f"{cell(s, 'cpu_percent', 'p95', 3)} | {cell(s, 'single_core_percent', 'p95', 2)} | "
            f"{cell(s, 'working_set_avg_mib', 'p50')} | {cell(s, 'working_set_max_mib', 'p95')} | "
            f"{cell(s, 'working_set_final_mib', 'p95')} | {cell(s, 'private_max_mib', 'p95')} | "
            f"{cell(s, 'evaluated_fps', 'p50', 2)} / {cell(s, 'fps', 'p50', 2)} | "
            f"{cell(s, 'wakeups_per_second', 'p95', 2)} | "
            f"{cell(s, 'first_frame_ms', 'p95', 0)} | "
            f"{cell(s, 'slots_skipped', 'p95', 0)} / {cell(s, 'slowest_frame_ms', 'p95', 0)} | "
            f"{status} |"
        )
    return "\n".join(lines)


def parse_runs(values: list[str] | None) -> list[tuple[str, str]]:
    if not values:
        return list(DEFAULT_RUNS)
    runs = []
    for value in values:
        scene, _, state = value.partition(":")
        state = state or "animating"
        if state not in STATES or not scene.startswith("scene."):
            raise argparse.ArgumentTypeError(f"bad run {value!r}; use scene.<id>:<state>")
        runs.append((scene, state))
    return runs


def write_report(path: Path, report: dict[str, Any]) -> None:
    """Replace a receipt only after the new JSON has been fully written."""
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = tempfile.NamedTemporaryFile(dir=path.parent, encoding="utf-8", mode="w", delete=False)
    temporary = Path(temp.name)
    try:
        with temp:
            json.dump(report, temp, indent=2)
            temp.write("\n")
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exe", type=Path, default=DEFAULT_EXE)
    parser.add_argument("--build", action="store_true", help="cargo build --release first")
    parser.add_argument("--trials", type=int, default=5)
    parser.add_argument("--seconds", type=int, default=60)
    parser.add_argument("--settle", type=float, default=5.0)
    parser.add_argument(
        "--retries",
        type=int,
        default=3,
        help="re-run a trial the session disturbed (a lock, for example) up to this many times",
    )
    parser.add_argument(
        "--run",
        action="append",
        help="scene.<id>:<state> (repeatable); default: the APP-001 matrix",
    )
    parser.add_argument("--output", type=Path, default=EVIDENCE_DIR)
    parser.add_argument("--no-write", action="store_true", help="print only")
    parser.add_argument("--check", action="store_true", help="exit 1 when a budget is exceeded")
    args = parser.parse_args(argv)
    if sys.platform != "win32":
        parser.error("the daemon and this harness are Windows-only")
    if args.trials < 1 or args.seconds < 2 or args.settle < 0:
        parser.error("--trials >= 1, --seconds >= 2 and --settle >= 0")
    runs = parse_runs(args.run)
    if args.build:
        subprocess.run(
            ["cargo", "build", "--release", "-p", "asciiwall-daemon", "--bin", "asciiwall-daemon"],
            cwd=REPO,
            check=True,
        )
    exe = args.exe.resolve()
    if not exe.is_file():
        parser.error(f"{exe} not found; build it or pass --build")
    cores = os.cpu_count() or 1
    started = _dt.datetime.now(_dt.timezone.utc)
    # The revision the measured binary comes from: taken before the runs, so commits made while
    # a long run is in progress do not relabel it.
    revision = git_revision()
    path = None if args.no_write else args.output / f"{started.date().isoformat()}-{revision}.json"
    checkpoint = path.with_suffix(".partial.json") if path is not None else None
    groups: list[dict[str, Any]] = []
    report = {
        "schema": "asciiwall.daemon-efficiency/1",
        "ticket": "APP-001",
        "revision": revision,
        "started_utc": started.isoformat(timespec="seconds"),
        "finished_utc": None,
        "complete": False,
        "machine": machine_facts(exe),
        "procedure": {
            "surface": "cloaked top-level windows (DWMWA_CLOAK); never WorkerW",
            "trials": args.trials,
            "settle_seconds": args.settle,
            "window_seconds": args.seconds,
            "sampling": "1 Hz GetProcessTimes, GetProcessMemoryInfo, GetProcessHandleCount",
            "warmup": "each trial is a fresh process; the settle period is discarded",
            "cpu_percent": "delta(user + kernel) / delta(wall) / logical cores x 100",
            "aggregation": "p50 and p95 (nearest rank) of per-trial values",
            "settings": "fresh data root: playback.fps 30, power.on-battery reduce, battery-fps 10",
            "power": "fixed at launch: battery state simulates battery, every other state AC",
        },
        "requested_runs": [{"scene": scene, "state": state} for scene, state in runs],
        "groups": groups,
    }
    for scene, state in runs:
        trials: list[Trial] = []
        discarded: list[Trial] = []
        for index in range(args.trials):
            for attempt in range(args.retries + 1):
                print(
                    f"{scene} {state} trial {index + 1}/{args.trials}"
                    + (f" (retry {attempt})" if attempt else ""),
                    file=sys.stderr,
                    flush=True,
                )
                trial = run_trial(exe, scene, state, args.settle, args.seconds, cores)
                if not trial.imposed_reasons or attempt == args.retries:
                    break
                print(
                    f"  discarded: the session imposed {', '.join(trial.imposed_reasons)}",
                    file=sys.stderr,
                    flush=True,
                )
                discarded.append(trial)
            trials.append(trial)
        summary = aggregate(trials)
        single = next(
            (g["summary"] for g in groups if g["scene"] == scene and g["state"] == "animating"),
            None,
        )
        verdicts = evaluate(scene, state, summary, single)
        disturbed = sorted({reason for t in trials for reason in t.imposed_reasons})
        if disturbed:
            verdicts.append(
                Verdict("valid", "imposed_reasons", float(len(disturbed)), "none", False)
            )
        groups.append(
            {
                "scene": scene,
                "state": state,
                "summary": {k: {q: _round(v) for q, v in s.items()} for k, s in summary.items()},
                "verdicts": [v.as_json() for v in verdicts],
                "trials": [t.as_json() for t in trials],
                "discarded_trials": [t.as_json() for t in discarded],
            }
        )
        if checkpoint is not None:
            write_report(checkpoint, report)
            print(f"checkpointed {len(groups)}/{len(runs)} cases to {checkpoint}", file=sys.stderr, flush=True)
    print(markdown_table(groups))
    if path is not None:
        report["finished_utc"] = _dt.datetime.now(_dt.timezone.utc).isoformat(timespec="seconds")
        report["complete"] = True
        write_report(path, report)
        checkpoint.unlink(missing_ok=True)
        print(f"\nwrote {path.relative_to(REPO) if path.is_relative_to(REPO) else path}")
    failed = [
        f"{g['scene']} {g['state']}: {v['budget']} {v['metric']} = {v['value']} ({v['limit']})"
        for g in groups
        for v in g["verdicts"]
        if not v["passed"]
    ]
    for line in failed:
        print(f"BUDGET EXCEEDED {line}", file=sys.stderr)
    return 1 if args.check and failed else 0


if __name__ == "__main__":
    sys.exit(main())
