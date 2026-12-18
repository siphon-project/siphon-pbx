#!/usr/bin/env python3
"""A desk phone that PLACES a call to a number, for deploy/e2e/whatsapp.sh. Standard library only.

desk_phone.py and whatsapp_phone.py wait for a call; this one makes it. It registers an extension over
SIP/TLS through the proxy (desk_phone.register), sends an INVITE to a number at the organisation's SIP
domain offering G.711 over SDES-SRTP, answers a 407/401 challenge to the INVITE with a digest (RFC 2617), and
carries a tone both ways for --talk-seconds before it hangs up.

The organisation's outbound flow takes the call from there, and for the WhatsApp test it places the call to a
WhatsApp user. What this reports is the phone's side of it, as `SUMMARY <json>`: every status the INVITE
got, the final one, the answer's transport and payload types, and the media counters (desk_phone.Media). A
call that ends in a final response of 300 or more is acknowledged and reported, so a refusal is a result and
not a hang.
"""

import argparse
import json
import os
import secrets
import socket
import ssl
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import desk_phone  # noqa: E402
from tls_phone import Connection, digest_authorization, header, parse_challenge, status_code  # noqa: E402


def offer_sdp(contact_host, port, inline):
    """What a desk phone offers: PCMA then PCMU over SDES-SRTP, no video."""
    return "\r\n".join([
        "v=0",
        "o=phone 1 1 IN IP4 %s" % contact_host,
        "s=-",
        "c=IN IP4 %s" % contact_host,
        "t=0 0",
        "m=audio %d RTP/SAVP %d %d" % (port, desk_phone.PCMA, desk_phone.PCMU),
        "a=rtpmap:%d PCMA/8000" % desk_phone.PCMA,
        "a=rtpmap:%d PCMU/8000" % desk_phone.PCMU,
        "a=crypto:1 AES_CM_128_HMAC_SHA1_80 inline:%s" % inline,
        "a=sendrecv",
        "",
    ])


def invite_request(target, user, realm, call_id, from_tag, cseq, local, contact, body, authorization=None,
                   to_tag=None):
    """An INVITE from `user` to `target` (a request URI), with the digest credentials of a challenge answered
    when `authorization` is given. A request carrying them is sent as a Proxy-Authorization, which is what a
    407 asks for."""
    lines = [
        "INVITE %s SIP/2.0" % target,
        "Via: SIP/2.0/TLS %s;branch=z9hG4bK%s" % (local, secrets.token_hex(6)),
        "Max-Forwards: 70",
        "From: <sip:%s@%s>;tag=%s" % (user, realm, from_tag),
        "To: <%s>" % target,
        "Call-ID: %s" % call_id,
        "CSeq: %d INVITE" % cseq,
        "Contact: %s" % contact,
        "User-Agent: siphon-pbx-e2e-caller",
    ]
    if authorization:
        lines.append("Proxy-Authorization: %s" % authorization)
    lines += ["Content-Type: application/sdp", "Content-Length: %d" % len(body.encode()), "", body]
    return "\r\n".join(lines)


def in_dialog(method, target, user, realm, call_id, from_tag, to_header, cseq, local):
    return "\r\n".join([
        "%s %s SIP/2.0" % (method, target),
        "Via: SIP/2.0/TLS %s;branch=z9hG4bK%s" % (local, secrets.token_hex(6)),
        "Max-Forwards: 70",
        "From: <sip:%s@%s>;tag=%s" % (user, realm, from_tag),
        "To: %s" % to_header,
        "Call-ID: %s" % call_id,
        "CSeq: %d %s" % (cseq, method),
        "Content-Length: 0",
        "",
        "",
    ])


def read_final(connection, statuses, deadline):
    """Read until a final response, noting each status; the final message."""
    while True:
        connection.sock.settimeout(max(0.1, deadline - time.monotonic()))
        message = connection.read_message()
        code = status_code(message)
        if code is None:
            if message.startswith("OPTIONS"):
                connection.send(desk_phone.plain_reply(message, "SIP/2.0 200 OK"))
            continue
        statuses.append(code)
        if code >= 200:
            return message


