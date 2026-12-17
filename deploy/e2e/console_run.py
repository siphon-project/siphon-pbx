#!/usr/bin/env python3
"""One browser session against the web console for deploy/e2e/console.sh, standard library only.

The browser is Debian's Chromium, driven over the DevTools protocol on a pipe (`--remote-debugging-pipe`): no
Playwright, no Puppeteer, no WebDriver, no driver binary and no package to trust. Chromium reads commands on its
file descriptor 3 and writes answers and events on 4, as JSON messages each ended by a NUL byte; this script is
the other end of those two pipes. It starts the same Chromium browser_run.py does (`chromium_command`), so the
flags that make it run in a container and the pinned host mapping are the ones the browser phone run already uses.

A session is a list of steps, run in order in one tab:

  goto:<path>     open <origin><path> as a fresh navigation, the way a bookmark or a reload does;
  click:<css>     click the first element the selector names, the way a person does, and follow where it goes.

After each step the page is left to settle (its path, its text and the number of requests it has made stop
changing) and one record is kept: where the tab is, the `<base>` the page names (or none), the text it shows,
the script errors it threw and every request the step made, with the status and type the response had. What
that says about the console is read from the document by console.sh with jq, the way every other e2e script here
asserts, so the thresholds are in one place and this script decides nothing.

The session cookie of the person who is signed in comes from a curl cookie jar (`--cookie-jar`, `--cookie-name`)
and is put into the browser with Network.setCookie, so the browser is signed in as the account the shell
script set up and no sign-in form is driven. With no cookie named, the browser sends none: the deployment's
reverse proxy signs people in there.
"""

import argparse
import fcntl
import json
import os
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import browser_run  # noqa: E402

# The text of a page kept in a record: enough to read a heading and an error card, not a whole table.
TEXT_LIMIT = 2000
# How long a page's path, text and request count must hold still before it counts as settled.
QUIET_SECONDS = 2.0
SETTLE_TIMEOUT = 40.0
ROOT_TIMEOUT = 40.0
CLICK_TIMEOUT = 10.0
# How many more times a deep link is opened when the only thing that went wrong was the host's network changing
# under the browser. The browser shares the host's network (console.sh), and on a runner that other jobs share,
# their containers add and remove bridges while this one runs; Chromium aborts every request in flight on any such
# change with this error, which says nothing about the console.
NETWORK_CHANGED = "net::ERR_NETWORK_CHANGED"
NETWORK_CHANGED_RETRIES = 2


# ── the pipe: NUL-terminated JSON messages ────────────────────────────────────────────────────────────────────


def frame(message):
    """One DevTools message as it goes on the pipe: JSON, then a NUL byte."""
    return json.dumps(message, separators=(",", ":")).encode() + b"\0"


def split_frames(buffer):
    """The complete messages at the front of `buffer` (bytes read off the pipe so far), and what is left over: a
    read can end anywhere, mid-message, and the rest arrives with the next one. Empty frames (two NULs in a row)
    carry nothing and are dropped."""
    *complete, rest = buffer.split(b"\0")
    return [json.loads(piece) for piece in complete if piece], rest


def high_pipe():
    """An os.pipe whose two ends are numbered 10 or more and close on exec. The child gets them as 3 and 4 by dup2,
    and a pipe the parent opened as 3 or 4 itself would be dup2'd onto itself, which keeps it close-on-exec and
    so never reaches Chromium."""
    read_end, write_end = os.pipe()
    moved = []
    for descriptor in (read_end, write_end):
        moved.append(fcntl.fcntl(descriptor, fcntl.F_DUPFD_CLOEXEC, 10))
        os.close(descriptor)
    return moved[0], moved[1]


