#!/usr/bin/env python3
"""The stub translator's tone and measurement, which the live translation test rests on.

The live test asserts that speech reached the translator on **both** channels and that a tone was sent on
each. Two pieces of logic here could be wrong while looking plausible, and either would make it pass while
proving nothing:

* **The tone's channels.** Each channel must carry its own pitch. A tone written to one channel only, or the
  same pitch on both, cannot tell a party hearing the translator from a party hearing the other side.
* **The measurement** is `stub_transcriber.peaks`, shared rather than copied, so what is asserted of it there
  (stride de-interleaving, silence is not speech) holds here by construction; this checks the tone survives it.
"""

import math
import struct
import unittest

import stub_translator as stub
import stub_transcriber


def zero_crossings(values: list[int]) -> int:
    return sum(1 for left, right in zip(values, values[1:]) if (left < 0) != (right < 0))


class StereoTone(unittest.TestCase):
    def test_a_frame_is_twenty_milliseconds_of_two_channels(self) -> None:
        samples = 16_000 * stub.FRAME_MS // 1000
        frame = stub.stereo_tone(samples, 16_000, 0)
        self.assertEqual(len(frame), samples * 2 * 2)

    def test_each_channel_carries_its_own_pitch(self) -> None:
        # One second at 16 kHz: a 440 Hz tone crosses zero about 880 times and an 880 Hz one about 1760.
        frame = stub.stereo_tone(16_000, 16_000, 0)
        values = struct.unpack(f"<{len(frame) // 2}h", frame)
        left, right = list(values[0::2]), list(values[1::2])
        self.assertAlmostEqual(zero_crossings(left), 880, delta=4)
        self.assertAlmostEqual(zero_crossings(right), 1760, delta=4)

    def test_the_tone_is_loud_enough_to_count_as_speech_on_both_channels(self) -> None:
        frame = stub.stereo_tone(320, 16_000, 0)
        found = stub_transcriber.peaks(frame, 2)
        self.assertTrue(all(peak >= stub_transcriber.SPEECH_PEAK for peak in found), found)
        # And not clipped, so the engine's resampler is not handed a square wave.
        self.assertTrue(all(peak < 32767 for peak in found), found)

    def test_the_tone_is_continuous_across_frames(self) -> None:
        samples = 320
        whole = stub.stereo_tone(samples * 2, 16_000, 0)
        first = stub.stereo_tone(samples, 16_000, 0)
        second = stub.stereo_tone(samples, 16_000, samples)
        self.assertEqual(whole, first + second)

    def test_the_two_channels_differ(self) -> None:
        frame = stub.stereo_tone(320, 16_000, 0)
        values = struct.unpack(f"<{len(frame) // 2}h", frame)
        self.assertNotEqual(values[0::2], values[1::2])
        self.assertTrue(math.isclose(stub.TONES_HZ[1], stub.TONES_HZ[0] * 2))


if __name__ == "__main__":
    unittest.main()
