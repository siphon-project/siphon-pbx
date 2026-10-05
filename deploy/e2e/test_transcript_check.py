#!/usr/bin/env python3
"""What "the transcript holds both parties" may and may not mean.

**Written against the run that failed, not against a hypothesis.** `TRANSCRIPT_THAT_FAILED` below is the
stored transcript the live step printed as it failed, segment for segment, reporting *"a caller and no
callee"* about a document whose third segment is the callee. The previous predicate demanded exactly one
segment per party; the runtime that recognises a call itself produces one per party **per stretch of audio
that carried any**, and whether the mono stretch before the bridge catches a frame is a timing accident the
step measures a few lines above itself. So the first two tests here are the two legitimate shapes of one
call, and every test after them is a fault that must still be caught now that the count no longer pins the
shape.

    python3 -m unittest discover -s deploy/e2e -p 'test_*.py'
"""

from __future__ import annotations

import copy
import unittest

import transcript_check

TRANSCRIPT_THAT_FAILED = {
    "call_id": "a-transcribed-call",
    "segments": [
        # The mono stretch: the caller, during the greeting, which carried one 20 ms frame of audio. The
        # recogniser in the harness answers a fixed sentence for any audio at all, so a frame is a segment.
        {"speaker": "caller", "start_ms": 0, "end_ms": 1200, "text": "Is this the sales desk?"},
        # The stereo stretch, re-issued after the bridge, at its own offset into the call.
        {"speaker": "caller", "start_ms": 366, "end_ms": 1566, "text": "Is this the sales desk?"},
        {"speaker": "callee", "start_ms": 366, "end_ms": 1566, "text": "Is this the sales desk?"},
    ],
    "language": None,
    "summary": "The caller asked whether they had reached the sales desk.",
    "truncated": False,
}

TRANSCRIPT_WITH_A_SILENT_GREETING = {
    "call_id": "a-transcribed-call",
    "segments": [
        {"speaker": "caller", "start_ms": 366, "end_ms": 1566, "text": "Is this the sales desk?"},
        {"speaker": "callee", "start_ms": 366, "end_ms": 1566, "text": "Is this the sales desk?"},
    ],
    "language": None,
    "summary": "The caller asked whether they had reached the sales desk.",
    "truncated": False,
}


def without(transcript: dict, *, speaker: str) -> dict:
    """The same transcript with one party taken out of it."""
    copied = copy.deepcopy(transcript)
    copied["segments"] = [
        segment for segment in copied["segments"] if segment["speaker"] != speaker
    ]
    return copied


class BothLegitimateShapes(unittest.TestCase):
    """The two transcripts one call produces, depending on a timing accident. Both are complete."""

    def test_the_shape_that_failed_ci_is_a_transcript_of_a_conversation(self) -> None:
        self.assertEqual(
            transcript_check.faults(
                TRANSCRIPT_THAT_FAILED, summary=True, callee_after_the_start=True
            ),
            [],
        )

    def test_a_greeting_nobody_spoke_over_is_the_same_transcript_with_one_segment_fewer(self) -> None:
        self.assertEqual(
            transcript_check.faults(
                TRANSCRIPT_WITH_A_SILENT_GREETING, summary=True, callee_after_the_start=True
            ),
            [],
        )

    def test_the_account_says_what_was_seen_rather_than_only_whether_it_passed(self) -> None:
        # The failure that prompted this file printed a cause that was not the cause, so the shape is
        # reported either way.
        said = transcript_check.describe(TRANSCRIPT_THAT_FAILED)
        self.assertIn("3 segment(s)", said)
        self.assertIn("caller x2", said)
        self.assertIn("callee x1", said)
        self.assertIn("summary present", said)


