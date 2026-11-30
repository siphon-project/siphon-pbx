#!/usr/bin/env python3
"""leak_gate.py: the gate can fail, and it does not fail on noise."""

import contextlib
import io
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import leak_gate  # noqa: E402

CALLS = 400
BUDGET = 1024


def reading(allocated=50_000_000, sessions=0, offers=0, deletes=0, dialogs=0, in_progress=0, **extra):
    engine = {
        "siphon_rtp_sessions": sessions,
        "siphon_rtp_transcode_sessions": 0,
        "siphon_rtp_conference_rooms": 0,
        "siphon_rtp_ws_tees": 0,
        "siphon_rtp_jemalloc_allocated_bytes": allocated,
        "siphon_rtp_offers_total": offers,
        "siphon_rtp_deletes_total": deletes,
    }
    engine.update(extra)
    return {"engine": engine, "sip_dialogs": dialogs, "calls_started": 0, "calls_in_progress": in_progress}


def stages(first, second, jitter=(0, 0, 0), calls=CALLS):
    """The three stages of a run whose bursts grew the allocation by `first` and `second` bytes in total, each
    stage read three times with `jitter` bytes of idle wobble, every burst counted by the engine."""
    base = 50_000_000
    levels = [base, base + first, base + first + second]
    counted = [0, calls, 2 * calls]
    return [
        [reading(allocated=level + wobble, offers=count, deletes=count) for wobble in (0, jitter[index], 0)]
        for index, (level, count) in enumerate(zip(levels, counted))
    ]


class Registries(unittest.TestCase):
    def test_a_registry_back_at_its_baseline_is_not_stuck(self):
        self.assertEqual(leak_gate.stuck(reading(sessions=1), reading(sessions=1)), [])

    def test_a_session_left_alive_is_named(self):
        self.assertEqual(
            leak_gate.stuck(reading(sessions=0), reading(sessions=1)),
            [("siphon_rtp_sessions", 0, 1)],
        )

    def test_each_registry_is_watched_not_only_the_session_gauge(self):
        for name in ("siphon_rtp_ws_tees", "siphon_rtp_conference_rooms", "siphon_rtp_transcode_sessions"):
            with self.subTest(name=name):
                found = leak_gate.stuck(reading(), reading(**{name: 2}))
                self.assertEqual([entry[0] for entry in found], [name])

    def test_an_open_dialog_and_a_call_in_progress_are_named_too(self):
        found = leak_gate.stuck(reading(), reading(dialogs=1, in_progress=1))
        self.assertEqual(
            sorted(entry[0] for entry in found),
            ["siphon-pbx calls in progress", "siphon-sip open dialogs"],
        )

    def test_a_registry_below_its_baseline_is_not_stuck(self):
        self.assertEqual(leak_gate.stuck(reading(sessions=2), reading(sessions=0)), [])

    def test_a_reading_with_no_session_gauge_cannot_be_gated(self):
        broken = reading()
        del broken["engine"]["siphon_rtp_sessions"]
        with self.assertRaises(leak_gate.GateError):
            leak_gate.stuck(broken, broken)

    def test_at_rest_means_equal_registries_and_no_call(self):
        self.assertTrue(leak_gate.same(reading(), reading()))
        self.assertFalse(leak_gate.same(reading(), reading(sessions=1)))
        self.assertFalse(leak_gate.same(reading(in_progress=1), reading(in_progress=1)))


