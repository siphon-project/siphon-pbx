#!/usr/bin/env python3
"""A desk phone that holds a call and hands it on, for deploy/e2e/whatsapp.sh. Standard library only.

desk_phone.py registers over SIP/TLS through the proxy, answers one INVITE with G.711 over SDES-SRTP and
carries a tone both ways; this adds what a person does at the desk to a call it answered, on a timeline:

  --event hold:S             at S seconds into the call, a re-INVITE with a=sendonly (the phone's hold)
  --event resume:S           a re-INVITE with a=sendrecv
  --event refer:S:URI        a blind transfer: an in-dialog REFER (RFC 3515) to URI, then every NOTIFY of
                             its implicit subscription answered, the last one's sipfrag status recorded
  --event bye:S              the phone hangs up

Each event is printed with the wall clock it happened at (`EVENT <name> <epoch seconds>`), the same clock
whatsapp_fake.py counts its authenticated packets by the second with, so a step can ask whether audio kept
arriving after the phone held, resumed or transferred. The final `SUMMARY <json>` carries the media counters
(desk_phone.Media), every response status each request got, and how the call ended.

It answers a re-INVITE the deployment sends it the way a phone does (200 with its own SDP, the key
unchanged), so a call the deployment re-offers does not fail here for the wrong reason.
"""

import argparse
import json
import os
import re
import secrets
import socket
import ssl
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import desk_phone  # noqa: E402
from tls_phone import Connection, header, request_method, status_code  # noqa: E402


def parse_event(text):
    """`hold:3`, `resume:6`, `refer:9:sip:203@example.test` or `bye:12` as `(seconds, name, argument)`."""
    parts = text.split(":", 2)
    if parts[0] not in ("hold", "resume", "refer", "bye") or len(parts) < 2:
        raise argparse.ArgumentTypeError("not an event: %r" % text)
    if parts[0] == "refer" and len(parts) != 3:
        raise argparse.ArgumentTypeError("refer needs a target: refer:<seconds>:<uri>")
    try:
        seconds = float(parts[1])
    except ValueError as error:
        raise argparse.ArgumentTypeError("not a time in seconds: %r" % text) from error
    return seconds, parts[0], parts[2] if len(parts) == 3 else None


def with_direction(sdp, version, direction):
    """Our answer's SDP as a re-offer: a new session version (RFC 3264 section 8) and a direction."""
    sdp = re.sub(r"^o=phone 1 1 ", "o=phone 1 %d " % version, sdp, count=1, flags=re.MULTILINE)
    return sdp.rstrip("\r\n") + "\r\na=%s\r\n" % direction


class Dialog:
    """The phone's side of the dialog the INVITE made (RFC 3261 section 12.1.1): what an in-dialog request
    it sends needs. Its From is the INVITE's To (our tag) and its To the INVITE's From, the reverse of what
    `[last_To:]`-style reflection would give."""

    def __init__(self, invite, contact, to_tag, local):
        self.call_id = header(invite, "Call-ID")
        self.from_header = "%s;tag=%s" % (header(invite, "To"), to_tag)
        self.to_header = header(invite, "From")
        match = re.search(r"<([^>]+)>", header(invite, "Contact") or "")
        self.remote_target = match.group(1) if match else re.sub(r";.*", "", header(invite, "Contact") or "")
        self.contact = contact
        self.local = local
        self.cseq = 1

    def request(self, method, extra=(), body="", cseq=None):
        if cseq is None:
            self.cseq += 1
            cseq = self.cseq
        lines = [
            "%s %s SIP/2.0" % (method, self.remote_target),
            "Via: SIP/2.0/TLS %s;branch=z9hG4bK%s" % (self.local, secrets.token_hex(6)),
            "Max-Forwards: 70",
            "From: %s" % self.from_header,
            "To: %s" % self.to_header,
            "Call-ID: %s" % self.call_id,
            "CSeq: %d %s" % (cseq, method),
            "Contact: %s" % self.contact,
        ]
        lines += list(extra)
        if body:
            lines.append("Content-Type: application/sdp")
        lines += ["Content-Length: %d" % len(body.encode()), "", body]
        return "\r\n".join(lines), cseq


