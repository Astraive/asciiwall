#!/usr/bin/env python3
"""APP-001 daemon efficiency harness (docs/ui/app-design.md#daemon-efficiency-budgets).

Launches the release `asciiwall-daemon.exe` in its measurement mode and samples it from outside,
using only the Python standard library and `ctypes`:

    python scripts/measure-daemon.py --trials 5 --seconds 60 --check

Every trial runs a fresh daemon with its own temporary data root, a private controller namespace
and `--measure-surface cloaked`: frames are rendered by the real renderer and presented through
DXGI into cloaked top-level windows, so the harness never attaches to WorkerW, never changes the
real desktop, registry, sign-in startup or file associations, and never touches another
AsciiWall process (such as a wallpaper running from another folder). Scene and state are chosen
with launch flags (`--measure-scene`, `--measure-state`) instead of IPC overrides, so a measuring
build exposes no test-only control surface.

The fps budgets are checked on evaluated frames (scene evaluations on a slot of the cap): a frame
whose cells did not change is evaluated but deliberately not presented, so presented fps of a
scene that changes more slowly than the cap (matrix rain steps at about 10 Hz) is reported, not
gated.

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
STATES = ("animating", "paused", "covered", "battery")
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
E8_FIRST_FRAME_MS = 1500.0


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
        handles_min=min(s.handles for s in samples),
        handles_max=max(s.handles for s in samples),
        fps=fps,
        evaluated_fps=evaluated,
        frames_in_window=frames,
        wakeups_per_second=wakeups,
        idle_trims=trims,
        first_frame_ms=float(first_frame) if first_frame is not None else None,
        fps_cap=cap,
        samples=len(samples),
        imposed_reasons=imposed_reasons(state, stats),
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


def run_trial(
    exe: Path, scene: str, state: str, settle: float, seconds: int, cores: int
) -> Trial:
    root = Path(tempfile.mkdtemp(prefix="asciiwall-measure-"))
    stats_path = root / "data" / "measure-stats.json"
    lifetime = math.ceil(settle + seconds) + 4
    command = [
        str(exe),
        "--data-root",
        str(root),
        "--no-tray",
        "--measure-surface",
        "cloaked",
        "--measure-state",
        state,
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
        for _ in range(seconds):
            time.sleep(max(0.0, samples[0].wall + len(samples) - time.perf_counter()))
            if popen.poll() is not None:
                raise RuntimeError(f"daemon exited while sampling with {popen.returncode}")
            samples.append(sample(process, stats_path))
        trial = summarize(scene, state, samples, cores)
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
)


def aggregate(trials: list[Trial]) -> dict[str, dict[str, float]]:
    result: dict[str, dict[str, float]] = {}
    for key in AGGREGATED:
        values = [getattr(t, key) for t in trials if getattr(t, key) is not None]
        if values:
            result[key] = {"p50": percentile(values, 0.5), "p95": percentile(values, 0.95)}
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


def evaluate(scene: str, state: str, summary: dict[str, dict[str, float]]) -> list[Verdict]:
    """The E-budget checks for one scene and state, on p95 (the worst of five trials)."""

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

    verdicts: list[Verdict] = []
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
        status = "pass" if not failed else "FAIL: " + ", ".join(failed)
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
    groups: list[dict[str, Any]] = []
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
        verdicts = evaluate(scene, state, summary)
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
    report = {
        "schema": "asciiwall.daemon-efficiency/1",
        "ticket": "APP-001",
        "revision": revision,
        "started_utc": started.isoformat(timespec="seconds"),
        "finished_utc": _dt.datetime.now(_dt.timezone.utc).isoformat(timespec="seconds"),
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
        "groups": groups,
    }
    table = markdown_table(groups)
    print(table)
    if not args.no_write:
        args.output.mkdir(parents=True, exist_ok=True)
        path = args.output / f"{started.date().isoformat()}-{revision}.json"
        path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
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
