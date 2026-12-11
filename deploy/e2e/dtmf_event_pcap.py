#!/usr/bin/env python3
"""Write `caller_events_96.pcap`: `menu_digit_one.pcap` as a caller whose telephone-event number is 96 sends it.

`menu_digit_one.pcap` is audio (PCMU, payload type 0) and one RFC 4733 keypress, digit 1, as six
telephone-event packets on payload type 101. A caller that offered `telephone-event` as 96 (RFC 3264
section 8.3.2: each party's numbers are its own) has to send them as 96, because SIPp plays a pcap's
packets as they are and the media engine reads the number in each one.

So this rewrites exactly two things in the events and nothing else:

  * the payload type, 101 to 96, which is the point;
  * the digit, 1 to 5, so a capture at the far end tells the caller's keypress from the one the far end
    sends back from `menu_digit_one.pcap` itself: both directions carry events in the same call, and a
    digit that differs is what lets each be attributed to the party that sent it.

Audio packets are copied byte for byte. The UDP checksum of these packets is 0 (not computed, which RFC 768
permits over IPv4), so changing the RTP bytes leaves nothing stale. Deterministic, so the committed file is
exactly what this writes and a test holds the two together.

    python3 dtmf_event_pcap.py            # rewrites caller_events_96.pcap beside this file
"""

from __future__ import annotations

import struct
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "menu_digit_one.pcap"
TARGET = HERE / "caller_events_96.pcap"

SOURCE_EVENT_TYPE = 101
CALLER_EVENT_TYPE = 96
CALLER_DIGIT = 5

# Ethernet (14), IPv4 without options (20), UDP (8): the RTP header starts here in every packet.
RTP_OFFSET = 14 + 20 + 8
# The second RTP octet is the marker bit and the payload type; an RFC 4733 payload starts after the 12-byte
# header with the event number.
TYPE_OFFSET = RTP_OFFSET + 1
EVENT_OFFSET = RTP_OFFSET + 12
UDP_CHECKSUM_OFFSET = 14 + 20 + 6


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
    """`menu_digit_one.pcap` with its telephone-event packets on 96 and carrying `CALLER_DIGIT`."""
    data = SOURCE.read_bytes()
    out = bytearray(data[:24])
    for header, packet in packets(data):
        body = bytearray(packet)
        if body[TYPE_OFFSET] & 0x7F == SOURCE_EVENT_TYPE:
            if body[UDP_CHECKSUM_OFFSET : UDP_CHECKSUM_OFFSET + 2] != b"\x00\x00":
                raise ValueError("a packet carries a UDP checksum this rewrite would leave stale")
            # Keep the marker bit: it flags the first packet of an event.
            body[TYPE_OFFSET] = (body[TYPE_OFFSET] & 0x80) | CALLER_EVENT_TYPE
            body[EVENT_OFFSET] = CALLER_DIGIT
        out += header + bytes(body)
    return bytes(out)


if __name__ == "__main__":
    TARGET.write_bytes(build())
    print(f"wrote {TARGET.name}", file=sys.stderr)
