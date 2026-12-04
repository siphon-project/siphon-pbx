#!/usr/bin/env python3
"""browser_run.py: the collector, the Chromium command line and what it reads back out of a capture.

The capture reading is the part that has to be checked against something other than itself. The fixtures
here are byte sequences written out from the specifications (RFC 8489 for STUN, RFC 6347 and RFC 5764 for
DTLS, RFC 3550 for RTP) and handed to Wireshark, which is the decoder the end-to-end run uses too, so a
field name that is wrong or a dissector that is off shows up here, not as an empty capture in CI.
"""

import json
import os
import struct
import sys
import tempfile
import unittest
import urllib.request
import wave
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import browser_run  # noqa: E402

# ── a capture written by hand ────────────────────────────────────────────────────────────────────────────

LINKTYPE_RAW = 101


def udp_datagram(source, destination, payload):
    """An IPv4 packet carrying one UDP datagram, as a raw-IP capture record. Checksums are zero: Wireshark
    does not verify them unless asked."""
    (source_address, source_port), (destination_address, destination_port) = source, destination
    udp = struct.pack("!HHHH", source_port, destination_port, 8 + len(payload), 0) + payload
    header = struct.pack(
        "!BBHHHBBH4s4s",
        0x45,
        0,
        20 + len(udp),
        0,
        0,
        64,
        17,
        0,
        bytes(map(int, source_address.split("."))),
        bytes(map(int, destination_address.split("."))),
    )
    return header + udp


def pcap_file(path, packets):
    with open(path, "wb") as handle:
        handle.write(struct.pack("<IHHiIII", 0xA1B2C3D4, 2, 4, 0, 0, 65535, LINKTYPE_RAW))
        for index, packet in enumerate(packets):
            handle.write(struct.pack("<IIII", index, 0, len(packet), len(packet)))
            handle.write(packet)


MAGIC_COOKIE = 0x2112A442


def stun(kind, username=None):
    attributes = b""
    if username is not None:
        text = username.encode()
        attributes = struct.pack("!HH", 0x0006, len(text)) + text + b"\0" * (-len(text) % 4)
    return struct.pack("!HHI", kind, len(attributes), MAGIC_COOKIE) + bytes(range(12)) + attributes


