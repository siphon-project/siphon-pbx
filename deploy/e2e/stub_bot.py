#!/usr/bin/env python3
"""A voice bot that needs no model, no API key and no network beyond this machine.

The point of this is to prove the *path*, which is the part that breaks: the media engine dials a
WebSocket, the audio arrives as linear PCM, the bot reads its brief from siphon-pbx, reports a decision,
and the flow routes on it. None of that involves recognising speech or asking a language model, so none of
that is here. What is here speaks the engine's half of the wire and answers with a fixed decision, so CI
can run the whole feature end to end with nothing to configure and nothing to pay for.

It also answers with **audio**, and that is deliberate rather than tidy. Every way a bot can be broken
above the media path looks identical from outside — a socket that connects, a bot that reports healthy,
and silence — so a harness that only asserts the socket opened would pass against a bot nobody can hear.
This one sends a tone for as long as the call lasts, so the engine's own packet counters prove the caller
was spoken to.

Standard library only, on purpose: nothing in this repo pip-installs anything, no container in the stack
has Python, and `websockets` is not available anywhere. So the RFC 6455 handshake and framing are done by
hand here, the same way `tls_phone.py` does SIP digest by hand. It is about a hundred lines of protocol and
it is the difference between a live test and no live test.

    python3 stub_bot.py --port 9001 --pbx http://127.0.0.1:8080 --secret <the bot secret> \
        --report sales --result /tmp/bot.json

The decision is `--report <option>` for a spoken menu, `--finish` for a conversation that just ends, or
`--fail` for a bot that cannot serve the call. `--result` is a file this writes a summary into, so the
harness can assert on what the bot actually saw rather than only on what the PBX recorded.

`events` in the summary counts every text frame the engine sent after `start`, by its `type`, so a harness
can tell a bot the engine runs the turns for (`speech_started` and `speech_stopped` arrive) from one left to
run its own (they never do). A key the caller presses arrives the same way, as a `dtmf` message, and its
digit is kept in order under `digits`.

**A warm transfer is three connections, and they overlap**, so each connection is served on a thread of its
own. The caller's: it asks for `{"mode": "warm"}` and the engine closes its socket as the caller is put on
hold, while its transfer request stays open. The consult's: the same bot dialled again for the destination,
whose brief says `kind: consult`; it reports `--consult accept` or `decline` (or, with `silent`, never
decides). And, after a consult that did not go through, the caller's again: the same session's token,
reattached, which reports as told — the bot carrying on with the caller after `declined`. The summary of
each says which it was (`consult`, `reattached`), and the caller's first one says when its verdict came
(`verdict_at`) so the harness can measure how soon the caller was back (`reattached_at`).

**A call back is a second connection on the same port.** `--originate` is a JSON list of requests for a new call
(`POST /voice/sessions/{token}/originate`), made in order by the first caller's connection after it has listened,
each answered at once (`202 {"placed": id}`, or a `403`/`429` with `{"refused": reason}`). The first connection
then goes on listening for `--originate-hold-secs`, so the call it asked for rings, is answered and is served by
this bot on a connection of its own (run with `--calls 2`), before the first reports as it was told. The summary
of the first says what each request was answered with (`originates`).

**Stopping the recording** is `--stop-recording N`: the caller's connection posts
`/voice/sessions/{token}/recording/stop` N times in a row after it has listened, and the summary says what each
was answered with (`recording_stops`), so the first's `stopped: true` and a repeat's `already_stopped` are both
on record. `--record` makes the ready callback of a Prepare bot say `{"record": true}`, and `--dial NUMBER` makes
it give a number for the flow to dial; refused one (`dial_refused` is the answer), the bot says a plain ready.

**A Prepare bot block is two more kinds of connection on the same port**: a plain HTTP `POST /prepare`, which is
the PBX telling the bot about a call that is still ringing, and a later one carrying `{"event": "cancelled"}`
when the call is not coming. Both are signed (`X-Siphon-Timestamp`, `X-Siphon-Signature`: the hex
HMAC-SHA256 of `timestamp + "." + body` under `--secret`), and the summary of each says whether the signature
verified (`signature_valid`) and whether the secret itself was ever sent (`secret_sent`). `--prepare` is what
the bot does with a `prepare`: `ready` (the default) answers 200, waits `--prepare-delay-secs`, reads its brief
and posts `/ready` (naming `--connect` when given); `refuse` answers 500; `silent` answers 200 and never says
it is ready. The summary of a prepare carries the payload as received and the brief the bot read, which is
where the harness asserts the call's context reached the bot while the caller was still ringing.

`--other-secret` is for the one thing only a real bot on a real session can show: an organisation may have
several bots, each with a secret of its own, and one bot's secret must not open another's session. Given
another bot's secret, this re-reads its **own** live session with it and records the status under
`other_secret_status`. That needs a token nothing outside the call knows, which is why it is done here and
not by the harness with a token it made up.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import json
import math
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

# Every session token this bot has served a connection for, and when the verdict of a transfer asked from it
# arrived: a second connection on a token already seen is the caller given back after a warm transfer.
SESSIONS: dict[str, dict] = {}
SESSIONS_LOCK = threading.Lock()

# Whether a connection has already taken `--originate`. A call back is a second call served by this same bot,
# and it must not ask for a call back of its own: only the first connection that is a caller's does.
ORIGINATE_TAKEN = {"taken": False}

# How loud the tone is, as a fraction of full scale. Quiet enough not to clip after the engine resamples
# and re-encodes it, loud enough to be unmistakably not silence.
TONE_AMPLITUDE = 0.25
TONE_HZ = 440.0


def read_head(connection: socket.socket) -> tuple[bytes, bytes]:
    """Read an HTTP request's head, and whatever of its body arrived with it."""
    request = b""
    while b"\r\n\r\n" not in request:
        chunk = connection.recv(4096)
        if not chunk:
            raise ConnectionError("the peer closed the connection during the request")
        request += chunk
        if len(request) > 65536:
            raise ConnectionError("the request is implausibly large")
    head, _, rest = request.partition(b"\r\n\r\n")
    return head, rest


