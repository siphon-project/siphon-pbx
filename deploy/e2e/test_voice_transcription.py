"""The voice runtime's transcription half, asserted without pipecat, a provider or a call.

Everything above the provider calls in `deploy/voice-runtime/transcription.py` is standard library and
pure, which is what lets the decisions be tested here: which job an address asks for, what a brief plans
to, how a stereo frame is split between two parties, where a stretch of audio sits in the call's clock, and
what document the PBX is finally posted. The provider calls themselves are injected, so a recogniser's
answer is a dict in this file rather than a network.

    python3 -m unittest discover -s deploy/e2e -p 'test_*.py'
"""

from __future__ import annotations

import json
import struct
import sys
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "voice-runtime"))

import transcription  # noqa: E402


def brief(**overrides: object) -> dict[str, object]:
    """A transcription brief as the PBX serves one for a transcriber this deployment runs."""
    body: dict[str, object] = {
        "call_id": "b2b-conversation@example.invalid",
        "summarise": False,
        "runtime": {
            "speech_to_text": {
                "dialect": "openai-compatible",
                "base_url": "http://127.0.0.1:9112",
                "model": "whisper-1",
                "language": "en",
                "api_key": "the-organisations-key",
            }
        },
    }
    body.update(overrides)
    return body


def start_frame(channels: int, sample_rate: int = 8000, tracks: list[str] | None = None) -> str:
    """The engine's own first frame, as the tee sends it."""
    return json.dumps(
        {
            "type": "start",
            "direction": "send",
            "data": {
                "media": {"channels": channels, "sampleRate": sample_rate},
                "direction": "send",
                "tracks": tracks if tracks is not None else (["inbound", "outbound"] if channels == 2 else ["inbound"]),
            },
        }
    )


def interleaved(pairs: list[tuple[int, int]]) -> bytes:
    """One stereo frame: the caller in the even samples, the callee in the odd ones."""
    flat = [value for pair in pairs for value in pair]
    return struct.pack(f"<{len(flat)}h", *flat)


class WhichJob(unittest.TestCase):
    def test_an_address_with_no_job_is_a_voice_bots(self) -> None:
        # The default matters: a PBX that does not send the parameter must not start transcribing every
        # bot call, and every address this runtime was dialled at before transcription existed had none.
        self.assertEqual(
            transcription.job_of("ws://127.0.0.1:9101/voice?call=abc&session=0123456789abcdef"),
            "voice",
        )
        self.assertEqual(transcription.job_of("ws://127.0.0.1:9101/voice"), "voice")

    def test_the_transcription_job_is_named_in_the_address(self) -> None:
        self.assertEqual(
            transcription.job_of(
                "ws://127.0.0.1:9101/voice?call=abc&session=0123456789abcdef&job=transcription"
            ),
            "transcription",
        )

    def test_a_job_nobody_wrote_down_is_not_transcription(self) -> None:
        self.assertEqual(
            transcription.job_of("ws://127.0.0.1:9101/voice?job=something-else"), "something-else"
        )

    def test_the_session_is_read_the_same_way_the_bot_half_reads_it(self) -> None:
        # One parser for both halves of this runtime, and not `parse_qs`: the engine substitutes a SIP
        # Call-ID into the address verbatim, so the query is not reliably well formed, and `parse_qs`
        # would read a `+` in a token as a space and name a call nobody has.
        target = (
            "ws://127.0.0.1:9101/voice?call=b2b-1%40siphon&session=0123456789abcdef&job=transcription"
        )
        found = transcription.parameters_of(target)
        self.assertEqual(found["session"], "0123456789abcdef")
        self.assertEqual(found["call"], "b2b-1@siphon")
        self.assertEqual(found["job"], "transcription")
        self.assertEqual(transcription.parameters_of("ws://127.0.0.1:9101/voice"), {})


