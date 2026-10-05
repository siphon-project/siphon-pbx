"""The voice runtime: the process that *is* every voice bot and every transcriber this PBX runs itself.

One service for every organisation on the instance. Nothing about a tenant is configured here, nothing is
written to disk, and nothing has to be restarted when somebody changes a prompt or swaps a voice: the
engine dials a WebSocket per call, the address carries that call's session token, and everything the
conversation needs arrives in that call's brief.

**Two jobs, told apart by the address.** A bot takes over a call's audio and reports what it made of the
conversation; a transcriber is handed a copy of the audio and posts a transcript afterwards. The engine's
address says which (`?job=transcription`), and `transcription.py` is the second half — including the one
piece of state this process holds, since a conversation's audio arrives as more than one socket.

    caller -> siphon-sip -> siphon-rtp --(media WebSocket, one per call)--> this
                                                                             |
                            GET /voice/sessions/<token> (loopback) <----------+
                            POST /voice/sessions/<token>/report ------------->

**Why the brief and not the environment.** `pipecat-siphon`'s own agent example reads its providers and
its keys from environment variables at startup, which is right for one bot serving one organisation. Here
one process serves every organisation, so a startup-time selection would either be wrong for all but one
of them or need a process each. The brief is per call, so the selection is too.

**Credentials.** A role's key arrives in the brief, over loopback, authenticated with this runtime's own
token, and lives in this process for the length of the call. Nothing is written down: no file, no
environment variable, no log line. `_redacted` is what goes into a log; the key itself is passed straight
to the service object that needs it.

**What is deliberately not here.** No routing, no call control, no decision about where the call goes
next. The bot hears the caller, speaks, and reports what it made of the conversation; the PBX checks that
report against the flow's own option list and routes on it. A model that invents an option cannot send a
call anywhere the flow was not drawn to send it, and that check is in the PBX rather than in this prompt
because a prompt is advice and a port list is not.

**Two shapes of image.** Built without `WITH_LOCAL_MODELS` this serves the cloud dialects only and is a
few hundred megabytes; built with them it also carries whisper and kokoro, and torch, which is several
gigabytes. A brief asking for a local model on a runtime built without them is **refused, loudly, with
the call taking its flow's unavailable port** — never half-served. `_local_models_available` is the whole
of that, and `the_local_models_are_not_in_this_image` in the harness is what proves it.

Everything above the pipeline builders is standard library only, so the planning half can be tested
without pipecat installed; see `deploy/e2e/test_voice_runtime.py`.
"""

from __future__ import annotations

import argparse
import asyncio
import importlib.util
import json
import logging
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from typing import Any

import transcription

logger = logging.getLogger("voice-runtime")

PIPELINE_SAMPLE_RATE = 16000
"""What the pipeline runs at, matching `ws_sample_rate` on the rendered `voice_bot` media profile
(`siphon_sip.rs`'s `BOT_WIRE_RATE`). The two have to agree exactly: the engine converts once, at the RTP
boundary, and a mismatch is resampled twice or not at all."""

WIRE_PTIME_MS = 20
"""The engine's packetisation time. One WebSocket frame is one ptime; pipecat's transport defaults to four
10 ms chunks per frame, which an engine stamping each frame as one ptime turns into overlapping packets and
silence on the handset."""

MAXIMUM_RESPONSE_TOKENS = 400
"""A phone turn is a couple of sentences. Long answers are worse on a call, not better."""

TURN_END_SILENCE_SECONDS = 0.2
"""How long a caller has to stop talking before the model is asked. The engine's own detector supplies the
edges; this is the settle time after them."""

KICKOFF = "[The caller has just come on the line and has not spoken yet.]"
"""The first turn is the bot's. A caller who hears nothing assumes the line is dead, and a bot that waits
for a caller who is waiting for the bot is a call that ends in silence."""

DIALECT_LOCAL = "local"
"""The one dialect that is not a provider: a model this process loads itself."""

ROLES = ("speech_to_text", "language_model", "text_to_speech")
"""The three jobs of a conversation, in the order a turn goes through them. Must match
`siphon_pbx_core::voice_bots::Role`, which is what fills the brief."""

CHOOSE_TOOL = "choose_option"
"""The tool the model calls to report which of the flow's options the caller asked for."""

FINISH_TOOL = "finish_conversation"
"""The tool the model calls when the conversation is over and there is nothing to choose."""

TRANSCRIPT_POST_ATTEMPTS = 10
"""How many times a call's transcript is offered while the PBX says the call's own record is not written
yet. Ten at a second apart is far past the milliseconds that race takes, and it is bounded because a
transcript nobody will ever take should stop being offered."""

TRANSCRIPT_RETRY_SECONDS = 1.0

