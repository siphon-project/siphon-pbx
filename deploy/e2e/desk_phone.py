#!/usr/bin/env python3
"""A desk phone that carries audio, for deploy/e2e/browser.sh. Standard library only.

It is the far end of a browser's call: it registers one extension over SIP/TLS through the proxy like a real
desk phone (so its leg is one of the organisation's own phones, rung with SDES-SRTP), answers the INVITE the
browser's call becomes, and then sends and receives real SRTP, which `tls_phone.py` does not do and SIPp
cannot. It sends a steady 440 Hz tone as PCMA and measures what arrives: how many packets, how many
authenticate under the key the engine offered, and how loud they are once decoded.

That last part is what makes "audio both ways" a claim about audio. The browser's microphone is a tone
(`browser_run.py`), so a leg that carried silence, a wrong codec's bytes, or somebody else's packets does not
decode to a tone's energy at this end.

It prints one marker per line and a final `SUMMARY <json>`:

  REGISTERED
  INVITE_RECEIVED
  OFFERED <transport> <payload types>
  ANSWERED <payload type>
  ENDED                    (the caller hung up, or this phone did after --talk-seconds)
  SUMMARY {...}

Usage:
  desk_phone.py --host H --port P --sni NAME --user 202 --realm sip.example.test --password SECRET \
                [--contact-host 127.0.0.1] [--talk-seconds 8] [--invite-wait 60]
"""

import argparse
import base64
import json
import math
import os
import re
import secrets
import socket
import ssl
import struct
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

# The registration and the message reading are the TLS phone's: one implementation of each.
import srtp  # noqa: E402
from tls_phone import (  # noqa: E402
    Connection,
    digest_authorization,
    header,
    parse_challenge,
    request_method,
    status_code,
)

PCMU = 0
PCMA = 8
PACKET_SECONDS = 0.02
SAMPLES_PER_PACKET = 160
TONE_HERTZ = 440
TONE_PEAK = 8000


# ── G.711 A-law (ITU-T G.711, in the form of the reference implementation) ───────────────────────────────

_SEGMENT_ENDS = (0x1F, 0x3F, 0x7F, 0xFF, 0x1FF, 0x3FF, 0x7FF, 0xFFF)


def alaw_encode(sample):
    """One 16-bit linear sample as an A-law byte."""
    value = sample >> 3
    if value >= 0:
        mask = 0xD5
    else:
        mask = 0x55
        value = -value - 1
    segment = next((index for index, end in enumerate(_SEGMENT_ENDS) if value <= end), 8)
    if segment >= 8:
        return 0x7F ^ mask
    quantised = segment << 4
    quantised |= (value >> 1) & 0x0F if segment < 2 else (value >> segment) & 0x0F
    return quantised ^ mask


def alaw_decode(byte):
    """One A-law byte as a 16-bit linear sample."""
    byte ^= 0x55
    magnitude = (byte & 0x0F) << 4
    segment = (byte & 0x70) >> 4
    if segment == 0:
        magnitude += 8
    elif segment == 1:
        magnitude += 0x108
    else:
        magnitude = (magnitude + 0x108) << (segment - 1)
    return magnitude if byte & 0x80 else -magnitude


def tone_packet(index):
    """The `index`th 20 ms of the tone, as PCMA."""
    start = index * SAMPLES_PER_PACKET
    return bytes(
        alaw_encode(int(TONE_PEAK * math.sin(2 * math.pi * TONE_HERTZ * (start + step) / 8000)))
        for step in range(SAMPLES_PER_PACKET)
    )


def rms(payloads):
    """The root-mean-square level of a run of A-law payloads, decoded: zero for silence and nothing."""
    total = count = 0
    for payload in payloads:
        for byte in payload:
            sample = alaw_decode(byte)
            total += sample * sample
            count += 1
    return math.sqrt(total / count) if count else 0.0


# ── SDP ──────────────────────────────────────────────────────────────────────────────────────────────────


def parse_offer(sdp):
    """The parts of an offer this phone answers: where to send media, the transport, the payload types in
    the order offered, and the key it was offered. `None` for what the offer lacks."""
    connection = re.search(r"^c=IN IP4 (\S+)", sdp, re.MULTILINE)
    media = re.search(r"^m=audio (\d+) (\S+) ([0-9 ]+)", sdp, re.MULTILINE)
    crypto = re.search(r"^a=crypto:(\d+) (\S+) inline:([^|\s]+)", sdp, re.MULTILINE)
    if not (connection and media):
        return None
    return {
        # What makes an offer a WebRTC one: ICE, a DTLS fingerprint. A desk phone's leg has neither.
        "webrtc": bool(re.search(r"^a=(ice-ufrag|ice-lite|candidate|fingerprint)", sdp, re.MULTILINE)),
        "address": connection.group(1),
        "port": int(media.group(1)),
        "transport": media.group(2),
        "payload_types": [int(value) for value in media.group(3).split()],
        "crypto_tag": crypto.group(1) if crypto else None,
        "crypto_suite": crypto.group(2) if crypto else None,
        "inline": crypto.group(3) if crypto else None,
    }