class Devtools:
    """The DevTools protocol over a pair of file descriptors: `commands` is written to, `answers` read from. A
    reader thread sorts what arrives into answers (by id) and events (in order, kept for the run)."""

    def __init__(self, commands, answers):
        self.commands = commands
        self.answers = answers
        self.condition = threading.Condition()
        self.results = {}
        self.events = []
        self.next_id = 0
        self.closed = False
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()

    def _read(self):
        buffer = b""
        while True:
            try:
                chunk = os.read(self.answers, 65536)
            except OSError:
                chunk = b""
            if not chunk:
                break
            messages, buffer = split_frames(buffer + chunk)
            with self.condition:
                for message in messages:
                    if "id" in message:
                        self.results[message["id"]] = message
                    else:
                        self.events.append(message)
                self.condition.notify_all()
        with self.condition:
            self.closed = True
            self.condition.notify_all()

    def call(self, method, params=None, session=None, timeout=30):
        """Send a command and wait for its answer; its `result`, or an error saying what the browser refused."""
        with self.condition:
            self.next_id += 1
            identifier = self.next_id
        message = {"id": identifier, "method": method, "params": params or {}}
        if session:
            message["sessionId"] = session
        os.write(self.commands, frame(message))
        deadline = time.monotonic() + timeout
        with self.condition:
            while identifier not in self.results:
                remaining = deadline - time.monotonic()
                if self.closed:
                    raise RuntimeError("the browser closed the pipe before it answered %s" % method)
                if remaining <= 0:
                    raise TimeoutError("no answer to %s in %d seconds" % (method, timeout))
                self.condition.wait(remaining)
            answer = self.results.pop(identifier)
        if "error" in answer:
            raise RuntimeError("%s: %s" % (method, answer["error"].get("message", answer["error"])))
        return answer.get("result", {})

    def mark(self):
        """A position in the event list, for `events_since` and `wait_event`."""
        with self.condition:
            return len(self.events)

    def events_since(self, position):
        with self.condition:
            return list(self.events[position:])

    def wait_event(self, method, position, timeout):
        """The first event named `method` after `position`, or None when none came in time."""
        deadline = time.monotonic() + timeout
        with self.condition:
            while True:
                for event in self.events[position:]:
                    if event.get("method") == method:
                        return event
                remaining = deadline - time.monotonic()
                if remaining <= 0 or self.closed:
                    return None
                self.condition.wait(remaining)


# ── what a request was ────────────────────────────────────────────────────────────────────────────────────────


def same_origin_path(url, origin):
    """The path of `url` when it is on `origin` (scheme, host and port), without its query, and None when it is
    anywhere else, so a request to another origin can never be mistaken for one the console made to its own."""
    parts, home = urlsplit(url), urlsplit(origin)
    if (parts.scheme, parts.netloc) != (home.scheme, home.netloc):
        return None
    return parts.path or "/"


def request_records(events, origin):
    """One record per request in `events`, in the order made: its method, URL, path on `origin` (None for another
    origin), resource type, and the status and MIME type of the response, or the error when it failed. A request
    that has no answer yet has neither."""
    records = {}
    order = []
    for event in events:
        method, params = event.get("method"), event.get("params", {})
        identifier = params.get("requestId")
        if method == "Network.requestWillBeSent":
            url = params["request"]["url"]
            if url.startswith("data:"):
                continue
            if identifier not in records:
                order.append(identifier)
            records[identifier] = {
                "method": params["request"]["method"],
                "url": url,
                "path": same_origin_path(url, origin),
                "type": params.get("type"),
                "status": None,
                "mime": None,
                "failed": None,
            }
        elif identifier in records and method == "Network.responseReceived":
            response = params["response"]
            records[identifier]["status"] = response.get("status")
            records[identifier]["mime"] = response.get("mimeType")
        elif identifier in records and method == "Network.loadingFailed":
            records[identifier]["failed"] = params.get("errorText")
    return [records[identifier] for identifier in order]


def script_errors(events):
    """The text of every uncaught script error in `events`: what a page that threw while rendering leaves behind."""
    found = []
    for event in events:
        if event.get("method") == "Runtime.exceptionThrown":
            details = event["params"]["exceptionDetails"]
            exception = details.get("exception") or {}
            found.append(exception.get("description") or details.get("text") or "an uncaught error")
    return found


# ── the steps and the cookie ──────────────────────────────────────────────────────────────────────────────────


def lost_to_a_network_change(record):
    """Whether a step's record shows a request Chromium aborted because the host's network changed, and no
    failure of any other kind: only then is opening the page again a fair retry rather than a second chance for a
    real fault."""
    failures = [request["failed"] for request in record["requests"] if request["failed"] is not None]
    navigation = record.get("navigation_error")
    if navigation is not None:
        failures.append(navigation)
    return bool(failures) and all(failure == NETWORK_CHANGED for failure in failures)


def parse_step(text):
    """`goto:/calls` as ("goto", "/calls"), `click:a.nav-item` as ("click", "a.nav-item"). Anything else is a
    mistake in the script that called this, and stops it."""
    kind, separator, argument = text.partition(":")
    if separator != ":" or kind not in ("goto", "click") or not argument:
        raise ValueError("a step is goto:<path> or click:<selector>, not %r" % text)
    if kind == "goto" and not argument.startswith("/"):
        raise ValueError("goto takes a path starting with /, not %r" % argument)
    return kind, argument


