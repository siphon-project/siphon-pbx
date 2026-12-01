#!/usr/bin/env python3
"""A translator that translates nothing, and proves both parties' audio reached it and came back.

The point of this is the *path*, which is the part that breaks: the media engine splits a connected call and
dials a WebSocket, both parties' speech arrives as interleaved stereo linear PCM (channel 0 the offerer,
channel 1 the answerer), the service reads its brief from siphon-pbx to learn which SIP party is which, and
whatever it sends back is what each party hears. None of that involves translating speech, so none of that is
here.

**What is here instead is measurement, and a tone per channel.** Every way this feature can break above the
media path looks the same from outside: the verb is accepted, the socket opens, the split starts, and the
parties hear nothing or hear each other. So this records the peak of what arrived **per channel** and sends
back a tone of its own on each (a different pitch per channel, so a party hearing the other side's tone
rather than its own would be told apart).

**`--close-after N` hangs up on the call**, which is the failure the PBX has to answer: the engine reports the
split ended with the parties still isolated and the PBX has to stop it so they hear each other again.

Reuses the RFC 6455 framing of `stub_transcriber.py` rather than a third copy of it. Standard library only.

    python3 stub_translator.py --port 9201 --pbx http://127.0.0.1:8080 --secret <the translator's secret> \
        --connections 1 --max-secs 25
"""

from __future__ import annotations

import argparse
import json
import math
import socket
import struct
import sys
import threading
import time

import stub_transcriber as framing
from stub_transcriber import (
    OPCODE_BINARY,
    OPCODE_CLOSE,
    OPCODE_PING,
    OPCODE_PONG,
    OPCODE_TEXT,
    SPEECH_PEAK,
)

# One pitch per channel, so audio that reaches the wrong party is told from audio that reaches the right one.
TONES_HZ = (440.0, 880.0)
TONE_AMPLITUDE = 0.2
FRAME_MS = 20
DEFAULT_SAMPLE_RATE = 16_000


def stereo_tone(samples: int, sample_rate: int, offset: int) -> bytes:
    """`samples` stereo frames of L16 little-endian, channel 0 at one pitch and channel 1 at the other.

    Interleaved by sample, the way the engine's own wire is: `[left[0], right[0], left[1], right[1], ...]`.
    `offset` is how many samples came before, so the tone is continuous across frames.
    """
    values: list[int] = []
    for index in range(samples):
        for hertz in TONES_HZ:
            angle = 2 * math.pi * hertz * (offset + index) / sample_rate
            values.append(int(TONE_AMPLITUDE * 32767 * math.sin(angle)))
    return struct.pack(f"<{len(values)}h", *values)


