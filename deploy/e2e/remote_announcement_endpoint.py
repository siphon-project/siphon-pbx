#!/usr/bin/env python3
"""An announcement endpoint for the end-to-end run: it answers the PBX's POST over HTTPS and logs what it was sent.

siphon-pbx's remote announcement block asks an endpoint for its audio with one request per call:
`POST <url>`, `Content-Type: application/json`, `Authorization: Bearer <token>` when the endpoint has a token,
and the body `{"call_id": "<SIP Call-ID>", "context": {..}}`. This is what a real endpoint has to do with
that, so the harness exercises a receiver that checks the request rather than one that accepts anything:

  * `POST /audio` answers 200 with the WAV file given with `--wav`, but only for a request that carries the
    bearer token given with `--token` (401 otherwise) and a JSON body naming a `call_id` (400 otherwise);
  * `POST /broken` answers 500, which is how a failing endpoint looks to the block (its `unavailable` port);
  * anything else is a 404.

Every request is appended to `<out>/requests.jsonl` as one JSON object with the path, the verdict of each
check, the status it was answered with and the body as the PBX sent it, so the harness can read what the PBX
really put on the wire (the call id, the organisation, the number called) rather than what it meant to.

Standard library only, on purpose: nothing in this repo pip-installs anything.

    python3 remote_announcement_endpoint.py --host 127.0.0.1 --port 9400 --cert c.pem --key k.pem \
        --wav a.wav --token T --out /out
"""

from __future__ import annotations

import argparse
import hmac
import json
import ssl
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# The largest body this endpoint reads. The PBX's brief is a few hundred bytes; anything near this is a fault.
MAX_BODY = 1 << 20


def answer(path: str, headers, body: bytes, token: str, wav: bytes) -> tuple[int, str, bytes, dict]:
    """What to answer a POST with, and the record of it: (status, content type, body, log record)."""
    try:
        parsed = json.loads(body.decode("utf-8")) if body else None
    except (UnicodeDecodeError, ValueError):
        parsed = None
    bearer_ok = hmac.compare_digest(headers.get("Authorization", ""), f"Bearer {token}")
    json_ok = headers.get("Content-Type", "").split(";")[0].strip().lower() == "application/json"
    named_a_call = isinstance(parsed, dict) and isinstance(parsed.get("call_id"), str) and bool(parsed["call_id"])
    if path == "/audio":
        if not bearer_ok:
            status, kind, payload = 401, "text/plain", b"a bearer token is required"
        elif not (json_ok and named_a_call):
            status, kind, payload = 400, "text/plain", b"a JSON body naming a call_id is required"
        else:
            status, kind, payload = 200, "audio/wav", wav
    elif path == "/broken":
        status, kind, payload = 500, "text/plain", b"this endpoint is broken on purpose"
    else:
        status, kind, payload = 404, "text/plain", b"no such endpoint"
    record = {
        "path": path,
        "bearer_ok": bearer_ok,
        "json_ok": json_ok,
        "status": status,
        "body": parsed,
    }
    return status, kind, payload, record


def make_handler(token: str, wav: bytes, log_path: str):
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:  # noqa: N802 - the name http.server calls
            length = min(int(self.headers.get("Content-Length", "0") or 0), MAX_BODY)
            body = self.rfile.read(length) if length else b""
            status, kind, payload, record = answer(self.path, self.headers, body, token, wav)
            with lock, open(log_path, "a", encoding="utf-8") as log:
                log.write(json.dumps(record, sort_keys=True) + "\n")
            self.send_response(status)
            self.send_header("Content-Type", kind)
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, *_arguments) -> None:
            pass

    return Handler


def serve(host: str, port: int, cert: str, key: str, wav: bytes, token: str, out: str) -> ThreadingHTTPServer:
    server = ThreadingHTTPServer((host, port), make_handler(token, wav, f"{out}/requests.jsonl"))
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)
    server.socket = context.wrap_socket(server.socket, server_side=True)
    return server


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--cert", required=True)
    parser.add_argument("--key", required=True)
    parser.add_argument("--wav", required=True)
    parser.add_argument("--token", required=True)
    parser.add_argument("--out", required=True)
    arguments = parser.parse_args()
    with open(arguments.wav, "rb") as handle:
        wav = handle.read()
    server = serve(arguments.host, arguments.port, arguments.cert, arguments.key, wav, arguments.token, arguments.out)
    print(f"announcement endpoint is listening on {arguments.host}:{arguments.port}", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