def place_call(connection, arguments, contact):
    realm = arguments.realm
    target = "sip:%s@%s" % (arguments.number, realm)
    local = "%s:%d" % (arguments.contact_host, arguments.contact_port)
    call_id = "out-%s@phone.invalid" % secrets.token_hex(6)
    from_tag = secrets.token_hex(6)
    media = desk_phone.Media()
    body = offer_sdp(arguments.contact_host, media.port, media.inline)
    statuses = []
    deadline = time.monotonic() + arguments.wait
    connection.send(invite_request(target, arguments.user, realm, call_id, from_tag, 1, local, contact, body))
    print("INVITE_SENT", flush=True)
    final = read_final(connection, statuses, deadline)
    to_header = header(final, "To")
    cseq = 1
    if status_code(final) in (401, 407):
        connection.send(in_dialog("ACK", target, arguments.user, realm, call_id, from_tag, to_header, cseq, local))
        challenge = parse_challenge(final)
        credentials = digest_authorization(arguments.user, arguments.password, "INVITE", target, challenge)
        cseq = 2
        connection.send(invite_request(target, arguments.user, realm, call_id, from_tag, cseq, local, contact, body,
                                       authorization=credentials))
        final = read_final(connection, statuses, deadline)
        to_header = header(final, "To")
    summary = {"statuses": statuses, "final": status_code(final), "number": arguments.number}
    if status_code(final) >= 300:
        connection.send(in_dialog("ACK", target, arguments.user, realm, call_id, from_tag, to_header, cseq, local))
        media.finish()
        return summary
    contact_uri = header(final, "Contact")
    remote_target = target
    if contact_uri:
        remote_target = contact_uri.strip("<>").split(">")[0]
    connection.send(in_dialog("ACK", remote_target, arguments.user, realm, call_id, from_tag, to_header, cseq, local))
    answer = desk_phone.parse_offer(final.split("\r\n\r\n", 1)[1] if "\r\n\r\n" in final else "")
    payload_type = desk_phone.choose_payload_type(answer["payload_types"]) if answer else None
    if answer is None or payload_type is None:
        media.finish()
        summary["answer"] = None
        return summary
    print("ANSWERED %d" % payload_type, flush=True)
    media.start(aimed_at(answer, arguments.media_host), payload_type)
    summary["answer_transport"] = answer["transport"]
    summary["answer_payload_types"] = answer["payload_types"]
    ends = time.monotonic() + arguments.talk_seconds
    ended_by = "talk_seconds"
    try:
        while time.monotonic() < ends:
            connection.sock.settimeout(max(0.1, ends - time.monotonic()))
            try:
                message = connection.read_message()
            except socket.timeout:
                break
            if message.startswith("BYE"):
                connection.send(desk_phone.plain_reply(message, "SIP/2.0 200 OK"))
                ended_by = "callee_hung_up"
                break
    finally:
        media.finish()
    if ended_by == "talk_seconds":
        connection.send(in_dialog("BYE", remote_target, arguments.user, realm, call_id, from_tag, to_header, cseq + 1,
                                  local))
        connection.sock.settimeout(10)
        try:
            summary["bye_status"] = status_code(connection.read_message())
        except (socket.timeout, ConnectionError):
            summary["bye_status"] = None
    summary.update(media.summary())
    summary["ended_by"] = ended_by
    return summary


def aimed_at(answer, media_host):
    """The answer with its address replaced by `media_host` (its port kept), or unchanged without one."""
    if not media_host:
        return answer
    return dict(answer, address=media_host)


def wait_for_file(path, seconds, clock=time.monotonic, sleep=time.sleep):
    """Whether `path` exists within `seconds`, checked every tenth of a second."""
    deadline = clock() + seconds
    while True:
        if os.path.exists(path):
            return True
        if clock() >= deadline:
            return False
        sleep(0.1)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--sni", required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument("--password", required=True)
    parser.add_argument("--number", required=True, help="the number to call, as the Request-URI user")
    parser.add_argument("--contact-host", default="127.0.0.1")
    parser.add_argument("--contact-port", type=int, default=5061)
    parser.add_argument("--talk-seconds", type=float, default=8.0)
    parser.add_argument("--wait", type=float, default=40.0, help="seconds to wait for the call's final response")
    parser.add_argument("--go-file", default=None,
                        help="after registering, wait for this file to exist before calling: siphon-pbx learns a "
                             "registration asynchronously, and a call on a binding it has not stored yet is not "
                             "yet the extension's")
    parser.add_argument("--go-wait", type=float, default=30.0, help="seconds to wait for --go-file")
    parser.add_argument("--media-host", default=None,
                        help="send media to this address instead of the answer's, keeping its port: for a phone "
                             "whose media must leave the address its signalling did")
    arguments = parser.parse_args()

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE
    raw = socket.create_connection((arguments.host, arguments.port), timeout=10)
    connection = Connection(context.wrap_socket(raw, server_hostname=arguments.sni))
    connection.sock.settimeout(20)
    try:
        contact = desk_phone.register(connection, arguments)
        print("REGISTERED", flush=True)
        if arguments.go_file and not wait_for_file(arguments.go_file, arguments.go_wait):
            raise RuntimeError("%s did not appear within %.0f s" % (arguments.go_file, arguments.go_wait))
        summary = place_call(connection, arguments, contact)
    except (RuntimeError, ConnectionError, socket.timeout) as error:
        print("ERROR %s" % error, file=sys.stderr, flush=True)
        return 2
    print("SUMMARY %s" % json.dumps(summary), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
