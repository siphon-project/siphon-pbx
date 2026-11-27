#!/usr/bin/env python3
"""A carrier's registrar, for the end-to-end test of an outbound registration.

siphon-sip is the registrant here and this is the registrar it registers to: the other way round from
``register_uac.xml``, where SIPp is a phone and siphon-sip is the registrar. Nothing in the harness
answered a REGISTER before this.

Written rather than expressed as a SIPp scenario because a registrar is a stateless request/response
role and SIPp's scenarios are linear. One registration is four REGISTERs (challenged, answered,
then the same again to clear the binding with ``Expires: 0``), the last of which siphon-sip sends
fire-and-forget and may not follow up, so a linear scenario would either block on a message that never
comes or pass without seeing the one that matters.

**It verifies the digest against the password given on the command line.** That is what makes the test
prove the feature rather than the plumbing: the password reaches siphon-sip only over siphon-pbx's
``/internal/registrants``, so a credential that did not travel, or travelled wrong, is answered 401
forever and the trunk never registers. A registrar that answered 200 to anything would pass with the
provisioning endpoint serving nonsense.

**It answers as RFC 3261 section 10.3 has a registrar answer:** a 200 lists every binding the AoR holds,
and a REGISTER with no Contact is a fetch, answered with them and changing none. A restarting siphon-sip
(1.19.2) fetches before it clears a binding its last process left, and de-registers only when the answer
lists its own Contact, so a registrar that echoed one Contact would hide exactly the decision under test.
``--semantics`` switches it to the registrar that keeps one binding per AoR.

**It is the carrier's INVITE side too, for a cluster test that asks where a call out came from.** An
INVITE is challenged, its digest verified like a REGISTER's, and one this carrier accepts the credentials of
is answered with a final refusal (``486 Busy Here``): what such a test asserts is the address the INVITE
came from, which the line logged for it names, and a refusal needs no media. Its ACK is taken in silence, as
a UAS must (an ACK is never answered).

Standard library only, like every other Python in this directory: no pip install, ever.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import secrets
import socket
import sys
import time

#: What this answers a challenged REGISTER with. One fixed nonce per process: a registrar may reuse
#: one, and a fresh nonce per challenge would only add a stale-nonce path nothing here exercises.
NONCE = secrets.token_hex(16)
#: The tag this registrar puts in its own responses, as a UAS should (RFC 3261 section 8.2.6.2).
LOCAL_TAG = secrets.token_hex(8)


def header(message: str, name: str) -> str | None:
    """The first value of `name` in `message`, or `None`. Case-insensitive, as SIP header names are."""
    pattern = re.compile(rf"^{re.escape(name)}[ \t]*:[ \t]*(.*)$", re.IGNORECASE | re.MULTILINE)
    found = pattern.search(message)
    return found.group(1).strip() if found else None


def every_header(message: str, name: str) -> list[str]:
    """Every value of `name`, in order. Via can repeat and all of them are echoed."""
    pattern = re.compile(rf"^{re.escape(name)}[ \t]*:[ \t]*(.*)$", re.IGNORECASE | re.MULTILINE)
    return [value.strip() for value in pattern.findall(message)]


def digest_parameters(authorization: str) -> dict[str, str]:
    """The parameters of a Digest ``Authorization`` header, quoted or bare."""
    parameters: dict[str, str] = {}
    for name, quoted, bare in re.findall(r'(\w+)\s*=\s*(?:"([^"]*)"|([^,\s]+))', authorization):
        parameters[name.lower()] = quoted if quoted else bare
    return parameters


def md5(text: str) -> str:
    return hashlib.md5(text.encode()).hexdigest()


def expected_response(
    parameters: dict[str, str], method: str, username: str, password: str, realm: str
) -> str:
    """What the ``response`` of a correct digest would be (RFC 7616 section 3.4)."""
    ha1 = md5(f"{username}:{realm}:{password}")
    ha2 = md5(f"{method}:{parameters.get('uri', '')}")
    qop = parameters.get("qop")
    if qop:
        return md5(
            f"{ha1}:{parameters.get('nonce', '')}:{parameters.get('nc', '')}:"
            f"{parameters.get('cnonce', '')}:{qop}:{ha2}"
        )
    return md5(f"{ha1}:{parameters.get('nonce', '')}:{ha2}")


def verdict(
    message: str, method: str, username: str, password: str, realm: str
) -> tuple[str, dict[str, str]]:
    """Whether the request's credentials are the ones this registrar expects.

    ``none`` for no ``Authorization`` at all, which is the first REGISTER of every registration and not
    a failure. ``unsupported`` rather than ``bad`` for an algorithm this does not implement, so a test
    failure says which of the two it is instead of blaming the password.
    """
    authorization = header(message, "Authorization")
    if authorization is None:
        return "none", {}
    parameters = digest_parameters(authorization)
    algorithm = parameters.get("algorithm", "MD5").upper()
    if algorithm not in {"MD5", "MD5-SESS"}:
        return "unsupported", parameters
    if parameters.get("username") != username:
        return "bad", parameters
    expected = expected_response(parameters, method, username, password, realm)
    if parameters.get("response", "").lower() != expected.lower():
        return "bad", parameters
    return "ok", parameters


#: What an INVITE whose credentials this carrier accepts is answered with.
INVITE_FINAL = "486 Busy Here"


def invite_status(message: str, username: str, password: str, realm: str) -> tuple[str, str]:
    """The final status an INVITE is answered with, and the verdict on its credentials: a challenge for
    none, a refusal for wrong ones, and [`INVITE_FINAL`] for the right ones."""
    state, _ = verdict(message, "INVITE", username, password, realm)
    if state == "ok":
        return INVITE_FINAL, state
    if state == "none":
        return "401 Unauthorized", state
    return "403 Forbidden", state


def granted_expires(message: str) -> int:
    """How long the registrant asked its binding to last. ``Expires: 0`` clears it."""
    expires = header(message, "Expires")
    if expires is not None:
        try:
            return int(expires.strip())
        except ValueError:
            pass
    contact = header(message, "Contact") or ""
    found = re.search(r";\s*expires\s*=\s*(\d+)", contact, re.IGNORECASE)
    return int(found.group(1)) if found else 3600


def response(
    message: str,
    status: str,
    extra: list[str],
    expires: int | None,
    held: list[dict[str, object]] | None = None,
) -> bytes:
    """A response echoing the request's own dialog headers, as a registrar must.

    `held` is every binding the address-of-record has once the request is applied, each listed as a Contact
    with its own remaining lifetime (RFC 3261 section 10.3 step 8): a 200 enumerates them all, not only the
    one the request named, and that list is what a registrant reads to tell whether its own Contact is still
    bound. `expires` is the top-level Expires a REGISTER is granted; a fetch is answered without one.
    """
    lines = [f"SIP/2.0 {status}"]
    lines += [f"Via: {value}" for value in every_header(message, "Via")]
    lines.append(f"From: {header(message, 'From') or ''}")
    to = header(message, "To") or ""
    lines.append(f"To: {to}" if ";tag=" in to else f"To: {to};tag={LOCAL_TAG}")
    lines.append(f"Call-ID: {header(message, 'Call-ID') or ''}")
    lines.append(f"CSeq: {header(message, 'CSeq') or ''}")
    for binding in held or []:
        lines.append(f"Contact: <{binding['contact']}>;expires={binding['expires_in']}")
    if expires is not None:
        lines.append(f"Expires: {expires}")
    lines += extra
    lines.append("Server: siphon-pbx-e2e-registrar")
    lines.append("Content-Length: 0")
    return ("\r\n".join(lines) + "\r\n\r\n").encode()


def is_fetch(message: str) -> bool:
    """Whether a REGISTER is the query of RFC 3261 section 10.2.3: no Contact, so it changes no binding and
    is answered with the bindings held."""
    return header(message, "Contact") is None


def listed(held: list[dict[str, object]]) -> str:
    """The Contacts a fetch was answered with, for the log line: comma-separated, or ``-`` for none."""
    return ",".join(str(binding["contact"]) for binding in held) or "-"


def replaces(path: str | None) -> bool:
    """Whether this registrar keeps one binding per address-of-record right now, read from `path` on every
    REGISTER so a test can switch it mid-run: ``replace`` in the file for one, anything else or no file for
    the RFC 3261 behaviour of keeping every Contact."""
    if not path:
        return False
    try:
        with open(path, encoding="utf-8") as semantics:
            return semantics.read().strip() == "replace"
    except FileNotFoundError:
        return False


def contact_uri(message: str) -> str:
    """The Contact's URI, without its parameters, which is what names a binding (RFC 3261 section 10.3)."""
    contact = header(message, "Contact") or ""
    bracketed = re.search(r"<([^>]*)>", contact)
    return (bracketed.group(1) if bracketed else contact.split(";", 1)[0]).strip()


