#!/usr/bin/env python3
"""One headless-browser phone call for deploy/e2e/browser.sh, standard library only.

The browser is Debian's Chromium, driven by nothing but its command line: no Playwright, no Puppeteer, no
WebDriver and so no driver binary or npm package to trust. What it runs is `web/browser-phone.html`, built
from the console's pinned JsSIP (`web/src/browser-phone/`). This script is the other end of that page:

  * it serves the page, tells it what to do (`/config.json`: register, call a number, or wait to be called)
    and collects what it reports (`POST /report`): its registration, the SDP it negotiated, and the audio
    statistics the browser itself keeps (packets and energy in each direction, the codec, the DTLS and ICE
    state);
  * it captures UDP inside the stack's network namespace with tshark while the call runs, and reads the
    capture back with tshark as an **independent decoder**: the DTLS handshake, the STUN connectivity checks
    of the browser's leg and the RTP of every leg, none of which come from the code under test;
  * it prints one JSON document and exits. It decides nothing. browser.sh asserts on the document, the way
    every other e2e script here asserts on the API with jq, so the thresholds are in one place.

Run inside the stack's network namespace (`docker run --network container:...`): the media engine
advertises a loopback address, so the browser has to share it. `--allow-loopback-in-peer-connection` lets
Chromium form a peer connection to it, and `--use-fake-device-for-media-stream` gives it a microphone that
plays `--tone` instead of a device.

The server's certificate is Caddy's own authority's. It is trusted by public key, not by switching
verification off: `--ignore-certificate-errors-spki-list` names the authority's key hash, so a certificate
that does not chain to it is refused as it would be in any browser.
"""

import argparse
import json
import math
import os
import re
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import threading
import time
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# The heuristic dissectors tshark needs for what a browser's leg is made of. STUN and DTLS are on by default
# and RTP is not, so all three are named: a build that dropped one fails the run loudly rather than reading
# every capture as empty.
# What Wireshark may claim a UDP conversation with while it reads STUN and DTLS. rtp_udp is not among them: a
# heuristic dissector that accepts a packet can bind the whole address pair to itself, so an RTP guess on one packet
# of a leg that carries STUN, DTLS and SRTP on one pair of ports (every ICE leg does) can hide the rest of the leg
# from the STUN and DTLS dissectors, and the reverse. RTP is read in passes of its own, one per flow.
HEURISTICS = ("stun_udp", "dtls_udp")
# RTP is read by being told which ports carry it, not by guessing per packet, one flow at a time; only a packet whose
# version field says 2 counts (STUN and DTLS start with bits that say 0, TURN ChannelData 1). A flow of fewer
# datagrams than this is a handshake or a probe and not media.
RTP_FLOW_MINIMUM = 2
RTP_PASS_DISABLED = ("sdp", "sip", "dtls", "stun", "rtcp")

PAGE = "browser-phone.html"


def tone_wav(path, seconds=2, hertz=440, rate=48000):
    """A steady tone as 16-bit mono PCM: what the fake microphone plays, over and over. A steady one, not
    Chromium's own beep, so the far end hears the same energy in every second of the call and an empty one
    cannot be mistaken for a pause between beeps."""
    frames = bytearray()
    for index in range(seconds * rate):
        sample = int(12000 * math.sin(2 * math.pi * hertz * index / rate))
        frames += struct.pack("<h", sample)
    with wave.open(str(path), "wb") as handle:
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(rate)
        handle.writeframes(bytes(frames))


