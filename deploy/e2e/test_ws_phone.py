#!/usr/bin/env python3
"""The WebSocket phone's framing, against the byte sequences RFC 6455 itself gives.

ws_phone.py is what tls.sh drives a SIP-over-WebSocket REGISTER with, so a framing bug in it would make
every assertion about the proxy meaningless. The vectors are the RFC's (sections 1.3 and 5.7), not output
of the code under test.
"""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import ws_phone  # noqa: E402


def reader_over(data, chunk=1):
    """A FrameReader over `data`, handed to it `chunk` bytes at a time, as a TCP stream may."""
    remaining = [data]

    def receive(count):
        taken, remaining[0] = remaining[0][: min(count, chunk)], remaining[0][min(count, chunk) :]
        return taken

    return ws_phone.FrameReader(receive)


class Handshake(unittest.TestCase):
    def test_the_accept_value_is_the_one_the_rfc_works_out(self):
        # RFC 6455 section 1.3.
        self.assertEqual(
            ws_phone.accept_key("dGhlIHNhbXBsZSBub25jZQ=="), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        )

    def test_the_upgrade_asks_for_the_sip_subprotocol_on_the_path_given(self):
        request = ws_phone.upgrade_request("office.example.com", "/sip", "dGhlIHNhbXBsZSBub25jZQ==")
        text = request.decode()
        self.assertTrue(text.startswith("GET /sip HTTP/1.1\r\nHost: office.example.com\r\n"))
        for line in [
            "Upgrade: websocket",
            "Connection: Upgrade",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
            "Sec-WebSocket-Version: 13",
            "Sec-WebSocket-Protocol: sip",
        ]:
            self.assertIn("\r\n%s\r\n" % line, text)
        self.assertTrue(text.endswith("\r\n\r\n"))

    def test_the_upgrade_carries_an_origin_only_when_one_is_given(self):
        without = ws_phone.upgrade_request("office.example.com", "/sip", "k").decode()
        self.assertNotIn("Origin", without)
        for origin in ["https://shop.example.com", "null"]:
            with_origin = ws_phone.upgrade_request(
                "office.example.com", "/sip", "k", origin=origin
            ).decode()
            self.assertIn("\r\nOrigin: %s\r\n" % origin, with_origin)
            self.assertTrue(with_origin.endswith("\r\n\r\n"))

    def test_what_follows_the_handshake_is_kept_for_the_first_frame(self):
        data = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n\x81\x02ab"
        head, rest = ws_phone.read_handshake_response(reader_over(data, 65536).receive)
        self.assertTrue(head.startswith("HTTP/1.1 101"))
        self.assertEqual(rest, b"\x81\x02ab")


class Frames(unittest.TestCase):
    def test_a_masked_hello_is_the_rfcs_bytes(self):
        # RFC 6455 section 5.7: a single-frame masked text message.
        mask = bytes([0x37, 0xFA, 0x21, 0x3D])
        self.assertEqual(
            ws_phone.encode_frame(ws_phone.OPCODE_TEXT, b"Hello", mask),
            bytes([0x81, 0x85, 0x37, 0xFA, 0x21, 0x3D, 0x7F, 0x9F, 0x4D, 0x51, 0x58]),
        )

    def test_an_unmasked_hello_is_the_rfcs_bytes(self):
        self.assertEqual(
            ws_phone.encode_frame(ws_phone.OPCODE_TEXT, b"Hello"),
            bytes([0x81, 0x05, 0x48, 0x65, 0x6C, 0x6C, 0x6F]),
        )

    def test_a_length_of_256_takes_the_two_byte_form_and_65536_the_eight_byte_form(self):
        # RFC 6455 section 5.7: 256 bytes of binary is 0x82 0x7E 0x0100, 64 KiB is 0x82 0x7F then 8 bytes.
        self.assertEqual(
            ws_phone.encode_frame(ws_phone.OPCODE_BINARY, bytes(256))[:4],
            bytes([0x82, 0x7E, 0x01, 0x00]),
        )
        self.assertEqual(
            ws_phone.encode_frame(ws_phone.OPCODE_BINARY, bytes(65536))[:10],
            bytes([0x82, 0x7F, 0, 0, 0, 0, 0, 1, 0, 0]),
        )

    def test_a_masked_frame_is_read_back_unmasked(self):
        frame = bytes([0x81, 0x85, 0x37, 0xFA, 0x21, 0x3D, 0x7F, 0x9F, 0x4D, 0x51, 0x58])
        self.assertEqual(
            reader_over(frame).read_message(), (ws_phone.OPCODE_TEXT, b"Hello")
        )

    def test_every_length_form_is_read_back_whatever_size_the_stream_hands_over(self):
        for size in [0, 5, 125, 126, 300, 65535, 65536, 70000]:
            payload = bytes(index % 251 for index in range(size))
            frame = ws_phone.encode_frame(ws_phone.OPCODE_BINARY, payload)
            for chunk in [1, 7, 65536]:
                with self.subTest(size=size, chunk=chunk):
                    self.assertEqual(
                        reader_over(frame, chunk).read_message(),
                        (ws_phone.OPCODE_BINARY, payload),
                    )

    def test_a_fragmented_message_is_joined_and_a_ping_between_its_fragments_comes_first(self):
        # RFC 6455 section 5.4: "Hel" (not final), a ping, then "lo" as the final continuation.
        stream = (
            bytes([0x01, 0x03]) + b"Hel"
            + bytes([0x89, 0x01]) + b"p"
            + bytes([0x80, 0x02]) + b"lo"
        )
        reader = reader_over(stream)
        self.assertEqual(reader.read_message(), (ws_phone.OPCODE_PING, b"p"))
        self.assertEqual(reader.read_message(), (ws_phone.OPCODE_TEXT, b"Hello"))

    def test_a_stream_that_ends_inside_a_frame_is_an_error_and_not_a_short_message(self):
        with self.assertRaises(ConnectionError):
            reader_over(bytes([0x81, 0x05]) + b"He").read_message()


class Register(unittest.TestCase):
    def test_a_browsers_register_names_ws_and_a_contact_that_resolves_nowhere(self):
        text = ws_phone.register_request(
            "202", "sip.example.com", "abc123", "call@ws.invalid", "tag1", 1
        ).decode()
        self.assertTrue(text.startswith("REGISTER sip:sip.example.com SIP/2.0\r\n"))
        self.assertIn("Via: SIP/2.0/WS abc123.invalid;branch=z9hG4bKabc123\r\n", text)
        self.assertRegex(text, r"Contact: <sip:[0-9a-f]{8}@abc123\.invalid;transport=ws>;expires=120\r\n")
        self.assertNotIn("Authorization", text)
        self.assertTrue(text.endswith("Content-Length: 0\r\n\r\n"))

    def test_the_answer_goes_in_the_authorization_header_before_the_end_of_the_head(self):
        text = ws_phone.register_request(
            "202", "sip.example.com", "abc123", "call@ws.invalid", "tag1", 2, "Digest x"
        ).decode()
        self.assertIn("\r\nAuthorization: Digest x\r\nContent-Length: 0\r\n\r\n", text)
        self.assertIn("CSeq: 2 REGISTER", text)


if __name__ == "__main__":
    unittest.main()
