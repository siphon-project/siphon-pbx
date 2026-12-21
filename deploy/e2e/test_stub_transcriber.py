#!/usr/bin/env python3
"""The stub transcriber's measurement, which the live transcription test rests on.

Two pieces of logic in there could be wrong while looking entirely plausible, and both would make the live
test pass while proving nothing:

* **De-interleaving.** The stereo wire is `[caller[0], callee[0], caller[1], callee[1], ...]`. Splitting
  the buffer in half instead would read the first half of each frame as the caller and the second half as
  the callee — which, on a call where both parties are talking, measures audio on both channels and reads
  as a complete success. So a frame with audio on exactly one channel is the test: by stride it is
  one-sided, by halving it is not.
* **Which channel is which party.** Swapping them attributes every word to the wrong speaker, and nothing
  downstream can tell. Asserted against the order the engine documents and that
  `siphon_pbx_core::ai::transcript::Speaker` reads.

And the thing the whole program exists to do: a party who carried no audio has to produce **no segment**,
because a transcript with a caller and no callee is exactly what a tee that was never re-issued after the
bridge yields.
"""

import json
import struct
import unittest

import stub_transcriber as stub


def interleaved(caller: list[int], callee: list[int]) -> bytes:
    """One frame of stereo L16 little-endian, the way the engine writes it."""
    samples: list[int] = []
    for left, right in zip(caller, callee):
        samples.append(left)
        samples.append(right)
    return struct.pack(f"<{len(samples)}h", *samples)


class Peaks(unittest.TestCase):
    def test_a_frame_with_one_party_talking_is_one_sided(self) -> None:
        # The discrimination test. Halving the buffer would see audio on both channels here, because the
        # loud samples are spread across the whole frame rather than bunched in one half of it.
        frame = interleaved([8000, -9000, 7000, -6000], [0, 0, 0, 0])
        self.assertEqual(stub.peaks(frame, 2), [9000, 0])
        frame = interleaved([0, 0, 0, 0], [5000, -4000, 3000, -2000])
        self.assertEqual(stub.peaks(frame, 2), [0, 5000])

    def test_both_parties_talking_is_measured_on_both_channels(self) -> None:
        frame = interleaved([1000, 2000], [30000, -31000])
        self.assertEqual(stub.peaks(frame, 2), [2000, 31000])

    def test_a_mono_frame_is_one_channel(self) -> None:
        frame = struct.pack("<4h", 100, -200, 300, -400)
        self.assertEqual(stub.peaks(frame, 1), [400])

    def test_an_empty_frame_measures_nothing_rather_than_failing(self) -> None:
        self.assertEqual(stub.peaks(b"", 2), [0, 0])
        self.assertEqual(stub.peaks(b"\x00", 2), [0, 0])

    def test_channel_zero_is_the_caller_and_channel_one_the_callee(self) -> None:
        # The engine's documented order, and the one the Rust transcript type reads. Swapping these is the
        # one error a stored transcript cannot be checked for afterwards.
        self.assertEqual(stub.SPEAKERS, ("caller", "callee"))


