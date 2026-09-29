#!/usr/bin/env python3
"""pick_address.py: which /24 of 127.0.0.0/8 a host-namespace end-to-end run is given.

The walk is what these cover, with the binding injected, so they need no socket and no network. The
binding itself is proven by the thing it exists for: two host-namespace runs at once, in CI.
"""

import unittest

import pick_address


class Candidates(unittest.TestCase):
    def test_it_starts_where_it_was_asked_to(self):
        self.assertEqual(next(pick_address.candidates(7)), 7)

    def test_it_offers_every_octet_once_and_none_that_is_withheld(self):
        offered = list(pick_address.candidates(200))
        self.assertEqual(len(offered), len(set(offered)))
        self.assertEqual(
            sorted(offered),
            list(range(pick_address.FIRST_OCTET, pick_address.LAST_OCTET + 1)),
        )
        # 0 is where a plain `docker compose up` and the deployment sit; a run must never take it.
        self.assertNotIn(0, offered)
        self.assertNotIn(255, offered)

    def test_it_wraps_rather_than_running_off_the_end(self):
        offered = list(pick_address.candidates(pick_address.LAST_OCTET))
        self.assertEqual(offered[0], pick_address.LAST_OCTET)
        self.assertEqual(offered[1], pick_address.FIRST_OCTET)

    def test_a_start_outside_the_range_is_folded_into_it(self):
        # The caller derives the start from a checksum, so it arrives as any integer at all.
        for start in (0, 255, 1_000_003, -4):
            with self.subTest(start=start):
                first = next(pick_address.candidates(start))
                self.assertGreaterEqual(first, pick_address.FIRST_OCTET)
                self.assertLessEqual(first, pick_address.LAST_OCTET)


class Pick(unittest.TestCase):
    def test_it_takes_the_first_choice_when_that_one_is_free(self):
        self.assertEqual(pick_address.pick(9, is_free=lambda _: True), "127.0.9")

    def test_it_walks_past_a_taken_address(self):
        # The case the whole walk exists for: a hash that lands on a /24 another run already holds. Without
        # it, two runs whose project names collide would both try to bind the same ports.
        taken = {"127.0.9", "127.0.10"}
        self.assertEqual(
            pick_address.pick(9, is_free=lambda prefix: prefix not in taken),
            "127.0.11",
        )

    def test_it_refuses_rather_than_returning_an_address_it_cannot_have(self):
        # Loudly, because the alternative is handing back a taken address and letting the stack fail to
        # bind several minutes later with nothing saying why.
        with self.assertRaises(SystemExit):
            pick_address.pick(9, is_free=lambda _: False)

    def test_the_addresses_it_returns_are_a_prefix_two_more_octets_go_on(self):
        # telephony.sh appends `.1` for the stack and `.2` for a source no trunk of the run names, so a
        # prefix that already carried a host part would silently build a nonsense address.
        prefix = pick_address.pick(3, is_free=lambda _: True)
        self.assertEqual(prefix.count("."), 2)
        self.assertTrue(prefix.startswith("127.0."))


if __name__ == "__main__":
    unittest.main()
