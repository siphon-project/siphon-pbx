#!/usr/bin/env python3
"""A fake Microsoft Teams Direct Routing peer for deploy/e2e/teams.sh. Standard library only.

Two roles, one per run:

  serve   Microsoft's SIP proxy: a TLS listener that REQUIRES a client certificate signed by the test
          authority (which is what proves siphon-sip presented the SBC certificate on its own connections),
          answers OPTIONS, and answers each INVITE for a Teams user 100, 180, 200 with SDES-SRTP. It writes
          one JSON line per request it receives to --log, so the script asserts on what arrived on the wire.
          --busy NUMBER rings that Teams user and then answers 486, the user declining after being alerted;
          --refuse NUMBER answers 503 before ringing anyone, a proxy that reached nobody.
          --sbc-fqdn NAME refuses (403, Reason cause 63) an OPTIONS whose Contact or top Via host is not
          NAME, as Microsoft refuses a probe that does not name the SBC; each request's log line carries
          the Via and the reason it was refused, if it was.

  call    A Teams user placing a call through Microsoft: a TLS connection to the SBC's Teams port with the
          organisation's derived-trunk FQDN as SNI, the server certificate verified against the test
          authority for that name, an OPTIONS, then an INVITE carrying the user's number asserted, an offer
          of RTP/SAVP with a=crypto, and the result written to --result as JSON: every status and the
          Contact of every 18x and 2xx.

Both roles carry real SRTP once a call is answered (srtp.py): they send AES_CM_128_HMAC_SHA1_80 packets at
the address the other side's SDP names, keyed with their own inline key, and count what arrives, keeping
only packets that authenticate under the key the other side's SDP gave. A packet the media engine sent that
this decrypts is the engine's own SRTP, and a packet this sent that the engine forwarded was decrypted by it.
"""

import argparse
import base64
import json
import re
import secrets
import socket
import ssl
import sys
import threading
import time

import srtp

PACKET_MS = 20
PCMU_SILENCE = b"\xff" * 160
# What the fake sends is PCMU, so it says so: the payload type its own answer lists first, never the one the
# peer's offer led with (a consult's early offer leads with Opus), which an engine decoding the answered format
# refuses.
PCMU_PAYLOAD_TYPE = 0


# ── parsing ─────────────────────────────────────────────────────────────────────────────────────────────


def header(message, name):
    """The first value of a header, by its full name, whatever its case."""
    match = re.search(r"^%s\s*:\s*(.*)$" % re.escape(name), message, re.IGNORECASE | re.MULTILINE)
    return match.group(1).strip() if match else None


def status_code(message):
    match = re.match(r"SIP/2\.0\s+(\d{3})", message)
    return int(match.group(1)) if match else None


def request_line(message):
    """`(method, request URI)` of a request, or None for a response."""
    match = re.match(r"([A-Z]+)\s+(\S+)\s+SIP/2\.0", message)
    return (match.group(1), match.group(2)) if match else None


def via_host(value):
    """The sent-by host of a Via header value (`SIP/2.0/TLS host:port;branch=...`), or None."""
    if value is None:
        return None
    parts = value.split(None, 1)
    if len(parts) != 2:
        return None
    sent_by = parts[1].split(";", 1)[0].strip()
    if sent_by.startswith("["):
        return sent_by[1:].split("]", 1)[0]
    return sent_by.split(":", 1)[0]


def probe_refusal(message, sbc_fqdn):
    """Why Microsoft refuses an OPTIONS probe, or None when it takes it.

    Microsoft's proxies check that an SBC's OPTIONS names the SBC's FQDN, the name its certificate covers,
    in both the Contact and the top Via. A probe that advertises anything else (a bare IP address, the
    listener the phones register on) is refused. The fake does the same, so a probe that leaves from the
    wrong listener fails here the way it fails against Microsoft, not only on the connection's certificate.
    """
    contact = host_of(uri_of(header(message, "Contact")))
    sent_by = via_host(header(message, "Via"))
    if contact != sbc_fqdn:
        return "Contact host %r is not the SBC FQDN %r" % (contact, sbc_fqdn)
    if sent_by != sbc_fqdn:
        return "Via sent-by host %r is not the SBC FQDN %r" % (sent_by, sbc_fqdn)
    return None


