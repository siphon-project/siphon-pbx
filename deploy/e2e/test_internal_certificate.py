#!/usr/bin/env python3
"""deploy/siphon-sip/internal-certificate.sh: the certificate for the proxy's re-encrypted hop.

siphon-sip warns at start for every TLS listener that advertises an IP literal its `tls.certificate` has
no iPAddress subjectAltName for (siphon-sip 1.15.1, `warn_secure_listeners_advertising_ip_literals` in
`src/dispatcher/identity.rs`). The internal listener renders no `advertise` of its own, so it advertises
the global `advertised_address`, which is SIPHON_PBX_SIP_ADDRESS, or, when that address is of the other
family, the address the listener binds when it binds a concrete one (`unadvertised_host` in
`src/transport/listener_identity.rs`). So those are the addresses the certificate has to carry.

These run the script the init-sip-tls one-shot runs, against a directory of their own, and read the result
back with openssl rather than with anything the script wrote about itself.
"""

import os
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(os.path.dirname(HERE), "siphon-sip", "internal-certificate.sh")


def subject_alternative_names(certificate):
    text = subprocess.run(
        ["openssl", "x509", "-in", certificate, "-noout", "-ext", "subjectAltName"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout
    # "X509v3 Subject Alternative Name: \n    DNS:siphon-sip-internal, IP Address:192.0.2.10"
    lines = text.strip().splitlines()[1:]
    return {entry.strip() for line in lines for entry in line.split(",") if entry.strip()}


def fingerprint(certificate):
    return subprocess.run(
        ["openssl", "x509", "-in", certificate, "-noout", "-fingerprint", "-sha256"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


class InternalCertificate(unittest.TestCase):
    def setUp(self):
        # Not skipped without openssl: a skip here would pass on a machine that tested nothing.
        self.assertIsNotNone(shutil.which("openssl"), "openssl is needed to read the certificate back")
        self.directory = tempfile.mkdtemp(prefix="internal-certificate-")
        self.addCleanup(shutil.rmtree, self.directory)
        self.certificate = os.path.join(self.directory, "tls.crt")
        self.key = os.path.join(self.directory, "tls.key")

    def run_script(self, address, listen=None):
        environment = {"PATH": os.environ["PATH"], "SIPHON_PBX_SIP_ADDRESS": address}
        if listen is not None:
            environment["SIPHON_PBX_SIP_TLS_LISTEN"] = listen
        result = subprocess.run(
            ["sh", SCRIPT, self.directory], env=environment, capture_output=True, text=True
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        return result.stdout

    def write_the_old_certificate(self):
        """What init-sip-tls wrote before: no subjectAltName at all."""
        subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", self.key, "-out",
             self.certificate, "-days", "3650", "-subj", "/CN=siphon-sip-internal"],
            check=True,
            capture_output=True,
        )

    def test_the_advertised_ipv4_address_is_an_ip_address_subject_alternative_name(self):
        self.run_script("192.0.2.10")
        self.assertIn("IP Address:192.0.2.10", subject_alternative_names(self.certificate))
        self.assertTrue(os.path.getsize(self.key) > 0)

    def test_an_ipv6_address_is_carried_with_or_without_brackets(self):
        for written in ("2001:db8::10", "[2001:db8::10]"):
            with self.subTest(written=written):
                for name in (self.certificate, self.key):
                    if os.path.exists(name):
                        os.remove(name)
                self.run_script(written)
                self.assertIn("IP Address:2001:DB8:0:0:0:0:0:10", subject_alternative_names(self.certificate))

    def test_a_certificate_from_before_is_replaced_by_one_that_carries_the_address(self):
        self.write_the_old_certificate()
        before = fingerprint(self.certificate)
        # The control: the old one really does lack it, so the replacement below is not vacuous.
        self.assertFalse(
            any(name.startswith("IP Address:") for name in self.old_names_or_empty()),
            "the certificate from before already carried an address",
        )
        self.run_script("192.0.2.10")
        self.assertNotEqual(fingerprint(self.certificate), before)
        self.assertIn("IP Address:192.0.2.10", subject_alternative_names(self.certificate))

    def old_names_or_empty(self):
        result = subprocess.run(
            ["openssl", "x509", "-in", self.certificate, "-noout", "-ext", "subjectAltName"],
            capture_output=True,
            text=True,
        )
        return result.stdout.strip().splitlines()[1:] if result.returncode == 0 else []

    def test_an_unchanged_address_leaves_the_certificate_alone(self):
        self.run_script("192.0.2.10")
        before = fingerprint(self.certificate)
        with open(self.key, "rb") as handle:
            key_before = handle.read()
        output = self.run_script("192.0.2.10")
        self.assertEqual(fingerprint(self.certificate), before, output)
        with open(self.key, "rb") as handle:
            self.assertEqual(handle.read(), key_before)

    def test_a_changed_address_replaces_the_certificate(self):
        self.run_script("192.0.2.10")
        before = fingerprint(self.certificate)
        self.run_script("198.51.100.7")
        names = subject_alternative_names(self.certificate)
        self.assertNotEqual(fingerprint(self.certificate), before)
        self.assertIn("IP Address:198.51.100.7", names)
        self.assertNotIn("IP Address:192.0.2.10", names)

    def test_a_concrete_bind_is_carried_beside_the_address_and_a_wildcard_bind_is_not(self):
        # The host-namespace shape binds the hop to the internal address; that is what siphon-sip
        # advertises there when SIPHON_PBX_SIP_ADDRESS is of the other family.
        self.run_script("2001:db8::10", listen="127.0.0.1:5062")
        names = subject_alternative_names(self.certificate)
        self.assertIn("IP Address:127.0.0.1", names)
        self.assertIn("IP Address:2001:DB8:0:0:0:0:0:10", names)
        for name in (self.certificate, self.key):
            os.remove(name)
        self.run_script("192.0.2.10", listen="0.0.0.0:5061")
        self.assertEqual(
            {name for name in subject_alternative_names(self.certificate) if name.startswith("IP")},
            {"IP Address:192.0.2.10"},
        )

    def test_a_certificate_without_its_key_is_replaced(self):
        self.run_script("192.0.2.10")
        os.remove(self.key)
        self.run_script("192.0.2.10")
        self.assertTrue(os.path.getsize(self.key) > 0)
        self.assertIn("IP Address:192.0.2.10", subject_alternative_names(self.certificate))

    def test_no_address_is_refused(self):
        result = subprocess.run(
            ["sh", SCRIPT, self.directory],
            env={"PATH": os.environ["PATH"]},
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(os.path.exists(self.certificate))


if __name__ == "__main__":
    unittest.main()
