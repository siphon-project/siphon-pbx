#!/usr/bin/env python3
"""A carrier whose signalling and media hosts differ, which re-INVITEs mid-call.

This is the far end of a call the PBX places through a trunk, with the one property
``carrier_uas.xml`` cannot have, and it exists to reproduce upstream **P43**: siphon-sip re-offers
through the media engine reading the profile's ``offer`` half whichever party re-offered
(``src/dispatcher/b2bua/reinvite_in.rs:882-886`` at siphon-sip v1.12.0), so the source hint written
for a NAT'd *caller* is stamped with **this** party's signalling address and pins this leg's gate to
it. Every packet from the media host is refused from then on.

**Why this is Python and not a SIPp scenario.** It was a SIPp scenario first, and the ladder works:
answer, then an in-dialog INVITE built from the remote target and the peer's tag captured out of the
original INVITE. But **SIPp segfaults (exit 139) when a scenario both streams media and sends an
in-dialog INVITE.** Bisected on the harness image ``ctaloi/sipp@sha256:c459f234``: the identical
ladder without ``play_pcap_audio`` exits 0, and adding one ``play_pcap_audio`` makes it exit 139
before any trace file is flushed, which is why it presents as a scenario that merely stops. Since
this reproduction needs both halves on the same party, SIPp cannot be the carrier here.
(Separately: ``[peer_tag_param]`` also segfaults SIPp in UAS mode, which is why the scenario captured
the tag with ``ereg`` instead. Recorded so nobody re-derives either.)

**The two phases are the point, and the second is meaningless without the first:**

* **phase 1** answer, stream audio. The relay gates this leg on the address in its own SDP -- the
  media host -- and latches onto it. Audio flows. This is the positive control: it proves this
  carrier is reachable, so a refusal afterwards is the gate breaking rather than the carrier never
  having worked.
* **phase 2** re-INVITE from the signalling host, media unchanged, keep streaming. On a stack
  carrying P43 every packet is now refused and the engine says so, naming the signalling address as
  what it expected.

**The re-offer deliberately keeps the same media address and port.** Nothing about the sender changes
at the re-offer, so the only thing wrong afterwards is the address the engine substituted. Offering a
port this process does not send from would be a second reason for a refusal and the reproduction
could then "pass" while proving nothing. The live occurrence also moved port; that is incidental --
the substitution is on the address.

Dialog identity on the re-INVITE is carried by Call-ID and the two tags (RFC 3261 §12.2.1.1 -- the
URIs play no part in matching a dialog), so only the remote target and the peer's tag are taken from
the INVITE.

Exits 0 only if the whole ladder completed and audio was streamed in both phases. It prints one
summary line per phase, so the calling step can assert on what happened here as well as on the
engine's own log.
"""

from __future__ import annotations

import argparse
import re
import socket
import struct
import sys
import threading
import time

# A PCMU frame of silence: 20 ms at 8 kHz is 160 samples, and 0xFF is G.711 mu-law zero. The payload
# only has to be well-formed enough to reach the engine's source gate, which is what is under test;
# nothing here asserts on what the audio sounds like.
PAYLOAD_TYPE_PCMU = 0
SAMPLES_PER_FRAME = 160
FRAME_INTERVAL_SECONDS = 0.020
SILENCE_FRAME = b"\xff" * SAMPLES_PER_FRAME