def port_of(uri):
    """The port of a sip or sips URI, as text, or None when it names none."""
    if uri is None:
        return None
    rest = uri.split(":", 1)[1] if ":" in uri else uri
    rest = rest.split("@", 1)[1] if "@" in rest else rest
    rest = rest.split(";", 1)[0]
    if rest.startswith("["):
        rest = rest.split("]", 1)[1] if "]" in rest else ""
    elif ":" in rest:
        rest = ":" + rest.split(":", 1)[1]
    else:
        return None
    return rest[1:] if rest.startswith(":") and len(rest) > 1 else None


def identity_fault(message, client_certificate, sbc_fqdn, teams_port):
    """Why a request from siphon-sip does not carry the SBC's identity, or None when it does.

    Every request siphon-sip sends Microsoft, a call's INVITE, its ACK and its BYE as much as a probe,
    has to present the SBC and nothing else: the top Via names the SBC FQDN of the call (the base or a
    derived trunk's, anything under it), a Contact names such an FQDN on the Teams port, and the
    connection presented the SBC certificate. A request that leaves with the phones' TLS identity (a
    bare address, the phones' port) fails here the way Microsoft refuses it. This only records the
    verdict; the call carries on, so one wrong request does not hide the ones after it.
    """
    if not sbc_fqdn:
        return None

    def names_the_sbc(host):
        return host is not None and (host == sbc_fqdn or host.endswith("." + sbc_fqdn))

    faults = []
    sent_by = via_host(header(message, "Via"))
    if not names_the_sbc(sent_by):
        faults.append("Via sent-by host %r is not under the SBC FQDN %r" % (sent_by, sbc_fqdn))
    contact = uri_of(header(message, "Contact"))
    if contact is not None:
        if not names_the_sbc(host_of(contact)):
            faults.append("Contact host %r is not under the SBC FQDN %r" % (host_of(contact), sbc_fqdn))
        if teams_port and port_of(contact) != teams_port:
            faults.append("Contact port %r is not the Teams port %r" % (port_of(contact), teams_port))
    if client_certificate != sbc_fqdn:
        faults.append("connection presented the certificate %r, not the SBC's %r"
                      % (client_certificate, sbc_fqdn))
    return "; ".join(faults) or None


def uri_of(value):
    """The URI inside a name-addr or addr-spec header value."""
    if value is None:
        return None
    match = re.search(r"<([^>]+)>", value)
    return (match.group(1) if match else value.split(";")[0]).strip()


def host_of(uri):
    """The host of a sip or sips URI, without user, port or parameters."""
    if uri is None:
        return None
    rest = uri.split(":", 1)[1] if ":" in uri else uri
    rest = rest.split("@", 1)[1] if "@" in rest else rest
    rest = rest.split(";", 1)[0]
    if rest.startswith("["):
        return rest[1:].split("]", 1)[0]
    return rest.split(":", 1)[0]


def body_of(message):
    split = message.find("\r\n\r\n")
    return message[split + 4:] if split != -1 else ""


def media_of(sdp):
    """What an SDP says about its audio: address, port, transport, first payload type, and the inline key
    of its first crypto line (None without one)."""
    connection = re.search(r"^c=IN IP[46] (\S+)", sdp, re.MULTILINE)
    audio = re.search(r"^m=audio (\d+) (\S+) ([\d ]+)", sdp, re.MULTILINE)
    crypto = re.search(r"^a=crypto:(\d+) (\S+) inline:(\S+)", sdp, re.MULTILINE)
    if not (connection and audio):
        return None
    return {
        "address": connection.group(1),
        "port": int(audio.group(1)),
        "transport": audio.group(2),
        "payload_type": int(audio.group(3).split()[0]),
        "crypto_tag": crypto.group(1) if crypto else None,
        "suite": crypto.group(2) if crypto else None,
        "inline": crypto.group(3).split("|")[0] if crypto else None,
    }


def is_a_delayed_offer(message):
    """Whether `message` is a new call's INVITE without an offer, which Direct Routing refuses ("doesn't
    support Delayed Offer Invite (Invite without SDP)"). A re-INVITE inside a dialog, which has a To tag, is
    not a new call."""
    to = header(message, "To") or ""
    return media_of(body_of(message)) is None and ";tag=" not in to


