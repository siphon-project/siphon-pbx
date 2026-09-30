"""The voice runtime's planning half, tested without pipecat, a provider or a call.

`runtime.plan` is the seam worth testing here: it turns one brief into the decision about what each of the
three jobs of a conversation is done by. Everything after it constructs vendor clients, which is what the
telephony harness proves on a real call against a fake OpenAI-compatible endpoint.

`runtime.py` imports nothing but the standard library at module level, which is what lets this run in the
same `python3 -m unittest` job as the SIP script policy tests, with nothing installed.
"""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "voice-runtime"))

import runtime  # noqa: E402 - the path insert above is what makes it importable


def provider(dialect: str = "openai-compatible", **overrides: object) -> dict[str, object]:
    role: dict[str, object] = {
        "dialect": dialect,
        "base_url": "https://provider.example.com",
        "model": "a-model",
        "api_key": "the-organisations-key",
    }
    role.update(overrides)
    return role


def brief(**overrides: object) -> dict[str, object]:
    document: dict[str, object] = {
        "call_id": "b2b-1@example.invalid",
        "instructions": "Ask what the caller is calling about.",
        "deadline_secs": 30,
        "options": [
            {"option": "sales", "means": "buying something new"},
            {"option": "support"},
        ],
        "runtime": {
            "speech_to_text": provider(language="nl"),
            "language_model": provider(),
            "text_to_speech": provider(voice="a-voice"),
        },
    }
    document.update(overrides)
    return document


class Planning(unittest.TestCase):
    def test_a_brief_plans_all_three_jobs_with_the_organisations_own_credential(self) -> None:
        planned = runtime.plan(brief())
        self.assertEqual(planned.call_id, "b2b-1@example.invalid")
        self.assertEqual(sorted(planned.roles), sorted(runtime.ROLES))
        for role in runtime.ROLES:
            spec = planned.roles[role]
            self.assertEqual(spec.dialect, "openai-compatible")
            self.assertEqual(spec.base_url, "https://provider.example.com")
            self.assertEqual(spec.api_key, "the-organisations-key")
            self.assertFalse(spec.is_local)
        self.assertEqual(planned.roles["speech_to_text"].language, "nl")
        self.assertEqual(planned.roles["text_to_speech"].voice, "a-voice")

    def test_a_role_describes_itself_for_a_log_without_naming_the_credential(self) -> None:
        # The line this produces goes into a container log on every call, so it is the most likely place
        # for a key to escape. It says whether there was one and never what it was.
        described = runtime.plan(brief()).roles["language_model"].describe()
        self.assertIn("key=present", described)
        self.assertNotIn("the-organisations-key", described)
        without = runtime.plan(
            brief(
                runtime={
                    "speech_to_text": provider(api_key=None),
                    "language_model": provider(api_key=None),
                    "text_to_speech": provider(api_key=None, voice="a-voice"),
                }
            )
        )
        self.assertIn("key=absent", without.roles["language_model"].describe())

    def test_the_operators_instructions_come_first_and_are_never_edited(self) -> None:
        prompt = runtime.plan(brief()).system_prompt()
        self.assertTrue(prompt.startswith("Ask what the caller is calling about."))
        # And what the runtime adds is about the medium and the tools, which an operator has no way to know.
        self.assertIn("telephone call", prompt)

    def test_a_menus_options_reach_the_model_with_their_descriptions(self) -> None:
        planned = runtime.plan(brief())
        self.assertTrue(planned.is_a_menu)
        self.assertEqual(planned.option_words(), ["sales", "support"])
        prompt = planned.system_prompt()
        self.assertIn("sales (buying something new)", prompt)
        self.assertIn("support", prompt)
        self.assertIn(runtime.CHOOSE_TOOL, prompt)

    def test_a_conversation_with_no_options_is_told_to_finish_and_offered_no_choice(self) -> None:
        planned = runtime.plan(brief(options=[]))
        self.assertFalse(planned.is_a_menu)
        prompt = planned.system_prompt()
        self.assertIn(runtime.FINISH_TOOL, prompt)
        self.assertNotIn(runtime.CHOOSE_TOOL, prompt)

    def test_a_brief_with_no_runtime_configuration_is_refused_rather_than_guessed(self) -> None:
        # That is the brief of a bot somebody else runs. It cannot reach this runtime — the PBX serves the
        # field only to a request authenticated as this runtime — and if it did, building a pipeline out of
        # defaults nobody chose would be the wrong answer.
        with self.assertRaises(runtime.BriefRefused) as refusal:
            runtime.plan(brief(runtime=None))
        self.assertIn("not one this PBX runs", str(refusal.exception))

    def test_every_job_has_to_be_named(self) -> None:
        for missing in runtime.ROLES:
            configured = dict(brief()["runtime"])  # type: ignore[arg-type]
            del configured[missing]
            with self.assertRaises(runtime.BriefRefused) as refusal:
                runtime.plan(brief(runtime=configured))
            self.assertIn(missing, str(refusal.exception))
        # The control: with all three named the same brief is planned.
        self.assertEqual(len(runtime.plan(brief()).roles), 3)

    def test_a_provider_role_with_no_address_is_refused(self) -> None:
        with self.assertRaises(runtime.BriefRefused) as refusal:
            runtime.plan(
                brief(
                    runtime={
                        "speech_to_text": provider(base_url=None),
                        "language_model": provider(),
                        "text_to_speech": provider(voice="a-voice"),
                    }
                )
            )
        self.assertIn("names no address", str(refusal.exception))

    def test_there_is_no_local_language_model_and_asking_for_one_says_what_to_do(self) -> None:
        with self.assertRaises(runtime.BriefRefused) as refusal:
            runtime.plan(
                brief(
                    runtime={
                        "speech_to_text": provider(),
                        "language_model": {"dialect": "local", "model": "something"},
                        "text_to_speech": provider(voice="a-voice"),
                    }
                )
            )
        self.assertIn("no local language model", str(refusal.exception))
        self.assertIn("configure an endpoint", str(refusal.exception))

    def test_a_local_model_is_refused_where_this_image_does_not_carry_one_and_planned_where_it_does(
        self,
    ) -> None:
        """The honest half of the local-model story, from both ends.

        The models that run in the runtime's own process have never held a call on any host this project
        has, so what *is* proven is that a runtime built without them refuses a brief asking for one by
        name instead of half-serving the call. The positive control is the other half: with them present
        the same brief plans, so this is not a test that passes because every local brief is refused.
        """
        local = brief(
            runtime={
                "speech_to_text": {"dialect": "local", "model": "small"},
                "language_model": provider(),
                "text_to_speech": {"dialect": "local", "model": "af_heart"},
            }
        )
        available = runtime._local_models_available
        try:
            runtime._local_models_available = lambda: False  # type: ignore[assignment]
            with self.assertRaises(runtime.BriefRefused) as refusal:
                runtime.plan(local)
            self.assertIn("built without the models", str(refusal.exception))
            self.assertIn("WITH_LOCAL_MODELS=1", str(refusal.exception))

            runtime._local_models_available = lambda: True  # type: ignore[assignment]
            planned = runtime.plan(local)
            self.assertTrue(planned.roles["speech_to_text"].is_local)
            self.assertTrue(planned.roles["text_to_speech"].is_local)
            self.assertIsNone(planned.roles["speech_to_text"].base_url)
            self.assertIsNone(planned.roles["speech_to_text"].api_key)
            self.assertIn("at=this process", planned.roles["text_to_speech"].describe())
            self.assertIn("key=absent", planned.roles["text_to_speech"].describe())
        finally:
            runtime._local_models_available = available  # type: ignore[assignment]

    def test_a_brief_with_no_instructions_is_refused(self) -> None:
        with self.assertRaises(runtime.BriefRefused):
            runtime.plan(brief(instructions="   "))