def choose_payload_type(offered):
    """PCMA when it is offered, else PCMU; `None` when this phone has nothing in common with the offer."""
    for wanted in (PCMA, PCMU):
        if wanted in offered:
            return wanted
    return None


def answer_sdp(contact_host, port, payload_type, offer, inline):
    names = {PCMA: "PCMA", PCMU: "PCMU"}
    lines = [
        "v=0",
        "o=phone 1 1 IN IP4 %s" % contact_host,
        "s=-",
        "c=IN IP4 %s" % contact_host,
        "t=0 0",
        "m=audio %d %s %d" % (port, offer["transport"], payload_type),
        "a=rtpmap:%d %s/8000" % (payload_type, names[payload_type]),
    ]
    if offer["inline"] is not None:
        lines.append("a=crypto:%s %s inline:%s" % (offer["crypto_tag"], offer["crypto_suite"], inline))
    lines.append("")
    return "\r\n".join(lines)


# ── media ────────────────────────────────────────────────────────────────────────────────────────────────


class Media:
    """One call's media: the tone out under our key, what comes in checked under the engine's."""

    def __init__(self):
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.socket.bind(("0.0.0.0", 0))
        self.port = self.socket.getsockname()[1]
        self.inline = base64.b64encode(secrets.token_bytes(30)).decode()
        self.sent = 0
        self.received = 0
        self.authenticated = 0
        self.payload_types = set()
        self.payloads = []
        self.sources = set()
        self.stop = threading.Event()
        self.thread = None

    def start(self, offer, payload_type):
        self.thread = threading.Thread(target=self.run, args=(offer, payload_type), daemon=True)
        self.thread.start()

    def run(self, offer, payload_type):
        ours = srtp.Context(self.inline) if offer["inline"] else None
        theirs = srtp.Context(offer["inline"]) if offer["inline"] else None
        ssrc = secrets.randbits(32)
        sequence = secrets.randbelow(1000)
        index = 0
        self.socket.settimeout(0.005)
        next_send = time.monotonic()
        while not self.stop.is_set():
            now = time.monotonic()
            if now >= next_send:
                packet = srtp.rtp_packet(sequence, index * SAMPLES_PER_PACKET, ssrc, tone_packet(index), payload_type)
                packet = ours.protect(packet) if ours else packet
                self.socket.sendto(packet, (offer["address"], offer["port"]))
                self.sent += 1
                sequence += 1
                index += 1
                next_send += PACKET_SECONDS
            try:
                data, source = self.socket.recvfrom(4096)
            except socket.timeout:
                continue
            self.received += 1
            self.sources.add("%s:%d" % source)
            plain = theirs.unprotect(data) if theirs else data
            if plain is None:
                continue
            self.authenticated += 1
            self.payload_types.add(plain[1] & 0x7F)
            self.payloads.append(plain[srtp.rtp_header_length(plain):])

    def finish(self):
        self.stop.set()
        if self.thread is not None:
            self.thread.join(timeout=5)
        self.socket.close()

    def summary(self):
        return {
            "sent": self.sent,
            "received": self.received,
            "authenticated": self.authenticated,
            "payload_types": sorted(self.payload_types),
            "sources": sorted(self.sources),
            "rms": round(rms(self.payloads), 1),
        }


# ── the phone ────────────────────────────────────────────────────────────────────────────────────────────


def reply(request, status, contact, to_tag, body=""):
    lines = [
        status,
        "Via: %s" % header(request, "Via"),
        "From: %s" % header(request, "From"),
        "To: %s;tag=%s" % (header(request, "To"), to_tag),
        "Call-ID: %s" % header(request, "Call-ID"),
        "CSeq: %s" % header(request, "CSeq"),
        "Contact: %s" % contact,
    ]
    if body:
        lines.append("Content-Type: application/sdp")
    lines += ["Content-Length: %d" % len(body.encode()), "", body]
    return "\r\n".join(lines)


def plain_reply(request, status):
    return "\r\n".join(
        [
            status,
            "Via: %s" % header(request, "Via"),
            "From: %s" % header(request, "From"),
            "To: %s" % header(request, "To"),
            "Call-ID: %s" % header(request, "Call-ID"),
            "CSeq: %s" % header(request, "CSeq"),
            "Content-Length: 0",
            "",
            "",
        ]
    )


