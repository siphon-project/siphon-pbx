"""Transcribing a call inside this deployment, as the other half of what the runtime is for.

The media engine copies a call's audio to a WebSocket; this is what answers there when the organisation's
transcriber is one the deployment runs rather than one somebody else does. It is the same process, the same
token and the same per-call brief as a voice bot, because it is the same arrangement pointed at a different
job:

    caller -> siphon-sip -> siphon-rtp --(tee, one socket per stretch of audio)--> this
                                                                                    |
                   GET  /transcription/sessions/<token> (loopback) <-----------------+
                   POST /transcription/sessions/<token>/transcript ----------------->

**Why the job is in the address.** One runtime serves bots and transcriptions, their briefs live on
different routes and carry different things, so the address the engine dials says which
(`?job=transcription`, from `VoiceRuntime::for_transcription`). An address with no `job` is a bot's, which
is what every address this runtime has ever been dialled at was.

**Why this buffers and recognises at the end.** A transcript is of a *whole* call — that is the only moment
there is one — and the engine's tee is a copy of the audio rather than a thing the call waits on. So each
stretch of audio is buffered, recognised when its socket closes, and posted; the PBX replaces a call's
transcript rather than adding to it, so a later post carrying everything so far is the whole transcript
each time. [`MAX_AUDIO_BYTES`] bounds the buffer and sets `truncated` on the transcript when it bites,
because a transcript that is a prefix of a call must not read as the whole of it.

**Why one call is several sockets.** The engine takes the tee down when a bridge re-offers the call, and
siphon-pbx re-issues it, so a conversation arrives as a mono stretch (the caller alone, during a greeting)
and then a stereo one (both parties). Both name the same session. Their offsets are kept, so a segment's
clock is the call's and not the socket's — without that, the callee's first words would read as having been
said during the greeting.

**What is deliberately not here.** No routing, no call control, no decision about the call at all. A
transcript is a record *of* a call, and nothing in it can change where the call goes. That is why a failure
here is loud and otherwise harmless: the call carries on exactly as it would with no transcriber
configured.

Standard library only above the recogniser calls, so the planning and assembly halves can be tested
without pipecat, a provider or a call; see `deploy/e2e/test_voice_transcription.py`.
"""

from __future__ import annotations

import json
import logging
import struct
import threading
import time
import urllib.parse
from dataclasses import dataclass, field
from typing import Any

logger = logging.getLogger("voice-runtime.transcription")

SPEAKERS = ("caller", "callee")
"""Channel 0 is the party that placed the call and channel 1 is the party that answered, which is what the
engine's stereo tee documents and what `siphon_pbx_core::ai::transcript::Speaker` reads. Structural, so a
speaker cannot be a guess."""

MAX_AUDIO_BYTES = 64 * 1024 * 1024
"""How much audio one stretch may buffer per speaker before the rest is dropped.

About two hours of 8 kHz narrowband, which is past any call this is for, and it is a bound rather than a
target: without one a call nobody hung up would grow this process until it was killed, taking every other
call's transcript with it. When it bites the transcript says `truncated`, which is the field that exists so
a prefix of a call does not read as the whole of it."""

MAX_SESSIONS = 256
"""How many calls may be mid-transcription at once. A ceiling rather than a capacity plan: the number
exists so a leak is a refusal naming it rather than a process that slows down and then dies."""

SESSION_LIFETIME_SECONDS = 4 * 60 * 60
"""How long a session's audio is kept before it is swept, matching `transcribers::SESSION_LIFETIME`. A
socket the engine never closed would otherwise hold its buffer for the life of the process."""

OPENAI_DIALECT = "openai-compatible"
DEEPGRAM_DIALECT = "deepgram"
DIALECT_LOCAL = "local"

RECOGNISING_DIALECTS = (OPENAI_DIALECT, DEEPGRAM_DIALECT, DIALECT_LOCAL)
"""The dialects this runtime can recognise a call through.

**Every kind the PBX can hold a recogniser on, which is the point.**
`siphon_pbx_core::ai::providers::ProviderKind::capabilities` gives `speech-to-text` to exactly
`openai-compatible` and `deepgram` — Cartesia speaks and does not listen, Anthropic does neither — so a
recogniser an administrator can configure is always one of these. Nothing is narrowed and nothing is
refused at configure time on this account; the refusal in `plan` is defensive, for a brief naming something
nobody wrote down."""

