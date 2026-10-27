"""The stub bot's half of a transfer: it reads the PBX's answer, a refusal's reason included.

The e2e step asserts on what the stub says it was answered, so the stub dropping a refusal's body would make
every `403 {reason}` there read as a 403 with no reason, and the reasons are the assertion.
"""

import argparse
import json
import socket
import struct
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


class _Engine:
    """The engine's half of one bot connection: the upgrade, a `start` frame, then close when told."""

    def __init__(self, token: str) -> None:
        self.ours, self.theirs = socket.socketpair()
        self.ours.sendall(
            f"GET /stream?call=c1&session={token} HTTP/1.1\r\nHost: bot\r\n"
            "Upgrade: websocket\r\nConnection: Upgrade\r\n"
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n".encode("ascii")
        )
        threading.Thread(target=self._start, daemon=True).start()

    def _start(self) -> None:
        # After the upgrade is answered, as an engine does: a frame sent with the request would be read as part
        # of the handshake.
        answer = b""
        while b"\r\n\r\n" not in answer:
            chunk = self.ours.recv(4096)
            if not chunk:
                return
            answer += chunk
        start = json.dumps({"type": "start", "data": {"media": {"sampleRate": 8000, "ptime": 20}}})
        self.ours.sendall(self._masked(0x1, start.encode("utf-8")))

    @staticmethod
    def _masked(opcode: int, payload: bytes) -> bytes:
        mask = b"\x01\x02\x03\x04"
        header = bytes([0x80 | opcode, 0x80 | len(payload)])
        return header + mask + bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))

    def close(self) -> None:
        try:
            self.ours.sendall(self._masked(0x8, b""))
        except OSError:
            pass


class _ConsultPbx(BaseHTTPRequestHandler):
    """A PBX holding one consult session: its brief says so, and every report is kept."""

    reports: list = []

    def do_GET(self) -> None:  # noqa: N802 - the name http.server calls
        self._answer(200, {"kind": "consult", "summary": "wants to change an order", "options": []})

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        _ConsultPbx.reports.append((self.path, json.loads(self.rfile.read(length) or b"{}")))
        self.send_response(204)
        self.end_headers()

    def _answer(self, status: int, body: dict) -> None:
        raw = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, *_arguments) -> None:
        pass


class ConsultVerdict(unittest.TestCase):
    def setUp(self) -> None:
        _ConsultPbx.reports = []
        stub_bot.SESSIONS.clear()
        self.server = HTTPServer(("127.0.0.1", 0), _ConsultPbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _arguments(self, consult: str) -> argparse.Namespace:
        return argparse.Namespace(
            pbx=self.base, secret="secret", other_secret="", listen_secs=0.2, linger_secs=0.1,
            transfer="", transfer_timeout_secs=5.0, close_wait_secs=2.0, consult=consult,
            fail=False, finish=True, report="sales",
        )

    def _serve(self, token: str, consult: str) -> dict:
        engine = _Engine(token)
        closer = threading.Timer(0.6, engine.close)
        closer.start()
        try:
            return stub_bot.serve_one_call(engine.theirs, self._arguments(consult))
        finally:
            closer.cancel()
            engine.theirs.close()
            engine.ours.close()

    def test_a_consult_reports_its_verdict_and_never_a_choice(self) -> None:
        seen = self._serve("consult-1", "accept")
        self.assertTrue(seen["consult"])
        self.assertEqual(seen["report"], {"outcome": "accept"})
        self.assertEqual(_ConsultPbx.reports, [("/voice/sessions/consult-1/report", {"outcome": "accept"})])
        self.assertTrue(seen["closed_by_engine"])
        # The control: told to decline, the same consult declines.
        seen = self._serve("consult-2", "decline")
        self.assertEqual(seen["report"]["outcome"], "decline")

    def test_a_silent_consult_reports_nothing(self) -> None:
        seen = self._serve("consult-3", "silent")
        self.assertIsNone(seen["report"])
        self.assertEqual(_ConsultPbx.reports, [])

    def test_a_second_connection_on_a_session_is_the_caller_given_back(self) -> None:
        first = self._serve("consult-4", "silent")
        self.assertNotIn("reattached", first)
        again = self._serve("consult-4", "silent")
        self.assertTrue(again["reattached"])


if __name__ == "__main__":
    unittest.main()
