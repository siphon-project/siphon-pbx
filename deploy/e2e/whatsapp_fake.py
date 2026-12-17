#!/usr/bin/env python3
"""A fake WhatsApp Business Calling peer (Meta's SIP edge) for deploy/e2e/whatsapp.sh. Standard library
only, plus the repo's own srtp.py and the message helpers of teams_fake.py.

It is a WhatsApp user calling a business number: a TLS connection to the deployment's public SIP TLS
listener (the proxy on 5061) with the organisation's SIP domain as SNI, the server certificate verified
against the authority the test names, and an INVITE for the business number carrying

  RTP/SAVP, one a=crypto line (SDES, AES_CM_128_HMAC_SHA1_80), Opus (payload type 111, opus/48000/2) and
  telephone-event, no ICE and no DTLS: what Meta sends when the business number is keyed for SDES.

Once answered it carries real SRTP both ways: Opus frames at the address the answer names, keyed with its
own inline key, and it counts what arrives, keeping only packets that authenticate under the key the
answer gave. The frames it sends are the three bytes `F8 FF FE` (OPUS_SILENCE): TOC `F8` is configuration
31 (CELT-only, fullband, 20 ms), mono, one frame in the packet (RFC 6716 section 3.1), and `FF FE` is the
two-byte CELT frame that decodes as 20 ms of silence (the frame libopus itself writes for a silent
period). It is a valid Opus packet at every layer, so an engine that decodes it to transcode to G.711
decodes silence rather than discarding a malformed packet.

**The one rule it enforces: Meta fails a call on any re-INVITE or UPDATE.** Every in-dialog INVITE or
UPDATE that arrives is recorded (method and when) and refused 488, so the call also breaks the way it
would against Meta, and the result carries the count: whatsapp.sh asserts it is zero. Nothing the
deployment does to a call (a phone holding it, a blind transfer) may reach this side as a request.

The result is written to --result as JSON: every status, the answer's media, the in-dialog requests
received, the SRTP counters and when each second's authenticated packets arrived, so a step can ask whether
audio was still arriving after something happened (the second's epoch is the wall clock the phone logs).
"""

import argparse
import json
import re
import secrets
import socket
import ssl
import sys
import threading
import time

import srtp
import teams_fake

PACKET_MS = 20
OPUS_PAYLOAD_TYPE = 111
TELEPHONE_EVENT_PAYLOAD_TYPE = 101
# RFC 6716 section 3.1: TOC F8 = configuration 31 (CELT-only, fullband, 20 ms), stereo bit 0, frame count
# code 0 (one frame); FF FE is the CELT silence frame.
OPUS_SILENCE = bytes([0xF8, 0xFF, 0xFE])
OPUS_SAMPLES_PER_PACKET = 960  # 20 ms at the 48 kHz RTP clock of RFC 7587


def offer_sdp(address, port, inline, tag="1"):
    """What Meta offers: SDES-SRTP, Opus first, telephone events, nothing else."""
    return "\r\n".join([
        "v=0",
        "o=- %d 1 IN IP4 %s" % (secrets.randbelow(1 << 31), address),
        "s=-",
        "c=IN IP4 %s" % address,
        "t=0 0",
        "m=audio %d RTP/SAVP %d %d" % (port, OPUS_PAYLOAD_TYPE, TELEPHONE_EVENT_PAYLOAD_TYPE),
        "a=rtpmap:%d opus/48000/2" % OPUS_PAYLOAD_TYPE,
        "a=fmtp:%d minptime=10;useinbandfec=1" % OPUS_PAYLOAD_TYPE,
        "a=rtpmap:%d telephone-event/8000" % TELEPHONE_EVENT_PAYLOAD_TYPE,
        "a=fmtp:%d 0-16" % TELEPHONE_EVENT_PAYLOAD_TYPE,
        "a=crypto:%s AES_CM_128_HMAC_SHA1_80 inline:%s" % (tag, inline),
        "a=sendrecv",
        "a=ptime:20",
        "",
    ])


def rtpmaps(sdp):
    """`{payload type: encoding name/clock rate[/channels]}` of an SDP's rtpmap lines."""
    return {int(number): name.strip()
            for number, name in re.findall(r"^a=rtpmap:(\d+) (\S+)", sdp, re.MULTILINE)}


def opus_frame_is_valid(frame):
    """Whether `frame` is an Opus packet RFC 6716 section 3 lets a decoder take: a TOC byte and, for frame
    count code 0, one frame of 1 to 1275 bytes after it. Only the shape this fake sends is read."""
    if len(frame) < 2:
        return False
    code = frame[0] & 0x03
    return code == 0 and len(frame) - 1 <= 1275