def is_a_reinvite(message):
    """Whether `message` is an INVITE inside a dialog this side already answered: its To carries our tag
    (RFC 3261 section 12.2.1.1). It is answered in that dialog, never as a new call."""
    return ";tag=" in (header(message, "To") or "")


def sdp(address, port, inline, tag="1"):
    """An offer or an answer of SDES-SRTP audio, G.711 and telephone events, as Teams' media processors
    make one: no ICE, since media bypass is not used."""
    return "\r\n".join([
        "v=0",
        "o=- %d 1 IN IP4 %s" % (secrets.randbelow(1 << 31), address),
        "s=-",
        "c=IN IP4 %s" % address,
        "t=0 0",
        "m=audio %d RTP/SAVP 0 8 101" % port,
        "a=rtpmap:0 PCMU/8000",
        "a=rtpmap:8 PCMA/8000",
        "a=rtpmap:101 telephone-event/8000",
        "a=crypto:%s AES_CM_128_HMAC_SHA1_80 inline:%s" % (tag, inline),
        "a=sendrecv",
        "a=ptime:20",
        "",
    ])


def new_inline():
    return base64.b64encode(secrets.token_bytes(30)).decode()


# ── transport ───────────────────────────────────────────────────────────────────────────────────────────


class Connection:
    """Whole SIP messages off one TLS stream, sent and read under one lock each."""

    def __init__(self, sock):
        self.sock = sock
        self.buffer = b""
        self.lock = threading.Lock()

    def send(self, message):
        with self.lock:
            self.sock.sendall(message.encode())

    def read(self):
        while True:
            split = self.buffer.find(b"\r\n\r\n")
            if split != -1:
                head = self.buffer[:split].decode(errors="replace")
                length = header(head, "Content-Length")
                total = split + 4 + (int(length) if length and length.isdigit() else 0)
                if len(self.buffer) >= total:
                    message = self.buffer[:total].decode(errors="replace")
                    self.buffer = self.buffer[total:]
                    if message.strip():
                        return message
                    continue
            chunk = self.sock.recv(65535)
            if not chunk:
                raise ConnectionError("the peer closed the connection")
            self.buffer += chunk


def user_of(uri):
    """The user part of a sip URI, or None."""
    if uri is None or "@" not in uri:
        return None
    return uri.split(":", 1)[1].split("@", 1)[0] if ":" in uri else uri.split("@", 1)[0]


def response(request, status, extra=(), body="", to=None):
    """A response to `request`, its dialog headers copied and a To-tag added where it has none. `to` names
    the To outright, so every response of one dialog carries the same tag."""
    to = to or header(request, "To")
    if ";tag=" not in to:
        to += ";tag=ms%s" % secrets.token_hex(4)
    lines = [
        "SIP/2.0 %s" % status,
        "Via: %s" % header(request, "Via"),
        "From: %s" % header(request, "From"),
        "To: %s" % to,
        "Call-ID: %s" % header(request, "Call-ID"),
        "CSeq: %s" % header(request, "CSeq"),
    ]
    lines += list(extra)
    if body:
        lines.append("Content-Type: application/sdp")
    lines += ["Content-Length: %d" % len(body.encode()), "", body]
    return "\r\n".join(lines)


# ── media ───────────────────────────────────────────────────────────────────────────────────────────────


