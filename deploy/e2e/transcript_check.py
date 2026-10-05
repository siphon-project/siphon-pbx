#!/usr/bin/env python3
"""Is a stored transcript a transcript of a two-party conversation?

One definition, read by both live transcription steps in `telephony.sh`, because the claim is the same for
both kinds of transcriber and the two had drifted into two copies of one jq predicate.

**Why this exists rather than a jq one-liner, and the failure it was written after.** The predicate was
`[.segments[].speaker] | sort == ["callee", "caller"]`, which says "exactly one segment per party" — and the
runtime that recognises a call itself produces **one segment per party per stretch of audio that carried
any**. A call is a mono stretch (the caller alone, during the greeting) and then a stereo one, and whether
the mono stretch catches a frame before the bridge takes the tee down is a timing accident, measured as such
a few lines above the step. So a legitimate run produced a third segment — the caller's, at offset 0 — and
the assertion failed reporting *"a caller and no callee"* about a transcript that held the callee perfectly
well. The message named a cause that was not the cause, which is the expensive kind of failure, so the
account of what was actually found is now printed by the thing doing the finding.

**What is checked is what the feature promises**, and the count of segments is not among it:

* both parties are in it, as a **set** — a transcript with the caller and no callee is exactly what a copy
  of the audio that was never re-issued after the bridge produces;
* nobody else is in it, so a third speaker cannot slip in unnoticed as the count no longer pins the shape;
* every segment carries text, and none is a duplicate of another — two byte-identical segments is a stretch
  recognised twice, or a post that appended where it should have replaced, and the old exact-count
  assertion was the only thing that would have caught it;
* it is in time order, which is the PBX's own sort of what it was posted.

and two things that differ legitimately between the producers, so they are asked for rather than assumed:
`--summary` (the flow's own setting) and `--one-segment-per-speaker` (true of a transcriber that aggregates
per party, which the harness's stub does, and false of one that recognises per stretch).

    python3 transcript_check.py <file> [--summary] [--one-segment-per-speaker]
                                       [--callee-after-the-start]

Exit 0 and one line of account, or exit 1 with every fault found and the transcript itself.
"""

from __future__ import annotations

import argparse
import json
import sys
from typing import Any

SPEAKERS = ("caller", "callee")
"""The two parties a call has. The same pair `siphon_pbx_core::ai::transcript::Speaker` reads and the
runtime's channel order names: a speaker outside this is not a speaker."""


def _segments(transcript: Any) -> tuple[list[dict[str, Any]], list[str]]:
    """The transcript's segments, or the reasons it has none that can be read."""
    if not isinstance(transcript, dict):
        return [], ["the transcript is not an object"]
    given = transcript.get("segments")
    if not isinstance(given, list):
        return [], ["the transcript carries no list of segments"]
    if not given:
        return [], ["the transcript holds no segments at all"]
    malformed = [index for index, segment in enumerate(given) if not isinstance(segment, dict)]
    if malformed:
        return [], [f"segment(s) {malformed} are not objects"]
    return given, []


def _key(segment: dict[str, Any]) -> tuple[Any, Any, Any, Any]:
    return (
        segment.get("speaker"),
        segment.get("start_ms"),
        segment.get("end_ms"),
        segment.get("text"),
    )


