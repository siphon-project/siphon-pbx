"""carrier_recorder.py: which datagrams it records and how it answers them."""

import unittest

import carrier_recorder

INVITE = "\r\n".join([
    "INVITE sip:+442079460122@192.0.2.10 SIP/2.0",
    "Via: SIP/2.0/UDP 192.0.2.1:5060;branch=z9hG4bKx",
    "From: <sip:+15550100100@192.0.2.1>;tag=caller",
    "To: <sip:+442079460122@192.0.2.10>",
    "Call-ID: abc@192.0.2.1",
    "CSeq: 1 INVITE",
    "Content-Length: 0",
    "",
    "",
])


class Recording(unittest.TestCase):
    def test_a_request_is_recorded_by_its_request_line(self):
        self.assertEqual(carrier_recorder.request_line(INVITE.encode()), "INVITE sip:+442079460122@192.0.2.10")

    def test_a_response_and_noise_are_not_recorded(self):
        for datagram in (b"SIP/2.0 200 OK\r\nCSeq: 1 INVITE\r\n\r\n", b"\x00\x01", b""):
            self.assertIsNone(carrier_recorder.request_line(datagram), datagram)


class Answering(unittest.TestCase):
    def test_the_answer_carries_the_transaction_and_a_to_tag(self):
        response = carrier_recorder.answer(INVITE, "SIP/2.0 503 Service Unavailable").decode()
        lines = response.split("\r\n")
        self.assertEqual(lines[0], "SIP/2.0 503 Service Unavailable")
        for expected in ("Via: SIP/2.0/UDP 192.0.2.1:5060;branch=z9hG4bKx", "Call-ID: abc@192.0.2.1", "CSeq: 1 INVITE",
                         "To: <sip:+442079460122@192.0.2.10>;tag=carrier"):
            self.assertIn(expected, lines)
        self.assertTrue(response.endswith("\r\n\r\n"))


if __name__ == "__main__":
    unittest.main()
