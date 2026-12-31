"""The stub bot's half of a transfer: it reads the PBX's answer, a refusal's reason included.

The e2e step asserts on what the stub says it was answered, so the stub dropping a refusal's body would make
every `403 {reason}` there read as a 403 with no reason, and the reasons are the assertion.
"""

import argparse
import hashlib
import hmac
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

    def __init__(self, token: str, metadata: dict | None = None) -> None:
        self.metadata = metadata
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
        data: dict = {"media": {"sampleRate": 8000, "ptime": 20}}
        if self.metadata is not None:
            data["metadata"] = self.metadata
        start = json.dumps({"type": "start", "data": data})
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


class EngineControlMessages(unittest.TestCase):
    """What the engine sends a bot as text, after `start`: counted by type, and a key press read for its digit."""

    def _listen(self, *frames: tuple[int, bytes]) -> dict:
        ours, theirs = socket.socketpair()
        try:
            for opcode, payload in frames:
                ours.sendall(_Engine._masked(opcode, payload))
            seen: dict = {"audio_frames_in": 0, "events": {}}
            stub_bot.listen(theirs, 0.3, seen)
            return seen
        finally:
            theirs.close()
            ours.close()

    def test_a_key_press_is_recorded_with_its_digit_and_the_audio_around_it_still_counts(self) -> None:
        press = json.dumps(
            {"type": "dtmf", "data": {"streamId": "s1", "digit": "1", "track": "inbound", "durationMs": 120}}
        ).encode("utf-8")
        seen = self._listen((0x2, b"\x00\x00" * 40), (0x1, press), (0x2, b"\x00\x00" * 40))
        self.assertEqual(seen["digits"], ["1"])
        self.assertEqual(seen["events"], {"dtmf": 1})
        # The frames on either side of the press were still read as audio: a text frame did not end the read.
        self.assertEqual(seen["audio_frames_in"], 2)

    def test_a_control_message_that_is_not_a_key_press_records_no_digit(self) -> None:
        # The control for the test above: the same read, a different message type, no digit.
        seen = self._listen((0x1, json.dumps({"type": "speech_started", "data": {}}).encode("utf-8")))
        self.assertNotIn("digits", seen)
        self.assertEqual(seen["events"], {"speech_started": 1})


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
            fail=False, finish=True, report="sales", originate="", originate_hold_secs=0.2,
        )

    def _serve(self, token: str, consult: str, metadata: dict | None = None) -> dict:
        engine = _Engine(token, metadata)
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

    def test_a_hand_backs_start_frame_metadata_is_recorded_and_a_first_attach_has_none(self) -> None:
        first = self._serve("breakout-1", "silent")
        self.assertNotIn("metadata", first["start"])
        # The caller left a queue by its breakout key and is back on the same session: the `start` frame says why.
        again = self._serve("breakout-1", "silent", {"resumed": "breakout"})
        self.assertTrue(again["reattached"])
        self.assertEqual(again["start"]["metadata"], {"resumed": "breakout"})

    def test_a_second_connection_on_a_session_is_the_caller_given_back(self) -> None:
        first = self._serve("consult-4", "silent")
        self.assertNotIn("reattached", first)
        again = self._serve("consult-4", "silent")
        self.assertTrue(again["reattached"])


class _OriginatePbx(BaseHTTPRequestHandler):
    """A PBX holding one caller's session: it places a call back to `sales` and refuses anything else."""

    asked: list = []

    def do_GET(self) -> None:  # noqa: N802 - the name http.server calls
        self._answer(200, {"kind": "call", "options": []})

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        _OriginatePbx.asked.append((self.path, self.headers.get("authorization"), body))
        if self.path.endswith("/originate"):
            if body.get("destination") == "sales":
                self._answer(202, {"placed": "11111111-2222-4333-8444-555555555555"})
            else:
                self._answer(403, {"refused": "unknown_destination", "message": "not listed"})
        else:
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