class Planning(unittest.TestCase):
    def test_a_brief_plans_to_a_recogniser_with_its_credential(self) -> None:
        planned = transcription.plan(brief())
        self.assertEqual(planned.call_id, "b2b-conversation@example.invalid")
        self.assertFalse(planned.summarise)
        self.assertEqual(planned.recogniser.model, "whisper-1")
        self.assertEqual(planned.recogniser.language, "en")
        self.assertEqual(planned.recogniser.api_key, "the-organisations-key")
        self.assertIsNone(planned.summariser)

    def test_a_description_never_leaks_the_credential(self) -> None:
        # The same rule the bot half keeps: this string reaches a log.
        described = transcription.plan(brief()).describe()
        self.assertNotIn("the-organisations-key", described)
        self.assertIn("key=present", described)

    def test_a_brief_with_no_runtime_configuration_is_refused(self) -> None:
        with self.assertRaises(transcription.TranscriptionRefused) as refused:
            transcription.plan({"call_id": "x", "summarise": False})
        self.assertIn("not one this PBX runs", str(refused.exception))

    def test_both_kinds_the_pbx_holds_a_recogniser_on_are_planned(self) -> None:
        # `ProviderKind::capabilities` gives speech-to-text to exactly these two, so a recogniser an
        # administrator can configure is always one of them and nothing is refused on this account.
        for dialect in ("openai-compatible", "deepgram"):
            given = brief()
            given["runtime"]["speech_to_text"]["dialect"] = dialect  # type: ignore[index]
            self.assertEqual(transcription.plan(given).recogniser.dialect, dialect)

    def test_a_dialect_nobody_wrote_down_is_refused_by_name(self) -> None:
        # Defensive, for a brief built by something that does not agree with the PBX: a request shaped for
        # one provider's interface sent to another is a 400 at best, and a transcript built from the answer
        # at worst.
        given = brief()
        given["runtime"]["speech_to_text"]["dialect"] = "cartesia"  # type: ignore[index]
        with self.assertRaises(transcription.TranscriptionRefused) as refused:
            transcription.plan(given)
        self.assertIn("cartesia", str(refused.exception))
        self.assertIn("openai-compatible", str(refused.exception))

    def test_a_configured_recogniser_with_no_address_is_refused(self) -> None:
        given = brief()
        del given["runtime"]["speech_to_text"]["base_url"]  # type: ignore[index]
        with self.assertRaises(transcription.TranscriptionRefused):
            transcription.plan(given)

    def test_a_local_recogniser_needs_no_address(self) -> None:
        given = brief()
        given["runtime"]["speech_to_text"] = {"dialect": "local", "model": "small"}  # type: ignore[index]
        planned = transcription.plan(given)
        self.assertTrue(planned.recogniser.is_local)
        self.assertIsNone(planned.recogniser.base_url)

    def test_a_summariser_is_planned_only_where_the_brief_names_one(self) -> None:
        self.assertIsNone(transcription.plan(brief(summarise=True)).summariser)
        given = brief(summarise=True)
        given["runtime"]["language_model"] = {  # type: ignore[index]
            "dialect": "openai-compatible",
            "base_url": "http://127.0.0.1:9112",
            "model": "a-small-model",
            "api_key": "the-organisations-key",
        }
        planned = transcription.plan(given)
        self.assertIsNotNone(planned.summariser)
        self.assertEqual(planned.summariser.model, "a-small-model")  # type: ignore[union-attr]