class Memory(unittest.TestCase):
    def test_a_leak_of_a_couple_of_kilobytes_a_call_fails(self):
        # 2048 bytes per call, in both bursts: what a forgotten per-call record looks like.
        verdict = leak_gate.judge(stages(2048 * CALLS, 2048 * CALLS), CALLS, BUDGET)
        self.assertTrue(verdict["leak"])
        self.assertEqual(verdict["bytes_per_call"], [2048.0, 2048.0])

    def test_a_flat_engine_passes_with_a_positive_control_beside_it(self):
        # The same arithmetic as the failing case above, so the pass is not a gate that never fails.
        flat = leak_gate.judge(stages(3_000, -1_000, jitter=(800, 800, 800)), CALLS, BUDGET)
        self.assertFalse(flat["leak"])
        self.assertEqual(flat["unreached"], [])
        leaky = leak_gate.judge(stages(3_000 + 2048 * CALLS, -1_000 + 2048 * CALLS), CALLS, BUDGET)
        self.assertTrue(leaky["leak"])

    def test_growth_in_one_burst_only_is_noise_and_does_not_fail(self):
        verdict = leak_gate.judge(stages(2_000_000, 1_500), CALLS, BUDGET)
        self.assertFalse(verdict["leak"])
        self.assertGreater(verdict["noise_bytes_per_call"], 1_000)

    def test_a_leak_just_under_the_budget_is_not_seen_and_one_just_over_is(self):
        under = leak_gate.judge(stages(BUDGET * CALLS, BUDGET * CALLS), CALLS, BUDGET)
        over = leak_gate.judge(stages((BUDGET + 1) * CALLS, (BUDGET + 1) * CALLS), CALLS, BUDGET)
        self.assertFalse(under["leak"])
        self.assertTrue(over["leak"])

    def test_the_twenty_byte_leak_of_the_four_hour_soak_is_below_the_floor(self):
        # Stated so the limit is on record and not implied: this gate does not catch it.
        verdict = leak_gate.judge(stages(20 * CALLS, 20 * CALLS), CALLS, BUDGET)
        self.assertFalse(verdict["leak"])

    def test_a_stage_is_the_median_of_its_readings_so_one_odd_read_does_not_move_it(self):
        three = stages(0, 0)
        three[1][1]["engine"]["siphon_rtp_jemalloc_allocated_bytes"] += 50_000_000
        verdict = leak_gate.judge(three, CALLS, BUDGET)
        self.assertFalse(verdict["leak"])
        self.assertGreater(verdict["idle_jitter_bytes"][1], 0)

    def test_a_burst_the_engine_did_not_count_is_reported_not_passed(self):
        stalled = stages(0, 0)
        for reading_after in stalled[2]:
            reading_after["engine"]["siphon_rtp_deletes_total"] = CALLS  # burst 2 added none
        verdict = leak_gate.judge(stalled, CALLS, BUDGET)
        self.assertEqual([entry["burst"] for entry in verdict["unreached"]], [2])
        self.assertEqual(verdict["unreached"][0]["series"], leak_gate.DELETES)

    def test_an_engine_that_cannot_read_its_allocator_is_an_error_not_a_flat_series(self):
        with self.assertRaises(leak_gate.GateError):
            leak_gate.judge(stages(0, 0, calls=CALLS)[:2] + [[reading(allocated=0)]], CALLS, BUDGET)

    def test_a_missing_allocator_series_is_an_error(self):
        gone = stages(0, 0)
        del gone[0][0]["engine"]["siphon_rtp_jemalloc_allocated_bytes"]
        with self.assertRaises(leak_gate.GateError):
            leak_gate.judge(gone, CALLS, BUDGET)


class CommandLine(unittest.TestCase):
    def write(self, directory, name, readings):
        path = os.path.join(directory, name)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write("".join(json.dumps(item) + "\n" for item in readings))
        return path

    def run_main(self, *arguments):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(io.StringIO()):
            status = leak_gate.main(["leak_gate.py", *map(str, arguments)])
        return status, output.getvalue()

    def test_judge_exits_one_on_a_leak_and_zero_on_a_flat_run_and_prints_the_numbers(self):
        with tempfile.TemporaryDirectory() as directory:
            for name, growth, expected in (("leaky", 2048 * CALLS, 1), ("flat", 100, 0)):
                with self.subTest(name=name):
                    paths = [self.write(directory, "%s-%d" % (name, index), stage)
                             for index, stage in enumerate(stages(growth, growth))]
                    status, output = self.run_main("judge", CALLS, BUDGET, *paths)
                    self.assertEqual(status, expected)
                    self.assertTrue(output.startswith("LEAK_GATE {"))

    def test_stuck_exits_one_for_a_call_left_up_and_zero_once_it_is_down(self):
        with tempfile.TemporaryDirectory() as directory:
            baseline = self.write(directory, "baseline", [reading()])
            up = self.write(directory, "up", [reading(sessions=1)])
            down = self.write(directory, "down", [reading()])
            self.assertEqual(self.run_main("stuck", baseline, up)[0], 1)
            self.assertEqual(self.run_main("stuck", baseline, down)[0], 0)

    def test_a_reading_that_cannot_be_judged_exits_two(self):
        with tempfile.TemporaryDirectory() as directory:
            broken = self.write(directory, "broken", [{"engine": None}])
            self.assertEqual(self.run_main("stuck", broken, broken)[0], 2)


if __name__ == "__main__":
    unittest.main()