PROVIDER_TIMEOUT_SECONDS = 120.0
"""How long a provider has to answer. Generous, because recognising a whole call's audio is not a turn of
a conversation and a recogniser that takes a minute over an hour-long call is working, not stuck."""


class BriefRefused(Exception):
    """The brief cannot be served, with a reason fit to report to the PBX.

    Raised rather than logged-and-continued on purpose: a runtime that built a pipeline out of whatever
    the brief did supply would answer the call, sound healthy and do the wrong thing. Every raise here
    ends as a `failed` report, which takes the flow's unavailable port.
    """


def _redacted(value: object) -> str:
    """What a log line may say about a credential, which is only whether there was one."""
    return "present" if value else "absent"


@dataclass
class RoleSpec:
    """One role of one call, as planned from the brief.

    Deliberately not the pipecat service object: this is the decision, made from data, and it can be
    asserted on without importing pipecat or reaching a provider.
    """

    role: str
    dialect: str
    model: str
    base_url: str | None = None
    voice: str | None = None
    language: str | None = None
    api_key: str | None = None

    @property
    def is_local(self) -> bool:
        return self.dialect == DIALECT_LOCAL

    def describe(self) -> str:
        """This role in a log line: what it is, where it goes, and whether a key came with it."""
        where = self.base_url or "this process"
        return (
            f"{self.role}={self.dialect} model={self.model} at={where} "
            f"voice={self.voice or '-'} language={self.language or '-'} key={_redacted(self.api_key)}"
        )


@dataclass
class Plan:
    """Everything one call needs, planned from its brief."""

    call_id: str
    instructions: str
    options: list[dict[str, str]] = field(default_factory=list)
    roles: dict[str, RoleSpec] = field(default_factory=dict)

    @property
    def is_a_menu(self) -> bool:
        """Whether the flow declared options, which is what makes this a spoken menu rather than a chat."""
        return bool(self.options)

    def option_words(self) -> list[str]:
        """The words the model may report, which become the tool's enumeration."""
        return [option["option"] for option in self.options]

    def system_prompt(self) -> str:
        """What the model is told: the operator's instructions, then how to behave on a phone call.

        The operator's words come **first** and are never edited. What follows is about the medium and the
        tools, which the operator has no way to know about and should not have to write.
        """
        parts = [self.instructions.strip()]
        parts.append(
            "You are speaking to someone on a telephone call. Your words are read out loud, so write "
            "them as speech: short sentences, no lists, no markdown, no emoji, and no stage directions. "
            "Say numbers as words. If you did not understand, say so and ask once more."
        )
        if self.is_a_menu:
            described = "; ".join(
                option["option"] + (f" ({option['means']})" if option.get("means") else "")
                for option in self.options
            )
            parts.append(
                f"Your job is to find out which one of these the caller wants: {described}. "
                f"As soon as you know, call {CHOOSE_TOOL} with that exact word, and say nothing else "
                f"first. If the caller wants something that is not on that list, or will not say, call "
                f"{CHOOSE_TOOL} anyway with the closest one only if you are sure; otherwise call "
                f"{FINISH_TOOL}."
            )
        else:
            parts.append(
                f"When the conversation has run its course, call {FINISH_TOOL}. Do not say goodbye "
                "before calling it."
            )
        return "\n\n".join(parts)


def _local_models_available() -> bool:
    """Whether this image carries the models that run in this process.

    Asked by import machinery rather than by a build flag baked into a constant, so the answer is about
    what is actually installed. A runtime whose build argument said yes and whose wheels failed would
    otherwise report itself capable and fail at the first call.
    """
    return all(
        importlib.util.find_spec(module) is not None
        for module in ("faster_whisper", "kokoro_onnx")
    )


def _role_from_brief(role: str, given: object) -> RoleSpec:
    """One role of the brief, checked. Every refusal here names the role and never a credential."""
    if not isinstance(given, dict):
        raise BriefRefused(f"the brief's {role} is not an object")
    dialect = given.get("dialect")
    model = given.get("model")
    if not isinstance(dialect, str) or not dialect:
        raise BriefRefused(f"the brief's {role} names no dialect")
    if not isinstance(model, str) or not model:
        raise BriefRefused(f"the brief's {role} names no model")
    spec = RoleSpec(
        role=role,
        dialect=dialect,
        model=model,
        base_url=given.get("base_url"),
        voice=given.get("voice"),
        language=given.get("language"),
        api_key=given.get("api_key"),
    )
    if spec.is_local:
        if role == "language_model":
            # There is no local language model by design: one served over the `v1` shape is an
            # openai-compatible provider with a base URL on the organisation's own hardware. A brief
            # asking for one is a brief built by something that does not agree with the PBX.
            raise BriefRefused("there is no local language model; configure an endpoint for it")
        if not _local_models_available():
            raise BriefRefused(
                f"this voice runtime was built without the models that run in its own process, so it "
                f"cannot do {role} locally: rebuild it with WITH_LOCAL_MODELS=1, or point that job at "
                f"one of the organisation's providers"
            )
    elif not spec.base_url:
        raise BriefRefused(f"the brief's {role} is a {dialect} provider and names no address")
    return spec