class Splitting(unittest.TestCase):
    def test_a_stereo_frame_goes_to_two_parties_by_channel(self) -> None:
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(2)))
        self.assertEqual(stretch.speakers(), ["caller", "callee"])
        stretch.take(interleaved([(1000, -2000), (1500, -2500)]))
        self.assertEqual(
            struct.unpack("<2h", bytes(stretch.audio["caller"])), (1000, 1500)
        )
        self.assertEqual(
            struct.unpack("<2h", bytes(stretch.audio["callee"])), (-2000, -2500)
        )

    def test_a_mono_stretch_is_the_caller_alone(self) -> None:
        # The anchored leg: a greeting plays, the callee is not on the call yet, and attributing half of
        # these samples to them would put words in the mouth of somebody who had not answered.
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(1)))
        self.assertEqual(stretch.speakers(), ["caller"])
        stretch.take(struct.pack("<3h", 100, 200, 300))
        self.assertEqual(len(stretch.audio["caller"]), 6)
        self.assertNotIn("callee", stretch.audio)

    def test_the_engines_own_tracks_decide_which_party_a_mono_stretch_is(self) -> None:
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(1, tracks=["outbound"])))
        self.assertEqual(stretch.speakers(), ["callee"])

    def test_the_sample_rate_is_read_and_never_assumed(self) -> None:
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(2, sample_rate=16000)))
        self.assertEqual(stretch.sample_rate, 16000)
        # 16000 samples per channel is one second at that rate, and would be two at 8 kHz.
        stretch.take(interleaved([(1, 1)] * 16000))
        self.assertEqual(stretch.duration_ms("caller"), 1000)

    def test_a_first_frame_that_is_not_a_start_is_refused(self) -> None:
        stretch = transcription.Stretch()
        with self.assertRaises(transcription.TranscriptionRefused):
            stretch.started({"type": "media"})
        with self.assertRaises(transcription.TranscriptionRefused):
            stretch.started("not an object")

    def test_audio_past_the_ceiling_is_dropped_and_said_to_be(self) -> None:
        # The bound, and the field that keeps a prefix of a call from reading as the whole of it.
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(1)))
        frame = b"\x00\x01" * 4096
        while not stretch.truncated:
            before = len(stretch.audio["caller"])
            stretch.take(frame)
            if len(stretch.audio["caller"]) == before and stretch.truncated:
                break
            if len(stretch.audio["caller"]) > transcription.MAX_AUDIO_BYTES + len(frame):
                self.fail("the ceiling did not bite")
        self.assertTrue(stretch.truncated)
        self.assertLessEqual(len(stretch.audio["caller"]), transcription.MAX_AUDIO_BYTES)

    def test_a_stereo_frame_that_is_not_whole_sample_pairs_is_dropped(self) -> None:
        # Splitting it anyway gives one channel a sample the other has not got, and every frame after it is
        # offset against its partner by half a pair — two people sliding out of step over a whole call.
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(2)))
        stretch.take(struct.pack("<3h", 1, 2, 3))
        self.assertEqual(len(stretch.audio.get("caller", b"")), 0)
        self.assertEqual(len(stretch.audio.get("callee", b"")), 0)
        # The control, one sample longer: a whole pair is taken.
        stretch.take(struct.pack("<4h", 1, 2, 3, 4))
        self.assertEqual(struct.unpack("<2h", bytes(stretch.audio["caller"])), (1, 3))
        self.assertEqual(struct.unpack("<2h", bytes(stretch.audio["callee"])), (2, 4))

    def test_a_peak_says_whether_anybody_spoke(self) -> None:
        stretch = transcription.Stretch()
        stretch.started(json.loads(start_frame(2)))
        stretch.take(interleaved([(9000, 0), (120, 0)]))
        self.assertEqual(stretch.peak("caller"), 9000)
        self.assertEqual(stretch.peak("callee"), 0)


class Wav(unittest.TestCase):
    def test_a_wav_header_names_the_rate_and_the_length(self) -> None:
        pcm = struct.pack("<4h", 1, 2, 3, 4)
        audio = transcription.wav_of(pcm, 8000)
        self.assertEqual(audio[:4], b"RIFF")
        self.assertEqual(audio[8:12], b"WAVE")
        self.assertEqual(struct.unpack_from("<I", audio, 4)[0], 36 + len(pcm))
        channels, rate = struct.unpack_from("<HI", audio, 22)
        self.assertEqual(channels, 1)
        self.assertEqual(rate, 8000)
        self.assertEqual(audio[36:40], b"data")
        self.assertEqual(struct.unpack_from("<I", audio, 40)[0], len(pcm))
        self.assertEqual(audio[44:], pcm)

    def test_a_multipart_body_carries_the_model_and_the_file(self) -> None:
        content_type, body = multipart = transcription.multipart(
            {"model": "whisper-1", "response_format": "verbose_json"}, "call.wav", b"RIFFxxxx"
        )
        del multipart
        self.assertIn("boundary=", content_type)
        boundary = content_type.split("boundary=")[1]
        self.assertIn(f"--{boundary}".encode(), body)
        self.assertIn(b'name="model"', body)
        self.assertIn(b"whisper-1", body)
        self.assertIn(b'name="file"; filename="call.wav"', body)
        self.assertIn(b"RIFFxxxx", body)
        self.assertTrue(body.endswith(f"--{boundary}--\r\n".encode()))


