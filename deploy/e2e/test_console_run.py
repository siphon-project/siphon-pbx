#!/usr/bin/env python3
"""console_run.py: the pipe framing, the request records and the steps and cookie it reads.

The framing is checked against the DevTools protocol's own rule (a JSON message ended by a NUL byte, in both
directions) with bytes written out here, and the browser end of the pipe is played by a thread that answers as
Chromium does. One test runs a real Chromium over the pipe when the machine has one, against a page served from
loopback, so the descriptor handover (3 and 4) is proven against the thing that has to read it; the run in CI is
console.sh, which does the same inside the browser image.
"""

import json
import os
import shutil
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import console_run  # noqa: E402

ORIGIN = "http://pbx.test:8080"


class Framing(unittest.TestCase):
    def test_a_message_is_json_then_one_nul_byte(self):
        self.assertEqual(
            console_run.frame({"id": 1, "method": "Browser.getVersion", "params": {}}),
            b'{"id":1,"method":"Browser.getVersion","params":{}}\x00',
        )

    def test_two_messages_in_one_read_are_both_returned(self):
        messages, rest = console_run.split_frames(b'{"id":1}\x00{"method":"Page.loadEventFired"}\x00')
        self.assertEqual(messages, [{"id": 1}, {"method": "Page.loadEventFired"}])
        self.assertEqual(rest, b"")

    def test_a_message_cut_by_the_read_waits_for_its_end(self):
        messages, rest = console_run.split_frames(b'{"id":1}\x00{"id":2,"res')
        self.assertEqual(messages, [{"id": 1}])
        self.assertEqual(rest, b'{"id":2,"res')
        messages, rest = console_run.split_frames(rest + b'ult":{}}\x00')
        self.assertEqual(messages, [{"id": 2, "result": {}}])
        self.assertEqual(rest, b"")

    def test_an_empty_frame_carries_nothing(self):
        messages, _ = console_run.split_frames(b'\x00{"id":3}\x00\x00')
        self.assertEqual(messages, [{"id": 3}])

    def test_a_multibyte_character_survives_being_cut_between_its_bytes(self):
        # Chromium writes UTF-8 as it is and not as \u escapes, so the bytes are spelt out here.
        whole = '{"id":1,"result":{"text":"café"}}'.encode() + b"\0"
        cut = whole.index(b"\xc3") + 1
        messages, rest = console_run.split_frames(whole[:cut])
        self.assertEqual((messages, rest), ([], whole[:cut]))
        messages, rest = console_run.split_frames(rest + whole[cut:])
        self.assertEqual(messages[0]["result"]["text"], "café")


class Browser:
    """The browser's end of the pipes, in a thread: reads commands, answers each by id, and sends an event first
    when told to, so the order the client sees them in is the order Chromium would send them."""

    def __init__(self, events_before_answer=()):
        self.commands_read, self.commands_write = console_run.high_pipe()
        self.answers_read, self.answers_write = console_run.high_pipe()
        self.events_before_answer = list(events_before_answer)
        self.received = []
        threading.Thread(target=self._serve, daemon=True).start()

    def _serve(self):
        buffer = b""
        while True:
            chunk = os.read(self.commands_read, 65536)
            if not chunk:
                return
            messages, buffer = console_run.split_frames(buffer + chunk)
            for message in messages:
                self.received.append(message)
                for event in self.events_before_answer:
                    os.write(self.answers_write, console_run.frame(event))
                if message["method"] == "Broken.command":
                    reply = {"id": message["id"], "error": {"code": -32601, "message": "not found"}}
                else:
                    reply = {"id": message["id"], "result": {"echo": message["method"]}}
                # In two writes, cut in the middle: a pipe may deliver a message in pieces.
                data = console_run.frame(reply)
                os.write(self.answers_write, data[:5])
                os.write(self.answers_write, data[5:])


