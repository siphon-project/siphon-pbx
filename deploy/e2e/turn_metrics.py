#!/usr/bin/env python3
"""What siphon-rtp's TURN server says about itself on /metrics, watched over a call, standard library only.

The allocations series is a gauge of the allocations that are alive, so reading it after a call has ended
reads zero whether or not the call used a relay. The relayed bytes are a counter. So a run that wants to say
"this call went through the relay" watches while the call is up: the most allocations ever seen, and the
relayed bytes before and after. browser.sh starts this beside the call (`turn_metrics.py <url> <seconds>`)
and asserts on the one line it prints.

The series are siphon-rtp's own (crates/siphon-rtp-engine/src/metrics.rs, v0.30.0):

    siphon_rtp_turn_allocations{transport="udp"|"tcp"|"tls"}            gauge
    siphon_rtp_turn_relayed_bytes_total{direction="client_to_peer"|"peer_to_client"}   counter
    siphon_rtp_turn_refused_total{reason="unauthorized"|"stale_nonce"|"quota"|"peer_denied"}   counter

The 401 that opens every long-term-credential exchange counts as `unauthorized`, so that counter rises for a
good credential too and says nothing about a bad one by itself.
"""

import json
import re
import sys
import time
import urllib.request

ALLOCATIONS = "siphon_rtp_turn_allocations"
RELAYED = "siphon_rtp_turn_relayed_bytes_total"
REFUSED = "siphon_rtp_turn_refused_total"

SAMPLE = re.compile(r'^(?P<name>[a-z_]+)\{(?P<label>[a-z_]+)="(?P<value>[^"]*)"\}\s+(?P<number>[0-9]+(?:\.[0-9]+)?)\s*$')


def parse(text):
    """The three TURN series of an exposition, by label. A series that is absent reads as empty, so a build
    without TURN and a build that never saw an allocation are told apart by whether the keys are there."""
    series = {ALLOCATIONS: {}, RELAYED: {}, REFUSED: {}}
    for line in text.splitlines():
        found = SAMPLE.match(line)
        if found is None or found["name"] not in series:
            continue
        series[found["name"]][found["value"]] = int(float(found["number"]))
    return {
        "allocations": series[ALLOCATIONS],
        "relayed_bytes": series[RELAYED],
        "refused": series[REFUSED],
    }


def total(values):
    return sum(values.values())


def fetch(url, timeout=3):
    with urllib.request.urlopen(url, timeout=timeout) as response:
        return response.read().decode("utf-8", errors="replace")


def watch(read, seconds, interval=0.25, clock=time.monotonic, sleep=time.sleep):
    """Poll `read()` (the exposition text) for `seconds` and summarise it: the readings at the start and at
    the end, and the most allocations alive at once. A poll that fails is skipped, and counted."""
    first = None
    last = None
    peak = 0
    failures = 0
    deadline = clock() + seconds
    while True:
        try:
            reading = parse(read())
        except OSError:
            failures += 1
        else:
            if first is None:
                first = reading
            last = reading
            peak = max(peak, total(reading["allocations"]))
        if clock() >= deadline:
            break
        sleep(interval)
    return {
        "first": first,
        "last": last,
        "peak_allocations": peak,
        "relayed_bytes_before": None if first is None else total(first["relayed_bytes"]),
        "relayed_bytes_after": None if last is None else total(last["relayed_bytes"]),
        "poll_failures": failures,
    }


def main(argv):
    if len(argv) != 3:
        print("usage: turn_metrics.py <metrics url> <seconds>", file=sys.stderr)
        return 2
    summary = watch(lambda: fetch(argv[1]), float(argv[2]))
    print("TURN_METRICS %s" % json.dumps(summary), flush=True)
    return 0 if summary["first"] is not None else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