class Segments(unittest.TestCase):
    def test_the_verbose_shape_keeps_a_recognisers_own_timings(self) -> None:
        found, language = transcription.segments_of(
            {
                "language": "en",
                "segments": [
                    {"start": 0.5, "end": 1.5, "text": " Hello there. "},
                    {"start": 2.0, "end": 2.5, "text": "Goodbye."},
                ],
            },
            "caller",
            offset_ms=4000,
            duration_ms=3000,
        )
        self.assertEqual(language, "en")
        self.assertEqual(
            found,
            [
                {"speaker": "caller", "start_ms": 4500, "end_ms": 5500, "text": "Hello there."},
                {"speaker": "caller", "start_ms": 6000, "end_ms": 6500, "text": "Goodbye."},
            ],
        )

    def test_the_plain_shape_becomes_one_segment_spanning_what_was_said(self) -> None:
        found, _ = transcription.segments_of(
            {"text": "I would like to buy something"}, "callee", offset_ms=1000, duration_ms=2500
        )
        self.assertEqual(
            found,
            [
                {
                    "speaker": "callee",
                    "start_ms": 1000,
                    "end_ms": 3500,
                    "text": "I would like to buy something",
                }
            ],
        )

    def test_a_recogniser_that_heard_nothing_contributes_no_segment(self) -> None:
        # A channel that carried silence is not a speaker, and inventing an empty line for it would make
        # every transcript claim both parties said something.
        for answer in [{}, {"text": "   "}, {"segments": []}, {"segments": [{"text": ""}]}, "x"]:
            found, _ = transcription.segments_of(answer, "caller", 0, 1000)
            self.assertEqual(found, [], f"{answer!r} produced a segment")


class Assembling(unittest.TestCase):
    def test_a_transcript_is_both_parties_in_time_order(self) -> None:
        body = transcription.transcript_of(
            [
                {"speaker": "callee", "start_ms": 5000, "end_ms": 6000, "text": "Second."},
                {"speaker": "caller", "start_ms": 1000, "end_ms": 2000, "text": "First."},
            ],
            "en",
            truncated=False,
            summary=None,
        )
        self.assertEqual([segment["text"] for segment in body["segments"]], ["First.", "Second."])
        self.assertEqual(body["language"], "en")
        self.assertFalse(body["truncated"])
        self.assertNotIn("summary", body)

    def test_a_summary_and_a_truncation_are_carried_where_they_happened(self) -> None:
        body = transcription.transcript_of([], None, truncated=True, summary="The caller asked.")
        self.assertTrue(body["truncated"])
        self.assertEqual(body["summary"], "The caller asked.")
        self.assertNotIn("language", body)

    def test_the_summarisers_prompt_reads_as_a_conversation(self) -> None:
        text = transcription.as_text(
            [
                {"speaker": "callee", "start_ms": 2000, "end_ms": 3000, "text": "Sales here."},
                {"speaker": "caller", "start_ms": 1000, "end_ms": 2000, "text": "Is this sales?"},
            ]
        )
        self.assertEqual(text, "Caller: Is this sales?\nCallee: Sales here.")


class SummaryShapes(unittest.TestCase):
    def test_either_providers_answer_yields_the_text(self) -> None:
        self.assertEqual(
            transcription.summary_of(
                {"choices": [{"message": {"content": " The caller asked for sales. "}}]}
            ),
            "The caller asked for sales.",
        )
        self.assertEqual(
            transcription.summary_of({"content": [{"text": "The caller "}, {"text": "asked."}]}),
            "The caller asked.",
        )

    def test_an_answer_that_said_nothing_is_no_summary_rather_than_an_empty_one(self) -> None:
        for answer in [{}, {"choices": []}, {"choices": [{"message": {"content": "  "}}]}, None]:
            self.assertIsNone(transcription.summary_of(answer), f"{answer!r}")