def serve_call(connection, arguments, contact):
    """Wait for an INVITE, answer it with media, then run the event timeline until the call ends."""
    deadline = time.monotonic() + arguments.invite_wait
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise RuntimeError("no INVITE arrived within the wait")
        connection.sock.settimeout(remaining)
        message = connection.read_message()
        method = request_method(message)
        if method == "OPTIONS":
            connection.send(desk_phone.plain_reply(message, "SIP/2.0 200 OK"))
        elif method == "INVITE":
            break
    print("INVITE_RECEIVED", flush=True)
    offer = desk_phone.parse_offer(message.split("\r\n\r\n", 1)[1] if "\r\n\r\n" in message else "")
    payload_type = desk_phone.choose_payload_type(offer["payload_types"]) if offer else None
    if offer is None or payload_type is None:
        connection.send(desk_phone.reply(message, "SIP/2.0 488 Not Acceptable Here", contact, secrets.token_hex(6)))
        raise RuntimeError("the offer holds nothing this phone answers: %s" % (offer or {}).get("payload_types"))
    print("OFFERED %s %s" % (offer["transport"], ",".join(str(kind) for kind in offer["payload_types"])), flush=True)
    to_tag = secrets.token_hex(6)
    media = desk_phone.Media()
    answer = desk_phone.answer_sdp(arguments.contact_host, media.port, payload_type, offer, media.inline)
    connection.send(desk_phone.reply(message, "SIP/2.0 180 Ringing", contact, to_tag))
    connection.send(desk_phone.reply(message, "SIP/2.0 200 OK", contact, to_tag, answer))
    print("ANSWERED %d" % payload_type, flush=True)
    media.start(offer, payload_type)
    started = time.monotonic()
    dialog = Dialog(message, contact, to_tag, "%s:%d" % (arguments.contact_host, arguments.contact_port))
    events = sorted(arguments.event)
    sent = {}
    statuses = []
    notifies = []
    version = 1
    ended_by = "talk_seconds"
    call_ends = started + arguments.talk_seconds
    try:
        while time.monotonic() < call_ends:
            wait = call_ends - time.monotonic()
            if events:
                wait = min(wait, max(0.0, started + events[0][0] - time.monotonic()))
            if wait > 0:
                connection.sock.settimeout(max(0.02, wait))
                try:
                    follow = connection.read_message()
                except socket.timeout:
                    follow = None
                if follow is not None:
                    outcome = handle(connection, follow, dialog, sent, statuses, notifies, answer)
                    if outcome:
                        ended_by = outcome
                        break
            while events and time.monotonic() >= started + events[0][0]:
                _, name, argument = events.pop(0)
                print("EVENT %s %.3f" % (name, time.time()), flush=True)
                if name == "bye":
                    request, _ = dialog.request("BYE")
                    connection.send(request)
                    ended_by = "phone_hung_up"
                    call_ends = time.monotonic() + 0.01
                elif name in ("hold", "resume"):
                    version += 1
                    body = with_direction(answer, version, "sendonly" if name == "hold" else "sendrecv")
                    request, cseq = dialog.request("INVITE", body=body)
                    sent[cseq] = ("INVITE", name)
                    connection.send(request)
                else:
                    request, cseq = dialog.request(
                        "REFER", ["Refer-To: <%s>" % argument, "Referred-By: %s" % dialog.from_header.split(";")[0]])
                    sent[cseq] = ("REFER", argument)
                    connection.send(request)
    finally:
        media.finish()
    print("ENDED %s" % ended_by, flush=True)
    summary = media.summary()
    summary.update({"ended_by": ended_by, "responses": statuses, "notifies": notifies,
                    "offered_transport": offer["transport"], "answered_payload_type": payload_type,
                    "offered_payload_types": offer["payload_types"]})
    print("SUMMARY %s" % json.dumps(summary), flush=True)


def handle(connection, message, dialog, sent, statuses, notifies, answer):
    """One message the phone received mid-call. Returns how the call ended when this ended it."""
    code = status_code(message)
    if code is not None:
        cseq_line = header(message, "CSeq") or ""
        number = int(cseq_line.split()[0]) if cseq_line.split() and cseq_line.split()[0].isdigit() else 0
        kind = sent.get(number)
        if kind is None or code < 200:
            return None
        statuses.append({"request": kind[0], "detail": kind[1], "status": code, "at": time.time()})
        if kind[0] == "INVITE" and code == 200:
            request, _ = dialog.request("ACK", cseq=number)
            connection.send(request)
        return None
    method = request_method(message)
    if method == "BYE":
        connection.send(desk_phone.plain_reply(message, "SIP/2.0 200 OK"))
        return "caller_hung_up"
    if method == "NOTIFY":
        body = message.split("\r\n\r\n", 1)[1] if "\r\n\r\n" in message else ""
        notifies.append({"status_line": body.strip().splitlines()[0] if body.strip() else "",
                         "state": header(message, "Subscription-State"), "at": time.time()})
        connection.send(desk_phone.plain_reply(message, "SIP/2.0 200 OK"))
    elif method == "INVITE":
        # A re-offer from the deployment: answered with the same media, so it is not the phone that fails it.
        connection.send("\r\n".join([
            "SIP/2.0 200 OK",
            "Via: %s" % header(message, "Via"),
            "From: %s" % header(message, "From"),
            "To: %s" % header(message, "To"),
            "Call-ID: %s" % header(message, "Call-ID"),
            "CSeq: %s" % header(message, "CSeq"),
            "Contact: %s" % dialog.contact,
            "Content-Type: application/sdp",
            "Content-Length: %d" % len(answer.encode()),
            "",
            answer,
        ]))
    elif method:
        connection.send(desk_phone.plain_reply(message, "SIP/2.0 200 OK"))
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--sni", required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument("--password", required=True)
    parser.add_argument("--contact-host", default="127.0.0.1")
    parser.add_argument("--contact-port", type=int, default=5061)
    parser.add_argument("--talk-seconds", type=float, default=20.0)
    parser.add_argument("--invite-wait", type=float, default=90.0)
    parser.add_argument("--event", action="append", type=parse_event, default=[])
    arguments = parser.parse_args()

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection((arguments.host, arguments.port), timeout=10)
    # Without TCP_NODELAY the 200 sent right after the 180 waits behind Nagle for siphon-sip's delayed ACK (~40 ms)
    # while this phone already sends SRTP, and the engine drops those first packets: the answer carrying their key
    # has not reached it yet. teams_fake.py does the same for the same reason.
    raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    connection = Connection(context.wrap_socket(raw, server_hostname=arguments.sni))
    connection.sock.settimeout(20)
    try:
        contact = desk_phone.register(connection, arguments)
        print("REGISTERED", flush=True)
        serve_call(connection, arguments, contact)
    except (RuntimeError, ConnectionError, socket.timeout) as error:
        print("ERROR %s" % error, file=sys.stderr, flush=True)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
