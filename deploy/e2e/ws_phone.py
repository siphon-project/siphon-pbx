#!/usr/bin/env python3
"""A minimal SIP-over-WebSocket phone (RFC 7118) for deploy/e2e/tls.sh, standard library only.

It is a browser's side of the exchange, without the browser: it opens `wss://<server name><path>` through
the TLS proxy with the `sip` subprotocol, registers one extension with digest authentication (a 401, then
the answer to it), prints what it saw, and holds the connection open so the caller can read the
registration back from siphon-pbx while it is live. It answers a ping and replies to the server's close.

The Contact is a name that resolves nowhere (`.invalid`) with `transport=ws`, the shape a browser binds,
so the only address siphon-sip can record for this phone is the one on the connection: that is what the
caller compares against the address printed here.

It prints one marker per line, so a caller can assert exactly how far the exchange got:

  LOCAL <address>        the address this phone's connection to the proxy leaves from
  UPGRADE <status> <subprotocol>
  CHALLENGE <status>     the answer to the first, unauthenticated REGISTER
  FINAL <status>         the answer to the authenticated one
  HOLDING                registered, connection held open for --hold seconds
  ERROR <reason>         and a status of 1

Usage:
  ws_phone.py --host H --port P --server-name NAME --cacert FILE --user 202 --realm sip.example.test \
              --password SECRET [--path /sip] [--hold 60] [--origin https://shop.example.com]

`--origin` sends an Origin header on the upgrade, as a browser does (`null` is a valid value: a sandboxed page
sends it); without it no Origin is sent, as a program that is not a browser does not.
"""

import argparse
import base64
import hashlib
import os
import secrets
import socket
import ssl
import struct
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

# The digest and the SIP message reading are the TLS phone's: one implementation of each, not two.
from tls_phone import digest_authorization, header, parse_challenge, status_code  # noqa: E402

# RFC 6455 section 1.3: the GUID the server's accept value is derived with.
WEBSOCKET_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

OPCODE_CONTINUATION = 0x0
OPCODE_TEXT = 0x1
OPCODE_BINARY = 0x2
OPCODE_CLOSE = 0x8
OPCODE_PING = 0x9
OPCODE_PONG = 0xA


def accept_key(key):
    """The Sec-WebSocket-Accept value a server answers `key` with (RFC 6455 section 4.2.2)."""
    digest = hashlib.sha1((key + WEBSOCKET_GUID).encode()).digest()
    return base64.b64encode(digest).decode()


def upgrade_request(host, path, key, subprotocol="sip", origin=None):
    """The client's opening handshake (RFC 6455 section 4.1, RFC 7118 section 5), with an Origin when given."""
    origin_line = "Origin: %s\r\n" % origin if origin is not None else ""
    return (
        "GET %s HTTP/1.1\r\n"
        "Host: %s\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        "%s"
        "Sec-WebSocket-Key: %s\r\n"
        "Sec-WebSocket-Version: 13\r\n"
        "Sec-WebSocket-Protocol: %s\r\n"
        "\r\n" % (path, host, origin_line, key, subprotocol)
    ).encode()


def encode_frame(opcode, payload, mask_key=None):
    """One final frame. A client frame is masked (`mask_key` is four bytes); a server's is not."""
    first = 0x80 | opcode
    length = len(payload)
    mask_bit = 0x80 if mask_key is not None else 0
    if length < 126:
        head = struct.pack("!BB", first, mask_bit | length)
    elif length < 1 << 16:
        head = struct.pack("!BBH", first, mask_bit | 126, length)
    else:
        head = struct.pack("!BBQ", first, mask_bit | 127, length)
    if mask_key is None:
        return head + payload
    masked = bytes(byte ^ mask_key[index % 4] for index, byte in enumerate(payload))
    return head + mask_key + masked


class FrameReader:
    """Reads whole messages off a stream, joining fragments, handing control frames up as they come.

    `receive` is a function that returns up to a given number of bytes and b"" at the end of the stream.
    """

    def __init__(self, receive):
        self.receive = receive
        self.buffer = b""
        # The fragments of a data message still being read, which a control frame may interrupt.
        self.parts = []
        self.message_opcode = None

    def take(self, count):
        while len(self.buffer) < count:
            chunk = self.receive(65536)
            if not chunk:
                raise ConnectionError("the connection closed inside a frame")
            self.buffer += chunk
        taken, self.buffer = self.buffer[:count], self.buffer[count:]
        return taken

    def read_frame(self):
        """`(final, opcode, payload)` of the next frame, unmasked."""
        first, second = self.take(2)
        length = second & 0x7F
        if length == 126:
            (length,) = struct.unpack("!H", self.take(2))
        elif length == 127:
            (length,) = struct.unpack("!Q", self.take(8))
        mask_key = self.take(4) if second & 0x80 else None
        payload = self.take(length)
        if mask_key is not None:
            payload = bytes(byte ^ mask_key[index % 4] for index, byte in enumerate(payload))
        return bool(first & 0x80), first & 0x0F, payload

    def read_message(self):
        """`(opcode, payload)` of the next data or control message; a fragmented one is joined."""
        while True:
            final, opcode, payload = self.read_frame()
            if opcode >= OPCODE_CLOSE:
                # A control frame may sit between the fragments of a message and is never fragmented.
                return opcode, payload
            if self.message_opcode is None:
                self.message_opcode = opcode
            self.parts.append(payload)
            if final:
                message = (self.message_opcode, b"".join(self.parts))
                self.parts = []
                self.message_opcode = None
                return message