class TranscriptOf(unittest.TestCase):
    def test_a_party_who_carried_no_audio_gets_no_segment(self) -> None:
        # Exactly the shape of a tee that was never re-issued after the bridge: the anchored leg's mono
        # stream, and nothing else. It must not read as a transcript of a conversation.
        only_the_caller = [{"channels": 1, "frames": 120, "peaks": [9000]}]
        transcript = stub.transcript_of(only_the_caller)
        self.assertEqual([segment["speaker"] for segment in transcript["segments"]], ["caller"])

    def test_both_parties_appear_once_the_stereo_stream_carried_them(self) -> None:
        streams = [
            {"channels": 1, "frames": 20, "peaks": [9000]},
            {"channels": 2, "frames": 400, "peaks": [9000, 8000]},
        ]
        transcript = stub.transcript_of(streams)
        self.assertEqual(
            [segment["speaker"] for segment in transcript["segments"]], ["caller", "callee"]
        )
        # The text names what was measured, not a fixed sentence: a fixed one would read identically
        # whether any audio arrived or not.
        self.assertIn("420 frames", transcript["segments"][0]["text"])
        self.assertIn("peak 9000", transcript["segments"][0]["text"])

    def test_a_channel_of_digital_silence_is_not_a_party_who_spoke(self) -> None:
        # The engine sends no comfort silence, so a silent party normally produces no frames at all. This
        # is the backstop for the case where it produces silent ones: frames arriving is not the same as
        # somebody having spoken, and a transcript must not claim the second from the first.
        streams = [{"channels": 2, "frames": 400, "peaks": [9000, 0]}]
        transcript = stub.transcript_of(streams)
        self.assertEqual([segment["speaker"] for segment in transcript["segments"]], ["caller"])
        # And the control: just above the threshold, the callee is there.
        streams = [{"channels": 2, "frames": 400, "peaks": [9000, stub.SPEECH_PEAK]}]
        transcript = stub.transcript_of(streams)
        self.assertEqual(
            [segment["speaker"] for segment in transcript["segments"]], ["caller", "callee"]
        )

    def test_a_call_nobody_spoke_on_transcribes_to_nothing(self) -> None:
        # A real outcome rather than a failure, and the Rust side treats it as one
        # (`Transcript::is_empty`). It must not invent a segment to have something to store.
        transcript = stub.transcript_of([{"channels": 2, "frames": 0, "peaks": [0, 0]}])
        self.assertEqual(transcript["segments"], [])


class BriefPath(unittest.TestCase):
    def test_the_default_is_the_transcription_route_and_a_listener_names_the_voice_one(self) -> None:
        import argparse

        transcription = argparse.Namespace(brief_path="/transcription/sessions/{session}")
        listener = argparse.Namespace(brief_path="/voice/sessions/{session}")
        self.assertEqual(stub.brief_path(transcription, "tok"), "/transcription/sessions/tok")
        self.assertEqual(stub.brief_path(listener, "tok"), "/voice/sessions/tok")


class JoinRequest(unittest.TestCase):
    """A listener's request to bring a bot in, as it reaches the PBX: the route, the credential and the body,
    and what a refusal says."""

    def serve(self, status: int, answer: dict) -> tuple[str, list]:
        import http.server
        import threading

        received: list = []

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("content-length", "0"))
                received.append(
                    (self.path, self.headers.get("authorization"), json.loads(self.rfile.read(length)))
                )
                payload = json.dumps(answer).encode("utf-8")
                self.send_response(status)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *_: object) -> None:
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_port}", received

    def arguments(self, base: str, body: str):
        import argparse

        return argparse.Namespace(pbx=base, secret="the-listeners-secret", join_body=body)

    def test_the_request_goes_to_the_listeners_own_session_with_its_secret_in_a_header(self) -> None:
        base, received = self.serve(200, {"outcome": "started", "mode": "join"})
        body = json.dumps({"bot": "operator", "mode": "join"})
        answer = stub.join_request(self.arguments(base, body), "tok")
        self.assertEqual(answer, {"status": 200, "body": {"outcome": "started", "mode": "join"}})
        self.assertEqual(
            received,
            [("/voice/sessions/tok/join", "Bearer the-listeners-secret", {"bot": "operator", "mode": "join"})],
        )

    def test_a_refusal_keeps_its_reason_rather_than_dropping_the_body(self) -> None:
        # The control beside the 200 above: a refusal and a start are told apart by the status and the reason.
        base, _ = self.serve(409, {"outcome": "refused", "reason": "no_answerer"})
        answer = stub.join_request(self.arguments(base, '{"bot": "operator", "mode": "join"}'), "tok")
        self.assertEqual(answer["status"], 409)
        self.assertEqual(answer["body"]["reason"], "no_answerer")

    def test_a_body_that_is_not_json_is_reported_not_sent(self) -> None:
        base, received = self.serve(200, {})
        answer = stub.join_request(self.arguments(base, "not json"), "tok")
        self.assertEqual(answer["status"], 0)
        self.assertEqual(received, [])


if __name__ == "__main__":
    unittest.main()
