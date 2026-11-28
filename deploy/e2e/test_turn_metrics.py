#!/usr/bin/env python3
"""turn_metrics.py: reading siphon-rtp's TURN series and watching them over a call."""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import turn_metrics  # noqa: E402

# The exposition as siphon-rtp v0.30.0 renders it with TURN seen at work: the HELP and TYPE lines it writes
# (crates/siphon-rtp-engine/src/metrics.rs) with one UDP allocation alive and some bytes relayed.
EXPOSITION = """\
# HELP siphon_rtp_calls Calls.
# TYPE siphon_rtp_calls gauge
siphon_rtp_calls 1
# HELP siphon_rtp_turn_allocations Live TURN allocations, by the transport the client reached the server over.
# TYPE siphon_rtp_turn_allocations gauge
siphon_rtp_turn_allocations{transport="udp"} 1
siphon_rtp_turn_allocations{transport="tcp"} 0
siphon_rtp_turn_allocations{transport="tls"} 0
# HELP siphon_rtp_turn_relayed_bytes_total Payload bytes the TURN server has relayed, by direction.
# TYPE siphon_rtp_turn_relayed_bytes_total counter
siphon_rtp_turn_relayed_bytes_total{direction="client_to_peer"} 4096
siphon_rtp_turn_relayed_bytes_total{direction="peer_to_client"} 2048
# HELP siphon_rtp_turn_refused_total TURN requests refused.
# TYPE siphon_rtp_turn_refused_total counter
siphon_rtp_turn_refused_total{reason="unauthorized"} 2
siphon_rtp_turn_refused_total{reason="stale_nonce"} 0
siphon_rtp_turn_refused_total{reason="quota"} 0
siphon_rtp_turn_refused_total{reason="peer_denied"} 0
"""


def exposition(allocations, client_to_peer, peer_to_client):
    return (
        'siphon_rtp_turn_allocations{transport="udp"} %d\n'
        'siphon_rtp_turn_relayed_bytes_total{direction="client_to_peer"} %d\n'
        'siphon_rtp_turn_relayed_bytes_total{direction="peer_to_client"} %d\n'
    ) % (allocations, client_to_peer, peer_to_client)


class Parse(unittest.TestCase):
    def test_it_reads_the_three_series_by_label_and_ignores_the_rest(self):
        self.assertEqual(
            turn_metrics.parse(EXPOSITION),
            {
                "allocations": {"udp": 1, "tcp": 0, "tls": 0},
                "relayed_bytes": {"client_to_peer": 4096, "peer_to_client": 2048},
                "refused": {"unauthorized": 2, "stale_nonce": 0, "quota": 0, "peer_denied": 0},
            },
        )

    def test_a_build_without_turn_reads_as_no_series_and_not_as_zeros(self):
        self.assertEqual(
            turn_metrics.parse("siphon_rtp_calls 1\n"),
            {"allocations": {}, "relayed_bytes": {}, "refused": {}},
        )


class Watch(unittest.TestCase):
    def test_it_reports_the_most_allocations_alive_at_once_which_the_last_reading_has_forgotten(self):
        readings = iter(
            [
                exposition(0, 0, 0),
                exposition(1, 1000, 500),
                exposition(1, 9000, 7000),
                exposition(0, 9000, 7000),
            ]
        )
        now = [0.0]

        def clock():
            return now[0]

        def sleep(seconds):
            now[0] += seconds

        summary = turn_metrics.watch(lambda: next(readings), 0.75, interval=0.25, clock=clock, sleep=sleep)
        self.assertEqual(summary["peak_allocations"], 1)
        self.assertEqual(turn_metrics.total(summary["last"]["allocations"]), 0)
        self.assertEqual(summary["relayed_bytes_before"], 0)
        self.assertEqual(summary["relayed_bytes_after"], 16000)
        self.assertEqual(summary["poll_failures"], 0)

    def test_a_call_that_used_no_relay_reads_as_no_allocation_and_no_bytes(self):
        # The positive control for the test above: the same watch over an idle server finds nothing.
        now = [0.0]
        summary = turn_metrics.watch(
            lambda: exposition(0, 0, 0),
            0.5,
            interval=0.25,
            clock=lambda: now[0],
            sleep=lambda seconds: now.__setitem__(0, now[0] + seconds),
        )
        self.assertEqual(summary["peak_allocations"], 0)
        self.assertEqual(summary["relayed_bytes_after"] - summary["relayed_bytes_before"], 0)

    def test_a_failed_poll_is_counted_and_a_server_that_never_answered_is_no_reading(self):
        def refuse():
            raise ConnectionRefusedError("down")

        now = [0.0]
        summary = turn_metrics.watch(
            refuse,
            0.5,
            interval=0.25,
            clock=lambda: now[0],
            sleep=lambda seconds: now.__setitem__(0, now[0] + seconds),
        )
        self.assertIsNone(summary["first"])
        self.assertEqual(summary["poll_failures"], 3)


if __name__ == "__main__":
    unittest.main()
