#!/usr/bin/env python3
"""Write `speech_like.pcap`: twelve seconds of synthetic voiced audio a speech classifier takes for speech.

`voicemail.pcap`, which the other caller scenarios play, is a steady tone. That proves media flows, but the
media engine's neural speech detector (a Silero VAD v5 forward pass) is built to say a tone is not speech,
so a call playing it never produces a `speech_started` edge. The voice-bot media step needs a caller the
engine *does* hear speaking, as the positive control for a bot that must not be sent those edges.

So this synthesises vowels the way a voice makes them, rather than shipping a recording: a glottal-like
sawtooth source at a wandering pitch (about 120 Hz, with slow drift and vibrato), through three formant
resonators gliding between five vowels at four syllables a second, under a syllabic envelope, with a short
pause between words. Measured against siphon-rtp 0.15.2's own detector, after a G.711 round trip at 8 kHz:
about two frames in three read as speech, where the tone reads as none.

Deterministic (a fixed seed), so the committed file is exactly what this writes and a test holds the two
together. The packet headers are `voicemail.pcap`'s own, so only the RTP payloads differ and SIPp plays it
the same way: PCMU, 20 ms, 600 packets.

    python3 speech_like_pcap.py            # rewrites speech_like.pcap beside this file
"""

from __future__ import annotations

import math
import random
import struct
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "voicemail.pcap"
TARGET = HERE / "speech_like.pcap"

RATE = 8000
SAMPLES_PER_PACKET = 160
# Ethernet, IPv4 and UDP headers, then the 12-byte RTP header: the payload starts here in every packet.
PAYLOAD_OFFSET = 14 + 20 + 8 + 12

# Formants (F1, F2, F3) of five vowels, in Hz.
VOWELS = [(730, 1090, 2440), (270, 2290, 3010), (300, 870, 2240), (530, 1840, 2480), (570, 840, 2410)]
BANDWIDTHS = (80, 100, 140)
GAINS = (1.0, 0.6, 0.3)


def resonator(frequency: float, bandwidth: float) -> tuple[float, float, float]:
    """A two-pole resonator's coefficients (Klatt's form)."""
    radius = math.exp(-math.pi * bandwidth / RATE)
    c = -radius * radius
    b = 2 * radius * math.cos(2 * math.pi * frequency / RATE)
    return 1 - b - c, b, c


def voice(count: int) -> list[float]:
    """`count` samples of synthetic speech, peak-normalised to 0.5 of full scale."""
    rng = random.Random(7)
    states = [[0.0, 0.0] for _ in BANDWIDTHS]
    phase = 0.0
    out = []
    for index in range(count):
        t = index / RATE
        syllable = t * 4.0
        which = int(syllable) % len(VOWELS)
        progress = syllable - int(syllable)
        in_word = (t % 1.2) < 0.95
        envelope = math.sin(math.pi * progress) ** 0.6 if in_word else 0.0
        pitch = 120 + 25 * math.sin(2 * math.pi * 0.7 * t) + 8 * math.sin(2 * math.pi * 5.3 * t)
        phase += (pitch + rng.gauss(0, 1.5)) / RATE
        if phase >= 1:
            phase -= 1
        source = (1 - 2 * phase) * 0.8 + rng.gauss(0, 0.05)
        glide = progress**2
        here, there = VOWELS[which], VOWELS[(which + 1) % len(VOWELS)]
        sample = 0.0
        for formant, state in enumerate(states):
            frequency = here[formant] * (1 - glide) + there[formant] * glide
            a, b, c = resonator(frequency, BANDWIDTHS[formant])
            value = a * source + b * state[0] + c * state[1]
            state[1], state[0] = state[0], value
            sample += value * GAINS[formant]
        out.append(sample * envelope)
    peak = max(abs(sample) for sample in out) or 1.0
    return [sample / peak * 0.5 for sample in out]


def mulaw(sample: float) -> int:
    """G.711 mu-law encoding of one sample in [-1, 1]."""
    value = int(max(-32768, min(32767, round(sample * 32767))))
    sign = 0x80 if value < 0 else 0
    magnitude = min(abs(value), 32635) + 0x84
    exponent = 7
    for bit in range(7, -1, -1):
        if magnitude & (0x4000 >> (7 - bit)):
            exponent = bit
            break
    mantissa = (magnitude >> (exponent + 3)) & 0x0F
    return ~(sign | (exponent << 4) | mantissa) & 0xFF


def packets(data: bytes) -> list[tuple[bytes, bytes]]:
    """Each packet of a classic little-endian pcap: its 16-byte record header and its bytes."""
    offset = 24
    out = []
    while offset < len(data):
        header = data[offset : offset + 16]
        captured = struct.unpack("<I", header[8:12])[0]
        out.append((header, data[offset + 16 : offset + 16 + captured]))
        offset += 16 + captured
    return out


def build() -> bytes:
    """`voicemail.pcap` with every RTP payload replaced by the synthetic voice."""
    data = SOURCE.read_bytes()
    records = packets(data)
    samples = voice(len(records) * SAMPLES_PER_PACKET)
    out = bytearray(data[:24])
    for index, (header, packet) in enumerate(records):
        chunk = samples[index * SAMPLES_PER_PACKET : (index + 1) * SAMPLES_PER_PACKET]
        payload = bytes(mulaw(sample) for sample in chunk)
        if len(packet) != PAYLOAD_OFFSET + len(payload):
            raise ValueError(f"packet {index} is not a 20 ms PCMU packet")
        out += header + packet[:PAYLOAD_OFFSET] + payload
    return bytes(out)


if __name__ == "__main__":
    TARGET.write_bytes(build())
    print(f"wrote {TARGET.name}", file=sys.stderr)