class Recognising(unittest.TestCase):
    def test_the_request_names_the_model_the_language_and_the_credential(self) -> None:
        seen: dict[str, object] = {}

        def request(url: str, body: bytes, headers: dict[str, str]) -> tuple[int, object]:
            seen["url"] = url
            seen["body"] = body
            seen["headers"] = headers
            return 200, {"text": "Hello."}

        recogniser = transcription.Recogniser(
            dialect="openai-compatible",
            model="whisper-1",
            base_url="http://127.0.0.1:9112/",
            language="en",
            api_key="the-organisations-key",
        )
        answer = transcription.recognise(recogniser, b"\x01\x02", 8000, request)
        self.assertEqual(answer, {"text": "Hello."})
        self.assertEqual(seen["url"], "http://127.0.0.1:9112/v1/audio/transcriptions")
        self.assertEqual(
            seen["headers"]["authorization"],  # type: ignore[index]
            "Bearer the-organisations-key",
        )
        body = seen["body"]
        assert isinstance(body, bytes)
        self.assertIn(b"whisper-1", body)
        self.assertIn(b'name="language"', body)
        self.assertIn(b"verbose_json", body)
        # And the audio that went is a WAV of the samples handed in, not the raw samples.
        self.assertIn(b"RIFF", body)

    def test_the_other_recogniser_gets_its_own_path_scheme_and_mono_audio(self) -> None:
        seen: dict[str, object] = {}

        def request(url: str, body: bytes, headers: dict[str, str]) -> tuple[int, object]:
            seen["url"] = url
            seen["body"] = body
            seen["headers"] = headers
            return 200, {
                "results": {
                    "channels": [
                        {
                            "alternatives": [
                                {
                                    "transcript": "Is this the sales desk?",
                                    "words": [
                                        {"word": "is", "start": 0.4, "end": 0.6},
                                        {"word": "desk", "start": 1.4, "end": 1.9},
                                    ],
                                }
                            ]
                        }
                    ]
                }
            }

        recogniser = transcription.Recogniser(
            dialect="deepgram",
            model="nova-3",
            base_url="https://api.example.com",
            language="en",
            api_key="the-organisations-key",
        )
        answer = transcription.recognise(recogniser, b"\x01\x02", 8000, request)
        url = seen["url"]
        assert isinstance(url, str)
        # The path this project's own `ProviderKind::path_for` states for this kind, and the authorization
        # scheme `ai::speech` states for it — `Token`, not `Bearer`, which is a 401 on every call if it is
        # the other one.
        self.assertTrue(url.startswith("https://api.example.com/v1/listen?"), url)
        self.assertIn("model=nova-3", url)
        self.assertIn("language=en", url)
        self.assertEqual(
            seen["headers"]["authorization"],  # type: ignore[index]
            "Token the-organisations-key",
        )
        self.assertEqual(seen["headers"]["content-type"], "audio/wav")  # type: ignore[index]
        # One party's audio, as a WAV, with nothing asking for multiple channels: the stretch is already
        # de-interleaved, so attribution is structural rather than something the provider reports.
        body = seen["body"]
        assert isinstance(body, bytes)
        self.assertTrue(body.startswith(b"RIFF"))
        self.assertNotIn("multichannel", url)
        # And the answer is normalised into the one shape the segment builder reads.
        found, _ = transcription.segments_of(answer, "caller", 1000, 5000)
        self.assertEqual(
            found,
            [
                {
                    "speaker": "caller",
                    "start_ms": 1400,
                    "end_ms": 2900,
                    "text": "Is this the sales desk?",
                }
            ],
        )

    def test_an_answer_shape_that_is_not_recognised_yields_no_segment(self) -> None:
        # The defensive half: a shape this does not know produces nothing and a line saying so, rather
        # than a transcript assembled out of a guess.
        for answer in [
            {},
            {"results": {}},
            {"results": {"channels": []}},
            {"results": {"channels": [{"alternatives": [{"transcript": "  "}]}]}},
            "not an object",
        ]:
            self.assertEqual(transcription.deepgram_answer(answer), {}, f"{answer!r}")
        # The control: the shape it does know.
        normalised = transcription.deepgram_answer(
            {"results": {"channels": [{"alternatives": [{"transcript": "Hello."}]}]}}
        )
        self.assertEqual(normalised, {"text": "Hello."})

    def test_a_provider_that_refuses_is_a_refusal_rather_than_an_empty_transcript(self) -> None:
        def refuse(_url: str, _body: bytes, _headers: dict[str, str]) -> tuple[int, object]:
            return 401, None

        recogniser = transcription.Recogniser(
            dialect="openai-compatible",
            model="whisper-1",
            base_url="http://127.0.0.1:9112",
        )
        with self.assertRaises(transcription.TranscriptionRefused) as refused:
            transcription.recognise(recogniser, b"\x01\x02", 8000, refuse)
        self.assertIn("401", str(refused.exception))