class Media:
    """One call's SRTP: Opus silence out under our key; what arrives, checked under theirs and counted
    by the second it arrived in."""

    def __init__(self, local_address):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind((local_address, 0))
        self.port = self.sock.getsockname()[1]
        self.inline = teams_fake.new_inline()
        self.sent = 0
        self.received = 0
        self.authenticated = 0
        self.payload_types = set()
        self.sources = set()
        self.by_second = {}
        self.stop = threading.Event()

    def run(self, remote, seconds):
        ours = srtp.Context(self.inline)
        theirs = srtp.Context(remote["inline"]) if remote.get("inline") else None
        ssrc = secrets.randbits(32)
        sequence = secrets.randbelow(1000)
        index = 0
        self.sock.settimeout(0.005)
        deadline = time.monotonic() + seconds
        next_send = time.monotonic()
        while time.monotonic() < deadline and not self.stop.is_set():
            now = time.monotonic()
            if now >= next_send:
                packet = srtp.rtp_packet(sequence, index * OPUS_SAMPLES_PER_PACKET, ssrc, OPUS_SILENCE,
                                         remote["payload_type"])
                self.sock.sendto(ours.protect(packet), (remote["address"], remote["port"]))
                self.sent += 1
                sequence += 1
                index += 1
                next_send += PACKET_MS / 1000
            try:
                data, source = self.sock.recvfrom(4096)
            except socket.timeout:
                continue
            self.received += 1
            self.sources.add("%s:%d" % source)
            if theirs is None:
                continue
            plain = theirs.unprotect(data)
            if plain is None:
                continue
            self.authenticated += 1
            self.payload_types.add(plain[1] & 0x7F)
            second = str(int(time.time()))
            self.by_second[second] = self.by_second.get(second, 0) + 1

    def summary(self):
        return {
            "sent": self.sent,
            "received": self.received,
            "authenticated": self.authenticated,
            "payload_types": sorted(self.payload_types),
            "sources": sorted(self.sources),
            "authenticated_by_second": self.by_second,
        }


def invite(request_uri, call_id, from_tag, caller, local, branch, offer):
    host, port = local
    return "\r\n".join([
        "INVITE %s SIP/2.0" % request_uri,
        "Via: SIP/2.0/TLS %s:%d;branch=z9hG4bK%s" % (host, port, branch),
        "Max-Forwards: 70",
        "From: <sip:%s@wa.meta.vc>;tag=%s" % (caller, from_tag),
        "To: <%s>" % request_uri,
        "Call-ID: %s" % call_id,
        "CSeq: 1 INVITE",
        "Contact: <sip:%s@%s:%d;transport=tls>" % (caller, host, port),
        "Content-Type: application/sdp",
        "Content-Length: %d" % len(offer.encode()),
        "",
        offer,
    ])


