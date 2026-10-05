"""The harness's fake AI provider, tested against itself.

A fake that answers the wrong shape is a harness that fails for a reason nobody can read, and a fake whose
credential check does not work is a live test that claims to prove credentials reach the bot and proves
nothing. So both are asserted here, with the positive control beside each refusal.

What this cannot cover is that the real provider SDK is happy with these answers — for that the shapes were
checked against the installed client, and the telephony harness runs the whole thing on a call.
"""

from __future__ import annotations

import json
import sys
import threading
import unittest
import urllib.error
import urllib.request
from argparse import Namespace
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import fake_provider  # noqa: E402 - the path insert above is what makes it importable

THE_KEY = "the-organisations-key"


def arguments(**overrides: object) -> Namespace:
    settings: dict[str, object] = {
        "host": "127.0.0.1",
        "port": 0,
        "expect_key": THE_KEY,
        "transcript": "I would like to buy something",
        "say": "Of course.",
        "choose": "sales",
        "no_tool_call": False,
        "sample_rate": 16000,
        # No delay in these tests: what the delay is for is the live call, where the flow hangs up the
        # moment the report lands.
        "tool_delay": 0.0,
        "result": "",
    }
    settings.update(overrides)
    return Namespace(**settings)


CHOOSE_TOOL = {
    "type": "function",
    "function": {
        "name": "choose_option",
        "parameters": {
            "type": "object",
            "properties": {"option": {"type": "string", "enum": ["sales", "support"]}},
        },
    },
}


class Serving(unittest.TestCase):
    provider: fake_provider.Provider
    thread: threading.Thread

    def start(self, **overrides: object) -> str:
        self.provider = fake_provider.Provider(("127.0.0.1", 0), arguments(**overrides))
        self.thread = threading.Thread(target=self.provider.serve_forever, daemon=True)
        self.thread.start()
        self.addCleanup(self.stop)
        return f"http://127.0.0.1:{self.provider.server_address[1]}"

    def stop(self) -> None:
        self.provider.shutdown()
        self.provider.server_close()
        self.thread.join(timeout=5)

    def post(
        self, base: str, path: str, body: object, key: str | None = THE_KEY
    ) -> tuple[int, bytes]:
        headers = {"content-type": "application/json"}
        if key is not None:
            headers["authorization"] = f"Bearer {key}"
        request = urllib.request.Request(
            base + path, data=json.dumps(body).encode(), headers=headers, method="POST"
        )
        try:
            with urllib.request.urlopen(request, timeout=5) as answer:
                return answer.status, answer.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    def get(self, base: str, path: str) -> object:
        with urllib.request.urlopen(base + path, timeout=5) as answer:
            return json.loads(answer.read())


class Credentials(Serving):
    def test_only_the_configured_key_is_served_and_every_route_says_so(self) -> None:
        base = self.start()
        for path, body in [
            ("/v1/chat/completions", {"model": "m", "messages": []}),
            ("/v1/audio/transcriptions", {}),
            ("/v1/audio/speech", {"input": "hello", "voice": "a-voice"}),
        ]:
            wrong, _ = self.post(base, path, body, key="not-the-key")
            self.assertEqual(wrong, 401, f"{path} served a wrong key")
            missing, _ = self.post(base, path, body, key=None)
            self.assertEqual(missing, 401, f"{path} served no key at all")
            # The control beside each refusal: the same request with the configured key is served.
            right, _ = self.post(base, path, body)
            self.assertEqual(right, 200, f"{path} refused the configured key")

    def test_every_request_is_recorded_with_the_key_it_presented(self) -> None:
        # This is the recording the live harness asserts on to show that the organisation's own credential
        # reached the bot, so a fake that recorded nothing would make that claim unfalsifiable.
        base = self.start()
        self.post(base, "/v1/audio/speech", {"input": "hello", "voice": "a-voice"})
        self.post(base, "/v1/audio/speech", {"input": "hello", "voice": "a-voice"}, key="wrong")
        seen = self.get(base, "/seen")
        assert isinstance(seen, list)
        self.assertEqual([entry["key_presented"] for entry in seen], [THE_KEY, "wrong"])
        self.assertEqual([entry["answered"] for entry in seen], [200, 401])

    def test_a_provider_told_to_expect_no_key_serves_anything_which_is_what_a_local_endpoint_does(
        self,
    ) -> None:
        base = self.start(expect_key="")
        status, _ = self.post(base, "/v1/audio/speech", {"input": "hi"}, key=None)
        self.assertEqual(status, 200)


