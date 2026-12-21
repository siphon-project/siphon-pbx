#!/usr/bin/env python3
"""A transcription service that recognises nothing, and proves the audio reached it anyway.

The point of this is the *path*, which is the part that breaks: the media engine dials a WebSocket, a copy
of the call's audio arrives as interleaved linear PCM, the service reads its brief from siphon-pbx and
posts a transcript back, and the transcript lands against the call. None of that involves recognising
speech, so none of that is here.

**What is here instead of a recogniser is measurement, and that is the whole design.** Every way this
feature can be broken above the media path looks identical from outside — the verb is accepted, the socket
opens, `ws_tee_started` arrives, and the transcript is of the greeting instead of the conversation. So this
counts the audio **per channel** and writes what it measured into the transcript's own text. A channel that
carried nothing produces **no segment at all**, which is exactly what a tee that was never re-issued after
the bridge yields: a caller and no callee. The harness asserts on both speakers being present, and that
assertion cannot pass without the feature.

**It expects two connections for one call, and that is not a quirk.** The engine dials the address once per
attach. A tee on the anchored leg has only the caller to copy, so the engine degrades `direction: both` to
caller-only and forces mono; the bridge then detaches it, and the tee re-issued afterwards is the stereo one
that carries the conversation. Both carry the same session token, because they are one transcript.

Standard library only, on purpose: nothing in this repo pip-installs anything and `websockets` is not
available anywhere in the stack, so the RFC 6455 handshake and framing are done by hand here, the same way
`stub_bot.py` and `tls_phone.py` do theirs.

    python3 stub_transcriber.py --port 9200 --pbx http://127.0.0.1:8080 \
        --secret <the transcriber secret> --connections 2 --result /tmp/transcriber.json

`--result` is a file this writes what it saw into, so the harness can assert on the audio that actually
arrived rather than only on what the PBX recorded about it.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import json
import os
import socket
import struct
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request

# RFC 6455 section 1.3: the fixed string a server appends to the client's key before hashing.
WEBSOCKET_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

OPCODE_CONTINUATION = 0x0
OPCODE_TEXT = 0x1
OPCODE_BINARY = 0x2
OPCODE_CLOSE = 0x8
OPCODE_PING = 0x9
OPCODE_PONG = 0xA

# The peak amplitude a channel has to reach, out of 32767, before it counts as having carried speech
# rather than having carried nothing. Real audio clears this by two orders of magnitude; it is here so a
# channel of digital silence cannot be reported as a party who spoke. The engine sends no comfort silence
# at all, so in practice a silent party produces no frames rather than silent ones — this is the backstop
# for the case where it produces them anyway.
SPEECH_PEAK = 64

# Which channel of the interleaved stereo wire is which party. The engine's own documented order, and the
# same one `siphon_pbx_core::ai::transcript::Speaker` reads: caller into the even samples, callee into the
# odd ones. Getting this the wrong way round would attribute every word to the wrong party, which is the
# one error a transcript cannot be checked for after the fact.
SPEAKERS = ("caller", "callee")


def handshake(connection: socket.socket) -> str:
    """Complete the RFC 6455 upgrade and return the request target.

    The target carries the call's identifiers: the engine expands `{call_id}` into the address it dials and
    siphon-pbx put the session token there, so this is where the service learns which call it is on.
    """
    request = b""
    while b"\r\n\r\n" not in request:
        chunk = connection.recv(4096)
        if not chunk:
            raise ConnectionError("the engine closed the connection during the handshake")
        request += chunk
        if len(request) > 65536:
            raise ConnectionError("the handshake request is implausibly large")
    head, _, _ = request.partition(b"\r\n\r\n")
    lines = head.decode("latin-1").split("\r\n")
    target = lines[0].split(" ")[1] if " " in lines[0] else "/"
    key = ""
    for line in lines[1:]:
        name, _, value = line.partition(":")
        if name.strip().lower() == "sec-websocket-key":
            key = value.strip()
    if not key:
        raise ConnectionError("the upgrade request carried no Sec-WebSocket-Key")
    accept = base64.b64encode(
        hashlib.sha1((key + WEBSOCKET_GUID).encode("ascii")).digest()
    ).decode("ascii")
    connection.sendall(
        b"HTTP/1.1 101 Switching Protocols\r\n"
        b"Upgrade: websocket\r\n"
        b"Connection: Upgrade\r\n"
        b"Sec-WebSocket-Accept: " + accept.encode("ascii") + b"\r\n\r\n"
    )
    return target


def receive_exactly(connection: socket.socket, count: int) -> bytes | None:
    data = b""
    while len(data) < count:
        chunk = connection.recv(count - len(data))
        if not chunk:
            return None
        data += chunk
    return data


def read_frame(connection: socket.socket) -> tuple[int, bytes] | None:
    """Read one frame. `None` at end of stream.

    Client-to-server frames are masked (RFC 6455 section 5.3) and a server that ignored the mask would read
    noise as audio — which here would read as a party who spoke. Continuation frames are joined, because
    nothing says the engine may not fragment.
    """
    opcode: int | None = None
    payload = b""
    while True:
        header = receive_exactly(connection, 2)
        if header is None:
            return None
        first, second = header[0], header[1]
        final = bool(first & 0x80)
        this_opcode = first & 0x0F
        masked = bool(second & 0x80)
        length = second & 0x7F
        if length == 126:
            extended = receive_exactly(connection, 2)
            if extended is None:
                return None
            length = struct.unpack("!H", extended)[0]
        elif length == 127:
            extended = receive_exactly(connection, 8)
            if extended is None:
                return None
            length = struct.unpack("!Q", extended)[0]
        mask = b""
        if masked:
            mask = receive_exactly(connection, 4) or b""
            if len(mask) != 4:
                return None
        body = receive_exactly(connection, length) if length else b""
        if body is None:
            return None
        if masked:
            body = bytes(byte ^ mask[index % 4] for index, byte in enumerate(body))
        if this_opcode != OPCODE_CONTINUATION:
            opcode = this_opcode
        payload += body
        if final:
            return (opcode if opcode is not None else OPCODE_CONTINUATION), payload


def write_frame(connection: socket.socket, opcode: int, payload: bytes) -> None:
    """Write one unmasked frame. A server never masks (RFC 6455 section 5.1)."""
    header = bytearray([0x80 | opcode])
    length = len(payload)
    if length < 126:
        header.append(length)
    elif length < 65536:
        header.append(126)
        header += struct.pack("!H", length)
    else:
        header.append(127)
        header += struct.pack("!Q", length)
    connection.sendall(bytes(header) + payload)


def session_parameters(target: str) -> dict[str, str]:
    """The query parameters of the address the engine dialled."""
    _, _, query = target.partition("?")
    parameters: dict[str, str] = {}
    for pair in query.split("&"):
        name, _, value = pair.partition("=")
        if name:
            # siphon-sip substitutes the SIP Call-ID into `{call_id}` verbatim rather than escaping it, so
            # this is usually a no-op — but a Call-ID is a free-form token and a service that reported one
            # it had half-decoded would be naming a call nobody has.
            parameters[name] = urllib.parse.unquote(value)
    return parameters


def peaks(payload: bytes, channels: int) -> list[int]:
    """The peak absolute amplitude on each channel of one frame of interleaved L16 little-endian PCM.

    De-interleaved by stride rather than by splitting the buffer in half, which is what the wire actually
    is: `[caller[0], callee[0], caller[1], callee[1], ...]`. Halving it would read the first half of the
    call as the caller and the second half as the callee, and would look entirely plausible.
    """
    found = [0] * channels
    samples = len(payload) // 2
    if samples == 0:
        return found
    values = struct.unpack(f"<{samples}h", payload[: samples * 2])
    for index, value in enumerate(values):
        channel = index % channels
        magnitude = -value if value < 0 else value
        if magnitude > found[channel]:
            found[channel] = magnitude
    return found


def serve_one_connection(connection: socket.socket, arguments: argparse.Namespace) -> dict:
    """Read one tee stream to its end, and say what arrived on it."""
    seen: dict = {
        "frames": 0,
        "bytes": 0,
        "channels": 0,
        # The engine's own words for which legs this stream carries: `["inbound"]` is the caller alone,
        # `["inbound", "outbound"]` is the conversation. **Not** the envelope's `direction`, which is
        # always `"send"` — a v1 tee is send-only, so that field says nothing about which legs were
        # tapped and reading it for that would have looked right and been meaningless.
        "tracks": [],
        "stream_direction": "",
        "sample_rate": 0,
        "peaks": [],
        "start": None,
    }
    target = handshake(connection)
    parameters = session_parameters(target)
    seen["target"] = target
    seen["call_id"] = parameters.get("call", "")
    seen["session"] = parameters.get("session", "")

    # The brief first: which call, and whether a summary was asked for. Fetching it here is what proves the
    # token in the address works and that the secret authenticates.
    if seen["session"] and arguments.pbx:
        status, brief = call_pbx(
            arguments.pbx,
            brief_path(arguments, seen["session"]),
            arguments.secret,
            None,
        )
        seen["brief_status"] = status
        seen["brief"] = brief
        # The same live session with a credential that is not this transcriber's. It must be refused, and
        # refused the way an unknown token is. Done here rather than by the harness because it needs a
        # token only a served call ever knows.
        if arguments.wrong_secret:
            wrong, _ = call_pbx(
                arguments.pbx,
                brief_path(arguments, seen["session"]),
                arguments.wrong_secret,
                None,
            )
            seen["wrong_secret_status"] = wrong

    # **`start` is the engine's first text frame and its shape is authoritative.** Never assume stereo: the
    # engine degrades a request for both legs to caller-only on a call that has one party, and then forces
    # `channels: 1`. Reading it is the only way to know whether this stream can tell the parties apart —
    # and `tracks` is the field that says which legs were tapped, not `direction`, which is always `send`.
    first = read_frame(connection)
    if first and first[0] == OPCODE_TEXT:
        envelope = json.loads(first[1].decode("utf-8"))
        if envelope.get("type") == "start":
            data = envelope.get("data", {})
            media = data.get("media", {})
            seen["start"] = data
            seen["channels"] = int(media.get("channels", 1))
            seen["sample_rate"] = int(media.get("sampleRate", 0))
            seen["stream_direction"] = str(data.get("direction", ""))
            seen["tracks"] = list(data.get("tracks", []))
    channels = max(1, seen["channels"])
    found = [0] * channels

    # **A listener bringing a bot into the call**, on the stream that carries both parties: the join is asked
    # for from a thread so this loop keeps reading, which is what shows the listener's copy still flowing
    # after the bot is on (`frames_after_join`) and not stood down by it.
    joined: dict = {}
    joiner = None
    started_at = time.monotonic()

    def ask_to_join() -> None:
        time.sleep(max(0.0, arguments.join_after))
        joined["frames_when_asked"] = seen["frames"]
        joined.update(join_request(arguments, seen["session"]))
        joined["frames_when_answered"] = seen["frames"]

    if arguments.join_body and seen["session"] and arguments.pbx and seen["channels"] >= 2:
        joiner = threading.Thread(target=ask_to_join, daemon=True)
        joiner.start()

    deadline = started_at + arguments.max_secs
    while time.monotonic() < deadline:
        connection.settimeout(max(0.1, deadline - time.monotonic()))
        try:
            frame = read_frame(connection)
        except (TimeoutError, socket.timeout):
            break
        except OSError:
            break
        if frame is None:
            break
        opcode, payload = frame
        if opcode == OPCODE_BINARY:
            seen["frames"] += 1
            seen["bytes"] += len(payload)
            for channel, peak in enumerate(peaks(payload, channels)):
                if peak > found[channel]:
                    found[channel] = peak
        elif opcode == OPCODE_PING:
            write_frame(connection, OPCODE_PONG, payload)
        elif opcode == OPCODE_CLOSE:
            break
    seen["peaks"] = found
    seen["spoke"] = [peak >= SPEECH_PEAK for peak in found]
    if joiner is not None:
        joiner.join(timeout=1.0)
        seen["join"] = dict(joined)
        if "frames_when_answered" in joined:
            seen["frames_after_join"] = seen["frames"] - joined["frames_when_answered"]
    try:
        write_frame(connection, OPCODE_CLOSE, b"")
    except OSError:
        pass
    return seen


def brief_path(arguments: argparse.Namespace, session: str) -> str:
    """Where this session's brief is read: the transcription route by default, the voice route for a listener."""
    return arguments.brief_path.replace("{session}", session)


