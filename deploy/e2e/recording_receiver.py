#!/usr/bin/env python3
"""A receiver for recorded calls: it checks everything the PBX promises about an upload, and says what it saw.

siphon-pbx sends each recorded call, after it has ended, as ONE signed `multipart/form-data` POST: a
`metadata` part (JSON) and then `audio_1`..`audio_n`. This is what a receiver of those has to do, so the
harness exercises a real receiver rather than a mock that accepts anything:

  * `Authorization: Bearer <token>` is the token the organisation (or operator) gave;
  * `X-Siphon-Timestamp` is Unix seconds and not stale (here: within five minutes);
  * `X-Siphon-Signature` is the lowercase hex of HMAC-SHA256(secret, timestamp + "." + body), the key being
    the signing secret exactly as shown;
  * the body parses as multipart, with `metadata` first.

It answers 200 only when all of that holds (and `--fail-first` is spent), 401 for a wrong token, 400 for a
stale timestamp or a signature that does not verify, and 422 for a body it cannot read. Every request is
appended to `<out>/received.jsonl` with each check's verdict, and each audio part is written to
`<out>/<call_id>-<field>.<ext>` so the harness can decode it with ffmpeg, which shares no code with
siphon-rtp's writer.

Standard library only, on purpose: nothing in this repo pip-installs anything.

    python3 recording_receiver.py --host 127.0.0.1 --port 9300 --token T --secret S --out /out
"""

from __future__ import annotations

import argparse
import email.parser
import email.policy
import hashlib
import hmac
import json
import os
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# How old a timestamp may be, in seconds, before a receiver should refuse it as a replay.
MAX_SKEW_SECONDS = 300


def signature(secret: str, timestamp: str, body: bytes) -> str:
    """The lowercase hex HMAC-SHA256 of `timestamp + "." + body`, keyed by the secret as shown."""
    return hmac.new(secret.encode(), timestamp.encode() + b"." + body, hashlib.sha256).hexdigest()


def verify(headers, body: bytes, token: str, secret: str, now: float) -> dict:
    """Each check of an upload, as a verdict, without deciding what to answer."""
    timestamp = headers.get("X-Siphon-Timestamp", "")
    try:
        age = abs(now - int(timestamp))
        timestamp_ok = age <= MAX_SKEW_SECONDS
    except ValueError:
        timestamp_ok = False
    presented = headers.get("X-Siphon-Signature", "")
    return {
        "bearer_ok": hmac.compare_digest(headers.get("Authorization", ""), f"Bearer {token}"),
        "timestamp_ok": timestamp_ok,
        "signature_ok": hmac.compare_digest(presented, signature(secret, timestamp, body)),
    }


def parse_form(content_type: str, body: bytes) -> list[dict]:
    """The parts of a multipart body, by Python's `email` parser: name, filename, type and bytes."""
    message = email.parser.BytesParser(policy=email.policy.HTTP).parsebytes(
        b"Content-Type: " + content_type.encode() + b"\r\n\r\n" + body
    )
    if not message.is_multipart() or message.defects:
        raise ValueError(f"not a clean multipart body: {message.defects}")
    return [
        {
            "name": part.get_param("name", header="content-disposition"),
            "filename": part.get_filename(),
            "content_type": part.get_content_type(),
            "data": part.get_payload(decode=True),
        }
        for part in message.iter_parts()
    ]


class Receiver:
    """The state of one run: what to expect, what has arrived and how many failures are still owed."""

    def __init__(self, token: str, secret: str, out: str, fail_first: int) -> None:
        self.token = token
        self.secret = secret
        self.out = out
        self.owed_failures = fail_first
        self.lock = threading.Lock()
        self.count = 0

    def handle(self, headers, body: bytes, now: float) -> tuple[int, dict]:
        """Decide the answer and the record of one upload."""
        verdict = verify(headers, body, self.token, self.secret, now)
        record: dict = dict(verdict)
        status = 200
        try:
            parts = parse_form(headers.get("Content-Type", ""), body)
        except ValueError as error:
            parts = []
            record["error"] = str(error)
            status = 422
        record["parts"] = [
            {key: part[key] for key in ("name", "filename", "content_type")} | {"bytes": len(part["data"])}
            for part in parts
        ]
        if parts:
            record["first_part"] = parts[0]["name"]
            try:
                metadata = json.loads(parts[0]["data"])
                record["metadata"] = metadata
                record["call_id"] = metadata.get("call_id")
            except (ValueError, TypeError):
                record["error"] = "the first part is not JSON"
                status = 422
        if not verdict["bearer_ok"]:
            status = 401
        elif not (verdict["timestamp_ok"] and verdict["signature_ok"]):
            status = 400
        with self.lock:
            if status == 200 and self.owed_failures > 0:
                self.owed_failures -= 1
                status = 503
                record["injected_failure"] = True
            self.count += 1
            record["n"] = self.count
            record["status"] = status
            if status == 200:
                self.store(record, parts)
            with open(os.path.join(self.out, "received.jsonl"), "a", encoding="utf-8") as log:
                log.write(json.dumps(record) + "\n")
        return status, record

    def store(self, record: dict, parts: list[dict]) -> None:
        """Keep an accepted upload's audio where the harness can decode it."""
        call = record.get("call_id") or f"upload-{record['n']}"
        for part in parts[1:]:
            extension = "opus" if part["content_type"] == "audio/ogg" else "wav"
            path = os.path.join(self.out, f"{call}-{part['name']}.{extension}")
            with open(path, "wb") as audio:
                audio.write(part["data"])


def make_handler(receiver: Receiver):
    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:  # noqa: N802 (the name http.server calls)
            length = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(length)
            status, record = receiver.handle(self.headers, body, time.time())
            reply = json.dumps({"status": status}).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(reply)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(reply)
            print(f"received: {json.dumps({k: v for k, v in record.items() if k != 'metadata'})}", flush=True)

        def log_message(self, *_arguments) -> None:  # the access log is not what the harness reads
            return

    return Handler


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--token", required=True)
    parser.add_argument("--secret", required=True, help="the signing secret, as the PBX showed it")
    parser.add_argument("--out", required=True, help="a directory for received.jsonl and the audio")
    parser.add_argument(
        "--fail-first",
        type=int,
        default=0,
        help="answer 503 to the first N uploads that would otherwise be accepted",
    )
    arguments = parser.parse_args()
    os.makedirs(arguments.out, exist_ok=True)
    receiver = Receiver(arguments.token, arguments.secret, arguments.out, arguments.fail_first)
    server = ThreadingHTTPServer((arguments.host, arguments.port), make_handler(receiver))
    print(f"recording receiver is listening on {arguments.host}:{arguments.port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