def cookie_from_jar(text, name):
    """The value of the cookie `name` in a curl cookie jar (Netscape format, tab separated, an HttpOnly cookie's
    domain written with a `#HttpOnly_` prefix), or None when it holds none."""
    for line in text.splitlines():
        line = line.strip()
        if line.startswith("#HttpOnly_"):
            line = line[len("#HttpOnly_") :]
        elif line.startswith("#") or not line:
            continue
        fields = line.split("\t")
        if len(fields) == 7 and fields[5] == name:
            return fields[6]
    return None


# ── the browser ───────────────────────────────────────────────────────────────────────────────────────────────

SNAPSHOT = """(() => {
  const base = document.querySelector('base');
  return {
    href: location.href,
    path: location.pathname,
    search: location.search,
    base: base ? base.getAttribute('href') : null,
    title: document.title,
    rendered: !!(document.getElementById('root') && document.getElementById('root').childElementCount > 0),
    text: document.body ? document.body.innerText : '',
  };
})()"""


def click_expression(selector):
    """Click the first element `selector` names and say what it was: nothing found is a result the shell script
    asserts on, not an error here."""
    return """(() => {
      const element = document.querySelector(%s);
      if (!element) return {clicked: false, href: null};
      const href = element.getAttribute('href');
      element.click();
      return {clicked: true, href: href};
    })()""" % json.dumps(selector)


class Tab:
    """One page of the browser, and the steps that act on it."""

    def __init__(self, devtools, origin):
        self.devtools = devtools
        self.origin = origin
        target = devtools.call("Target.createTarget", {"url": "about:blank"})["targetId"]
        self.session = devtools.call("Target.attachToTarget", {"targetId": target, "flatten": True})["sessionId"]
        for domain in ("Page", "Network", "Runtime"):
            self.call(domain + ".enable")

    def call(self, method, params=None, timeout=30):
        return self.devtools.call(method, params, session=self.session, timeout=timeout)

    def evaluate(self, expression):
        answer = self.call("Runtime.evaluate", {"expression": expression, "returnByValue": True})
        if "exceptionDetails" in answer:
            raise RuntimeError("the page could not run %s" % expression[:60])
        return answer["result"].get("value")

    def snapshot(self):
        return self.evaluate(SNAPSHOT)

    def wait_rendered(self):
        """The app has put something in its root: until then the page is the empty shell of index.html."""
        deadline = time.monotonic() + ROOT_TIMEOUT
        while time.monotonic() < deadline:
            if self.snapshot()["rendered"]:
                return True
            time.sleep(0.25)
        return False

    def settle(self, position):
        """Wait until the page stops changing: the same path and text, and no new request, for QUIET_SECONDS."""
        deadline = time.monotonic() + SETTLE_TIMEOUT
        last, still_since = None, time.monotonic()
        while time.monotonic() < deadline:
            current = self.snapshot()
            requests = sum(
                1 for event in self.devtools.events_since(position) if event.get("method") == "Network.requestWillBeSent"
            )
            state = (current["path"], current["text"], requests)
            now = time.monotonic()
            if state != last:
                last, still_since = state, now
            elif now - still_since >= QUIET_SECONDS:
                return True
            time.sleep(0.25)
        return False

    def record(self, step, position, extra):
        snapshot = self.snapshot()
        events = self.devtools.events_since(position)
        record = {
            "step": step,
            "location": {"href": snapshot["href"], "path": snapshot["path"], "search": snapshot["search"]},
            "base": snapshot["base"],
            "title": snapshot["title"],
            "rendered": snapshot["rendered"],
            "text": snapshot["text"][:TEXT_LIMIT],
            "errors": script_errors(events),
            "requests": request_records(events, self.origin),
        }
        record.update(extra)
        return record

    def goto(self, step, path):
        position = self.devtools.mark()
        answer = self.call("Page.navigate", {"url": self.origin + path})
        loaded = self.devtools.wait_event("Page.loadEventFired", position, 60) is not None
        rendered = self.wait_rendered()
        settled = self.settle(position)
        return self.record(
            step,
            position,
            {"navigation_error": answer.get("errorText"), "loaded": loaded, "app_rendered": rendered, "settled": settled},
        )

    def click(self, step, selector):
        position = self.devtools.mark()
        before = self.snapshot()["path"]
        found = self.evaluate(click_expression(selector))
        moved = False
        if found["clicked"]:
            deadline = time.monotonic() + CLICK_TIMEOUT
            while time.monotonic() < deadline and not moved:
                moved = self.snapshot()["path"] != before
                time.sleep(0.1)
        settled = self.settle(position)
        return self.record(
            step,
            position,
            {
                "clicked": found["clicked"],
                "clicked_href": found["href"],
                "path_before": before,
                "moved": moved,
                "settled": settled,
            },
        )


