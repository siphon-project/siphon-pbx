"""The announcement endpoint the end-to-end run uses: what it answers, and what it writes down.

The run asserts on the log this endpoint keeps (the call id and the context the PBX sent), so a logger that
dropped or mangled the body would make those assertions read as a PBX fault. The refusals are asserted beside
the 200 that proves the same path accepts a request that is entitled to one.

The signature check is held to a known answer computed with `openssl dgst -hmac`, not only to the module's own
signer, so a mistake in the scheme shared by both would not pass.
"""

import hashlib
import hmac
import http.client
import json
import os
import shutil
import ssl
import subprocess
import tempfile
import threading
import time
import unittest

import remote_announcement_endpoint as endpoint

SECRET = "e2e-endpoint-signing-secret"
# Each endpoint the PBX holds has a signing secret of its own, so the Ogg Opus path may be keyed apart.
OPUS_SECRET = "e2e-opus-endpoint-signing-secret"
WAV = b"RIFF\x24\x00\x00\x00WAVEfmt "
# The Ogg Opus file the end-to-end run serves, as ffmpeg (libopus) wrote it: about 4 s, see fixtures/ogg_opus/README.md.
OPUS_FILE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "fixtures", "ogg_opus", "announcement_4s.opus")
with open(OPUS_FILE, "rb") as handle:
    OPUS = handle.read()
JSON_HEADERS = {"Content-Type": "application/json"}
BODY = json.dumps({"call_id": "call-1@example.invalid", "context": {"organisation": {"id": "org-1"}}}).encode()
NOW = 1_700_000_000.0


def signed(body=BODY, secret=SECRET, timestamp=None):
    """The headers a PBX sends for `body`: computed here with hashlib, straight from the scheme."""
    stamp = str(int(NOW if timestamp is None else timestamp))
    digest = hmac.new(secret.encode(), stamp.encode() + b"." + body, hashlib.sha256).hexdigest()
    return {**JSON_HEADERS, "X-Siphon-Timestamp": stamp, "X-Siphon-Signature": digest}


