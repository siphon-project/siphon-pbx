#!/usr/bin/env python3
"""A minimal SIP-over-TLS phone for deploy/e2e/tls.sh.

It registers one extension through the TLS-terminating proxy and then receives one inbound INVITE on
the SAME connection, answers it, and exits. Receiving the INVITE on the registered connection is the
whole point of the re-encrypted Caddy->siphon-sip hop: siphon-sip reuses the registered TLS connection
to reach a phone behind the proxy, so the INVITE arriving here proves the ring reached a proxied phone.

SIPp cannot stand in for this phone. Its pinned build (v3.5.1) drops a new-Call-ID INVITE that arrives
on a scenario which began with a REGISTER (a client-mode call does not accept a fresh incoming call on
its socket), so it cannot both register and receive on one connection. It also sends no usable TLS SNI,
which the proxy's on-demand certificate issuance needs. This phone sets the SNI, keeps the one
connection, and matches the inbound INVITE itself.

The registered Contact is a documentation address (RFC 5737), deliberately unreachable, exactly like a
real phone's own private address behind the proxy: the INVITE can only arrive by connection reuse, never
by siphon-sip dialing the Contact directly. So a delivered INVITE isolates the fix under test.

Usage:
  tls_phone.py --host H --port P --sni NAME --user 201 --realm sip.example.test \
               --password SECRET --result FILE [--register-wait 20] [--invite-wait 25]

It answers whatever media the offer asks for, SRTP included. A rung leg is anchored at the relay with
the `phone` media profile, so the offer that reaches a phone is SAVP; answering it with plain RTP and no
a=crypto makes the relay reject the answer ("SAVP answer: missing a=crypto"), and siphon-sip then
releases the answered leg and concludes the call 500. That is the relay being right and a phone being
wrong -- a real Yealink answers SRTP -- so this phone echoes the offered crypto tag and suite with a key
of its own.

It prints progress markers (REGISTERED, INVITE_RECEIVED, ANSWERED, HUNGUP) and writes the last one
reached to --result, so the caller can assert exactly how far the exchange got. Exit status is 0 once
the INVITE was received.
"""

import argparse
import base64
import hashlib
import re
import secrets
import socket
import ssl
import sys
import time


def md5_hex(value):
    return hashlib.md5(value.encode()).hexdigest()


def header(message, name):
    match = re.search(r"^%s\s*:\s*(.*)$" % re.escape(name), message, re.IGNORECASE | re.MULTILINE)
    return match.group(1).strip() if match else None


def all_headers(message, name):
    """Every value of a header that may repeat, in the order it arrived (Record-Route)."""
    return [
        match.group(1).strip()
        for match in re.finditer(
            r"^%s\s*:\s*(.*)$" % re.escape(name), message, re.IGNORECASE | re.MULTILINE
        )
    ]


def offered_media(message):
    """The transport profile and crypto line to answer an offer with.

    Returns `(profile, crypto)`: the offer's own `m=audio` profile, and, when the offer carries SRTP
    key material, an `a=crypto` answer naming the tag and suite THIS phone accepts (RFC 4568 section
    5.1.2 -- an answer names the one accepted tag, never a tag of its own invention) with a key of its
    own. `crypto` is None for a plain-RTP offer.
    """
    profile_match = re.search(r"^m=audio\s+\d+\s+(\S+)", message, re.MULTILINE)
    profile = profile_match.group(1) if profile_match else "RTP/AVP"
    crypto_match = re.search(r"^a=crypto:(\S+)\s+(\S+)", message, re.MULTILINE)
    if not crypto_match:
        return profile, None
    # 30 bytes: a 16-byte key and a 14-byte salt, the AES_CM_128 inline parameter.
    key = base64.b64encode(secrets.token_bytes(30)).decode()
    return profile, "a=crypto:%s %s inline:%s" % (
        crypto_match.group(1),
        crypto_match.group(2),
        key,
    )


def uri_of(header_value):
    """The bare URI out of a name-addr (`"x" <sip:..>;tag=1`) or addr-spec header value."""
    if header_value is None:
        return None
    match = re.search(r"<([^>]+)>", header_value)
    return (match.group(1) if match else header_value.split(";")[0]).strip()