def register(connection, arguments):
    aor = "sip:%s@%s" % (arguments.user, arguments.realm)
    registrar = "sip:%s" % arguments.realm
    contact = "<sip:%s@%s:%d;transport=tls>" % (arguments.user, arguments.contact_host, arguments.contact_port)
    call_id = "reg-%s@phone.invalid" % secrets.token_hex(6)
    tag = secrets.token_hex(6)
    branch = "z9hG4bK-%s" % secrets.token_hex(8)
    local = "%s:%d" % (arguments.contact_host, arguments.contact_port)

    def send(cseq, authorization=None):
        lines = [
            "REGISTER %s SIP/2.0" % registrar,
            "Via: SIP/2.0/TLS %s;branch=%s-%d" % (local, branch, cseq),
            "Max-Forwards: 70",
            "From: <%s>;tag=%s" % (aor, tag),
            "To: <%s>" % aor,
            "Call-ID: %s" % call_id,
            "CSeq: %d REGISTER" % cseq,
            "Contact: %s" % contact,
            "Expires: 300",
            "User-Agent: siphon-pbx-e2e-desk-phone",
        ]
        if authorization:
            lines.append("Authorization: %s" % authorization)
        lines += ["Content-Length: 0", "", ""]
        connection.send("\r\n".join(lines))

    send(1)
    answer = connection.read_message()
    if status_code(answer) in (401, 407):
        challenge = parse_challenge(answer)
        send(2, digest_authorization(arguments.user, arguments.password, "REGISTER", registrar, challenge))
        answer = connection.read_message()
    if status_code(answer) != 200:
        raise RuntimeError("registration failed:\n%s" % answer)
    return contact


def serve_one_call(connection, arguments, contact):
    """Wait for an INVITE, answer it with media, and stay until the caller hangs up (or --talk-seconds)."""
    connection.sock.settimeout(arguments.invite_wait)
    deadline = time.monotonic() + arguments.invite_wait
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise RuntimeError("no INVITE arrived within the wait")
        connection.sock.settimeout(remaining)
        message = connection.read_message()
        method = request_method(message)
        if method == "OPTIONS":
            connection.send(plain_reply(message, "SIP/2.0 200 OK"))
        elif method == "INVITE":
            break
    print("INVITE_RECEIVED", flush=True)
    offer = parse_offer(message.split("\r\n\r\n", 1)[1] if "\r\n\r\n" in message else "")
    if offer is None:
        connection.send(reply(message, "SIP/2.0 488 Not Acceptable Here", contact, secrets.token_hex(6)))
        raise RuntimeError("the INVITE carried no offer this phone can read")
    print("OFFERED %s %s" % (offer["transport"], ",".join(str(kind) for kind in offer["payload_types"])), flush=True)
    payload_type = choose_payload_type(offer["payload_types"])
    if payload_type is None:
        connection.send(reply(message, "SIP/2.0 488 Not Acceptable Here", contact, secrets.token_hex(6)))
        raise RuntimeError("the offer holds neither PCMA nor PCMU: %s" % offer["payload_types"])
    to_tag = secrets.token_hex(6)
    media = Media()
    connection.send(reply(message, "SIP/2.0 180 Ringing", contact, to_tag))
    connection.send(
        reply(
            message,
            "SIP/2.0 200 OK",
            contact,
            to_tag,
            answer_sdp(arguments.contact_host, media.port, payload_type, offer, media.inline),
        )
    )
    print("ANSWERED %d" % payload_type, flush=True)
    # Send from the moment the call is answered: the engine learns where this phone's media comes from by
    # what it receives first.
    media.start(offer, payload_type)
    call_ended = time.monotonic() + arguments.talk_seconds
    ended_by = "talk_seconds"
    try:
        while time.monotonic() < call_ended:
            connection.sock.settimeout(max(0.1, call_ended - time.monotonic()))
            try:
                follow = connection.read_message()
            except socket.timeout:
                break
            if request_method(follow) == "BYE":
                connection.send(plain_reply(follow, "SIP/2.0 200 OK"))
                ended_by = "caller_hung_up"
                break
    finally:
        media.finish()
    print("ENDED %s" % ended_by, flush=True)
    summary = media.summary()
    summary["offered_transport"] = offer["transport"]
    summary["offered_webrtc"] = offer["webrtc"]
    summary["offered_payload_types"] = offer["payload_types"]
    summary["answered_payload_type"] = payload_type
    summary["ended_by"] = ended_by
    print("SUMMARY %s" % json.dumps(summary), flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--sni", required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument("--password", required=True)
    # The address this phone's media is reachable at, from the engine: the namespace's own loopback.
    parser.add_argument("--contact-host", default="127.0.0.1")
    parser.add_argument("--contact-port", type=int, default=5061)
    parser.add_argument("--talk-seconds", type=float, default=8.0)
    parser.add_argument("--invite-wait", type=float, default=60.0)
    arguments = parser.parse_args()

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection((arguments.host, arguments.port), timeout=10)
    connection = Connection(context.wrap_socket(raw, server_hostname=arguments.sni))
    connection.sock.settimeout(20)
    try:
        contact = register(connection, arguments)
        print("REGISTERED", flush=True)
        serve_one_call(connection, arguments, contact)
    except (RuntimeError, ConnectionError, socket.timeout) as error:
        print("ERROR %s" % error, file=sys.stderr, flush=True)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