def parse_head(head: bytes) -> tuple[str, str, dict[str, str]]:
    """The method, the request target and the headers (names lowercased) of a request's head."""
    lines = head.decode("latin-1").split("\r\n")
    parts = lines[0].split(" ")
    method = parts[0]
    target = parts[1] if len(parts) > 1 else "/"
    headers: dict[str, str] = {}
    for line in lines[1:]:
        name, _, value = line.partition(":")
        headers[name.strip().lower()] = value.strip()
    return method, target, headers


def complete_handshake(connection: socket.socket, headers: dict[str, str]) -> None:
    """Answer an RFC 6455 upgrade request whose headers have been read."""
    key = headers.get("sec-websocket-key", "")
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


def handshake(connection: socket.socket) -> str:
    """Complete the RFC 6455 upgrade and return the request target.

    The target is what carries the call's identifiers: the engine expands `{call_id}` into the address it
    dials and siphon-pbx put the session token there, so this is where the bot learns which call it is on.
    """
    head, _ = read_head(connection)
    _, target, headers = parse_head(head)
    complete_handshake(connection, headers)
    return target


def read_frame(connection: socket.socket) -> tuple[int, bytes] | None:
    """Read one frame. `None` at end of stream.

    Client-to-server frames are masked (RFC 6455 section 5.3) and a server that ignored the mask would
    read noise, so the mask is applied rather than assumed absent. Continuation frames are joined, because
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


def receive_exactly(connection: socket.socket, count: int) -> bytes | None:
    data = b""
    while len(data) < count:
        chunk = connection.recv(count - len(data))
        if not chunk:
            return None
        data += chunk
    return data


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


def tone(samples: int, sample_rate: int, phase: float) -> tuple[bytes, float]:
    """`samples` of a sine at [`TONE_HZ`], little-endian signed 16-bit, and the phase to carry on from."""
    step = 2.0 * math.pi * TONE_HZ / sample_rate
    values = []
    for index in range(samples):
        values.append(int(TONE_AMPLITUDE * 32767 * math.sin(phase + index * step)))
    return struct.pack(f"<{samples}h", *values), (phase + samples * step) % (2.0 * math.pi)


def session_parameters(target: str) -> dict[str, str]:
    """The query parameters of the address the engine dialled, unescaped enough for these two values."""
    _, _, query = target.partition("?")
    parameters: dict[str, str] = {}
    for pair in query.split("&"):
        name, _, value = pair.partition("=")
        if name:
            # The engine substitutes the SIP Call-ID into `{call_id}` verbatim rather than escaping it, so
            # this is usually a no-op — but a Call-ID is a free-form token and a bot that reported one it
            # had half-decoded would be naming a call nobody has.
            parameters[name] = urllib.parse.unquote(value)
    return parameters


def call_pbx(
    base: str, path: str, secret: str, body: dict | None, timeout: float = 10
) -> tuple[int, dict | None]:
    """One request to siphon-pbx, carrying the bot's secret as a bearer credential.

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
        with urllib.request.urlopen(request, timeout=timeout) as answer:
            raw = answer.read()
            return answer.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as error:
        # A refusal carries a body that says why (a transfer's `403 {reason}`), so it is read rather than
        # dropped; a body that is not JSON is kept as nothing.
        try:
            raw = error.read()
            return error.code, (json.loads(raw) if raw else None)
        except (ValueError, OSError):
            return error.code, None
    except OSError as error:
        print(f"the PBX could not be reached: {error}", file=sys.stderr)
        return 0, None