SUMMARY_PROMPT = (
    "Summarise this telephone call in at most five sentences. Write plainly, say what the call was "
    "about and what was agreed or asked for, and add nothing that was not said."
)
"""What the summariser is told. Short on purpose: a summary of a call is a record, not an interpretation,
and a prompt that invited more would invite invention."""

MAX_SUMMARY_TOKENS = 400


class TranscriptionRefused(Exception):
    """The brief cannot be served, with a reason fit for a log line.

    Raised rather than logged-and-continued, for the reason `BriefRefused` is: a runtime that recognised a
    call through whatever the brief did supply would post a transcript nobody configured.
    """


@dataclass
class Recogniser:
    """What hears the call, as planned from the brief."""

    dialect: str
    model: str
    base_url: str | None = None
    language: str | None = None
    api_key: str | None = None

    @property
    def is_local(self) -> bool:
        return self.dialect == DIALECT_LOCAL

    def describe(self) -> str:
        """This recogniser in a log line: what it is, where it goes, and whether a key came with it."""
        where = self.base_url or "this process"
        return (
            f"recogniser={self.dialect} model={self.model} at={where} "
            f"language={self.language or '-'} key={'present' if self.api_key else 'absent'}"
        )


@dataclass
class Summariser:
    """What writes the summary, where the organisation named one and a flow asked for it."""

    dialect: str
    model: str
    base_url: str | None = None
    api_key: str | None = None


@dataclass
class Plan:
    """Everything one call's transcription needs, planned from its brief."""

    call_id: str
    summarise: bool
    recogniser: Recogniser
    summariser: Summariser | None = None

    def describe(self) -> str:
        summary = "no"
        if self.summarise:
            summary = self.summariser.model if self.summariser else "asked for, nothing named"
        return f"call={self.call_id} {self.recogniser.describe()} summary={summary}"


def _role(given: object, what: str) -> dict[str, Any]:
    if not isinstance(given, dict):
        raise TranscriptionRefused(f"the brief's {what} is not an object")
    return given


def plan(brief: object) -> Plan:
    """Turn a brief into a plan, or say why it cannot be served.

    Pure, and standard library only, which is what lets the harness assert on the mapping without a
    provider or a call.
    """
    if not isinstance(brief, dict):
        raise TranscriptionRefused("the brief is not an object")
    runtime = brief.get("runtime")
    if runtime is None:
        # The brief of a transcriber somebody else runs. It cannot reach here — the PBX serves this field
        # only to a request authenticated as this runtime — so if it does, something is pointed at the wrong
        # transcriber and guessing a recogniser would be the wrong answer.
        raise TranscriptionRefused(
            "the brief carries no runtime configuration, so this call's transcriber is not one this PBX "
            "runs"
        )
    runtime = _role(runtime, "runtime configuration")
    given = _role(runtime.get("speech_to_text"), "recogniser")
    dialect = given.get("dialect")
    model = given.get("model")
    if not isinstance(dialect, str) or not dialect:
        raise TranscriptionRefused("the brief's recogniser names no dialect")
    if not isinstance(model, str) or not model:
        raise TranscriptionRefused("the brief's recogniser names no model")
    if dialect not in RECOGNISING_DIALECTS:
        raise TranscriptionRefused(
            f"this runtime cannot recognise a call through a {dialect} provider: point the transcriber at "
            f"an {OPENAI_DIALECT} recogniser, or at a model the runtime loads itself"
        )
    recogniser = Recogniser(
        dialect=dialect,
        model=model,
        base_url=given.get("base_url"),
        language=given.get("language"),
        api_key=given.get("api_key"),
    )
    if not recogniser.is_local and not recogniser.base_url:
        raise TranscriptionRefused(
            f"the brief's recogniser is a {dialect} provider and names no address"
        )
    summariser = None
    if isinstance(runtime.get("language_model"), dict):
        model_role = runtime["language_model"]
        summariser_dialect = model_role.get("dialect")
        summariser_model = model_role.get("model")
        if not isinstance(summariser_dialect, str) or not isinstance(summariser_model, str):
            raise TranscriptionRefused("the brief's summariser names no dialect or no model")
        summariser = Summariser(
            dialect=summariser_dialect,
            model=summariser_model,
            base_url=model_role.get("base_url"),
            api_key=model_role.get("api_key"),
        )
    call_id = brief.get("call_id")
    return Plan(
        call_id=call_id if isinstance(call_id, str) else "",
        summarise=bool(brief.get("summarise")),
        recogniser=recogniser,
        summariser=summariser,
    )


