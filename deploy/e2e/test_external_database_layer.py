#!/usr/bin/env python3
"""docker-compose.external-database.yml: a node on a database it does not run starts no `postgres`.

Renders each realistic combination with `docker compose config` (nothing starts) and checks that no
service depends on `postgres`, that `postgres` is behind a profile nothing activates, that every service
which reads the database gets the supplied URL, and that without the URL nothing loads. The positive
control is the stack without the layer, which still has `postgres` and the edges the layer removes: so the
checks above are about the layer, not about a stack that never had them.

Run in CI by the `script` job, beside test_compose_layers.py, with the same skip rule for a machine
without Docker.
"""

import json
import os
import shutil
import subprocess
import unittest
from pathlib import Path

DEPLOY = Path(__file__).resolve().parent.parent
URL = "postgresql://user:pass@db.example.invalid:5432/siphon_pbx"
CREDENTIALS = "db.example.invalid:5432/siphon_pbx"

BASE = "docker-compose.yml"
LAYER = "docker-compose.external-database.yml"
TELEPHONY = "docker-compose.telephony.yml"
TELEPHONY_LAYER = "docker-compose.external-database-telephony.yml"
TLS = "docker-compose.tls.yml"
TLS_LAYER = "docker-compose.external-database-tls.yml"
REDIS = "docker-compose.redis.yml"
HOST = "docker-compose.host.yml"
TLS_HOST = "docker-compose.tls-host.yml"
VOICE = "docker-compose.voice.yml"
TEAMS = "docker-compose.teams.yml"

# The layers a node is built from, before the external-database layer is added to them.
SHAPES = {
    "plain": [BASE],
    "telephony": [BASE, TELEPHONY],
    "telephony+tls": [BASE, TELEPHONY, TLS],
    "telephony+redis": [BASE, TELEPHONY, REDIS],
    "telephony+voice": [BASE, TELEPHONY, VOICE],
    "telephony+teams": [BASE, TELEPHONY, TEAMS],
    "telephony+host": [BASE, TELEPHONY, HOST],
    "telephony+tls+host": [BASE, TELEPHONY, TLS, HOST, TLS_HOST],
    "telephony+redis+tls+host": [BASE, TELEPHONY, REDIS, TLS, HOST, TLS_HOST],
}

ENVIRONMENT = {
    "SIPHON_PBX_SIP_ADDRESS": "192.0.2.10",
    "SIPHON_PBX_PUBLIC_URL": "https://pbx.example.com",
    "SIPHON_PBX_REDIS_URL": "redis://cache.example.invalid:6379/0",
    "SIPHON_PBX_REDIS_SECRETS_DIR": "/etc/redis-secrets",
    "SIPHON_PBX_TEAMS_SBC_FQDN": "sbc.example.com",
    "SIPHON_PBX_TEAMS_CERTIFICATE_DIR": "/etc/letsencrypt/live/sbc.example.com",
}

HAVE_DOCKER = shutil.which("docker") is not None
IN_CI = os.environ.get("CI") == "true"


def with_layer(files):
    """The shape's files with the external-database layer, and its halves for the layers it adjusts."""
    extra = [LAYER]
    if TELEPHONY in files:
        extra.append(TELEPHONY_LAYER)
    if TLS in files:
        extra.append(TLS_LAYER)
    return files + extra


def render(files, supply_url=True, every_profile=True):
    """(exit status, project or None, stderr) for the files, with or without the database URL."""
    command = ["docker", "compose", "--project-directory", str(DEPLOY)]
    if every_profile:
        command += ["--profile", "*"]
    for name in files:
        command += ["-f", str(DEPLOY / name)]
    command += ["config", "--format", "json"]
    environment = {
        key: value
        for key, value in os.environ.items()
        if not key.startswith("SIPHON_PBX_") and key != "COMPOSE_FILE"
    }
    environment.update(ENVIRONMENT)
    if supply_url:
        environment["SIPHON_PBX_DATABASE_URL"] = URL
        environment["SIPHON_PBX_SIP_CREDENTIALS_DATABASE"] = CREDENTIALS
    result = subprocess.run(command, capture_output=True, text=True, env=environment, check=False)
    project = json.loads(result.stdout) if result.returncode == 0 else None
    return result.returncode, project, result.stderr


def postgres_dependants(project):
    return sorted(
        name
        for name, service in project["services"].items()
        if "postgres" in (service.get("depends_on") or {})
    )