class Media:
    """One call's SRTP both ways: sent to `remote` under our key, received and authenticated under theirs."""

    def __init__(self, local_address):
        self.sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self.sock.bind((local_address, 0))
        self.port = self.sock.getsockname()[1]
        self.inline = new_inline()
        self.sent = 0
        self.received = 0
        self.authenticated = 0
        self.sources = set()
        self.lock = threading.Lock()
        self.remote = None
        self.theirs = None

    def follow(self, remote):
        """Take a re-offer (media_of of it): send to its address from now on and authenticate under its key.
        A re-offer may change both (RFC 3264 section 8, RFC 4568 section 7.1.4), as a consult's join does when
        it moves the leg onto the caller's engine call."""
        with self.lock:
            self.remote = remote
            self.theirs = srtp.Context(remote["inline"]) if remote.get("inline") else None

    def run(self, remote, seconds):
        """Send for `seconds` to `remote` (media_of of the other side's SDP), counting what comes back."""
        ours = srtp.Context(self.inline)
        self.follow(remote)
        ssrc = secrets.randbits(32)
        self.sock.settimeout(0.005)
        deadline = time.monotonic() + seconds
        next_send = time.monotonic()
        sequence = secrets.randbelow(1000)
        while time.monotonic() < deadline:
            now = time.monotonic()
            with self.lock:
                remote, theirs = self.remote, self.theirs
            if now >= next_send:
                packet = srtp.rtp_packet(sequence, sequence * 160, ssrc, PCMU_SILENCE,
                                         PCMU_PAYLOAD_TYPE)
                self.sock.sendto(ours.protect(packet), (remote["address"], remote["port"]))
                self.sent += 1
                sequence += 1
                next_send += PACKET_MS / 1000
            try:
                data, source = self.sock.recvfrom(4096)
            except socket.timeout:
                continue
            self.received += 1
            self.sources.add("%s:%d" % source)
            if theirs is not None and theirs.unprotect(data) is not None:
                self.authenticated += 1
        self.sock.close()

    def summary(self):
        return {
            "sent": self.sent,
            "received": self.received,
            "authenticated": self.authenticated,
            "sources": sorted(self.sources),
        }


# ── serve: Microsoft's proxy ────────────────────────────────────────────────────────────────────────────


