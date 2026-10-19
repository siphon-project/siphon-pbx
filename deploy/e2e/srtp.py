"""SDES-SRTP for deploy/e2e/teams_fake.py, in the standard library alone.

The fake Microsoft Teams peer has to send and receive real SRTP: Direct Routing is SRTP only, and a peer
that only signalled SRTP and sent nothing would prove the call's signalling and none of its audio. The
standard library has HMAC-SHA1 and no AES, so AES-128 is written out here (FIPS-197), and on top of it
the one crypto suite the media engine offers Teams: AES_CM_128_HMAC_SHA1_80 (RFC 3711 and RFC 4568).

Slow, and that does not matter: a call's worth of 20 ms packets is fifty a second. Correct is what
matters, and test_srtp.py holds this to the published known-answer vectors (FIPS-197 Appendix C.1, RFC
3711 Appendix B.2 and B.3) rather than to a round trip, which a shared bug would pass. The media engine
accepting what this sends and this accepting what the engine sends is the second, independent check.

Only what a single, short call needs: one master key, no MKI, the rollover counter assumed zero (a call
of 65 536 packets at 20 ms is over twenty minutes, and the e2e calls are seconds long), and no replay list.
"""

import hashlib
import hmac
import struct

AUTH_TAG_BYTES = 10
MASTER_KEY_BYTES = 16
MASTER_SALT_BYTES = 14


def _multiply(a, b):
    """Multiplication in GF(2^8) under the AES polynomial."""
    result = 0
    while b:
        if b & 1:
            result ^= a
        a = ((a << 1) ^ 0x1B) & 0xFF if a & 0x80 else a << 1
        b >>= 1
    return result


def _sbox():
    """The AES S-box, built from its definition (multiplicative inverse, then the affine map) rather than
    typed out, so there is no table to mistype."""
    box = []
    for value in range(256):
        inverse = 0
        if value:
            inverse = next(candidate for candidate in range(1, 256) if _multiply(value, candidate) == 1)
        transformed = inverse
        for shift in range(1, 5):
            transformed ^= ((inverse << shift) | (inverse >> (8 - shift))) & 0xFF
        box.append(transformed ^ 0x63)
    return box


SBOX = _sbox()


def _expand(key):
    """The AES-128 key schedule: eleven round keys of sixteen bytes."""
    words = [list(key[index:index + 4]) for index in range(0, 16, 4)]
    constant = 1
    for index in range(4, 44):
        word = list(words[index - 1])
        if index % 4 == 0:
            word = word[1:] + word[:1]
            word = [SBOX[byte] for byte in word]
            word[0] ^= constant
            constant = _multiply(constant, 2)
        words.append([a ^ b for a, b in zip(words[index - 4], word)])
    return [sum(words[round_ * 4:round_ * 4 + 4], []) for round_ in range(11)]


class Aes128:
    """AES-128, encryption only: counter mode never decrypts a block."""

    def __init__(self, key):
        if len(key) != 16:
            raise ValueError("an AES-128 key is sixteen bytes")
        self.round_keys = _expand(key)

    def encrypt_block(self, block):
        state = [byte ^ key for byte, key in zip(block, self.round_keys[0])]
        for round_ in range(1, 11):
            state = [SBOX[byte] for byte in state]
            # ShiftRows, the state held column by column.
            state = [state[(column * 4 + row * 5) % 16] for column in range(4) for row in range(4)]
            if round_ != 10:
                mixed = []
                for column in range(4):
                    a = state[column * 4:column * 4 + 4]
                    mixed += [
                        _multiply(a[0], 2) ^ _multiply(a[1], 3) ^ a[2] ^ a[3],
                        a[0] ^ _multiply(a[1], 2) ^ _multiply(a[2], 3) ^ a[3],
                        a[0] ^ a[1] ^ _multiply(a[2], 2) ^ _multiply(a[3], 3),
                        _multiply(a[0], 3) ^ a[1] ^ a[2] ^ _multiply(a[3], 2),
                    ]
                state = mixed
            state = [byte ^ key for byte, key in zip(state, self.round_keys[round_])]
        return bytes(state)


