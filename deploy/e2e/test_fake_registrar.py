#!/usr/bin/env python3
"""The end-to-end registrar's digest check, which the outbound-registration test rests on.

If this accepted anything, the end-to-end test would pass with siphon-pbx serving siphon-sip a wrong
password, or none: the trunk would register, the product's registration state would read "registered",
and nothing would have been proven about the credential travelling. So the check is tested both ways
here, a correct response accepted beside a wrong one refused.
"""

import hashlib
import unittest

import fake_registrar


def digest(
    method: str,
    uri: str,
    username: str,
    password: str,
    realm: str,
    nonce: str,
    qop: str | None = None,
    nonce_count: str = "00000001",
    client_nonce: str = "0a4f113b",
) -> str:
    """What a correct client computes (RFC 7616 section 3.4), written out independently of the module."""

    def md5(text: str) -> str:
        return hashlib.md5(text.encode()).hexdigest()

    ha1 = md5(f"{username}:{realm}:{password}")
    ha2 = md5(f"{method}:{uri}")
    if qop:
        return md5(f"{ha1}:{nonce}:{nonce_count}:{client_nonce}:{qop}:{ha2}")
    return md5(f"{ha1}:{nonce}:{ha2}")


def register(authorization: str | None = None, expires: str = "3600") -> str:
    lines = [
        "REGISTER sip:carrier.example:5092 SIP/2.0",
        "Via: SIP/2.0/UDP 127.0.0.1:5060;branch=z9hG4bK0001",
        "From: <sip:office-pbx@carrier.example>;tag=1234",
        "To: <sip:office-pbx@carrier.example>",
        "Call-ID: registration-1@127.0.0.1",
        "CSeq: 1 REGISTER",
        "Contact: <sip:office-pbx@127.0.0.1:5060>",
        f"Expires: {expires}",
    ]
    if authorization is not None:
        lines.append(f"Authorization: {authorization}")
    lines.append("Content-Length: 0")
    return "\r\n".join(lines) + "\r\n\r\n"


REALM = "carrier.example"
USERNAME = "office-pbx"
PASSWORD = "the carrier's shared secret"
NONCE = "abc123def456"
URI = "sip:carrier.example:5092"


def authorization(response: str, qop: str | None = None, username: str = USERNAME) -> str:
    parts = [
        f'username="{username}"',
        f'realm="{REALM}"',
        f'uri="{URI}"',
        f'nonce="{NONCE}"',
        f'response="{response}"',
        "algorithm=MD5",
    ]
    if qop:
        parts += [f"qop={qop}", "nc=00000001", 'cnonce="0a4f113b"']
    return "Digest " + ", ".join(parts)


class TheDigestCheck(unittest.TestCase):
    def verdict(self, message: str) -> str:
        state, _ = fake_registrar.verdict(message, "REGISTER", USERNAME, PASSWORD, REALM)
        return state

    def test_a_correct_response_is_accepted_with_and_without_qop(self):
        for qop in (None, "auth"):
            response = digest("REGISTER", URI, USERNAME, PASSWORD, REALM, NONCE, qop)
            self.assertEqual(self.verdict(register(authorization(response, qop))), "ok", f"qop={qop}")

    def test_the_wrong_password_is_refused(self):
        # The one that matters: this is what a password that never reached siphon-sip looks like on the
        # wire, and the whole end-to-end test turns on it not being accepted.
        response = digest("REGISTER", URI, USERNAME, "not the password", REALM, NONCE, "auth")
        self.assertEqual(self.verdict(register(authorization(response, "auth"))), "bad")

    def test_another_trunks_username_is_refused(self):
        response = digest("REGISTER", URI, "somebody-else", PASSWORD, REALM, NONCE, "auth")
        self.assertEqual(
            self.verdict(register(authorization(response, "auth", "somebody-else"))), "bad"
        )

    def test_a_digest_over_another_nonce_is_refused(self):
        # A replay of a response computed for some other challenge.
        response = digest("REGISTER", URI, USERNAME, PASSWORD, REALM, "some-other-nonce", "auth")
        self.assertEqual(self.verdict(register(authorization(response, "auth"))), "bad")

    def test_no_credentials_at_all_is_not_a_failure(self):
        # The first REGISTER of every registration carries none; it is challenged, not refused.
        self.assertEqual(self.verdict(register()), "none")

    def test_an_algorithm_this_registrar_does_not_implement_says_so(self):
        # Distinguished from a wrong password, so a failing run does not send anyone hunting the wrong
        # fault. This registrar offers MD5 only.
        response = digest("REGISTER", URI, USERNAME, PASSWORD, REALM, NONCE, "auth")
        header = authorization(response, "auth").replace("algorithm=MD5", "algorithm=SHA-256")
        self.assertEqual(self.verdict(register(header)), "unsupported")


class WhatItReadsOffTheWire(unittest.TestCase):
    def test_the_binding_lifetime_comes_from_the_expires_header_or_the_contact(self):
        self.assertEqual(fake_registrar.granted_expires(register(expires="600")), 600)
        self.assertEqual(fake_registrar.granted_expires(register(expires="0")), 0)
        without = register().replace("Expires: 3600\r\n", "")
        self.assertEqual(fake_registrar.granted_expires(without), 3600, "the default")
        on_contact = without.replace(
            "Contact: <sip:office-pbx@127.0.0.1:5060>",
            "Contact: <sip:office-pbx@127.0.0.1:5060>;expires=120",
        )
        self.assertEqual(fake_registrar.granted_expires(on_contact), 120)

    def test_a_response_echoes_the_dialog_headers_a_registrant_matches_on(self):
        answer = fake_registrar.response(register(), "200 OK", [], 600).decode()
        self.assertTrue(answer.startswith("SIP/2.0 200 OK\r\n"))
        self.assertIn("Via: SIP/2.0/UDP 127.0.0.1:5060;branch=z9hG4bK0001", answer)
        self.assertIn("Call-ID: registration-1@127.0.0.1", answer)
        self.assertIn("CSeq: 1 REGISTER", answer)
        self.assertIn("Expires: 600", answer)
        self.assertIn(";expires=600", answer, "the granted lifetime on the Contact")
        # A UAS adds its own tag to a final response (RFC 3261 section 8.2.6.2).
        self.assertRegex(answer, r"To: <sip:office-pbx@carrier\.example>;tag=[0-9a-f]+")

    def test_a_header_name_is_matched_whatever_its_case(self):
        message = register().replace("Call-ID:", "call-id:")
        self.assertEqual(fake_registrar.header(message, "Call-ID"), "registration-1@127.0.0.1")