def serve(arguments):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(arguments.cert, arguments.key)
    context.load_verify_locations(arguments.ca)
    # Microsoft's proxies require the SBC's certificate on the SBC's own connections; so does this one, so
    # a connection that reaches the log presented one the test authority signed.
    context.verify_mode = ssl.CERT_REQUIRED
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    host, port = arguments.listen.rsplit(":", 1)
    listener.bind((host, int(port)))
    listener.listen(16)
    log_lock = threading.Lock()
    # A call's state is the proxy's, not one connection's: an in-dialog request may arrive over a connection
    # of its own (siphon-sip opens a verified one rather than reuse one it has not verified for that name),
    # and Microsoft's proxies match a request to its dialog, not to the connection it came on.
    calls = {}
    late_offers = {}
    calls_lock = threading.Lock()

    def log(entry):
        with log_lock, open(arguments.log, "a") as handle:
            handle.write(json.dumps(entry) + "\n")

    def handle(raw, peer):
        # Without TCP_NODELAY the 180 and 200 sent right after the 100 wait behind Nagle for the peer's
        # delayed ACK (~40 ms), while the media thread already sends SRTP: the engine counts those first
        # packets as dropped because the answer carrying their key has not reached it yet.
        raw.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        try:
            sock = context.wrap_socket(raw, server_side=True)
        except (ssl.SSLError, OSError) as error:
            log({"event": "handshake_refused", "peer": "%s:%d" % peer, "error": str(error)})
            return
        subject = dict(item[0] for item in sock.getpeercert().get("subject", ()))
        connection = Connection(sock)
        started = set()
        try:
            while True:
                message = connection.read()
                line = request_line(message)
                if line is None:
                    continue
                method, uri = line
                refusal = probe_refusal(message, arguments.sbc_fqdn) \
                    if method == "OPTIONS" and arguments.sbc_fqdn else None
                log({
                    "event": "request",
                    "method": method,
                    "uri": uri,
                    "from": header(message, "From"),
                    "to": header(message, "To"),
                    "contact": header(message, "Contact"),
                    "via": header(message, "Via"),
                    "refused": refusal,
                    "identity_fault": identity_fault(message, subject.get("commonName"),
                                                     arguments.sbc_fqdn, arguments.teams_port),
                    "p_asserted_identity": header(message, "P-Asserted-Identity"),
                    "client_certificate": subject.get("commonName"),
                    "peer": "%s:%d" % peer,
                    "call_id": header(message, "Call-ID"),
                    # An INVITE's offer, or for an INVITE that came without one (a late offer, RFC 3264
                    # section 5) the answer the ACK carries to the offer this side made in its 200.
                    "sdp": media_of(body_of(message)) if method in ("INVITE", "ACK") else None,
                })
                if method == "OPTIONS" and refusal:
                    # Microsoft's refusal of a probe that does not name the SBC: SIP cause 63 (Q.850 "service
                    # or option not available"), a final response rather than silence.
                    connection.send(response(message, "403 Forbidden",
                                             ['Reason: Q.850;cause=63;text="%s"' % refusal]))
                elif method == "OPTIONS":
                    connection.send(response(message, "200 OK"))
                elif method == "INVITE" and is_a_reinvite(message):
                    # A re-INVITE (a bridge, a hold, a refresh): answered in the dialog it belongs to, with
                    # the To unchanged and this side's own port and key, as Microsoft keeps its session; the
                    # media follows the re-offer's address and key.
                    contact = "Contact: <sip:%s:%s;transport=tls>" % (host, port)
                    offer = media_of(body_of(message))
                    with calls_lock:
                        entry = calls.get(header(message, "Call-ID")) or \
                            late_offers.get(header(message, "Call-ID"))
                    media = entry[0] if isinstance(entry, tuple) else entry
                    log({"event": "reinvite", "call_id": header(message, "Call-ID"),
                         "known": media is not None})
                    if media is None:
                        connection.send(response(message, "481 Call/Transaction Does Not Exist"))
                        continue
                    if offer and isinstance(entry, tuple):
                        media.follow(offer)
                    answer = sdp(host, media.port, media.inline,
                                 offer["crypto_tag"] if offer and offer["crypto_tag"] else "1")
                    connection.send(response(message, "200 OK", [contact], body=answer))
                elif method == "INVITE":
                    offer = media_of(body_of(message))
                    contact = "Contact: <sip:%s:%s;transport=tls>" % (host, port)
                    to = "%s;tag=ms%s" % (header(message, "To"), secrets.token_hex(4))
                    connection.send(response(message, "100 Trying"))
                    called = user_of(uri)
                    if is_a_delayed_offer(message):
                        # Direct Routing "doesn't support Delayed Offer Invite (Invite without SDP)". A call
                        # that reaches Teams only because this fake answered an offerless INVITE would pass
                        # here and fail against Microsoft, so a new call without an offer is refused. The
                        # response code is this fake's choice (488, RFC 3261 section 21.4.26); Microsoft's
                        # own is not documented.
                        log({"event": "delayed_offer_refused", "call_id": header(message, "Call-ID"),
                             "uri": uri})
                        connection.send(response(message, "488 Not Acceptable Here", to=to))
                        continue
                    if called in arguments.refuse:
                        # Before any 101-199: this proxy reached nobody, so a dial may try the next.
                        connection.send(response(message, "503 Service Unavailable", to=to))
                        continue
                    connection.send(response(message, "180 Ringing", [contact], to=to))
                    if called in arguments.busy:
                        # After the 180: the Teams user was alerted and declined.
                        connection.send(response(message, "486 Busy Here", [contact], to=to))
                        continue
                    media = Media(host)
                    # The answer names the crypto tag of the offer it accepts (RFC 4568 section 5.1.2).
                    answer = sdp(host, media.port, media.inline,
                                 offer["crypto_tag"] if offer and offer["crypto_tag"] else "1")
                    connection.send(response(message, "200 OK", [contact], body=answer, to=to))
                    started.add(header(message, "Call-ID"))
                    if offer:
                        thread = threading.Thread(target=media.run, args=(offer, arguments.talk), daemon=True)
                        thread.start()
                        with calls_lock:
                            calls[header(message, "Call-ID")] = (media, thread)
                    else:
                        with calls_lock:
                            late_offers[header(message, "Call-ID")] = media
                elif method == "ACK":
                    # A late offer's answer arrives here, and only now is there an address to send to.
                    with calls_lock:
                        media = late_offers.pop(header(message, "Call-ID"), None)
                    answered = media_of(body_of(message))
                    if media is not None and answered:
                        thread = threading.Thread(target=media.run, args=(answered, arguments.talk),
                                                  daemon=True)
                        thread.start()
                        with calls_lock:
                            calls[header(message, "Call-ID")] = (media, thread)
                elif method == "BYE":
                    connection.send(response(message, "200 OK"))
                    with calls_lock:
                        entry = calls.pop(header(message, "Call-ID"), None)
                    if isinstance(entry, tuple):
                        entry[1].join(timeout=arguments.talk + 2)
                        log({"event": "media", "call_id": header(message, "Call-ID"), **entry[0].summary()})
                else:
                    connection.send(response(message, "200 OK"))
        except (ConnectionError, OSError, ssl.SSLError):
            pass
        finally:
            # The calls this connection set up and nothing ended: report what their media did.
            with calls_lock:
                left = [(call_id, calls.pop(call_id)) for call_id in started if call_id in calls]
            for call_id, entry in left:
                if isinstance(entry, tuple):
                    entry[1].join(timeout=arguments.talk + 2)
                    log({"event": "media", "call_id": call_id, **entry[0].summary()})

    while True:
        raw, peer = listener.accept()
        threading.Thread(target=handle, args=(raw, peer), daemon=True).start()