class Client(unittest.TestCase):
    def test_a_command_is_answered_by_its_id_and_the_events_are_kept_in_order(self):
        event = {"method": "Network.requestWillBeSent", "params": {"requestId": "1"}}
        browser = Browser([event])
        client = console_run.Devtools(browser.commands_write, browser.answers_read)
        self.assertEqual(client.call("Browser.getVersion"), {"echo": "Browser.getVersion"})
        self.assertEqual(client.call("Page.enable", session="abc"), {"echo": "Page.enable"})
        self.assertEqual(browser.received[1]["sessionId"], "abc")
        self.assertEqual(client.events_since(0), [event, event])
        self.assertEqual(client.mark(), 2)

    def test_a_command_the_browser_refuses_says_why(self):
        browser = Browser()
        client = console_run.Devtools(browser.commands_write, browser.answers_read)
        with self.assertRaisesRegex(RuntimeError, "Broken.command: not found"):
            client.call("Broken.command")

    def test_a_closed_pipe_is_an_error_and_not_a_wait(self):
        commands_read, commands_write = console_run.high_pipe()
        answers_read, answers_write = console_run.high_pipe()
        client = console_run.Devtools(commands_write, answers_read)
        os.close(answers_write)
        with self.assertRaisesRegex(RuntimeError, "closed the pipe"):
            client.call("Browser.getVersion", timeout=5)
        os.close(commands_read)

    def test_an_event_is_waited_for_after_a_position_and_not_before_it(self):
        browser = Browser([{"method": "Page.loadEventFired", "params": {}}])
        client = console_run.Devtools(browser.commands_write, browser.answers_read)
        client.call("Page.enable")
        position = client.mark()
        self.assertIsNone(client.wait_event("Page.loadEventFired", position, 0.2))
        client.call("Page.navigate")
        self.assertIsNotNone(client.wait_event("Page.loadEventFired", position, 2))

    def test_the_pipes_never_take_the_descriptors_the_browser_is_given(self):
        read_end, write_end = console_run.high_pipe()
        self.assertGreaterEqual(min(read_end, write_end), 10)
        os.close(read_end)
        os.close(write_end)


def sent(identifier, url, method="GET", kind="XHR"):
    return {
        "method": "Network.requestWillBeSent",
        "params": {"requestId": identifier, "type": kind, "request": {"url": url, "method": method}},
    }


def answered(identifier, status, mime):
    return {
        "method": "Network.responseReceived",
        "params": {"requestId": identifier, "response": {"status": status, "mimeType": mime}},
    }


class Requests(unittest.TestCase):
    def test_a_request_on_the_origin_has_a_path_and_one_elsewhere_has_none(self):
        self.assertEqual(console_run.same_origin_path(ORIGIN + "/api/v1/status?x=1", ORIGIN), "/api/v1/status")
        self.assertEqual(console_run.same_origin_path(ORIGIN, ORIGIN), "/")
        self.assertIsNone(console_run.same_origin_path("http://pbx.test:9999/api/v1/status", ORIGIN))
        self.assertIsNone(console_run.same_origin_path("https://pbx.test:8080/api/v1/status", ORIGIN))
        self.assertIsNone(console_run.same_origin_path("http://other.test:8080/api/v1/status", ORIGIN))

    def test_a_request_is_joined_to_its_response_by_id_in_the_order_it_was_made(self):
        events = [
            sent("a", ORIGIN + "/api/v1/status"),
            sent("b", ORIGIN + "/calls/api/v1/status"),
            answered("b", 200, "text/html"),
            answered("a", 200, "application/json"),
            sent("c", ORIGIN + "/api/v1/slow", "POST"),
        ]
        records = console_run.request_records(events, ORIGIN)
        self.assertEqual([record["path"] for record in records], ["/api/v1/status", "/calls/api/v1/status", "/api/v1/slow"])
        self.assertEqual([record["status"] for record in records], [200, 200, None])
        self.assertEqual([record["mime"] for record in records], ["application/json", "text/html", None])
        self.assertEqual(records[2]["method"], "POST")

    def test_a_request_that_failed_says_so_and_a_data_url_is_not_a_request(self):
        events = [
            sent("a", ORIGIN + "/assets/app.js"),
            {"method": "Network.loadingFailed", "params": {"requestId": "a", "errorText": "net::ERR_ABORTED"}},
            sent("b", "data:image/png;base64,AAAA"),
        ]
        records = console_run.request_records(events, ORIGIN)
        self.assertEqual(len(records), 1)
        self.assertEqual(records[0]["failed"], "net::ERR_ABORTED")

    def test_a_response_with_no_request_before_it_is_ignored(self):
        self.assertEqual(console_run.request_records([answered("x", 200, "text/html")], ORIGIN), [])

    def test_script_errors_are_read_from_the_exception_events(self):
        events = [
            {"method": "Network.requestWillBeSent", "params": {}},
            {
                "method": "Runtime.exceptionThrown",
                "params": {
                    "exceptionDetails": {
                        "text": "Uncaught",
                        "exception": {"description": "TypeError: Cannot read properties of undefined (reading 'radius')"},
                    }
                },
            },
            {"method": "Runtime.exceptionThrown", "params": {"exceptionDetails": {"text": "Uncaught"}}},
        ]
        self.assertEqual(
            console_run.script_errors(events),
            ["TypeError: Cannot read properties of undefined (reading 'radius')", "Uncaught"],
        )
        self.assertEqual(console_run.script_errors([]), [])


