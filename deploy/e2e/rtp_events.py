#!/usr/bin/env python3
"""What RFC 4733 telephone-event packets each end of a bridged call was sent, read by Wireshark.

For deploy/e2e/telephony.sh's payload-type step. A capture taken inside the stack's network namespace holds
the media of both legs of one call, and this reads it with tshark, which shares no code with the media engine
that relayed the packets or with the SIPp that sent them: the payload type of each packet is Wireshark's
reading of the RTP header, and the event is its reading of the RFC 4733 payload.

Each leg is read as RTP by being told its port, and with SDP, SIP and RTCP switched off: a SIP message in a
capture would set up RTP conversations of its own, which win over a port rule, and an RTCP guess on the port
beside an RTP one drops that leg's packets from the count (`browser_run.tshark_rows` says how that was found).

Wireshark decodes `telephone-event` for the one payload type its `rtpevent.event_payload_type_value` names, so
the capture is read once per number the call uses and a packet counts as an event when a read decoded it.
That is also why a number the call should not have used still shows: it is reported with the number it
arrived on, and the caller of this decides whether that number is the right one.

    rtp_events.py <capture.pcap> --caller-port N --carrier-port M

prints one JSON object: for each of `to_caller` and `to_carrier`, how many audio packets and which events
(payload type and event number, one per packet) reached that end.
"""

from __future__ import annotations

import argparse
import json
import sys

from browser_run import tshark_rows

# The numbers this call can carry telephone-event on: the caller's own and the far end's.
EVENT_TYPES = (96, 101)
AUDIO_TYPE = "0"


def read(pcap, ports, destination_port, event_type):
    """(frame, payload type, event number) for each packet to `destination_port`, read with Wireshark told
    that `event_type` is telephone-event. The event number is empty for a packet it did not decode as one."""
    rows = tshark_rows(
        pcap,
        "rtp && udp.dstport == %d" % destination_port,
        ["frame.number", "rtp.p_type", "rtpevent.event_id"],
        decode_as=["udp.port==%d,rtp" % port for port in ports],
        options=["rtpevent.event_payload_type_value:%d" % event_type],
    )
    return [(int(frame), payload_type, event) for frame, payload_type, event in rows]


def arrived(pcap, ports, destination_port):
    """The audio count and the events that reached `destination_port`."""
    events = {}
    audio = 0
    for index, event_type in enumerate(EVENT_TYPES):
        for frame, payload_type, event in read(pcap, ports, destination_port, event_type):
            if event:
                events[frame] = {"payload_type": int(payload_type), "event": int(event)}
            elif index == 0 and payload_type == AUDIO_TYPE:
                # Audio does not depend on which number was told to be an event: count it in one read.
                audio += 1
    return {"audio": audio, "events": [events[frame] for frame in sorted(events)]}


def summarise(pcap, caller_port, carrier_port):
    ports = (caller_port, carrier_port)
    return {
        "to_caller": arrived(pcap, ports, caller_port),
        "to_carrier": arrived(pcap, ports, carrier_port),
    }


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("pcap")
    parser.add_argument("--caller-port", type=int, required=True)
    parser.add_argument("--carrier-port", type=int, required=True)
    arguments = parser.parse_args(argv)
    json.dump(summarise(arguments.pcap, arguments.caller_port, arguments.carrier_port), sys.stdout)
    sys.stdout.write("\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