class AFaultIsStillAFault(unittest.TestCase):
    """What dropping the count must not cost. Each has the passing control beside it."""

    def test_a_caller_and_no_callee_is_refused(self) -> None:
        # The genuine product fault: a copy of the audio that was never re-issued after the bridge.
        found = transcript_check.faults(
            without(TRANSCRIPT_THAT_FAILED, speaker="callee"),
            summary=True,
            callee_after_the_start=True,
        )
        self.assertTrue(any("the callee is not in the transcript" in fault for fault in found), found)
        # The control, on the same path in the same test: with the callee, nothing is reported.
        self.assertEqual(
            transcript_check.faults(
                TRANSCRIPT_THAT_FAILED, summary=True, callee_after_the_start=True
            ),
            [],
        )

    def test_a_callee_and_no_caller_is_refused_too(self) -> None:
        found = transcript_check.faults(
            without(TRANSCRIPT_THAT_FAILED, speaker="caller"),
            summary=True,
        )
        self.assertTrue(any("the caller is not in the transcript" in fault for fault in found), found)

    def test_a_speaker_that_is_not_a_party_to_the_call_is_refused(self) -> None:
        # Worth its own test precisely because the count no longer pins the shape: a third speaker used
        # to fail the sort, and now has to be named.
        intruder = copy.deepcopy(TRANSCRIPT_THAT_FAILED)
        intruder["segments"].append(
            {"speaker": "operator", "start_ms": 900, "end_ms": 1000, "text": "Still there?"}
        )
        found = transcript_check.faults(intruder, summary=True, callee_after_the_start=True)
        self.assertTrue(any("not a party to the call" in fault for fault in found), found)
        self.assertTrue(any("operator" in fault for fault in found), found)

    def test_a_segment_repeated_exactly_is_refused(self) -> None:
        # The one thing the old exact-count assertion did catch: a stretch recognised twice, or a post
        # that added to the call's transcript where it should have replaced it.
        doubled = copy.deepcopy(TRANSCRIPT_THAT_FAILED)
        doubled["segments"].insert(2, copy.deepcopy(doubled["segments"][1]))
        found = transcript_check.faults(doubled, summary=True, callee_after_the_start=True)
        self.assertTrue(any("is identical to segment" in fault for fault in found), found)

    def test_segments_out_of_time_order_are_refused(self) -> None:
        shuffled = copy.deepcopy(TRANSCRIPT_THAT_FAILED)
        shuffled["segments"] = list(reversed(shuffled["segments"]))
        found = transcript_check.faults(shuffled, summary=True)
        self.assertTrue(any("not in time order" in fault for fault in found), found)

    def test_a_segment_with_no_text_is_refused(self) -> None:
        wordless = copy.deepcopy(TRANSCRIPT_THAT_FAILED)
        wordless["segments"][2]["text"] = "   "
        found = transcript_check.faults(wordless, summary=True, callee_after_the_start=True)
        self.assertTrue(any("carry no text" in fault for fault in found), found)

    def test_a_transcript_with_no_segments_is_refused(self) -> None:
        self.assertTrue(transcript_check.faults({"segments": []}, summary=False))
        self.assertTrue(transcript_check.faults({}, summary=False))
        self.assertTrue(transcript_check.faults("a transcript", summary=False))