def parameters_of(target: str) -> dict[str, str]:
    """The query parameters of the address the engine dialled.

    **The same hand-rolled read `runtime.session_parameters` does, and not `urllib.parse.parse_qs`.** The
    engine substitutes the SIP Call-ID into `{call_id}` verbatim rather than escaping it, so the query is
    not reliably a well-formed one: `parse_qs` drops blank values, reads `+` as a space and would turn a
    token containing one into a different token. Both halves of this runtime therefore read an address the
    same way, which is one fewer thing for the bot path and this to disagree about.
    """
    _, _, query = target.partition("?")
    parameters: dict[str, str] = {}
    for pair in query.split("&"):
        name, _, value = pair.partition("=")
        if name:
            parameters[name] = urllib.parse.unquote(value)
    return parameters


def job_of(target: str) -> str:
    """Which job the address the engine dialled asks for.

    An address with no `job` is a voice bot's, which is what every address this runtime was dialled at
    before transcription existed. Defaulting the other way would have made a PBX that does not send the
    parameter silently try to transcribe every bot call.
    """
    return parameters_of(target).get("job") or "voice"


@dataclass
class Stretch:
    """One socket's worth of audio: which parties it carries, and what they said.

    One per WebSocket the engine opens. A call is one or several of these — the engine takes the tee down
    when a bridge re-offers the call and siphon-pbx re-issues it — so each carries the offset from the start
    of the transcription, which is what keeps a segment's clock the call's rather than the socket's.
    """

    offset_ms: int = 0
    channels: int = 1
    sample_rate: int = 8000
    tracks: list[str] = field(default_factory=list)
    frames: int = 0
    truncated: bool = False
    audio: dict[str, bytearray] = field(default_factory=dict)

    def started(self, envelope: object) -> None:
        """Read the engine's own `start` frame, which is the only thing that says what this carries.

        The shape is the engine's and is read rather than assumed: a tee on an anchored leg is mono and
        carries the caller alone, and one on a bridged call is stereo. Assuming stereo would attribute half
        of a mono stretch to a party that was not on the call yet.
        """
        if not isinstance(envelope, dict):
            raise TranscriptionRefused("the engine's first frame is not an object")
        if envelope.get("type") != "start":
            raise TranscriptionRefused(
                f"the engine's first frame is {envelope.get('type')!r} rather than a start"
            )
        data = envelope.get("data")
        data = data if isinstance(data, dict) else {}
        media = data.get("media")
        media = media if isinstance(media, dict) else {}
        channels = media.get("channels")
        self.channels = channels if isinstance(channels, int) and channels in (1, 2) else 1
        rate = media.get("sampleRate")
        self.sample_rate = rate if isinstance(rate, int) and rate > 0 else 8000
        tracks = data.get("tracks")
        self.tracks = [track for track in tracks if isinstance(track, str)] if isinstance(tracks, list) else []
        for speaker in self.speakers():
            self.audio.setdefault(speaker, bytearray())

    def speakers(self) -> list[str]:
        """Which parties this stretch carries, in channel order.

        A mono stretch is the caller: the engine's `tracks` says `["inbound"]` for it, and an anchored leg
        has nobody else on it. `tracks` is preferred over the channel count where it is given, because it is
        the engine's own word on which party is which.
        """
        if self.channels == 2:
            return list(SPEAKERS)
        if self.tracks == ["outbound"]:
            return [SPEAKERS[1]]
        return [SPEAKERS[0]]

    def take(self, frame: bytes) -> None:
        """De-interleave one audio frame into each party's own buffer.

        Linear 16-bit little-endian, the caller in the even samples and the callee in the odd ones, which is
        what `channels: 2` on the engine's tee means.
        """
        self.frames += 1
        speakers = self.speakers()
        if len(speakers) == 1:
            buffer = self.audio.setdefault(speakers[0], bytearray())
            if len(buffer) + len(frame) > MAX_AUDIO_BYTES:
                self.truncated = True
                return
            buffer.extend(frame)
            return
        # **Dropped rather than split, if it is not whole sample pairs.** Taking `len // 2` and
        # de-interleaving anyway gives one channel a sample the other does not have, and every frame after
        # it is then offset against its partner by half a pair — a transcript of two people slowly sliding
        # out of step. `pipecat_siphon`'s own serializer drops such a frame for the same reason.
        if len(frame) % 4:
            logger.warning(
                "dropping a %s-byte stereo frame: not a whole number of sample pairs", len(frame)
            )
            return
        samples = len(frame) // 2
        if samples == 0:
            return
        values = struct.unpack_from(f"<{samples}h", frame, 0)
        for index, speaker in enumerate(speakers):
            share = values[index::2]
            buffer = self.audio.setdefault(speaker, bytearray())
            if len(buffer) + len(share) * 2 > MAX_AUDIO_BYTES:
                self.truncated = True
                continue
            buffer.extend(struct.pack(f"<{len(share)}h", *share))

    def duration_ms(self, speaker: str) -> int:
        """How much audio arrived for `speaker`, in milliseconds."""
        samples = len(self.audio.get(speaker, b"")) // 2
        return (samples * 1000) // self.sample_rate if self.sample_rate else 0

    def peak(self, speaker: str) -> int:
        """The loudest sample of `speaker`'s audio, for a log line that says whether anybody spoke."""
        buffer = self.audio.get(speaker) or b""
        samples = len(buffer) // 2
        if samples == 0:
            return 0
        return max(abs(value) for value in struct.unpack_from(f"<{samples}h", bytes(buffer), 0))