def faults(
    transcript: Any,
    *,
    summary: bool,
    one_segment_per_speaker: bool = False,
    callee_after_the_start: bool = False,
) -> list[str]:
    """Every way this transcript is not a transcript of a two-party conversation.

    All of them, not the first: a caller reading a failure wants the whole account, and stopping at the
    first fault is how "a caller and no callee" came to be printed about a transcript that had both.
    """
    segments, unreadable = _segments(transcript)
    if unreadable:
        return unreadable
    found: list[str] = []

    speakers = [segment.get("speaker") for segment in segments]
    strangers = sorted({str(speaker) for speaker in speakers if speaker not in SPEAKERS})
    if strangers:
        found.append(f"the transcript names speaker(s) that are not a party to the call: {strangers}")
    for speaker in SPEAKERS:
        if speaker not in speakers:
            found.append(
                f"the {speaker} is not in the transcript at all: a transcript with one party in it is "
                f"what a copy of the audio that was never re-issued after the bridge produces"
            )

    empty = [index for index, segment in enumerate(segments) if not str(segment.get("text") or "").strip()]
    if empty:
        found.append(f"segment(s) {empty} carry no text")

    seen: dict[tuple[Any, Any, Any, Any], int] = {}
    for index, segment in enumerate(segments):
        key = _key(segment)
        if key in seen:
            found.append(
                f"segment {index} is identical to segment {seen[key]}: a stretch recognised twice, or a "
                f"post that added to the call's transcript where it should have replaced it"
            )
        else:
            seen[key] = index

    starts = [segment.get("start_ms") for segment in segments]
    if any(not isinstance(start, int) for start in starts):
        found.append("a segment has no start_ms")
    else:
        if starts != sorted(starts):
            found.append(f"the segments are not in time order: start_ms {starts}")
        for index, segment in enumerate(segments):
            end = segment.get("end_ms")
            if isinstance(end, int) and end < segment["start_ms"]:
                found.append(f"segment {index} ends before it starts")
        if callee_after_the_start:
            # The callee was not on the call during the greeting, so its first words cannot be at the
            # start of the transcription. This is what the per-stretch offset exists for, and without it
            # the callee's first words read as having been said during the greeting.
            callee = [
                segment["start_ms"] for segment in segments if segment.get("speaker") == "callee"
            ]
            if callee and min(callee) <= 0:
                found.append(
                    "the callee's first words are at the start of the call, which is the greeting it was "
                    "not on yet: the per-stretch offset was lost"
                )

    if one_segment_per_speaker:
        # Asked for rather than assumed, and true of exactly one producer: a transcriber that measures or
        # recognises per party across the whole call emits one segment each. A transcriber that recognises
        # per stretch emits one per party per stretch that carried audio, which is 2 or 3 for this call and
        # is a race rather than a shape.
        for speaker in SPEAKERS:
            count = speakers.count(speaker)
            if count > 1:
                found.append(
                    f"this transcriber aggregates per party and yet the {speaker} has {count} segments"
                )

    stored = transcript.get("summary")
    if summary and not str(stored or "").strip():
        found.append("the flow's step asked for a summary and none was stored")
    if not summary and stored is not None:
        found.append(f"a summary nobody asked for was stored: {stored!r}")

    return found


def describe(transcript: Any) -> str:
    """The transcript's shape in one line, so a passing step says what it saw."""
    segments, unreadable = _segments(transcript)
    if unreadable:
        return "; ".join(unreadable)
    counts = ", ".join(
        f"{speaker} x{[segment.get('speaker') for segment in segments].count(speaker)}"
        for speaker in SPEAKERS
        if any(segment.get("speaker") == speaker for segment in segments)
    )
    starts = [segment.get("start_ms") for segment in segments if isinstance(segment.get("start_ms"), int)]
    ends = [segment.get("end_ms") for segment in segments if isinstance(segment.get("end_ms"), int)]
    span = f"{min(starts)}..{max(ends)} ms" if starts and ends else "no clock"
    has_summary = "summary present" if str(transcript.get("summary") or "").strip() else "no summary"
    return f"{len(segments)} segment(s) ({counts}); {span}; {has_summary}"


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("transcript", help="the stored transcript, as the API answered it")
    parser.add_argument(
        "--summary",
        action="store_true",
        help="the flow's step asked for a summary, so one must be stored",
    )
    parser.add_argument(
        "--one-segment-per-speaker",
        action="store_true",
        help="this transcriber aggregates per party rather than recognising per stretch",
    )
    parser.add_argument(
        "--callee-after-the-start",
        action="store_true",
        help="the call was answered and anchored before the two parties were joined",
    )
    arguments = parser.parse_args(argv)
    with open(arguments.transcript, encoding="utf-8") as handle:
        raw = handle.read()
    try:
        transcript = json.loads(raw)
    except ValueError as broken:
        print(f"the stored transcript is not JSON: {broken}", file=sys.stderr)
        print(raw[:2000], file=sys.stderr)
        return 1
    found = faults(
        transcript,
        summary=arguments.summary,
        one_segment_per_speaker=arguments.one_segment_per_speaker,
        callee_after_the_start=arguments.callee_after_the_start,
    )
    if found:
        print(f"the stored transcript is {describe(transcript)}, and:", file=sys.stderr)
        for fault in found:
            print(f"  - {fault}", file=sys.stderr)
        print(json.dumps(transcript, indent=2)[:4000], file=sys.stderr)
        return 1
    print(f"   (transcript: {describe(transcript)})")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