class WhatDiffersBetweenTheTwoTranscribers(unittest.TestCase):
    """The two legitimate differences, asked for rather than assumed."""

    def test_a_callee_at_the_start_is_refused_only_where_a_greeting_came_first(self) -> None:
        # This call was answered and anchored for a greeting before the two parties were joined, so the
        # callee cannot have spoken at offset zero — that is what the per-stretch offset is for. A flow
        # that transcribed from the moment of the bridge would legitimately put it there, so the claim is
        # the step's and not this file's.
        at_the_start = copy.deepcopy(TRANSCRIPT_WITH_A_SILENT_GREETING)
        for segment in at_the_start["segments"]:
            segment["start_ms"] -= 366
            segment["end_ms"] -= 366
        found = transcript_check.faults(at_the_start, summary=True, callee_after_the_start=True)
        self.assertTrue(any("the greeting it was not on yet" in fault for fault in found), found)
        self.assertEqual(transcript_check.faults(at_the_start, summary=True), [])

    def test_a_transcriber_that_aggregates_per_party_may_not_repeat_one(self) -> None:
        # The harness's stub measures each channel over the whole call and emits one segment per party, so
        # exactly one each is an exact claim there. The runtime recognises per stretch, so it is not one
        # there, and that is the whole of the difference between the two live steps.
        found = transcript_check.faults(
            TRANSCRIPT_THAT_FAILED,
            summary=True,
            one_segment_per_speaker=True,
            callee_after_the_start=True,
        )
        self.assertTrue(any("aggregates per party" in fault for fault in found), found)
        self.assertEqual(
            transcript_check.faults(
                TRANSCRIPT_WITH_A_SILENT_GREETING,
                summary=True,
                one_segment_per_speaker=True,
                callee_after_the_start=True,
            ),
            [],
        )

    def test_a_summary_is_required_where_the_flow_asked_and_refused_where_it_did_not(self) -> None:
        self.assertTrue(
            any(
                "asked for a summary and none was stored" in fault
                for fault in transcript_check.faults(
                    {**TRANSCRIPT_THAT_FAILED, "summary": None}, summary=True
                )
            )
        )
        self.assertTrue(
            any(
                "nobody asked for was stored" in fault
                for fault in transcript_check.faults(TRANSCRIPT_THAT_FAILED, summary=False)
            )
        )


class AgainstTheStubsOwnOutput(unittest.TestCase):
    """The shape one of the two live producers actually emits, taken from the producer rather than retyped.

    The live step runs this checker over what `stub_transcriber.transcript_of` produced, so a change to
    that shape would otherwise surface as a failing live job rather than as a failing unit test.
    """

    MONO = {"channels": 1, "frames": 5, "peaks": [9000]}
    STEREO = {"channels": 2, "frames": 200, "peaks": [9000, 8000]}

    def test_the_stubs_transcript_of_a_conversation_passes_the_checker_the_step_runs(self) -> None:
        import stub_transcriber

        both = stub_transcriber.transcript_of([self.MONO, self.STEREO])
        self.assertEqual(
            transcript_check.faults(both, summary=False, one_segment_per_speaker=True), []
        )

    def test_the_fault_that_stub_exists_to_produce_is_still_caught(self) -> None:
        import stub_transcriber

        # A copy of the audio that was never re-issued after the bridge: the stub measures one channel
        # over one stream and emits the caller alone. That is the fault the whole live step is for.
        only_the_greeting = stub_transcriber.transcript_of([self.MONO])
        found = transcript_check.faults(
            only_the_greeting, summary=False, one_segment_per_speaker=True
        )
        self.assertTrue(any("the callee is not in the transcript" in fault for fault in found), found)


class EveryFaultRatherThanTheFirst(unittest.TestCase):
    def test_a_broken_transcript_reports_all_of_it(self) -> None:
        # The failure that prompted this file reported one cause, and it was the wrong one. Stopping at
        # the first fault is how that happens.
        broken = copy.deepcopy(TRANSCRIPT_THAT_FAILED)
        broken["segments"] = [
            {"speaker": "caller", "start_ms": 900, "end_ms": 1000, "text": "Hello?"},
            {"speaker": "stranger", "start_ms": 100, "end_ms": 200, "text": ""},
        ]
        found = transcript_check.faults(broken, summary=False)
        self.assertTrue(any("the callee is not in the transcript" in fault for fault in found), found)
        self.assertTrue(any("not a party to the call" in fault for fault in found), found)
        self.assertTrue(any("carry no text" in fault for fault in found), found)
        self.assertTrue(any("not in time order" in fault for fault in found), found)
        self.assertTrue(any("nobody asked for was stored" in fault for fault in found), found)


if __name__ == "__main__":
    unittest.main()