def wav_of(pcm: bytes, sample_rate: int) -> bytes:
    """`pcm` as a mono 16-bit WAV.

    Written out rather than through the `wave` module because that writes to a file object and wants to seek
    back to patch its own lengths; this knows every length up front. It is also the shape every recogniser
    takes, so one de-interleaved party's audio becomes a file without a temporary anywhere.
    """
    channels = 1
    bits = 16
    block = channels * bits // 8
    header = b"RIFF" + struct.pack("<I", 36 + len(pcm)) + b"WAVE"
    header += b"fmt " + struct.pack(
        "<IHHIIHH", 16, 1, channels, sample_rate, sample_rate * block, block, bits
    )
    header += b"data" + struct.pack("<I", len(pcm))
    return header + pcm


def multipart(fields: dict[str, str], filename: str, content: bytes) -> tuple[str, bytes]:
    """One `multipart/form-data` body, as the `v1` transcription route takes it.

    Hand-rolled, because the standard library has no multipart *writer* and the alternative is a dependency
    in an image whose whole point is that its dependencies are pinned. The boundary is a fixed string with
    no bytes a WAV header or a model name can contain.
    """
    boundary = "----siphon-pbx-transcription-boundary"
    parts = bytearray()
    for name, value in fields.items():
        parts += f"--{boundary}\r\n".encode()
        parts += f'Content-Disposition: form-data; name="{name}"\r\n\r\n'.encode()
        parts += value.encode("utf-8") + b"\r\n"
    parts += f"--{boundary}\r\n".encode()
    parts += (
        f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        "Content-Type: audio/wav\r\n\r\n"
    ).encode()
    parts += content + b"\r\n"
    parts += f"--{boundary}--\r\n".encode()
    return f"multipart/form-data; boundary={boundary}", bytes(parts)


def segments_of(
    answer: object,
    speaker: str,
    offset_ms: int,
    duration_ms: int,
) -> tuple[list[dict[str, Any]], str | None]:
    """A recogniser's answer as the PBX's own segments, and the language it reported.

    **The verbose shape is preferred and the plain one is a fallback**, because the timings are what make a
    transcript readable as a conversation rather than as two monologues: `segments` carries a start and an
    end per stretch of speech, and without them the only honest answer is one segment spanning everything
    that party said on this socket.

    Every time is shifted by `offset_ms`, which is where this socket sits in the call.
    """
    if not isinstance(answer, dict):
        return [], None
    language = answer.get("language")
    language = language if isinstance(language, str) and language else None
    found: list[dict[str, Any]] = []
    given = answer.get("segments")
    if isinstance(given, list) and given:
        for segment in given:
            if not isinstance(segment, dict):
                continue
            text = segment.get("text")
            if not isinstance(text, str) or not text.strip():
                continue
            start = segment.get("start")
            end = segment.get("end")
            start_ms = int(float(start) * 1000) if isinstance(start, (int, float)) else 0
            end_ms = int(float(end) * 1000) if isinstance(end, (int, float)) else start_ms
            found.append(
                {
                    "speaker": speaker,
                    "start_ms": offset_ms + max(0, start_ms),
                    "end_ms": offset_ms + max(start_ms, end_ms),
                    "text": text.strip(),
                }
            )
        if found:
            return found, language
    text = answer.get("text")
    if isinstance(text, str) and text.strip():
        return (
            [
                {
                    "speaker": speaker,
                    "start_ms": offset_ms,
                    "end_ms": offset_ms + max(0, duration_ms),
                    "text": text.strip(),
                }
            ],
            language,
        )
    return [], language