def keystream(cipher, iv, length):
    """AES in counter mode from the 128-bit `iv` (RFC 3711 section 4.1.1): the IV, then the IV plus one,
    and so on, each block encrypted."""
    out = bytearray()
    counter = int.from_bytes(iv, "big")
    while len(out) < length:
        out += cipher.encrypt_block(counter.to_bytes(16, "big"))
        counter = (counter + 1) % (1 << 128)
    return bytes(out[:length])


def derive(master_key, master_salt, label, length):
    """One session key from the master key and salt (RFC 3711 section 4.3.1, key derivation rate 0, so
    the index term is zero): AES-CM keyed by the master key, from the IV `(label << 48 ^ salt) << 16`."""
    x = (label << 48) ^ int.from_bytes(master_salt, "big")
    return keystream(Aes128(master_key), (x << 16).to_bytes(16, "big"), length)


class Context:
    """One direction of one SRTP stream: the session keys derived from an `inline:` key, and the
    transform for packets in that direction."""

    def __init__(self, inline):
        material = inline if isinstance(inline, bytes) else _decode_inline(inline)
        if len(material) != MASTER_KEY_BYTES + MASTER_SALT_BYTES:
            raise ValueError("an AES_CM_128 inline key is thirty bytes of key and salt")
        master_key = material[:MASTER_KEY_BYTES]
        master_salt = material[MASTER_KEY_BYTES:]
        self.cipher = Aes128(derive(master_key, master_salt, 0x00, 16))
        self.auth_key = derive(master_key, master_salt, 0x01, 20)
        self.salt = derive(master_key, master_salt, 0x02, 14)

    def _crypt(self, ssrc, index, payload):
        iv = (int.from_bytes(self.salt, "big") << 16) ^ (ssrc << 64) ^ (index << 16)
        stream = keystream(self.cipher, iv.to_bytes(16, "big"), len(payload))
        return bytes(a ^ b for a, b in zip(payload, stream))

    def _tag(self, authenticated, roc):
        mac = hmac.new(self.auth_key, authenticated + struct.pack("!I", roc), hashlib.sha1)
        return mac.digest()[:AUTH_TAG_BYTES]

    def protect(self, rtp, roc=0):
        """An RTP packet as SRTP: the payload encrypted, the tag appended."""
        header_length = rtp_header_length(rtp)
        sequence, ssrc = struct.unpack("!H4xI", rtp[2:12])
        index = (roc << 16) | sequence
        encrypted = rtp[:header_length] + self._crypt(ssrc, index, rtp[header_length:])
        return encrypted + self._tag(encrypted, roc)

    def unprotect(self, srtp, roc=0):
        """An SRTP packet as RTP, or `None` when its tag does not authenticate."""
        if len(srtp) < 12 + AUTH_TAG_BYTES:
            return None
        body, tag = srtp[:-AUTH_TAG_BYTES], srtp[-AUTH_TAG_BYTES:]
        if not hmac.compare_digest(self._tag(body, roc), tag):
            return None
        header_length = rtp_header_length(body)
        sequence, ssrc = struct.unpack("!H4xI", body[2:12])
        index = (roc << 16) | sequence
        return body[:header_length] + self._crypt(ssrc, index, body[header_length:])


def rtp_header_length(packet):
    """The fixed header, the CSRC list and any header extension."""
    count = packet[0] & 0x0F
    length = 12 + 4 * count
    if packet[0] & 0x10:
        words = struct.unpack("!H", packet[length + 2:length + 4])[0]
        length += 4 + 4 * words
    return length


def _decode_inline(text):
    import base64

    return base64.b64decode(text.split("|")[0])


def rtp_packet(sequence, timestamp, ssrc, payload, payload_type=0):
    """A plain RTP packet: version 2, no padding, extension or CSRC."""
    return struct.pack("!BBHII", 0x80, payload_type & 0x7F, sequence & 0xFFFF, timestamp & 0xFFFFFFFF,
                       ssrc) + payload
