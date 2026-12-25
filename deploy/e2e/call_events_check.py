#!/usr/bin/env python3
"""call_events_check.py: what a stream of `GET /calls/events` held, read back with nothing of the PBX's own.

curl writes the stream to a file; this reads that file as any SSE client would (blocks split by a blank line,
`id:`, `event:` and `data:` fields, comment lines ignored) and says whether it holds the events a call must
have produced, in order, under one `call_id`.

    call_events_check.py answered FILE SIP_CALL_ID AGENT   exits 0 and prints the call_id
    call_events_check.py abandoned FILE SIP_CALL_ID        exits 0 and prints the call_id
    call_events_check.py id FILE SIP_CALL_ID TYPE          prints the id of that event of that call
    call_events_check.py resumed FILE_BEFORE FILE_AFTER ID exits 0 when the second holds exactly what the
                                                           first held after ID, and nothing up to it
    call_events_check.py ended FILE COUNT                  exits 0 when FILE holds COUNT call.ended events

An exit status of 1 prints why on standard error.
"""

import base64
import json
import sys

ANSWERED = [
    "call.started",
    "queue.entered",
    "queue.offered",
    "call.ringing",
    "queue.answered",
    "call.answered",
    "call.ended",
]
ABANDONED = ["call.started", "queue.entered", "queue.left", "call.ended"]


class Mismatch(Exception):
    """The stream is not what the call must have produced."""


def parse(text: str) -> list[dict]:
    """The events of an SSE stream. A block cut short at the end (the connection was closed mid-event) is
    dropped, as a client would drop it; comment lines (`: keep-alive`) are not events."""
    frames = []
    for block in text.replace("\r\n", "\n").split("\n\n")[:-1]:
        fields: dict[str, str] = {}
        for line in block.split("\n"):
            if not line or line.startswith(":"):
                continue
            name, _, value = line.partition(":")
            fields[name] = value[1:] if value.startswith(" ") else value
        if "data" in fields:
            frames.append(
                {"id": fields.get("id"), "event": fields.get("event"), "data": json.loads(fields["data"])}
            )
    return frames


def sequence_number(cursor: str) -> int:
    """The number a cursor stands for: base64url of the decimal text of a sequence number."""
    padded = cursor + "=" * (-len(cursor) % 4)
    return int(base64.urlsafe_b64decode(padded).decode())


def of_call(frames: list[dict], sip_call_id: str) -> list[dict]:
    return [frame for frame in frames if frame["data"].get("sip_call_id") == sip_call_id]


def check_frames(frames: list[dict]) -> None:
    """Every frame says the same thing in its SSE fields as in its data, and ids only go up."""
    last = 0
    for frame in frames:
        data = frame["data"]
        if frame["event"] != data.get("type") or frame["id"] != data.get("id"):
            raise Mismatch(f"the SSE fields of an event disagree with its data: {frame}")
        number = sequence_number(frame["id"])
        if number <= last:
            raise Mismatch(f"ids did not increase: {number} after {last}")
        last = number


def one_call_id(events: list[dict]) -> str:
    ids = {frame["data"].get("call_id") for frame in events}
    if len(ids) != 1 or None in ids:
        raise Mismatch(f"the call's events do not share one call_id: {sorted(map(str, ids))}")
    return ids.pop()


def check_answered(frames: list[dict], sip_call_id: str, agent: str) -> str:
    check_frames(frames)
    events = of_call(frames, sip_call_id)
    types = [frame["event"] for frame in events]
    if types != ANSWERED:
        raise Mismatch(f"expected {ANSWERED}, got {types}")
    call_id = one_call_id(events)
    by_type = {frame["event"]: frame["data"] for frame in events}
    for kind in ("queue.offered", "queue.answered"):
        if by_type[kind].get("agent") != {"extension": agent}:
            raise Mismatch(f"{kind} names {by_type[kind].get('agent')}, not extension {agent}")
    for kind in ("call.ringing", "call.answered"):
        if by_type[kind].get("extension") != agent:
            raise Mismatch(f"{kind} names {by_type[kind].get('extension')}, not {agent}")
    queues = {json.dumps(frame["data"].get("queue"), sort_keys=True) for frame in events if "queue" in frame["data"]}
    if len(queues) != 1:
        raise Mismatch(f"the queue events do not name one queue: {queues}")
    return call_id


def check_abandoned(frames: list[dict], sip_call_id: str) -> str:
    check_frames(frames)
    events = of_call(frames, sip_call_id)
    types = [frame["event"] for frame in events]
    if types != ABANDONED:
        raise Mismatch(f"expected {ABANDONED}, got {types}")
    left = events[2]["data"]
    if left.get("reason") != "abandoned":
        raise Mismatch(f"queue.left says {left.get('reason')}, not abandoned")
    return one_call_id(events)


def event_id(frames: list[dict], sip_call_id: str, kind: str) -> str:
    for frame in of_call(frames, sip_call_id):
        if frame["event"] == kind:
            return frame["id"]
    raise Mismatch(f"no {kind} for {sip_call_id}")


def check_resumed(before: list[dict], after: list[dict], cursor: str) -> int:
    """`after` is a stream resumed at `cursor`: it starts with exactly what `before` held beyond it and holds
    nothing at or before it. Answers how many events were replayed."""
    check_frames(after)
    boundary = sequence_number(cursor)
    expected = [frame["id"] for frame in before if sequence_number(frame["id"]) > boundary]
    if not expected:
        raise Mismatch("nothing followed the cursor in the first stream, so there is nothing to replay")
    got = [frame["id"] for frame in after]
    early = [id_ for id_ in got if sequence_number(id_) <= boundary]
    if early:
        raise Mismatch(f"the resumed stream sent events at or before the cursor: {early}")
    if got[: len(expected)] != expected:
        raise Mismatch(f"the resumed stream began {got}, not {expected}")
    return len(expected)


def read(path: str) -> list[dict]:
    with open(path, encoding="utf-8") as handle:
        return parse(handle.read())


def main(arguments: list[str]) -> int:
    try:
        match arguments:
            case ["answered", path, sip_call_id, agent]:
                print(check_answered(read(path), sip_call_id, agent))
            case ["abandoned", path, sip_call_id]:
                print(check_abandoned(read(path), sip_call_id))
            case ["id", path, sip_call_id, kind]:
                print(event_id(read(path), sip_call_id, kind))
            case ["resumed", first, second, cursor]:
                print(check_resumed(read(first), read(second), cursor))
            case ["ended", path, count]:
                seen = sum(1 for frame in read(path) if frame["event"] == "call.ended")
                if seen != int(count):
                    raise Mismatch(f"{seen} call.ended events, waiting for {count}")
            case _:
                print(__doc__, file=sys.stderr)
                return 2
    except (Mismatch, OSError, ValueError, KeyError) as error:
        print(f"call_events_check: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