class StreamingAddresses(unittest.TestCase):
    def test_a_stored_https_base_url_becomes_the_ws_address_a_streaming_client_wants(self) -> None:
        self.assertEqual(
            runtime.websocket_url("https://api.example.com", "/tts/websocket"),
            "wss://api.example.com/tts/websocket",
        )
        self.assertEqual(
            runtime.websocket_url("https://api.example.com/", ""), "wss://api.example.com"
        )
        # A path prefix is kept, which is the only reading that lets a self-hosted gateway work.
        self.assertEqual(
            runtime.websocket_url("https://gateway.example.com/voices", "/tts/websocket"),
            "wss://gateway.example.com/voices/tts/websocket",
        )
        # Plain HTTP stays plain, so a provider on the organisation's own loopback is reachable.
        self.assertEqual(
            runtime.websocket_url("http://127.0.0.1:8000", ""), "ws://127.0.0.1:8000"
        )

    def test_an_address_that_is_not_one_is_refused(self) -> None:
        for refused in ["", "api.example.com", "ftp://api.example.com", "wss://api.example.com"]:
            with self.assertRaises(runtime.BriefRefused, msg=f"{refused!r} was accepted"):
                runtime.websocket_url(refused, "")


class OpenAiAddresses(unittest.TestCase):
    def test_the_version_path_is_added_because_the_pbx_stores_a_base_url_without_one(self) -> None:
        # The PBX appends the whole route per capability (`/v1/chat/completions`), so it stores the address
        # without a path; the SDK appends only the leaf, so it wants the version on the base. Get this
        # wrong and every request is a 404, which reaches a caller as a bot that says nothing.
        self.assertEqual(
            runtime.openai_base_url("http://provider.example.com:9109"),
            "http://provider.example.com:9109/v1",
        )
        self.assertEqual(
            runtime.openai_base_url("https://provider.example.com/"),
            "https://provider.example.com/v1",
        )
        # An address somebody already ended in it is left alone rather than doubled.
        self.assertEqual(
            runtime.openai_base_url("https://gateway.example.com/v1"),
            "https://gateway.example.com/v1",
        )
        self.assertIsNone(runtime.openai_base_url(None))
        self.assertIsNone(runtime.openai_base_url(""))


class SessionAddress(unittest.TestCase):
    def test_the_session_and_the_call_are_read_from_the_address_the_engine_dialled(self) -> None:
        parameters = runtime.session_parameters(
            "ws://127.0.0.1:9101/voice?call=b2b-1%40example.invalid&session=0123456789abcdef"
        )
        self.assertEqual(parameters["session"], "0123456789abcdef")
        # A Call-ID is a free-form token, so half-decoding one would name a call nobody has.
        self.assertEqual(parameters["call"], "b2b-1@example.invalid")

    def test_an_address_with_no_session_yields_none_rather_than_a_blank_one(self) -> None:
        self.assertEqual(runtime.session_parameters("ws://127.0.0.1:9101/voice").get("session"), None)


if __name__ == "__main__":
    unittest.main()
