"""An OpenAI-compatible AI provider that needs no account, no key and no network beyond this machine.

A voice bot this PBX runs cannot be proven against a real provider: it would need somebody's key in CI,
and it would bill them per run. It does not have to be. One of the provider kinds the PBX already offers
is *any* OpenAI-compatible base URL — that is what lets an organisation point a role at its own hardware —
so a harness can stand one up and point all three of a bot's jobs at it. What that proves is the whole
vertical slice: the flow reaches the bot, the brief carries the configuration *and the credential*, the
runtime builds a pipeline from it, audio crosses the engine's WebSocket both ways, and the caller hears a
reply the model decided on.

    /v1/chat/completions      the language model. Streams one reply, and — when the request carries the
                              tools the runtime built from the flow's options — a tool call choosing one,
                              which is what makes the routing half deterministic instead of hoping a model
                              picks the right word.
    /v1/audio/transcriptions  the recogniser. Answers with a fixed transcript.
    /v1/audio/speech          the voice. Answers with linear PCM at the requested rate, so the caller is
                              audibly spoken to rather than merely connected.
    /seen                     what this endpoint was asked for, including the credential each request
                              presented. **This is the assertion that "credentials reach the bot" is
                              proven rather than assumed.**

Standard library only, on purpose: nothing in this repo pip-installs anything into the harness, no
container in the stack has Python, and the runtime image is the only place pipecat exists. So this is
`http.server` and a few handlers.

    python3 fake_provider.py --host 127.0.0.1 --port 9109 --expect-key <the key> \
        --transcript "I want to buy something" --choose sales --result /tmp/provider.json

`--choose` is the option the tool call names. `--no-tool-call` makes the model answer in words only, which
is how the harness shows that the PBX routes on a *report* and not on anything the model says out loud.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import struct
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

TONE_HZ = 330.0
"""A steady tone stands in for speech. What matters is that samples arrive and reach the caller; a
synthesiser that said real words would prove nothing this does not."""

TONE_AMPLITUDE = 0.3

SPEECH_MILLISECONDS = 1200
"""How much audio one answer is worth. Long enough that the engine's counters are unambiguous, short
enough that a call does not wait on it."""


def tone(milliseconds: int, sample_rate: int) -> bytes:
    """`milliseconds` of a sine at [`TONE_HZ`], little-endian signed 16-bit mono."""
    count = max(1, sample_rate * milliseconds // 1000)
    step = 2.0 * math.pi * TONE_HZ / sample_rate
    values = [
        int(TONE_AMPLITUDE * 32767 * math.sin(index * step)) for index in range(count)
    ]
    return struct.pack(f"<{count}h", *values)


def _multipart_fields(body: bytes, content_type: str) -> dict[str, object]:
    """What a `multipart/form-data` upload carried: its text fields, and the size and head of its file.

    A reader rather than a parser: it finds each part's name from its `Content-Disposition` and keeps the
    short text ones whole. The file part is recorded as a length and the first four bytes, because what the
    harness asserts is "a whole call's audio arrived, as a WAV" and holding a megabyte of samples in a JSON
    file would make the result unreadable.

    `audio_bytes` is **0 where nothing arrived**, which is the failure this exists to catch: a recogniser
    answering a transcript for a request that carried no audio is exactly what a broken de-interleave, an
    empty buffer or a mis-encoded body looks like from the outside.
    """
    found: dict[str, object] = {"audio_bytes": 0, "audio_head": ""}
    marker = "boundary="
    if marker not in content_type:
        return found
    boundary = content_type.split(marker, 1)[1].strip().strip('"')
    separator = f"--{boundary}".encode()
    for part in body.split(separator):
        head, _, content = part.partition(b"\r\n\r\n")
        if not content:
            continue
        headers = head.decode("latin-1", "replace")
        name = ""
        for piece in headers.split(";"):
            piece = piece.strip()
            if piece.startswith("name="):
                name = piece[5:].strip().strip('"').split("\r")[0].split("\n")[0]
        if not name:
            continue
        content = content[: content.rfind(b"\r\n")] if content.endswith(b"\r\n") else content
        if name == "file":
            found["audio_bytes"] = len(content)
            found["audio_head"] = content[:4].decode("latin-1", "replace")
        elif len(content) <= 200:
            found[name] = content.decode("utf-8", "replace")
    return found


class Provider(ThreadingHTTPServer):
    """The endpoint, with what it has been asked for."""

    daemon_threads = True

    def __init__(self, address: tuple[str, int], arguments: argparse.Namespace) -> None:
        super().__init__(address, Handler)
        self.arguments = arguments
        self.lock = threading.Lock()
        self.seen: list[dict[str, object]] = []

    def record(self, entry: dict[str, object]) -> None:
        with self.lock:
            self.seen.append(entry)
            if self.arguments.result:
                # Written after every request, so a harness that gives up early still has what happened.
                temporary = self.arguments.result + ".partial"
                with open(temporary, "w", encoding="utf-8") as file:
                    json.dump(self.seen, file)
                os.replace(temporary, self.arguments.result)


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    @property
    def provider(self) -> Provider:
        assert isinstance(self.server, Provider)
        return self.server

    def log_message(self, format: str, *args: object) -> None:
        # One line per request on stdout, so a container log reads as a transcript of the call.
        sys.stdout.write(f"{self.address_string()} {format % args}\n")
        sys.stdout.flush()

    def _body(self) -> bytes:
        length = int(self.headers.get("content-length") or 0)
        return self.rfile.read(length) if length else b""

    def _presented(self) -> str:
        """The credential this request carried, however it carried it.

        Both spellings are read rather than only the bearer one: the point of recording this is to show
        what actually arrived, and a provider client that sent a key some other way would otherwise look
        like a client that sent none.
        """
        authorization = self.headers.get("authorization") or ""
        if authorization.lower().startswith("bearer "):
            return authorization[7:].strip()
        return self.headers.get("x-api-key") or authorization

    def _answer(self, status: int, body: bytes, content_type: str) -> None:
        self.send_response(status)
        self.send_header("content-type", content_type)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _json(self, status: int, body: object) -> None:
        self._answer(status, json.dumps(body).encode("utf-8"), "application/json")

    def _the_key_is_wrong(self, presented: str) -> bool:
        """Whether the credential presented is not the one the organisation configured.

        **This is what makes the credential leg a test rather than a hope.** Take the key out of the brief
        and every one of these answers 401, the pipeline pushes an error frame, the runtime reports
        `failed` and the call takes the flow's unavailable port — which is a named failure rather than a
        call that merely sounds wrong.

        Separate from [`_refuse_a_wrong_key`] so a caller can **record the request before the answer
        leaves**; see there for why that ordering is the whole point.
        """
        expected = self.provider.arguments.expect_key
        return bool(expected) and presented != expected

    def _refuse_a_wrong_key(self, path: str) -> None:
        """Answer 401, having already recorded the request.

        **Call this last, after `provider.record`, and the reason is a race this used to lose.** The
        answer and `/seen` are served on different threads of a `ThreadingHTTPServer`, so a client that
        posts, reads its 401 and then asks `/seen` can be answered before this handler's thread has
        recorded anything — one entry where there should be two, with nothing wrong anywhere. The
        serving paths already recorded before they answered; this one sent the 401 first and recorded
        after, which is the only unordered pair of the four.

        Read in the code and matched to a failure, **not reproduced by timing**: CI lost it once, with
        the served request recorded and the refused one missing, which is the signature and nothing
        else here produces it. Hammering it locally only ever broke the harness's own keep-alive, so
        the ordering is the evidence rather than a count of attempts.
        """
        self.log_message("refusing %s: the credential presented is not the configured one", path)
        self._json(
            401,
            {
                "error": {
                    "message": "the credential presented is not the one this endpoint expects",
                    "type": "invalid_request_error",
                }
            },
        )

    def do_GET(self) -> None:  # noqa: N802 - the base class spells it this way
        if self.path.startswith("/seen"):
            with self.provider.lock:
                self._json(200, self.provider.seen)
            return
        if self.path.startswith("/healthz"):
            self._json(200, {"status": "ok"})
            return
        self._json(404, {"error": {"message": f"no route {self.path}"}})

    def do_POST(self) -> None:  # noqa: N802 - the base class spells it this way
        path = self.path.split("?")[0]
        presented = self._presented()
        body = self._body()
        entry: dict[str, object] = {
            "path": path,
            "key_presented": presented,
            "content_type": self.headers.get("content-type") or "",
            "bytes": len(body),
        }
        if path == "/v1/chat/completions":
            self._chat(entry, body, presented)
        elif path == "/v1/audio/transcriptions":
            self._transcribe(entry, body, presented)
        elif path == "/v1/audio/speech":
            self._speak(entry, body, presented)
        else:
            entry["answered"] = 404
            self.provider.record(entry)
            self._json(404, {"error": {"message": f"no route {path}"}})

    def _chat(self, entry: dict[str, object], body: bytes, presented: str) -> None:
        """The language model. One streamed reply, with a tool call when the runtime offered tools."""
        try:
            request = json.loads(body or b"{}")
        except ValueError:
            request = {}
        tools = request.get("tools") or []
        tool_names = [
            (tool.get("function") or {}).get("name")
            for tool in tools
            if isinstance(tool, dict)
        ]
        entry["model"] = request.get("model")
        entry["tools"] = tool_names
        # Kept whole, so the harness can assert that the operator's own instructions reached the model and
        # that the flow's options reached it as an enumeration rather than as prose.
        entry["messages"] = request.get("messages")
        entry["system"] = _system_of(request)
        if self._the_key_is_wrong(presented):
            entry["answered"] = 401
            self.provider.record(entry)
            self._refuse_a_wrong_key("/v1/chat/completions")
            return
        arguments = self.provider.arguments
        choosing = (
            arguments.choose
            and not arguments.no_tool_call
            and any(name == "choose_option" for name in tool_names)
        )
        entry["answered"] = 200
        entry["chose"] = arguments.choose if choosing else None
        self.provider.record(entry)

        chunks: list[dict[str, object]] = [
            _chunk({"role": "assistant", "content": arguments.say})
        ]
        if choosing:
            chunks.append(
                _chunk(
                    {
                        "tool_calls": [
                            {
                                "index": 0,
                                "id": "call_fake_1",
                                "type": "function",
                                "function": {
                                    "name": "choose_option",
                                    "arguments": json.dumps(
                                        {"option": arguments.choose}
                                    ),
                                },
                            }
                        ]
                    },
                    finish_reason=None,
                )
            )
            chunks.append(_chunk({}, finish_reason="tool_calls"))
        else:
            chunks.append(_chunk({}, finish_reason="stop"))

        # **A request that asks not to stream gets one whole answer**, which is what a summary of a finished
        # call asks for: nobody is waiting on it and there is nothing to play while it arrives.
        #
        # `stream` defaults to **true** here, which is deliberate and is what makes this change
        # backwards-compatible by construction: every caller that existed before this — the bot's language
        # model, through pipecat — is unaffected whether or not it sends the field, because only a request
        # that says `false` outright takes the other path.
        if request.get("stream", True) is False:
            self._json(
                200,
                {
                    "id": "chatcmpl-fake",
                    "object": "chat.completion",
                    "model": request.get("model"),
                    "choices": [
                        {
                            "index": 0,
                            "message": {"role": "assistant", "content": arguments.say},
                            "finish_reason": "stop",
                        }
                    ],
                },
            )
            return

        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("cache-control", "no-store")
        self.send_header("connection", "close")
        self.end_headers()
        for index, chunk in enumerate(chunks):
            # The words leave first and the tool call follows after `--tool-delay`, which is what a model
            # streaming a sentence and then deciding actually looks like. It matters here for a reason
            # beyond realism: the flow hangs the call up the moment the report lands, so a model that
            # decides in a millisecond gives the synthesiser no time to be heard and the assertion that the
            # caller heard the bot would be measuring nothing.
            if index and _names_a_tool(chunk) and arguments.tool_delay:
                self.wfile.flush()
                time.sleep(arguments.tool_delay)
            self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()
        self.close_connection = True

    def _transcribe(self, entry: dict[str, object], body: bytes, presented: str) -> None:
        """The recogniser. A fixed transcript: what is under test is that the audio got here.

        **The request is taken apart rather than ignored, and that is what makes it an assertion.** A
        transcript this answers with proves nothing on its own — it would come back for an empty body just
        the same. What the harness needs to know is that a whole call's audio actually arrived, as a WAV,
        under the model the organisation configured, so those three are recorded.
        """
        if self._the_key_is_wrong(presented):
            entry["answered"] = 401
            entry.update(_multipart_fields(body, self.headers.get("content-type") or ""))
            self.provider.record(entry)
            self._refuse_a_wrong_key("/v1/audio/transcriptions")
            return
        entry["answered"] = 200
        entry.update(_multipart_fields(body, self.headers.get("content-type") or ""))
        self.provider.record(entry)
        transcript = self.provider.arguments.transcript
        # `text` for the plain shape and `segments` beside it for the verbose one, because which is asked
        # for depends on the model name and on whether the client wants probability metrics. Answering
        # both costs two keys and saves a recogniser that works until somebody renames a model.
        self._json(
            200,
            {
                "text": transcript,
                "duration": SPEECH_MILLISECONDS / 1000,
                "segments": [
                    {
                        "id": 0,
                        "start": 0.0,
                        "end": SPEECH_MILLISECONDS / 1000,
                        "text": transcript,
                        "no_speech_prob": 0.0,
                        "avg_logprob": -0.1,
                    }
                ],
            },
        )

    def _speak(self, entry: dict[str, object], body: bytes, presented: str) -> None:
        """The voice. Linear PCM at the rate the caller asked for, which is what reaches the handset."""
        try:
            request = json.loads(body or b"{}")
        except ValueError:
            request = {}
        entry["voice"] = request.get("voice")
        entry["model"] = request.get("model")
        entry["spoken"] = request.get("input")
        if self._the_key_is_wrong(presented):
            entry["answered"] = 401
            self.provider.record(entry)
            self._refuse_a_wrong_key("/v1/audio/speech")
            return
        entry["answered"] = 200
        self.provider.record(entry)
        audio = tone(SPEECH_MILLISECONDS, self.provider.arguments.sample_rate)
        self._answer(200, audio, "audio/pcm")


def _names_a_tool(chunk: dict[str, object]) -> bool:
    """Whether this chunk carries a tool call."""
    choices = chunk.get("choices") or []
    if not isinstance(choices, list) or not choices:
        return False
    delta = choices[0].get("delta") if isinstance(choices[0], dict) else None
    return bool(isinstance(delta, dict) and delta.get("tool_calls"))


def _system_of(request: dict[str, object]) -> str:
    """The system instruction, wherever this dialect put it."""
    for message in request.get("messages") or []:
        if isinstance(message, dict) and message.get("role") in ("system", "developer"):
            content = message.get("content")
            if isinstance(content, str):
                return content
    instructions = request.get("instructions")
    return instructions if isinstance(instructions, str) else ""


def _chunk(delta: dict[str, object], finish_reason: str | None = None) -> dict[str, object]:
    return {
        "id": "chatcmpl-fake",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "fake",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=9109)
    parser.add_argument(
        "--expect-key",
        default="",
        help="the credential every request must present; empty accepts any",
    )
    parser.add_argument("--transcript", default="I would like to buy something")
    parser.add_argument("--say", default="Of course. Let me put you through.")
    parser.add_argument("--choose", default="", help="the option the tool call names")
    parser.add_argument(
        "--no-tool-call",
        action="store_true",
        help="answer in words only, naming no option",
    )
    parser.add_argument("--sample-rate", type=int, default=16000)
    parser.add_argument(
        "--tool-delay",
        type=float,
        default=0.0,
        help="seconds between the words and the tool call, so the synthesiser has time to be heard",
    )
    parser.add_argument("--result", default="", help="a file to write what was asked for into")
    arguments = parser.parse_args()
    provider = Provider((arguments.host, arguments.port), arguments)
    print(
        f"the fake provider is listening on http://{arguments.host}:{arguments.port}/",
        flush=True,
    )
    try:
        provider.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