def call_pbx(
    base: str, path: str, secret: str, body: dict | None
) -> tuple[int, dict | None]:
    """One request to siphon-pbx, carrying the transcriber's secret as a bearer credential.

    In a header rather than in the URL, which is the rule the endpoint enforces: the session token in the
    address names a call and grants nothing, the secret is the credential and never travels in a URL.
    """
    data = json.dumps(body).encode("utf-8") if body is not None else None
    request = urllib.request.Request(
        base.rstrip("/") + path,
        data=data,
        method="POST" if data is not None else "GET",
        headers={
            "authorization": f"Bearer {secret}",
            **({"content-type": "application/json"} if data is not None else {}),
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=10) as answer:
            raw = answer.read()
            return answer.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as error:
        # A refusal says why in its body (a join's `{"outcome": "refused", "reason": ...}`), so it is read.
        try:
            raw = error.read()
            return error.code, (json.loads(raw) if raw else None)
        except (ValueError, OSError):
            return error.code, None
    except OSError as error:
        print(f"the PBX could not be reached: {error}", file=sys.stderr, flush=True)
        return 0, None


def join_request(arguments: argparse.Namespace, session: str) -> dict:
    """Ask siphon-pbx, on the listener's own session, to bring a bot into the call: what it answered."""
    try:
        body = json.loads(arguments.join_body)
    except ValueError as error:
        return {"status": 0, "error": f"the join body is not JSON: {error}"}
    status, answer = call_pbx(
        arguments.pbx, f"/voice/sessions/{session}/join", arguments.secret, body
    )
    return {"status": status, "body": answer}


def transcript_of(streams: list[dict]) -> dict:
    """One transcript for the whole call, from every stream of it that arrived.

    **A party who carried no audio gets no segment**, which is the measurement this whole program exists
    for: a transcript with a caller and no callee is precisely what a tee that was never re-issued after
    the bridge produces, and it would otherwise read as a complete transcript of the call.

    The text names what was measured rather than what was said. Nothing here recognises speech, and a
    fixed sentence would read identically whether audio arrived or not.
    """
    totals: dict[str, dict[str, int]] = {}
    for stream in streams:
        channels = max(1, int(stream.get("channels") or 1))
        for channel in range(channels):
            if channel >= len(SPEAKERS):
                continue
            speaker = SPEAKERS[channel]
            peak = (stream.get("peaks") or [0] * channels)[channel]
            if peak < SPEECH_PEAK:
                continue
            carried = totals.setdefault(speaker, {"frames": 0, "peak": 0, "streams": 0})
            carried["frames"] += int(stream.get("frames") or 0)
            carried["peak"] = max(carried["peak"], int(peak))
            carried["streams"] += 1
    segments = []
    for index, speaker in enumerate(SPEAKERS):
        carried = totals.get(speaker)
        if not carried:
            continue
        segments.append(
            {
                "speaker": speaker,
                "start_ms": index * 10,
                "end_ms": index * 10 + 10,
                "text": (
                    f"{carried['frames']} frames of audio on the {speaker} channel, "
                    f"peak {carried['peak']}, over {carried['streams']} stream(s)."
                ),
            }
        )
    return {"segments": segments, "language": "en"}


def post_transcript(arguments: argparse.Namespace, session: str, transcript: dict) -> list[int]:
    """Post the transcript, retrying a `409` as the contract says to.

    **The retry is the contract and is exercised here rather than assumed.** The engine closes the tee when
    the call's media is torn down, which is the same moment siphon-pbx writes the call's own record — and a
    transcript is stored against that record. A transcriber that finished recognising promptly can arrive
    first, and is answered `409` with `Retry-After` rather than being told the call does not exist.
    """
    statuses: list[int] = []
    for attempt in range(arguments.post_attempts):
        status, _ = call_pbx(
            arguments.pbx,
            f"/transcription/sessions/{session}/transcript",
            arguments.secret,
            transcript,
        )
        statuses.append(status)
        if status != 409:
            break
        if attempt + 1 < arguments.post_attempts:
            time.sleep(arguments.retry_secs)
    return statuses


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=9200)
    parser.add_argument("--pbx", default="", help="siphon-pbx's base URL, for the brief and the transcript")
    parser.add_argument("--secret", default="", help="this transcriber's own secret")
    parser.add_argument(
        "--wrong-secret",
        default="",
        help="a credential that is not this transcriber's, tried against its own live session; the status "
        "goes in the summary as wrong_secret_status",
    )
    parser.add_argument(
        "--connections",
        type=int,
        default=2,
        help="how many tee streams to read before posting. Two for a call whose conversation is "
        "transcribed: the anchored leg's, and the one re-issued after the bridge",
    )
    parser.add_argument("--max-secs", type=float, default=30.0, help="how long one stream may run")
    parser.add_argument(
        "--accept-secs",
        type=float,
        default=25.0,
        help="how long to wait for each stream to be dialled before giving up and reporting what arrived",
    )
    parser.add_argument(
        "--brief-path",
        default="/transcription/sessions/{session}",
        help="the route the session's brief is read from, `{session}` standing for the token in the address. "
        "A listener's is `/voice/sessions/{session}`",
    )
    parser.add_argument(
        "--no-post",
        action="store_true",
        help="read the streams and report them without posting a transcript: a listener has no report route",
    )
    parser.add_argument(
        "--join-body",
        default="",
        help="a JSON body to post to the listener's own `/voice/sessions/{session}/join` once the stream that "
        "carries both parties has run for --join-after seconds; the status and body it was answered with "
        "go in that stream's `join`, and the frames read since in `frames_after_join`",
    )
    parser.add_argument("--join-after", type=float, default=2.0)
    parser.add_argument("--post-attempts", type=int, default=10)
    parser.add_argument("--retry-secs", type=float, default=1.0)
    parser.add_argument("--result", default="", help="a file to write what arrived into")
    arguments = parser.parse_args()

    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((arguments.host, arguments.port))
    listener.listen(4)
    print(
        f"the stub transcriber is listening on ws://{arguments.host}:{arguments.port}/",
        flush=True,
    )

    streams: list[dict] = []

    def write_result() -> None:
        if not arguments.result:
            return
        # Written after every stream, so a harness that gives up early still has what arrived.
        temporary = arguments.result + ".partial"
        with open(temporary, "w", encoding="utf-8") as file:
            json.dump({"streams": streams}, file)
        os.replace(temporary, arguments.result)

    # **A bounded wait for each stream, so a run that gets fewer than it expected still reports what it
    # got.** Without this the loop blocks in `accept()` for ever on a stack where the copy is never
    # re-issued, the harness's own wait then expires, and the step fails with "printed no summary" — which
    # reads as "the transcriber was never reached" when it was reached once. That is the difference between
    # a diagnosable failure and a confusing one, and it was confusing exactly once: the run that proved the
    # re-issue is load-bearing reported it as a setup problem.
    listener.settimeout(arguments.accept_secs)
    for _ in range(arguments.connections):
        try:
            connection, _peer = listener.accept()
        except (TimeoutError, socket.timeout):
            print(
                f"no further stream arrived within {arguments.accept_secs}s; "
                f"{len(streams)} of {arguments.connections} read",
                file=sys.stderr,
                flush=True,
            )
            break
        with connection:
            try:
                streams.append(serve_one_connection(connection, arguments))
            except (ConnectionError, OSError, ValueError) as error:
                print(f"a tee stream could not be read: {error}", file=sys.stderr, flush=True)
                streams.append({"error": str(error)})
        print(f"stream: {json.dumps(streams[-1])}", flush=True)
        write_result()

    session = next(
        (stream.get("session") for stream in streams if stream.get("session")), ""
    )
    summary: dict = {"streams": streams, "post_statuses": [], "transcript": None}
    if session and arguments.pbx and not arguments.no_post:
        transcript = transcript_of(streams)
        summary["transcript"] = transcript
        summary["post_statuses"] = post_transcript(arguments, session, transcript)
    # **One line with everything, always printed**, even when nothing was posted. The harness reads this
    # from the container's log rather than from a file, the way it reads the stub bot's: a writable mount
    # is one more thing to get wrong, and a run that failed early still has its summary here.
    print(f"summary: {json.dumps(summary)}", flush=True)
    if arguments.result:
        temporary = arguments.result + ".partial"
        with open(temporary, "w", encoding="utf-8") as file:
            json.dump(summary, file)
        os.replace(temporary, arguments.result)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(0)
