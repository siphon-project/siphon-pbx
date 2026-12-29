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


def stages(*per_call, jitter=0, calls=CALLS):
    """The stages of a run whose measured bursts kept `per_call` bytes a call each, every stage read three times
    with `jitter` bytes of idle wobble in the middle read, every burst counted by the engine. Bursts left out are
    flat, so `stages(2048)` is eight bursts of which the first kept 2048 bytes a call."""
    growth = list(per_call) + [0] * (leak_gate.MEASURED_BURSTS - len(per_call))
    level = 50_000_000
    levels = [level]
    for value in growth:
        level += value * calls
        levels.append(level)
    return [
        [reading(allocated=level + wobble, deletes=index * calls) for wobble in (0, jitter, 0)]
        for index, level in enumerate(levels)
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
    def test_a_leak_of_a_couple_of_kilobytes_a_call_on_every_burst_fails(self):
        # What a forgotten per-call record looks like: the same bytes kept by every burst, the eighth as the first.
        verdict = leak_gate.judge(stages(*[2048] * 8), CALLS, BUDGET)
        self.assertTrue(verdict["leak"])
        self.assertEqual(verdict["bytes_per_call"], [2048.0] * 8)
        self.assertEqual(verdict["judged_bursts"], [5, 6, 7, 8])

    def test_the_two_failing_runs_flatten_and_pass_beside_a_leak_of_the_same_start(self):
        # The first two bursts of the runs that failed the two-burst gate (siphon-rtp 1.12.0, 2026-12-28 and
        # 2026-12-29), then the flattening siphon-rtp's heap profile showed. The control is the same start with a
        # real leak under it, so the pass is the rule and not a gate that cannot fail.
        for name, start in (("2026-12-28", [1371.54, 1353.9]), ("2026-12-29", [1085.18, 1222.98])):
            with self.subTest(run=name):
                bounded = leak_gate.judge(stages(*start, 300, 80, 10, -40, 25, -15), CALLS, BUDGET)
                self.assertFalse(bounded["leak"])
                leaking = leak_gate.judge(
                    stages(*[value + 1100 for value in start + [300, 80, 10, -40, 25, -15]]), CALLS, BUDGET
                )
                self.assertTrue(leaking["leak"])

    def test_a_green_runs_swing_between_bursts_passes(self):
        # A green two-burst run grew a lot and gave most of it back: 2291.78 then -1658.44 bytes a call.
        verdict = leak_gate.judge(stages(2291.78, -1658.44, 900, -700, 1500, -1200, 600, -300), CALLS, BUDGET)
        self.assertFalse(verdict["leak"])

    def test_growth_in_one_later_burst_only_is_noise_and_does_not_fail(self):
        verdict = leak_gate.judge(stages(0, 0, 0, 0, 0, 5_000, 0, 0), CALLS, BUDGET)
        self.assertFalse(verdict["leak"])
        self.assertGreater(verdict["noise_bytes_per_call"], 1_000)

    def test_the_earlier_half_is_reported_and_not_judged(self):
        verdict = leak_gate.judge(stages(9_000, 9_000, 9_000, 9_000), CALLS, BUDGET)
        self.assertFalse(verdict["leak"])
        self.assertEqual(verdict["bytes_per_call"][:4], [9000.0] * 4)

    def test_a_leak_just_under_the_budget_is_not_seen_and_one_just_over_is(self):
        under = leak_gate.judge(stages(*[BUDGET] * 8), CALLS, BUDGET)
        over = leak_gate.judge(stages(*[BUDGET + 1] * 8), CALLS, BUDGET)
        self.assertFalse(under["leak"])
        self.assertTrue(over["leak"])

    def test_the_twenty_byte_leak_of_the_four_hour_soak_is_below_the_floor(self):
        # Stated so the limit is on record and not implied: this gate does not catch it.
        verdict = leak_gate.judge(stages(*[20] * 8), CALLS, BUDGET)
        self.assertFalse(verdict["leak"])

    def test_a_stage_is_the_median_of_its_readings_so_one_odd_read_does_not_move_it(self):
        odd = stages()
        odd[6][1]["engine"]["siphon_rtp_jemalloc_allocated_bytes"] += 50_000_000
        verdict = leak_gate.judge(odd, CALLS, BUDGET)
        self.assertFalse(verdict["leak"])
        self.assertGreater(verdict["idle_jitter_bytes"][6], 0)

    def test_a_burst_the_engine_did_not_count_is_reported_not_passed(self):
        stalled = stages()
        for later in stalled[7:]:
            for reading_after in later:
                reading_after["engine"]["siphon_rtp_deletes_total"] -= CALLS  # burst 7 added none
        verdict = leak_gate.judge(stalled, CALLS, BUDGET)
        self.assertEqual([entry["burst"] for entry in verdict["unreached"]], [7])
        self.assertEqual(verdict["unreached"][0]["series"], leak_gate.DELETES)

    def test_too_few_bursts_for_a_trend_are_an_error(self):
        with self.assertRaises(leak_gate.GateError):
            leak_gate.judge(stages()[:4], CALLS, BUDGET)
        # The smallest run that is judged: four bursts, two of them in the later half.
        self.assertFalse(leak_gate.judge(stages()[:5], CALLS, BUDGET)["leak"])

    def test_an_engine_that_cannot_read_its_allocator_is_an_error_not_a_flat_series(self):
        with self.assertRaises(leak_gate.GateError):
            leak_gate.judge(stages()[:-1] + [[reading(allocated=0)]], CALLS, BUDGET)

    def test_a_missing_allocator_series_is_an_error(self):
        gone = stages()
        del gone[0][0]["engine"]["siphon_rtp_jemalloc_allocated_bytes"]
        with self.assertRaises(leak_gate.GateError):
            leak_gate.judge(gone, CALLS, BUDGET)


class Wiring(unittest.TestCase):
    def test_telephony_runs_as_many_bursts_as_the_gate_judges(self):
        script = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "telephony.sh"), encoding="utf-8").read()
        self.assertIn("\nleak_bursts=%d\n" % leak_gate.MEASURED_BURSTS, script)
        self.assertIn("\nleak_budget=%d\n" % leak_gate.BUDGET_BYTES_PER_CALL, script)
        self.assertIn("\nleak_calls=%d\n" % leak_gate.CALLS_PER_BURST, script)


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
            for name, per_call, expected in (("leaky", 2048, 1), ("flat", 0.25, 0)):
                with self.subTest(name=name):
                    paths = [self.write(directory, "%s-%d" % (name, index), stage)
                             for index, stage in enumerate(stages(*[per_call] * 8))]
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
