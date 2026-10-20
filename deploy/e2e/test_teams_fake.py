"""The pure parts of teams_fake.py: what it reads off a message, which teams.sh asserts on."""

import unittest

import teams_fake


class Reading(unittest.TestCase):
    def test_the_host_of_a_contact_is_read_without_user_port_or_parameters(self):
        for contact, host in [
            ("<sip:office.sbc.example.test:5068;transport=tls>", "office.sbc.example.test"),
            ("<sip:+15550101@office.sbc.example.test;transport=tls>", "office.sbc.example.test"),
            ("sip:192.0.2.10:5068", "192.0.2.10"),
            ("<sip:[2001:db8::1]:5068;transport=tls>", "2001:db8::1"),
        ]:
            self.assertEqual(teams_fake.host_of(teams_fake.uri_of(contact)), host, contact)
        self.assertIsNone(teams_fake.host_of(teams_fake.uri_of(None)))

    def test_the_teams_user_an_invite_is_for_is_the_user_part_of_its_request_uri(self):
        # What --busy and --refuse match on: the number, whichever proxy the INVITE came through.
        for uri in ["sip:+15550103@127.0.0.4;user=phone", "sip:+15550103@sip2.pstnhub.microsoft.com:5061"]:
            self.assertEqual(teams_fake.user_of(uri), "+15550103", uri)
        self.assertIsNone(teams_fake.user_of("sip:127.0.0.4:5096"))
        self.assertIsNone(teams_fake.user_of(None))

    def test_an_sdp_says_where_its_audio_is_and_under_which_key(self):
        offer = teams_fake.sdp("192.0.2.4", 46000, "a" * 40, tag="2")
        self.assertEqual(
            teams_fake.media_of(offer),
            {
                "address": "192.0.2.4",
                "port": 46000,
                "transport": "RTP/SAVP",
                "payload_type": 0,
                "crypto_tag": "2",
                "suite": "AES_CM_128_HMAC_SHA1_80",
                "inline": "a" * 40,
            },
        )

    def test_a_plain_offer_has_no_key_and_a_lifetime_is_not_part_of_the_key(self):
        plain = "v=0\r\nc=IN IP4 192.0.2.5\r\nm=audio 40000 RTP/AVP 8 0\r\n"
        self.assertEqual(teams_fake.media_of(plain)["inline"], None)
        self.assertEqual(teams_fake.media_of(plain)["payload_type"], 8)
        keyed = plain.replace("RTP/AVP", "RTP/SAVP") + "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:KEY|2^31\r\n"
        self.assertEqual(teams_fake.media_of(keyed)["inline"], "KEY")

    def test_a_response_keeps_the_dialog_and_adds_one_to_tag(self):
        request = "\r\n".join([
            "INVITE sip:+15550101@192.0.2.4;user=phone SIP/2.0",
            "Via: SIP/2.0/TLS 192.0.2.1:5068;branch=z9hG4bK1",
            "From: <sip:+15550142@office.sbc.example.test>;tag=a",
            "To: <sip:+15550101@192.0.2.4;user=phone>",
            "Call-ID: c1",
            "CSeq: 1 INVITE",
            "Content-Length: 0",
            "",
            "",
        ])
        ringing = teams_fake.response(request, "180 Ringing")
        self.assertEqual(teams_fake.status_code(ringing), 180)
        self.assertIn(";tag=ms", teams_fake.header(ringing, "To"))
        to = teams_fake.header(ringing, "To")
        self.assertEqual(teams_fake.header(teams_fake.response(request, "200 OK", to=to), "To"), to)


if __name__ == "__main__":
    unittest.main()