class OpusFixture(unittest.TestCase):
    """The step's packet arithmetic assumes about 4 s of audio (200 packets at 20 ms, floor 150 above the baseline),
    so the file is held to that by ffprobe, an independent reader, beside a control that the check can fail."""

    @staticmethod
    def seconds(path):
        out = subprocess.run(
            ["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "csv=p=0", path],
            check=True, capture_output=True, text=True,
        ).stdout
        return float(out)

    @unittest.skipUnless(shutil.which("ffprobe"), "ffprobe measures the fixture")
    def test_the_served_file_plays_for_about_four_seconds(self):
        self.assertEqual(OPUS[:4], b"OggS")
        self.assertAlmostEqual(self.seconds(OPUS_FILE), 4.0, delta=0.1)
        # The control: a shorter file measures shorter, so the delta above is able to fail.
        shorter = os.path.join(tempfile.mkdtemp(), "short.opus")
        subprocess.run(
            ["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "sine=frequency=440:duration=1.5:sample_rate=48000",
             "-c:a", "libopus", "-b:a", "24k", "-ac", "1", shorter],
            check=True, capture_output=True,
        )
        self.assertGreater(abs(self.seconds(shorter) - 4.0), 1.0)
        shutil.rmtree(os.path.dirname(shorter), ignore_errors=True)


class KnownAnswer(unittest.TestCase):
    def test_the_signature_is_the_hmac_sha256_of_the_timestamp_a_dot_and_the_body(self):
        # `printf '1700000000.{"call_id":"call-1"}' | openssl dgst -sha256 -hmac secret-for-the-kat`
        self.assertEqual(
            endpoint.signature("secret-for-the-kat", "1700000000", b'{"call_id":"call-1"}'),
            "58565f314c1dc30328600fd02b03d69523cc59c6580dc70c112b0ffacbcb8475",
        )


class Answers(unittest.TestCase):
    def ask(self, path, headers, body=BODY, now=NOW):
        return endpoint.answer(path, headers, body, SECRET, WAV, now, opus=OPUS)

    def test_audio_is_served_to_a_request_signed_over_its_exact_body_and_naming_a_call(self):
        status, kind, payload, record = self.ask("/audio", signed())
        self.assertEqual((status, kind, payload), (200, "audio/wav", WAV))
        self.assertEqual(record["body"]["context"]["organisation"]["id"], "org-1")
        self.assertTrue(record["signature_ok"] and record["timestamp_ok"] and record["json_ok"])

    def test_ogg_opus_is_served_on_its_own_path_to_a_signed_request_and_refused_to_an_unsigned_one(self):
        status, kind, payload, record = self.ask("/opus", signed())
        self.assertEqual((status, kind, payload), (200, "audio/ogg", OPUS))
        self.assertEqual(payload[:4], b"OggS")
        self.assertTrue(record["signature_ok"] and record["timestamp_ok"] and record["json_ok"])
        # The refusals beside it: unsigned, and a body naming no call, are not served the file.
        status, _, payload, _ = self.ask("/opus", JSON_HEADERS)
        self.assertEqual(status, 401)
        self.assertNotEqual(payload, OPUS)
        self.assertEqual(self.ask("/opus", signed(b"{}"), b"{}")[0], 400)
        # And the WAV path still serves the WAV, not the Ogg file.
        self.assertEqual(self.ask("/audio", signed())[2], WAV)

    def test_a_missing_wrong_or_tampered_signature_is_refused_beside_the_request_that_is_served(self):
        tampered = signed()
        other_secret = signed(secret="another secret")
        no_signature = {k: v for k, v in signed().items() if k != "X-Siphon-Signature"}
        no_timestamp = {k: v for k, v in signed().items() if k != "X-Siphon-Timestamp"}
        for why, headers, body in (
            ("no signature", no_signature, BODY),
            ("no timestamp", no_timestamp, BODY),
            ("no headers at all", JSON_HEADERS, BODY),
            ("another secret", other_secret, BODY),
            ("a body changed after signing", tampered, BODY.replace(b"call-1", b"call-2")),
            ("a bearer token is not a signature", {**JSON_HEADERS, "Authorization": "Bearer x"}, BODY),
        ):
            status, _, payload, record = self.ask("/audio", headers, body)
            self.assertEqual(status, 401, why)
            self.assertNotEqual(payload, WAV, why)
            self.assertFalse(record["signature_ok"] and record["timestamp_ok"], why)

    def test_a_stale_timestamp_is_refused_even_when_it_was_signed(self):
        old = signed(timestamp=NOW - endpoint.MAX_SKEW_SECONDS - 1)
        self.assertEqual(self.ask("/audio", old)[0], 401)
        self.assertFalse(self.ask("/audio", old)[3]["timestamp_ok"])
        # The control: the same body, signed just inside the window, is served.
        self.assertEqual(self.ask("/audio", signed(timestamp=NOW - endpoint.MAX_SKEW_SECONDS))[0], 200)

    def test_a_body_that_names_no_call_is_refused_when_it_is_properly_signed(self):
        for body in (b"", b"not json", b'{"context": {}}'):
            self.assertEqual(self.ask("/audio", signed(body), body)[0], 400)
        self.assertEqual(self.ask("/audio", {k: v for k, v in signed().items() if k != "Content-Type"})[0], 400)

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
        cls.server = endpoint.serve("127.0.0.1", 0, cls.certificate, cls.key, WAV, SECRET, cls.directory, OPUS, OPUS_SECRET)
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
        status, payload = self.post("/audio", signed(timestamp=time.time()))
        self.assertEqual((status, payload), (200, WAV))
        status, payload = self.post("/opus", signed(secret=OPUS_SECRET, timestamp=time.time()))
        self.assertEqual((status, payload), (200, OPUS))
        # The opus path is keyed apart: the other endpoint's secret does not open it, and its own secret
        # does not open the WAV path.
        self.assertEqual(self.post("/opus", signed(timestamp=time.time()))[0], 401)
        self.assertEqual(self.post("/audio", signed(secret=OPUS_SECRET, timestamp=time.time()))[0], 401)
        # Unsigned over the wire: refused, beside the signed request just served.
        self.assertEqual(self.post("/audio", JSON_HEADERS)[0], 401)
        self.assertEqual(self.post("/broken", JSON_HEADERS)[0], 500)
        with open(os.path.join(self.directory, "requests.jsonl"), encoding="utf-8") as log:
            records = [json.loads(line) for line in log]
        served = [record for record in records if record["path"] == "/audio" and record["status"] == 200]
        self.assertEqual(len(served), 1)
        self.assertEqual(served[0]["body"]["call_id"], "call-1@example.invalid")
        self.assertEqual([record["status"] for record in records if record["path"] == "/broken"], [500])


if __name__ == "__main__":
    unittest.main()
