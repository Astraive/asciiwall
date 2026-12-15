#!/usr/bin/env python3
"""Aggregation and budget scenarios for scripts/measure-daemon.py (APP-001).

These run without launching the daemon: trials are built from synthetic one-second samples.
"""
from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
_SPEC = importlib.util.spec_from_file_location("measure_daemon", ROOT / "scripts" / "measure-daemon.py")
assert _SPEC and _SPEC.loader
M = importlib.util.module_from_spec(_SPEC)
sys.modules["measure_daemon"] = M
_SPEC.loader.exec_module(M)

MIB = 1024 * 1024


def samples(
    seconds: int,
    cpu_per_second: float,
    working_set_mib: float,
    private_mib: float,
    fps: float,
    evaluated_fps: float,
    wakeups_per_second: float,
    final_working_set_mib: float | None = None,
) -> list:
    result = []
    for second in range(seconds + 1):
        last = second == seconds
        working_set = final_working_set_mib if last and final_working_set_mib else working_set_mib
        result.append(
            M.Sample(
                wall=float(second),
                cpu_seconds=cpu_per_second * second,
                working_set=int(working_set * MIB),
                peak_working_set=int(working_set_mib * MIB),
                private=int(private_mib * MIB),
                handles=300,
                stats={
                    "uptime_ms": 5_000 + second * 1_000,
                    "frames_presented": int(fps * second),
                    "frames_evaluated": int(evaluated_fps * second),
                    "wakeups": int(wakeups_per_second * second),
                    "idle_trims": 1 if last else 0,
                    "first_frame_ms": 400,
                    "fps_cap": 30,
                },
            )
        )
    return result


class MeasureDaemonTests(unittest.TestCase):
    def test_cpu_is_task_manager_style_over_all_logical_cores(self) -> None:
        trial = M.summarize("scene.particles", "animating", samples(60, 0.16, 90, 60, 30, 30, 31), 16)
        self.assertAlmostEqual(trial.single_core_percent, 16.0, places=6)
        self.assertAlmostEqual(trial.cpu_percent, 1.0, places=6)
        self.assertAlmostEqual(trial.fps, 30.0, places=6)
        self.assertAlmostEqual(trial.evaluated_fps, 30.0, places=6)
        self.assertEqual(trial.frames_in_window, 1_800)

    def test_percentiles_are_nearest_rank(self) -> None:
        values = [5.0, 1.0, 4.0, 2.0, 3.0]
        self.assertEqual(M.percentile(values, 0.5), 3.0)
        self.assertEqual(M.percentile(values, 0.95), 5.0, "p95 of five trials is the worst")

    def test_an_animating_scene_within_budget_passes_every_check(self) -> None:
        trials = [
            M.summarize("scene.particles", "animating", samples(60, 0.10, 80, 60, 30, 30, 31), 16)
            for _ in range(5)
        ]
        verdicts = M.evaluate("scene.particles", "animating", M.aggregate(trials))
        self.assertTrue(all(v.passed for v in verdicts), [v for v in verdicts if not v.passed])
        self.assertEqual({v.budget for v in verdicts}, {"E2", "E8"})

    def test_memory_and_a_missed_cap_fail_the_check(self) -> None:
        trials = [
            M.summarize("scene.matrix", "animating", samples(60, 0.10, 120, 150, 10, 25, 31), 16)
        ]
        failed = {v.metric for v in M.evaluate("scene.matrix", "animating", M.aggregate(trials)) if not v.passed}
        self.assertEqual(failed, {"private_max_mib", "working_set_max_mib", "evaluated_fps"})

    def test_presented_fps_below_the_cap_is_reported_not_gated(self) -> None:
        # Matrix rain changes at about 10 Hz: frames are evaluated at the cap, presented on change.
        trials = [
            M.summarize("scene.matrix", "animating", samples(60, 0.10, 80, 60, 10, 30, 31), 16)
        ]
        verdicts = M.evaluate("scene.matrix", "animating", M.aggregate(trials))
        self.assertTrue(all(v.passed for v in verdicts))

    def test_hidden_states_need_no_frames_rare_wakeups_and_a_trimmed_working_set(self) -> None:
        good = samples(60, 0.0001, 110, 150, 0, 0, 0.5, final_working_set_mib=20)
        verdicts = M.evaluate("scene.particles", "paused", M.aggregate([M.summarize("scene.particles", "paused", good, 16)]))
        self.assertTrue(all(v.passed for v in verdicts), [v for v in verdicts if not v.passed])
        self.assertEqual({v.budget for v in verdicts}, {"E1"})
        untrimmed = samples(60, 0.0001, 110, 150, 0, 0, 0.5)
        failed = {
            v.metric
            for v in M.evaluate(
                "scene.particles", "covered", M.aggregate([M.summarize("scene.particles", "covered", untrimmed, 16)])
            )
            if not v.passed
        }
        self.assertEqual(failed, {"working_set_final_mib"})

    def test_battery_checks_the_reduced_cap(self) -> None:
        trials = [M.summarize("scene.particles", "battery", samples(60, 0.05, 80, 60, 10, 10, 11), 16)]
        verdicts = M.evaluate("scene.particles", "battery", M.aggregate(trials))
        self.assertIn(("E4", "evaluated_fps"), {(v.budget, v.metric) for v in verdicts})
        self.assertTrue(all(v.passed for v in verdicts))

    def test_a_trial_the_session_disturbed_is_flagged(self) -> None:
        locked = samples(60, 0.0001, 110, 150, 0, 0, 0.5)
        locked[30].stats["pause_reasons"] = ["session_locked"]
        trial = M.summarize("scene.wave", "animating", locked, 16)
        self.assertEqual(trial.imposed_reasons, ["pause:session_locked"])
        # The reason a state asks for is not a disturbance.
        covered = samples(60, 0.0001, 110, 150, 0, 0, 0.5)
        for sample in covered:
            sample.stats["hidden_reasons"] = ["measure_override"]
        self.assertEqual(M.summarize("scene.wave", "covered", covered, 16).imposed_reasons, [])
        paused = samples(60, 0.0001, 110, 150, 0, 0, 0.5)
        for sample in paused:
            sample.stats["pause_reasons"] = ["user"]
        self.assertEqual(M.summarize("scene.wave", "paused", paused, 16).imposed_reasons, [])
        self.assertEqual(
            M.summarize("scene.wave", "battery", paused, 16).imposed_reasons, ["pause:user"]
        )

    def test_runs_are_parsed_strictly(self) -> None:
        self.assertEqual(M.parse_runs(["scene.wave:battery", "scene.noise"]), [("scene.wave", "battery"), ("scene.noise", "animating")])
        for bad in ("wave:battery", "scene.wave:asleep"):
            with self.assertRaises(Exception):
                M.parse_runs([bad])
        self.assertEqual(M.parse_runs(None), list(M.DEFAULT_RUNS))

    def test_the_markdown_table_marks_failures(self) -> None:
        trial = M.summarize("scene.matrix", "animating", samples(60, 0.10, 120, 150, 10, 30, 31), 16)
        summary = M.aggregate([trial])
        group = {
            "scene": "scene.matrix",
            "state": "animating",
            "summary": summary,
            "verdicts": [v.as_json() for v in M.evaluate("scene.matrix", "animating", summary)],
        }
        table = M.markdown_table([group])
        self.assertIn("| scene.matrix | animating |", table)
        self.assertIn("FAIL: E2 private_max_mib", table)


if __name__ == "__main__":
    unittest.main()
