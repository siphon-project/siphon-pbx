"""Ask siphon-sip's admin API one question and print the status it answers with.

Run inside the stack's network namespace, because that listener is bound to loopback and published
nowhere: `telephony.sh` mounts this into a container that joins the namespace. siphon-pbx's own image
carries no HTTP client, which is why this is here rather than a `curl` line in the script.

It exists to prove one thing the rendered configuration cannot prove by itself: that
`admin.auth.protect_reads` is in effect on the wire. A read without the token has to be refused and the
same read with it has to succeed, and only the pair says anything — a 401 alone would look identical on a
node where the admin API never started.

    python3 admin_probe.py <method> <path> [bearer token]
"""

import sys
import urllib.error
import urllib.request

# Where the admin API listens in the shared namespace; `crates/siphon-pbx/src/telephony.rs` renders it.
ADMIN = "http://127.0.0.1:9093"
# Long enough for a loopback answer and short enough that a listener which is not there fails the step
# rather than hanging the job.
TIMEOUT_SECONDS = 10


def main() -> int:
    if len(sys.argv) < 3:
        print("usage: admin_probe.py <method> <path> [bearer token]", file=sys.stderr)
        return 2
    method, path = sys.argv[1], sys.argv[2]
    token = sys.argv[3] if len(sys.argv) > 3 else ""
    request = urllib.request.Request(f"{ADMIN}{path}", method=method)
    if token:
        # Exactly the form siphon-sip's middleware reads: `Bearer`, one space, in `Authorization`. It
        # accepts no query parameter and no cookie.
        request.add_header("authorization", f"Bearer {token}")
    try:
        with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as answer:
            print(answer.status)
    except urllib.error.HTTPError as error:
        # A refusal is an answer here: 401 without the token is the thing being asserted.
        print(error.code)
    except OSError as error:
        # Printed rather than raised so the calling step fails with a status comparison that names what
        # happened, instead of a traceback.
        print(f"unreachable: {error}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
