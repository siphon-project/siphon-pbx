"""The committed `speech_like.pcap` is exactly what `speech_like_pcap.py` writes, and it is voiced audio."""

import struct
import unittest

import speech_like_pcap


class SpeechLikePcapTest(unittest.TestCase):
    def test_the_committed_file_is_what_the_generator_writes(self):
        self.assertEqual(speech_like_pcap.TARGET.read_bytes(), speech_like_pcap.build())

    def test_only_the_payloads_differ_from_the_tone_it_is_built_on(self):
        tone = speech_like_pcap.packets(speech_like_pcap.SOURCE.read_bytes())
        speech = speech_like_pcap.packets(speech_like_pcap.TARGET.read_bytes())
        self.assertEqual(len(tone), len(speech))
        offset = speech_like_pcap.PAYLOAD_OFFSET
        for (tone_header, tone_packet), (header, packet) in zip(tone, speech):
            self.assertEqual(tone_header, header)
            self.assertEqual(tone_packet[:offset], packet[:offset])
        # The control: the payloads really did change, so a copy of the tone would fail here.
        self.assertNotEqual(tone[0][1][offset:], speech[0][1][offset:])

    def test_the_voice_pauses_between_words_and_varies_within_them(self):
        samples = speech_like_pcap.voice(speech_like_pcap.RATE * 2)
        frames = [samples[i : i + 160] for i in range(0, len(samples), 160)]
        energies = [sum(sample * sample for sample in frame) / len(frame) for frame in frames]
        # Silence between words, which a tone never has.
        self.assertTrue(any(energy == 0 for energy in energies))
        # And an envelope that moves, rather than one level held.
        loud = [energy for energy in energies if energy > 0]
        self.assertGreater(max(loud), 4 * min(loud))

    def test_mulaw_matches_the_g711_table_at_its_landmarks(self):
        # G.711 mu-law: zero is 0xFF, full positive scale 0x80, full negative scale 0x00.
        self.assertEqual(speech_like_pcap.mulaw(0.0), 0xFF)
        self.assertEqual(speech_like_pcap.mulaw(1.0), 0x80)
        self.assertEqual(speech_like_pcap.mulaw(-1.0), 0x00)
        self.assertEqual(struct.pack("B", speech_like_pcap.mulaw(-0.0)), b"\xff")


if __name__ == "__main__":
    unittest.main()
