"""The stub bot's half of a transfer: it reads the PBX's answer, a refusal's reason included.

The e2e step asserts on what the stub says it was answered, so the stub dropping a refusal's body would make
every `403 {reason}` there read as a 403 with no reason, and the reasons are the assertion.
"""

import json
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer

import stub_bot


class _Pbx(BaseHTTPRequestHandler):
    """Answers a transfer by what it asked for: `support` is put through, anything else refused."""

    asked: list = []

    def do_POST(self) -> None:  # noqa: N802 - the name http.server calls
        length = int(self.headers.get("content-length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        _Pbx.asked.append((self.path, self.headers.get("authorization"), body))
        if body.get("destination") == "support":
            status, answer = 200, {"outcome": "completed"}
        else:
            status, answer = 403, {"reason": "unknown_destination", "message": "not listed"}
        raw = json.dumps(answer).encode("utf-8")
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, *_arguments) -> None:
        pass


class TransferAnswers(unittest.TestCase):
    def setUp(self) -> None:
        _Pbx.asked = []
        self.server = HTTPServer(("127.0.0.1", 0), _Pbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def test_a_refusal_is_read_with_its_reason_and_a_verdict_with_its_outcome(self) -> None:
        refused = stub_bot.call_pbx(
            self.base, "/voice/sessions/t/transfer", "secret", {"destination": "billing", "mode": "cold"}
        )
        self.assertEqual(refused, (403, {"reason": "unknown_destination", "message": "not listed"}))
        # The control: a transfer that is put through is read as its outcome, by the same function.
        settled = stub_bot.call_pbx(
            self.base, "/voice/sessions/t/transfer", "secret", {"destination": "support", "mode": "cold"}
        )
        self.assertEqual(settled, (200, {"outcome": "completed"}))
        # The secret went as a bearer credential, never in the address.
        self.assertTrue(all(auth == "Bearer secret" for _, auth, _ in _Pbx.asked))
        self.assertTrue(all("secret" not in path for path, _, _ in _Pbx.asked))


if __name__ == "__main__":
    unittest.main()
