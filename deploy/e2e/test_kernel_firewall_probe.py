#!/usr/bin/env python3
"""deploy/e2e/kernel_firewall_probe.py tells a dropped connection from a refused one and sends what it says.

The probe is the e2e's only eyes on whether the kernel dropped a packet, so it is tested on its own: against
a listener on this machine's loopback (nothing here touches a firewall), and with the timeout, which cannot
be produced without one, raised by a stand-in socket.
"""

import socket
import threading
import unittest
from pathlib import Path
from unittest import mock
import importlib.util

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("kernel_firewall_probe", HERE / "kernel_firewall_probe.py")
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)


class Listener:
    """A TCP listener on loopback that keeps what it is sent."""

    def __init__(self):
        self.server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self.server.bind(("127.0.0.1", 0))
        self.server.listen(8)
        self.port = self.server.getsockname()[1]
        self.received = []
        self.thread = threading.Thread(target=self.serve, daemon=True)
        self.thread.start()

    def serve(self):
        while True:
            try:
                connection, _ = self.server.accept()
            except OSError:
                return
            connection.settimeout(1)
            try:
                self.received.append(connection.recv(4096))
            except OSError:
                pass
            connection.close()

    def close(self):
        # shutdown first: closing a socket another thread is blocked in accept() on leaves it listening.
        try:
            self.server.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        self.server.close()
        self.thread.join(2)


class Probe(unittest.TestCase):
    def test_a_listener_that_answers_is_connected(self):
        listener = Listener()
        self.addCleanup(listener.close)
        self.assertEqual(probe.connect("127.0.0.2", "127.0.0.1", listener.port, 2), probe.CONNECTED)

    def test_a_port_nothing_listens_on_is_refused_and_is_not_a_timeout(self):
        closed = Listener()
        port = closed.port
        closed.close()
        self.assertEqual(probe.connect("127.0.0.2", "127.0.0.1", port, 2), probe.REFUSED)

    def test_an_attempt_nothing_answers_is_a_timeout(self):
        stand_in = mock.MagicMock()
        stand_in.connect.side_effect = socket.timeout()
        with mock.patch.object(probe.socket, "socket", return_value=stand_in):
            self.assertEqual(probe.connect("127.0.0.2", "127.0.0.1", 5060, 1), probe.TIMED_OUT)
        stand_in.close.assert_called()

    def test_the_three_outcomes_are_three_different_statuses(self):
        self.assertEqual(len({probe.CONNECTED, probe.TIMED_OUT, probe.REFUSED}), 3)

    def test_a_scan_sends_well_formed_requests_from_the_named_source_with_a_scanner_user_agent(self):
        listener = Listener()
        self.addCleanup(listener.close)
        sent = probe.scan("127.0.0.2", "127.0.0.1", listener.port, 3)
        self.assertEqual(sent, 3)
        for _ in range(50):
            if len(listener.received) == 3:
                break
            threading.Event().wait(0.1)
        self.assertEqual(len(listener.received), 3)
        for sequence, raw in enumerate(listener.received, start=1):
            text = raw.decode("ascii")
            self.assertTrue(text.startswith("OPTIONS sip:127.0.0.1:"), text)
            self.assertIn("User-Agent: friendly-scanner\r\n", text)
            self.assertIn("Via: SIP/2.0/TCP 127.0.0.2:", text)
            self.assertIn("Content-Length: 0\r\n\r\n", text)
            self.assertTrue(text.endswith("\r\n\r\n"))
        # Each on its own connection and its own Call-ID, so they score as separate requests.
        call_ids = {line for raw in listener.received for line in raw.decode().split("\r\n") if line.startswith("Call-ID")}
        self.assertEqual(len(call_ids), 3)

    def test_a_scan_that_reaches_nothing_says_so(self):
        closed = Listener()
        port = closed.port
        closed.close()
        self.assertEqual(probe.scan("127.0.0.2", "127.0.0.1", port, 2), 0)

    def test_the_scanner_signature_is_one_the_rendered_configuration_blocks(self):
        source = (HERE.parent.parent / "crates/siphon-pbx-core/src/siphon_sip.rs").read_text(encoding="utf-8")
        self.assertIn(f'"{probe.SCANNER_USER_AGENT}"', source)


if __name__ == "__main__":
    unittest.main()