def plan(brief: object) -> Plan:
    """Turn a brief into a plan, or say why it cannot be served.

    Pure, and standard library only, which is what lets the harness assert on the mapping without
    pipecat, a provider or a call.
    """
    if not isinstance(brief, dict):
        raise BriefRefused("the brief is not an object")
    runtime = brief.get("runtime")
    if runtime is None:
        # The brief of a bot somebody else runs. It cannot reach here — the PBX serves this field only to
        # a request authenticated as this runtime — so if it does, something is wired to the wrong bot and
        # guessing a pipeline would be the wrong answer.
        raise BriefRefused(
            "the brief carries no runtime configuration, so this session is not one this PBX runs"
        )
    if not isinstance(runtime, dict):
        raise BriefRefused("the brief's runtime configuration is not an object")
    instructions = brief.get("instructions")
    if not isinstance(instructions, str) or not instructions.strip():
        raise BriefRefused("the brief carries no instructions, so there is nothing to tell the model")
    options: list[dict[str, str]] = []
    for given in brief.get("options") or []:
        if isinstance(given, dict) and isinstance(given.get("option"), str):
            options.append(
                {"option": given["option"], "means": str(given.get("means") or "")}
            )
    roles = {}
    for role in ROLES:
        if role not in runtime:
            raise BriefRefused(f"the brief's runtime configuration names no {role}")
        roles[role] = _role_from_brief(role, runtime[role])
    call_id = brief.get("call_id")
    return Plan(
        call_id=call_id if isinstance(call_id, str) else "",
        instructions=instructions,
        options=options,
        roles=roles,
    )


def session_parameters(target: str) -> dict[str, str]:
    """The query parameters of the address the engine dialled.

    The engine substitutes the SIP Call-ID into `{call_id}` verbatim rather than escaping it, so the
    unquote is usually a no-op — but a Call-ID is a free-form token, and half-decoding one would name a
    call nobody has.
    """
    _, _, query = target.partition("?")
    parameters: dict[str, str] = {}
    for pair in query.split("&"):
        name, _, value = pair.partition("=")
        if name:
            parameters[name] = urllib.parse.unquote(value)
    return parameters