class WhatARegistrantSaysItIs(unittest.TestCase):
    def test_the_via_sent_by_is_the_host_and_port_without_parameters(self):
        self.assertEqual(fake_registrar.top_via_sent_by(register()), "127.0.0.1:5060")

    def test_the_topmost_via_is_the_one_read_and_a_missing_via_is_empty(self):
        message = register().replace(
            "Via:", "Via: SIP/2.0/TCP 203.0.113.50:5060;branch=z9hG4bK0002\r\nVia:", 1
        )
        self.assertEqual(fake_registrar.top_via_sent_by(message), "203.0.113.50:5060")
        self.assertEqual(fake_registrar.top_via_sent_by("REGISTER sip:x SIP/2.0\r\n\r\n"), "")

    def test_a_wildcard_sent_by_is_reported_as_it_is_not_replaced(self):
        message = register().replace("127.0.0.1:5060;branch", "0.0.0.0:5060;branch", 1)
        self.assertEqual(fake_registrar.top_via_sent_by(message), "0.0.0.0:5060")


class BindingsTest(unittest.TestCase):
    """The binding table the cluster test reads to say how many contacts a carrier holds for a trunk."""

    def test_a_contact_is_held_until_cleared_or_until_it_lapses(self):
        bindings = fake_registrar.Bindings()
        bindings.apply("sip:trunk@127.0.1.1:5060", 60, "127.0.1.1", now=0.0)
        bindings.apply("sip:trunk@127.0.2.1:5060", 600, "127.0.2.1", now=0.0)
        self.assertEqual(
            [entry["source"] for entry in bindings.live(now=10.0)], ["127.0.1.1", "127.0.2.1"]
        )
        # Cleared with Expires 0, the way a node lets go of a trunk.
        bindings.apply("sip:trunk@127.0.2.1:5060", 0, "127.0.2.1", now=20.0)
        self.assertEqual([entry["source"] for entry in bindings.live(now=20.0)], ["127.0.1.1"])
        # Never refreshed, the way a node that died leaves it: gone once its lifetime is over.
        self.assertEqual(bindings.live(now=61.0), [])

    def test_a_refresh_from_the_same_contact_is_one_binding_not_two(self):
        bindings = fake_registrar.Bindings()
        bindings.apply("sip:trunk@127.0.1.1:5060", 60, "127.0.1.1", now=0.0)
        bindings.apply("sip:trunk@127.0.1.1:5060", 60, "127.0.1.1", now=30.0)
        self.assertEqual(len(bindings.live(now=70.0)), 1)

    def test_the_contact_is_named_by_its_uri_without_parameters(self):
        self.assertEqual(
            fake_registrar.contact_uri(register()), "sip:office-pbx@127.0.0.1:5060"
        )
        bare = register().replace(
            "Contact: <sip:office-pbx@127.0.0.1:5060>", "Contact: sip:other@127.0.0.1;expires=60"
        )
        self.assertEqual(fake_registrar.contact_uri(bare), "sip:other@127.0.0.1")


def invite(authorization: str | None = None) -> str:
    lines = [
        "INVITE sip:+15550188@carrier.example:5092 SIP/2.0",
        "Via: SIP/2.0/UDP 127.0.0.1:5060;branch=z9hG4bK0002",
        "From: <sip:office-pbx@carrier.example>;tag=5678",
        "To: <sip:+15550188@carrier.example>",
        "Call-ID: call-out-1@127.0.0.1",
        "CSeq: 1 INVITE",
    ]
    if authorization is not None:
        lines.append(f"Authorization: {authorization}")
    lines.append("Content-Length: 0")
    return "\r\n".join(lines) + "\r\n\r\n"


class AnInvite(unittest.TestCase):
    def test_an_invite_without_credentials_is_challenged(self):
        self.assertEqual(
            fake_registrar.invite_status(invite(), USERNAME, PASSWORD, REALM),
            ("401 Unauthorized", "none"),
        )

    def test_an_invite_with_the_right_credentials_is_refused_finally_and_one_with_wrong_ones_forbidden(self):
        right = digest("INVITE", URI, USERNAME, PASSWORD, REALM, NONCE, qop="auth")
        self.assertEqual(
            fake_registrar.invite_status(
                invite(authorization(right, qop="auth")), USERNAME, PASSWORD, REALM
            ),
            (fake_registrar.INVITE_FINAL, "ok"),
        )
        # The digest is over the INVITE method: the same response computed for a REGISTER is wrong here.
        over_register = digest("REGISTER", URI, USERNAME, PASSWORD, REALM, NONCE, qop="auth")
        self.assertEqual(
            fake_registrar.invite_status(
                invite(authorization(over_register, qop="auth")), USERNAME, PASSWORD, REALM
            ),
            ("403 Forbidden", "bad"),
        )


if __name__ == "__main__":
    unittest.main()
