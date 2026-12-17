"""whatsapp_fake.py: the offer it makes, the Opus frame it sends and what it records of a call."""

import argparse
import socket
import threading
import unittest

import srtp
import teams_fake
import whatsapp_fake


class Offer(unittest.TestCase):
    def setUp(self):
        self.sdp = whatsapp_fake.offer_sdp("192.0.2.10", 4000, teams_fake.new_inline())

    def test_the_offer_is_sdes_srtp_with_opus_first_and_telephone_events(self):
        media = teams_fake.media_of(self.sdp)
        self.assertEqual(media["transport"], "RTP/SAVP")
        self.assertEqual(media["suite"], "AES_CM_128_HMAC_SHA1_80")
        self.assertEqual(media["payload_type"], 111)
        self.assertEqual(whatsapp_fake.rtpmaps(self.sdp), {111: "opus/48000/2", 101: "telephone-event/8000"})

    def test_the_offer_has_no_ice_and_no_dtls(self):
        for line in ("a=ice-ufrag", "a=candidate", "a=fingerprint", "a=setup"):
            self.assertNotIn(line, self.sdp)

    def test_the_inline_key_is_thirty_bytes_srtp_accepts(self):
        media = teams_fake.media_of(self.sdp)
        srtp.Context(media["inline"])


class OpusFrame(unittest.TestCase):
    def test_the_silence_frame_is_celt_fullband_twenty_milliseconds_mono_one_frame(self):
        toc = whatsapp_fake.OPUS_SILENCE[0]
        self.assertEqual(toc >> 3, 31, "configuration 31 is CELT-only fullband 20 ms (RFC 6716 table 2)")
        self.assertEqual((toc >> 2) & 1, 0, "mono")
        self.assertEqual(toc & 3, 0, "one frame in the packet")
        self.assertEqual(whatsapp_fake.OPUS_SILENCE, bytes.fromhex("f8fffe"))
        self.assertTrue(whatsapp_fake.opus_frame_is_valid(whatsapp_fake.OPUS_SILENCE))

    def test_a_frame_the_shape_check_must_refuse(self):
        self.assertFalse(whatsapp_fake.opus_frame_is_valid(b""))
        self.assertFalse(whatsapp_fake.opus_frame_is_valid(b"\xf8"))
        self.assertFalse(whatsapp_fake.opus_frame_is_valid(b"\xf9\xff\xfe"), "frame count code 1 is two frames")
        self.assertFalse(whatsapp_fake.opus_frame_is_valid(b"\xf8" + b"\x00" * 1276))


class Peer:
    """The deployment's side of a loopback call: answers the INVITE with SDES-SRTP, sends SRTP at the fake,
    optionally sends a re-INVITE or an UPDATE, then answers the BYE."""

    def __init__(self, sock, in_dialog):
        self.sock = sock
        self.in_dialog = in_dialog
        self.connection = teams_fake.Connection(sock)
        self.media = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.media.bind(("127.0.0.1", 0))
        self.inline = teams_fake.new_inline()
        self.refusals = []
        self.heard = 0
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def run(self):
        message = self.connection.read()
        self.offer = teams_fake.media_of(teams_fake.body_of(message))
        answer = whatsapp_fake.offer_sdp("127.0.0.1", self.media.getsockname()[1], self.inline)
        self.connection.send(teams_fake.response(message, "200 OK", ["Contact: <sip:pbx@127.0.0.1:5061>"],
                                                 body=answer, to=teams_fake.header(message, "To") + ";tag=p"))
        ours = srtp.Context(self.inline)
        self.media.settimeout(0.05)
        self.sock.settimeout(0.05)
        for method in self.in_dialog:
            self.connection.send("\r\n".join([
                "%s sip:caller@127.0.0.1 SIP/2.0" % method, "Via: SIP/2.0/TLS 127.0.0.1:5061;branch=z9hG4bKp",
                "From: <sip:pbx@127.0.0.1>;tag=p", "To: <sip:caller@127.0.0.1>;tag=w",
                "Call-ID: %s" % teams_fake.header(message, "Call-ID"), "CSeq: 7 %s" % method,
                "Content-Length: 0", "", ""]))
        sequence = 0
        while True:
            self.media.sendto(ours.protect(srtp.rtp_packet(sequence, sequence * 960, 99, b"\xf8\xff\xfe", 111)),
                              (self.offer["address"], self.offer["port"]))
            sequence += 1
            try:
                data = self.media.recvfrom(4096)[0]
                if srtp.Context(self.offer["inline"]).unprotect(data) is not None:
                    self.heard += 1
            except socket.timeout:
                pass
            try:
                follow = self.connection.read()
            except socket.timeout:
                continue
            except ConnectionError:
                return
            line = teams_fake.request_line(follow)
            if line is None:
                self.refusals.append(teams_fake.status_code(follow))
            elif line[0] == "BYE":
                self.connection.send(teams_fake.response(follow, "200 OK"))
                return


def loopback_call(in_dialog):
    ours, theirs = socket.socketpair()
    peer = Peer(theirs, in_dialog)
    arguments = argparse.Namespace(call_id="loopback@fake.invalid", number="+442079460120",
                                   caller="+15550100100", sni="sip.example.test", media_address="127.0.0.1",
                                   talk=1.5, wait=5.0)
    result = {"statuses": [], "in_dialog_requests": []}
    media = whatsapp_fake.Media("127.0.0.1")
    ours.settimeout(5.0)
    whatsapp_fake.run_call(teams_fake.Connection(ours), ("127.0.0.1", 5061), media, arguments, result)
    peer.thread.join(timeout=5)
    for opened in (ours, theirs, peer.media, media.sock):
        opened.close()
    return result, peer


class Call(unittest.TestCase):
    def test_a_quiet_call_authenticates_srtp_both_ways_and_records_no_in_dialog_request(self):
        result, peer = loopback_call([])
        self.assertEqual(result["final"], 200)
        self.assertEqual(result["in_dialog_requests"], [])
        self.assertEqual(result["answer_rtpmap"][111], "opus/48000/2")
        self.assertGreater(result["media"]["authenticated"], 20)
        self.assertEqual(result["media"]["payload_types"], [111])
        self.assertGreater(sum(result["media"]["authenticated_by_second"].values()), 20)
        self.assertGreater(peer.heard, 20, "the peer authenticates what the fake sent under the offered key")
        self.assertEqual(result["bye"], 200)

    def test_a_reinvite_and_an_update_are_each_recorded_and_refused_488(self):
        result, peer = loopback_call(["INVITE", "UPDATE"])
        self.assertEqual([entry["method"] for entry in result["in_dialog_requests"]], ["INVITE", "UPDATE"])
        self.assertEqual(peer.refusals, [488, 488])

    def test_media_that_does_not_authenticate_is_received_but_not_counted(self):
        media = whatsapp_fake.Media("127.0.0.1")
        stranger = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        other = srtp.Context(teams_fake.new_inline())
        remote = {"address": "127.0.0.1", "port": 9,
                  "inline": teams_fake.new_inline(), "payload_type": 111}
        threading.Timer(0.1, lambda: stranger.sendto(
            other.protect(srtp.rtp_packet(1, 960, 5, b"\xf8\xff\xfe", 111)), ("127.0.0.1", media.port))).start()
        media.run(remote, 0.4)
        self.assertEqual(media.received, 1)
        self.assertEqual(media.authenticated, 0)
        stranger.close()
        media.sock.close()


if __name__ == "__main__":
    unittest.main()