class Pbx:
    """siphon-pbx's session API, as this runtime speaks it.

    The token goes in a header and never in a URL, which is the rule the endpoint enforces: the session
    token in the address names one call and grants nothing, and the credential is what says who is asking.
    """

    def __init__(self, base_url: str, token: str, timeout: float = 10.0) -> None:
        self._base_url = base_url.rstrip("/")
        self._token = token
        self._timeout = timeout

    def _request(self, path: str, body: dict[str, Any] | None) -> tuple[int, Any]:
        data = json.dumps(body).encode("utf-8") if body is not None else None
        request = urllib.request.Request(
            self._base_url + path,
            data=data,
            method="POST" if data is not None else "GET",
            headers={
                "authorization": f"Bearer {self._token}",
                **({"content-type": "application/json"} if data is not None else {}),
            },
        )
        try:
            with urllib.request.urlopen(request, timeout=self._timeout) as answer:
                raw = answer.read()
                return answer.status, (json.loads(raw) if raw else None)
        except urllib.error.HTTPError as error:
            return error.code, None
        except OSError as error:
            # The address, never the token: this string reaches a log.
            logger.error("the PBX could not be reached at %s: %s", self._base_url, error)
            return 0, None

    async def brief(self, token: str) -> Any:
        """One call's brief. Off the event loop, because `urllib` blocks and a blocked loop is a call
        whose audio stops arriving."""
        return await asyncio.to_thread(self._request, f"/voice/sessions/{token}", None)

    async def report(self, token: str, report: dict[str, Any]) -> int:
        status, _ = await asyncio.to_thread(
            self._request, f"/voice/sessions/{token}/report", report
        )
        return status

    async def transcription_brief(self, token: str) -> Any:
        """One transcribed call's brief, on the transcription route.

        A different route from a bot's and not a different client: the credential, the timeout and the rule
        that the token never travels as the credential are all the same, and two clients would be two
        places for that rule to drift.
        """
        return await asyncio.to_thread(self._request, f"/transcription/sessions/{token}", None)

    def post_transcript_blocking(self, token: str, transcript: dict[str, Any]) -> int:
        """A call's transcript, posted, retrying while the PBX says the call's own record is not written.

        **The race is the PBX's contract and this is its other half.** The engine closes the tee when a
        call's media is torn down, which is the same moment siphon-pbx writes the call's record — and a
        transcript is stored against that record. A transcriber that finished recognising promptly arrives
        first and is answered `409` with `Retry-After`, so losing a whole call's transcript to a few
        milliseconds is a retry rather than a loss.

        Blocking, and called from a worker thread: nothing is waiting on it.
        """
        path = f"/transcription/sessions/{token}/transcript"
        status = 0
        for attempt in range(TRANSCRIPT_POST_ATTEMPTS):
            status, _ = self._request(path, transcript)
            if status != 409:
                return status
            if attempt + 1 < TRANSCRIPT_POST_ATTEMPTS:
                time.sleep(TRANSCRIPT_RETRY_SECONDS)
        if status == 409:
            # **Not an error, and knowing why matters.** `409` means the call's own record is not written,
            # which means the call is still up — and a stretch that ended while the call carried on is the
            # mono one the bridge detached. Another stretch is therefore coming, its post carries these
            # segments too (they accumulate on the session), and it will land after the record exists. The
            # one case with no later stretch — a caller who hung up during the greeting — ends the call
            # within a second of this socket closing, so the retries above succeed.
            logger.info(
                "the call is still up after %s attempts, so these segments go with the next stretch's "
                "transcript rather than on their own",
                TRANSCRIPT_POST_ATTEMPTS,
            )
            return status
        logger.error(
            "the PBX would not take this call's transcript after %s attempts (status %s)",
            TRANSCRIPT_POST_ATTEMPTS,
            status,
        )
        return status

    def provider_request(
        self,
        url: str,
        body: bytes,
        headers: dict[str, str],
    ) -> tuple[int, Any]:
        """One blocking request to a provider, for the transcription half.

        **Not `_request`, and the difference is the credential.** That one presents *this runtime's* token
        to the PBX; this one presents whatever the brief said, to an address the brief named, and must
        never carry the runtime's token off the machine. Two functions, so neither can grow the other's
        header.
        """
        request = urllib.request.Request(url, data=body, method="POST", headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=PROVIDER_TIMEOUT_SECONDS) as answer:
                raw = answer.read()
                return answer.status, (json.loads(raw) if raw else None)
        except urllib.error.HTTPError as error:
            # The address, never a credential: this string reaches a log.
            logger.error("%s answered %s", url, error.code)
            return error.code, None
        except OSError as error:
            logger.error("a provider could not be reached at %s: %s", url, error)
            return 0, None
        except ValueError as error:
            logger.error("%s answered something that is not JSON: %s", url, error)
            return 0, None


def _build_serializer(sample_rate: int) -> Any:
    """The wire serializer. The engine's own detector drives the turn, so there is no detector here."""
    from pipecat_siphon import SiphonFrameSerializer

    return SiphonFrameSerializer(
        params=SiphonFrameSerializer.InputParams(
            speech_frames="vad",
            stereo_input="caller",
            wire_sample_rate=sample_rate,
        ),
    )


def _build_transport(websocket: Any, serializer: Any, sample_rate: int) -> Any:
    """The transport for one accepted call. One per connection: the socket is the call."""
    from pipecat.transports.websocket.fastapi import (
        FastAPIWebsocketParams,
        FastAPIWebsocketTransport,
    )

    return FastAPIWebsocketTransport(
        websocket=websocket,
        params=FastAPIWebsocketParams(
            audio_in_enabled=True,
            audio_out_enabled=True,
            audio_in_sample_rate=sample_rate,
            audio_out_sample_rate=sample_rate,
            audio_out_10ms_chunks=WIRE_PTIME_MS // 10,
            serializer=serializer,
        ),
    )


OPENAI_VERSION_PATH = "/v1"
"""What the `v1`-shaped SDK wants on the end of a base URL, and the PBX does not store.

The PBX stores a provider's address without any path of its own and appends the whole route per capability
(`ProviderKind::path_for` gives `/v1/chat/completions`, `/v1/audio/speech`, `/v1/audio/transcriptions`).
The SDK for that shape takes a base URL and appends only the leaf — `/chat/completions` — so it wants the
version on the base. Without this the request goes to `<host>/chat/completions` and every one of them is a
404, which reaches a caller as a bot that answers and says nothing. Cost a live e2e run to find.
"""


def openai_base_url(base_url: str | None) -> str | None:
    """A stored base URL as the `v1`-shaped SDK wants it. See [`OPENAI_VERSION_PATH`]."""
    if not base_url:
        return None
    trimmed = base_url.rstrip("/")
    # An address an administrator already ended in the version path is left alone rather than doubled. The
    # PBX's own convention is to store it without, and its prompt generation assumes that, so this is for a
    # row typed by hand rather than a shape the console produces.
    if trimmed.endswith(OPENAI_VERSION_PATH):
        return trimmed
    return trimmed + OPENAI_VERSION_PATH