class RtpSender:
    """Streams RTP to one destination from a socket the caller owns, until asked to stop.

    One continuous stream across both phases, deliberately: the engine must see the same source
    before and after the re-offer, or the before/after it is being tested on is not the same sender.
    """

    def __init__(self, media_socket: socket.socket, destination: tuple[str, int]) -> None:
        self._socket = media_socket
        self._destination = destination
        self._stop = threading.Event()
        self._sent = 0
        self._thread = threading.Thread(target=self._run, name="rtp-sender", daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        self._thread.join(timeout=5)

    @property
    def sent(self) -> int:
        return self._sent

    def _run(self) -> None:
        sequence = 1
        timestamp = 0
        synchronisation_source = 0x5A17C0DE
        next_send = time.monotonic()
        while not self._stop.is_set():
            header = struct.pack(
                "!BBHII",
                0x80,
                PAYLOAD_TYPE_PCMU,
                sequence & 0xFFFF,
                timestamp & 0xFFFFFFFF,
                synchronisation_source,
            )
            try:
                self._socket.sendto(header + SILENCE_FRAME, self._destination)
                self._sent += 1
            except OSError as error:
                # A send failure here is this process's problem, not the engine's verdict on the
                # packet, so it is reported rather than swallowed -- but it must not kill the ladder,
                # whose SIP half is what says the reproduction ran.
                print(f"carrier: RTP send failed: {error}", file=sys.stderr, flush=True)
            sequence += 1
            timestamp += SAMPLES_PER_FRAME
            next_send += FRAME_INTERVAL_SECONDS
            delay = next_send - time.monotonic()
            if delay > 0:
                self._stop.wait(delay)
            else:
                next_send = time.monotonic()


def header_value(message: str, name: str) -> str:
    """The first value of `name` in `message`, or "" when it carries none.

    Matched at a line start so a name that is a substring of another header's value cannot match.
    """
    pattern = re.compile(rf"^{re.escape(name)}\s*:\s*(.*)$", re.IGNORECASE | re.MULTILINE)
    found = pattern.search(message)
    return found.group(1).strip() if found else ""


def uri_in(value: str) -> str:
    """The SIP URI inside a name-addr, or the whole value when it is a bare URI."""
    inside_angles = re.search(r"<([^>]+)>", value)
    if inside_angles:
        return inside_angles.group(1)
    return value.split(";", 1)[0].strip()


def tag_of(value: str) -> str:
    """The `tag=` parameter of a From/To value, without the name."""
    found = re.search(r";\s*tag=([^;\s>]+)", value)
    return found.group(1) if found else ""


def offered_transport(message: str) -> str:
    """The transport the offer in `message` names: `RTP/AVP` or `RTP/SAVP`.

    This is what the media engine actually put on the wire toward this carrier, observed by the carrier
    rather than read out of the configuration that was meant to produce it. A rendered profile and an
    emitted `m=` line are two different claims, and only the second one is what a carrier sees.
    """
    body = message.split("\r\n\r\n", 1)[1] if "\r\n\r\n" in message else ""
    audio = re.search(r"^m=audio \d+ (\S+)", body, re.MULTILINE)
    if not audio:
        raise ValueError(f"the offer has no audio line; body was:\n{body}")
    return audio.group(1)


def sdp_media_endpoint(message: str) -> tuple[str, int]:
    """The address and port the offer in `message` says to send audio to.

    This is the relay's own endpoint, which is what a carrier sends its media to and therefore what
    has to be aimed at for the engine's source gate to be exercised at all.
    """
    body = message.split("\r\n\r\n", 1)[1] if "\r\n\r\n" in message else ""
    connection = re.search(r"^c=IN IP4 (\S+)", body, re.MULTILINE)
    audio = re.search(r"^m=audio (\d+)", body, re.MULTILINE)
    if not connection or not audio:
        raise ValueError(f"the offer carries no IPv4 audio endpoint; body was:\n{body}")
    return connection.group(1), int(audio.group(1))


def receive(sip_socket: socket.socket, deadline: float, wanted: str) -> tuple[str, tuple[str, int]]:
    """The next datagram whose start line contains `wanted`, or raise on the deadline.

    Anything else -- a retransmission, or the OPTIONS siphon-sip health-probes a gateway with -- is
    reported and skipped rather than failing the run: a probe arriving mid-ladder says nothing about
    the media, and a dial names its own next hop so the probe's result cannot change where the INVITE
    went.
    """
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError(f"no {wanted} arrived within the deadline")
        sip_socket.settimeout(remaining)
        try:
            payload, source = sip_socket.recvfrom(65535)
        except socket.timeout as error:
            raise TimeoutError(f"no {wanted} arrived within the deadline") from error
        message = payload.decode("utf-8", "replace")
        start_line = message.split("\r\n", 1)[0]
        if wanted in start_line:
            return message, source
        print(f"carrier: ignoring {start_line!r} while waiting for {wanted}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--signalling-address", required=True, help="where this carrier's SIP lives")
    parser.add_argument("--signalling-port", type=int, default=5090)
    parser.add_argument(
        "--media-address",
        required=True,
        help="where this carrier's media really comes from, and what its SDP declares. Different "
        "from the signalling address is the whole point; the same address degenerates into the "
        "control that must pass.",
    )
    parser.add_argument("--media-port", type=int, default=6090)
    parser.add_argument("--phase1-ms", type=int, default=2500, help="audio before the re-offer")
    parser.add_argument("--phase2-ms", type=int, default=3500, help="audio after the re-offer")
    parser.add_argument("--timeout", type=float, default=60.0, help="seconds to wait per message")
    parser.add_argument(
        "--skip-reoffer",
        action="store_true",
        help="answer and stream, but never re-INVITE. The split media hosts alone are what a plain "
        "carrier leg's source gate is tested against; the re-offer is P43's reproduction and would "
        "make every such test red for that reason instead of its own.",
    )
    arguments = parser.parse_args()

    sip_socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sip_socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sip_socket.bind((arguments.signalling_address, arguments.signalling_port))
    media_socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    media_socket.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    media_socket.bind((arguments.media_address, arguments.media_port))
    print(
        f"carrier: signalling on {arguments.signalling_address}:{arguments.signalling_port}, "
        f"media on {arguments.media_address}:{arguments.media_port}",
        flush=True,
    )

    local_tag = "carrier-reoffer-tag"
    deadline = time.monotonic() + arguments.timeout
    invite, peer = receive(sip_socket, deadline, "INVITE")
    call_id = header_value(invite, "Call-ID")
    via = header_value(invite, "Via")
    from_value = header_value(invite, "From")
    to_value = header_value(invite, "To")
    cseq = header_value(invite, "CSeq")
    remote_target = uri_in(header_value(invite, "Contact")) or uri_in(from_value)
    peer_tag = tag_of(from_value)
    engine_endpoint = sdp_media_endpoint(invite)
    transport = offered_transport(invite)
    # Printed on a line of its own so a calling step can assert on it: this is what the engine emitted
    # toward this carrier, which is the claim worth checking rather than what the YAML said.
    print(f"carrier: offered {transport}", flush=True)
    print(
        f"carrier: INVITE for call-id {call_id}; relay media at "
        f"{engine_endpoint[0]}:{engine_endpoint[1]}; remote target {remote_target}",
        flush=True,
    )

    def reply(status_line: str, body: str = "") -> None:
        head = (
            f"SIP/2.0 {status_line}\r\n"
            f"Via: {via}\r\n"
            f"From: {from_value}\r\n"
            f"To: {to_value};tag={local_tag}\r\n"
            f"Call-ID: {call_id}\r\n"
            f"CSeq: {cseq}\r\n"
            f"Contact: <sip:carrier@{arguments.signalling_address}:{arguments.signalling_port}>\r\n"
        )
        if body:
            head += f"Content-Type: application/sdp\r\nContent-Length: {len(body)}\r\n\r\n{body}"
        else:
            head += "Content-Length: 0\r\n\r\n"
        sip_socket.sendto(head.encode(), peer)

    # `c=` names the MEDIA host, which is where this process really sends from. A carrier declares its
    # media address and means it; that is why gating this leg on where its signalling arrived from is
    # not a tightening but a substitution of a guess for a fact.
    # The answer mirrors the transport it was offered, because a carrier that answers plain RTP to an
    # SRTP offer is refused by the engine and the call would fail for that rather than for anything
    # under test. The key is RFC 4568's own example: this process does not encrypt, so an SRTP leg here
    # proves the SDP and the ladder, never the audio. Say so wherever one is asserted.
    crypto = (
        "a=crypto:1 AES_CM_128_HMAC_SHA1_80 "
        "inline:PS1uQCVeeCFCanVmcjpPywjNWhcYD0mXXtxaVBR/\r\n"
        if transport == "RTP/SAVP"
        else ""
    )
    offer_answer = (
        "v=0\r\n"
        f"o=carrier 7261 7261 IN IP4 {arguments.media_address}\r\n"
        "s=-\r\n"
        f"c=IN IP4 {arguments.media_address}\r\n"
        "t=0 0\r\n"
        f"m=audio {arguments.media_port} {transport} {PAYLOAD_TYPE_PCMU}\r\n"
        "a=rtpmap:0 PCMU/8000\r\n"
        f"{crypto}"
    )
    reply("100 Trying")
    reply("200 OK", offer_answer)
    receive(sip_socket, time.monotonic() + arguments.timeout, "ACK")
    print("carrier: answered and ACKed", flush=True)

    sender = RtpSender(media_socket, engine_endpoint)
    sender.start()

    # PHASE 1 -- the positive control.
    time.sleep(arguments.phase1_ms / 1000)
    print(f"carrier: phase 1 done, {sender.sent} packets streamed before the re-offer", flush=True)

    if arguments.skip_reoffer:
        # One phase only: answer, stream, and be hung up. Its own verdict below reads the two phase
        # counters, so the second one is reported as the first having run to the end.
        try:
            receive(sip_socket, time.monotonic() + arguments.timeout, "BYE")
            reply("200 OK")
            print("carrier: BYE answered", flush=True)
        except TimeoutError:
            print("carrier: no BYE arrived before the deadline", file=sys.stderr, flush=True)
        sender.stop()
        if sender.sent == 0:
            print("carrier: streamed nothing at all", file=sys.stderr, flush=True)
            return 1
        print(f"carrier: done, {sender.sent} packets in total", flush=True)
        return 0

    # PHASE 2 -- the re-offer, from the SIGNALLING address, with the media unchanged.
    reoffer = (
        f"INVITE {remote_target} SIP/2.0\r\n"
        f"Via: SIP/2.0/UDP {arguments.signalling_address}:{arguments.signalling_port}"
        ";branch=z9hG4bK-carrier-reoffer\r\n"
        f"From: <{uri_in(to_value)}>;tag={local_tag}\r\n"
        f"To: <{uri_in(from_value)}>;tag={peer_tag}\r\n"
        f"Call-ID: {call_id}\r\n"
        "CSeq: 1 INVITE\r\n"
        f"Contact: <sip:carrier@{arguments.signalling_address}:{arguments.signalling_port}>\r\n"
        "Max-Forwards: 70\r\n"
        "User-Agent: siphon-pbx-e2e-carrier-split\r\n"
        f"Content-Type: application/sdp\r\nContent-Length: {len(offer_answer)}\r\n\r\n"
        f"{offer_answer}"
    )
    sip_socket.sendto(reoffer.encode(), peer)
    print("carrier: re-INVITE sent from the signalling address", flush=True)
    reoffer_answer, _ = receive(sip_socket, time.monotonic() + arguments.timeout, "200")
    sip_socket.sendto(
        (
            f"ACK {remote_target} SIP/2.0\r\n"
            f"Via: SIP/2.0/UDP {arguments.signalling_address}:{arguments.signalling_port}"
            ";branch=z9hG4bK-carrier-reoffer-ack\r\n"
            f"From: <{uri_in(to_value)}>;tag={local_tag}\r\n"
            f"To: <{uri_in(from_value)}>;tag={peer_tag}\r\n"
            f"Call-ID: {call_id}\r\n"
            "CSeq: 1 ACK\r\n"
            "Max-Forwards: 70\r\n"
            "Content-Length: 0\r\n\r\n"
        ).encode(),
        peer,
    )
    before_phase2 = sender.sent
    print(
        "carrier: re-offer answered "
        f"({'with SDP' if 'm=audio' in reoffer_answer else 'with no SDP'}) and ACKed",
        flush=True,
    )

    # The same stream, from the same socket, after the re-offer.
    time.sleep(arguments.phase2_ms / 1000)
    print(f"carrier: phase 2 done, {sender.sent - before_phase2} packets streamed after", flush=True)

    try:
        receive(sip_socket, time.monotonic() + arguments.timeout, "BYE")
        reply("200 OK")
        print("carrier: BYE answered", flush=True)
    except TimeoutError:
        # The caller ends this call, so a missing BYE is worth saying out loud without failing the
        # run: both phases have already streamed and the engine has already logged its verdict.
        print("carrier: no BYE arrived before the deadline", file=sys.stderr, flush=True)

    sender.stop()
    if before_phase2 == 0 or sender.sent == before_phase2:
        print(
            "carrier: one of the two phases streamed nothing, so there is no before-and-after here",
            file=sys.stderr,
            flush=True,
        )
        return 1
    print(f"carrier: done, {sender.sent} packets in total", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
