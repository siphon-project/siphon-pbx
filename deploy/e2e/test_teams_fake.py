"""The pure parts of teams_fake.py: what it reads off a message, which teams.sh asserts on."""

import socket
import threading
import time
import unittest

import srtp
import teams_fake


def probe(contact, via):
    return "\r\n".join([
        "OPTIONS sip:sip.pstnhub.example.test:5061;transport=tls SIP/2.0",
        "Via: %s" % via,
        "From: <sip:sbc.example.test>;tag=a",
        "To: <sip:sip.pstnhub.example.test>",
        "Call-ID: p1",
        "CSeq: 1 OPTIONS",
        "Contact: %s" % contact,
        "Content-Length: 0",
        "",
        "",
    ])


class ProbeCheck(unittest.TestCase):
    def test_a_probe_naming_the_sbc_fqdn_in_contact_and_via_is_accepted(self):
        message = probe("<sip:sbc.example.test:5068;transport=tls>",
                        "SIP/2.0/TLS sbc.example.test:5068;branch=z9hG4bK1")
        self.assertIsNone(teams_fake.probe_refusal(message, "sbc.example.test"))

    def test_a_probe_naming_a_bare_address_is_refused_in_the_contact(self):
        message = probe("<sip:192.0.2.10:5061;transport=tls>",
                        "SIP/2.0/TLS sbc.example.test:5068;branch=z9hG4bK1")
        self.assertIn("Contact", teams_fake.probe_refusal(message, "sbc.example.test"))

    def test_a_probe_naming_a_bare_address_is_refused_in_the_via(self):
        message = probe("<sip:sbc.example.test:5068;transport=tls>",
                        "SIP/2.0/TLS 192.0.2.10:5061;branch=z9hG4bK1")
        self.assertIn("Via", teams_fake.probe_refusal(message, "sbc.example.test"))

    def test_a_probe_with_no_contact_is_refused_and_a_via_host_is_read_without_port_or_parameters(self):
        message = probe("<sip:sbc.example.test>", "SIP/2.0/TLS [2001:db8::1]:5061;branch=z9hG4bK1")
        self.assertEqual(teams_fake.via_host(teams_fake.header(message, "Via")), "2001:db8::1")
        self.assertIsNotNone(teams_fake.probe_refusal(message.replace("Contact:", "X-Contact:"), "sbc.example.test"))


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

    def test_a_new_call_without_an_offer_is_a_delayed_offer_and_one_with_an_offer_or_a_dialog_is_not(self):
        head = "\r\n".join([
            "INVITE sip:+15550101@192.0.2.4;user=phone SIP/2.0",
            "Via: SIP/2.0/TLS 192.0.2.1:5068;branch=z9hG4bK1",
            "From: <sip:+15550142@office.sbc.example.test>;tag=a",
            "To: <sip:+15550101@192.0.2.4;user=phone>",
            "Call-ID: c1",
            "CSeq: 1 INVITE",
        ])
        offerless = head + "\r\nContent-Length: 0\r\n\r\n"
        offer = teams_fake.sdp("192.0.2.4", 46000, "a" * 40)
        offered = head + "\r\nContent-Type: application/sdp\r\nContent-Length: %d\r\n\r\n%s" % (len(offer), offer)
        in_dialog = offerless.replace("user=phone>\r\n", "user=phone>;tag=ms1\r\n", 1)
        self.assertTrue(teams_fake.is_a_delayed_offer(offerless))
        self.assertFalse(teams_fake.is_a_delayed_offer(offered))
        self.assertIn(";tag=ms1", teams_fake.header(in_dialog, "To"))
        self.assertFalse(teams_fake.is_a_delayed_offer(in_dialog))


BASE = "sbc.example.test"
DERIVED = "office.sbc.example.test"


def request(via_host, contact_host, contact_port="5068", method="INVITE"):
    contact = "Contact: <sip:%s:%s;transport=tls>\r\n" % (contact_host, contact_port) if contact_host else ""
    return (
        "%s sip:+15550101@192.0.2.40;user=phone SIP/2.0\r\n"
        "Via: SIP/2.0/TLS %s:5068;branch=z9hG4bK1\r\n%s\r\n" % (method, via_host, contact)
    )