def poll_transfer_states(base: str, token: str, secret: str, seconds: float) -> list[str]:
    """Read the state of the latest transfer twice a second for up to `seconds`, and the distinct states in the
    order they were seen. Stops at the first `404` after a state was read: the call is over and its session
    with it."""
    states: list[str] = []
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        status, body = call_pbx(base, f"/voice/sessions/{token}/transfer", secret, None)
        if status == 200 and (body or {}).get("state"):
            if not states or states[-1] != body["state"]:
                states.append(body["state"])
        elif status == 404 and states:
            break
        time.sleep(0.5)
    return states


def listen(connection: socket.socket, seconds: float, seen: dict) -> bool:
    """Read what the engine sends for `seconds`, counting audio and control frames. Whether the engine
    closed the socket meanwhile."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        connection.settimeout(max(0.1, deadline - time.monotonic()))
        try:
            frame = read_frame(connection)
        except (TimeoutError, socket.timeout):
            break
        except OSError:
            return True
        if frame is None:
            return True
        opcode, payload = frame
        if opcode == OPCODE_BINARY:
            seen["audio_frames_in"] += 1
        elif opcode == OPCODE_TEXT:
            # Every control message the engine sends after `start`, counted by its `type`: what tells a bot
            # left to run its own turns (no `speech_started`, no `speech_stopped`) from one the engine runs.
            try:
                message = json.loads(payload.decode("utf-8"))
                kind = str(message.get("type", ""))
            except (ValueError, AttributeError):
                message, kind = None, "unreadable"
            seen["events"][kind] = seen["events"].get(kind, 0) + 1
            # A key the caller pressed, which the engine reports once per press as a `dtmf` message rather than
            # as audio (siphon-rtp 0.30.0). Kept by digit so the harness can say which key arrived, not only
            # that something did.
            if kind == "dtmf" and isinstance(message.get("data"), dict):
                seen.setdefault("digits", []).append(str(message["data"].get("digit", "")))
        elif opcode == OPCODE_PING:
            write_frame(connection, OPCODE_PONG, payload)
        elif opcode == OPCODE_CLOSE:
            return True
    return False


def wait_for_close(connection: socket.socket, seconds: float, seen: dict) -> bool:
    """Wait up to `seconds` for the engine to close the socket, still counting what arrives."""
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if listen(connection, min(1.0, max(0.1, deadline - time.monotonic())), seen):
            return True
    return False


def serve_prepare(
    connection: socket.socket,
    headers: dict[str, str],
    rest: bytes,
    arguments: argparse.Namespace,
) -> dict:
    """Serve one signed post from the PBX about a call that is still ringing: a `prepare`, or a `cancelled`.

    The signature is verified here against the raw bytes received, with the standard library's HMAC and not
    anything of the PBX's, so a mistake in how the PBX signs cannot agree with itself. The reply goes first
    and the slow part (reading the brief, saying it is ready) after it, because the PBX's post has a short
    deadline of its own and the bot's preparation is meant to outlast it.
    """
    length = int(headers.get("content-length", "0") or 0)
    body = rest
    while len(body) < length:
        chunk = connection.recv(length - len(body))
        if not chunk:
            break
        body += chunk
    body = body[:length]
    timestamp = headers.get("x-siphon-timestamp", "")
    expected = hmac.new(
        arguments.secret.encode("utf-8"), timestamp.encode("ascii") + b"." + body, hashlib.sha256
    ).hexdigest()
    seen: dict = {
        "prepare_post": True,
        "timestamp": timestamp,
        "signature_valid": bool(arguments.secret)
        and hmac.compare_digest(expected, headers.get("x-siphon-signature", "")),
        # The secret itself must never travel: only a signature made with it.
        "secret_sent": bool(arguments.secret)
        and any(arguments.secret in value for value in headers.values()),
    }
    try:
        payload = json.loads(body.decode("utf-8"))
    except ValueError:
        payload = {}
    event = str(payload.get("event", ""))
    seen["event"] = event
    seen["payload"] = payload
    status = 500 if (event == "prepare" and arguments.prepare == "refuse") else 200
    connection.sendall(
        f"HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".encode("ascii")
    )
    seen["answered"] = status
    if event != "prepare" or arguments.prepare != "ready" or not arguments.pbx:
        return seen
    # The bot getting ready: the time a lookup or a model session takes, then its brief, then the word.
    time.sleep(arguments.prepare_delay_secs)
    seen["prepared_at"] = time.time()
    brief_path = urllib.parse.urlsplit(str(payload.get("brief_url", ""))).path
    ready_path = urllib.parse.urlsplit(str(payload.get("ready_url", ""))).path
    status, brief = call_pbx(arguments.pbx, brief_path, arguments.secret, None)
    seen["brief_status"] = status
    seen["brief"] = brief
    said = {"connect": arguments.connect} if arguments.connect else {}
    # Asking for the call to be recorded, which a Prepare bot block turns into its `ready_record` port.
    if getattr(arguments, "record", False):
        said["record"] = True
    # A number for the flow to dial, instead of this bot taking the call.
    if getattr(arguments, "dial", ""):
        said["dial"] = arguments.dial
    seen["ready_status"], answer = call_pbx(arguments.pbx, ready_path, arguments.secret, said)
    seen["ready_said"] = said
    # A number that was refused leaves the call waiting, so the bot takes it after all.
    if "dial" in said and seen["ready_status"] == 422:
        seen["dial_refused"] = answer
        seen["ready_status"], _ = call_pbx(arguments.pbx, ready_path, arguments.secret, {})
    return seen


def ask_after_transfer(arguments, token: str, seen: dict) -> None:
    """With `--stop-recording-after-transfer`: the transfer went through and the socket is closed, so wait,
    then stop the recording on the same token (it still carries the stop, for the call that now holds the
    recording) and try a report on it, which that token no longer takes (a bare 404, no body)."""
    if not getattr(arguments, "stop_recording_after_transfer", False):
        return
    time.sleep(getattr(arguments, "after_transfer_wait_secs", 2.0))
    status, body = call_pbx(
        arguments.pbx, f"/voice/sessions/{token}/recording/stop", arguments.secret, {}
    )
    seen["recording_stops_after_transfer"] = [{"status": status, "body": body}]
    status, body = call_pbx(
        arguments.pbx,
        f"/voice/sessions/{token}/report",
        arguments.secret,
        {"outcome": "finished"},
    )
    seen["report_after_transfer"] = {"status": status, "body": body}


def serve_one_call(connection: socket.socket, arguments: argparse.Namespace) -> dict:
    """Serve one call: read its brief, speak, report, and say what happened."""
    head, rest = read_head(connection)
    method, target, headers = parse_head(head)
    if method == "POST" and target.split("?")[0] == "/prepare":
        return serve_prepare(connection, headers, rest, arguments)
    seen: dict = {
        "brief": None,
        "audio_frames_in": 0,
        "audio_frames_out": 0,
        "report": None,
        "events": {},
    }
    complete_handshake(connection, headers)
    parameters = session_parameters(target)
    seen["target"] = target
    seen["call_id"] = parameters.get("call", "")
    token = parameters.get("session", "")

    # The brief first: what this block is for and which options it may report. A real bot needs it before
    # it can say anything useful, and fetching it here is what proves the token in the address works.
    if token and arguments.pbx:
        status, brief = call_pbx(arguments.pbx, f"/voice/sessions/{token}", arguments.secret, None)
        seen["brief_status"] = status
        seen["brief"] = brief
        # The same live session, read with a sibling bot's own secret. The session was minted for *this*
        # bot, so it must be refused — and refused the way an unknown token is, since telling the two apart
        # would let a bot find out which sessions exist. Recorded beside `brief_status`, so the refusal and
        # its positive control are one pair of numbers from one call.
        if arguments.other_secret:
            other, _ = call_pbx(
                arguments.pbx, f"/voice/sessions/{token}", arguments.other_secret, None
            )
            seen["other_secret_status"] = other
        # With `--destinations`: the state of the destinations the block allows, read the way a bot decides
        # where to hand the caller on. Recorded beside the brief, from the same session and the same node.
        if getattr(arguments, "destinations", False):
            status, body = call_pbx(
                arguments.pbx, f"/voice/sessions/{token}/destinations", arguments.secret, None
            )
            seen["destinations_status"] = status
            seen["destinations"] = body

    kind = (seen.get("brief") or {}).get("kind", "call")
    with SESSIONS_LOCK:
        returning = token in SESSIONS
        session = SESSIONS.setdefault(token, {})
        if returning:
            seen["reattached"] = True
            seen["reattached_at"] = time.time()
            session["reattached_at"] = seen["reattached_at"]
    if kind == "consult":
        seen["consult"] = True

    # `start` is always the engine's first text frame, and its media format is authoritative: never assume
    # 8000, because this profile asks the engine to run the wire at 16 kHz over an 8 kHz call.
    sample_rate = 16000
    ptime_ms = 20
    first = read_frame(connection)
    if first and first[0] == OPCODE_TEXT:
        envelope = json.loads(first[1].decode("utf-8"))
        if envelope.get("type") == "start":
            media = envelope.get("data", {}).get("media", {})
            sample_rate = int(media.get("sampleRate", sample_rate))
            ptime_ms = int(media.get("ptime", ptime_ms))
            seen["start"] = envelope["data"]

    speaking = threading.Event()
    speaking.set()

    def speak() -> None:
        """Send a tone at the ptime clock, so the caller is audibly spoken to for the whole call."""
        samples = sample_rate * ptime_ms // 1000
        phase = 0.0
        due = time.monotonic()
        while speaking.is_set():
            payload, phase = tone(samples, sample_rate, phase)
            try:
                write_frame(connection, OPCODE_BINARY, payload)
            except OSError:
                return
            seen["audio_frames_out"] += 1
            due += ptime_ms / 1000
            time.sleep(max(0.0, due - time.monotonic()))

    voice = threading.Thread(target=speak, daemon=True)
    voice.start()

    # Listen for a moment, so the engine has really carried the caller's audio up before anything is
    # reported: a decision sent before a single frame arrived would prove nothing about the uplink.
    closed_early = listen(connection, arguments.listen_secs, seen)

    # A consult: one question, one verdict, and then the leg is the PBX's to join or hang up — either way the
    # engine takes this socket down, which is the consult's bot stream closing.
    if kind == "consult":
        if arguments.consult in ("accept", "decline") and token and arguments.pbx:
            report = (
                {"outcome": "accept"}
                if arguments.consult == "accept"
                else {"outcome": "decline", "reason": "not now"}
            )
            seen["report"] = report
            status, _ = call_pbx(
                arguments.pbx, f"/voice/sessions/{token}/report", arguments.secret, report
            )
            seen["report_status"] = status
        seen["closed_by_engine"] = closed_early or wait_for_close(
            connection, arguments.close_wait_secs, seen
        )
        speaking.clear()
        voice.join(timeout=2)
        return seen

    # A call back, when asked for: each request in turn, answered at once, and then the caller's own call carries
    # on beside the new one while it rings and is served.
    if arguments.originate and token and arguments.pbx and not returning and kind != "consult":
        with SESSIONS_LOCK:
            first = not ORIGINATE_TAKEN["taken"]
            ORIGINATE_TAKEN["taken"] = True
        if first:
            seen["originates"] = []
            for asked in json.loads(arguments.originate):
                status, body = call_pbx(
                    arguments.pbx,
                    f"/voice/sessions/{token}/originate",
                    arguments.secret,
                    asked,
                    timeout=30,
                )
                seen["originates"].append({"asked": asked, "status": status, "body": body})
            before = seen["audio_frames_in"]
            listen(connection, arguments.originate_hold_secs, seen)
            seen["audio_frames_in_after_originate"] = seen["audio_frames_in"] - before

    # Stopping the recording, when asked for: that many requests in a row, each answered at once, so a repeat
    # shows the idempotent answer beside the first. The caller's own connection makes them, after it has
    # listened, so the recording had been running while the bot was on the call.
    stop_recording_times = getattr(arguments, "stop_recording", 0)
    if stop_recording_times and token and arguments.pbx and not returning and kind != "consult":
        seen["recording_stops"] = []
        for _ in range(stop_recording_times):
            status, body = call_pbx(
                arguments.pbx,
                f"/voice/sessions/{token}/recording/stop",
                arguments.secret,
                {},
            )
            seen["recording_stops"].append({"status": status, "body": body})
        # The call goes on after the stop for this long, so the recording is the shorter of the two.
        listen(connection, getattr(arguments, "stop_recording_hold_secs", 0.0), seen)

    # Transfers, when asked for: each request in turn, held open until the PBX answers with its verdict,
    # while the tone carries on — the caller is still with the bot while the destination rings. A
    # transfer that went through hands the caller on and the engine closes this socket; one that did not
    # leaves the caller here, which the frames still arriving after the verdict prove, and the bot then
    # reports as it would have.
    if arguments.transfer and token and arguments.pbx and not returning:
        seen["transfers"] = []
        outcome: dict = {"completed": False, "closed": False, "queued": False}

        def transfer() -> None:
            for asked in json.loads(arguments.transfer):
                status, body = call_pbx(
                    arguments.pbx,
                    f"/voice/sessions/{token}/transfer",
                    arguments.secret,
                    asked,
                    timeout=arguments.transfer_timeout_secs,
                )
                seen["transfers"].append({"asked": asked, "status": status, "body": body})
                with SESSIONS_LOCK:
                    seen["verdict_at"] = time.time()
                    session["verdict_at"] = seen["verdict_at"]
                if status == 200 and (body or {}).get("outcome") == "completed":
                    outcome["completed"] = True
                    return
                # A caller placed in a queue is answered at once and the transfer settles later, with nothing
                # more for this request to wait for: this connection is the bot's no longer, and no further
                # request is made.
                if status == 200 and (body or {}).get("outcome") == "queued":
                    outcome["queued"] = True
                    return

        # The requests are held open while the destination rings, so they run beside the socket rather
        # than in front of it: the engine goes on sending the caller's audio meanwhile, and a bot that
        # stopped reading would back the socket up while the caller is still talking to it.
        asking = threading.Thread(target=transfer, daemon=True)
        asking.start()
        while asking.is_alive():
            if listen(connection, 0.5, seen):
                outcome["closed"] = True
                asking.join(timeout=arguments.transfer_timeout_secs)
                break
        if outcome["queued"]:
            # The engine took the socket down as the caller was put in the queue. The session itself stays
            # valid for as long as the caller waits, which is read by asking it something after a while.
            seen["closed_by_engine"] = outcome["closed"] or wait_for_close(
                connection, arguments.close_wait_secs, seen
            )
            probe_secs = getattr(arguments, "queued_probe_secs", 0.0)
            if probe_secs > 0:
                time.sleep(probe_secs)
                status, _ = call_pbx(
                    arguments.pbx, f"/voice/sessions/{token}/destinations", arguments.secret, None
                )
                seen["session_while_queued"] = {"status": status}
                # The state of the transfer, read by the route a bot polls: the caller is still waiting.
                status, body = call_pbx(
                    arguments.pbx, f"/voice/sessions/{token}/transfer", arguments.secret, None
                )
                seen["transfer_while_queued"] = {"status": status, "state": (body or {}).get("state")}
            poll_secs = getattr(arguments, "queued_poll_secs", 0.0)
            if poll_secs > 0:
                seen["transfer_states"] = poll_transfer_states(
                    arguments.pbx, token, arguments.secret, poll_secs
                )
            speaking.clear()
            voice.join(timeout=2)
            return seen
        completed = outcome["completed"]
        # The socket closed while the transfer was still under way and the caller was not put through: a
        # warm transfer that held the caller and gave them back. The caller is on a new connection to this
        # same session now, which carries on and reports; this one has nobody on it to report for.
        if not completed and outcome["closed"]:
            seen["given_back"] = True
            speaking.clear()
            voice.join(timeout=2)
            return seen
        if completed and outcome["closed"]:
            seen["closed_by_engine"] = True
            ask_after_transfer(arguments, token, seen)
            speaking.clear()
            voice.join(timeout=2)
            return seen
        if completed:
            # Nothing to report: the call is the destination's. Wait for the engine to take the socket
            # down, which is the bot stream closing, and say whether it did.
            seen["closed_by_engine"] = wait_for_close(connection, arguments.close_wait_secs, seen)
            ask_after_transfer(arguments, token, seen)
            speaking.clear()
            voice.join(timeout=2)
            return seen
        before = seen["audio_frames_in"]
        listen(connection, 2.0, seen)
        seen["audio_frames_in_after_transfer"] = seen["audio_frames_in"] - before

    # Report, then stop speaking, then close — in that order and never the other way round. A socket that
    # closes before the report lands is a bot that went away without answering, which is exactly how the
    # PBX reads it, and the flow would take its unavailable port instead of the decision.
    if getattr(arguments, "no_report", False):
        # A bot that is still talking when the PBX ends the conversation: it never reports, and what is read
        # is whether the engine closes the socket, which is the PBX cutting the call at its limit.
        seen["report"] = None
        seen["closed_by_engine"] = wait_for_close(connection, arguments.close_wait_secs, seen)
        speaking.clear()
        voice.join(timeout=2)
        return seen
    if arguments.fail:
        report = {"outcome": "failed", "reason": "the stub bot was told to fail"}
    elif arguments.finish:
        report = {"outcome": "finished"}
    else:
        report = {"outcome": "chose", "option": arguments.report}
    seen["report"] = report
    if token and arguments.pbx:
        status, _ = call_pbx(
            arguments.pbx, f"/voice/sessions/{token}/report", arguments.secret, report
        )
        seen["report_status"] = status

    # Keep speaking briefly after the report: the flow is deciding, and a caller who is routed to a
    # hang-up should not hear the tone stop before the call does.
    time.sleep(arguments.linger_secs)
    speaking.clear()
    voice.join(timeout=2)
    try:
        write_frame(connection, OPCODE_CLOSE, b"")
    except OSError:
        pass
    return seen


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=9001)
    parser.add_argument("--pbx", default="", help="siphon-pbx's base URL, for the brief and the report")
    parser.add_argument("--secret", default="", help="this bot's own secret")
    parser.add_argument(
        "--other-secret",
        default="",
        help="another bot's secret, tried against this bot's own live session; the status goes in the "
        "summary as other_secret_status",
    )
    parser.add_argument("--report", default="sales", help="the option to report")
    parser.add_argument("--finish", action="store_true", help="finish without naming an option")
    parser.add_argument(
        "--no-report",
        action="store_true",
        help="never report: keep talking until the PBX closes the socket at the conversation's limit",
    )
    parser.add_argument("--fail", action="store_true", help="report that the call cannot be served")
    parser.add_argument("--listen-secs", type=float, default=2.0)
    parser.add_argument("--linger-secs", type=float, default=1.0)
    parser.add_argument("--calls", type=int, default=1, help="how many calls to serve before exiting")
    parser.add_argument(
        "--transfer",
        default="",
        help="a JSON list of transfer requests to make, in order, after listening; stops at the first "
        "that completes, and otherwise reports as told",
    )
    parser.add_argument("--transfer-timeout-secs", type=float, default=240.0)
    parser.add_argument(
        "--originate",
        default="",
        help="a JSON list of requests for a new call to make, in order, after listening: each is "
        '{"destination": name} or {"number": n}, with "instructions"',
    )
    parser.add_argument(
        "--originate-hold-secs",
        type=float,
        default=8.0,
        help="how long the caller's connection goes on listening after asking for a call back, so the new call "
        "rings and is served meanwhile",
    )
    parser.add_argument(
        "--consult",
        default="accept",
        choices=["accept", "decline", "silent"],
        help="what the bot reports on a consult: the destination takes the call, will not, or never says",
    )
    parser.add_argument("--close-wait-secs", type=float, default=30.0)
    parser.add_argument(
        "--prepare",
        default="ready",
        choices=["ready", "refuse", "silent"],
        help="what the bot does when the PBX tells it about a call that is still ringing: gets ready and says "
        "so, answers 500, or takes the notice and never says it is ready",
    )
    parser.add_argument(
        "--prepare-delay-secs",
        type=float,
        default=2.0,
        help="how long the bot takes to get ready, between taking the notice and saying so",
    )
    parser.add_argument(
        "--connect",
        default="",
        help="an instance address to name in the ready callback, which the PBX checks against the bot's "
        "instance domain",
    )
    parser.add_argument(
        "--record",
        action="store_true",
        help='say {"record": true} in the ready callback, asking for the call to be recorded',
    )
    parser.add_argument(
        "--stop-recording",
        type=int,
        default=0,
        help="ask for the call's recording to be stopped this many times in a row, after listening "
        "(POST /voice/sessions/{token}/recording/stop)",
    )
    parser.add_argument(
        "--stop-recording-hold-secs",
        type=float,
        default=0.0,
        help="how long the bot goes on listening after stopping the recording, so the call outlasts it",
    )
    parser.add_argument(
        "--stop-recording-after-transfer",
        action="store_true",
        help="once a cold transfer has gone through and the socket has closed, wait, then stop the recording "
        "on the same token and try a report on it (answered as a dead session)",
    )
    parser.add_argument(
        "--destinations",
        action="store_true",
        help="read the state of the destinations the block allows after the brief "
        "(GET /voice/sessions/{token}/destinations)",
    )
    parser.add_argument("--after-transfer-wait-secs", type=float, default=2.0)
    parser.add_argument(
        "--queued-probe-secs",
        type=float,
        default=0.0,
        help="once a transfer into a queue was answered `queued`, wait this long and then read the session's "
        "destinations: the session must still be valid while the caller waits",
    )
    parser.add_argument(
        "--queued-poll-secs",
        type=float,
        default=0.0,
        help="once a transfer into a queue was answered `queued`, read the transfer's state twice a second for up "
        "to this long and record the distinct states seen (GET /voice/sessions/{token}/transfer)",
    )
    parser.add_argument("--dial", default="", help="the number a ready callback gives the flow to dial")
    parser.add_argument("--result", default="", help="a file to write what the bot saw into")
    arguments = parser.parse_args()

    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((arguments.host, arguments.port))
    listener.listen(4)
    print(f"the stub bot is listening on ws://{arguments.host}:{arguments.port}/", flush=True)

    served: list = []
    served_lock = threading.Lock()

    def serve(connection: socket.socket) -> None:
        with connection:
            try:
                summary = serve_one_call(connection, arguments)
            except (ConnectionError, OSError, ValueError) as error:
                print(f"the call could not be served: {error}", file=sys.stderr, flush=True)
                summary = {"error": str(error)}
        with served_lock:
            served.append(summary)
            print(f"served: {json.dumps(summary)}", flush=True)
            if arguments.result:
                # Written after every call, so a harness that gives up early still has what happened.
                temporary = arguments.result + ".partial"
                with open(temporary, "w", encoding="utf-8") as file:
                    json.dump(served, file)
                os.replace(temporary, arguments.result)

    # Each connection on a thread of its own: a warm transfer's consult arrives while the caller's own
    # connection is still waiting on its transfer request.
    serving = []
    for _ in range(arguments.calls):
        connection, _peer = listener.accept()
        thread = threading.Thread(target=serve, args=(connection,), daemon=True)
        thread.start()
        serving.append(thread)
    for thread in serving:
        thread.join()
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(0)