class Steps(unittest.TestCase):
    def test_a_goto_and_a_click_are_told_apart(self):
        self.assertEqual(console_run.parse_step("goto:/calls"), ("goto", "/calls"))
        self.assertEqual(console_run.parse_step("click:a.nav-item[href$='/x:y']"), ("click", "a.nav-item[href$='/x:y']"))

    def test_anything_else_is_refused(self):
        for text in ("calls", "goto:calls", "goto:", "visit:/calls", "click:"):
            with self.assertRaises(ValueError, msg=text):
                console_run.parse_step(text)


def step_record(failures, navigation_error=None):
    return {
        "requests": [{"path": "/api/v1/x", "failed": failure} for failure in failures],
        "navigation_error": navigation_error,
    }


class NetworkChange(unittest.TestCase):
    def test_a_step_whose_only_failures_are_network_changes_is_lost_to_one(self):
        record = step_record([None, "net::ERR_NETWORK_CHANGED", "net::ERR_NETWORK_CHANGED"])
        self.assertTrue(console_run.lost_to_a_network_change(record))
        self.assertTrue(console_run.lost_to_a_network_change(step_record([], "net::ERR_NETWORK_CHANGED")))

    def test_a_clean_step_is_not_retried(self):
        self.assertFalse(console_run.lost_to_a_network_change(step_record([None, None])))
        self.assertFalse(console_run.lost_to_a_network_change(step_record([])))

    def test_any_other_failure_beside_a_network_change_is_a_real_fault(self):
        for other in ("net::ERR_CONNECTION_REFUSED", "net::ERR_ABORTED", "net::ERR_EMPTY_RESPONSE"):
            record = step_record(["net::ERR_NETWORK_CHANGED", other])
            self.assertFalse(console_run.lost_to_a_network_change(record), other)
            self.assertFalse(console_run.lost_to_a_network_change(step_record([], other)), other)


JAR = (
    "# Netscape HTTP Cookie File\n"
    "\n"
    "#HttpOnly_office.test\tFALSE\t/\tFALSE\t0\tsiphon_pbx_session\tsession-value\n"
    "office.test\tFALSE\t/\tFALSE\t0\ttheme\tdark\n"
    "#HttpOnly_office.test\tFALSE\t/\tFALSE\t0\tother\t\n"
)