def transcript_of(
    segments: list[dict[str, Any]],
    language: str | None,
    truncated: bool,
    summary: str | None,
) -> dict[str, Any]:
    """The document the PBX takes, with both parties in time order.

    Sorted here as well as by the PBX, which sorts it again: this is what makes the *runtime's* own log and
    the summariser's prompt read as a conversation, and the PBX's sort is about not trusting what it is
    posted.
    """
    body: dict[str, Any] = {
        "segments": sorted(segments, key=lambda segment: (segment["start_ms"], segment["speaker"])),
        "truncated": truncated,
    }
    if language:
        body["language"] = language
    if summary:
        body["summary"] = summary
    return body


def as_text(segments: list[dict[str, Any]]) -> str:
    """The transcript as the summariser is given it: one labelled line per segment."""
    labels = {"caller": "Caller", "callee": "Callee"}
    return "\n".join(
        f"{labels.get(segment['speaker'], segment['speaker'])}: {segment['text']}"
        for segment in sorted(segments, key=lambda segment: segment["start_ms"])
    )


@dataclass
class Session:
    """One call being transcribed, across however many sockets the engine opens for it."""

    began: float
    plan: Plan
    segments: list[dict[str, Any]] = field(default_factory=list)
    language: str | None = None
    truncated: bool = False
    stretches: int = 0
    posting: threading.Lock = field(default_factory=threading.Lock)
    """Held across one stretch's recognise-and-post, so two stretches of one call cannot interleave.

    **This is an ordering bug waiting to happen without it, and it is not a hypothetical.** The mono
    stretch ends when the bridge detaches the tee — *mid-call* — so its post is refused `409` until the
    call's own record exists and keeps retrying. The stereo stretch ends when the call does, recognises,
    and posts. Each post carries everything recognised so far and the PBX *replaces* a call's transcript,
    so whichever lands last wins: unserialised, the mono one's retry could land after the stereo one's and
    leave a transcript with the caller in it and no callee. Serialised, the later stretch is also the last
    post, which is the one with both parties in it.
    """


class Sessions:
    """The calls mid-transcription, by the token the engine carried in the address it dialled.

    **State that outlives one socket, which is the one thing this runtime holds.** It has to: a conversation
    arrives as several sockets naming the same call, and the PBX replaces a call's transcript rather than
    appending to it, so each post has to carry everything recognised so far. The honest cost is that a
    restart loses what has not been posted — stated here rather than discovered, and bounded the same way
    the PBX bounds its own sessions.
    """

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._sessions: dict[str, Session] = {}

    def open(self, token: str, planned: Plan, now: float) -> Session:
        with self._lock:
            self._sweep(now)
            session = self._sessions.get(token)
            if session is not None:
                return session
            if len(self._sessions) >= MAX_SESSIONS:
                raise TranscriptionRefused(
                    f"this runtime is already transcribing {MAX_SESSIONS} calls, which is as many as it "
                    f"will hold at once"
                )
            session = Session(began=now, plan=planned)
            self._sessions[token] = session
            return session

    def close(self, token: str) -> None:
        with self._lock:
            self._sessions.pop(token, None)

    def count(self) -> int:
        with self._lock:
            return len(self._sessions)

    def _sweep(self, now: float) -> None:
        stale = [
            token
            for token, session in self._sessions.items()
            if now - session.began > SESSION_LIFETIME_SECONDS
        ]
        for token in stale:
            del self._sessions[token]
        if stale:
            logger.warning(
                "%s transcription session(s) were swept for outliving a call; a socket the engine never "
                "closed is the only way that happens",
                len(stale),
            )


def recognise(
    recogniser: Recogniser,
    pcm: bytes,
    sample_rate: int,
    request: Any,
) -> object:
    """One party's audio, recognised. `request` is the blocking HTTP call, injected so this is testable.

    The audio goes as a WAV rather than as raw samples: it is what both shapes below take, and it is the one
    form that carries the sample rate with it instead of beside it.
    """
    audio = wav_of(pcm, sample_rate)
    if recogniser.is_local:
        return _recognise_locally(recogniser, audio)
    if recogniser.dialect == DEEPGRAM_DIALECT:
        return _recognise_with_deepgram(recogniser, audio, request)
    fields = {"model": recogniser.model, "response_format": "verbose_json"}
    if recogniser.language:
        fields["language"] = recogniser.language
    content_type, body = multipart(fields, "call.wav", audio)
    base = (recogniser.base_url or "").rstrip("/")
    status, answer = request(
        f"{base}/v1/audio/transcriptions",
        body,
        {
            "content-type": content_type,
            **(
                {"authorization": f"Bearer {recogniser.api_key}"}
                if recogniser.api_key
                else {}
            ),
        },
    )
    if status != 200:
        raise TranscriptionRefused(
            f"the recogniser answered {status} rather than transcribing the call"
        )
    return answer


