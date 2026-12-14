#!/usr/bin/env python3
"""An agent's phone that counts how many INVITEs reach it at once. Standard library only.

It is the far end of a queue's offers in deploy/e2e/cluster.sh. It binds the UDP port an extension registered
from, rings (180) for each INVITE it is sent and refuses it with 486 after --ring-seconds, so the queue
tries again, and it watches for the thing a two-node queue must not do: ring one agent for two callers at the
same moment. An INVITE is *active* from the moment it arrives until this phone has sent its final answer to
it (or answered a CANCEL), so two active at once is two phones' worth of ringing on one desk.

After --duration seconds it prints one line, `SUMMARY <json>`:

  {"invites": <how many distinct INVITEs arrived>, "max_concurrent": <most active at once>}

and exits 0. The verdict is the harness's: a phone that never rang (`invites` 0) is a different failure from
one rung twice at once (`max_concurrent` above 1), and only the harness knows which it expects.

Usage:
  queue_agent_counter.py --host H --port P [--ring-seconds 3] [--duration 25]
"""

import argparse
import json
import socket
import sys
import threading
import time


def parse(message):
    """The start line and a lowercase-name -> list of values map of the headers."""
    head, _, _ = message.partition("\r\n\r\n")
    lines = head.split("\r\n")
    headers = {}
    for line in lines[1:]:
        name, separator, value = line.partition(":")
        if separator:
            headers.setdefault(name.strip().lower(), []).append(value.strip())
    return lines[0], headers


def reply(status_line, headers, to_tag, method_line_cseq=None):
    """A response that reflects the request's Via, From, To, Call-ID and CSeq (RFC 3261 §8.2.6)."""
    to_header = headers["to"][0]
    if ";tag=" not in to_header:
        to_header = f"{to_header};tag={to_tag}"
    cseq = method_line_cseq or headers["cseq"][0]
    lines = [status_line]
    lines += [f"Via: {via}" for via in headers["via"]]
    lines += [
        f"From: {headers['from'][0]}",
        f"To: {to_header}",
        f"Call-ID: {headers['call-id'][0]}",
        f"CSeq: {cseq}",
        "Content-Length: 0",
        "",
        "",
    ]
    return "\r\n".join(lines).encode()


def destination(headers):
    """Where a response goes: the top Via's sent-by, as it names itself."""
    via = headers["via"][0]
    sent_by = via.split("/")[-1].split(None, 1)[1].split(";")[0].strip()
    host, _, port = sent_by.partition(":")
    return host, int(port or 5060)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--host", required=True)
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--ring-seconds", type=float, default=3.0)
    parser.add_argument("--duration", type=float, default=25.0)
    arguments = parser.parse_args()

    server = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind((arguments.host, arguments.port))
    server.settimeout(0.2)
    lock = threading.Lock()
    # Keyed by the INVITE's Via branch, which names its transaction: a retransmission is the same entry.
    active = {}
    seen = set()
    state = {"max": 0}
    print("LISTENING", flush=True)

    def finish(branch, status_line):
        with lock:
            entry = active.pop(branch, None)
        if entry is None:
            return
        headers, address = entry
        server.sendto(reply(status_line, headers, "agent"), address)

    def refuse_later(branch):
        time.sleep(arguments.ring_seconds)
        finish(branch, "SIP/2.0 486 Busy Here")

    deadline = time.monotonic() + arguments.duration
    while time.monotonic() < deadline:
        try:
            data, _ = server.recvfrom(65535)
        except socket.timeout:
            continue
        try:
            start, headers = parse(data.decode("utf-8", "replace"))
            method = start.split(" ", 1)[0]
            branch = headers["via"][0].split("branch=")[1].split(";")[0]
            address = destination(headers)
        except (KeyError, IndexError, ValueError):
            continue
        if method == "INVITE":
            with lock:
                if branch in seen:
                    continue
                seen.add(branch)
                active[branch] = (headers, address)
                state["max"] = max(state["max"], len(active))
            server.sendto(reply("SIP/2.0 180 Ringing", headers, "agent"), address)
            threading.Thread(target=refuse_later, args=(branch,), daemon=True).start()
        elif method == "CANCEL":
            server.sendto(reply("SIP/2.0 200 OK", headers, "agent"), address)
            invite_cseq = headers["cseq"][0].replace("CANCEL", "INVITE")
            with lock:
                entry = active.pop(branch, None)
            if entry is not None:
                invite_headers, invite_address = entry
                server.sendto(
                    reply("SIP/2.0 487 Request Terminated", invite_headers, "agent", invite_cseq),
                    invite_address,
                )
        # An ACK for the 486 needs no answer.
    print("SUMMARY " + json.dumps({"invites": len(seen), "max_concurrent": state["max"]}), flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
