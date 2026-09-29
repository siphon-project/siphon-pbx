#!/usr/bin/env python3
"""Pick a /24 of 127.0.0.0/8 that a host-namespace end-to-end stack can have to itself.

On the host's own network namespace the stack binds the machine's real ports, so two of them collide
however they are scheduled: the two stacks are the collision, and serialising them is what the CI job used
to do with a global concurrency group that cancelled whoever was queued. 127.0.0.0/8 is entirely local, so
a run takes an address out of it instead and derives every bind from that. This says which address.

A /24 rather than a single address, because a run needs two: the one the stack answers on (`.1`) and one a
source no trunk of that run names, for the step that proves an unknown caller is dropped in silence
(`.2`). Giving a run the whole /24 means no run's stranger is another run's stack.

`127.0.0.0/24` is never offered: that is where a plain `docker compose up` and the deployment itself sit,
and a test run must not take the address they use.

The start is derived from the project name by the caller, so a run picks the same /24 every time it is
re-run and two different runs almost never start at the same one. Almost is not enough on a shared
runner, so the candidates are walked until one is actually free. Binding is the test, because nothing else
answers "could this stack start here": a port can be held by a process this has no business reading.

Prints the chosen /24's prefix, as `127.0.<octet>`. Exits non-zero, with a reason, if every candidate is
taken — which is a runner with 254 stacks on it, not a fault worth a retry.
"""

import argparse
import socket
import sys
from collections.abc import Callable, Iterator

# The ports a host-namespace stack binds on its own address, which is what makes a /24 taken or free.
# Every one of them is in `deploy/docker-compose.host.yml`, in the siphon.yaml init-telephony renders, or
# in `telephony.sh`'s own harness. A port missing from here is not a correctness fault — the stack would
# fail to bind and the run would fail loudly rather than silently share — but it is a wasted run.
TCP_PORTS = (
    5060,  # siphon-sip, SIP
    5062,  # siphon-sip, the proxy's re-encrypted hop
    5070,  # the SIPp signalling range this harness uses, 5070-5092
    5092,
    5432,  # postgres
    8080,  # siphon-pbx, the console and its internal routes
    8081,  # siphon-rtp, control
    8090,  # siphon-sip, the REGISTER script's own route
    8888,  # siphon-sip, metrics
    9090,  # prometheus
    9091,  # siphon-rtp, metrics
    9092,  # siphon-sip, control
    9093,  # siphon-sip, the admin API
    9101,  # the stub voice bot
    9109,  # siphon-pbx, metrics
)
# UDP is deliberately not probed, and the reason is worth knowing before adding it.
#
# A UDP bind without SO_REUSEADDR is refused by *any* wildcard holder on that port, so on a machine where
# something unrelated holds 0.0.0.0:5060/udp — a softphone, say — every /24 would read as taken and this
# would refuse to pick one at all. With SO_REUSEADDR it goes the other way: Linux lets two such sockets
# hold the identical address and port, so an exact collision with another run reads as free. Neither
# answers "is this /24 held by another run", which is the only question here.
#
# TCP does answer it, and every stack binds a dozen TCP ports on its own address, so a run that holds a
# /24 fails this probe. Whether the machine as a whole leaves room for the stack's UDP listeners is a
# separate matter, and siphon-sip's own bind is the authority on it: it says so, by name, at startup.

# Lowest and highest third octet offered. 0 is withheld (see the module docstring); 255 is not a /24 worth
# arguing about.
FIRST_OCTET = 1
LAST_OCTET = 254


def candidates(start: int) -> Iterator[int]:
    """Every third octet on offer, beginning at `start` and wrapping once.

    Each is yielded exactly once, so a caller that exhausts this has genuinely tried them all.
    """
    span = LAST_OCTET - FIRST_OCTET + 1
    start = FIRST_OCTET + (start - FIRST_OCTET) % span
    for step in range(span):
        yield FIRST_OCTET + (start - FIRST_OCTET + step) % span


def free(prefix: str) -> bool:
    """Whether another run already holds the /24 `prefix`.

    Binds rather than asks, and closes each socket again straight away. `SO_REUSEADDR` is deliberately not
    set: the question is whether this address is in use, and that option is how one answers "yes" as "no".
    """
    for port in TCP_PORTS:
        if not _bindable(f"{prefix}.1", port):
            return False
    # The stranger's own address, which the dropped-call step binds a SIPp on.
    return _bindable(f"{prefix}.2", TCP_PORTS[0])


def _bindable(address: str, port: int) -> bool:
    try:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
            probe.bind((address, port))
    except OSError:
        return False
    return True


def pick(start: int, is_free: Callable[[str], bool] = free) -> str:
    """The first free /24's prefix, starting at `start`.

    `is_free` is a parameter so the walk can be tested without binding anything.
    """
    for octet in candidates(start):
        prefix = f"127.0.{octet}"
        if is_free(prefix):
            return prefix
    raise SystemExit(
        f"every /24 from 127.0.{FIRST_OCTET}.0 to 127.0.{LAST_OCTET}.0 is already in use: "
        "no end-to-end stack can have an address to itself on this machine"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--start",
        type=int,
        required=True,
        help="the third octet to try first, so a run picks the same address every time",
    )
    arguments = parser.parse_args()
    print(pick(arguments.start))


if __name__ == "__main__":  # pragma: no cover
    sys.exit(main())