def stun_error(kind, code):
    """A STUN error response of `kind` carrying an ERROR-CODE attribute (RFC 8489 section 14.8): two reserved
    bytes, the hundreds in the class, the rest in the number, and a reason phrase."""
    reason = b"Unauthorized"
    attribute = b"\0\0" + bytes([code // 100, code % 100]) + reason
    attributes = struct.pack("!HH", 0x0009, len(attribute)) + attribute + b"\0" * (-len(attribute) % 4)
    return struct.pack("!HHI", kind, len(attributes), MAGIC_COOKIE) + bytes(range(12)) + attributes


def dtls_record(content_type, body, sequence):
    return struct.pack("!BHH", content_type, 0xFEFD, 0) + sequence.to_bytes(6, "big") + struct.pack("!H", len(body)) + body


def dtls_hello(kind, with_use_srtp):
    """A ClientHello (1) or ServerHello (2), RFC 6347 section 4.2.2, naming the use_srtp extension of
    RFC 5764 section 4.1.1 with SRTP_AES128_CM_HMAC_SHA1_80 when asked."""
    extensions = b""
    if with_use_srtp:
        # extension 14: the profile list (one profile, 0x0001) then an empty MKI.
        extensions = struct.pack("!HH", 14, 5) + struct.pack("!H", 2) + struct.pack("!H", 1) + b"\0"
    if kind == 1:
        body = struct.pack("!H", 0xFEFD) + bytes(32) + b"\0" + b"\0" + struct.pack("!HH", 2, 0xC02F) + b"\1\0"
    else:
        body = struct.pack("!H", 0xFEFD) + bytes(32) + b"\0" + struct.pack("!H", 0xC02F) + b"\0"
    body += struct.pack("!H", len(extensions)) + extensions
    handshake = struct.pack("!B", kind) + len(body).to_bytes(3, "big") + struct.pack("!H", 0)
    handshake += (0).to_bytes(3, "big") + len(body).to_bytes(3, "big") + body
    return dtls_record(22, handshake, 0)


def rtp(sequence, payload_type, ssrc=0x1234):
    return struct.pack("!BBHII", 0x80, payload_type, sequence, sequence * 160, ssrc) + bytes(160)


BROWSER = ("127.0.0.1", 50000)
ENGINE = ("127.0.0.1", 30010)
PHONE = ("127.0.0.1", 41000)
ENGINE_TOWARD_PHONE = ("127.0.0.1", 30012)


@unittest.skipUnless(
    any(os.access(os.path.join(directory, "tshark"), os.X_OK) for directory in os.environ.get("PATH", "").split(os.pathsep)),
    "tshark is the independent decoder these tests are about",
)
class WireFacts(unittest.TestCase):
    def read(self, packets):
        # In /tmp, which is where tshark's AppArmor profile lets it read from.
        with tempfile.TemporaryDirectory(dir="/tmp") as directory:
            path = Path(directory) / "capture.pcap"
            pcap_file(path, packets)
            return browser_run.wire_facts(path)

    def test_wireshark_reads_the_dtls_handshake_of_a_browsers_leg(self):
        facts = self.read(
            [
                udp_datagram(BROWSER, ENGINE, dtls_hello(1, with_use_srtp=True)),
                udp_datagram(ENGINE, BROWSER, dtls_hello(2, with_use_srtp=True)),
                udp_datagram(BROWSER, ENGINE, dtls_record(20, b"\1", 1)),
                udp_datagram(ENGINE, BROWSER, dtls_record(20, b"\1", 1)),
            ]
        )
        self.assertEqual(
            facts["dtls"], {"client_hello": 1, "server_hello": 1, "change_cipher_spec": 2, "use_srtp": 2}
        )

    def test_a_handshake_on_a_port_wireshark_gives_another_protocol_is_still_read_as_dtls(self):
        # The engine picks its media port at random, and Wireshark registers protocols of its own on some of
        # them (UDP 47000 is hcrt). A port registration wins over the DTLS and STUN heuristics unless the
        # heuristics are tried first, so a call whose engine leg landed there read as no handshake at all.
        engine = ("127.0.0.1", 47000)
        facts = self.read(
            [
                udp_datagram(BROWSER, engine, stun(0x0001, "abcd:Zq3f")),
                udp_datagram(engine, BROWSER, stun(0x0101)),
                udp_datagram(BROWSER, engine, dtls_hello(1, with_use_srtp=True)),
                udp_datagram(engine, BROWSER, dtls_hello(2, with_use_srtp=True)),
                udp_datagram(BROWSER, engine, dtls_record(20, b"\1", 1)),
                udp_datagram(engine, BROWSER, dtls_record(20, b"\1", 1)),
            ]
        )
        self.assertEqual(
            facts["dtls"], {"client_hello": 1, "server_hello": 1, "change_cipher_spec": 2, "use_srtp": 2}
        )
        self.assertEqual((facts["stun"]["requests"], facts["stun"]["successes"]), (1, 1))

    def test_a_handshake_that_never_asked_for_srtp_keys_nothing_and_is_read_as_such(self):
        # The positive control for the test above: the same hellos without the extension count as hellos
        # and not as SRTP keying, so the count is the extension and not the handshake.
        facts = self.read(
            [
                udp_datagram(BROWSER, ENGINE, dtls_hello(1, with_use_srtp=False)),
                udp_datagram(ENGINE, BROWSER, dtls_hello(2, with_use_srtp=False)),
            ]
        )
        self.assertEqual(facts["dtls"]["client_hello"], 1)
        self.assertEqual(facts["dtls"]["server_hello"], 1)
        self.assertEqual(facts["dtls"]["use_srtp"], 0)
        self.assertEqual(facts["dtls"]["change_cipher_spec"], 0)

    def test_wireshark_reads_the_ice_checks_and_the_username_that_names_both_ends(self):
        facts = self.read(
            [
                udp_datagram(BROWSER, ENGINE, stun(0x0001, "abcd:Zq3f")),
                udp_datagram(ENGINE, BROWSER, stun(0x0101)),
                udp_datagram(BROWSER, ENGINE, stun(0x0001, "abcd:Zq3f")),
                udp_datagram(ENGINE, BROWSER, stun(0x0101)),
            ]
        )
        self.assertEqual(facts["stun"], {"requests": 2, "successes": 2, "usernames": ["abcd:Zq3f"]})

    def test_a_check_nobody_answered_is_a_request_and_no_success(self):
        facts = self.read([udp_datagram(BROWSER, ENGINE, stun(0x0001, "abcd:Zq3f"))])
        self.assertEqual(facts["stun"]["requests"], 1)
        self.assertEqual(facts["stun"]["successes"], 0)

    def test_wireshark_reads_a_turn_allocation_and_the_challenge_that_opens_every_exchange(self):
        # RFC 8656: the first Allocate is answered 401 whatever the credential, the retry carries it. A
        # refusal of the credential itself is a second 401, which is how a rejected one reads here.
        accepted = self.read(
            [
                udp_datagram(BROWSER, ENGINE, stun(0x0003)),
                udp_datagram(ENGINE, BROWSER, stun_error(0x0113, 401)),
                udp_datagram(BROWSER, ENGINE, stun(0x0003)),
                udp_datagram(ENGINE, BROWSER, stun(0x0103)),
            ]
        )
        self.assertEqual(
            accepted["turn"],
            {"allocate_requests": 2, "allocate_successes": 1, "allocate_errors": {"401": 1}, "permission_errors": {}},
        )
        rejected = self.read(
            [
                udp_datagram(BROWSER, ENGINE, stun(0x0003)),
                udp_datagram(ENGINE, BROWSER, stun_error(0x0113, 401)),
                udp_datagram(BROWSER, ENGINE, stun(0x0003)),
                udp_datagram(ENGINE, BROWSER, stun_error(0x0113, 401)),
            ]
        )
        self.assertEqual(
            rejected["turn"],
            {"allocate_requests": 2, "allocate_successes": 0, "allocate_errors": {"401": 2}, "permission_errors": {}},
        )
        # An ICE check is not a TURN allocation.
        self.assertEqual(
            self.read([udp_datagram(BROWSER, ENGINE, stun(0x0001, "abcd:Zq3f"))])["turn"],
            {"allocate_requests": 0, "allocate_successes": 0, "allocate_errors": {}, "permission_errors": {}},
        )

    def test_wireshark_reads_a_relay_refusing_a_peer_apart_from_a_refused_allocation(self):
        # A relay that will not forward to a loopback or private peer answers CreatePermission 403. It is not an
        # allocation error: the allocation succeeded, which is what makes it the signature of a peer refused.
        facts = self.read(
            [
                udp_datagram(BROWSER, ENGINE, stun(0x0003)),
                udp_datagram(ENGINE, BROWSER, stun(0x0103)),
                udp_datagram(BROWSER, ENGINE, stun(0x0008)),
                udp_datagram(ENGINE, BROWSER, stun_error(0x0118, 403)),
                udp_datagram(BROWSER, ENGINE, stun(0x0008)),
                udp_datagram(ENGINE, BROWSER, stun_error(0x0118, 403)),
            ]
        )
        self.assertEqual(
            facts["turn"],
            {
                "allocate_requests": 1,
                "allocate_successes": 1,
                "allocate_errors": {},
                "permission_errors": {"403": 2},
            },
        )

    def test_wireshark_reads_each_legs_rtp_with_its_payload_type(self):
        # The browser's leg carries Opus (a dynamic type, 111) and the phone's leg carries PCMA (8): the two
        # are told apart by payload type and by the ports they flow between.
        facts = self.read(
            [udp_datagram(BROWSER, ENGINE, rtp(index, 111)) for index in range(5)]
            + [udp_datagram(ENGINE, BROWSER, rtp(index, 111, 0x9999)) for index in range(4)]
            + [udp_datagram(ENGINE_TOWARD_PHONE, PHONE, rtp(index, 8, 0x5555)) for index in range(3)]
            + [udp_datagram(PHONE, ENGINE_TOWARD_PHONE, rtp(index, 8, 0x6666)) for index in range(2)]
        )
        flows = {(flow["src"], flow["dst"], flow["payload_type"]): flow["packets"] for flow in facts["rtp"]}
        self.assertEqual(
            flows,
            {
                ("127.0.0.1:50000", "127.0.0.1:30010", "111"): 5,
                ("127.0.0.1:30010", "127.0.0.1:50000", "111"): 4,
                ("127.0.0.1:30012", "127.0.0.1:41000", "8"): 3,
                ("127.0.0.1:41000", "127.0.0.1:30012", "8"): 2,
            },
        )

    def test_one_pair_of_ports_carrying_stun_dtls_and_srtp_is_read_as_all_three(self):
        # An ICE leg puts its checks, its DTLS handshake and its SRTP on one pair of ports, in that order. Each
        # must be counted whatever comes first on the pair: Wireshark may not let one packet's reading decide the
        # rest of the pair's. The control beside it is a leg of SRTP alone, counted in full as well.
        facts = self.read(
            [udp_datagram(BROWSER, ENGINE, stun(0x0001, "abcd:Zq3f"))]
            + [udp_datagram(ENGINE, BROWSER, stun(0x0101))]
            + [
                udp_datagram(BROWSER, ENGINE, dtls_hello(1, with_use_srtp=True)),
                udp_datagram(ENGINE, BROWSER, dtls_hello(2, with_use_srtp=True)),
                udp_datagram(BROWSER, ENGINE, dtls_record(20, b"\1", 1)),
                udp_datagram(ENGINE, BROWSER, dtls_record(20, b"\1", 1)),
            ]
            + [udp_datagram(BROWSER, ENGINE, rtp(index, 111)) for index in range(50)]
            + [udp_datagram(ENGINE, BROWSER, rtp(index, 111, 0x9999)) for index in range(50)]
            + [udp_datagram(ENGINE_TOWARD_PHONE, PHONE, rtp(index, 8, 0x5555)) for index in range(50)]
        )
        self.assertEqual(facts["stun"]["requests"], 1)
        self.assertEqual(facts["stun"]["successes"], 1)
        self.assertEqual(facts["dtls"]["client_hello"], 1)
        self.assertEqual(facts["dtls"]["change_cipher_spec"], 2)
        flows = {(flow["src"], flow["dst"], flow["payload_type"]): flow["packets"] for flow in facts["rtp"]}
        self.assertEqual(
            flows,
            {
                ("127.0.0.1:50000", "127.0.0.1:30010", "111"): 50,
                ("127.0.0.1:30010", "127.0.0.1:50000", "111"): 50,
                ("127.0.0.1:30012", "127.0.0.1:41000", "8"): 50,
            },
        )
        # Where every packet went is reported too, for a leg that is missing to be told from one not read.
        self.assertEqual(sum(facts["conversations"].values()), 1 + 1 + 4 + 150)

    def test_an_empty_capture_reads_as_nothing_and_not_as_an_error(self):
        facts = self.read([])
        self.assertEqual(facts["dtls"], {"client_hello": 0, "server_hello": 0, "change_cipher_spec": 0, "use_srtp": 0})
        self.assertEqual(facts["stun"], {"requests": 0, "successes": 0, "usernames": []})
        self.assertEqual(facts["rtp"], [])

    def test_a_file_tshark_cannot_read_is_an_error_and_not_an_empty_capture(self):
        with self.assertRaises(RuntimeError):
            browser_run.wire_facts("/tmp/no-such-capture-for-the-browser-e2e.pcap")


class Command(unittest.TestCase):
    def command(self, **overrides):
        arguments = dict(
            binary="chromium",
            url="http://127.0.0.1:1/",
            profile="/tmp/profile",
            tone="/tmp/tone.wav",
            mappings=[("office.test", "192.0.2.5")],
            spki="AAAA",
        )
        arguments.update(overrides)
        return browser_run.chromium_command(**arguments)

    def test_it_runs_headless_with_a_fake_microphone_that_plays_the_tone(self):
        command = self.command()
        for flag in (
            "--headless=new",
            "--use-fake-device-for-media-stream",
            "--use-fake-ui-for-media-stream",
            "--use-file-for-fake-audio-capture=/tmp/tone.wav",
            "--allow-loopback-in-peer-connection",
        ):
            self.assertIn(flag, command)
        self.assertEqual(command[-1], "http://127.0.0.1:1/")

    def test_it_trusts_the_authority_by_key_and_never_switches_verification_off(self):
        command = self.command()
        self.assertIn("--ignore-certificate-errors-spki-list=AAAA", command)
        self.assertNotIn("--ignore-certificate-errors", command)
        # Positive control: with no key named, nothing about certificates is on the command line at all.
        self.assertFalse([flag for flag in self.command(spki="") if "certificate" in flag])

    def test_it_resolves_the_organisations_name_to_the_proxy_and_no_other_name(self):
        command = self.command(mappings=[("office.test", "192.0.2.5"), ("pbx.test", "192.0.2.5")])
        self.assertIn(
            "--host-resolver-rules=MAP office.test 192.0.2.5,MAP pbx.test 192.0.2.5,"
            "MAP office.test. 192.0.2.5,MAP pbx.test. 192.0.2.5",
            command,
        )
        self.assertFalse([flag for flag in self.command(mappings=[]) if "host-resolver" in flag])


class PageConfiguration(unittest.TestCase):
    def arguments(self, **overrides):
        values = dict(
            server="wss://office.test/sip",
            realm="sip.office.test",
            user="203",
            password="secret",
            action="answer",
            target=None,
            register_expires=120,
            talk_seconds=6,
            wait_seconds=40,
            ice_servers_file="",
            ice_transport_policy="all",
            token=None,
            send_token=True,
        )
        values.update(overrides)
        return type("Arguments", (), values)()

    def test_it_relays_bytes_untouched_from_a_loopback_address_to_the_proxy(self):
        import socket
        import threading

        echo = socket.socket()
        echo.bind(("127.0.0.1", 0))
        echo.listen(1)

        def serve():
            connection, _ = echo.accept()
            connection.sendall(connection.recv(100)[::-1])
            connection.close()

        threading.Thread(target=serve, daemon=True).start()
        probe = socket.socket()
        probe.bind(("127.0.0.1", 0))
        listen = "127.0.0.1:%d" % probe.getsockname()[1]
        probe.close()
        relay = browser_run.forward_tcp(listen, "127.0.0.1:%d" % echo.getsockname()[1])
        try:
            client = socket.create_connection(("127.0.0.1", int(listen.rsplit(":", 1)[1])), timeout=5)
            client.sendall(b"\x16\x03\x01 hello")
            self.assertEqual(client.recv(100), b"olleh \x01\x03\x16")
            client.close()
        finally:
            relay.close()
            echo.close()

    def test_it_asks_for_every_kind_of_candidate_and_names_no_server_unless_told_to(self):
        configuration = browser_run.page_configuration(self.arguments())
        self.assertEqual(configuration["ice_transport_policy"], "all")
        self.assertNotIn("ice_servers", configuration)

    def test_it_hands_the_page_the_servers_of_the_file_exactly_as_the_api_answered_them(self):
        answer = {
            "ice_servers": [
                {"urls": ["turn:192.0.2.10:3478"], "username": "2000000000:m-1", "credential": "AAAA"}
            ]
        }
        with tempfile.TemporaryDirectory(dir="/tmp") as directory:
            path = Path(directory) / "ice.json"
            path.write_text(json.dumps(answer))
            configuration = browser_run.page_configuration(
                self.arguments(ice_servers_file=str(path), ice_transport_policy="relay")
            )
        self.assertEqual(configuration["ice_servers"], answer["ice_servers"])
        self.assertEqual(configuration["ice_transport_policy"], "relay")

    def test_a_file_that_is_not_an_answer_is_an_error_and_not_an_empty_list(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as directory:
            for text in ('{"servers": []}', "[]", '{"ice_servers": "turn:192.0.2.10"}'):
                path = Path(directory) / "ice.json"
                path.write_text(text)
                with self.assertRaises(ValueError, msg=text):
                    browser_run.page_configuration(self.arguments(ice_servers_file=str(path)))


class WebCallArguments(unittest.TestCase):
    arguments = PageConfiguration.arguments

    def test_it_tells_the_page_the_token_and_that_it_may_send_it(self):
        configuration = browser_run.page_configuration(
            self.arguments(action="web-call", token="swc_" + "ab" * 32, target="sip:web-call@sip.office.test")
        )
        self.assertEqual(configuration["action"], "web-call")
        self.assertEqual(configuration["token"], "swc_" + "ab" * 32)
        self.assertIs(configuration["send_token"], True)

    def test_a_stranger_is_the_same_call_told_not_to_send_the_token(self):
        configuration = browser_run.page_configuration(
            self.arguments(action="web-call", token="swc_x", target="sip:web-call@sip.office.test", send_token=False)
        )
        self.assertIs(configuration["send_token"], False)

    def test_a_web_call_needs_a_token_and_a_target_and_no_account(self):
        call = dict(action="web-call", realm="", user="", password="")
        good = self.arguments(token="swc_x", target="sip:web-call@sip.office.test", **call)
        self.assertEqual(browser_run.arguments_problem(good), "")
        self.assertIn("--token", browser_run.arguments_problem(self.arguments(target="sip:a@b", **call)))
        self.assertIn("--target", browser_run.arguments_problem(self.arguments(token="swc_x", **call)))

    def test_a_registering_phone_still_needs_its_account_and_takes_no_token(self):
        self.assertEqual(browser_run.arguments_problem(self.arguments()), "")
        self.assertIn("--user", browser_run.arguments_problem(self.arguments(user="")))
        self.assertIn("--password", browser_run.arguments_problem(self.arguments(password="")))
        self.assertIn("--token", browser_run.arguments_problem(self.arguments(token="swc_x")))


class Tone(unittest.TestCase):
    def test_it_is_a_second_of_mono_sixteen_bit_audio_at_the_rate_asked_and_not_silence(self):
        with tempfile.TemporaryDirectory(dir="/tmp") as directory:
            path = Path(directory) / "tone.wav"
            browser_run.tone_wav(path, seconds=1, hertz=440, rate=48000)
            with wave.open(str(path), "rb") as handle:
                self.assertEqual(handle.getnchannels(), 1)
                self.assertEqual(handle.getsampwidth(), 2)
                self.assertEqual(handle.getframerate(), 48000)
                self.assertEqual(handle.getnframes(), 48000)
                samples = struct.unpack("<%dh" % handle.getnframes(), handle.readframes(handle.getnframes()))
            self.assertGreater(max(samples), 10000)
            self.assertLess(min(samples), -10000)


class CollectorServing(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(dir="/tmp")
        Path(self.directory.name, "browser-phone.html").write_text("<!doctype html><title>phone</title>")
        Path(self.directory.name, "app.js").write_text("console.log(1)")
        self.collector = browser_run.Collector({"user": "202", "action": "call"}, self.directory.name)
        self.collector.start()
        self.base = "http://127.0.0.1:%d" % self.collector.port

    def tearDown(self):
        self.collector.stop()
        self.directory.cleanup()

    def get(self, path):
        try:
            with urllib.request.urlopen(self.base + path, timeout=5) as response:
                return response.status, response.read(), response.headers
        except urllib.error.HTTPError as error:
            return error.code, error.read(), error.headers

    def post(self, path, body):
        request = urllib.request.Request(self.base + path, data=body, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=5) as response:
                return response.status
        except urllib.error.HTTPError as error:
            return error.code

    def test_it_serves_the_page_at_the_root_and_its_script_as_javascript(self):
        status, body, _ = self.get("/")
        self.assertEqual(status, 200)
        self.assertIn(b"<title>phone</title>", body)
        status, _, headers = self.get("/app.js")
        self.assertEqual(status, 200)
        self.assertTrue(headers["Content-Type"].startswith("text/javascript"))

    def test_it_tells_the_page_what_to_do(self):
        status, body, _ = self.get("/config.json")
        self.assertEqual(status, 200)
        self.assertEqual(json.loads(body), {"user": "202", "action": "call"})

    def test_it_refuses_a_path_outside_the_page_and_one_that_is_not_there(self):
        for path in ("/../etc/passwd", "/%2e%2e/etc/passwd", "/nothing.js"):
            self.assertEqual(self.get(path)[0], 404, path)

    def test_it_records_what_the_page_reports_and_hands_it_to_a_waiter(self):
        self.assertEqual(self.post("/report", json.dumps({"event": "registered"}).encode()), 204)
        event = self.collector.wait_for("registered", 2)
        self.assertEqual(event["event"], "registered")

    def test_it_says_when_what_it_waited_for_never_came(self):
        self.assertIsNone(self.collector.wait_for("done", 0.2))

    def test_it_refuses_a_report_that_is_not_json_and_a_report_to_any_other_path(self):
        self.assertEqual(self.post("/report", b"not json"), 400)
        self.assertEqual(self.post("/elsewhere", b"{}"), 404)
        self.assertEqual(self.collector.events, [])


if __name__ == "__main__":
    unittest.main()