# ── call: a Teams user placing a call ───────────────────────────────────────────────────────────────────


def place_call(arguments):
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
    context.load_verify_locations(arguments.ca)
    context.check_hostname = True
    context.verify_mode = ssl.CERT_REQUIRED
    context.load_cert_chain(arguments.cert, arguments.key)
    host, port = arguments.target.rsplit(":", 1)
    raw = socket.create_connection((host, int(port)), timeout=10, source_address=(arguments.source, 0))
    result = {"sni": arguments.sni, "statuses": [], "contacts": []}
    try:
        sock = context.wrap_socket(raw, server_hostname=arguments.sni)
    except ssl.SSLError as error:
        result["handshake"] = "refused: %s" % error
        write(arguments.result, result)
        return 2
    certificate = sock.getpeercert()
    result["handshake"] = "verified"
    result["server_names"] = [value for kind, value in certificate.get("subjectAltName", ()) if kind == "DNS"]
    local_host, local_port = sock.getsockname()[:2]
    connection = Connection(sock)
    sock.settimeout(arguments.wait)
    via = lambda branch: "Via: SIP/2.0/TLS %s:%d;branch=z9hG4bK%s" % (local_host, local_port, branch)

    # OPTIONS first, as Microsoft's proxies send them to an SBC.
    connection.send("\r\n".join([
        "OPTIONS sip:%s:%s;transport=tls SIP/2.0" % (arguments.sni, port),
        via(secrets.token_hex(6)),
        "Max-Forwards: 70",
        "From: <sip:sip.pstnhub.microsoft.com>;tag=o%s" % secrets.token_hex(4),
        "To: <sip:%s>" % arguments.sni,
        "Call-ID: options-%s@fake.invalid" % secrets.token_hex(6),
        "CSeq: 1 OPTIONS",
        "Content-Length: 0",
        "",
        "",
    ]))
    result["options"] = status_code(connection.read())
    if arguments.options_only:
        write(arguments.result, result)
        return 0

    media = Media(arguments.source)
    offer = sdp(arguments.source, media.port, media.inline)
    call_id = arguments.call_id
    from_tag = "t%s" % secrets.token_hex(4)
    from_header = "From: <sip:%s@sip.pstnhub.microsoft.com;user=phone>;tag=%s" % (arguments.caller, from_tag)
    to_header = "To: <%s>" % arguments.request_uri
    branch = secrets.token_hex(6)
    lines = [
        "INVITE %s SIP/2.0" % arguments.request_uri,
        via(branch),
        "Max-Forwards: 70",
        from_header,
        to_header,
        "Call-ID: %s" % call_id,
        "CSeq: 1 INVITE",
        "Contact: <sip:%s@%s:%d;transport=tls>" % (arguments.caller, local_host, local_port),
        "P-Asserted-Identity: <sip:%s@sip.pstnhub.microsoft.com;user=phone>" % arguments.asserted,
        "Content-Type: application/sdp",
        "Content-Length: %d" % len(offer.encode()),
        "",
        offer,
    ]
    connection.send("\r\n".join(lines))
    final = None
    while final is None:
        try:
            message = connection.read()
        except (socket.timeout, ConnectionError) as error:
            # Nothing final arrived: what an INVITE that is dropped in silence gets. Recorded, not raised,
            # because for a stranger's INVITE that is the expected outcome.
            result["final"] = None
            result["ended"] = str(error) or "timed out"
            write(arguments.result, result)
            return 0
        code = status_code(message)
        if code is None:
            continue
        result["statuses"].append(code)
        if 100 < code < 300:
            result["contacts"].append({"status": code, "contact": header(message, "Contact"),
                                       "host": host_of(uri_of(header(message, "Contact")))})
        if code >= 200:
            final = message
    code = status_code(final)
    result["final"] = code
    to_answered = header(final, "To")
    remote_target = uri_of(header(final, "Contact")) or arguments.request_uri

    def in_dialog(method, cseq, request_uri=None):
        return "\r\n".join([
            "%s %s SIP/2.0" % (method, request_uri or remote_target),
            via(secrets.token_hex(6) if method != "ACK" or code < 300 else branch),
            "Max-Forwards: 70",
            from_header,
            "To: %s" % to_answered,
            "Call-ID: %s" % call_id,
            "CSeq: %d %s" % (cseq, method),
            "Content-Length: 0",
            "",
            "",
        ])

    if code >= 300:
        # The ACK of a non-2xx goes to the same Request-URI on the INVITE's own branch (RFC 3261 17.1.1.3).
        connection.send(in_dialog("ACK", 1, arguments.request_uri))
        write(arguments.result, result)
        return 0
    connection.send(in_dialog("ACK", 1))
    answer = media_of(body_of(final))
    result["answer"] = answer
    if answer:
        media.run(answer, arguments.talk)
        result["media"] = media.summary()
    cseq = 2
    if arguments.refer_to:
        # The Teams user pressing transfer. What matters is how fast an answer comes and what it is: a
        # REFER nobody decides is answered 603 by siphon-sip's own three-second deadline.
        refer = in_dialog("REFER", cseq).replace(
            "Content-Length: 0",
            "Refer-To: <%s>\r\nReferred-By: <sip:%s@sip.pstnhub.microsoft.com>\r\nContent-Length: 0"
            % (arguments.refer_to, arguments.caller),
        )
        cseq += 1
        sent = time.monotonic()
        connection.send(refer)
        while True:
            message = connection.read()
            if status_code(message) and "REFER" in (header(message, "CSeq") or ""):
                if status_code(message) >= 200:
                    result["refer"] = {
                        "status": status_code(message),
                        "reason": message.split("\r\n", 1)[0].split(" ", 2)[2],
                        "milliseconds": int((time.monotonic() - sent) * 1000),
                    }
                    break
    connection.send(in_dialog("BYE", cseq))
    try:
        while True:
            message = connection.read()
            line = request_line(message)
            if line and line[0] == "BYE":
                connection.send(response(message, "200 OK"))
                result["bye"] = "theirs"
                break
            if status_code(message) and "BYE" in (header(message, "CSeq") or ""):
                result["bye"] = status_code(message)
                break
    except (socket.timeout, ConnectionError):
        result["bye"] = "no answer"
    write(arguments.result, result)
    return 0