def websocket_url(base_url: str, path: str) -> str:
    """The streaming address a provider's own client wants, from the HTTPS base URL the PBX stores.

    Two of these providers stream over WebSocket and take a `ws`/`wss` address rather than the `https` one
    an administrator configured, so the two spellings have to be reconciled somewhere. Here, once, rather
    than asking an administrator to type a second URL for the same account.

    Any path prefix on the stored URL is kept, so a gateway at `https://gateway.example.com/voices` becomes
    `wss://gateway.example.com/voices` plus the provider's own path. That is the natural reading of a base
    URL and the only one that lets a self-hosted gateway work at all.
    """
    scheme, separator, rest = base_url.partition("://")
    if not separator:
        raise BriefRefused(f"{base_url!r} is not an address")
    streaming = {"https": "wss", "http": "ws"}.get(scheme)
    if streaming is None:
        raise BriefRefused(f"{scheme!r} is not an address this runtime can reach a provider at")
    return f"{streaming}://{rest.rstrip('/')}{path}"


def build_language_model(spec: RoleSpec, system_prompt: str) -> Any:
    """The model that decides what to say.

    Two dialects, because there are two shapes of request and each rejects the other's. Anything the
    organisation self-hosts is `openai-compatible` with a base URL of its own, which is the whole reason a
    provider is reached by base URL rather than by name.
    """
    if spec.dialect == "anthropic":
        from anthropic import AsyncAnthropic
        from pipecat.services.anthropic.llm import AnthropicLLMService

        return AnthropicLLMService(
            api_key=spec.api_key or "",
            # A client of our own, because this service takes no base URL of its own: it builds one from
            # the key unless it is handed a client, and its docstring names a custom client as the way to
            # do exactly this. The whole point of storing a base URL is that a gateway speaking the same
            # shape is configured as this dialect with an address of its own.
            client=AsyncAnthropic(api_key=spec.api_key or "", base_url=spec.base_url),
            settings=AnthropicLLMService.Settings(
                model=spec.model,
                system_instruction=system_prompt,
                max_tokens=MAXIMUM_RESPONSE_TOKENS,
                # The system prompt is resent every turn of the call, so caching it is free.
                enable_prompt_caching=True,
            ),
        )
    if spec.dialect == "openai-compatible":
        from pipecat.services.openai.llm import OpenAILLMService

        return OpenAILLMService(
            # A self-hosted server usually wants no key, and the client refuses to start without one.
            api_key=spec.api_key or "not-required-by-this-endpoint",
            base_url=openai_base_url(spec.base_url),
            settings=OpenAILLMService.Settings(
                model=spec.model,
                system_instruction=system_prompt,
                max_completion_tokens=MAXIMUM_RESPONSE_TOKENS,
            ),
        )
    raise BriefRefused(f"{spec.dialect} does not serve a language model")


