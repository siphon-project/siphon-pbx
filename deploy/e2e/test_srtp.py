"""srtp.py against the published known-answer vectors, not against itself.

A round trip of protect and unprotect would pass a cipher that is wrong the same way in both directions,
which is exactly the bug a hand-written AES has. These are the vectors the specifications publish; the
media engine accepting what the fake sends is the other, independent check, made in teams.sh.

Run with `python3 -m unittest discover -s deploy/e2e -p 'test_srtp.py'`.
"""

import unittest

import srtp


class Aes(unittest.TestCase):
    def test_fips_197_appendix_c1(self):
        cipher = srtp.Aes128(bytes.fromhex("000102030405060708090a0b0c0d0e0f"))
        self.assertEqual(
            cipher.encrypt_block(bytes.fromhex("00112233445566778899aabbccddeeff")).hex(),
            "69c4e0d86a7b0430d8cdb78070b4c55a",
        )

    def test_fips_197_appendix_b(self):
        cipher = srtp.Aes128(bytes.fromhex("2b7e151628aed2a6abf7158809cf4f3c"))
        self.assertEqual(
            cipher.encrypt_block(bytes.fromhex("3243f6a8885a308d313198a2e0370734")).hex(),
            "3925841d02dc09fbdc118597196a0b32",
        )

    def test_the_sbox_is_the_published_one_at_its_corners(self):
        self.assertEqual(
            [srtp.SBOX[0x00], srtp.SBOX[0x01], srtp.SBOX[0x53], srtp.SBOX[0xFF]],
            [0x63, 0x7C, 0xED, 0x16],
        )


class CounterMode(unittest.TestCase):
    def test_rfc_3711_appendix_b2(self):
        cipher = srtp.Aes128(bytes.fromhex("2b7e151628aed2a6abf7158809cf4f3c"))
        stream = srtp.keystream(cipher, bytes.fromhex("f0f1f2f3f4f5f6f7f8f9fafbfcfd0000"), 48)
        self.assertEqual(
            stream.hex(),
            "e03ead0935c95e80e166b16dd92b4eb4"
            "d23513162b02d0f72a43a2fe4a5f97ab"
            "41e95b3bb0a2e8dd477901e4fca894c0",
        )


class KeyDerivation(unittest.TestCase):
    MASTER_KEY = bytes.fromhex("e1f97a0d3e018be0d64fa32c06de4139")
    MASTER_SALT = bytes.fromhex("0ec675ad498afeebb6960b3aabe6")

    def test_rfc_3711_appendix_b3_cipher_key(self):
        self.assertEqual(
            srtp.derive(self.MASTER_KEY, self.MASTER_SALT, 0x00, 16).hex(),
            "c61e7a93744f39ee10734afe3ff7a087",
        )

    def test_rfc_3711_appendix_b3_cipher_salt(self):
        self.assertEqual(
            srtp.derive(self.MASTER_KEY, self.MASTER_SALT, 0x02, 14).hex(),
            "30cbbc08863d8c85d49db34a9ae1",
        )

    def test_rfc_3711_appendix_b3_auth_key(self):
        self.assertEqual(
            srtp.derive(self.MASTER_KEY, self.MASTER_SALT, 0x01, 20).hex(),
            "cebe321f6ff7716b6fd4ab49af256a156d38baa4",
        )


class Packets(unittest.TestCase):
    KEY = bytes(range(30))

    def test_a_protected_packet_is_encrypted_tagged_and_comes_back(self):
        sender = srtp.Context(self.KEY)
        receiver = srtp.Context(self.KEY)
        packet = srtp.rtp_packet(7, 160 * 7, 0xDEADBEEF, b"\xff" * 160)
        protected = sender.protect(packet)
        self.assertEqual(len(protected), len(packet) + srtp.AUTH_TAG_BYTES)
        self.assertEqual(protected[:12], packet[:12], "the header is not encrypted")
        self.assertNotEqual(protected[12:172], packet[12:], "the payload is")
        self.assertEqual(receiver.unprotect(protected), packet)

    def test_a_packet_under_another_key_or_altered_does_not_authenticate(self):
        packet = srtp.rtp_packet(1, 160, 1, b"\x00" * 160)
        protected = srtp.Context(self.KEY).protect(packet)
        # The control is the test above: the same packet under the same key comes back.
        self.assertIsNone(srtp.Context(bytes(30)).unprotect(protected))
        altered = bytearray(protected)
        altered[20] ^= 1
        self.assertIsNone(srtp.Context(self.KEY).unprotect(bytes(altered)))

    def test_an_inline_key_is_read_as_base64_with_any_lifetime_dropped(self):
        import base64

        inline = base64.b64encode(self.KEY).decode() + "|2^31"
        packet = srtp.rtp_packet(3, 480, 9, b"\x55" * 160)
        self.assertEqual(srtp.Context(inline).unprotect(srtp.Context(self.KEY).protect(packet)), packet)


if __name__ == "__main__":
    unittest.main()
