#!/usr/bin/env python3
"""The media-engine leak gate's arithmetic, standard library only. telephony.sh does the calling.

Two questions, asked of siphon-rtp (the engine siphon-sip drives for siphon-pbx) after a burst of calls:

  (a) Did every live registry go back to where it was? Every engine gauge that counts something alive
      (sessions, conference rooms and seats, WebSocket tees and bridges, SRTCP ledger entries), siphon-sip's
      open dialogs and siphon-pbx's own calls in progress. A call that never finished, or an entry that was
      never removed, leaves one of them above its baseline. Exact, and it needs no statistics.

  (b) Did the engine keep memory? siphon-rtp exports jemalloc's `stats.allocated` as
      `siphon_rtp_jemalloc_allocated_bytes`: the live bytes the process holds, not its resident set, so the
      page cache, free lists and fragmentation of the allocator do not move it. The gate takes it at zero
      live calls after a warm-up burst, and again after each of two measured bursts of the same size. A burst
      that leaked grows it by (bytes per call x calls); a burst that did not grows it by noise.

PEAK CONCURRENCY. On engines before 1.0.0 the live-call table keeps each call inline in a hash-table slot of
about 3.6 KB and a shard never shrinks, so memory retained after every call has drained scales with the PEAK number
of calls alive at once, not with the number of calls made: each new peak in a shard keeps another step of capacity
for good, and calls at or below an earlier peak add nothing. That is a ratchet, not a per-call leak, and it would
fail a gate whose warm-up never reached the measured bursts' concurrency. So the warm-up runs at the same concurrency
as the measured bursts (and longer, so every shard has met it), and a flat result is the expected pass.

WHAT THIS CAN AND CANNOT SEE. The engine's own 4 h soak (some 47 000 calls) found about 13 to 22 bytes
retained per call in the offer, answer, delete path. This gate runs a few hundred calls, so that leak is far
below it, and nothing here claims to catch it. A leak must show in BOTH measured bursts (the smaller of the
two growths per call is what is compared with the budget), so one burst's drift cannot fail the gate alone
and a one-off allocation cannot hide a real leak; a leak under the budget is invisible by construction. The
detection floor is therefore the budget, BUDGET_BYTES_PER_CALL below, on a burst of CALLS_PER_BURST: a leak of
a few hundred bytes a call (the size of a forgotten session record, a buffer or a map entry per call) is caught,
tens of bytes are not. The first CI run measured the idle jitter of one stage at up to ~79 KB and the two bursts'
growth differing by ~300 KB (about 740 B a call at 400 calls) on a stack that leaks nothing it can see, which is why the
budget is 1 KiB a call and not lower. (Offers are not counted: the answer_local path leaves siphon_rtp_offers_total at 0,
so the burst is proven to have reached the engine by its deletes.) The noise actually measured on each run (the idle jitter of the three samples taken
within one stage, and the two bursts' growth per call) is printed on the LEAK_GATE line, so the budget can be
tightened from evidence and not from a guess.

Subcommands, each reading the JSON readings telephony.sh writes (one object per line):

    leak_gate.py same    <earlier reading> <later reading>      exit 0 when the live registries agree and no call is in progress
    leak_gate.py stuck   <baseline reading> <later reading>     exit 1, naming each registry above its baseline
    leak_gate.py judge   <calls> <budget> <warm-up> <burst 1> <burst 2>   exit 1 on a leak or on a burst that never reached the engine
"""

import json
import statistics
import sys

# The engine's gauges of what is alive, from crates/siphon-rtp-engine/src/metrics.rs at v0.30.3. The labelled
# TURN allocations gauge is not here: siphon-pbx's reader drops a labelled series, and the TURN server is not
# on the path of these calls.
ENGINE_GAUGES = (
    "siphon_rtp_sessions",
    "siphon_rtp_transcode_sessions",
    "siphon_rtp_conference_rooms",
    "siphon_rtp_conference_participants",
    "siphon_rtp_ws_tees",
    "siphon_rtp_ws_bridges",
    "siphon_rtp_srtcp_ledger_entries",
)
ALLOCATED = "siphon_rtp_jemalloc_allocated_bytes"
DELETES = "siphon_rtp_deletes_total"

CALLS_PER_BURST = 400
BUDGET_BYTES_PER_CALL = 1024


class GateError(Exception):
    """A reading that cannot be judged: the gate says so instead of passing on a missing number."""