class SessionStore(unittest.TestCase):
    def test_several_sockets_of_one_call_share_a_session(self) -> None:
        # The whole reason this store exists: a conversation arrives as a mono stretch and then a stereo
        # one, and the PBX replaces a call's transcript rather than appending to it.
        sessions = transcription.Sessions()
        planned = transcription.plan(brief())
        first = sessions.open("token", planned, 0.0)
        second = sessions.open("token", planned, 12.0)
        self.assertIs(first, second)
        self.assertEqual(sessions.count(), 1)
        sessions.close("token")
        self.assertEqual(sessions.count(), 0)

    def test_a_session_that_outlived_a_call_is_swept(self) -> None:
        sessions = transcription.Sessions()
        planned = transcription.plan(brief())
        sessions.open("token", planned, 0.0)
        sessions.open("another", planned, transcription.SESSION_LIFETIME_SECONDS + 1.0)
        # The first is gone and the second is not: a sweep that took both would be a sweep that loses a
        # live call's transcript.
        self.assertEqual(sessions.count(), 1)

    def test_more_calls_than_the_ceiling_is_a_refusal_naming_it(self) -> None:
        sessions = transcription.Sessions()
        planned = transcription.plan(brief())
        for index in range(transcription.MAX_SESSIONS):
            sessions.open(f"token-{index}", planned, 0.0)
        with self.assertRaises(transcription.TranscriptionRefused) as refused:
            sessions.open("one-too-many", planned, 0.0)
        self.assertIn(str(transcription.MAX_SESSIONS), str(refused.exception))


class RacingPbx:
    """A PBX that lets one stretch's post be held open while another tries to land ahead of it.

    `post_transcript_blocking` is the one place a stretch's transcript becomes the stored one, so holding a
    post open *there* reproduces the live race exactly: the body has already been built from the segments
    accumulated so far, and what is being decided is which body lands last.
    """

    def __init__(self, hold: float) -> None:
        self.hold = hold
        self.posts: list[dict[str, object]] = []
        self._guard = threading.Lock()
        self.first_is_posting = threading.Event()
        self.second_landed = threading.Event()

    def provider_request(
        self, _url: str, _body: bytes, _headers: dict[str, str]
    ) -> tuple[int, object]:
        return 200, {"text": "a sentence somebody said"}

    def post_transcript_blocking(self, _token: str, body: dict[str, object]) -> int:
        mine = threading.current_thread().name
        overtaken = False
        if mine == "first":
            # The body above is already built. Announce that, and give the other stretch every chance to
            # land before this one does — which is the ordering that loses a speaker when nothing stops it.
            self.first_is_posting.set()
            overtaken = self.second_landed.wait(timeout=self.hold)
        segments = body["segments"]
        assert isinstance(segments, list)
        with self._guard:
            self.posts.append(
                {
                    "who": mine,
                    "speakers": sorted({str(segment["speaker"]) for segment in segments}),
                    "segments": len(segments),
                    "overtaken": overtaken,
                }
            )
        if mine == "second":
            self.second_landed.set()
        return 204


