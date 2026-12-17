"""whatsapp_phone.py: the dialog it builds requests in and the timeline it reads."""

import argparse
import unittest

import whatsapp_phone

INVITE = "\r\n".join([
    "INVITE sip:202@sip.office.test SIP/2.0",
    "Via: SIP/2.0/TLS 192.0.2.1:5061;branch=z9hG4bKx",
    "From: <sip:+15550100100@sip.office.test>;tag=caller",
    "To: <sip:202@sip.office.test>",
    "Call-ID: abc@192.0.2.1",
    "CSeq: 5 INVITE",
    "Contact: <sip:192.0.2.1:5061;transport=tls>",
    "Content-Length: 0",
    "",
    "",
])


class Timeline(unittest.TestCase):
    def test_events_are_read_with_their_times_and_a_refer_keeps_its_whole_uri(self):
        self.assertEqual(whatsapp_phone.parse_event("hold:3"), (3.0, "hold", None))
        self.assertEqual(whatsapp_phone.parse_event("refer:9:sip:203@sip.office.test"),
                         (9.0, "refer", "sip:203@sip.office.test"))

    def test_events_the_phone_cannot_do_are_refused(self):
        for text in ("dance:3", "hold", "hold:soon", "refer:9"):
            with self.assertRaises(argparse.ArgumentTypeError, msg=text):
                whatsapp_phone.parse_event(text)


class InDialog(unittest.TestCase):
    def setUp(self):
        self.dialog = whatsapp_phone.Dialog(INVITE, "<sip:202@127.0.0.1:5061;transport=tls>", "ours", "127.0.0.1:5061")

    def test_a_request_goes_to_the_remote_target_with_the_dialog_reversed(self):
        request, cseq = self.dialog.request("BYE")
        lines = request.split("\r\n")
        self.assertEqual(lines[0], "BYE sip:192.0.2.1:5061;transport=tls SIP/2.0")
        self.assertIn("From: <sip:202@sip.office.test>;tag=ours", lines)
        self.assertIn("To: <sip:+15550100100@sip.office.test>;tag=caller", lines)
        self.assertIn("Call-ID: abc@192.0.2.1", lines)
        self.assertEqual(cseq, 2)

    def test_each_request_takes_the_next_cseq_and_an_ack_reuses_its_invites(self):
        self.assertEqual(self.dialog.request("INVITE")[1], 2)
        self.assertEqual(self.dialog.request("REFER")[1], 3)
        self.assertIn("CSeq: 2 ACK", self.dialog.request("ACK", cseq=2)[0])

    def test_a_hold_is_a_new_session_version_with_sendonly_and_a_resume_sendrecv(self):
        answer = "v=0\r\no=phone 1 1 IN IP4 127.0.0.1\r\ns=-\r\nm=audio 4000 RTP/SAVP 8\r\n"
        held = whatsapp_phone.with_direction(answer, 2, "sendonly")
        self.assertIn("o=phone 1 2 IN IP4 127.0.0.1", held)
        self.assertTrue(held.endswith("a=sendonly\r\n"))
        self.assertTrue(whatsapp_phone.with_direction(answer, 3, "sendrecv").endswith("a=sendrecv\r\n"))


if __name__ == "__main__":
    unittest.main()
