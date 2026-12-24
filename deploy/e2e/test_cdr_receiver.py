"""The CDR receiver's checks, against values it did not compute itself."""

import json
import tempfile
import unittest

import cdr_receiver

SECRET = "a3f1c5e7b9d2486a0c1e3f5a7b9d2c4e6f8a0b1c3d5e7f9a1b2c4d6e8f0a2b4c"
TOKEN = "receiver-token"
NOW = 1731240000.0
BODY = json.dumps(
    {
        "cdr_id": "00000000-0000-4000-8000-000000000001",
        "call_id": "00000000-0000-4000-8000-000000000002",
        "sip_call_id": "call-1@example.invalid",
        "disposition": "answered",
        "organisation": {"external_ref": "CRM-1"},
    }
).encode()


def headers(body: bytes = BODY, secret: str = SECRET, token: str = TOKEN, at: float = NOW, event: str = "cdr") -> dict:
    stamp = str(int(at))
    return {
        "Authorization": f"Bearer {token}",
        "Content-Type": "application/json",
        "X-Siphon-Event": event,
        "X-Siphon-Timestamp": stamp,
        "X-Siphon-Signature": cdr_receiver.signature(secret, stamp, body),
    }


class SignatureTests(unittest.TestCase):
    def test_the_signature_matches_openssl(self):
        # printf '%s' '1731240000.{"call_id":"x"}' | openssl dgst -sha256 -hmac '<SECRET>'
        # SHA2-256(stdin)= 0b38b01cd6f8bf1f14d7fcb33960e2b3e34c504f71f5239da37c485d1ae4df6e
        self.assertEqual(
            cdr_receiver.signature(SECRET, "1731240000", b'{"call_id":"x"}'),
            "0b38b01cd6f8bf1f14d7fcb33960e2b3e34c504f71f5239da37c485d1ae4df6e",
        )


class HandleTests(unittest.TestCase):
    def receiver(self, fail_first: int = 0) -> cdr_receiver.Receiver:
        return cdr_receiver.Receiver(TOKEN, SECRET, tempfile.mkdtemp(), fail_first)

    def test_a_good_delivery_is_accepted_and_its_facts_are_logged(self):
        status, record = self.receiver().handle(headers(), BODY, NOW)
        self.assertEqual(status, 200)
        self.assertEqual(record["disposition"], "answered")
        self.assertEqual(record["external_ref"], "CRM-1")
        self.assertTrue(all(record[key] for key in ("bearer_ok", "event_ok", "signature_ok", "timestamp_ok")))

    def test_the_queues_a_caller_waited_in_are_logged_as_delivered(self):
        queues = [{"queue_id": "q-1", "name": "Sales", "wait_ms": 4200, "result": "abandoned"}]
        document = json.loads(BODY)
        document["queues"] = queues
        body = json.dumps(document).encode()
        status, record = self.receiver().handle(headers(body), body, NOW)
        self.assertEqual(status, 200)
        self.assertEqual(record["queues"], queues)
        # The control: a call that joined no queue carries no `queues`, and the log says so rather than inventing one.
        _, plain = self.receiver().handle(headers(), BODY, NOW)
        self.assertIsNone(plain["queues"])

    def test_each_wrong_thing_is_refused_beside_the_good_delivery(self):
        for name, wrong, expected in [
            ("token", headers(token="other"), 401),
            ("secret", headers(secret="another-secret"), 400),
            ("stale", headers(at=NOW - 3600), 400),
            ("event", headers(event="call"), 400),
        ]:
            status, _ = self.receiver().handle(wrong, BODY, NOW)
            self.assertEqual(status, expected, name)
        # A body altered after it was signed does not verify.
        status, _ = self.receiver().handle(headers(), BODY + b" ", NOW)
        self.assertEqual(status, 400)
        # A body that is not a record is unreadable, however well it is signed.
        junk = b"not json"
        status, _ = self.receiver().handle(headers(body=junk), junk, NOW)
        self.assertEqual(status, 422)

    def test_the_first_deliveries_can_be_failed_on_purpose(self):
        receiver = self.receiver(fail_first=1)
        self.assertEqual(receiver.handle(headers(), BODY, NOW)[0], 503)
        self.assertEqual(receiver.handle(headers(), BODY, NOW)[0], 200)


if __name__ == "__main__":
    unittest.main()
