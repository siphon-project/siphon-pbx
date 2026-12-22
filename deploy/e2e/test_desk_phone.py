#!/usr/bin/env python3
"""desk_phone.py: its G.711 against the standard's own values, its reading of an offer, and its media against
a stand-in for the engine.

A-law is checked against values ITU-T G.711 fixes (the smallest and the largest magnitude of each sign, and
zero) rather than against a round trip through the code's own encoder and decoder, which would pass with both
wrong in the same way.
"""

import base64
import math
import os
import secrets
import socket
import sys
import time
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import desk_phone  # noqa: E402
import srtp  # noqa: E402


class Alaw(unittest.TestCase):
    def test_the_values_the_standard_fixes(self):
        # G.711 table 1a: code 0xD5 is +8 and 0x55 is -8 (the smallest magnitudes, quantisation step 2*4),
        # 0xAA is +32256 and 0x2A is -32256 (the largest).
        self.assertEqual(desk_phone.alaw_decode(0xD5), 8)
        self.assertEqual(desk_phone.alaw_decode(0x55), -8)
        self.assertEqual(desk_phone.alaw_decode(0xAA), 32256)
        self.assertEqual(desk_phone.alaw_decode(0x2A), -32256)

    def test_zero_encodes_to_the_codeword_for_the_smallest_positive_step(self):
        self.assertEqual(desk_phone.alaw_encode(0), 0xD5)
        self.assertEqual(desk_phone.alaw_encode(-1), 0x55)

    def test_the_largest_samples_saturate_at_the_largest_codewords(self):
        self.assertEqual(desk_phone.alaw_encode(32767), 0xAA)
        self.assertEqual(desk_phone.alaw_encode(-32768), 0x2A)

    def test_a_loud_sample_comes_back_within_its_segments_quantisation_step(self):
        for sample in (100, 1000, 8000, 20000, -100, -1000, -8000, -20000):
            decoded = desk_phone.alaw_decode(desk_phone.alaw_encode(sample))
            # The step in the top segments is 1024 at 16 bits; a quarter of it each way is the bound.
            self.assertLessEqual(abs(decoded - sample), max(16, abs(sample) // 16), sample)

    def test_decoding_is_odd_symmetric_so_a_tone_has_no_offset(self):
        for byte in range(256):
            self.assertEqual(desk_phone.alaw_decode(byte ^ 0x80), -desk_phone.alaw_decode(byte), byte)


class Tone(unittest.TestCase):
    def test_a_packet_is_twenty_milliseconds_and_decodes_to_the_tones_level(self):
        packet = desk_phone.tone_packet(0)
        self.assertEqual(len(packet), 160)
        # A sine of peak 8000 has an rms of 8000 / sqrt(2) = 5657; the codec's step moves it a little.
        self.assertAlmostEqual(desk_phone.rms([packet]), 5657, delta=300)

    def test_silence_and_nothing_have_no_level(self):
        self.assertEqual(desk_phone.rms([]), 0.0)
        # 0xD5 is +8 and 0x55 is -8: the nearest A-law has to silence, so not zero but a rounding error.
        self.assertLess(desk_phone.rms([bytes([0xD5]) * 160]), 10)

    def test_consecutive_packets_continue_the_same_wave(self):
        # Sample 160 is where packet 1 starts: the tone is one waveform cut into packets, not the same
        # packet repeated (which would put a click every twenty milliseconds).
        whole = bytes(
            desk_phone.alaw_encode(int(desk_phone.TONE_PEAK * math.sin(2 * math.pi * 440 * n / 8000)))
            for n in range(320)
        )
        self.assertEqual(desk_phone.tone_packet(0) + desk_phone.tone_packet(1), whole)


OFFER = "\r\n".join(
    [
        "v=0",
        "o=- 1 1 IN IP4 127.0.0.1",
        "s=-",
        "c=IN IP4 127.0.0.1",
        "t=0 0",
        "m=audio 30012 RTP/SAVP 9 8 0",
        "a=rtpmap:9 G722/8000",
        "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:%s" % base64.b64encode(bytes(range(30))).decode(),
        "",
    ]
)


class Offer(unittest.TestCase):
    def test_it_reads_where_to_send_the_transport_the_types_and_the_key(self):
        offer = desk_phone.parse_offer(OFFER)
        self.assertEqual(offer["address"], "127.0.0.1")
        self.assertEqual(offer["port"], 30012)
        self.assertEqual(offer["transport"], "RTP/SAVP")
        self.assertEqual(offer["payload_types"], [9, 8, 0])
        self.assertEqual(offer["crypto_tag"], "1")
        self.assertEqual(base64.b64decode(offer["inline"]), bytes(range(30)))
        self.assertFalse(offer["webrtc"], "a desk phone's offer carries no ICE and no fingerprint")

    def test_it_tells_a_webrtc_offer_from_a_desk_phones_by_ice_and_the_fingerprint(self):
        for attribute in ("a=ice-ufrag:abcd", "a=ice-lite", "a=candidate:1 1 UDP 1 127.0.0.1 4000 typ host", "a=fingerprint:sha-256 AA"):
            offer = desk_phone.parse_offer(OFFER + attribute + "\r\n")
            self.assertTrue(offer["webrtc"], attribute)

    def test_it_reads_a_plain_offer_as_one_with_no_key(self):
        offer = desk_phone.parse_offer("v=0\r\nc=IN IP4 192.0.2.1\r\nm=audio 4000 RTP/AVP 0\r\n")
        self.assertIsNone(offer["inline"])
        self.assertEqual(offer["payload_types"], [0])

    def test_it_reads_no_offer_where_there_is_none(self):
        self.assertIsNone(desk_phone.parse_offer(""))
        self.assertIsNone(desk_phone.parse_offer("v=0\r\ns=-\r\n"))

    def test_it_picks_pcma_over_pcmu_and_refuses_what_it_cannot_decode(self):
        self.assertEqual(desk_phone.choose_payload_type([9, 0, 8]), desk_phone.PCMA)
        self.assertEqual(desk_phone.choose_payload_type([9, 0]), desk_phone.PCMU)
        self.assertIsNone(desk_phone.choose_payload_type([9, 111]))

    def test_the_answer_names_one_codec_the_offers_transport_and_a_key_of_its_own(self):
        offer = desk_phone.parse_offer(OFFER)
        answer = desk_phone.answer_sdp("127.0.0.1", 41000, 8, offer, "QUJD")
        self.assertIn("m=audio 41000 RTP/SAVP 8", answer)
        self.assertIn("a=rtpmap:8 PCMA/8000", answer)
        self.assertIn("a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:QUJD", answer)
        self.assertNotIn(offer["inline"], answer, "the answer is keyed with this phone's key, not the offer's")


INVITE = "\r\n".join(
    [
        "INVITE sip:202@198.51.100.7:5061;transport=tls SIP/2.0",
        "Via: SIP/2.0/TLS 192.0.2.10:5061;branch=z9hG4bKabc",
        "Record-Route: <sip:192.0.2.10:5061;transport=tls;lr>",
        "Record-Route: <sip:192.0.2.11:5061;transport=tls;lr>",
        'From: "Test Caller" <sip:+15550142@office.test>;tag=caller1',
        "To: <sip:202@office.test>",
        "Call-ID: call-1@example.invalid",
        "CSeq: 1 INVITE",
        "Contact: <sip:+15550142@192.0.2.10:5061;transport=tls>",
        "Content-Length: 0",
        "",
        "",
    ]
)


class Transfer(unittest.TestCase):
    """The REFER this phone sends and the NOTIFY it reads, against what RFC 3515 and RFC 3261 section 12.2.1.1
    fix, written out by hand rather than built by the code under test."""

    def request(self):
        return desk_phone.refer_request(
            INVITE,
            "<sip:202@198.51.100.7:5061;transport=tls>",
            "phonetag",
            "sip:203@office.test",
            "z9hG4bKnew",
            "198.51.100.7:5061",
        )

    def test_the_refer_goes_down_the_dialog_the_phone_answered_with_the_roles_swapped(self):
        lines = self.request().split("\r\n")
        self.assertEqual(lines[0], "REFER sip:+15550142@192.0.2.10:5061;transport=tls SIP/2.0")
        self.assertIn("Via: SIP/2.0/TLS 198.51.100.7:5061;branch=z9hG4bKnew", lines)
        self.assertIn("From: <sip:202@office.test>;tag=phonetag", lines)
        self.assertIn('To: "Test Caller" <sip:+15550142@office.test>;tag=caller1', lines)
        self.assertIn("Call-ID: call-1@example.invalid", lines)
        self.assertIn("CSeq: 1 REFER", lines)

    def test_the_refer_names_the_target_and_the_referrer_and_follows_the_route_set_in_the_order_received(self):
        lines = self.request().split("\r\n")
        self.assertIn("Refer-To: <sip:203@office.test>", lines)
        self.assertIn("Referred-By: <sip:202@office.test>", lines)
        routes = [line for line in lines if line.startswith("Route:")]
        self.assertEqual(
            routes,
            ["Route: <sip:192.0.2.10:5061;transport=tls;lr>", "Route: <sip:192.0.2.11:5061;transport=tls;lr>"],
        )
        self.assertTrue(self.request().endswith("Content-Length: 0\r\n\r\n"))

    def test_a_dialog_with_no_record_route_gets_no_route(self):
        # The control for the route test: nothing in the INVITE, nothing invented.
        bare = INVITE.replace("Record-Route: <sip:192.0.2.10:5061;transport=tls;lr>\r\n", "").replace(
            "Record-Route: <sip:192.0.2.11:5061;transport=tls;lr>\r\n", ""
        )
        request = desk_phone.refer_request(bare, "<sip:202@198.51.100.7:5061>", "t", "sip:203@x", "b", "h:1")
        self.assertNotIn("Route:", request)

    def test_it_reads_the_status_a_notify_reports_from_its_sipfrag(self):
        notify = "NOTIFY sip:x SIP/2.0\r\nContent-Type: message/sipfrag\r\n\r\nSIP/2.0 200 OK\r\n"
        self.assertEqual(desk_phone.sipfrag_status(notify), "SIP/2.0 200 OK")
        trying = "NOTIFY sip:x SIP/2.0\r\n\r\nSIP/2.0 100 Trying\r\n"
        self.assertEqual(desk_phone.sipfrag_status(trying), "SIP/2.0 100 Trying")

    def test_a_notify_with_no_sipfrag_reports_no_status(self):
        self.assertIsNone(desk_phone.sipfrag_status("NOTIFY sip:x SIP/2.0\r\nContent-Length: 0\r\n\r\n"))
        self.assertIsNone(desk_phone.sipfrag_status("NOTIFY sip:x SIP/2.0\r\n\r\nnot a status line\r\n"))
        self.assertIsNone(desk_phone.sipfrag_status("NOTIFY sip:x SIP/2.0\r\n"))


class MediaAgainstTheEngine(unittest.TestCase):
    """The phone's media thread talking to a socket standing in for the engine, with the keys the way round
    SDES gives them: the engine sent its key in the offer, the phone sent its own in the answer."""

    def test_the_phone_sends_a_tone_under_its_key_and_hears_one_under_the_engines(self):
        engine = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        engine.bind(("127.0.0.1", 0))
        engine.settimeout(0.05)
        engine_key = base64.b64encode(secrets.token_bytes(30)).decode()
        offer = {
            "address": "127.0.0.1",
            "port": engine.getsockname()[1],
            "transport": "RTP/SAVP",
            "payload_types": [8],
            "crypto_tag": "1",
            "crypto_suite": "AES_CM_128_HMAC_SHA1_80",
            "inline": engine_key,
        }
        media = desk_phone.Media()
        media.start(offer, desk_phone.PCMA)
        engine_sends = srtp.Context(engine_key)
        engine_hears = srtp.Context(media.inline)
        heard_from_phone = []
        deadline = time.monotonic() + 1.0
        sequence = 0
        phone_address = None
        while time.monotonic() < deadline:
            try:
                data, phone_address = engine.recvfrom(4096)
                plain = engine_hears.unprotect(data)
                if plain is not None:
                    heard_from_phone.append(plain[srtp.rtp_header_length(plain):])
            except socket.timeout:
                pass
            if phone_address is not None:
                packet = srtp.rtp_packet(sequence, sequence * 160, 0xABCD, desk_phone.tone_packet(sequence), 8)
                engine.sendto(engine_sends.protect(packet), ("127.0.0.1", media.port))
                sequence += 1
                time.sleep(0.02)
        media.finish()
        engine.close()
        summary = media.summary()
        self.assertGreater(len(heard_from_phone), 10, "the engine authenticated the phone's packets")
        self.assertAlmostEqual(desk_phone.rms(heard_from_phone), 5657, delta=300)
        self.assertGreater(summary["authenticated"], 5, "the phone authenticated the engine's packets")
        self.assertEqual(summary["payload_types"], [8])
        self.assertAlmostEqual(summary["rms"], 5657, delta=300)

    def test_packets_under_somebody_elses_key_are_counted_received_and_not_authenticated(self):
        # The control for the test above: a stranger's packets reach the socket and are not credited as audio.
        stranger = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        stranger.bind(("127.0.0.1", 0))
        offer = {
            "address": "127.0.0.1",
            "port": stranger.getsockname()[1],
            "transport": "RTP/SAVP",
            "payload_types": [8],
            "crypto_tag": "1",
            "crypto_suite": "AES_CM_128_HMAC_SHA1_80",
            "inline": base64.b64encode(secrets.token_bytes(30)).decode(),
        }
        media = desk_phone.Media()
        media.start(offer, desk_phone.PCMA)
        wrong = srtp.Context(base64.b64encode(secrets.token_bytes(30)).decode())
        for sequence in range(20):
            packet = srtp.rtp_packet(sequence, sequence * 160, 0x1, desk_phone.tone_packet(sequence), 8)
            stranger.sendto(wrong.protect(packet), ("127.0.0.1", media.port))
            time.sleep(0.01)
        time.sleep(0.2)
        media.finish()
        stranger.close()
        summary = media.summary()
        self.assertGreater(summary["received"], 10)
        self.assertEqual(summary["authenticated"], 0)
        self.assertEqual(summary["rms"], 0.0)


if __name__ == "__main__":
    unittest.main()