class PostingInTurn(unittest.TestCase):
    """The ordering race between a call's two stretches, **forced** rather than waited for.

    The mono stretch ends when the bridge detaches the tee — mid-call — so its post is refused `409` and
    retries; the stereo stretch ends when the call does. Each post carries everything recognised so far and
    the PBX *replaces* a call's transcript, so the post that lands last is the stored one.

    **These drive the real `_recognise_and_post`, and the previous version of this test did not.** It took
    `session.posting` in its own two closures and asserted they did not interleave — which is a test that a
    `threading.Lock` is a lock. It passed with the lock removed from the function it exists to guard, so it
    could never have said whether the protection was wired. Both tests below fail when it is removed.
    """

    HOLD_SECONDS = 1.0
    """How long the first post is held open. Paid in full only when the lock holds — the second stretch is
    then blocked and can never land, so the wait times out and the first post lands first. With nothing
    serialising them the second post lands at once and nothing waits, so this is not a cost in the case it
    is testing for."""

    def two_stretches(self) -> tuple[transcription.Stretch, transcription.Stretch]:
        """One call's two sockets: the greeting, and the conversation after the bridge."""
        mono = transcription.Stretch(offset_ms=0)
        mono.started(json.loads(start_frame(1)))
        mono.take(struct.pack("<160h", *([900] * 160)))
        stereo = transcription.Stretch(offset_ms=400)
        stereo.started(json.loads(start_frame(2)))
        stereo.take(interleaved([(1200, 900)] * 160))
        return mono, stereo

    def test_a_mono_post_held_open_until_the_stereo_one_lands_still_leaves_both_parties(self) -> None:
        sessions = transcription.Sessions()
        session = sessions.open("token", transcription.plan(brief()), 0.0)
        mono, stereo = self.two_stretches()
        pbx = RacingPbx(self.HOLD_SECONDS)

        def post_the_greeting() -> None:
            transcription._recognise_and_post(session, mono, "token", pbx)

        def post_the_conversation() -> None:
            # Not started until the greeting's body is built and its post is in flight, so the interleave
            # is forced rather than hoped for: without the lock this one recognises, extends the session's
            # segments and lands while the other waits, and the other then replaces it with a body that
            # was snapshotted before the callee existed.
            pbx.first_is_posting.wait(timeout=10)
            transcription._recognise_and_post(session, stereo, "token", pbx)

        threads = [
            threading.Thread(target=post_the_greeting, name="first"),
            threading.Thread(target=post_the_conversation, name="second"),
        ]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=30)
        for thread in threads:
            self.assertFalse(thread.is_alive(), "a stretch's post never finished")

        # **The claim, asserted first because it is the product's and the rest is mechanism.** The PBX
        # replaces a call's transcript, so the post that lands last is the stored one, and it holds both
        # parties: one segment from the greeting and both parties' from the conversation.
        #
        # Measured with the lock removed from `_recognise_and_post`: the conversation's post lands first
        # with three segments, the greeting's lands second with one, and the stored transcript is the
        # caller alone. That is the fault this guards, reproduced rather than imagined.
        self.assertEqual(
            pbx.posts[-1]["speakers"],
            ["callee", "caller"],
            f"the last post is the stored transcript and it lost a party: {pbx.posts}",
        )
        self.assertEqual(pbx.posts[-1]["segments"], 3, pbx.posts)
        # The two posts, in the order their sockets closed, and the greeting's not overtaken: the lock
        # doing the work rather than luck.
        self.assertEqual([post["who"] for post in pbx.posts], ["first", "second"])
        self.assertFalse(pbx.posts[0]["overtaken"], pbx.posts)
        # And the last post is a superset of the one before it, which is what makes "the last post" and
        # "the post with both parties in it" the same sentence.
        self.assertEqual(pbx.posts[0]["speakers"], ["caller"])

    def test_one_calls_transcription_does_not_hold_up_anothers(self) -> None:
        # **The lock is per call, and a global one would read as the same fix.** It would also serialise
        # every call on the deployment behind one slow recogniser, so the two posts here are of *different*
        # calls and each must land without waiting for the other.
        sessions = transcription.Sessions()
        planned = transcription.plan(brief())
        one = sessions.open("one", planned, 0.0)
        another = sessions.open("another", planned, 0.0)
        mono_one, _ = self.two_stretches()
        mono_another, _ = self.two_stretches()
        pbx = RacingPbx(self.HOLD_SECONDS)

        threads = [
            threading.Thread(
                target=lambda: transcription._recognise_and_post(one, mono_one, "one", pbx),
                name="first",
            ),
            threading.Thread(
                target=lambda: transcription._recognise_and_post(
                    another, mono_another, "another", pbx
                ),
                name="second",
            ),
        ]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join(timeout=30)
        for thread in threads:
            self.assertFalse(thread.is_alive(), "a call's post never finished")
        # The first call's post *was* overtaken, and that is correct here: it waited and the other call's
        # post landed while it did. Under one global lock the other call could not have started, so this
        # would have timed out and landed first instead — which is the assertion, keyed on which thread
        # rather than on a position in the list.
        held = next(post for post in pbx.posts if post["who"] == "first")
        self.assertTrue(held["overtaken"], pbx.posts)
        self.assertEqual([post["who"] for post in pbx.posts], ["second", "first"])


