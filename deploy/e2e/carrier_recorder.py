#!/usr/bin/env python3
"""A carrier that records what is sent to it, for deploy/e2e/whatsapp.sh. Standard library only.

It listens on one UDP port and appends the request line of every request it receives to --log, one per line
(`INVITE sip:...`). OPTIONS (siphon-sip's health probe) is answered 200 and an INVITE 503, so a call the
deployment places through it fails fast and says it was here; anything else is only recorded. What the script
asserts is whether the log holds an INVITE: a call that must never reach a carrier leaves it empty, and the
identical call from a caller who may reach one leaves exactly the line it was sent.
"""

import argparse
import socket


def answer(request, status_line):
    """A final response to `request` carrying its transaction headers; a To-tag is added to the To."""
    lines = request.split("\r\n")
    kept = []
    for line in lines[1:]:
        if not line:
            break
        name = line.split(":", 1)[0].lower()
        if name in ("via", "from", "call-id", "cseq"):
            kept.append(line)
        elif name == "to":
            kept.append(line if "tag=" in line else line + ";tag=carrier")
    return "\r\n".join([status_line, *kept, "Content-Length: 0", "", ""]).encode()


def request_line(datagram):
    """The first line of a datagram when it is a request, and None for a response or noise."""
    text = datagram.decode("utf-8", "replace")
    first = text.split("\r\n", 1)[0]
    if first.endswith("SIP/2.0") and not first.startswith("SIP/2.0"):
        return first[: -len(" SIP/2.0")]
    return None


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--log", required=True)
    arguments = parser.parse_args()
    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(("0.0.0.0", arguments.port))
    print("LISTENING", arguments.port, flush=True)
    while True:
        datagram, peer = server.recvfrom(65535)
        line = request_line(datagram)
        if line is None:
            continue
        with open(arguments.log, "a", encoding="utf-8") as log:
            log.write(line + "\n")
        text = datagram.decode("utf-8", "replace")
        method = line.split(" ", 1)[0]
        if method == "OPTIONS":
            server.sendto(answer(text, "SIP/2.0 200 OK"), peer)
        elif method == "INVITE":
            server.sendto(answer(text, "SIP/2.0 503 Service Unavailable"), peer)


if __name__ == "__main__":
    main()