def parse_challenge(message):
    """Pull realm, nonce, qop, algorithm out of a WWW-Authenticate header.

    This phone computes MD5 digests only, so of the several challenges a 401 may carry (siphon-pbx lists
    SHA-256 first, then MD5) it answers the MD5 one, as a client that supports one algorithm does (RFC 7616).
    """
    lines = all_headers(message, "WWW-Authenticate") or all_headers(message, "Proxy-Authenticate")
    line = next(
        (candidate for candidate in lines if re.search(r"algorithm\s*=\s*\"?MD5\b", candidate, re.IGNORECASE)),
        lines[0] if lines else "",
    )
    # re.findall with the alternation yields (key, quoted, bare) tuples; keep the non-empty value.
    parsed = {}
    for key, quoted, bare in re.findall(r'(\w+)\s*=\s*(?:"([^"]*)"|([^,\s]+))', line):
        parsed[key.lower()] = quoted if quoted else bare
    return parsed


def digest_authorization(user, password, method, uri, challenge):
    realm = challenge.get("realm", "")
    nonce = challenge.get("nonce", "")
    qop = challenge.get("qop")
    algorithm = challenge.get("algorithm", "MD5")
    ha1 = md5_hex("%s:%s:%s" % (user, realm, password))
    ha2 = md5_hex("%s:%s" % (method, uri))
    parts = [
        'username="%s"' % user,
        'realm="%s"' % realm,
        'nonce="%s"' % nonce,
        'uri="%s"' % uri,
        'algorithm=%s' % algorithm,
    ]
    if qop:
        # siphon-sip may offer several; auth is the one this phone implements.
        qop = "auth"
        nc = "00000001"
        cnonce = secrets.token_hex(8)
        response = md5_hex("%s:%s:%s:%s:%s:%s" % (ha1, nonce, nc, cnonce, qop, ha2))
        parts += ['qop=%s' % qop, 'nc=%s' % nc, 'cnonce="%s"' % cnonce, 'response="%s"' % response]
    else:
        response = md5_hex("%s:%s:%s" % (ha1, nonce, ha2))
        parts.append('response="%s"' % response)
    opaque = challenge.get("opaque")
    if opaque is not None:
        parts.append('opaque="%s"' % opaque)
    return "Digest " + ", ".join(parts)


class Connection:
    """Reads whole SIP messages (headers plus Content-Length body) off one TLS stream."""

    def __init__(self, sock):
        self.sock = sock
        self.buffer = b""

    def send(self, message):
        self.sock.sendall(message.encode())

    def read_message(self):
        while True:
            split = self.buffer.find(b"\r\n\r\n")
            if split != -1:
                head = self.buffer[:split].decode(errors="replace")
                length_value = header(head, "Content-Length")
                body_length = int(length_value) if length_value and length_value.isdigit() else 0
                total = split + 4 + body_length
                if len(self.buffer) >= total:
                    message = self.buffer[:total].decode(errors="replace")
                    self.buffer = self.buffer[total:]
                    if message.strip():
                        return message
                    continue  # a keepalive CRLF blob: skip it
            chunk = self.sock.recv(65535)
            if not chunk:
                raise ConnectionError("the proxy closed the connection")
            self.buffer += chunk


def status_code(message):
    match = re.match(r"SIP/2\.0\s+(\d{3})", message)
    return int(match.group(1)) if match else None


def request_method(message):
    match = re.match(r"([A-Z]+)\s+\S+\s+SIP/2\.0", message)
    return match.group(1) if match else None


