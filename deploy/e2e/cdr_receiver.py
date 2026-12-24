#!/usr/bin/env python3
"""A receiver for call detail records: it checks everything the PBX promises about a delivery, and says what it saw.

siphon-pbx POSTs each frozen call detail record as `application/json`, once per receiver, signed. This is what a
receiver of those has to do, so the harness exercises a real receiver rather than a mock that accepts anything:

  * `Authorization: Bearer <token>` is the token the operator (or organisation) gave;
  * `X-Siphon-Event` is `cdr`;
  * `X-Siphon-Timestamp` is Unix seconds and not stale (here: within five minutes);
  * `X-Siphon-Signature` is the lowercase hex of HMAC-SHA256(secret, timestamp + "." + body), the key being the
    signing secret exactly as shown, over the bytes exactly as sent;
  * the body is a JSON object with a `cdr_id`, which is what a receiver dedupes on: delivery is at least once.

It answers 200 only when all of that holds (and `--fail-first` is spent), 401 for a wrong token, 400 for a stale
timestamp, a signature that does not verify or a wrong event, and 422 for a body it cannot read. Every request is
appended to `<out>/received.jsonl` with each check's verdict.

Standard library only, on purpose: nothing in this repo pip-installs anything.

    python3 cdr_receiver.py --host 127.0.0.1 --port 9301 --token T --secret S --out /out
"""

from __future__ import annotations

import argparse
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
    """Each check of a delivery, as a verdict, without deciding what to answer."""
    timestamp = headers.get("X-Siphon-Timestamp", "")
    try:
        timestamp_ok = abs(now - int(timestamp)) <= MAX_SKEW_SECONDS
    except ValueError:
        timestamp_ok = False
    return {
        "bearer_ok": hmac.compare_digest(headers.get("Authorization", ""), f"Bearer {token}"),
        "event_ok": headers.get("X-Siphon-Event", "") == "cdr",
        "content_type_ok": headers.get("Content-Type", "") == "application/json",
        "timestamp_ok": timestamp_ok,
        "signature_ok": hmac.compare_digest(
            headers.get("X-Siphon-Signature", ""), signature(secret, timestamp, body)
        ),
    }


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
        """Decide the answer and the record of one delivery."""
        record: dict = dict(verify(headers, body, self.token, self.secret, now))
        status = 200
        try:
            document = json.loads(body)
            if not isinstance(document, dict) or not document.get("cdr_id"):
                raise ValueError("not an object with a cdr_id")
            organisation = document.get("organisation") or {}
            record.update(
                cdr_id=document["cdr_id"],
                call_id=document.get("call_id"),
                sip_call_id=document.get("sip_call_id"),
                disposition=document.get("disposition"),
                external_ref=organisation.get("external_ref"),
                # How each queue wait ended, as delivered; absent (None) for a call that joined no queue.
                queues=document.get("queues"),
            )
        except ValueError as error:
            record["error"] = str(error)
            status = 422
        if not record["bearer_ok"]:
            status = 401
        elif not (
            record["timestamp_ok"]
            and record["signature_ok"]
            and record["event_ok"]
            and record["content_type_ok"]
        ):
            status = 400
        with self.lock:
            if status == 200 and self.owed_failures > 0:
                self.owed_failures -= 1
                status = 503
                record["injected_failure"] = True
            self.count += 1
            record["n"] = self.count
            record["status"] = status
            with open(os.path.join(self.out, "received.jsonl"), "a", encoding="utf-8") as log:
                log.write(json.dumps(record) + "\n")
        return status, record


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
            print(f"received: {json.dumps(record)}", flush=True)

        def log_message(self, *_arguments) -> None:  # the access log is not what the harness reads
            return

    return Handler


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--token", required=True)
    parser.add_argument("--secret", required=True, help="the signing secret, as the PBX showed it")
    parser.add_argument("--out", required=True, help="a directory for received.jsonl")
    parser.add_argument(
        "--fail-first",
        type=int,
        default=0,
        help="answer 503 to the first N deliveries that would otherwise be accepted",
    )
    arguments = parser.parse_args()
    os.makedirs(arguments.out, exist_ok=True)
    receiver = Receiver(arguments.token, arguments.secret, arguments.out, arguments.fail_first)
    server = ThreadingHTTPServer((arguments.host, arguments.port), make_handler(receiver))
    print(f"cdr receiver is listening on {arguments.host}:{arguments.port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