def serve_one_connection(connection: socket.socket, arguments: argparse.Namespace) -> dict:
    """Serve one split stream until it ends, and say what arrived on it and what was read first."""
    seen: dict = {
        "frames": 0,
        "sent_frames": 0,
        "bytes": 0,
        "channels": 0,
        "sample_rate": 0,
        "peaks": [0, 0],
        "start": None,
        "closed_by": "",
    }
    target = framing.handshake(connection)
    parameters = framing.session_parameters(target)
    seen["target"] = target
    seen["call_id"] = parameters.get("call", "")
    seen["session"] = parameters.get("session", "")

    # The brief, which is what says which SIP party is on which channel. The engine's `start` frame names
    # only an offerer and an answerer; the PBX holds the answer to this request until it knows (up to 2 s).
    if seen["session"] and arguments.pbx:
        status, brief = framing.call_pbx(
            arguments.pbx, f"/translation/sessions/{seen['session']}", arguments.secret, None
        )
        seen["brief_status"] = status
        seen["brief"] = brief
        if arguments.wrong_secret:
            wrong, _ = framing.call_pbx(
                arguments.pbx,
                f"/translation/sessions/{seen['session']}",
                arguments.wrong_secret,
                None,
            )
            seen["wrong_secret_status"] = wrong

    first = framing.read_frame(connection)
    if first and first[0] == OPCODE_TEXT:
        envelope = json.loads(first[1].decode("utf-8"))
        if envelope.get("type") == "start":
            data = envelope.get("data", {})
            media = data.get("media", {})
            seen["start"] = data
            seen["channels"] = int(media.get("channels", 2))
            seen["sample_rate"] = int(media.get("sampleRate", DEFAULT_SAMPLE_RATE))
    channels = max(1, seen["channels"] or 2)
    sample_rate = seen["sample_rate"] or DEFAULT_SAMPLE_RATE
    found = [0] * channels

    stop = threading.Event()
    write_lock = threading.Lock()

    def send_tones() -> None:
        samples = sample_rate * FRAME_MS // 1000
        offset = 0
        started = time.monotonic()
        sent = 0
        while not stop.is_set():
            frame = stereo_tone(samples, sample_rate, offset)
            try:
                with write_lock:
                    framing.write_frame(connection, OPCODE_BINARY, frame)
            except OSError:
                return
            sent += 1
            seen["sent_frames"] = sent
            offset += samples
            # Paced against the wall clock rather than by sleeping a fixed step, so the tone does not drift
            # slow and a split carrying it for ten seconds sends ten seconds of it.
            wait = started + sent * FRAME_MS / 1000 - time.monotonic()
            if wait > 0:
                stop.wait(wait)

    sender = threading.Thread(target=send_tones, daemon=True)
    sender.start()
    began = time.monotonic()
    deadline = began + arguments.max_secs
    while time.monotonic() < deadline:
        if arguments.close_after and time.monotonic() - began >= arguments.close_after:
            seen["closed_by"] = "the translator"
            break
        connection.settimeout(0.5)
        try:
            frame = framing.read_frame(connection)
        except (TimeoutError, socket.timeout):
            continue
        except OSError:
            seen["closed_by"] = seen["closed_by"] or "the engine"
            break
        if frame is None:
            seen["closed_by"] = "the engine"
            break
        opcode, payload = frame
        if opcode == OPCODE_BINARY:
            seen["frames"] += 1
            seen["bytes"] += len(payload)
            for channel, peak in enumerate(framing.peaks(payload, channels)):
                if peak > found[channel]:
                    found[channel] = peak
        elif opcode == OPCODE_PING:
            with write_lock:
                framing.write_frame(connection, OPCODE_PONG, payload)
        elif opcode == OPCODE_CLOSE:
            seen["closed_by"] = "the engine"
            break
    stop.set()
    sender.join(timeout=2)
    seen["peaks"] = found
    seen["spoke"] = [peak >= SPEECH_PEAK for peak in found]
    try:
        with write_lock:
            framing.write_frame(connection, OPCODE_CLOSE, b"")
    except OSError:
        pass
    return seen


def serve_streams(listener: socket.socket, arguments: argparse.Namespace, serve) -> list[dict]:
    """Accept up to `--connections` split streams and serve each on a thread of its own, in the order accepted.

    **Concurrently, because the calls it serves are.** A translator serving two calls at once is the case a cap
    on translated calls is about: a second stream that waited for the first to end would be dialled by the
    engine and not answered until the first call was over, which reads as the second call failing to split.
    """
    listener.settimeout(arguments.accept_secs)
    streams: list[dict] = []
    workers: list[threading.Thread] = []

    def serve_into(connection: socket.socket, slot: int) -> None:
        with connection:
            try:
                streams[slot] = serve(connection, arguments)
            except (ConnectionError, OSError, ValueError) as error:
                print(f"a split stream could not be served: {error}", file=sys.stderr, flush=True)
                streams[slot] = {"error": str(error)}
        print(f"stream: {json.dumps(streams[slot])}", flush=True)

    for _ in range(arguments.connections):
        try:
            connection, _peer = listener.accept()
        except (TimeoutError, socket.timeout):
            print(
                f"no further stream arrived within {arguments.accept_secs}s; "
                f"{len(streams)} of {arguments.connections} served",
                file=sys.stderr,
                flush=True,
            )
            break
        streams.append({})
        worker = threading.Thread(target=serve_into, args=(connection, len(streams) - 1), daemon=True)
        worker.start()
        workers.append(worker)
    for worker in workers:
        worker.join()
    return streams


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=9201)
    parser.add_argument("--pbx", default="", help="siphon-pbx's base URL, for the brief")
    parser.add_argument("--secret", default="", help="this translator's own secret")
    parser.add_argument("--wrong-secret", default="", help="tried against the live session; its status is reported")
    parser.add_argument("--connections", type=int, default=1, help="how many split streams to serve")
    parser.add_argument("--max-secs", type=float, default=30.0, help="how long one stream may run")
    parser.add_argument(
        "--close-after",
        type=float,
        default=0.0,
        help="hang up on the call this many seconds after the stream starts (0 never does)",
    )
    parser.add_argument("--accept-secs", type=float, default=25.0)
    arguments = parser.parse_args()

    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((arguments.host, arguments.port))
    listener.listen(4)
    print(f"the stub translator is listening on ws://{arguments.host}:{arguments.port}/", flush=True)
    streams = serve_streams(listener, arguments, serve_one_connection)
    print(f"summary: {json.dumps({'streams': streams})}", flush=True)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except KeyboardInterrupt:
        sys.exit(0)