def launch(command, log):
    """Start Chromium with the two ends of the DevTools pipes as its descriptors 3 and 4. Returns the process and
    a Devtools on the parent's ends."""
    commands_read, commands_write = high_pipe()
    answers_read, answers_write = high_pipe()

    def adopt_pipes():
        os.dup2(commands_read, 3)
        os.dup2(answers_write, 4)

    process = subprocess.Popen(
        command,
        stdin=subprocess.DEVNULL,
        stdout=log,
        stderr=log,
        close_fds=False,
        preexec_fn=adopt_pipes,
    )
    os.close(commands_read)
    os.close(answers_write)
    return process, Devtools(commands_write, answers_read)


def run_session(arguments, work):
    """Open the browser, sign it in, run the steps, and return the document."""
    steps = [parse_step(text) for text in arguments.step]
    document = {"origin": arguments.origin, "steps": [], "cookie_set": None, "error": None}
    cookie = None
    if arguments.cookie_name:
        cookie = cookie_from_jar(Path(arguments.cookie_jar).read_text(), arguments.cookie_name)
        if cookie is None:
            raise RuntimeError("the cookie jar %s holds no cookie %s" % (arguments.cookie_jar, arguments.cookie_name))
    command = browser_run.chromium_command(
        arguments.chromium,
        "about:blank",
        work / "profile",
        work / "unused-tone.wav",
        [tuple(item.split("=", 1)) for item in arguments.map_host],
        None,
        extra=["--remote-debugging-pipe"],
    )
    log_path = work / "chromium.log"
    process = None
    try:
        with open(log_path, "wb") as log:
            process, devtools = launch(command, log)
            document["browser"] = devtools.call("Browser.getVersion", timeout=60).get("product")
            tab = Tab(devtools, arguments.origin)
            if cookie is not None:
                tab.call(
                    "Network.setCookie",
                    {"name": arguments.cookie_name, "value": cookie, "url": arguments.origin + "/", "httpOnly": True},
                )
                document["cookie_set"] = True
            for number, (kind, argument) in enumerate(steps, 1):
                text = "%s:%s" % (kind, argument)
                handler = tab.goto if kind == "goto" else tab.click
                record = handler(text, argument)
                # A deep link is opened again, the way a reload does, when a network change alone spoiled it. A
                # click is never repeated: the page it started from is gone, so a second one would test another thing.
                retries = 0
                while kind == "goto" and retries < NETWORK_CHANGED_RETRIES and lost_to_a_network_change(record):
                    retries += 1
                    print("STEP %d %s: the host's network changed under it, opening it again" % (number, text), flush=True)
                    record = handler(text, argument)
                record["network_changed_retries"] = retries
                document["steps"].append(record)
                print("STEP %d %s -> %s" % (number, text, document["steps"][-1]["location"]["path"]), flush=True)
            try:
                devtools.call("Browser.close", timeout=10)
            except (RuntimeError, TimeoutError):
                pass
    except Exception as error:  # the document says what stopped the run; the shell script fails on it
        document["error"] = "%s: %s" % (type(error).__name__, error)
    finally:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
    return document


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--origin", required=True, help="scheme://host:port the console is opened at")
    parser.add_argument("--step", action="append", required=True, help="goto:<path> or click:<css selector>")
    parser.add_argument("--map-host", action="append", default=[], metavar="NAME=ADDRESS")
    parser.add_argument("--cookie-jar", help="a curl cookie jar to take the session cookie from")
    parser.add_argument("--cookie-name", help="the cookie in the jar that signs the browser in")
    parser.add_argument("--chromium", default="chromium")
    parser.add_argument("--keep", help="a directory to copy Chromium's log to")
    parser.add_argument("--owner", help="UID:GID to give the files kept under --keep")
    arguments = parser.parse_args()
    if bool(arguments.cookie_jar) != bool(arguments.cookie_name):
        parser.error("--cookie-jar and --cookie-name go together")
    work = Path(tempfile.mkdtemp(prefix="console-run-"))
    try:
        document = run_session(arguments, work)
        if arguments.keep and (work / "chromium.log").exists():
            copied = Path(arguments.keep) / "chromium.log"
            shutil.copy(work / "chromium.log", copied)
            copied.chmod(0o644)
            if arguments.owner:
                user, group = arguments.owner.split(":")
                os.chown(copied, int(user), int(group))
    finally:
        shutil.rmtree(work, ignore_errors=True)
    print("RESULT %s" % json.dumps(document), flush=True)


if __name__ == "__main__":
    main()