def top_via_sent_by(message: str) -> str:
    """The sent-by (host and port) of the topmost Via: where the sender says responses should go, which is
    what a registrant that advertises an address is judged on. Empty when there is no Via."""
    via = header(message, "Via") or ""
    found = re.match(r"SIP/2\.0/[A-Za-z]+\s+([^;\s,]+)", via)
    return found.group(1) if found else ""


class Bindings:
    """The contacts this registrar holds for its one address-of-record, each until it expires.

    What a carrier holds is the thing the cluster test is about: a trunk registered from one node has one
    contact here, and a trunk registered from two has two. A binding that nobody refreshes lapses, as a
    real registrar's does, so a node that died without de-registering stops counting once its lifetime
    is over instead of for ever.

    With `replace`, the registrar that keeps one binding per address-of-record: a REGISTER from any Contact
    takes the place of the one held, and an ``Expires: 0`` clears the AoR's binding whichever Contact it
    names. That second half is the hazard a restarting node's clean-up must not walk into: a blind
    de-REGISTER from an ex-owner clears the live owner.
    """

    def __init__(self) -> None:
        self.held: dict[str, tuple[float, str]] = {}

    def apply(self, contact: str, expires: int, source: str, now: float, replace: bool = False) -> None:
        if replace:
            self.held.clear()
        if expires == 0:
            self.held.pop(contact, None)
        else:
            self.held[contact] = (now + expires, source)

    def live(self, now: float) -> list[dict[str, object]]:
        for contact in [contact for contact, (until, _) in self.held.items() if until <= now]:
            del self.held[contact]
        return [
            {"contact": contact, "source": source, "expires_in": round(until - now)}
            for contact, (until, source) in sorted(self.held.items())
        ]