def _recognise_with_deepgram(
    recogniser: Recogniser,
    audio: bytes,
    request: Any,
) -> object:
    """One party's audio, recognised by the other kind of provider the PBX holds a recogniser on.

    **The path and the authorization scheme are this project's own recorded facts, not recalled ones.**
    `ProviderKind::path_for(Deepgram, SpeechToText)` is `/v1/listen` and
    `ai::speech::authorization_scheme(Deepgram)` is `Token` — the latter has a test of its own named
    `the_authorization_scheme_is_the_one_each_provider_publishes`, because they are not all `Bearer` and
    sending the wrong word is a 401 on every call.

    **Mono per party, so nothing here asks for multi-channel.** The stretch is de-interleaved before this
    is called, which means each request carries one speaker and the attribution is structural rather than
    something a provider has to report. That also keeps this request to the two parameters below.

    **The answer's shape is normalised defensively**, into the one [`segments_of`] already reads. A shape
    this does not recognise yields no segment for that party and a line saying so, rather than a transcript
    assembled out of a guess. Not proven against the real service: CI has no account, and what the harness
    proves is the `openai-compatible` path.
    """
    base = (recogniser.base_url or "").rstrip("/")
    query = {"model": recogniser.model, "punctuate": "true"}
    if recogniser.language:
        query["language"] = recogniser.language
    headers = {"content-type": "audio/wav"}
    if recogniser.api_key:
        headers["authorization"] = f"Token {recogniser.api_key}"
    status, answer = request(
        f"{base}/v1/listen?{urllib.parse.urlencode(query)}", audio, headers
    )
    if status != 200:
        raise TranscriptionRefused(
            f"the recogniser answered {status} rather than transcribing the call"
        )
    return deepgram_answer(answer)


def deepgram_answer(answer: object) -> dict[str, Any]:
    """That provider's answer in the shape [`segments_of`] reads, or an empty one.

    Its transcript lives under the first channel's first alternative, with per-word times beside it. The
    words are turned into one segment rather than one per word: a segment is a stretch of speech, and a
    transcript of several hundred one-word lines would be unreadable.
    """
    if not isinstance(answer, dict):
        return {}
    results = answer.get("results")
    channels = results.get("channels") if isinstance(results, dict) else None
    first = channels[0] if isinstance(channels, list) and channels else None
    alternatives = first.get("alternatives") if isinstance(first, dict) else None
    best = alternatives[0] if isinstance(alternatives, list) and alternatives else None
    if not isinstance(best, dict):
        return {}
    text = best.get("transcript")
    if not isinstance(text, str) or not text.strip():
        return {}
    words = best.get("words")
    normalised: dict[str, Any] = {"text": text}
    if isinstance(words, list) and words:
        starts = [
            word["start"]
            for word in words
            if isinstance(word, dict) and isinstance(word.get("start"), (int, float))
        ]
        ends = [
            word["end"]
            for word in words
            if isinstance(word, dict) and isinstance(word.get("end"), (int, float))
        ]
        if starts and ends:
            normalised["segments"] = [
                {"start": min(starts), "end": max(ends), "text": text}
            ]
    return normalised


_LOCAL_MODELS: dict[str, Any] = {}


def _recognise_locally(recogniser: Recogniser, audio: bytes) -> object:
    """A recogniser the runtime loads into its own process, so nothing leaves the host for it.

    **Not proven on a call.** The runtime image is built without the local models by default
    (`SIPHON_PBX_VOICE_LOCAL_MODELS`, and `requirements-local.txt` says the same of itself: shipped and
    configurable, not proven) — CI builds it that way and asserts the refusal — so what *is* proven is that
    a brief asking for one on an image that has none is refused by name. The wording below is the bot
    path's, deliberately, because the harness greps for it.

    The import is the capability check, rather than `runtime._local_models_available()`: that one asks for
    the synthesiser as well, which transcription never needs, and importing it here would be circular.
    """
    import io

    try:
        from faster_whisper import WhisperModel
    except ImportError as missing:
        raise TranscriptionRefused(
            "this voice runtime was built without the models that run in its own process, so it cannot "
            "recognise a call locally: rebuild it with WITH_LOCAL_MODELS=1, or point the transcriber at "
            "one of the organisation's providers"
        ) from missing
    model = _LOCAL_MODELS.get(recogniser.model)
    if model is None:
        model = WhisperModel(recogniser.model)
        _LOCAL_MODELS[recogniser.model] = model
    found, info = model.transcribe(io.BytesIO(audio), language=recogniser.language)
    return {
        "language": getattr(info, "language", None),
        "segments": [
            {"start": segment.start, "end": segment.end, "text": segment.text}
            for segment in found
        ],
    }