def occupancy(reading):
    """What is alive, by name. An engine gauge the engine did not emit is left out (an absent series is not
    a zero), but the session gauge must be there or there is nothing to gate on."""
    engine = reading.get("engine")
    if not isinstance(engine, dict) or "siphon_rtp_sessions" not in engine:
        raise GateError("the engine's session gauge is not in the reading: %r" % (engine,))
    alive = {name: engine[name] for name in ENGINE_GAUGES if name in engine}
    if reading.get("sip_dialogs") is None:
        raise GateError("siphon-sip's open dialog count is not in the reading")
    alive["siphon-sip open dialogs"] = reading["sip_dialogs"]
    alive["siphon-pbx calls in progress"] = reading["calls_in_progress"]
    return alive


def stuck(baseline, reading):
    """(name, baseline, now) for every registry above where it was. A registry below its baseline is not
    stuck: something an earlier step left alive ended in the meantime."""
    before = occupancy(baseline)
    return [(name, before.get(name, 0), now) for name, now in occupancy(reading).items() if now > before.get(name, 0)]


def same(earlier, later):
    """Whether the registries agree between two readings and nothing is in progress: the stack is at rest."""
    return occupancy(earlier) == occupancy(later) and later["calls_in_progress"] == 0


def allocated(reading):
    value = reading["engine"].get(ALLOCATED)
    if value is None:
        raise GateError("the engine did not emit %s" % ALLOCATED)
    if value == 0:
        # siphon-rtp renders 0 when the allocator's statistics are unavailable: not a flat series.
        raise GateError("%s is 0: the engine could not read its allocator" % ALLOCATED)
    return value


def counter(reading, name):
    value = reading["engine"].get(name)
    if value is None:
        raise GateError("the engine did not emit %s" % name)
    return value


def judge(stages, calls, budget):
    """stages: three lists of readings (after warm-up, after burst 1, after burst 2), each taken at rest.
    Returns the verdict as a dict; `leak` is True when both bursts grew by more than the budget per call, and
    `unreached` lists any burst whose deletes the engine did not count, in which case the growth
    proves nothing."""
    if len(stages) != 3 or any(not stage for stage in stages):
        raise GateError("the judgement needs three stages of at least one reading each")
    settled = [statistics.median(allocated(reading) for reading in stage) for stage in stages]
    jitter = [max(allocated(r) for r in stage) - min(allocated(r) for r in stage) for stage in stages]
    growth = [settled[1] - settled[0], settled[2] - settled[1]]
    per_call = [value / calls for value in growth]
    unreached = []
    for index in (0, 1):
        before, after = stages[index][-1], stages[index + 1][0]
        for name in (DELETES,):
            delta = counter(after, name) - counter(before, name)
            if delta < calls:
                unreached.append({"burst": index + 1, "series": name, "delta": delta, "calls": calls})
    return {
        "calls_per_burst": calls,
        "budget_bytes_per_call": budget,
        "allocated_bytes": settled,
        "idle_jitter_bytes": jitter,
        "growth_bytes": growth,
        "bytes_per_call": [round(value, 2) for value in per_call],
        "noise_bytes_per_call": round(abs(per_call[0] - per_call[1]), 2),
        "unreached": unreached,
        "leak": min(per_call) > budget,
    }


def read_stage(path):
    with open(path, encoding="utf-8") as handle:
        return [json.loads(line) for line in handle if line.strip()]


def main(argv):
    try:
        command = argv[1]
        if command in ("same", "stuck") and len(argv) == 4:
            earlier, later = read_stage(argv[2])[-1], read_stage(argv[3])[-1]
            if command == "same":
                return 0 if same(earlier, later) else 1
            found = stuck(earlier, later)
            for name, base, now in found:
                print("%s: %s, was %s before the burst" % (name, now, base))
            return 1 if found else 0
        if command == "judge" and len(argv) == 7:
            verdict = judge([read_stage(path) for path in argv[4:7]], int(argv[2]), float(argv[3]))
            print("LEAK_GATE %s" % json.dumps(verdict, sort_keys=True), flush=True)
            return 1 if verdict["leak"] or verdict["unreached"] else 0
    except (GateError, OSError, ValueError, KeyError, IndexError) as error:
        print("leak gate: %s: %s" % (type(error).__name__, error), file=sys.stderr)
        return 2
    print(__doc__.split("Subcommands")[1], file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
