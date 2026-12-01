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

import argparse
import math
import socket
import struct
import threading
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


class ConcurrentStreams(unittest.TestCase):
    """Two calls translated at once are two streams served at once, which is what a cap above one lets happen."""

    def serve(self, connections: int, clients: int, accept_secs: float = 5.0):
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.bind(("127.0.0.1", 0))
        listener.listen(4)
        arguments = argparse.Namespace(connections=connections, accept_secs=accept_secs)
        # Each stream waits for the others to be in, so streams served one after another could never finish:
        # the barrier is what makes this a statement about concurrency and not about order.
        barrier = threading.Barrier(clients, timeout=3)

        def serve_one(connection: socket.socket, _arguments: argparse.Namespace) -> dict:
            barrier.wait()
            return {"channels": 2, "served": connection.recv(8).decode()}

        results: list[list[dict]] = []
        server = threading.Thread(
            target=lambda: results.append(stub.serve_streams(listener, arguments, serve_one)), daemon=True
        )
        server.start()
        port = listener.getsockname()[1]
        peers = []
        for index in range(clients):
            peer = socket.create_connection(("127.0.0.1", port), timeout=3)
            peer.sendall(f"stream-{index}".encode())
            peers.append(peer)
        server.join(timeout=10)
        for peer in peers:
            peer.close()
        listener.close()
        self.assertFalse(server.is_alive(), "the server did not finish")
        return results[0]

    def test_two_streams_are_served_at_the_same_time_and_reported_in_the_order_accepted(self) -> None:
        streams = self.serve(connections=2, clients=2)
        self.assertEqual([stream["served"] for stream in streams], ["stream-0", "stream-1"])

    def test_a_second_stream_that_never_comes_leaves_one_served_and_the_server_finishes(self) -> None:
        # The positive control beside the one above: with only one client the barrier is of one, and the server
        # gives up on the stream that never came instead of waiting for ever.
        streams = self.serve(connections=2, clients=1, accept_secs=0.5)
        self.assertEqual([stream["served"] for stream in streams], ["stream-0"])


if __name__ == "__main__":
    unittest.main()
