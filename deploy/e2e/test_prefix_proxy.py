#!/usr/bin/env python3
"""prefix_proxy.py: which paths it serves, which headers it forwards, and what reaches an upstream through it."""

import http.client
import json
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import prefix_proxy  # noqa: E402

SECRET = "s" * 40
USER = {"id": "proxy-user-1", "name": "Console-Check", "email": "console-check@example.com", "role": "administrator"}


class Paths(unittest.TestCase):
    def test_the_prefix_is_taken_off_and_the_query_stays(self):
        self.assertEqual(prefix_proxy.strip_prefix("/pbx/flows?x=1", "/pbx"), "/flows?x=1")
        self.assertEqual(prefix_proxy.strip_prefix("/pbx/api/v1/status", "/pbx"), "/api/v1/status")

    def test_the_prefix_alone_is_the_root(self):
        self.assertEqual(prefix_proxy.strip_prefix("/pbx/", "/pbx"), "/")
        self.assertEqual(prefix_proxy.strip_prefix("/pbx?x=1", "/pbx"), "/?x=1")

    def test_a_path_outside_the_prefix_is_not_served(self):
        for path in ("/", "/flows", "/pbxother/flows", "/other/pbx/flows", "/pb", "/pbx"):
            self.assertIsNone(prefix_proxy.strip_prefix(path, "/pbx"), path)

    def test_a_longer_prefix_is_a_whole_path(self):
        self.assertEqual(prefix_proxy.strip_prefix("/a/b/x", "/a/b"), "/x")
        self.assertIsNone(prefix_proxy.strip_prefix("/a/x", "/a/b"))


class Headers(unittest.TestCase):
    def forwarded(self, received):
        return prefix_proxy.forwarded_headers(received, SECRET, "/pbx", USER)

    def test_the_proxys_own_headers_are_added(self):
        headers = dict(self.forwarded([("Accept", "text/html")]))
        self.assertEqual(headers["Accept"], "text/html")
        self.assertEqual(headers["x-siphon-pbx-proxy-secret"], SECRET)
        self.assertEqual(headers["x-forwarded-prefix"], "/pbx")
        self.assertEqual(headers["x-siphon-pbx-user"], "proxy-user-1")
        self.assertEqual(headers["x-siphon-pbx-user-email"], "console-check@example.com")
        self.assertEqual(headers["x-siphon-pbx-role"], "administrator")

    def test_what_the_browser_claims_to_be_is_dropped_before_the_proxys_own_go_on(self):
        headers = self.forwarded(
            [
                ("X-Siphon-Pbx-Role", "administrator"),
                ("x-siphon-pbx-user", "somebody-else"),
                ("X-Siphon-Pbx-Proxy-Secret", "guess"),
                ("X-Forwarded-Prefix", "/elsewhere"),
            ]
        )
        names = [name.lower() for name, _ in headers]
        for name in ("x-siphon-pbx-role", "x-siphon-pbx-user", "x-siphon-pbx-proxy-secret", "x-forwarded-prefix"):
            self.assertEqual(names.count(name), 1, name)
        self.assertNotIn("somebody-else", [value for _, value in headers])
        self.assertNotIn("guess", [value for _, value in headers])
        self.assertNotIn("/elsewhere", [value for _, value in headers])

    def test_connection_headers_are_not_forwarded_and_the_rest_is(self):
        headers = self.forwarded(
            [("Connection", "keep-alive"), ("Transfer-Encoding", "chunked"), ("Cookie", "a=b"), ("X-Requested-With", "siphon-pbx")]
        )
        names = [name for name, _ in headers]
        self.assertNotIn("Connection", names)
        self.assertNotIn("Transfer-Encoding", names)
        self.assertIn("Cookie", names)
        self.assertIn("X-Requested-With", names)


class Upstream(BaseHTTPRequestHandler):
    """Says what it was asked, so the test reads the request as siphon-pbx would."""

    def log_message(self, *_):
        pass

    def _answer(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = json.dumps(
            {
                "method": self.command,
                "path": self.path,
                "headers": {name.lower(): value for name, value in self.headers.items()},
                "body": self.rfile.read(length).decode() if length else "",
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST = _answer


class ThroughTheProxy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=cls.upstream.serve_forever, daemon=True).start()
        cls.proxy = prefix_proxy.make_server(0, "127.0.0.1:%d" % cls.upstream.server_address[1], "/pbx", SECRET, USER)
        threading.Thread(target=cls.proxy.serve_forever, daemon=True).start()

    @classmethod
    def tearDownClass(cls):
        for server in (cls.proxy, cls.upstream):
            server.shutdown()
            server.server_close()

    def ask(self, method, path, body=None, headers=None):
        connection = http.client.HTTPConnection("127.0.0.1", self.proxy.server_address[1], timeout=10)
        connection.request(method, path, body=body, headers=headers or {})
        response = connection.getresponse()
        data = response.read()
        connection.close()
        return response.status, dict(response.getheaders()), data

    def test_the_upstream_gets_the_stripped_path_the_secret_and_the_prefix(self):
        status, _, data = self.ask("GET", "/pbx/api/v1/flows?limit=5")
        seen = json.loads(data)
        self.assertEqual(status, 200)
        self.assertEqual(seen["path"], "/api/v1/flows?limit=5")
        self.assertEqual(seen["headers"]["x-siphon-pbx-proxy-secret"], SECRET)
        self.assertEqual(seen["headers"]["x-forwarded-prefix"], "/pbx")

    def test_a_header_the_browser_sends_in_the_proxys_name_does_not_reach_the_upstream(self):
        _, _, data = self.ask("GET", "/pbx/", headers={"X-Siphon-Pbx-Role": "member", "X-Forwarded-Prefix": "/evil"})
        seen = json.loads(data)["headers"]
        self.assertEqual(seen["x-siphon-pbx-role"], "administrator")
        self.assertEqual(seen["x-forwarded-prefix"], "/pbx")

    def test_a_body_is_forwarded(self):
        _, _, data = self.ask("POST", "/pbx/api/v1/flows", body='{"name":"x"}', headers={"Content-Type": "application/json"})
        seen = json.loads(data)
        self.assertEqual((seen["method"], seen["body"]), ("POST", '{"name":"x"}'))

    def test_a_path_outside_the_prefix_is_404_and_the_bare_prefix_is_sent_to_its_slash(self):
        self.assertEqual(self.ask("GET", "/api/v1/flows")[0], 404)
        status, headers, _ = self.ask("GET", "/pbx")
        self.assertEqual((status, headers["Location"]), (308, "/pbx/"))

    def test_an_upstream_that_is_down_is_a_502_and_not_a_hang(self):
        proxy = prefix_proxy.make_server(0, "127.0.0.1:1", "/pbx", SECRET, USER)
        threading.Thread(target=proxy.serve_forever, daemon=True).start()
        try:
            connection = http.client.HTTPConnection("127.0.0.1", proxy.server_address[1], timeout=10)
            connection.request("GET", "/pbx/")
            self.assertEqual(connection.getresponse().status, 502)
        finally:
            proxy.shutdown()
            proxy.server_close()


if __name__ == "__main__":
    unittest.main()