class Cookies(unittest.TestCase):
    def test_an_http_only_cookie_is_read_from_the_jar(self):
        self.assertEqual(console_run.cookie_from_jar(JAR, "siphon_pbx_session"), "session-value")

    def test_a_plain_cookie_is_read_from_the_jar(self):
        self.assertEqual(console_run.cookie_from_jar(JAR, "theme"), "dark")

    def test_a_cookie_the_jar_does_not_hold_is_none_and_a_comment_is_not_a_cookie(self):
        self.assertIsNone(console_run.cookie_from_jar(JAR, "siphon_pbx_operator"))
        self.assertIsNone(console_run.cookie_from_jar(JAR, "Netscape"))


class Page(BaseHTTPRequestHandler):
    """A single-page app in miniature: any path is the same page, a link changes the path with pushState and asks
    for the API, and the page names no base, so a relative request would go under the page's own path."""

    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path.startswith("/api/"):
            body, kind = b'{"ok":true}', "application/json"
        else:
            body, kind = (
                b"<!doctype html><title>stub</title><div id=root></div><script>"
                b"const root = document.getElementById('root');"
                b"function show() { root.innerHTML = '<a id=go href=\"/organisations/7\">One</a><p>at ' + location.pathname + '</p>';"
                b"fetch('/api/v1/status'); }"
                b"show();"
                b"root.addEventListener('click', (event) => { const link = event.target.closest('a');"
                b"if (link) { event.preventDefault(); history.pushState({}, '', link.getAttribute('href')); show(); } });"
                b"</script>",
                "text/html",
            )
        self.send_response(200)
        self.send_header("Content-Type", kind)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@unittest.skipUnless(
    shutil.which("chromium") or shutil.which("google-chrome"), "no Chromium on this machine; console.sh runs it in CI"
)
class RealBrowser(unittest.TestCase):
    def test_a_real_chromium_is_driven_over_the_pipe_through_a_deep_link_and_a_click(self):
        server = ThreadingHTTPServer(("127.0.0.1", 0), Page)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        origin = "http://127.0.0.1:%d" % server.server_address[1]
        work = Path(tempfile.mkdtemp(prefix="console-run-test-"))
        process = None
        try:
            binary = shutil.which("chromium") or shutil.which("google-chrome")
            command = console_run.browser_run.chromium_command(
                binary, "about:blank", work / "profile", work / "tone.wav", [], None, extra=["--remote-debugging-pipe"]
            )
            with open(work / "chromium.log", "wb") as log:
                process, devtools = console_run.launch(command, log)
                self.assertIn("hrome", devtools.call("Browser.getVersion", timeout=60)["product"])
                tab = console_run.Tab(devtools, origin)
                opened = tab.goto("goto:/calls", "/calls")
                clicked = tab.click("click:a#go", "a#go")
                missing = tab.click("click:a#absent", "a#absent")
                devtools.call("Browser.close", timeout=10)
                process.wait(timeout=20)
        finally:
            if process is not None and process.poll() is None:
                process.kill()
                process.wait()
            server.shutdown()
            server.server_close()
            shutil.rmtree(work, ignore_errors=True)
        self.assertEqual(opened["location"]["path"], "/calls")
        self.assertTrue(opened["app_rendered"])
        self.assertIn("at /calls", opened["text"])
        self.assertIn("/api/v1/status", [record["path"] for record in opened["requests"]])
        self.assertTrue(clicked["clicked"])
        self.assertEqual(clicked["clicked_href"], "/organisations/7")
        self.assertTrue(clicked["moved"])
        self.assertEqual(clicked["location"]["path"], "/organisations/7")
        self.assertIsNone(clicked["base"])
        self.assertIn(
            ("/api/v1/status", 200, "application/json"),
            [(record["path"], record["status"], record["mime"]) for record in clicked["requests"]],
        )
        # The control: a selector that matches nothing is reported as not clicked, and the page did not move.
        self.assertFalse(missing["clicked"])
        self.assertFalse(missing["moved"])
        self.assertEqual(missing["location"]["path"], "/organisations/7")


if __name__ == "__main__":
    unittest.main()