def write_state(path: str, bindings: list[dict[str, object]]) -> None:
    """The live bindings as JSON at `path`, replaced whole so a reader never sees half of it."""
    partial = f"{path}.partial"
    with open(partial, "w", encoding="utf-8") as state:
        json.dump({"bindings": bindings}, state)
    os.replace(partial, path)


def say(*parts: str) -> None:
    """One line of what happened, for the shell to assert on through `docker logs`."""
    print(" ".join(parts), flush=True)


def serve(arguments: argparse.Namespace) -> None:
    listener = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((arguments.host, arguments.port))
    listener.settimeout(0.5)
    say(f"the registrar is listening on {arguments.host}:{arguments.port}")
    bindings = Bindings()
    deadline = time.monotonic() + arguments.seconds
    while time.monotonic() < deadline:
        if arguments.state:
            write_state(arguments.state, bindings.live(time.monotonic()))
        try:
            datagram, source = listener.recvfrom(65535)
        except socket.timeout:
            continue
        message = datagram.decode("utf-8", "replace")
        request = message.split("\r\n", 1)[0]
        method = request.split(" ", 1)[0].upper()
        if method == "OPTIONS":
            # A health probe, answered so a probing peer never reads this registrar as down.
            listener.sendto(response(message, "200 OK", [], None), source)
            continue
        if method == "ACK":
            # The end of an INVITE's transaction: never answered.
            continue
        if method == "INVITE":
            status, state = invite_status(
                message, arguments.username, arguments.password, arguments.realm
            )
            say(
                "invite",
                f"status={status.split(' ', 1)[0]}",
                f"digest={state}",
                f"uri={request.split(' ')[1] if ' ' in request else ''}",
                f"call_id={header(message, 'Call-ID') or ''}",
                # Last, as on a REGISTER's line: which node sent it, in a cluster test.
                f"source={source[0]}",
            )
            extra = (
                [
                    f'WWW-Authenticate: Digest realm="{arguments.realm}", nonce="{NONCE}", '
                    'algorithm=MD5, qop="auth"'
                ]
                if state == "none"
                else []
            )
            listener.sendto(response(message, status, extra, None), source)
            continue
        if method != "REGISTER":
            say(f"other method={method}")
            listener.sendto(response(message, "405 Method Not Allowed", [], None), source)
            continue

        state, parameters = verdict(
            message, method, arguments.username, arguments.password, arguments.realm
        )
        challenge = (
            f'WWW-Authenticate: Digest realm="{arguments.realm}", nonce="{NONCE}", '
            'algorithm=MD5, qop="auth"'
        )
        if is_fetch(message):
            # A query (RFC 3261 section 10.2.3): authenticated like any REGISTER, answered with every binding
            # held and changing none. Its own line, never a `register` one, so nothing counting registrations
            # or de-registrations counts it; `listed` is what it was answered with, `-` when challenged.
            held = bindings.live(time.monotonic()) if state == "ok" else []
            say(
                "fetch",
                f"aor={header(message, 'To') or ''}",
                f"digest={state}",
                f"username={parameters.get('username', '')}",
                f"call_id={header(message, 'Call-ID') or ''}",
                f"cseq={header(message, 'CSeq') or ''}",
                f"source={source[0]}",
                f"listed={listed(held) if state == 'ok' else '-'}",
            )
            if state == "ok":
                listener.sendto(response(message, "200 OK", [], None, held), source)
                continue
            if state in {"bad", "unsupported"}:
                say("refused", f"reason={state}")
            listener.sendto(response(message, "401 Unauthorized", [challenge], None), source)
            continue

        expires = granted_expires(message)
        say(
            "register",
            f"aor={header(message, 'To') or ''}",
            f"expires={expires}",
            f"digest={state}",
            f"username={parameters.get('username', '')}",
            f"call_id={header(message, 'Call-ID') or ''}",
            f"cseq={header(message, 'CSeq') or ''}",
            # Which node sent it, in a cluster test.
            f"source={source[0]}",
            # What the registrant says it is reachable at: its Via sent-by and its Contact URI.
            f"via={top_via_sent_by(message)}",
            f"contact={contact_uri(message)}",
            # Last, because it is the one value with spaces in it: what the PBX called itself, which
            # is the deployment's brand.
            f"user_agent={header(message, 'User-Agent') or ''}",
        )
        if state == "ok":
            # Accepted. One line per granted binding, so the shell can count them: two would mean the
            # trunk is registered twice, which is what a static entry left beside the polled source does.
            # The source last: it is what says which node registered, which a cluster test reads.
            say(
                "accepted",
                f"aor={header(message, 'To') or ''}",
                f"expires={expires}",
                f"source={source[0]}",
            )
            now = time.monotonic()
            bindings.apply(
                contact_uri(message), expires, source[0], now, replace=replaces(arguments.semantics)
            )
            listener.sendto(response(message, "200 OK", [], expires, bindings.live(now)), source)
            continue
        if state in {"bad", "unsupported"}:
            say("refused", f"reason={state}")
        listener.sendto(response(message, "401 Unauthorized", [challenge], None), source)
    say("the registrar is done")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--realm", required=True, help="the realm this registrar challenges with")
    parser.add_argument("--username", required=True, help="the digest username it expects")
    parser.add_argument("--password", required=True, help="the password it verifies the digest against")
    parser.add_argument(
        "--state",
        help="keep the live bindings, as JSON, in this file: which contacts the carrier holds right now",
    )
    parser.add_argument(
        "--semantics",
        help="a file read on every REGISTER: `replace` in it keeps one binding per address-of-record (a "
        "REGISTER replaces it, an Expires 0 clears it whatever Contact it names); absent or anything else "
        "keeps every Contact, as RFC 3261 section 10.3 does",
    )
    parser.add_argument(
        "--seconds",
        type=float,
        default=180.0,
        help="stop after this long, so a failing run cannot hold the job open",
    )
    serve(parser.parse_args())
    return 0


if __name__ == "__main__":
    sys.exit(main())