class Answers(Serving):
    def test_the_model_streams_a_reply_and_a_tool_call_when_the_options_were_offered(self) -> None:
        base = self.start()
        status, body = self.post(
            base,
            "/v1/chat/completions",
            {"model": "m", "messages": [{"role": "user", "content": "hi"}], "tools": [CHOOSE_TOOL]},
        )
        self.assertEqual(status, 200)
        chunks = [
            json.loads(line[len("data: ") :])
            for line in body.decode().splitlines()
            if line.startswith("data: ") and not line.endswith("[DONE]")
        ]
        spoken = "".join(
            chunk["choices"][0]["delta"].get("content") or "" for chunk in chunks
        )
        self.assertEqual(spoken, "Of course.")
        calls = [
            call
            for chunk in chunks
            for call in chunk["choices"][0]["delta"].get("tool_calls") or []
        ]
        self.assertEqual([call["function"]["name"] for call in calls], ["choose_option"])
        self.assertEqual(json.loads(calls[0]["function"]["arguments"]), {"option": "sales"})
        self.assertIn("[DONE]", body.decode())

    def test_the_model_names_no_option_where_none_were_offered_or_none_was_asked_for(self) -> None:
        # Both halves of "the PBX routes on a report and not on what the model says": with no tools there
        # is nothing to report through, and `--no-tool-call` is how the harness makes a bot that talks and
        # decides nothing.
        base = self.start()
        _, body = self.post(
            base, "/v1/chat/completions", {"model": "m", "messages": [], "tools": []}
        )
        self.assertNotIn("tool_calls", body.decode())
        self.stop()
        base = self.start(no_tool_call=True)
        _, body = self.post(
            base, "/v1/chat/completions", {"model": "m", "messages": [], "tools": [CHOOSE_TOOL]}
        )
        self.assertNotIn("choose_option", body.decode())

    def test_the_recogniser_answers_both_the_plain_and_the_verbose_shape(self) -> None:
        base = self.start()
        _, body = self.post(base, "/v1/audio/transcriptions", {})
        answer = json.loads(body)
        self.assertEqual(answer["text"], "I would like to buy something")
        self.assertEqual(answer["segments"][0]["text"], "I would like to buy something")

    def test_the_voice_answers_whole_samples_at_the_rate_it_was_started_with(self) -> None:
        base = self.start(sample_rate=16000)
        _, body = self.post(base, "/v1/audio/speech", {"input": "hello", "voice": "a-voice"})
        expected = 16000 * fake_provider.SPEECH_MILLISECONDS // 1000 * 2
        self.assertEqual(len(body), expected)
        self.assertEqual(len(body) % 2, 0, "a half sample would be decoded as noise")
        self.stop()
        base = self.start(sample_rate=8000)
        _, body = self.post(base, "/v1/audio/speech", {"input": "hello", "voice": "a-voice"})
        self.assertEqual(len(body), 8000 * fake_provider.SPEECH_MILLISECONDS // 1000 * 2)

    def test_the_tool_call_can_be_held_back_so_the_synthesiser_has_time_to_be_heard(self) -> None:
        # The words have to leave before the delay and the tool call after it, or the delay would just make
        # the whole answer late and the caller would still hear nothing before the flow hung up.
        import time

        base = self.start(tool_delay=0.6)
        started = time.monotonic()
        _, body = self.post(
            base, "/v1/chat/completions", {"model": "m", "messages": [], "tools": [CHOOSE_TOOL]}
        )
        elapsed = time.monotonic() - started
        self.assertGreater(elapsed, 0.5, "the tool call was not held back at all")
        text = body.decode()
        self.assertLess(
            text.index("Of course."),
            text.index("choose_option"),
            "the words must leave before the tool call, not with it",
        )

    def test_the_system_instruction_is_recorded_wherever_the_dialect_put_it(self) -> None:
        base = self.start()
        self.post(
            base,
            "/v1/chat/completions",
            {
                "model": "m",
                "messages": [
                    {"role": "system", "content": "Ask what they want."},
                    {"role": "user", "content": "hi"},
                ],
            },
        )
        seen = self.get(base, "/seen")
        assert isinstance(seen, list)
        self.assertEqual(seen[0]["system"], "Ask what they want.")


class TranscriptionUploads(unittest.TestCase):
    """What the recogniser route records about the audio it was sent.

    **Built by the runtime's own encoder and read by the harness's reader**, which is the point: each half
    is the other's independent check, so a reader that agreed with a hand-written literal and with nothing
    the runtime actually sends could not pass this. Without it the live assertion "a whole call's audio
    reached the recogniser" rests on a parser nobody exercised.
    """

    def setUp(self) -> None:
        sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "voice-runtime"))
        import transcription

        self.transcription = transcription

    def test_the_fields_and_the_audio_of_a_request_the_runtime_built_are_read_back(self) -> None:
        audio = self.transcription.wav_of(b"\x01\x02" * 400, 8000)
        content_type, body = self.transcription.multipart(
            {"model": "whisper-1", "response_format": "verbose_json", "language": "en"},
            "call.wav",
            audio,
        )
        found = fake_provider._multipart_fields(body, content_type)
        self.assertEqual(found["model"], "whisper-1")
        self.assertEqual(found["response_format"], "verbose_json")
        self.assertEqual(found["language"], "en")
        # The whole WAV, byte for byte, and recognisably one: this is what tells "a call's audio arrived"
        # from "a request arrived".
        self.assertEqual(found["audio_bytes"], len(audio))
        self.assertEqual(found["audio_head"], "RIFF")

    def test_a_request_that_carried_no_audio_records_none_rather_than_nothing(self) -> None:
        # The failure this exists to catch, and it has to be visible as a number: a recogniser answering a
        # transcript for a request with no audio in it is what a broken de-interleave looks like from the
        # outside, and an absent key would read as "not asserted" instead of as "nothing arrived".
        for body, content_type in [
            (b"", "application/json"),
            (b"{}", "application/json"),
            (b"--x\r\n\r\n", "multipart/form-data; boundary=x"),
        ]:
            found = fake_provider._multipart_fields(body, content_type)
            self.assertEqual(found["audio_bytes"], 0, f"{content_type}: {found}")
            self.assertEqual(found["audio_head"], "")


if __name__ == "__main__":
    unittest.main()
