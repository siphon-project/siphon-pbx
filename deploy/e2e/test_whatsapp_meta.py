"""whatsapp_meta.py: the digest it checks (against RFC 2617's own example), what it answers and refuses."""

import unittest

import teams_fake
import whatsapp_fake
import whatsapp_meta

# RFC 2617 section 3.5: the worked example, MD5 with qop=auth.
RFC_2617 = {
    "username": "Mufasa", "realm": "testrealm@host.com", "password": "Circle Of Life", "method": "GET",
    "uri": "/dir/index.html", "nonce": "dcd98b7102dd2f0e8b11d0f600bfb0c093", "nonce_count": "00000001",
    "client_nonce": "0a4f113b", "qop": "auth",
}
RFC_2617_RESPONSE = "6629fae49393a05397450978507c4ef1"


def credentials(username, password, nonce, uri="sip:+15550100@wa.meta.vc"):
    response = whatsapp_meta.digest_response(username, whatsapp_meta.REALM, password, "INVITE", uri, nonce,
                                             "00000001", "abcdef", "auth")
    return ('Digest username="%s", realm="%s", nonce="%s", uri="%s", algorithm=MD5, qop=auth, nc=00000001, '
            'cnonce="abcdef", response="%s"' % (username, whatsapp_meta.REALM, nonce, uri, response))


class Digest(unittest.TestCase):
    def test_the_response_matches_the_worked_example_of_rfc_2617(self):
        self.assertEqual(whatsapp_meta.digest_response(**RFC_2617), RFC_2617_RESPONSE)

    def test_a_different_password_does_not_give_that_response(self):
        wrong = dict(RFC_2617, password="Circle Of Life!")
        self.assertNotEqual(whatsapp_meta.digest_response(**wrong), RFC_2617_RESPONSE)

    def test_the_rfc_2069_form_without_a_qop_is_a_different_value(self):
        plain = dict(RFC_2617, qop=None)
        self.assertNotEqual(whatsapp_meta.digest_response(**plain), RFC_2617_RESPONSE)


class Verification(unittest.TestCase):
    nonces = {"n1"}

    def check(self, value):
        return whatsapp_meta.verify(value, "INVITE", "+15550123", "right-password", self.nonces)

    def test_credentials_for_the_right_password_verify(self):
        self.assertEqual(self.check(credentials("+15550123", "right-password", "n1")), "ok")

    def test_the_wrong_password_the_wrong_user_a_stale_nonce_and_none_are_each_named(self):
        self.assertEqual(self.check(credentials("+15550123", "wrong-password", "n1")), "wrong response")
        self.assertEqual(self.check(credentials("15550123", "right-password", "n1")), "wrong username")
        self.assertEqual(self.check(credentials("+15550123", "right-password", "forged")), "unknown nonce")
        self.assertEqual(self.check(None), "missing")
        self.assertEqual(self.check("Basic abc"), "missing")


class Answer(unittest.TestCase):
    def test_the_answer_is_sdes_srtp_with_the_payload_type_opus_was_offered_at(self):
        offer = whatsapp_fake.offer_sdp("192.0.2.10", 4000, teams_fake.new_inline())
        answer = whatsapp_meta.answer_sdp("127.0.0.1", 5000, teams_fake.new_inline(), offer, "1")
        media = teams_fake.media_of(answer)
        self.assertEqual(media["transport"], "RTP/SAVP")
        self.assertEqual(media["payload_type"], 111)
        self.assertEqual(whatsapp_fake.rtpmaps(answer), {111: "opus/48000/2"})

    def test_an_offer_without_opus_has_no_opus_payload_type(self):
        self.assertIsNone(whatsapp_meta.opus_payload_type("m=audio 4000 RTP/SAVP 0\r\na=rtpmap:0 PCMU/8000\r\n"))


if __name__ == "__main__":
    unittest.main()