def summarise(summariser: Summariser, text: str, request: Any) -> str | None:
    """The transcript, summarised by the model the organisation named. `None` where the model gave nothing.

    One request, no streaming: nobody is waiting on this and a summary is read afterwards.
    """
    base = (summariser.base_url or "").rstrip("/")
    if summariser.dialect == "anthropic":
        url = f"{base}/v1/messages"
        body = json.dumps(
            {
                "model": summariser.model,
                "max_tokens": MAX_SUMMARY_TOKENS,
                "system": SUMMARY_PROMPT,
                "messages": [{"role": "user", "content": text}],
            }
        ).encode("utf-8")
        headers = {"content-type": "application/json", "anthropic-version": "2023-06-01"}
        if summariser.api_key:
            headers["x-api-key"] = summariser.api_key
    else:
        url = f"{base}/v1/chat/completions"
        body = json.dumps(
            {
                "model": summariser.model,
                "max_completion_tokens": MAX_SUMMARY_TOKENS,
                # Said outright rather than left to the endpoint's default: a summary of a finished call is
                # read afterwards, so there is nothing to play while it arrives and nothing to interrupt.
                # A streamed answer here would be a server-sent-event body this would then have to
                # reassemble for no benefit.
                "stream": False,
                "messages": [
                    {"role": "system", "content": SUMMARY_PROMPT},
                    {"role": "user", "content": text},
                ],
            }
        ).encode("utf-8")
        headers = {"content-type": "application/json"}
        if summariser.api_key:
            headers["authorization"] = f"Bearer {summariser.api_key}"
    status, answer = request(url, body, headers)
    if status != 200:
        raise TranscriptionRefused(
            f"the summariser answered {status} rather than summarising the call"
        )
    return summary_of(answer)


def summary_of(answer: object) -> str | None:
    """The text of a summariser's answer, in either shape, or `None` where it said nothing."""
    if not isinstance(answer, dict):
        return None
    choices = answer.get("choices")
    if isinstance(choices, list) and choices:
        first = choices[0]
        if isinstance(first, dict):
            message = first.get("message")
            if isinstance(message, dict) and isinstance(message.get("content"), str):
                text = message["content"].strip()
                return text or None
    content = answer.get("content")
    if isinstance(content, list):
        parts = [
            part["text"]
            for part in content
            if isinstance(part, dict) and isinstance(part.get("text"), str)
        ]
        text = "".join(parts).strip()
        return text or None
    return None