def run_call(connection, local, media, arguments, result):
    """One call over an open connection: INVITE, wait for the final response, talk for --talk seconds,
    BYE. Everything it learns goes into `result`."""
    call_id = arguments.call_id
    from_tag = "w%s" % secrets.token_hex(4)
    request_uri = "sip:%s@%s" % (arguments.number, arguments.sni)
    offer = offer_sdp(arguments.media_address or local[0], media.port, media.inline)
    connection.send(invite(request_uri, call_id, from_tag, arguments.caller, local, secrets.token_hex(6), offer))
    final = None
    while final is None:
        try:
            message = connection.read()
        except (socket.timeout, ConnectionError) as error:
            # Nothing final arrived: what an INVITE that is dropped in silence gets.
            result["final"] = None
            result["ended"] = str(error) or "timed out"
            return
        code = teams_fake.status_code(message)
        if code is None:
            continue
        result["statuses"].append(code)
        if code >= 200:
            final = message
    result["final"] = teams_fake.status_code(final)
    to_answered = teams_fake.header(final, "To")
    remote_target = teams_fake.uri_of(teams_fake.header(final, "Contact")) or request_uri

    def in_dialog(method, cseq, uri=None):
        return "\r\n".join([
            "%s %s SIP/2.0" % (method, uri or remote_target),
            "Via: SIP/2.0/TLS %s:%d;branch=z9hG4bK%s" % (local[0], local[1], secrets.token_hex(6)),
            "Max-Forwards: 70",
            "From: <sip:%s@wa.meta.vc>;tag=%s" % (arguments.caller, from_tag),
            "To: %s" % to_answered,
            "Call-ID: %s" % call_id,
            "CSeq: %d %s" % (cseq, method),
            "Content-Length: 0",
            "",
            "",
        ])

    if result["final"] >= 300:
        connection.send(in_dialog("ACK", 1, request_uri))
        return
    connection.send(in_dialog("ACK", 1))
    body = teams_fake.body_of(final)
    answer = teams_fake.media_of(body)
    result["answer"] = answer
    result["answer_rtpmap"] = rtpmaps(body)
    if not answer:
        return
    thread = threading.Thread(target=media.run, args=(answer, arguments.talk), daemon=True)
    result["media_started"] = time.time()
    thread.start()
    deadline = time.monotonic() + arguments.talk
    result["ended_by"] = "talk"
    # While it talks, this side is what Meta is: it answers a BYE, a probe, and refuses the requests Meta
    # would fail the call for.
    while time.monotonic() < deadline:
        connection.sock.settimeout(max(0.05, min(0.5, deadline - time.monotonic())))
        try:
            message = connection.read()
        except socket.timeout:
            continue
        except ConnectionError:
            result["ended_by"] = "connection closed"
            break
        line = teams_fake.request_line(message)
        if line is None:
            continue
        method = line[0]
        if method in ("INVITE", "UPDATE"):
            result["in_dialog_requests"].append({"method": method, "at": time.time(),
                                                 "cseq": teams_fake.header(message, "CSeq")})
            connection.send(teams_fake.response(message, "488 Not Acceptable Here"))
        elif method == "BYE":
            connection.send(teams_fake.response(message, "200 OK"))
            result["ended_by"] = "pbx"
            media.stop.set()
            break
        else:
            connection.send(teams_fake.response(message, "200 OK"))
    thread.join(timeout=arguments.talk + 2)
    result["media"] = media.summary()
    if result["ended_by"] != "talk":
        return
    connection.sock.settimeout(arguments.wait)
    connection.send(in_dialog("BYE", 2))
    result["bye_sent"] = time.time()
    try:
        while True:
            message = connection.read()
            line = teams_fake.request_line(message)
            if line and line[0] in ("INVITE", "UPDATE"):
                result["in_dialog_requests"].append({"method": line[0], "at": time.time(),
                                                     "cseq": teams_fake.header(message, "CSeq")})
                connection.send(teams_fake.response(message, "488 Not Acceptable Here"))
                continue
            if line and line[0] == "BYE":
                connection.send(teams_fake.response(message, "200 OK"))
                result["bye"] = "theirs"
                break
            if teams_fake.status_code(message) and "BYE" in (teams_fake.header(message, "CSeq") or ""):
                result["bye"] = teams_fake.status_code(message)
                break
    except (socket.timeout, ConnectionError):
        result["bye"] = "no answer"


def place_call(arguments):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(arguments.ca)
    context.check_hostname = True
    context.verify_mode = ssl.CERT_REQUIRED
    host, port = arguments.target.rsplit(":", 1)
    source = (arguments.source, 0) if arguments.source else None
    raw = socket.create_connection((host, int(port)), timeout=10, source_address=source)
    result = {"sni": arguments.sni, "number": arguments.number, "statuses": [], "in_dialog_requests": []}
    try:
        sock = context.wrap_socket(raw, server_hostname=arguments.sni)
    except ssl.SSLError as error:
        result["handshake"] = "refused: %s" % error
        write(arguments.result, result)
        return 2
    result["handshake"] = "verified"
    # Without TCP_NODELAY the SRTP of a short call can outrun the signalling that carries its key.
    sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    local = sock.getsockname()[:2]
    result["source"] = local[0]
    sock.settimeout(arguments.wait)
    media = Media(arguments.media_address or local[0])
    try:
        run_call(teams_fake.Connection(sock), local, media, arguments, result)
    finally:
        write(arguments.result, result)
    return 0


def write(path, result):
    with open(path, "w") as handle:
        json.dump(result, handle)
    print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--target", required=True, help="host:port of the deployment's SIP TLS listener")
    parser.add_argument("--sni", required=True, help="the organisation's SIP domain")
    parser.add_argument("--ca", required=True)
    parser.add_argument("--number", required=True, help="the business number, E.164 with the plus")
    parser.add_argument("--caller", default="+15550100100")
    parser.add_argument("--call-id", required=True)
    parser.add_argument("--result", required=True)
    parser.add_argument("--source", default="", help="the local address to connect from")
    parser.add_argument("--media-address", default="", help="the address the SDP names for media")
    parser.add_argument("--talk", type=float, default=8.0, help="seconds of media before the BYE")
    parser.add_argument("--wait", type=float, default=20.0, help="seconds to wait for any one response")
    arguments = parser.parse_args()
    return place_call(arguments)


if __name__ == "__main__":
    sys.exit(main())