def record(result_path, marker):
    print(marker, flush=True)
    if result_path:
        with open(result_path, "w") as handle:
            handle.write(marker + "\n")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--sni", required=True)
    parser.add_argument("--user", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument("--password", required=True)
    parser.add_argument("--result", default="")
    parser.add_argument("--register-wait", type=float, default=20.0)
    parser.add_argument("--invite-wait", type=float, default=25.0)
    # RFC 5737 documentation address: unreachable on purpose (see the module docstring).
    parser.add_argument("--contact-host", default="198.51.100.99")
    parser.add_argument("--contact-port", type=int, default=5061)
    # Hang the answered call up from this end, instead of waiting for the caller to.
    parser.add_argument("--hangup", action="store_true")
    args = parser.parse_args()

    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.check_hostname = False
    context.verify_mode = ssl.CERT_NONE

    raw = socket.create_connection((args.host, args.port), timeout=10)
    sock = context.wrap_socket(raw, server_hostname=args.sni)
    connection = Connection(sock)

    aor = "sip:%s@%s" % (args.user, args.realm)
    registrar_uri = "sip:%s" % args.realm
    contact = "<sip:%s@%s:%d;transport=tls>" % (args.user, args.contact_host, args.contact_port)
    call_id = "reg-%s@phone.invalid" % secrets.token_hex(6)
    from_tag = secrets.token_hex(6)
    branch = "z9hG4bK-%s" % secrets.token_hex(8)
    local = "%s:%d" % (args.contact_host, args.contact_port)

    def register(cseq, authorization=None):
        lines = [
            "REGISTER %s SIP/2.0" % registrar_uri,
            "Via: SIP/2.0/TLS %s;branch=%s-%d" % (local, branch, cseq),
            "Max-Forwards: 70",
            "From: <%s>;tag=%s" % (aor, from_tag),
            "To: <%s>" % aor,
            "Call-ID: %s" % call_id,
            "CSeq: %d REGISTER" % cseq,
            "Contact: %s" % contact,
            "Expires: 300",
            "User-Agent: siphon-pbx-e2e-phone",
        ]
        if authorization:
            lines.append("Authorization: %s" % authorization)
        lines += ["Content-Length: 0", "", ""]
        connection.send("\r\n".join(lines))

    sock.settimeout(args.register_wait)
    register(1)
    reply = connection.read_message()
    if status_code(reply) in (401, 407):
        challenge = parse_challenge(reply)
        authorization = digest_authorization(args.user, args.password, "REGISTER", registrar_uri, challenge)
        register(2, authorization)
        reply = connection.read_message()
    if status_code(reply) != 200:
        print("registration failed:\n%s" % reply, file=sys.stderr, flush=True)
        return 2
    record(args.result, "REGISTERED")

    # Now wait for the ring on the very same connection.
    sock.settimeout(args.invite_wait)
    deadline = time.monotonic() + args.invite_wait
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            print("no INVITE arrived within the wait", file=sys.stderr, flush=True)
            return 3
        sock.settimeout(remaining)
        try:
            message = connection.read_message()
        except socket.timeout:
            print("no INVITE arrived within the wait", file=sys.stderr, flush=True)
            return 3
        method = request_method(message)
        if method == "INVITE":
            record(args.result, "INVITE_RECEIVED")
            invite_via = header(message, "Via")
            invite_from = header(message, "From")
            invite_to = header(message, "To")
            invite_call_id = header(message, "Call-ID")
            invite_cseq = header(message, "CSeq")
            to_tag = secrets.token_hex(6)
            media_profile, media_crypto = offered_media(message)
            print("OFFERED %s%s" % (media_profile, " with crypto" if media_crypto else ""), flush=True)

            def respond(status_line, with_sdp=False):
                lines = [
                    status_line,
                    "Via: %s" % invite_via,
                    "From: %s" % invite_from,
                    "To: %s;tag=%s" % (invite_to, to_tag),
                    "Call-ID: %s" % invite_call_id,
                    "CSeq: %s" % invite_cseq,
                    "Contact: %s" % contact,
                ]
                body = ""
                if with_sdp:
                    sdp = [
                        "v=0",
                        "o=phone 1 1 IN IP4 %s" % args.contact_host,
                        "s=-",
                        "c=IN IP4 %s" % args.contact_host,
                        "t=0 0",
                        "m=audio 40000 %s 0" % media_profile,
                        "a=rtpmap:0 PCMU/8000",
                    ]
                    if media_crypto:
                        sdp.append(media_crypto)
                    sdp.append("")
                    body = "\r\n".join(sdp)
                    lines.append("Content-Type: application/sdp")
                lines.append("Content-Length: %d" % len(body))
                lines.append("")
                lines.append(body)
                connection.send("\r\n".join(lines))

            respond("SIP/2.0 100 Trying")
            respond("SIP/2.0 180 Ringing")
            respond("SIP/2.0 200 OK", with_sdp=True)
            record(args.result, "ANSWERED")

            # The dialog's remote target, reported so a run shows which address siphon-sip told this
            # phone to send in-dialog requests to. Behind the proxy that is siphon-sip's own internal
            # hop -- the port it bound, not the port the phone dialled, because a listener's
            # `advertise` sets the host only -- so nothing the phone sends there would arrive. What
            # makes a BYE work is connection reuse, which is what --hangup below proves.
            remote_target = uri_of(header(message, "Contact"))
            route_set = [uri_of(value) for value in all_headers(message, "Record-Route")]
            print("REMOTE_TARGET %s" % (remote_target or "none"), flush=True)
            for route in route_set:
                print("ROUTE %s" % route, flush=True)

            def hang_up():
                """A BYE from this phone, up the connection the ring arrived on."""
                lines = [
                    "BYE %s SIP/2.0" % (remote_target or ("sip:%s" % args.realm)),
                    "Via: SIP/2.0/TLS %s:%d;branch=z9hG4bK%s"
                    % (args.contact_host, args.contact_port, secrets.token_hex(6)),
                    "Max-Forwards: 70",
                ]
                # The route set, reversed, as a caller-side UA sends it (RFC 3261 section 12.2.1.1).
                for route in reversed(route_set):
                    lines.append("Route: <%s>" % route)
                lines += [
                    # From and To swap: this request goes the other way down the same dialog.
                    "From: %s;tag=%s" % (invite_to, to_tag),
                    "To: %s" % invite_from,
                    "Call-ID: %s" % invite_call_id,
                    "CSeq: 2 BYE",
                    "Content-Length: 0",
                    "",
                    "",
                ]
                connection.send("\r\n".join(lines))
                # siphon-sip's answer to a request this phone sent up the reused connection.
                while True:
                    answer = connection.read_message()
                    code = status_code(answer)
                    if code is None:
                        continue  # a request of its own crossing ours; not the answer to the BYE
                    if code >= 200:
                        record(
                            args.result,
                            "HUNGUP" if code < 300 else "HANGUP_REFUSED_%d" % code,
                        )
                        return

            # Best effort from here: soak up the ACK, then either hang up from this end or answer the
            # caller's BYE. Reaching ANSWERED is already the ring's proof; do not fail the run on the
            # teardown -- tls.sh decides what a missing HUNGUP means.
            try:
                sock.settimeout(5.0)
                while True:
                    try:
                        follow = connection.read_message()
                    except socket.timeout:
                        # A real phone hangs up whether or not the ACK showed up.
                        if args.hangup:
                            hang_up()
                        break
                    method = request_method(follow)
                    if method == "ACK" and args.hangup:
                        hang_up()
                        break
                    if method == "BYE":
                        connection.send("\r\n".join([
                            "SIP/2.0 200 OK",
                            "Via: %s" % header(follow, "Via"),
                            "From: %s" % header(follow, "From"),
                            "To: %s" % header(follow, "To"),
                            "Call-ID: %s" % header(follow, "Call-ID"),
                            "CSeq: %s" % header(follow, "CSeq"),
                            "Content-Length: 0",
                            "",
                            "",
                        ]))
                        break
            except Exception:
                pass
            return 0
        elif method == "OPTIONS":
            connection.send("\r\n".join([
                "SIP/2.0 200 OK",
                "Via: %s" % header(message, "Via"),
                "From: %s" % header(message, "From"),
                "To: %s" % header(message, "To"),
                "Call-ID: %s" % header(message, "Call-ID"),
                "CSeq: %s" % header(message, "CSeq"),
                "Content-Length: 0",
                "",
                "",
            ]))
        # anything else (a keepalive, a stray response): keep waiting for the INVITE


if __name__ == "__main__":
    sys.exit(main())
