"""The XCAP end-to-end client sends exactly what it is told to, and reports the answer unjudged.

ims.sh asserts that a request without a token is a 401 and one with an Origin header is a 403. That only
means something if this client sends no token when it is given none, and no Origin unless asked: a client
that always added a default would make those steps pass or fail for its own reasons.
"""

import io
import json
import threading
import unittest
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, HTTPServer

import xcap_request


class _Listener(BaseHTTPRequestHandler):
    seen: list = []

    def _answer(self) -> None:
        length = int(self.headers.get("content-length", "0"))
        body = self.rfile.read(length)
        _Listener.seen.append((self.command, self.path, dict(self.headers), body))
        raw = b"<ok/>"
        self.send_response(412 if self.headers.get("if-match") == '"stale"' else 200)
        self.send_header("ETag", '"abc"')
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    do_GET = do_PUT = do_DELETE = _answer  # noqa: N815 - the names http.server calls

    def log_message(self, *_arguments) -> None:
        pass


class XcapRequest(unittest.TestCase):
    def setUp(self):
        _Listener.seen = []
        self.server = HTTPServer(("127.0.0.1", 0), _Listener)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.port = self.server.server_address[1]

    def tearDown(self):
        self.server.shutdown()
        self.server.server_close()

    def run_client(self, *arguments):
        output = io.StringIO()
        with redirect_stdout(output):
            xcap_request.main(["--port", str(self.port), "--source", "127.0.0.1", *arguments])
        return json.loads(output.getvalue())

    def test_a_bare_request_carries_no_credential_and_no_identity_and_no_origin(self):
        answer = self.run_client("GET", "/simservs.ngn.etsi.org/users/x/simservs.xml")
        self.assertEqual(answer["status"], 200)
        self.assertEqual(answer["headers"]["etag"], '"abc"')
        self.assertEqual(answer["body"], "<ok/>")
        sent = {name.lower() for name in _Listener.seen[0][2]}
        self.assertTrue(
            sent.isdisjoint({"authorization", "x-3gpp-asserted-identity", "origin", "content-type"}), sent
        )

    def test_what_it_is_given_is_what_it_sends(self):
        with open(__file__, "rb") as handle:
            expected = handle.read()
        answer = self.run_client(
            "--token", "t0ken",
            "--asserted", '"sip:+15550101@ims.example.test", "tel:+15550101"',
            "--content-type", "application/vnd.etsi.simservs+xml",
            "--header", "If-Match: \"stale\"",
            "--header", "Origin: https://example.com",
            "--body-file", __file__,
            "PUT", "/simservs.ngn.etsi.org/users/x/simservs.xml",
        )  # fmt: skip
        self.assertEqual(answer["status"], 412, "a status it did not choose is reported, not hidden")
        method, _path, headers, body = _Listener.seen[0]
        headers = {name.lower(): value for name, value in headers.items()}
        self.assertEqual(method, "PUT")
        self.assertEqual(headers["authorization"], "Bearer t0ken")
        self.assertEqual(headers["x-3gpp-asserted-identity"], '"sip:+15550101@ims.example.test", "tel:+15550101"')
        self.assertEqual(headers["content-type"], "application/vnd.etsi.simservs+xml")
        self.assertEqual(headers["origin"], "https://example.com")
        self.assertEqual(body, expected)


if __name__ == "__main__":
    unittest.main()