class Collector:
    """Serves the page and its configuration and records what the page reports."""

    def __init__(self, configuration, directory):
        self.configuration = configuration
        self.directory = Path(directory)
        self.events = []
        self.condition = threading.Condition()
        collector = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def _send(self, status, body, content_type):
                self.send_response(status)
                self.send_header("Content-Type", content_type)
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                path = self.path.split("?", 1)[0]
                if path == "/config.json":
                    self._send(200, json.dumps(collector.configuration).encode(), "application/json")
                    return
                if path == "/":
                    path = "/" + PAGE
                target = (collector.directory / path.lstrip("/")).resolve()
                if collector.directory.resolve() not in target.parents or not target.is_file():
                    self._send(404, b"not found", "text/plain")
                    return
                kind = {
                    ".html": "text/html; charset=utf-8",
                    ".js": "text/javascript; charset=utf-8",
                    ".css": "text/css",
                    ".svg": "image/svg+xml",
                }.get(target.suffix, "application/octet-stream")
                self._send(200, target.read_bytes(), kind)

            def do_POST(self):
                if self.path != "/report":
                    self._send(404, b"not found", "text/plain")
                    return
                length = int(self.headers.get("Content-Length", "0"))
                try:
                    event = json.loads(self.rfile.read(length))
                except ValueError:
                    self._send(400, b"not json", "text/plain")
                    return
                collector.record(event)
                self._send(204, b"", "text/plain")

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)

    def start(self):
        self.thread.start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()

    def record(self, event):
        with self.condition:
            self.events.append(event)
            self.condition.notify_all()
        print("EVENT %s" % json.dumps({k: v for k, v in event.items() if k not in ("final", "snapshot")}), flush=True)

    def wait_for(self, name, timeout):
        """The first event named `name`, or None when it did not come in time."""
        deadline = time.monotonic() + timeout
        with self.condition:
            while True:
                for event in self.events:
                    if event.get("event") == name:
                        return event
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    return None
                self.condition.wait(remaining)


def forward_tcp(listen, target):
    """Listen on `listen` ("host:port") and relay each connection, bytes untouched, to `target`. Returns the
    listening socket; a daemon thread accepts, and a pair of them copies each way.

    A TURN allocation made over TCP or TLS leaves from the address of the network interface Chromium gathered on,
    and in this container that includes loopback, which cannot reach the proxy's bridge address: the connection
    from 127.0.0.1 fails with ICE error 701. So the relay-only browsers are given the proxy at a loopback address, and
    this carries it there. TLS passes through it, so the certificate the browser checks is the proxy's own."""
    import socket
    import threading

    def address(text):
        host, _, port = text.rpartition(":")
        return host, int(port)

    server = socket.socket()
    server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    server.bind(address(listen))
    server.listen(16)

    def pump(source, sink):
        try:
            while True:
                data = source.recv(65536)
                if not data:
                    break
                sink.sendall(data)
        except OSError:
            pass
        finally:
            for end in (source, sink):
                try:
                    end.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def accept():
        while True:
            try:
                client, _ = server.accept()
            except OSError:
                return
            try:
                upstream = socket.create_connection(address(target), timeout=10)
            except OSError:
                client.close()
                continue
            threading.Thread(target=pump, args=(client, upstream), daemon=True).start()
            threading.Thread(target=pump, args=(upstream, client), daemon=True).start()

    threading.Thread(target=accept, daemon=True).start()
    return server


def chromium_command(binary, url, profile, tone, mappings, spki, extra=()):
    """The command line of a headless Chromium that can hold a WebRTC call in a container, against a server
    whose certificate chains to the authority `spki` names."""
    command = [
        binary,
        "--headless=new",
        "--no-sandbox",  # a throwaway container as root; the sandbox needs user namespaces it may not have
        "--disable-gpu",
        "--disable-dev-shm-usage",
        "--no-first-run",
        "--no-default-browser-check",
        "--user-data-dir=%s" % profile,
        "--use-fake-device-for-media-stream",
        "--use-fake-ui-for-media-stream",
        "--use-file-for-fake-audio-capture=%s" % tone,
        "--autoplay-policy=no-user-gesture-required",
        # The media engine advertises a loopback address, and a peer connection to one is refused unless asked.
        "--allow-loopback-in-peer-connection",
        # Name no local address in the SDP with an mDNS name nobody here resolves.
        "--disable-features=WebRtcHideLocalIpsWithMdns",
        "--enable-logging=stderr",
        "--v=0",
    ]
    if mappings:
        # Each name twice, the second with the trailing dot: Chromium's own socket manager (the one that connects to
        # a TURN server, over TLS or not) resolves the fully qualified form, "office.test.", which a rule for
        # "office.test" does not match, and the allocation then never starts (ERR_NAME_NOT_RESOLVED, -105).
        rules = ["MAP %s %s" % pair for pair in mappings] + ["MAP %s. %s" % pair for pair in mappings]
        command.append("--host-resolver-rules=" + ",".join(rules))
    if spki:
        command.append("--ignore-certificate-errors-spki-list=%s" % spki)
    command += list(extra)
    command.append(url)
    return command