def build_speech_to_text(spec: RoleSpec) -> Any:
    """What hears the caller, at the pipeline's rate."""
    if spec.is_local:
        from pipecat.services.whisper.stt import WhisperSTTService

        settings: dict[str, Any] = {"model": spec.model}
        if spec.language:
            settings["language"] = _language(spec.language)
        return WhisperSTTService(
            settings=WhisperSTTService.Settings(**settings),
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    if spec.dialect == "deepgram":
        from pipecat.services.deepgram.stt import DeepgramSTTService

        return DeepgramSTTService(
            api_key=spec.api_key or "",
            base_url=websocket_url(spec.base_url or "", ""),
            # A raw string here, not the enum: this provider's own codes include one that is not a
            # language and so has no member in pipecat's enumeration.
            settings=DeepgramSTTService.Settings(model=spec.model, language=spec.language),
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    if spec.dialect == "openai-compatible":
        from pipecat.services.openai.stt import OpenAISTTService

        settings = {"model": spec.model}
        if spec.language:
            settings["language"] = _language(spec.language)
        return OpenAISTTService(
            api_key=spec.api_key or "not-required-by-this-endpoint",
            base_url=openai_base_url(spec.base_url),
            settings=OpenAISTTService.Settings(**settings),
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    raise BriefRefused(f"{spec.dialect} does not recognise speech")


def _language(tag: str) -> Any:
    """A language as pipecat names it, or a refusal naming the tag rather than a `ValueError` several
    layers down in a service constructor."""
    from pipecat.transcriptions.language import Language

    try:
        return Language(tag)
    except ValueError as error:
        raise BriefRefused(f"{tag!r} is not a language this runtime knows") from error


def build_text_to_speech(spec: RoleSpec) -> Any:
    """What says it."""
    if spec.is_local:
        from pipecat.services.kokoro.tts import KokoroTTSService

        # The identifier *is* the voice: this model has one model and many voices, so there is nothing
        # else a local voice's name could mean.
        return KokoroTTSService(
            settings=KokoroTTSService.Settings(voice=spec.model),
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    if spec.dialect == "cartesia":
        from pipecat.services.cartesia.tts import CartesiaTTSService

        if not spec.voice:
            raise BriefRefused("a cartesia voice names a voice identifier beside its model")
        return CartesiaTTSService(
            api_key=spec.api_key or "",
            # `url`, and the whole address rather than a base: this service streams over WebSocket.
            url=websocket_url(spec.base_url or "", "/tts/websocket"),
            settings=CartesiaTTSService.Settings(voice=spec.voice, model=spec.model),
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    if spec.dialect == "deepgram":
        from pipecat.services.deepgram.tts import DeepgramTTSService

        # This provider's models *are* its voices, so the model identifier is what it is asked for and a
        # voice identifier beside it would have nowhere to go — which is why the PBX does not offer one
        # for this kind (`needs_a_voice_identifier`).
        return DeepgramTTSService(
            api_key=spec.api_key or "",
            base_url=websocket_url(spec.base_url or "", ""),
            settings=DeepgramTTSService.Settings(voice=spec.model),
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    if spec.dialect == "openai-compatible":
        from pipecat.services.openai.tts import OpenAITTSService

        if not spec.voice:
            raise BriefRefused(
                "an openai-compatible voice names a voice identifier beside its model"
            )
        # **A second known limitation of this dialect, and it is pipecat's rather than the endpoint's.**
        # This service checks the voice identifier against the hosted vendor's own list and pushes a fatal
        # error frame for anything else, so a self-hosted endpoint serving a voice of its own cannot be
        # reached through it at all. Such a call takes the flow's unavailable port with the reason in the
        # runtime's log, which is loud but is not the same as working. Cartesia and Deepgram take whatever
        # identifier the account has, so they are the ones to point a custom voice at today.
        return OpenAITTSService(
            api_key=spec.api_key or "not-required-by-this-endpoint",
            base_url=openai_base_url(spec.base_url),
            settings=OpenAITTSService.Settings(voice=spec.voice, model=spec.model),
            # **A known limitation, stated where it bites.** The pipeline's rate is what a self-hosted
            # endpoint honours and what this asks for. The hosted vendor's `pcm` format is fixed at 24 kHz
            # whatever is asked, and pipecat labels the frames with the rate it asked for rather than the
            # rate it got — so against *that* endpoint the voice plays a third slow and a fifth low.
            # Nothing in a provider row says which kind of endpoint it is, so this cannot be decided here:
            # it needs a rate on the voice, and until then Cartesia, Deepgram and a self-hosted
            # openai-compatible endpoint are the three that are right.
            sample_rate=PIPELINE_SAMPLE_RATE,
        )
    raise BriefRefused(f"{spec.dialect} does not speak")


def _tools(plan: Plan, report: Any) -> Any:
    """The tools the model reports through.

    A tool rather than a parsed sentence, and an enumeration rather than free text: this is the seam where
    a conversation becomes a decision, and a model that has to pick from a list is a model that cannot
    invent a port. The PBX checks the word again anyway.
    """
    from pipecat.adapters.schemas.function_schema import FunctionSchema
    from pipecat.adapters.schemas.tools_schema import ToolsSchema

    async def choose(params: Any) -> None:
        option = str(params.arguments.get("option", ""))
        await report({"outcome": "chose", "option": option})
        await params.result_callback({"reported": True})

    async def finish(params: Any) -> None:
        await report({"outcome": "finished"})
        await params.result_callback({"reported": True})

    schemas = []
    if plan.is_a_menu:
        schemas.append(
            FunctionSchema(
                name=CHOOSE_TOOL,
                description=(
                    "Report which one of the caller's options this call is about. Call it as soon as you "
                    "know, and say nothing before it."
                ),
                properties={
                    "option": {
                        "type": "string",
                        "enum": plan.option_words(),
                        "description": "The option the caller asked for, exactly as given.",
                    }
                },
                required=["option"],
                handler=choose,
            )
        )
    schemas.append(
        FunctionSchema(
            name=FINISH_TOOL,
            description="Report that the conversation is over and there is nothing to choose.",
            properties={},
            required=[],
            handler=finish,
        )
    )
    return ToolsSchema(standard_tools=schemas)


def build_worker(websocket: Any, plan: Plan, report: Any) -> Any:
    """Assemble one call: transport, recogniser, model, voice and the turn machinery.

    Everything is per call. The services each open their own connection to whatever the brief named, which
    is the honest cost of concurrency: N calls are N recogniser sockets, not one pool.
    """
    from pipecat.frames.frames import EndWorkerFrame, LLMRunFrame
    from pipecat.pipeline.pipeline import Pipeline
    from pipecat.pipeline.worker import PipelineParams, PipelineWorker
    from pipecat.processors.aggregators.llm_context import LLMContext
    from pipecat.processors.aggregators.llm_response_universal import (
        LLMContextAggregatorPair,
        LLMUserAggregatorParams,
    )
    from pipecat.turns.user_start import VADUserTurnStartStrategy
    from pipecat.turns.user_stop import SpeechTimeoutUserTurnStopStrategy
    from pipecat.turns.user_turn_strategies import UserTurnStrategies

    serializer = _build_serializer(PIPELINE_SAMPLE_RATE)
    transport = _build_transport(websocket, serializer, PIPELINE_SAMPLE_RATE)
    speech_to_text = build_speech_to_text(plan.roles["speech_to_text"])
    language_model = build_language_model(plan.roles["language_model"], plan.system_prompt())
    text_to_speech = build_text_to_speech(plan.roles["text_to_speech"])

    context = LLMContext()
    context.set_tools(_tools(plan, report))
    aggregators = LLMContextAggregatorPair(
        context,
        user_params=LLMUserAggregatorParams(
            # The aggregator is the only thing deciding the caller's turn. A second decider in front of it
            # reads the same frames and the pair stalls: pipecat's own five-second fallback then ends every
            # turn, which on a phone call is a bot that answers late every time.
            user_turn_strategies=UserTurnStrategies(
                start=[VADUserTurnStartStrategy()],
                stop=[
                    SpeechTimeoutUserTurnStopStrategy(
                        user_speech_timeout=TURN_END_SILENCE_SECONDS
                    )
                ],
            )
        ),
    )

    worker = PipelineWorker(
        Pipeline(
            [
                transport.input(),
                speech_to_text,
                aggregators.user(),
                language_model,
                text_to_speech,
                transport.output(),
                aggregators.assistant(),
            ]
        ),
        params=PipelineParams(
            audio_in_sample_rate=PIPELINE_SAMPLE_RATE,
            audio_out_sample_rate=PIPELINE_SAMPLE_RATE,
        ),
        # A caller who says nothing for a long time is a caller, not a fault, and the flow's own deadline
        # ends the block anyway.
        idle_timeout_secs=None,
    )

    @worker.event_handler("on_pipeline_error")
    async def on_pipeline_error(_worker: object, frame: Any) -> None:
        """Report and end, rather than leave the caller on a silent line.

        A provider that refuses a request pushes an error frame that is not marked permanent, so the
        pipeline carries on with a bot that cannot speak: the caller hears nothing, the line stays up and
        the only trace is a log line several layers down. Reporting `failed` takes the flow's unavailable
        port, which is a decision somebody drew.
        """
        logger.error("the pipeline failed on call %s: %s", plan.call_id, frame)
        await report(
            {
                "outcome": "failed",
                "reason": "the voice runtime could not hold the conversation",
            }
        )
        await worker.queue_frame(EndWorkerFrame())

    @transport.event_handler("on_client_connected")
    async def on_client_connected(_transport: object, _client: object) -> None:
        logger.info("the engine is streaming call %s; greeting the caller", plan.call_id)
        context.set_messages([{"role": "user", "content": KICKOFF}])
        await worker.queue_frame(LLMRunFrame())

    @transport.event_handler("on_client_disconnected")
    async def on_client_disconnected(_transport: object, _client: object) -> None:
        logger.info("the engine closed call %s", plan.call_id)

    return worker


async def serve_call(websocket: Any, pbx: Pbx) -> None:
    """Answer one call: read its brief, build its pipeline, hold the conversation, report."""
    from pipecat.workers.runner import WorkerRunner

    await websocket.accept()
    parameters = session_parameters(str(websocket.url))
    session = parameters.get("session", "")
    if not session:
        logger.error("the engine dialled this runtime with no session in the address; closing")
        await websocket.close()
        return

    async def report(body: dict[str, Any]) -> None:
        status = await pbx.report(session, body)
        if status != 204:
            logger.error(
                "the PBX would not take a %s report for this call (status %s)",
                body.get("outcome"),
                status,
            )

    status, brief = await pbx.brief(session)
    if status != 200:
        # Nothing to report to: a session the PBX will not describe is one it will not take a report about
        # either. The flow's own deadline ends the block.
        logger.error("the PBX would not serve this call's brief (status %s)", status)
        await websocket.close()
        return
    try:
        planned = plan(brief)
    except BriefRefused as refusal:
        logger.error("this call cannot be served: %s", refusal)
        await report({"outcome": "failed", "reason": str(refusal)})
        await websocket.close()
        return

    logger.info(
        "serving call %s: %s",
        planned.call_id,
        " ".join(planned.roles[role].describe() for role in ROLES),
    )
    try:
        worker = build_worker(websocket, planned, report)
    except BriefRefused as refusal:
        logger.error("this call's pipeline cannot be built: %s", refusal)
        await report({"outcome": "failed", "reason": str(refusal)})
        await websocket.close()
        return
    runner = WorkerRunner()
    await runner.add_workers(worker)
    await runner.run()


def build_app(pbx: Pbx) -> Any:
    """The HTTP surface: one WebSocket route the engine dials, once per call, plus a health check.

    **Starlette's routing rather than FastAPI's decorators, and that is not a style choice.** FastAPI
    resolves a handler's annotations to decide what each parameter is, and this module has
    `from __future__ import annotations` — so every annotation is a string — and imports `WebSocket`
    lazily, inside this function, so the name is not in the module's globals. FastAPI therefore cannot
    resolve `websocket: WebSocket`, falls back to treating it as a **query parameter**, finds no
    `?websocket=` and closes the connection with a validation error *before the handler runs*. On the wire
    that is `403 Forbidden` to the media engine's upgrade, with nothing logged anywhere and every call to
    every hosted bot silently unanswered. Cost a live e2e run to find.
    `WebSocketRoute` calls the endpoint with the session and resolves nothing, so neither half of that trap
    can come back — and the lazy import is what keeps the planning half of this file testable with no
    pipecat installed.
    """
    from starlette.applications import Starlette
    from starlette.responses import JSONResponse
    from starlette.routing import Route, WebSocketRoute
    from starlette.websockets import WebSocketDisconnect

    # The calls mid-transcription, held across sockets because a conversation arrives as more than one.
    # One store for the process, as the PBX has one session table for the instance.
    transcriptions = transcription.Sessions()

    async def healthz(_request: Any) -> Any:
        return JSONResponse(
            {
                "status": "ok",
                "local_models": _local_models_available(),
                "transcribing": transcriptions.count(),
            }
        )

    async def media(websocket: Any) -> None:
        # Any path: the deployment chooses one and the call is identified by the session in the query. What
        # the socket is *for* is in the query too, because one runtime serves both jobs and their briefs
        # live on different routes — an address with no job is a bot's, which is what every address this
        # runtime was dialled at before transcription existed.
        try:
            if transcription.job_of(str(websocket.url)) == "transcription":
                await transcription.serve_transcription(websocket, pbx, transcriptions)
            else:
                await serve_call(websocket, pbx)
        except WebSocketDisconnect:
            logger.info("the engine closed the media socket")
        except Exception:
            # One call's failure must not take the listener with it.
            logger.exception("a call failed")

    return Starlette(
        routes=[
            Route("/healthz", healthz, methods=["GET"]),
            WebSocketRoute("/{path:path}", media),
        ]
    )


def read_token(path: str) -> str:
    """The runtime's own token, from the secrets volume. Never from an environment variable: a variable is
    in the process listing of anything that can read `/proc`, and this token opens a brief carrying an
    organisation's provider keys."""
    with open(path, encoding="ascii") as file:
        token = file.read().strip()
    if not token:
        raise SystemExit(f"{path} holds no token")
    return token


def parse_arguments(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description="The PBX's own voice bot runtime.")
    parser.add_argument("--host", default=os.environ.get("VOICE_RUNTIME_HOST", "127.0.0.1"))
    parser.add_argument(
        "--port", type=int, default=int(os.environ.get("VOICE_RUNTIME_PORT", "") or 9101)
    )
    parser.add_argument(
        "--pbx",
        default=os.environ.get("VOICE_RUNTIME_PBX_URL", "http://127.0.0.1:8080"),
        help="siphon-pbx's base URL, where a call's brief is read and its report is sent",
    )
    parser.add_argument(
        "--token-file",
        default=os.environ.get("VOICE_RUNTIME_TOKEN_FILE", "/secrets/voice_runtime_token"),
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    logging.basicConfig(
        level=os.environ.get("VOICE_RUNTIME_LOG_LEVEL", "INFO").upper(),
        format="%(asctime)s %(levelname)s %(name)s %(message)s",
        stream=sys.stdout,
    )
    arguments = parse_arguments(argv)
    pbx = Pbx(arguments.pbx, read_token(arguments.token_file))
    logger.info(
        "the voice runtime is listening on ws://%s:%s/ (pbx %s, local models %s)",
        arguments.host,
        arguments.port,
        arguments.pbx,
        "available" if _local_models_available() else "not in this image",
    )
    import uvicorn

    uvicorn.run(
        build_app(pbx),
        host=arguments.host,
        port=arguments.port,
        log_level=os.environ.get("VOICE_RUNTIME_LOG_LEVEL", "info").lower(),
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