class AgainstTheFakeProvider(unittest.TestCase):
    """The runtime's two provider calls, driven against the harness's own OpenAI-compatible endpoint.

    **Two independent implementations of one shape, which is what makes this more than a round trip.** The
    runtime builds the request and `fake_provider` reads it; neither was written from the other, so a
    multipart body only the runtime's own reader understood, or a model field under the wrong name, fails
    here. The live telephony step then proves the same pair over a real call's audio — this is the part
    that can run in any CI job in half a second.
    """

    def setUp(self) -> None:
        import threading
        from argparse import Namespace

        sys.path.insert(0, str(Path(__file__).resolve().parent))
        import fake_provider

        self.arguments = Namespace(
            expect_key="the-organisations-key",
            say="The caller asked for the sales desk.",
            choose=None,
            no_tool_call=True,
            tool_delay=0,
            transcript="Is this the sales desk?",
            result=None,
            sample_rate=16000,
        )
        self.server = fake_provider.Provider(("127.0.0.1", 0), self.arguments)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.addCleanup(self.server.shutdown)

    @staticmethod
    def request(url: str, body: bytes, headers: dict[str, str]) -> tuple[int, object]:
        import urllib.error
        import urllib.request

        message = urllib.request.Request(url, data=body, method="POST", headers=headers)
        try:
            with urllib.request.urlopen(message, timeout=10) as answer:
                raw = answer.read()
                return answer.status, (json.loads(raw) if raw else None)
        except urllib.error.HTTPError as error:
            return error.code, None

    def seen(self) -> list[dict[str, object]]:
        import urllib.request

        with urllib.request.urlopen(f"{self.base}/seen", timeout=10) as answer:
            found = json.loads(answer.read())
        assert isinstance(found, list)
        return found

    def test_a_partys_audio_reaches_the_recogniser_as_a_wav_under_its_own_model(self) -> None:
        recogniser = transcription.Recogniser(
            dialect="openai-compatible",
            model="whisper-1",
            base_url=self.base,
            language="en",
            api_key="the-organisations-key",
        )
        # A second of 8 kHz audio, which is what one party of a narrowband call sounds like to this.
        answer = transcription.recognise(recogniser, b"\x01\x02" * 8000, 8000, self.request)
        found, _ = transcription.segments_of(answer, "caller", 0, 1000)
        self.assertEqual(len(found), 1)
        self.assertEqual(found[0]["text"], "Is this the sales desk?")
        self.assertEqual(found[0]["speaker"], "caller")

        entry = next(
            record for record in self.seen() if record["path"] == "/v1/audio/transcriptions"
        )
        self.assertEqual(entry["answered"], 200)
        self.assertEqual(entry["key_presented"], "the-organisations-key")
        self.assertEqual(entry["model"], "whisper-1")
        self.assertEqual(entry["language"], "en")
        # The audio itself: a whole WAV of the samples handed in, 44 bytes of header and 16,000 of data.
        self.assertEqual(entry["audio_head"], "RIFF")
        self.assertEqual(entry["audio_bytes"], 44 + 16000)

    def test_a_wrong_credential_is_a_refusal_and_not_an_empty_transcript(self) -> None:
        # The credential leg, which is the half that makes "the organisation's key reaches the recogniser"
        # a test rather than a hope: take the key out and nothing is transcribed, loudly.
        recogniser = transcription.Recogniser(
            dialect="openai-compatible",
            model="whisper-1",
            base_url=self.base,
            api_key="not-the-organisations-key",
        )
        with self.assertRaises(transcription.TranscriptionRefused) as refused:
            transcription.recognise(recogniser, b"\x01\x02" * 800, 8000, self.request)
        self.assertIn("401", str(refused.exception))

    def test_the_transcript_is_summarised_in_one_answer_rather_than_a_stream(self) -> None:
        summariser = transcription.Summariser(
            dialect="openai-compatible",
            model="a-small-model",
            base_url=self.base,
            api_key="the-organisations-key",
        )
        summary = transcription.summarise(
            summariser, "Caller: Is this sales?\nCallee: It is.", self.request
        )
        self.assertEqual(summary, "The caller asked for the sales desk.")
        entry = next(record for record in self.seen() if record["path"] == "/v1/chat/completions")
        self.assertEqual(entry["model"], "a-small-model")
        # The operator's transcript went as the user turn and the instruction as the system one, which is
        # what keeps a call's words out of the prompt that tells the model what to do with them.
        self.assertIn("Is this sales?", json.dumps(entry["messages"]))
        self.assertIn("at most five sentences", str(entry["system"]))


if __name__ == "__main__":
    unittest.main()
