#!/usr/bin/env python3
"""The compose layers in deploy/: every combination a deployment may name loads, and means what it says.

These run `docker compose config`, which resolves the layers exactly as `up` would and starts nothing, so
they need Docker's compose plugin and no running daemon state. Two faults of this shape have reached a
deployment before any test saw them, because the end-to-end runs only ever compose one fixed stack:

- the host-namespace layer named a service only the voice layer defines, so a host-namespace stack
  WITHOUT the voice layer did not load at all ("has neither an image nor a build context");
- a one-shot that reaches the database by name was left on the project's bridge in the host-namespace
  shape, where the database is on the host's namespace and that name resolves to nothing.

Run in CI by the `script` job, where Docker is always present. Outside CI a machine without Docker skips
them and says so; in CI a missing Docker is a failure, so the suite cannot pass by never running.
"""

import json
import os
import shutil
import subprocess
import unittest
from pathlib import Path

DEPLOY = Path(__file__).resolve().parent.parent

BASE = ["docker-compose.yml", "docker-compose.telephony.yml"]
TLS = ["docker-compose.tls.yml"]
VOICE = ["docker-compose.voice.yml"]
HOST = ["docker-compose.host.yml"]
TLS_HOST = ["docker-compose.tls-host.yml"]
VOICE_HOST = ["docker-compose.voice-host.yml"]

# Every combination the layers' own headers document, in the order they document.
PUBLISHED = {
    "telephony": BASE,
    "telephony+tls": BASE + TLS,
    "telephony+voice": BASE + VOICE,
    "telephony+voice+tls": BASE + VOICE + TLS,
}
HOST_NAMESPACE = {
    "telephony+host": BASE + HOST,
    "telephony+tls+host": BASE + TLS + HOST + TLS_HOST,
    "telephony+voice+host": BASE + VOICE + HOST + VOICE_HOST,
    "telephony+voice+tls+host": BASE + VOICE + TLS + HOST + TLS_HOST + VOICE_HOST,
}

HAVE_DOCKER = shutil.which("docker") is not None
IN_CI = os.environ.get("CI") == "true"


def config(files):
    """The project those layers resolve to, every profile included, or the error compose gave."""
    command = ["docker", "compose", "--project-directory", str(DEPLOY), "--profile", "*"]
    for name in files:
        command += ["-f", str(DEPLOY / name)]
    command += ["config", "--format", "json"]
    environment = dict(os.environ)
    # The two variables the layers refuse to load without. Documentation values: nothing starts.
    environment["SIPHON_PBX_SIP_ADDRESS"] = "192.0.2.10"
    environment["SIPHON_PBX_PUBLIC_URL"] = "https://pbx.example.com"
    # So the voice-runtime's build context is not resolved against a variable the caller happens to set.
    environment.pop("COMPOSE_FILE", None)
    result = subprocess.run(
        command, capture_output=True, text=True, env=environment, check=False
    )
    return result.returncode, result.stdout, result.stderr


def database_clients(project):
    """The services that reach Postgres by its service name."""
    clients = []
    for name, service in project["services"].items():
        environment = service.get("environment") or {}
        if any("@postgres:" in str(value) for value in environment.values()):
            clients.append(name)
    return clients


def mapped_names(service):
    """The names `extra_hosts` maps for a service, however compose chose to render them."""
    hosts = service.get("extra_hosts") or []
    if isinstance(hosts, dict):
        return set(hosts)
    names = set()
    for entry in hosts:
        separator = "=" if "=" in entry else ":"
        names.add(entry.split(separator, 1)[0])
    return names


@unittest.skipUnless(HAVE_DOCKER or IN_CI, "docker is not on this machine")
class Layers(unittest.TestCase):
    def load(self, label, files):
        status, stdout, stderr = config(files)
        self.assertEqual(status, 0, f"{label} does not load: {stderr.strip()}")
        return json.loads(stdout)

    def test_every_documented_combination_loads(self):
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            with self.subTest(layers=label):
                self.load(label, files)

    def test_the_host_namespace_layer_loads_without_the_voice_layer(self):
        project = self.load("telephony+host", BASE + HOST)
        self.assertNotIn("voice-runtime", project["services"])
        # And it is the host-namespace shape, not a stack that loaded by leaving the layer out.
        self.assertEqual(project["services"]["siphon-sip"].get("network_mode"), "host")

    def test_the_voice_runtime_joins_the_host_namespace_when_both_layers_are_named(self):
        project = self.load("telephony+voice+host", BASE + VOICE + HOST + VOICE_HOST)
        self.assertEqual(project["services"]["voice-runtime"].get("network_mode"), "host")

    def test_the_voice_runtime_joins_the_telephony_namespace_without_the_host_layer(self):
        # The positive control for the one above: the override comes from the host layer pair, so a
        # stack without it keeps the runtime beside the engine in the pause container's namespace.
        project = self.load("telephony+voice", BASE + VOICE)
        self.assertEqual(
            project["services"]["voice-runtime"].get("network_mode"),
            "service:telephony-net",
        )

    def test_every_database_client_resolves_the_database_in_the_host_namespace(self):
        for label, files in HOST_NAMESPACE.items():
            project = self.load(label, files)
            clients = database_clients(project)
            # brand-apply and voice-bot-apply are profiled out of `up`, and are exactly the clients a check
            # that forgot the profiles would never see, so say they were looked at.
            self.assertIn("brand-apply", clients, label)
            self.assertIn("voice-bot-apply", clients, label)
            for name in clients:
                service = project["services"][name]
                with self.subTest(layers=label, service=name):
                    self.assertEqual(service.get("network_mode"), "host")
                    self.assertIn("postgres", mapped_names(service))

    def test_every_database_client_shares_a_network_with_the_database_when_published(self):
        # The control for the one above: in the published-port shape nothing maps the name, because the
        # project's own network resolves it, and Docker refuses a mapping for a container that joins
        # another's namespace. So the check above is about the host shape, not a rule that held anyway.
        project = self.load("telephony", BASE)
        self.assertNotIn("postgres", mapped_names(project["services"]["brand-apply"]))
        self.assertNotEqual(project["services"]["brand-apply"].get("network_mode"), "host")
        self.assertNotIn("postgres", mapped_names(project["services"]["voice-bot-apply"]))
        self.assertNotEqual(project["services"]["voice-bot-apply"].get("network_mode"), "host")


if __name__ == "__main__":
    unittest.main()