class Capture:
    """tshark writing every UDP datagram and every TCP segment the namespace sees, to a file, until stopped.

    Everything and not a port list: the browser's leg is judged by what Wireshark reads in it, and a filter that
    names ports can only ever say "nothing" when the leg went somewhere it did not expect (another transport, an
    ICE-TCP candidate, a port outside the list), which looks exactly like a leg that never existed. `start` returns
    once tshark has said it is capturing, not when its file appears: the file is created before the socket is open."""

    def __init__(self, path):
        self.path = path
        self.process = None
        self.ready = threading.Event()
        self.messages = []

    def _read_messages(self):
        # Reads tshark's stderr to the end: "Capturing on" says the socket is open, and an unread pipe would
        # stop tshark when it filled.
        for raw in self.process.stderr:
            line = raw.decode(errors="replace").strip()
            self.messages.append(line)
            if "Capturing on" in line:
                self.ready.set()

    def start(self):
        self.process = subprocess.Popen(
            ["tshark", "-i", "any", "-f", "udp or tcp", "-w", self.path, "-q"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        threading.Thread(target=self._read_messages, daemon=True).start()
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            if self.ready.wait(0.2):
                return
            if self.process.poll() is not None:
                raise RuntimeError("tshark stopped: %s" % " ".join(self.messages))
        raise RuntimeError("tshark did not start capturing: %s" % " ".join(self.messages))

    def stop(self):
        if self.process is None:
            return
        time.sleep(1)
        self.process.send_signal(signal.SIGINT)
        try:
            self.process.wait(timeout=15)
        except subprocess.TimeoutExpired:
            self.process.kill()


def tshark_rows(pcap, display_filter, fields, decode_as=None, options=()):
    """One list of strings per packet that matches, in the order of `fields`. A field the packet lacks is an
    empty string. `decode_as` lists port rules (`udp.port==...,rtp`) in place of the heuristics; `options`
    lists preferences (`protocol.name:value`) set for this read."""
    command = ["tshark", "-r", str(pcap)]
    for option in options:
        command += ["-o", option]
    if decode_as:
        # No SDP either: a SIP message in the capture would set up RTP conversations of its own, which take
        # precedence over a port rule, and what an RTP leg is must not depend on what the signalling said.
        for rule in decode_as:
            command += ["-d", rule]
        # Nothing else may read the capture while RTP is: SDP, DTLS-SRTP's key negotiation and an RTP packet seen
        # by a heuristic each make Wireshark expect RTP, or its RTCP on the next port up, between the same
        # addresses, and a conversation made that way takes precedence over a port rule. The engine gives the
        # desk phone's leg the port beside the browser leg's (one is the other's RTCP port to Wireshark), so a
        # leg was read as RTCP and dropped from the count, in whichever order the two legs were opened.
        for protocol in RTP_PASS_DISABLED:
            command += ["--disable-protocol", protocol]
    else:
        for heuristic in HEURISTICS:
            command += ["--enable-heuristic", heuristic]
        # The engine's media port is random and Wireshark registers protocols of its own on some ports (UDP
        # 47000 is hcrt). A port registration is tried before the heuristics by default, so a handshake on such
        # a port read as that protocol and the call as one with no DTLS at all.
        command += ["-o", "udp.try_heuristic_first:TRUE"]
    command += ["-Y", display_filter, "-T", "fields", "-E", "separator=|", "-E", "occurrence=a", "-E", "aggregator=,"]
    for field in fields:
        command += ["-e", field]
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise RuntimeError("tshark failed on %s: %s" % (pcap, result.stderr.strip()))
    return [line.split("|") for line in result.stdout.splitlines() if line.strip()]


DTLS_CLIENT_HELLO = "1"
DTLS_SERVER_HELLO = "2"
# RFC 5764 section 4.1.1: the extension that makes a DTLS handshake the keying of SRTP.
DTLS_USE_SRTP = "14"
STUN_BINDING_REQUEST = 0x0001
STUN_BINDING_SUCCESS = 0x0101
# RFC 8656 section 5: the Allocate method (3) as a request, a success response and an error response.
TURN_ALLOCATE_REQUEST = 0x0003
TURN_ALLOCATE_SUCCESS = 0x0103
TURN_ALLOCATE_ERROR = 0x0113
# RFC 8656 section 9: CreatePermission, the request that asks the relay to forward to a peer, as an error response.
TURN_PERMISSION_ERROR = 0x0118


def wire_facts(pcap):
    """What Wireshark's dissectors read out of a capture, as numbers a script can assert on.

    `dtls`: how many ClientHellos and ServerHellos, how many hellos carried the `use_srtp` extension, and
    how many ChangeCipherSpec records (one per side, once the handshake completes). `stun`: Binding requests and successes, and the usernames the requests named (the
    ICE `<remote ufrag>:<local ufrag>` pair). `rtp`: one entry per flow and payload type with its packet
    count, which is how the browser's leg (SRTP, whose header Wireshark still reads) and the other legs
    (plain RTP or SDES-SRTP) are told apart by their payload type and their ports.
    """
    dtls = {"client_hello": 0, "server_hello": 0, "change_cipher_spec": 0, "use_srtp": 0}
    for types, extensions in tshark_rows(
        pcap, "dtls.handshake.type", ["dtls.handshake.type", "dtls.handshake.extension.type"]
    ):
        kinds = [kind for kind in types.split(",") if kind]
        dtls["client_hello"] += kinds.count(DTLS_CLIENT_HELLO)
        dtls["server_hello"] += kinds.count(DTLS_SERVER_HELLO)
        if DTLS_USE_SRTP in extensions.split(","):
            dtls["use_srtp"] += 1
    # The Finished messages are encrypted (epoch 1), so Wireshark cannot name them; each side's
    # ChangeCipherSpec, sent in the clear just before, is what says the handshake got that far.
    dtls["change_cipher_spec"] = len(tshark_rows(pcap, "dtls.record.content_type == 20", ["dtls.record.content_type"]))
    stun = {"requests": 0, "successes": 0, "usernames": set()}
    for kind, username in tshark_rows(pcap, "stun", ["stun.type", "stun.att.username"]):
        try:
            value = int(kind.split(",")[0], 16)
        except ValueError:
            continue
        if value == STUN_BINDING_REQUEST:
            stun["requests"] += 1
            if username:
                stun["usernames"].add(username)
        elif value == STUN_BINDING_SUCCESS:
            stun["successes"] += 1
    stun["usernames"] = sorted(stun["usernames"])
    # A TURN server answers the first Allocate of every exchange 401 (RFC 8656 section 7.3, the long-term
    # credential's challenge), so an error is not a refusal until the retry is: `errors` counts them by code.
    # `permission_errors` are the refusals of a peer the relay will not forward to (403, RFC 8656 section 9.2), by code.
    turn = {"allocate_requests": 0, "allocate_successes": 0, "allocate_errors": {}, "permission_errors": {}}
    # Wireshark splits an ERROR-CODE into its class (the hundreds) and its number (RFC 8489 section 14.8).
    for kind, error_class, error_number in tshark_rows(
        pcap, "stun", ["stun.type", "stun.att.error.class", "stun.att.error"]
    ):
        try:
            value = int(kind.split(",")[0], 16)
        except ValueError:
            continue
        if value == TURN_ALLOCATE_REQUEST:
            turn["allocate_requests"] += 1
        elif value == TURN_ALLOCATE_SUCCESS:
            turn["allocate_successes"] += 1
        elif value in (TURN_ALLOCATE_ERROR, TURN_PERMISSION_ERROR):
            try:
                key = str(int(error_class.split(",")[0]) * 100 + int(error_number.split(",")[0]))
            except ValueError:
                key = "unknown"
            errors = turn["allocate_errors" if value == TURN_ALLOCATE_ERROR else "permission_errors"]
            errors[key] = errors.get(key, 0) + 1
    # Each UDP flow is read in a tshark of its own, with its two ports named as RTP: Wireshark keeps state between
    # packets (conversations, and the RTCP port it expects beside an RTP one), and in a capture of a whole stack that
    # state took the desk phone's leg, whose engine port sits right beside the browser leg's, out of the RTP count.
    flows = {}
    seen = {}
    for source, source_port, destination, destination_port in tshark_rows(
        pcap, "udp", ["ip.src", "udp.srcport", "ip.dst", "udp.dstport"]
    ):
        seen[(source, source_port, destination, destination_port)] = seen.get(
            (source, source_port, destination, destination_port), 0
        ) + 1
    for (source, source_port, destination, destination_port), count in sorted(seen.items()):
        if count < RTP_FLOW_MINIMUM:
            continue
        for _, _, _, _, payload_type in tshark_rows(
            pcap,
            "ip.src == %s and udp.srcport == %s and ip.dst == %s and udp.dstport == %s and rtp.version == 2"
            % (source, source_port, destination, destination_port),
            ["ip.src", "udp.srcport", "ip.dst", "udp.dstport", "rtp.p_type"],
            decode_as=["udp.port==%s,rtp" % port for port in sorted({source_port, destination_port})],
        ):
            key = ("%s:%s" % (source, source_port), "%s:%s" % (destination, destination_port), payload_type)
            flows[key] = flows.get(key, 0) + 1
    rtp = [
        {"src": source, "dst": destination, "payload_type": payload_type, "packets": packets}
        for (source, destination, payload_type), packets in sorted(flows.items())
    ]
    # Where the packets went, whatever they were: so a leg Wireshark reads nothing in can be told from a leg that
    # was never on the wire, and a leg on an unexpected transport or port is named.
    conversations = {}
    first_bytes = {}
    for (
        protocol,
        source,
        udp_source_port,
        tcp_source_port,
        destination,
        udp_destination_port,
        tcp_destination_port,
        udp_length,
        udp_payload,
    ) in tshark_rows(
        pcap,
        "udp or tcp",
        [
            "frame.protocols",
            "ip.src",
            "udp.srcport",
            "tcp.srcport",
            "ip.dst",
            "udp.dstport",
            "tcp.dstport",
            "udp.length",
            "udp.payload",
        ],
    ):
        key = "%s %s:%s>%s:%s" % (
            protocol.replace("eth:ethertype:", "").replace("sll:ethertype:", ""),
            source,
            udp_source_port or tcp_source_port,
            destination,
            udp_destination_port or tcp_destination_port,
        )
        conversations[key] = conversations.get(key, 0) + 1
        # The first datagram of each UDP flow: its length and its first bytes, which say what a flow Wireshark
        # read as nothing in particular actually carried.
        if udp_length and key not in first_bytes:
            first_bytes[key] = "%s:%s" % (udp_length, udp_payload.replace(":", "")[:32])
    busiest = sorted(conversations.items(), key=lambda item: -item[1])[:20]
    # A UDP flow Wireshark read as nothing above UDP: what it says about its packets, in full, for the ones that
    # follow the first (the first is often read before the rest, and says less).
    unread = {}
    for key, _ in busiest:
        if key.split(" ")[0].endswith("udp") and "." in key and len(unread) < 2:
            source, destination = key.split(" ", 1)[1].split(">")
            source_address, source_port = source.rsplit(":", 1)
            destination_address, destination_port = destination.rsplit(":", 1)
            verbose = subprocess.run(
                [
                    "tshark", "-r", str(pcap), "-V", "-Y",
                    "ip.src == %s and udp.srcport == %s and ip.dst == %s and udp.dstport == %s"
                    % (source_address, source_port, destination_address, destination_port),
                ],
                capture_output=True, text=True, check=False,
            ).stdout
            packets = re.split(r"(?m)^Frame \d+:", verbose)
            text = " ".join((packets[3] if len(packets) > 3 else verbose).split())
            unread[key] = text[text.find("User Datagram Protocol") :][:1800]
    return {
        "unread": unread,
        "dtls": dtls,
        "stun": stun,
        "turn": turn,
        "rtp": rtp,
        "conversations": dict(busiest),
        "first_bytes": {key: first_bytes[key] for key, _ in busiest if key in first_bytes},
    }


def load_ice_servers(path):
    """The `ice_servers` list of a file holding what `GET /api/v1/webrtc/ice-servers` answered, as the page
    wants it: the server's own JSON, not a copy written by hand, so a field renamed there fails here."""
    with open(path, encoding="utf-8") as handle:
        document = json.load(handle)
    servers = document.get("ice_servers") if isinstance(document, dict) else None
    if not isinstance(servers, list):
        raise ValueError("%s has no ice_servers list" % path)
    return servers


def page_configuration(arguments):
    """What `/config.json` tells the page to do: register, call, wait, or place a web call with a token, and
    which servers to gather from."""
    configuration = {
        "server": arguments.server,
        "realm": arguments.realm,
        "user": arguments.user,
        "password": arguments.password,
        "action": arguments.action,
        "target": arguments.target,
        "token": arguments.token,
        "send_token": arguments.send_token,
        "register_expires": arguments.register_expires,
        "talk_seconds": arguments.talk_seconds,
        "wait_seconds": arguments.wait_seconds,
        "ice_transport_policy": arguments.ice_transport_policy,
    }
    if arguments.ice_servers_file:
        configuration["ice_servers"] = load_ice_servers(arguments.ice_servers_file)
    return configuration


def run(arguments):
    work = Path(tempfile.mkdtemp(prefix="browser-e2e-", dir="/tmp"))
    tone = work / "tone.wav"
    tone_wav(tone)
    configuration = page_configuration(arguments)
    collector = Collector(configuration, arguments.page)
    collector.start()
    capture = Capture(str(work / "capture.pcap"))
    capture.start()
    for item in arguments.forward:
        forward_tcp(*item.split("=", 1))
    log_path = work / "chromium.log"
    browser = None
    try:
        command = chromium_command(
            arguments.chromium,
            "http://127.0.0.1:%d/" % collector.port,
            work / "profile",
            tone,
            [tuple(item.split("=", 1)) for item in arguments.map_host],
            arguments.spki,
        )
        with open(log_path, "wb") as log:
            browser = subprocess.Popen(command, stdout=log, stderr=log)
            # The page reports `done` itself; the margin is the page's own deadline plus the browser's start.
            done = collector.wait_for(
                "done", arguments.wait_seconds + arguments.talk_seconds + arguments.register_wait + 30
            )
            time.sleep(1)
    finally:
        if browser is not None and browser.poll() is None:
            browser.terminate()
            try:
                browser.wait(timeout=10)
            except subprocess.TimeoutExpired:
                browser.kill()
        capture.stop()
        collector.stop()
    document = {
        "events": [
            {key: value for key, value in event.items() if key not in ("final", "snapshot")}
            for event in collector.events
        ],
        "done": done,
        "wire": wire_facts(work / "capture.pcap"),
    }
    # Kept for the failure dump: what the browser itself said, and the capture, both under the run's directory.
    for name in ("chromium.log", "capture.pcap"):
        if arguments.keep and (work / name).exists():
            copied = Path(arguments.keep) / name
            shutil.copy(work / name, copied)
            copied.chmod(0o644)
            if arguments.owner:
                # The container runs as root and the directory is the runner's: hand the files back so
                # the script can remove what it made.
                user, group = arguments.owner.split(":")
                os.chown(copied, int(user), int(group))
    shutil.rmtree(work, ignore_errors=True)
    return document


def arguments_problem(arguments):
    """What is wrong with how the run was asked for, or an empty string. A web call has a token and a target and
    no account; every other action registers one."""
    if arguments.action == "web-call":
        if not arguments.token:
            return "a web call needs --token"
        if not arguments.target:
            return "a web call needs --target (the sip_uri the token was issued with)"
        return ""
    if arguments.token:
        return "--token is for a web call only"
    for name in ("realm", "user", "password"):
        if not getattr(arguments, name):
            return "--%s is needed to register" % name
    return ""


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--server", required=True, help="wss://<organisation hostname>/sip")
    parser.add_argument("--realm", default="", help="the SIP domain; not for a web call, which has no account")
    parser.add_argument("--user", default="", help="not for a web call")
    parser.add_argument("--password", default="", help="not for a web call")
    parser.add_argument("--action", choices=("call", "answer", "web-call"), required=True)
    parser.add_argument("--target", default=None)
    parser.add_argument(
        "--token", default=None, help="web-call: the token POST /web-calls issued, put on the INVITE; never registers"
    )
    parser.add_argument(
        "--no-token-header",
        dest="send_token",
        action="store_false",
        help="web-call: place the call without the token, as a stranger over WebSocket would",
    )
    parser.add_argument("--register-expires", type=int, default=120)
    parser.add_argument("--talk-seconds", type=int, default=6)
    parser.add_argument("--wait-seconds", type=int, default=40)
    parser.add_argument("--register-wait", type=int, default=20)
    parser.add_argument("--page", default="/srv/browser-phone")
    parser.add_argument("--chromium", default="chromium")
    parser.add_argument(
        "--ice-servers-file",
        default="",
        help="a file holding the answer of GET /api/v1/webrtc/ice-servers; the page gathers candidates from them",
    )
    parser.add_argument(
        "--ice-transport-policy",
        choices=("all", "relay"),
        default="all",
        help="relay: the page may use no candidate but a TURN relay's, so a call that connects went through one",
    )
    parser.add_argument("--map-host", action="append", default=[], help="NAME=ADDRESS the browser resolves")
    parser.add_argument(
        "--forward",
        action="append",
        default=[],
        help="LISTEN=TARGET (each HOST:PORT): relay TCP from one to the other while the browser runs",
    )
    parser.add_argument("--spki", default="", help="base64 SHA-256 of the issuing authority's public key")
    parser.add_argument("--keep", default="", help="a directory to copy Chromium's log and the capture to")
    parser.add_argument("--owner", default="", help="UID:GID the copies are handed to")
    arguments = parser.parse_args()
    problem = arguments_problem(arguments)
    if problem:
        parser.error(problem)
    document = run(arguments)
    print("RESULT %s" % json.dumps(document), flush=True)
    done = document["done"]
    return 0 if done is not None and done.get("outcome") in ("measured", "ended") else 1


if __name__ == "__main__":
    sys.exit(main())
