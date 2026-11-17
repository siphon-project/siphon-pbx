"""The announcement endpoint the end-to-end run uses: what it answers, and what it writes down.

The run asserts on the log this endpoint keeps (the call id and the context the PBX sent), so a logger that
dropped or mangled the body would make those assertions read as a PBX fault. The refusals are asserted beside
the 200 that proves the same path accepts a request that is entitled to one.
"""

import http.client
import json
import os
import shutil
import ssl
import subprocess
import tempfile
import threading
import unittest

import remote_announcement_endpoint as endpoint

TOKEN = "e2e-endpoint-token"
WAV = b"RIFF\x24\x00\x00\x00WAVEfmt "
JSON_HEADERS = {"Content-Type": "application/json"}
BODY = json.dumps({"call_id": "call-1@example.invalid", "context": {"organisation": {"id": "org-1"}}}).encode()


class Answers(unittest.TestCase):
    def ask(self, path, headers, body=BODY):
        return endpoint.answer(path, headers, body, TOKEN, WAV)

    def test_audio_is_served_to_a_request_carrying_the_token_and_a_call_id(self):
        status, kind, payload, record = self.ask("/audio", {**JSON_HEADERS, "Authorization": f"Bearer {TOKEN}"})
        self.assertEqual((status, kind, payload), (200, "audio/wav", WAV))
        self.assertEqual(record["body"]["context"]["organisation"]["id"], "org-1")
        self.assertTrue(record["bearer_ok"] and record["json_ok"])

    def test_a_missing_or_wrong_token_is_refused_beside_the_request_that_is_served(self):
        for headers in (JSON_HEADERS, {**JSON_HEADERS, "Authorization": "Bearer nope"}):
            status, _, payload, record = self.ask("/audio", headers)
            self.assertEqual(status, 401)
            self.assertNotEqual(payload, WAV)
            self.assertFalse(record["bearer_ok"])

    def test_a_body_that_names_no_call_is_refused(self):
        headers = {**JSON_HEADERS, "Authorization": f"Bearer {TOKEN}"}
        for body in (b"", b"not json", b'{"context": {}}'):
            self.assertEqual(self.ask("/audio", headers, body)[0], 400)
        self.assertEqual(self.ask("/audio", {"Authorization": f"Bearer {TOKEN}"})[0], 400)

    def test_the_broken_path_fails_and_an_unknown_one_is_not_found(self):
        self.assertEqual(self.ask("/broken", {})[0], 500)
        self.assertEqual(self.ask("/elsewhere", {})[0], 404)


@unittest.skipUnless(shutil.which("openssl"), "openssl makes the throwaway certificate")
class OverTls(unittest.TestCase):
    """The whole thing as the PBX meets it: a real TLS handshake against a certificate for an IP address."""

    @classmethod
    def setUpClass(cls):
        cls.directory = tempfile.mkdtemp()
        cls.certificate = os.path.join(cls.directory, "cert.pem")
        cls.key = os.path.join(cls.directory, "key.pem")
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=endpoint",
             "-addext", "subjectAltName=IP:127.0.0.1", "-keyout", cls.key, "-out", cls.certificate],
            check=True, capture_output=True,
        )
        cls.server = endpoint.serve("127.0.0.1", 0, cls.certificate, cls.key, WAV, TOKEN, cls.directory)
        cls.port = cls.server.server_port
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        shutil.rmtree(cls.directory, ignore_errors=True)

    def post(self, path, headers):
        context = ssl.create_default_context(cafile=self.certificate)
        connection = http.client.HTTPSConnection("127.0.0.1", self.port, context=context)
        connection.request("POST", path, body=BODY, headers=headers)
        response = connection.getresponse()
        return response.status, response.read()

    def test_it_serves_the_wav_and_writes_the_body_it_was_sent_down(self):
        status, payload = self.post("/audio", {**JSON_HEADERS, "Authorization": f"Bearer {TOKEN}"})
        self.assertEqual((status, payload), (200, WAV))
        self.assertEqual(self.post("/broken", JSON_HEADERS)[0], 500)
        with open(os.path.join(self.directory, "requests.jsonl"), encoding="utf-8") as log:
            records = [json.loads(line) for line in log]
        served = [record for record in records if record["path"] == "/audio" and record["status"] == 200]
        self.assertEqual(len(served), 1)
        self.assertEqual(served[0]["body"]["call_id"], "call-1@example.invalid")
        self.assertEqual([record["status"] for record in records if record["path"] == "/broken"], [500])


if __name__ == "__main__":
    unittest.main()
