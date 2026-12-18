"""whatsapp_caller.py: the requests the placing phone builds."""

import os
import tempfile
import unittest

import whatsapp_caller


class Requests(unittest.TestCase):
    def invite(self, authorization=None):
        return whatsapp_caller.invite_request(
            "sip:+15550140@sip.office.test", "202", "sip.office.test", "call@phone.invalid", "tag1", 1,
            "127.0.0.1:5061", "<sip:202@127.0.0.1:5061;transport=tls>", "v=0\r\n", authorization)

    def test_the_invite_names_the_number_and_the_extension_and_carries_its_body(self):
        text = self.invite()
        self.assertTrue(text.startswith("INVITE sip:+15550140@sip.office.test SIP/2.0\r\n"))
        self.assertIn("From: <sip:202@sip.office.test>;tag=tag1", text)
        self.assertIn("Content-Length: 5", text)
        self.assertNotIn("Proxy-Authorization", text)

    def test_an_answered_challenge_goes_in_a_proxy_authorization(self):
        self.assertIn("Proxy-Authorization: Digest x", self.invite("Digest x"))

    def test_the_offer_is_sdes_srtp_g711_and_never_opus(self):
        sdp = whatsapp_caller.offer_sdp("127.0.0.1", 4000, "key")
        self.assertIn("m=audio 4000 RTP/SAVP 8 0", sdp)
        self.assertIn("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:key", sdp)
        self.assertNotIn("opus", sdp.lower())


class WaitForFile(unittest.TestCase):
    def test_a_file_that_appears_before_the_deadline_lets_the_call_go(self):
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "go")
            now = [0.0]

            def sleep(seconds):
                now[0] += seconds
                if now[0] >= 1.0:
                    open(path, "w").close()

            self.assertTrue(whatsapp_caller.wait_for_file(path, 5.0, clock=lambda: now[0], sleep=sleep))
            self.assertLess(now[0], 5.0)

    def test_a_file_that_never_appears_gives_up_at_the_deadline(self):
        with tempfile.TemporaryDirectory() as directory:
            path = os.path.join(directory, "go")
            now = [0.0]

            def sleep(seconds):
                now[0] += seconds

            self.assertFalse(whatsapp_caller.wait_for_file(path, 2.0, clock=lambda: now[0], sleep=sleep))
            self.assertGreaterEqual(now[0], 2.0)


class AimedAt(unittest.TestCase):
    def test_a_media_host_replaces_the_address_and_keeps_the_port(self):
        answer = {"address": "127.0.0.1", "port": 30710, "inline": "key"}
        aimed = whatsapp_caller.aimed_at(answer, "192.0.2.10")
        self.assertEqual((aimed["address"], aimed["port"], aimed["inline"]), ("192.0.2.10", 30710, "key"))
        self.assertEqual(answer["address"], "127.0.0.1")

    def test_without_a_media_host_the_answer_is_used_as_it_came(self):
        answer = {"address": "127.0.0.1", "port": 30710}
        self.assertIs(whatsapp_caller.aimed_at(answer, None), answer)


if __name__ == "__main__":
    unittest.main()