@unittest.skipUnless(HAVE_DOCKER or IN_CI, "docker is not on this machine")
class ExternalDatabaseLayer(unittest.TestCase):
    def load(self, label, files, **options):
        status, project, stderr = render(files, **options)
        self.assertEqual(status, 0, f"{label} does not load: {stderr.strip()}")
        return project

    def test_the_stack_without_the_layer_still_has_postgres_and_the_edges(self):
        # The positive control: without it the checks below could pass on a stack that never had either.
        project = self.load("telephony", SHAPES["telephony"])
        self.assertNotIn("profiles", project["services"]["postgres"])
        dependants = postgres_dependants(project)
        for name in [
            "siphon-pbx", "init-database", "init-telephony", "brand-apply", "voice-bot-apply",
            "announcement-endpoint-apply", "recording-delivery-apply", "retention-apply",
            "operator-create", "operator-token",
        ]:
            self.assertIn(name, dependants)

    def test_no_service_depends_on_postgres_in_any_shape(self):
        for label, shape in SHAPES.items():
            project = self.load(label, with_layer(shape))
            with self.subTest(shape=label):
                self.assertEqual(postgres_dependants(project), [])
                # Dependencies other than postgres survive: the secrets still come from `init`.
                self.assertIn("init", project["services"]["siphon-pbx"]["depends_on"])

    def test_postgres_is_behind_a_profile_nothing_activates(self):
        for label, shape in SHAPES.items():
            files = with_layer(shape)
            with self.subTest(shape=label):
                project = self.load(label, files)
                self.assertEqual(project["services"]["postgres"]["profiles"], ["bundled-database"])
                # And a plain `up` (no profile named) renders without it at all.
                bare = self.load(label, files, every_profile=False)
                self.assertNotIn("postgres", bare["services"])
                self.assertIn("siphon-pbx", bare["services"])

    def test_every_service_that_reads_the_database_gets_the_supplied_url(self):
        for label, shape in SHAPES.items():
            project = self.load(label, with_layer(shape))
            readers = {
                name: service["environment"]["SIPHON_PBX_DATABASE_URL"]
                for name, service in project["services"].items()
                if "SIPHON_PBX_DATABASE_URL" in (service.get("environment") or {})
            }
            with self.subTest(shape=label):
                for name in ["siphon-pbx", "init-database", "brand-apply", "operator-create", "operator-token"]:
                    self.assertIn(name, readers)
                if TELEPHONY in shape:
                    self.assertIn("init-telephony", readers)
                if TLS in shape:
                    self.assertIn("init-proxy", readers)
                for name, value in readers.items():
                    self.assertEqual(value, URL, name)
                    self.assertNotIn("@postgres:", value, name)
                for name, service in project["services"].items():
                    for key, value in (service.get("environment") or {}).items():
                        if "DATABASE" in key and key.endswith("_URL"):
                            self.assertNotIn("@postgres:", str(value), f"{name} {key}")
                if TELEPHONY in shape:
                    environment = project["services"]["init-telephony"]["environment"]
                    self.assertEqual(environment["SIPHON_PBX_SIP_CREDENTIALS_DATABASE"], CREDENTIALS)

    def test_without_the_url_no_shape_loads_and_the_message_names_it(self):
        for label, shape in SHAPES.items():
            with self.subTest(shape=label):
                status, project, stderr = render(with_layer(shape), supply_url=False)
                self.assertNotEqual(status, 0)
                self.assertIsNone(project)
                self.assertIn("SIPHON_PBX_DATABASE_URL", stderr)
                self.assertIn("external database", stderr)

    def test_without_the_credentials_database_the_telephony_half_refuses(self):
        environment_url = {"SIPHON_PBX_DATABASE_URL": URL}
        command = ["docker", "compose", "--project-directory", str(DEPLOY), "--profile", "*"]
        for name in with_layer(SHAPES["telephony"]):
            command += ["-f", str(DEPLOY / name)]
        command += ["config", "--format", "json"]
        environment = {
            key: value for key, value in os.environ.items() if not key.startswith("SIPHON_PBX_")
        }
        environment.update(ENVIRONMENT)
        environment.update(environment_url)
        result = subprocess.run(command, capture_output=True, text=True, env=environment, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("SIPHON_PBX_SIP_CREDENTIALS_DATABASE", result.stderr)


if __name__ == "__main__":
    unittest.main()