async def serve_transcription(websocket: Any, pbx: Any, sessions: Sessions) -> None:
    """Take one stretch of a call's audio, recognise it, and post the call's transcript so far.

    Every failure is loud and otherwise harmless: a transcript is a record *of* a call, so there is nothing
    here worth a caller's call and nothing that can change where the call goes. The flow was told the
    transcription started when the engine accepted the verb, which is before any of this.
    """
    import asyncio

    await websocket.accept()
    token = parameters_of(str(websocket.url)).get("session", "")
    if not token:
        logger.error("the engine dialled this runtime with no session in the address; closing")
        await websocket.close()
        return

    status, brief = await pbx.transcription_brief(token)
    if status != 200:
        # Nothing to post to: a session the PBX will not describe is one it will not take a transcript for
        # either.
        logger.error("the PBX would not serve this call's transcription brief (status %s)", status)
        await websocket.close()
        return
    try:
        planned = plan(brief)
        session = sessions.open(token, planned, time.monotonic())
    except TranscriptionRefused as refusal:
        logger.error("this call cannot be transcribed: %s", refusal)
        await websocket.close()
        return

    stretch = Stretch(offset_ms=int((time.monotonic() - session.began) * 1000))
    session.stretches += 1
    logger.info(
        "transcribing a stretch of a call: %s stretch=%s offset_ms=%s",
        planned.describe(),
        session.stretches,
        stretch.offset_ms,
    )
    started = False
    try:
        while True:
            message = await websocket.receive()
            kind = message.get("type")
            if kind == "websocket.disconnect":
                break
            text = message.get("text")
            if text is not None:
                if started:
                    # The engine sends one `start` and then audio; anything else is informational.
                    continue
                try:
                    stretch.started(json.loads(text))
                except (ValueError, TranscriptionRefused) as refusal:
                    logger.error("the engine's first frame could not be read: %s", refusal)
                    break
                started = True
                logger.info(
                    "the engine is copying a call's audio here: channels=%s sample_rate=%s tracks=%s",
                    stretch.channels,
                    stretch.sample_rate,
                    stretch.tracks,
                )
                continue
            frame = message.get("bytes")
            if frame:
                if not started:
                    # Audio before the engine said what it carries: mono narrowband is the safe reading and
                    # is what an anchored leg sends, but say so rather than letting it look intended.
                    logger.warning(
                        "audio arrived before the engine said what it carries; reading it as the caller "
                        "alone"
                    )
                    started = True
                stretch.take(frame)
    except Exception:  # noqa: BLE001 - one socket's failure must not take the listener with it
        logger.exception("a stretch of a call's audio could not be read")

    if stretch.truncated:
        logger.warning(
            "a stretch of a call's audio reached the %s-byte ceiling, so its transcript is a prefix of it",
            MAX_AUDIO_BYTES,
        )
        session.truncated = True
    logger.info(
        "that stretch carried %s frame(s); peaks %s",
        stretch.frames,
        {speaker: stretch.peak(speaker) for speaker in stretch.speakers()},
    )

    try:
        await asyncio.to_thread(_recognise_and_post, session, stretch, token, pbx)
    except Exception:  # noqa: BLE001 - as above, and a transcript is never worth the call
        logger.exception("a call's transcript could not be produced")


def _recognise_and_post(session: Session, stretch: Stretch, token: str, pbx: Any) -> None:
    """Recognise what this stretch carried, add it to the call's transcript, and post the whole of it.

    Off the event loop: every call here blocks, and a blocked loop is another call's audio not arriving.
    Posting the whole transcript each time is what makes several sockets one transcript — the PBX replaces a
    call's transcript rather than adding to it, so the last post wins and carries everything.

    Serialised per call by [`Session.posting`], which is what makes "the last post wins" and "the post with
    both parties in it wins" the same sentence.
    """
    with session.posting:
        _recognise_and_post_in_turn(session, stretch, token, pbx)


def _recognise_and_post_in_turn(
    session: Session,
    stretch: Stretch,
    token: str,
    pbx: Any,
) -> None:
    planned = session.plan
    for speaker in stretch.speakers():
        pcm = bytes(stretch.audio.get(speaker) or b"")
        if not pcm:
            continue
        try:
            answer = recognise(planned.recogniser, pcm, stretch.sample_rate, pbx.provider_request)
        except TranscriptionRefused as refusal:
            logger.error("the %s's audio was not recognised: %s", speaker, refusal)
            continue
        found, language = segments_of(
            answer, speaker, stretch.offset_ms, stretch.duration_ms(speaker)
        )
        session.segments.extend(found)
        if language and not session.language:
            session.language = language

    if not session.segments:
        logger.warning(
            "nothing was recognised on call %s, so no transcript is posted: a copy of the audio that "
            "carries only silence is the likeliest reason",
            planned.call_id,
        )
        return

    summary = None
    if planned.summarise:
        if planned.summariser is None:
            # **Said rather than passed over.** The flow asked for a summary and the organisation named
            # nothing to write one, so the transcript goes without it — which is what a transcriber somebody
            # else runs does when it cannot summarise either. Loud, because an operator reading the call
            # would otherwise wonder where the summary went.
            logger.error(
                "call %s asked for a summary and this organisation's transcriber names no language model, "
                "so the transcript is posted without one",
                planned.call_id,
            )
        else:
            try:
                summary = summarise(
                    planned.summariser, as_text(session.segments), pbx.provider_request
                )
            except TranscriptionRefused as refusal:
                logger.error("call %s was not summarised: %s", planned.call_id, refusal)

    body = transcript_of(session.segments, session.language, session.truncated, summary)
    status = pbx.post_transcript_blocking(token, body)
    logger.info(
        "posted the transcript of call %s: %s segment(s), summary %s, status %s",
        planned.call_id,
        len(body["segments"]),
        "yes" if summary else "no",
        status,
    )