class OriginateRequests(unittest.TestCase):
    """The stub's half of a call back: what it asks for, what it is answered, and who asks."""

    def setUp(self) -> None:
        _OriginatePbx.asked = []
        stub_bot.SESSIONS.clear()
        stub_bot.ORIGINATE_TAKEN["taken"] = False
        self.server = HTTPServer(("127.0.0.1", 0), _OriginatePbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _serve(self, token: str, originate: str) -> dict:
        arguments = argparse.Namespace(
            pbx=self.base, secret="secret", other_secret="", listen_secs=0.2, linger_secs=0.1,
            transfer="", transfer_timeout_secs=5.0, close_wait_secs=2.0, consult="accept",
            fail=False, finish=True, report="sales", originate=originate, originate_hold_secs=0.2,
        )
        engine = _Engine(token)
        closer = threading.Timer(1.5, engine.close)
        closer.start()
        try:
            return stub_bot.serve_one_call(engine.theirs, arguments)
        finally:
            closer.cancel()
            engine.theirs.close()
            engine.ours.close()

    def test_the_first_caller_asks_in_order_and_reads_each_answer_with_its_reason(self) -> None:
        asked = [
            {"destination": "sales", "instructions": "Call them back."},
            {"destination": "billing"},
        ]
        seen = self._serve("origin-1", json.dumps(asked))
        self.assertEqual(
            [(entry["status"], entry["body"]) for entry in seen["originates"]],
            [
                (202, {"placed": "11111111-2222-4333-8444-555555555555"}),
                (403, {"refused": "unknown_destination", "message": "not listed"}),
            ],
        )
        self.assertEqual([entry["asked"] for entry in seen["originates"]], asked)
        posts = [(path, auth) for path, auth, _ in _OriginatePbx.asked if path.endswith("/originate")]
        self.assertEqual(posts, [("/voice/sessions/origin-1/originate", "Bearer secret")] * 2)
        # And it went on to report as told.
        self.assertEqual(seen["report"], {"outcome": "finished"})

    def test_the_call_it_asked_for_does_not_ask_again(self) -> None:
        asked = json.dumps([{"destination": "sales"}])
        self._serve("origin-2", asked)
        callback = self._serve("origin-3", asked)
        # The control is the first, above: the second connection on the same bot asks for nothing.
        self.assertNotIn("originates", callback)
        self.assertEqual(
            [path for path, _, _ in _OriginatePbx.asked if path.endswith("/originate")],
            ["/voice/sessions/origin-2/originate"],
        )


class _RecordingPbx(BaseHTTPRequestHandler):
    """A PBX holding one recorded call: the first request to stop it stops it, a repeat finds it stopped."""

    stops: list = []

    def do_GET(self) -> None:  # noqa: N802 - the name http.server calls
        self._answer(200, {"kind": "call", "options": []})

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        self.rfile.read(length)
        if self.path.endswith("/recording/stop"):
            _RecordingPbx.stops.append((self.path, self.headers.get("authorization")))
            if len(_RecordingPbx.stops) == 1:
                self._answer(200, {"stopped": True})
            else:
                self._answer(200, {"stopped": False, "reason": "already_stopped"})
        else:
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


class StopRecordingRequests(unittest.TestCase):
    """The stub's half of stopping a recording: who asks, how many times, and what it is answered."""

    def setUp(self) -> None:
        _RecordingPbx.stops = []
        stub_bot.SESSIONS.clear()
        self.server = HTTPServer(("127.0.0.1", 0), _RecordingPbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _serve(self, token: str, times: int) -> dict:
        arguments = argparse.Namespace(
            pbx=self.base, secret="secret", other_secret="", listen_secs=0.2, linger_secs=0.1,
            transfer="", transfer_timeout_secs=5.0, close_wait_secs=2.0, consult="accept",
            fail=False, finish=True, report="sales", originate="", originate_hold_secs=0.2,
            stop_recording=times,
        )
        engine = _Engine(token)
        closer = threading.Timer(1.0, engine.close)
        closer.start()
        try:
            return stub_bot.serve_one_call(engine.theirs, arguments)
        finally:
            closer.cancel()
            engine.theirs.close()
            engine.ours.close()

    def test_the_bot_asks_as_often_as_told_and_reads_each_answer(self) -> None:
        seen = self._serve("record-1", 2)
        self.assertEqual(
            [(entry["status"], entry["body"]) for entry in seen["recording_stops"]],
            [
                (200, {"stopped": True}),
                (200, {"stopped": False, "reason": "already_stopped"}),
            ],
        )
        self.assertEqual(
            _RecordingPbx.stops,
            [("/voice/sessions/record-1/recording/stop", "Bearer secret")] * 2,
        )
        # And it went on to report as told.
        self.assertEqual(seen["report"], {"outcome": "finished"})

    def test_a_bot_not_told_to_stop_the_recording_asks_for_nothing(self) -> None:
        seen = self._serve("record-2", 0)
        self.assertNotIn("recording_stops", seen)
        self.assertEqual(_RecordingPbx.stops, [])


class _DestinationsPbx(BaseHTTPRequestHandler):
    """A PBX that answers the destinations of a session, and records who asked."""

    asked: list = []

    def do_GET(self) -> None:  # noqa: N802 - the name http.server calls
        if self.path.endswith("/destinations"):
            _DestinationsPbx.asked.append((self.path, self.headers.get("authorization")))
            self._answer(
                200,
                {
                    "destinations": [{"name": "desk", "kind": "extension", "state": "available"}],
                    "partial": False,
                },
            )
        else:
            self._answer(200, {"kind": "call", "options": []})

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        self.rfile.read(length)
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


class DestinationStates(unittest.TestCase):
    """The stub's read of its destinations: only when told to, with its own secret, and recorded."""

    def setUp(self) -> None:
        _DestinationsPbx.asked = []
        stub_bot.SESSIONS.clear()
        self.server = HTTPServer(("127.0.0.1", 0), _DestinationsPbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _serve(self, token: str, destinations: bool) -> dict:
        arguments = argparse.Namespace(
            pbx=self.base, secret="secret", other_secret="", listen_secs=0.2, linger_secs=0.1,
            transfer="", transfer_timeout_secs=5.0, close_wait_secs=2.0, consult="accept",
            fail=False, finish=True, report="sales", originate="", originate_hold_secs=0.2,
            destinations=destinations,
        )
        engine = _Engine(token)
        closer = threading.Timer(1.0, engine.close)
        closer.start()
        try:
            return stub_bot.serve_one_call(engine.theirs, arguments)
        finally:
            closer.cancel()
            engine.theirs.close()
            engine.ours.close()

    def test_the_bot_reads_its_destinations_with_its_own_secret_when_told_to(self) -> None:
        seen = self._serve("dest-1", True)
        self.assertEqual(seen["destinations_status"], 200)
        self.assertEqual(seen["destinations"]["destinations"][0]["state"], "available")
        self.assertEqual(
            _DestinationsPbx.asked, [("/voice/sessions/dest-1/destinations", "Bearer secret")]
        )

    def test_a_bot_not_told_to_read_them_asks_for_nothing(self) -> None:
        seen = self._serve("dest-2", False)
        self.assertNotIn("destinations_status", seen)
        self.assertEqual(_DestinationsPbx.asked, [])


class _TransferredPbx(BaseHTTPRequestHandler):
    """A PBX whose call was put through: its token still takes a stop and nothing else (a bare 404)."""

    asked: list = []

    def do_GET(self) -> None:  # noqa: N802
        self._answer(200, {"kind": "call", "options": []})

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        self.rfile.read(length)
        _TransferredPbx.asked.append((self.path, self.headers.get("authorization")))
        if self.path.endswith("/transfer"):
            self._answer(200, {"outcome": "completed"})
        elif self.path.endswith("/recording/stop"):
            self._answer(200, {"stopped": True})
        else:
            self.send_response(404)
            self.send_header("content-length", "0")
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


class _QueuedPbx(_TransferredPbx):
    """A PBX that puts the caller in a queue: the request is answered `queued` at once, and the session still
    answers a read of its destinations afterwards. The transfer's state reads `queued` for the first reads, then
    `completed`, then the session is gone (404), as a call whose agent answered and hung up goes."""

    reads = 0

    def do_GET(self) -> None:  # noqa: N802
        _TransferredPbx.asked.append((self.path, self.headers.get("authorization")))
        if self.path.endswith("/transfer"):
            _QueuedPbx.reads += 1
            if _QueuedPbx.reads <= 2:
                self._answer(200, {"state": "queued", "mode": "cold", "destination": "line"})
            elif _QueuedPbx.reads <= 4:
                self._answer(200, {"state": "completed", "mode": "cold", "destination": "line"})
            else:
                self.send_response(404)
                self.send_header("content-length", "0")
                self.end_headers()
            return
        self._answer(200, {"kind": "call", "options": []})

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        self.rfile.read(length)
        _TransferredPbx.asked.append((self.path, self.headers.get("authorization")))
        self._answer(200, {"outcome": "queued"})


class QueuedTransfer(unittest.TestCase):
    def setUp(self) -> None:
        _TransferredPbx.asked = []
        stub_bot.SESSIONS.clear()
        self.server = HTTPServer(("127.0.0.1", 0), _QueuedPbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _serve(self, token: str, probe_secs: float, poll_secs: float = 0.0) -> dict:
        _QueuedPbx.reads = 0
        arguments = argparse.Namespace(
            pbx=self.base, secret="secret", other_secret="", listen_secs=0.2, linger_secs=0.1,
            transfer='[{"destination": "line", "mode": "cold"}, {"destination": "never", "mode": "cold"}]',
            transfer_timeout_secs=5.0, close_wait_secs=2.0, consult="accept", fail=False, finish=True,
            report="sales", originate="", originate_hold_secs=0.2, stop_recording=0,
            stop_recording_after_transfer=False, after_transfer_wait_secs=0.1,
            queued_probe_secs=probe_secs, queued_poll_secs=poll_secs,
        )
        engine = _Engine(token)
        closer = threading.Timer(0.6, engine.close)
        closer.start()
        try:
            return stub_bot.serve_one_call(engine.theirs, arguments)
        finally:
            closer.cancel()
            engine.theirs.close()
            engine.ours.close()

    def test_a_queued_answer_ends_the_requests_and_the_session_is_read_while_the_caller_waits(self) -> None:
        seen = self._serve("queued-1", 0.2)
        self.assertEqual(seen["transfers"][0]["body"], {"outcome": "queued"})
        # Stops at the first queued: the second request is never made, and no report is sent for a caller
        # who is no longer with this bot.
        self.assertEqual(len(seen["transfers"]), 1)
        self.assertEqual(seen["session_while_queued"], {"status": 200})
        self.assertIsNone(seen["report"])
        paths = [path for path, _ in _TransferredPbx.asked]
        self.assertEqual(
            paths,
            [
                "/voice/sessions/queued-1",
                "/voice/sessions/queued-1/transfer",
                "/voice/sessions/queued-1/destinations",
                "/voice/sessions/queued-1/transfer",
            ],
        )
        self.assertEqual(seen["transfer_while_queued"], {"status": 200, "state": "queued"})
        # No poll was asked for, so none was made.
        self.assertNotIn("transfer_states", seen)

    def test_the_transfers_states_are_polled_in_order_until_the_session_is_gone(self) -> None:
        seen = self._serve("queued-3", 0.0, 10.0)
        self.assertEqual(seen["transfer_states"], ["queued", "completed"])
        self.assertNotIn("transfer_while_queued", seen)

    def test_without_a_probe_the_session_is_not_read(self) -> None:
        # The control beside the case above: the read is made only where it was asked for.
        seen = self._serve("queued-2", 0.0)
        self.assertEqual(seen["transfers"][0]["body"], {"outcome": "queued"})
        self.assertNotIn("session_while_queued", seen)


class StopRecordingAfterTransfer(unittest.TestCase):
    def setUp(self) -> None:
        _TransferredPbx.asked = []
        stub_bot.SESSIONS.clear()
        self.server = HTTPServer(("127.0.0.1", 0), _TransferredPbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _serve(self, token: str, after: bool) -> dict:
        arguments = argparse.Namespace(
            pbx=self.base, secret="secret", other_secret="", listen_secs=0.2, linger_secs=0.1,
            transfer='[{"destination": "support", "mode": "cold"}]', transfer_timeout_secs=5.0,
            close_wait_secs=2.0, consult="accept", fail=False, finish=True, report="sales",
            originate="", originate_hold_secs=0.2, stop_recording=0,
            stop_recording_after_transfer=after, after_transfer_wait_secs=0.1,
        )
        engine = _Engine(token)
        closer = threading.Timer(0.6, engine.close)
        closer.start()
        try:
            return stub_bot.serve_one_call(engine.theirs, arguments)
        finally:
            closer.cancel()
            engine.theirs.close()
            engine.ours.close()

    def test_the_bot_stops_the_recording_after_the_transfer_and_a_report_is_refused(self) -> None:
        seen = self._serve("after-1", True)
        self.assertEqual(seen["transfers"][0]["body"], {"outcome": "completed"})
        self.assertEqual(
            seen["recording_stops_after_transfer"], [{"status": 200, "body": {"stopped": True}}]
        )
        self.assertEqual(seen["report_after_transfer"], {"status": 404, "body": None})
        paths = [path for path, _ in _TransferredPbx.asked]
        self.assertEqual(
            paths,
            [
                "/voice/sessions/after-1/transfer",
                "/voice/sessions/after-1/recording/stop",
                "/voice/sessions/after-1/report",
            ],
        )
        self.assertTrue(all(auth == "Bearer secret" for _, auth in _TransferredPbx.asked))

    def test_a_bot_not_told_to_stop_after_the_transfer_asks_for_nothing_more(self) -> None:
        seen = self._serve("after-2", False)
        self.assertNotIn("recording_stops_after_transfer", seen)
        self.assertNotIn("report_after_transfer", seen)
        self.assertEqual(
            [path for path, _ in _TransferredPbx.asked], ["/voice/sessions/after-2/transfer"]
        )


class _PreparePbx(BaseHTTPRequestHandler):
    """A PBX holding one preparing session: it serves the brief and takes the ready callback."""

    requests: list = []
    refuses_a_number = False

    def do_GET(self) -> None:  # noqa: N802 - the name http.server calls
        _PreparePbx.requests.append(("GET", self.path, self.headers.get("authorization"), None))
        raw = json.dumps({"kind": "call", "context": {"version": 1, "caller": {"number": "+15550100"}}}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def do_POST(self) -> None:  # noqa: N802
        length = int(self.headers.get("content-length", "0"))
        body = json.loads(self.rfile.read(length) or b"{}")
        _PreparePbx.requests.append(("POST", self.path, self.headers.get("authorization"), body))
        if "dial" in body and _PreparePbx.refuses_a_number:
            raw = json.dumps({"reason": "any_number_not_allowed", "message": "no"}).encode()
            self.send_response(422)
            self.send_header("content-length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)
            return
        self.send_response(204)
        self.end_headers()

    def log_message(self, *_arguments) -> None:
        pass


def _signed_post(secret: str, body: dict, tamper: bool = False) -> bytes:
    """A `POST /prepare` as the PBX sends it, signed by an HMAC computed here, independently of the stub."""
    raw = json.dumps(body, separators=(",", ":")).encode("utf-8")
    timestamp = "1788000000"
    signature = hmac.new(
        secret.encode("utf-8"), timestamp.encode("ascii") + b"." + raw, hashlib.sha256
    ).hexdigest()
    if tamper:
        signature = "0" * len(signature)
    head = (
        "POST /prepare HTTP/1.1\r\nHost: bot\r\ncontent-type: application/json\r\n"
        f"content-length: {len(raw)}\r\nx-siphon-timestamp: {timestamp}\r\n"
        f"x-siphon-signature: {signature}\r\n\r\n"
    )
    return head.encode("ascii") + raw


class PrepareNotices(unittest.TestCase):
    PAYLOAD = {
        "event": "prepare",
        "session": "tok1",
        "call_id": "c1@example.invalid",
        "context": {"version": 1},
        "brief_url": "https://pbx.example.com/voice/sessions/tok1",
        "ready_url": "https://pbx.example.com/voice/sessions/tok1/ready",
        "deadline_secs": 10,
    }

    def setUp(self) -> None:
        _PreparePbx.requests = []
        _PreparePbx.refuses_a_number = False
        self.server = HTTPServer(("127.0.0.1", 0), _PreparePbx)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.base = f"http://127.0.0.1:{self.server.server_port}"

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def _arguments(
        self, mode: str = "ready", connect: str = "", record: bool = False, dial: str = ""
    ) -> argparse.Namespace:
        return argparse.Namespace(
            pbx=self.base, secret="a-long-enough-secret", prepare=mode, prepare_delay_secs=0.1,
            connect=connect, record=record, dial=dial,
        )

    def _post(
        self, raw: bytes, mode: str = "ready", connect: str = "", record: bool = False, dial: str = ""
    ) -> tuple[dict, bytes]:
        ours, theirs = socket.socketpair()
        try:
            ours.sendall(raw)
            seen = stub_bot.serve_one_call(theirs, self._arguments(mode, connect, record, dial))
            theirs.close()
            answer = b""
            while True:
                chunk = ours.recv(4096)
                if not chunk:
                    break
                answer += chunk
            return seen, answer
        finally:
            theirs.close()
            ours.close()

    def test_a_signed_prepare_is_verified_then_the_bot_reads_its_brief_and_says_it_is_ready(self) -> None:
        seen, answer = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD))
        self.assertTrue(answer.startswith(b"HTTP/1.1 200"), answer)
        self.assertTrue(seen["signature_valid"])
        self.assertFalse(seen["secret_sent"])
        self.assertEqual(seen["payload"]["session"], "tok1")
        # The brief it read carries the call's context, and its address is the path of the one it was told.
        self.assertEqual(seen["brief"]["context"]["caller"]["number"], "+15550100")
        self.assertEqual(seen["ready_status"], 204)
        self.assertEqual(
            [(method, path, auth) for method, path, auth, _ in _PreparePbx.requests],
            [
                ("GET", "/voice/sessions/tok1", "Bearer a-long-enough-secret"),
                ("POST", "/voice/sessions/tok1/ready", "Bearer a-long-enough-secret"),
            ],
        )
        self.assertEqual(_PreparePbx.requests[1][3], {})

    def test_a_ready_asks_for_the_call_to_be_recorded_only_when_told_to(self) -> None:
        seen, _ = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD), record=True)
        self.assertEqual(seen["ready_said"], {"record": True})
        self.assertEqual(_PreparePbx.requests[1][3], {"record": True})
        # The control: the same bot, not told to, says nothing about recording.
        _PreparePbx.requests = []
        seen, _ = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD))
        self.assertEqual(seen["ready_said"], {})
        self.assertEqual(_PreparePbx.requests[1][3], {})

    def test_a_ready_gives_a_number_and_takes_the_call_after_all_when_it_is_refused(self) -> None:
        seen, _ = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD), dial="+15550142")
        self.assertEqual(seen["ready_status"], 204)
        self.assertNotIn("dial_refused", seen)
        self.assertEqual([body for _, _, _, body in _PreparePbx.requests[1:]], [{"dial": "+15550142"}])
        _PreparePbx.requests = []
        _PreparePbx.refuses_a_number = True
        seen, _ = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD), dial="+15550142")
        self.assertEqual(seen["dial_refused"]["reason"], "any_number_not_allowed")
        self.assertEqual(seen["ready_status"], 204)
        self.assertEqual([body for _, _, _, body in _PreparePbx.requests[1:]], [{"dial": "+15550142"}, {}])

    def test_a_ready_names_the_instance_when_told_to(self) -> None:
        seen, _ = self._post(
            _signed_post("a-long-enough-secret", self.PAYLOAD), connect="wss://a.bots.example.com/stream"
        )
        self.assertEqual(seen["ready_said"], {"connect": "wss://a.bots.example.com/stream"})
        self.assertEqual(_PreparePbx.requests[1][3], {"connect": "wss://a.bots.example.com/stream"})

    def test_a_signature_made_with_another_secret_does_not_verify(self) -> None:
        # The positive control is the first test: the same body, signed with the right secret, verifies.
        seen, _ = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD, tamper=True))
        self.assertFalse(seen["signature_valid"])
        wrong, _ = self._post(_signed_post("another-secret-entirely", self.PAYLOAD))
        self.assertFalse(wrong["signature_valid"])

    def test_a_refusing_bot_answers_500_and_says_nothing_more(self) -> None:
        seen, answer = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD), mode="refuse")
        self.assertTrue(answer.startswith(b"HTTP/1.1 500"), answer)
        self.assertEqual(seen["answered"], 500)
        self.assertEqual(_PreparePbx.requests, [])

    def test_a_silent_bot_takes_the_notice_and_never_says_it_is_ready(self) -> None:
        seen, answer = self._post(_signed_post("a-long-enough-secret", self.PAYLOAD), mode="silent")
        self.assertTrue(answer.startswith(b"HTTP/1.1 200"), answer)
        self.assertNotIn("ready_status", seen)
        self.assertEqual(_PreparePbx.requests, [])

    def test_a_cancelled_notice_is_recorded_and_not_answered_with_a_ready(self) -> None:
        cancelled = {"event": "cancelled", "session": "tok1", "call_id": "c1@example.invalid"}
        seen, answer = self._post(_signed_post("a-long-enough-secret", cancelled))
        self.assertTrue(answer.startswith(b"HTTP/1.1 200"), answer)
        self.assertEqual(seen["event"], "cancelled")
        self.assertTrue(seen["signature_valid"])
        self.assertEqual(_PreparePbx.requests, [])


if __name__ == "__main__":
    unittest.main()
