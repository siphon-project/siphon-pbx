"""call_events_check.py reads the stream the way the PBX's own tests would not: from text, as a client does."""

import base64
import json
import unittest

import call_events_check as check


def cursor(number: int) -> str:
    return base64.urlsafe_b64encode(str(number).encode()).decode().rstrip("=")


def block(number: int, kind: str, sip_call_id: str, call_id: str = "c1", **fields) -> str:
    data = {
        "id": cursor(number),
        "type": kind,
        "at": "2026-12-25T10:00:00Z",
        "call_id": call_id,
        "sip_call_id": sip_call_id,
        "external_ref": None,
        **fields,
    }
    return f"id: {cursor(number)}\nevent: {kind}\ndata: {json.dumps(data)}\n\n"


QUEUE = {"queue": {"id": "q", "name": "Support"}}


def answered_call(first: int = 1, sip: str = "a@example.invalid") -> str:
    return "".join(
        [
            block(first, "call.started", sip),
            block(first + 1, "queue.entered", sip, **QUEUE),
            block(first + 2, "queue.offered", sip, agent={"extension": "301"}, **QUEUE),
            block(first + 3, "call.ringing", sip, extension="301"),
            block(first + 4, "queue.answered", sip, agent={"extension": "301"}, **QUEUE),
            block(first + 5, "call.answered", sip, extension="301"),
            block(first + 6, "call.ended", sip),
        ]
    )


def abandoned_call(first: int, sip: str = "b@example.invalid") -> str:
    return "".join(
        [
            block(first, "call.started", sip, call_id="c2"),
            block(first + 1, "queue.entered", sip, call_id="c2", **QUEUE),
            block(first + 2, "queue.left", sip, call_id="c2", reason="abandoned", **QUEUE),
            block(first + 3, "call.ended", sip, call_id="c2"),
        ]
    )


class ParseTests(unittest.TestCase):
    def test_comments_and_a_cut_short_block_are_not_events(self):
        text = ": keep-alive\n\n" + block(1, "call.started", "a@example.invalid") + "id: 2\nevent: call.en"
        frames = check.parse(text)
        self.assertEqual([frame["event"] for frame in frames], ["call.started"])

    def test_the_cursor_is_the_decimal_text_in_base64url(self):
        # Independent of our encoder: base64url of "73".
        self.assertEqual(check.sequence_number("NzM"), 73)


class AnsweredTests(unittest.TestCase):
    def test_the_full_ladder_under_one_call_id_passes_and_names_the_call(self):
        frames = check.parse(answered_call())
        self.assertEqual(check.check_answered(frames, "a@example.invalid", "301"), "c1")

    def test_a_missing_event_fails(self):
        text = answered_call().replace(block(4, "call.ringing", "a@example.invalid", extension="301"), "")
        with self.assertRaises(check.Mismatch):
            check.check_answered(check.parse(text), "a@example.invalid", "301")

    def test_the_wrong_agent_fails(self):
        with self.assertRaises(check.Mismatch):
            check.check_answered(check.parse(answered_call()), "a@example.invalid", "302")

    def test_a_second_call_id_inside_one_call_fails(self):
        text = answered_call().replace('"call_id": "c1"', '"call_id": "c9"', 1)
        with self.assertRaises(check.Mismatch):
            check.check_answered(check.parse(text), "a@example.invalid", "301")

    def test_ids_that_do_not_increase_fail(self):
        text = answered_call(5) + answered_call(1, "z@example.invalid")
        with self.assertRaises(check.Mismatch):
            check.check_answered(check.parse(text), "a@example.invalid", "301")

    def test_an_sse_event_name_that_disagrees_with_its_data_fails(self):
        text = answered_call().replace("event: call.started", "event: call.ended", 1)
        with self.assertRaises(check.Mismatch):
            check.check_answered(check.parse(text), "a@example.invalid", "301")


class AbandonedTests(unittest.TestCase):
    def test_a_caller_who_left_while_waiting_passes_and_another_reason_fails(self):
        frames = check.parse(abandoned_call(1))
        self.assertEqual(check.check_abandoned(frames, "b@example.invalid"), "c2")
        other = check.parse(abandoned_call(1).replace("abandoned", "timeout"))
        with self.assertRaises(check.Mismatch):
            check.check_abandoned(other, "b@example.invalid")


class ResumeTests(unittest.TestCase):
    BEFORE = answered_call() + abandoned_call(8)

    def test_a_resumed_stream_holds_exactly_what_followed_the_cursor(self):
        before = check.parse(self.BEFORE)
        after = check.parse(
            block(7, "call.ended", "a@example.invalid") + abandoned_call(8)
        )
        self.assertEqual(check.check_resumed(before, after, cursor(6)), 5)

    def test_a_replay_of_what_came_before_the_cursor_fails(self):
        before = check.parse(self.BEFORE)
        with self.assertRaises(check.Mismatch):
            check.check_resumed(before, check.parse(self.BEFORE), cursor(6))

    def test_a_replay_that_skips_an_event_fails(self):
        before = check.parse(self.BEFORE)
        after = check.parse(abandoned_call(8))
        with self.assertRaises(check.Mismatch):
            check.check_resumed(before, after, cursor(6))

    def test_event_id_finds_the_event_of_the_call(self):
        frames = check.parse(self.BEFORE)
        self.assertEqual(check.event_id(frames, "a@example.invalid", "call.answered"), cursor(6))


if __name__ == "__main__":
    unittest.main()
