"""`dtmf_event_pcap.py` and `rtp_events.py`, held to what Wireshark reads rather than to our own reading.

The caller's pcap is checked by decoding it with tshark, which shares no code with the generator, and the
summary is checked on captures built from both pcaps with a port rewritten, so each end is sent a known
number. Every claim has a control beside it: the same summary of the far end's events says 101, so a reader
that reported 96 for everything would fail here.
"""

import json
import os
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path

import dtmf_event_pcap
import rtp_events
from browser_run import tshark_rows

# The ports menu_digit_one.pcap was recorded on, and the two this test moves it between.
RECORDED_PORT = 40002
CALLER_PORT = 41000
CARRIER_PORT = 42000
DESTINATION_PORT_OFFSET = 14 + 20 + 2

HAVE_TSHARK = any(
    os.access(os.path.join(directory, "tshark"), os.X_OK) for directory in os.environ.get("PATH", "").split(os.pathsep)
)


def aimed_at(pcap_bytes, port):
    """The packets of a pcap with their UDP destination port changed, as one list of (header, packet)."""
    out = []
    for header, packet in dtmf_event_pcap.packets(pcap_bytes):
        body = bytearray(packet)
        body[DESTINATION_PORT_OFFSET : DESTINATION_PORT_OFFSET + 2] = struct.pack("!H", port)
        out.append((header, bytes(body)))
    return out


def capture(directory, *flows):
    """One pcap of every flow's packets, each aimed at the port it names."""
    source = dtmf_event_pcap.SOURCE.read_bytes()
    path = Path(directory) / "capture.pcap"
    records = []
    for data, port in flows:
        records += aimed_at(data, port)
    path.write_bytes(source[:24] + b"".join(header + packet for header, packet in records))
    return path


class CallerEventsPcap(unittest.TestCase):
    def test_the_committed_file_is_what_the_generator_writes(self):
        self.assertEqual(dtmf_event_pcap.TARGET.read_bytes(), dtmf_event_pcap.build())

    def test_audio_is_copied_byte_for_byte_and_only_the_events_change(self):
        source = dtmf_event_pcap.packets(dtmf_event_pcap.SOURCE.read_bytes())
        written = dtmf_event_pcap.packets(dtmf_event_pcap.TARGET.read_bytes())
        self.assertEqual(len(source), len(written))
        changed = [index for index, (a, b) in enumerate(zip(source, written)) if a != b]
        events = [
            index
            for index, (_, packet) in enumerate(source)
            if packet[dtmf_event_pcap.TYPE_OFFSET] & 0x7F == dtmf_event_pcap.SOURCE_EVENT_TYPE
        ]
        self.assertEqual(changed, events)
        # The control: there are events to have changed, so an identical copy fails above.
        self.assertEqual(len(events), 6)

    @unittest.skipUnless(HAVE_TSHARK, "tshark is the independent decoder this is about")
    def test_wireshark_reads_the_events_as_digit_five_on_96_and_the_sources_as_digit_one_on_101(self):
        for path, event_type, digit in (
            (dtmf_event_pcap.TARGET, 96, 5),
            (dtmf_event_pcap.SOURCE, 101, 1),
        ):
            with tempfile.TemporaryDirectory() as directory:
                copy = Path(directory) / "copy.pcap"
                copy.write_bytes(path.read_bytes())
                rows = tshark_rows(
                    copy,
                    "rtp",
                    ["rtp.p_type", "rtpevent.event_id"],
                    decode_as=["udp.port==%d,rtp" % RECORDED_PORT],
                    options=["rtpevent.event_payload_type_value:%d" % event_type],
                )
            events = [row for row in rows if row[0] == str(event_type)]
            self.assertEqual([row[1] for row in events], [str(digit)] * 6, path.name)
            self.assertEqual(sum(1 for row in rows if row[0] == "0"), 81, path.name)


@unittest.skipUnless(HAVE_TSHARK, "tshark is the independent decoder this is about")
class Summary(unittest.TestCase):
    def summary(self, to_caller, to_carrier):
        with tempfile.TemporaryDirectory() as directory:
            path = capture(directory, (to_caller, CALLER_PORT), (to_carrier, CARRIER_PORT))
            return rtp_events.summarise(path, CALLER_PORT, CARRIER_PORT)

    def test_each_end_is_told_which_number_and_digit_reached_it(self):
        caller_sends = dtmf_event_pcap.TARGET.read_bytes()
        carrier_sends = dtmf_event_pcap.SOURCE.read_bytes()
        # The right way round: the caller is sent the carrier's digit on the caller's number, and vice versa.
        # In this capture the caller's own packets (96, digit 5) stand for what the carrier is sent only to
        # show the reader tells the two apart, so the wrong way round is asserted as well.
        right = self.summary(to_caller=caller_sends, to_carrier=carrier_sends)
        self.assertEqual(right["to_caller"]["events"], [{"payload_type": 96, "event": 5}] * 6)
        self.assertEqual(right["to_carrier"]["events"], [{"payload_type": 101, "event": 1}] * 6)
        self.assertEqual(right["to_caller"]["audio"], 81)
        self.assertEqual(right["to_carrier"]["audio"], 81)
        wrong = self.summary(to_caller=carrier_sends, to_carrier=caller_sends)
        self.assertEqual(wrong["to_caller"]["events"], [{"payload_type": 101, "event": 1}] * 6)
        self.assertEqual(wrong["to_carrier"]["events"], [{"payload_type": 96, "event": 5}] * 6)

    def test_a_capture_with_no_events_reports_none_rather_than_failing(self):
        audio_only = dtmf_event_pcap.SOURCE.read_bytes()
        records = dtmf_event_pcap.packets(audio_only)
        stripped = audio_only[:24] + b"".join(
            header + packet
            for header, packet in records
            if packet[dtmf_event_pcap.TYPE_OFFSET] & 0x7F != dtmf_event_pcap.SOURCE_EVENT_TYPE
        )
        summary = self.summary(to_caller=stripped, to_carrier=stripped)
        self.assertEqual(summary["to_caller"], {"audio": 81, "events": []})

    def test_the_command_prints_the_summary_as_json(self):
        with tempfile.TemporaryDirectory() as directory:
            path = capture(
                directory,
                (dtmf_event_pcap.TARGET.read_bytes(), CALLER_PORT),
                (dtmf_event_pcap.SOURCE.read_bytes(), CARRIER_PORT),
            )
            result = subprocess.run(
                [
                    "python3",
                    str(Path(rtp_events.__file__)),
                    str(path),
                    "--caller-port",
                    str(CALLER_PORT),
                    "--carrier-port",
                    str(CARRIER_PORT),
                ],
                capture_output=True,
                text=True,
                check=True,
            )
        printed = json.loads(result.stdout)
        self.assertEqual(len(printed["to_caller"]["events"]), 6)
        self.assertEqual(len(printed["to_carrier"]["events"]), 6)


if __name__ == "__main__":
    unittest.main()
