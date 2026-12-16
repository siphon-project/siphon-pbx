#!/usr/bin/env python3
"""A reverse proxy that serves siphon-pbx under a path, for deploy/e2e/console.sh, standard library only.

It is the smallest thing that is what docs/configuration.md calls a trusted reverse proxy: it owns the sign-in,
and it serves the interface under a prefix (`/pbx`) it strips before it forwards.

  * a request for `/pbx/x` is forwarded as `/x`; one outside the prefix is answered 404, and `/pbx` itself is sent
    to `/pbx/`;
  * every `X-Siphon-Pbx-*` header and `X-Forwarded-Prefix` the browser sent is dropped, and the proxy's own are
    added: the secret, the user it signs in (id, name, e-mail, role) and the prefix. Without that, anybody
    could name themselves in the browser;
  * the response is streamed back as it arrives, so an event stream is not held up.

The proxy decides nothing about the console; it only has to behave the way a real one does, so that what siphon-pbx
writes into the page (its `<base>`) and what the browser then asks for can be checked end to end.

Listens on loopback. With --listen-port 0 it picks a free port; the port is written to --port-file once it is
listening, which is what the shell script waits for.
"""

import argparse
import http.client
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SECRET_HEADER = "x-siphon-pbx-proxy-secret"
PREFIX_HEADER = "x-forwarded-prefix"
IDENTITY_PREFIX = "x-siphon-pbx-"
# Headers that belong to one connection and are not forwarded, by RFC 9110 section 7.6.1.
HOP_BY_HOP = frozenset(
    ["connection", "keep-alive", "proxy-authenticate", "proxy-authorization", "te", "trailer", "transfer-encoding", "upgrade"]
)


def strip_prefix(path, prefix):
    """`path` (with its query) without `prefix`, which is `/pbx` (no trailing slash): `/pbx/flows?x=1` is `/flows?x=1`
    and `/pbx/` is `/`. None when the path is not under the prefix, `/pbxother` included."""
    if path == prefix:
        return None
    if not path.startswith(prefix + "/") and not path.startswith(prefix + "?"):
        return None
    rest = path[len(prefix) :]
    return rest if rest.startswith("/") else "/" + rest


def forwarded_headers(received, secret, prefix, user):
    """The headers to forward, as (name, value) pairs: what the browser sent, less the hop-by-hop headers and
    anything that claims to come from the proxy, then the proxy's own. `received` is a list of (name, value);
    `user` has `id`, `name`, `email` and `role`."""
    kept = []
    for name, value in received:
        lowered = name.lower()
        if lowered in HOP_BY_HOP or lowered.startswith(IDENTITY_PREFIX) or lowered == PREFIX_HEADER:
            continue
        kept.append((name, value))
    kept += [
        (SECRET_HEADER, secret),
        (PREFIX_HEADER, prefix),
        (IDENTITY_PREFIX + "user", user["id"]),
        (IDENTITY_PREFIX + "user-name", user["name"]),
        (IDENTITY_PREFIX + "user-email", user["email"]),
        (IDENTITY_PREFIX + "role", user["role"]),
    ]
    return kept


def make_server(listen_port, upstream, prefix, secret, user):
    """A server on loopback that proxies to `upstream` ("host:port")."""
    host, _, port = upstream.rpartition(":")

    class Handler(BaseHTTPRequestHandler):
        # One request per connection: the response is closed by the proxy, so streaming needs no framing.
        protocol_version = "HTTP/1.0"

        def log_message(self, *_):
            pass

        def _answer(self, status, body=b"", headers=()):
            self.send_response(status)
            for name, value in headers:
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def _forward(self):
            if self.path == prefix:
                self._answer(308, headers=[("Location", prefix + "/")])
                return
            target = strip_prefix(self.path, prefix)
            if target is None:
                self._answer(404, b"not under the prefix", [("Content-Type", "text/plain")])
                return
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else None
            connection = http.client.HTTPConnection(host, int(port), timeout=120)
            try:
                connection.request(
                    self.command, target, body=body, headers=dict(forwarded_headers(self.headers.items(), secret, prefix, user))
                )
                response = connection.getresponse()
                self.send_response(response.status)
                for name, value in response.getheaders():
                    if name.lower() not in HOP_BY_HOP:
                        self.send_header(name, value)
                self.end_headers()
                while True:
                    chunk = response.read1(65536)
                    if not chunk:
                        break
                    self.wfile.write(chunk)
                    self.wfile.flush()
            except OSError:
                self._answer(502, b"the upstream did not answer", [("Content-Type", "text/plain")])
            finally:
                connection.close()

        do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = do_OPTIONS = _forward

    return ThreadingHTTPServer(("127.0.0.1", listen_port), Handler)


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--upstream", required=True, help="host:port of siphon-pbx")
    parser.add_argument("--prefix", default="/pbx", help="the path the interface is served under, no trailing slash")
    parser.add_argument("--secret-file", required=True, help="a file holding the proxy's secret")
    parser.add_argument("--listen-port", type=int, default=0)
    parser.add_argument("--port-file", required=True, help="where to write the port once listening")
    parser.add_argument("--user-id", default="proxy-user-1")
    parser.add_argument("--user-name", default="Console-Check")
    parser.add_argument("--user-email", default="console-check@example.com")
    parser.add_argument("--role", default="administrator", choices=["administrator", "member"])
    arguments = parser.parse_args()
    if not arguments.prefix.startswith("/") or arguments.prefix.endswith("/"):
        parser.error("--prefix starts with / and has no trailing /")
    with open(arguments.secret_file) as handle:
        secret = handle.read().strip()
    user = {"id": arguments.user_id, "name": arguments.user_name, "email": arguments.user_email, "role": arguments.role}
    server = make_server(arguments.listen_port, arguments.upstream, arguments.prefix, secret, user)
    with open(arguments.port_file, "w") as handle:
        handle.write(str(server.server_address[1]))
    print("listening on 127.0.0.1:%d under %s" % (server.server_address[1], arguments.prefix), file=sys.stderr, flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