def read_handshake_response(receive):
    """The server's answer to the upgrade: `(head, rest)`, where `rest` is what followed its blank line."""
    buffer = b""
    while b"\r\n\r\n" not in buffer:
        chunk = receive(65536)
        if not chunk:
            raise ConnectionError("the connection closed before the upgrade was answered")
        buffer += chunk
    head, _, rest = buffer.partition(b"\r\n\r\n")
    return head.decode(errors="replace"), rest


def register_request(user, domain, branch, call_id, tag, sequence, authorization=None):
    """A REGISTER the way a browser phone sends it: over `WS`, a Contact that resolves nowhere."""
    lines = [
        "REGISTER sip:%s SIP/2.0" % domain,
        "Via: SIP/2.0/WS %s.invalid;branch=z9hG4bK%s" % (branch, branch),
        "Max-Forwards: 70",
        "From: <sip:%s@%s>;tag=%s" % (user, domain, tag),
        "To: <sip:%s@%s>" % (user, domain),
        "Call-ID: %s" % call_id,
        "CSeq: %d REGISTER" % sequence,
        "Contact: <sip:%s@%s.invalid;transport=ws>;expires=120" % (secrets.token_hex(4), branch),
        "Expires: 120",
        "Content-Length: 0",
    ]
    if authorization:
        lines.insert(-1, "Authorization: %s" % authorization)
    return ("\r\n".join(lines) + "\r\n\r\n").encode()


class Phone:
    """One WebSocket connection to the proxy, carrying SIP."""

    def __init__(self, sock):
        self.sock = sock
        self.reader = None

    def send(self, opcode, payload):
        self.sock.sendall(encode_frame(opcode, payload, secrets.token_bytes(4)))

    def sip_response(self):
        """The next SIP message, answering a ping on the way."""
        while True:
            opcode, payload = self.reader.read_message()
            if opcode == OPCODE_PING:
                self.send(OPCODE_PONG, payload)
            elif opcode == OPCODE_CLOSE:
                raise ConnectionError("the server closed the WebSocket")
            elif opcode in (OPCODE_TEXT, OPCODE_BINARY):
                message = payload.decode(errors="replace")
                if message.strip():
                    return message


def open_connection(arguments):
    """Connect, upgrade, and return `(phone, local address, upgrade status, subprotocol)`."""
    context = ssl.create_default_context(cafile=arguments.cacert)
    raw = socket.create_connection((arguments.host, arguments.port), timeout=15)
    local_address = raw.getsockname()[0]
    sock = context.wrap_socket(raw, server_hostname=arguments.server_name)
    key = base64.b64encode(secrets.token_bytes(16)).decode()
    sock.sendall(
        upgrade_request(arguments.server_name, arguments.path, key, origin=arguments.origin)
    )
    head, rest = read_handshake_response(sock.recv)
    status = int(head.split(" ", 2)[1]) if head.startswith("HTTP/") else 0
    subprotocol = header(head, "Sec-WebSocket-Protocol") or "-"
    phone = Phone(sock)
    if status == 101 and header(head, "Sec-WebSocket-Accept") != accept_key(key):
        raise ConnectionError("the server's Sec-WebSocket-Accept is not the one for our key")
    pending = [rest]

    def receive(count):
        if pending[0]:
            taken, pending[0] = pending[0][:count], pending[0][count:]
            return taken
        return sock.recv(count)

    phone.reader = FrameReader(receive)
    return phone, local_address, status, subprotocol


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--server-name", required=True)
    parser.add_argument("--cacert", required=True)
    parser.add_argument("--path", default="/sip")
    parser.add_argument("--user", required=True)
    parser.add_argument("--realm", required=True)
    parser.add_argument("--password", required=True)
    parser.add_argument("--hold", type=float, default=0.0)
    parser.add_argument("--origin", default=None)
    arguments = parser.parse_args()

    try:
        phone, local_address, status, subprotocol = open_connection(arguments)
    except (OSError, ConnectionError, ssl.SSLError) as error:
        print("ERROR could not open the WebSocket: %s" % error, flush=True)
        return 1
    print("LOCAL %s" % local_address, flush=True)
    print("UPGRADE %d %s" % (status, subprotocol), flush=True)
    if status != 101:
        return 1

    try:
        branch = secrets.token_hex(6)
        call_id = "%s@ws.invalid" % secrets.token_hex(8)
        tag = secrets.token_hex(4)
        phone.send(
            OPCODE_TEXT,
            register_request(arguments.user, arguments.realm, branch, call_id, tag, 1),
        )
        challenge = phone.sip_response()
        print("CHALLENGE %s" % status_code(challenge), flush=True)
        if status_code(challenge) != 401:
            return 1
        authorization = digest_authorization(
            arguments.user,
            arguments.password,
            "REGISTER",
            "sip:%s" % arguments.realm,
            parse_challenge(challenge),
        )
        phone.send(
            OPCODE_TEXT,
            register_request(
                arguments.user, arguments.realm, branch, call_id, tag, 2, authorization
            ),
        )
        final = phone.sip_response()
        print("FINAL %s" % status_code(final), flush=True)
        if status_code(final) != 200:
            return 0
        print("HOLDING", flush=True)
        deadline = time.monotonic() + arguments.hold
        while time.monotonic() < deadline:
            phone.sock.settimeout(max(0.1, deadline - time.monotonic()))
            try:
                phone.sip_response()
            except socket.timeout:
                break
        return 0
    except (OSError, ConnectionError, ssl.SSLError) as error:
        print("ERROR %s" % error, flush=True)
        return 1


if __name__ == "__main__":
    sys.exit(main())
