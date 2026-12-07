#!/usr/bin/env python3
"""The two things deploy/e2e/kernel_firewall.sh needs a client for, from a source address of its choosing.

    kernel_firewall_probe.py connect --source ADDRESS --target ADDRESS --port PORT [--timeout SECONDS]
    kernel_firewall_probe.py scan    --source ADDRESS --target ADDRESS --port PORT [--count N]

`connect` opens one TCP connection and says what became of it through its exit status, because what the
script has to tell apart is a packet that was dropped (nothing comes back, the attempt times out) from one
that was refused (a reset comes back): only the first is a firewall.

    0  connected
    3  timed out: the SYN was dropped, or never answered
    4  refused: something answered, with a reset

`scan` sends SIP OPTIONS requests over TCP carrying a User-Agent siphon-sip's scanner block recognises, which
over a connection-oriented transport it scores as a strong signal against the sender, so enough of them from
one address get it banned. It ends cleanly however the other side treats the connection: once the source is
banned the connection is reset, and that is the outcome being produced and not an error.

Standard library only. The source address is bound explicitly, so it is the one siphon-sip sees; in the
network namespace this runs in, any address of 127.0.0.0/8 is local and can be bound.
"""

import argparse
import socket
import sys

CONNECTED = 0
TIMED_OUT = 3
REFUSED = 4

# One of the signatures in siphon-pbx's rendered `security.scanner_block` (SCANNER_USER_AGENTS).
SCANNER_USER_AGENT = "friendly-scanner"


def connect(source, target, port, timeout):
    """One TCP connection from `source`, classified as CONNECTED, TIMED_OUT or REFUSED."""
    client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    client.settimeout(timeout)
    try:
        client.bind((source, 0))
        client.connect((target, port))
        return CONNECTED
    except socket.timeout:
        return TIMED_OUT
    except ConnectionRefusedError:
        return REFUSED
    finally:
        client.close()


def options_request(source, target, port, sequence):
    """A well-formed OPTIONS request, so what scores against the sender is its User-Agent and nothing else."""
    lines = [
        f"OPTIONS sip:{target}:{port} SIP/2.0",
        f"Via: SIP/2.0/TCP {source}:5099;branch=z9hG4bK-scan-{sequence}",
        "Max-Forwards: 70",
        f"From: <sip:scan@{source}>;tag=scan{sequence}",
        f"To: <sip:{target}:{port}>",
        f"Call-ID: scan-{sequence}@{source}",
        f"CSeq: {sequence} OPTIONS",
        f"Contact: <sip:scan@{source}:5099;transport=tcp>",
        f"User-Agent: {SCANNER_USER_AGENT}",
        "Content-Length: 0",
        "",
        "",
    ]
    return "\r\n".join(lines).encode("ascii")


def scan(source, target, port, count):
    """`count` requests, each on a connection of its own so a reset on one does not end the rest."""
    sent = 0
    for sequence in range(1, count + 1):
        client = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        client.settimeout(3)
        try:
            client.bind((source, 0))
            client.connect((target, port))
            client.sendall(options_request(source, target, port, sequence))
            sent += 1
        except (OSError, socket.timeout):
            # Banned part way through: the connection is refused or reset, which is the point.
            pass
        finally:
            client.close()
    return sent


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__.split("\n", 1)[0])
    parser.add_argument("mode", choices=["connect", "scan"])
    parser.add_argument("--source", required=True)
    parser.add_argument("--target", required=True)
    parser.add_argument("--port", required=True, type=int)
    parser.add_argument("--timeout", type=float, default=3.0)
    parser.add_argument("--count", type=int, default=6)
    options = parser.parse_args(arguments)
    if options.mode == "connect":
        return connect(options.source, options.target, options.port, options.timeout)
    sent = scan(options.source, options.target, options.port, options.count)
    print(f"sent {sent} of {options.count} scanner requests from {options.source}")
    return 0 if sent > 0 else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
