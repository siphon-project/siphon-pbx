"""The recording receiver's checks, against values it did not compute itself."""

import json
import os
import tempfile
import unittest

import recording_receiver

SECRET = "a3f1c5e7b9d2486a0c1e3f5a7b9d2c4e6f8a0b1c3d5e7f9a1b2c4d6e8f0a2b4c"
TOKEN = "receiver-token"
NOW = 1731240000.0


def form(boundary: str, metadata: dict, audio: bytes) -> tuple[str, bytes]:
    """A body built by hand, the way siphon-pbx lays one out, so the parser is not reading its own output."""
    body = (
        f"--{boundary}\r\nContent-Disposition: form-data; name=\"metadata\"\r\n"
        f"Content-Type: application/json\r\n\r\n{json.dumps(metadata)}\r\n"
        f"--{boundary}\r\nContent-Disposition: form-data; name=\"audio_1\"; filename=\"r1.opus\"\r\n"
        f"Content-Type: audio/ogg\r\n\r\n"
    ).encode() + audio + f"\r\n--{boundary}--\r\n".encode()
    return f"multipart/form-data; boundary={boundary}", body


class SignatureTests(unittest.TestCase):
    def test_the_signature_matches_openssl(self):
        # printf '%s' '1731240000.{"call_id":"x"}' | openssl dgst -sha256 -hmac '<SECRET>'
        # SHA2-256(stdin)= 0b38b01cd6f8bf1f14d7fcb33960e2b3e34c504f71f5239da37c485d1ae4df6e
        self.assertEqual(
            recording_receiver.signature(SECRET, "1731240000", b'{"call_id":"x"}'),
            "0b38b01cd6f8bf1f14d7fcb33960e2b3e34c504f71f5239da37c485d1ae4df6e",
        )


class VerifyTests(unittest.TestCase):
    def headers(self, body: bytes, secret: str = SECRET, token: str = TOKEN, at: float = NOW) -> dict:
        stamp = str(int(at))
        return {
            "Authorization": f"Bearer {token}",
            "X-Siphon-Timestamp": stamp,
            "X-Siphon-Signature": recording_receiver.signature(secret, stamp, body),
        }

    def test_a_good_upload_passes_every_check(self):
        body = b"anything"
        verdict = recording_receiver.verify(self.headers(body), body, TOKEN, SECRET, NOW)
        self.assertEqual(verdict, {"bearer_ok": True, "timestamp_ok": True, "signature_ok": True})

    def test_each_check_fails_alone_and_the_others_still_pass(self):
        body = b"anything"
        wrong_token = recording_receiver.verify(self.headers(body, token="x"), body, TOKEN, SECRET, NOW)
        self.assertEqual(wrong_token, {"bearer_ok": False, "timestamp_ok": True, "signature_ok": True})
        wrong_secret = recording_receiver.verify(self.headers(body, secret="x"), body, TOKEN, SECRET, NOW)
        self.assertEqual(wrong_secret, {"bearer_ok": True, "timestamp_ok": True, "signature_ok": False})
        stale = recording_receiver.verify(self.headers(body, at=NOW - 3600), body, TOKEN, SECRET, NOW)
        self.assertEqual(stale, {"bearer_ok": True, "timestamp_ok": False, "signature_ok": True})
        altered = recording_receiver.verify(self.headers(body), body + b"!", TOKEN, SECRET, NOW)
        self.assertFalse(altered["signature_ok"])


class HandleTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)

    def upload(self, receiver, secret=SECRET):
        content_type, body = form("siphon-0123", {"call_id": "call-1"}, bytes(range(256)))
        stamp = str(int(NOW))
        headers = {
            "Authorization": f"Bearer {TOKEN}",
            "X-Siphon-Timestamp": stamp,
            "X-Siphon-Signature": recording_receiver.signature(secret, stamp, body),
            "Content-Type": content_type,
        }
        return receiver.handle(headers, body, NOW)

    def test_a_good_upload_is_accepted_and_its_audio_kept_byte_for_byte(self):
        receiver = recording_receiver.Receiver(TOKEN, SECRET, self.directory.name, 0)
        status, record = self.upload(receiver)
        self.assertEqual(status, 200)
        self.assertEqual(record["call_id"], "call-1")
        self.assertEqual([part["name"] for part in record["parts"]], ["metadata", "audio_1"])
        with open(os.path.join(self.directory.name, "call-1-audio_1.opus"), "rb") as audio:
            self.assertEqual(audio.read(), bytes(range(256)))

    def test_a_signature_made_with_another_secret_is_refused_and_stores_nothing(self):
        receiver = recording_receiver.Receiver(TOKEN, SECRET, self.directory.name, 0)
        status, record = self.upload(receiver, secret="another secret")
        self.assertEqual(status, 400)
        self.assertFalse(record["signature_ok"])
        self.assertFalse(os.path.exists(os.path.join(self.directory.name, "call-1-audio_1.opus")))

    def test_the_first_uploads_can_be_failed_on_purpose_and_the_next_is_accepted(self):
        receiver = recording_receiver.Receiver(TOKEN, SECRET, self.directory.name, 1)
        self.assertEqual(self.upload(receiver)[0], 503)
        self.assertEqual(self.upload(receiver)[0], 200)
        with open(os.path.join(self.directory.name, "received.jsonl"), encoding="utf-8") as log:
            self.assertEqual([json.loads(line)["status"] for line in log], [503, 200])


if __name__ == "__main__":
    unittest.main()