def write(path, result):
    with open(path, "w") as handle:
        json.dump(result, handle)
    print(json.dumps(result), flush=True)


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="role", required=True)
    serving = sub.add_parser("serve")
    serving.add_argument("--listen", required=True)
    serving.add_argument("--log", required=True)
    serving.add_argument("--talk", type=float, default=3.0)
    serving.add_argument("--busy", action="append", default=[])
    serving.add_argument("--refuse", action="append", default=[])
    serving.add_argument("--sbc-fqdn", default="",
                         help="refuse an OPTIONS whose Contact or top Via does not name this host")
    serving.add_argument("--teams-port", default="",
                         help="the Teams listener's port: a Contact on any other is recorded as an identity fault")
    calling = sub.add_parser("call")
    calling.add_argument("--target", required=True)
    calling.add_argument("--source", required=True)
    calling.add_argument("--sni", required=True)
    calling.add_argument("--request-uri", default="")
    calling.add_argument("--caller", default="+15550101")
    calling.add_argument("--asserted", default="+15550101")
    calling.add_argument("--call-id", default="teams-%s@fake.invalid" % secrets.token_hex(6))
    calling.add_argument("--result", required=True)
    calling.add_argument("--talk", type=float, default=3.0)
    calling.add_argument("--wait", type=float, default=30.0)
    calling.add_argument("--options-only", action="store_true")
    calling.add_argument("--refer-to", default="")
    for role in (serving, calling):
        role.add_argument("--ca", required=True)
        role.add_argument("--cert", required=True)
        role.add_argument("--key", required=True)
    arguments = parser.parse_args()
    if arguments.role == "serve":
        return serve(arguments)
    return place_call(arguments)


if __name__ == "__main__":
    sys.exit(main())