class Reinvite(unittest.TestCase):
    def test_an_invite_inside_a_dialog_is_a_reinvite_and_a_new_call_is_not(self):
        inside = "INVITE sip:192.0.2.4:5096 SIP/2.0\r\nTo: <sip:+15550101@192.0.2.4>;tag=ms0a1b2c3d\r\n\r\n"
        new_call = "INVITE sip:+15550101@192.0.2.4 SIP/2.0\r\nTo: <sip:+15550101@192.0.2.4>\r\n\r\n"
        self.assertTrue(teams_fake.is_a_reinvite(inside))
        self.assertFalse(teams_fake.is_a_reinvite(new_call))

    def test_a_response_inside_the_dialog_keeps_the_one_to_tag_it_has(self):
        inside = ("INVITE sip:192.0.2.4:5096 SIP/2.0\r\nVia: SIP/2.0/TLS 192.0.2.1\r\nFrom: <sip:a@x>;tag=a\r\n"
                  "To: <sip:+15550101@192.0.2.4>;tag=ms0a1b2c3d\r\nCall-ID: c\r\nCSeq: 2 INVITE\r\n\r\n")
        answered = teams_fake.response(inside, "200 OK")
        to = [line for line in answered.split("\r\n") if line.startswith("To:")][0]
        self.assertEqual(to.count(";tag="), 1)
        self.assertIn(";tag=ms0a1b2c3d", to)

    def test_a_re_offer_moves_the_media_to_its_address_and_key(self):
        # The join of a consult re-offers the Teams leg from another engine call: a new port and a new
        # a=crypto key (RFC 4568 section 7.1.4). The fake has to send there and check SRTP under that key,
        # or it reports the media after the join as failing authentication.
        first, second = socket.socket(socket.AF_INET, socket.SOCK_DGRAM), \
            socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        for engine in (first, second):
            engine.bind(("127.0.0.1", 0))
            engine.settimeout(0.05)
        first_key, second_key = teams_fake.new_inline(), teams_fake.new_inline()
        media = teams_fake.Media("127.0.0.1")
        running = threading.Thread(target=media.run, args=(
            {"address": "127.0.0.1", "port": first.getsockname()[1], "payload_type": 0, "inline": first_key},
            1.0))
        running.start()
        time.sleep(0.2)
        media.follow({"address": "127.0.0.1", "port": second.getsockname()[1], "payload_type": 0,
                      "inline": second_key})
        before = media.authenticated
        engine_key = srtp.Context(second_key)
        heard = 0
        for sequence in range(20):
            second.sendto(engine_key.protect(srtp.rtp_packet(sequence, sequence * 160, 7, b"\xff" * 160, 0)),
                          ("127.0.0.1", media.port))
            try:
                second.recvfrom(4096)
                heard += 1
            except socket.timeout:
                pass
        running.join()
        first.close()
        second.close()
        self.assertGreater(heard, 0)
        self.assertGreaterEqual(media.authenticated - before, 15)

    def test_the_audio_it_sends_carries_the_payload_type_it_answered_not_the_one_the_offer_led_with(self):
        # A consult's early offer leads with Opus (111) and the fake answers G.711 only, so what it sends is
        # PCMU and must say so: an engine that decodes the answered format refuses a packet marked 111.
        engine = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        engine.bind(("127.0.0.1", 0))
        engine.settimeout(0.5)
        engine_key = teams_fake.new_inline()
        media = teams_fake.Media("127.0.0.1")
        running = threading.Thread(target=media.run, args=(
            {"address": "127.0.0.1", "port": engine.getsockname()[1], "payload_type": 111,
             "inline": engine_key},
            0.3))
        running.start()
        data, _ = engine.recvfrom(4096)
        running.join()
        engine.close()
        packet = srtp.Context(media.inline).unprotect(data)
        self.assertIsNotNone(packet)
        self.assertEqual(packet[1] & 0x7F, 0)


class IdentityFault(unittest.TestCase):
    def check(self, message, certificate=BASE):
        return teams_fake.identity_fault(message, certificate, BASE, "5068")

    def test_a_derived_trunk_identity_passes(self):
        self.assertIsNone(self.check(request(DERIVED, DERIVED)))

    def test_the_base_identity_passes(self):
        self.assertIsNone(self.check(request(BASE, BASE, method="OPTIONS")))

    def test_a_request_without_a_contact_is_judged_on_its_via_and_connection(self):
        self.assertIsNone(self.check(request(DERIVED, None, method="BYE")))

    def test_a_bare_address_in_the_via_is_a_fault(self):
        self.assertIn("Via", self.check(request("192.0.2.10", DERIVED)))

    def test_a_contact_on_the_phones_port_is_a_fault(self):
        self.assertIn("Contact port", self.check(request(DERIVED, DERIVED, "5061")))

    def test_a_contact_naming_another_host_is_a_fault(self):
        self.assertIn("Contact host", self.check(request(DERIVED, "other.example.test")))

    def test_a_name_that_only_ends_like_the_sbc_is_a_fault(self):
        self.assertIn("Via", self.check(request("notsbc.example.test", DERIVED)))

    def test_a_connection_without_the_sbc_certificate_is_a_fault(self):
        self.assertIn("certificate", self.check(request(DERIVED, DERIVED), certificate="phones.example.test"))

    def test_nothing_is_judged_when_no_sbc_is_named(self):
        self.assertIsNone(teams_fake.identity_fault(request("192.0.2.10", None), None, "", ""))



if __name__ == "__main__":
    unittest.main()
