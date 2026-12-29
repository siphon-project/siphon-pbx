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
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import image_override  # noqa: E402  (beside this file, so the path is set first)

DEPLOY = Path(__file__).resolve().parent.parent

BASE = ["docker-compose.yml", "docker-compose.telephony.yml"]
TLS = ["docker-compose.tls.yml"]
# The layers that build the image from this checkout. The base files name the published image and carry no
# build section; every end-to-end run adds these, so what it starts is what it built.
BUILD = ["docker-compose.build.yml", "docker-compose.telephony.build.yml"]
TLS_BUILD = ["docker-compose.tls.build.yml"]


def with_builds(files):
    """The layers plus the build layer of each that has one."""
    return files + BUILD + (TLS_BUILD if "docker-compose.tls.yml" in files else [])
VOICE = ["docker-compose.voice.yml"]
HOST = ["docker-compose.host.yml"]
TLS_HOST = ["docker-compose.tls-host.yml"]
# The host shape's TLS hop render on the network shape (end-to-end runs only; see the files).
HOST_RENDER = ["e2e/docker-compose.host-render.yml"]
HOST_RENDER_PROXY = ["e2e/docker-compose.host-render-proxy.yml"]
VOICE_HOST = ["docker-compose.voice-host.yml"]
TEAMS = ["docker-compose.teams.yml"]
WHATSAPP = ["docker-compose.whatsapp.yml"]
ARNACON = ["docker-compose.arnacon.yml"]
CDR = ["docker-compose.cdr.yml"]
KERNEL_FIREWALL = ["docker-compose.kernel-firewall.yml"]
TURN = ["docker-compose.turn.yml"]
TURN_HOST = ["docker-compose.turn-host.yml"]
TURNS = ["docker-compose.turns.yml"]
TURNS_HOST = ["docker-compose.turns-host.yml"]
TURNS_ONLY = ["docker-compose.turns-only.yml"]
TURNS_ONLY_HOST = ["docker-compose.turns-only-host.yml"]

# Every combination the layers' own headers document, in the order they document.
PUBLISHED = {
    "telephony": BASE,
    "telephony+tls": BASE + TLS,
    "telephony+voice": BASE + VOICE,
    "telephony+voice+tls": BASE + VOICE + TLS,
    "telephony+teams": BASE + TEAMS,
    "telephony+teams+tls": BASE + TEAMS + TLS,
    "telephony+tls+whatsapp": BASE + TLS + WHATSAPP,
    "telephony+arnacon": BASE + ARNACON,
    "telephony+arnacon+tls": BASE + ARNACON + TLS,
    "telephony+turn": BASE + TURN,
    "telephony+tls+turn": BASE + TLS + TURN,
    "telephony+tls+turn+turns": BASE + TLS + TURN + TURNS,
    "telephony+tls+turns-only": BASE + TLS + TURNS_ONLY,
    "telephony+kernel-firewall": BASE + KERNEL_FIREWALL,
}
HOST_NAMESPACE = {
    "telephony+host": BASE + HOST,
    "telephony+tls+host": BASE + TLS + HOST + TLS_HOST,
    "telephony+voice+host": BASE + VOICE + HOST + VOICE_HOST,
    "telephony+voice+tls+host": BASE + VOICE + TLS + HOST + TLS_HOST + VOICE_HOST,
    "telephony+teams+host": BASE + TEAMS + HOST,
    "telephony+tls+whatsapp+host": BASE + TLS + WHATSAPP + HOST + TLS_HOST,
    "telephony+arnacon+tls+host": BASE + ARNACON + TLS + HOST + TLS_HOST,
    "telephony+turn+host": BASE + HOST + TURN + TURN_HOST,
    "telephony+tls+turn+turns+host": BASE + TLS + HOST + TLS_HOST + TURN + TURN_HOST + TURNS + TURNS_HOST,
    "telephony+tls+turns-only+host": BASE + TLS + HOST + TLS_HOST + TURNS_ONLY + TURNS_ONLY_HOST,
    "telephony+host+kernel-firewall": BASE + HOST + KERNEL_FIREWALL,
}

TEAMS_VARIABLES = [
    "SIPHON_PBX_TEAMS_SBC_FQDN",
    "SIPHON_PBX_TEAMS_CERTIFICATE_DIR",
    "SIPHON_PBX_TEAMS_PORT",
    "SIPHON_PBX_TEAMS_SIGNALLING_NETWORKS",
    "SIPHON_PBX_TEAMS_PROXIES",
    "SIPHON_PBX_TEAMS_BIND",
]
WHATSAPP_VARIABLES = [
    "SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS",
    "SIPHON_PBX_WHATSAPP_PROXY",
]
# Documentation values for the Teams layer, which refuses to load without the first two.
TEAMS_CERTIFICATE_DIR = "/etc/letsencrypt/live/sbc.example.com"

# The variables the layers refuse to load without. Documentation values: nothing starts. The last two are
# the Teams layer's, which every other layer reads neither of.
LAYER_ENVIRONMENT = {
    "SIPHON_PBX_SIP_ADDRESS": "192.0.2.10",
    "SIPHON_PBX_PUBLIC_URL": "https://pbx.example.com",
    "SIPHON_PBX_TEAMS_SBC_FQDN": "sbc.example.com",
    "SIPHON_PBX_TEAMS_CERTIFICATE_DIR": TEAMS_CERTIFICATE_DIR,
    "SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS": "192.0.2.0/24,2001:db8::/32",
    # The Arnacon layer's. siphon-pbx reads it from the base file in every shape, so it being set is also
    # what shows init-telephony is told it only by that layer.
    "SIPHON_PBX_ARNACON_DOMAIN": "apps.example.com",
}

HAVE_DOCKER = shutil.which("docker") is not None
IN_CI = os.environ.get("CI") == "true"


def config(files, extra=None):
    """The project those layers resolve to, every profile included, or the error compose gave.

    `extra` is more environment for the one call, for a layer that has settings of its own."""
    command = ["docker", "compose", "--project-directory", str(DEPLOY), "--profile", "*"]
    for name in files:
        command += ["-f", str(DEPLOY / name)]
    command += ["config", "--format", "json"]
    environment = dict(os.environ)
    # The rest of the Teams variables are cleared, so a caller's own cannot change what is asserted.
    for name in TEAMS_VARIABLES + WHATSAPP_VARIABLES:
        environment.pop(name, None)
    environment.update(LAYER_ENVIRONMENT)
    environment.update(extra or {})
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
    def load(self, label, files, extra=None):
        status, stdout, stderr = config(files, extra)
        self.assertEqual(status, 0, f"{label} does not load: {stderr.strip()}")
        return json.loads(stdout)

    def test_every_documented_combination_loads(self):
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            with self.subTest(layers=label):
                self.load(label, files)

    def test_without_the_build_layers_the_pbx_image_is_the_published_one_and_nothing_builds_it(self):
        # A plain `docker compose up -d` must pull. A service with both `build:` and `image:` is built by
        # default, so the base files carry no build section for the image; docker-compose.build.yml adds it.
        published = "ghcr.io/siphon-project/siphon-pbx:"
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files)
            ours = {
                name: service
                for name, service in project["services"].items()
                if (service.get("image") or "").startswith(published)
            }
            with self.subTest(layers=label):
                self.assertIn("siphon-pbx", ours)
                for name, service in ours.items():
                    self.assertNotIn("build", service, f"{name} builds instead of pulling")
                # Selecting by the published image alone misses a one-shot that names the local tag
                # instead (operator-create once did, so step 1 of the bootstrap built from source on a host
                # that runs released images). Nothing in the base files may run the local tag at all.
                local = sorted(
                    name for name, service in project["services"].items() if service.get("image") == "siphon-pbx:local"
                )
                self.assertEqual(local, [], f"these run the local tag without the build layers: {local}")

    def test_the_build_layers_build_every_service_that_runs_the_pbx_image_and_nothing_else(self):
        # The positive control for the test above: the same services, with the build layers, do build, and
        # to the local tag; a service on another image is left alone.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            pulled = self.load(label, files)
            built = self.load(label, with_builds(files))
            names = {
                name
                for name, service in pulled["services"].items()
                if (service.get("image") or "").startswith("ghcr.io/siphon-project/siphon-pbx:")
            }
            with self.subTest(layers=label):
                self.assertEqual(set(pulled["services"]), set(built["services"]))
                for name, service in built["services"].items():
                    if name in names:
                        self.assertEqual(service["image"], "siphon-pbx:local")
                        self.assertIn("build", service)
                    elif name != "voice-runtime":
                        self.assertEqual(service.get("image"), pulled["services"][name].get("image"))

    def test_siphon_sip_mounts_the_script_directory_so_a_deploy_reaches_it_running(self):
        # A single-file bind mount keeps the inode it mounted: a deploy that extracts a new copy of the script
        # would leave a running siphon-sip on the old one until a restart. The directory has only the script.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            services = self.load(label, files)["services"]
            if "siphon-sip" not in services:
                continue
            with self.subTest(layers=label):
                scripts = [
                    volume
                    for volume in services["siphon-sip"]["volumes"]
                    if volume.get("target", "").startswith("/etc/siphon/scripts")
                ]
                self.assertEqual(len(scripts), 1, scripts)
                self.assertEqual(scripts[0]["target"], "/etc/siphon/scripts")
                self.assertTrue(Path(scripts[0]["source"]).is_dir(), scripts[0])
                self.assertTrue(scripts[0].get("read_only"))
        self.assertEqual(
            # The bytecode cache the script's own unit tests leave beside it is not part of the release.
            sorted(
                path.name
                for path in (DEPLOY / "siphon-sip" / "scripts").iterdir()
                if path.name != "__pycache__"
            ),
            ["pbx_register.py"],
        )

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

    def test_the_tls_layer_alone_marks_the_stack_as_having_a_proxy(self):
        # init-telephony trusts the proxy's own address when init-secrets has marked the stack, and the mark
        # comes from this layer's line on `init` with nothing set by hand. Every stack that names the layer
        # carries it; every one that does not carries none, which is what keeps it from waiting for a proxy.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files)
            environment = project["services"]["init"].get("environment") or {}
            with self.subTest(layers=label):
                if "docker-compose.tls.yml" in files:
                    self.assertEqual(environment.get("SIPHON_PBX_TLS_PROXY_LAYER"), "1")
                else:
                    self.assertNotIn("SIPHON_PBX_TLS_PROXY_LAYER", environment)
                # And nothing else is asked of the operator: neither name is set by the layer file.
                init_telephony = project["services"]["init-telephony"]["environment"]
                self.assertEqual(init_telephony.get("SIPHON_PBX_SIP_TLS_PROXY_HOST", ""), "")

    def test_the_proxy_has_a_fixed_address_outside_what_docker_hands_out(self):
        # siphon-sip trusts the proxy's own /32, so the proxy must come back at the same address after a
        # restart or a reboot, and no other container may be given that address first.
        import ipaddress

        for label, files in PUBLISHED.items():
            if "docker-compose.tls.yml" not in files:
                continue
            project = self.load(label, files)
            with self.subTest(layers=label):
                address = ipaddress.ip_address(
                    project["services"]["caddy"]["networks"]["default"]["ipv4_address"]
                )
                pool = project["networks"]["default"]["ipam"]["config"][0]
                self.assertIn(address, ipaddress.ip_network(pool["subnet"]))
                self.assertNotIn(address, ipaddress.ip_network(pool["ip_range"]))
                # Docker puts the gateway on the range's first address, and it must not be the proxy.
                self.assertNotEqual(address, ipaddress.ip_network(pool["ip_range"])[0])
        # The positive control: a stack without the layer keeps Docker's own network, so the assertions
        # above are about this layer and not about every project.
        project = self.load("telephony", BASE)
        self.assertFalse(project["networks"]["default"]["ipam"].get("config"))

    def test_the_proxy_address_moves_with_the_operators_subnet(self):
        project = self.load(
            "telephony+tls",
            BASE + TLS,
            {
                "SIPHON_PBX_NETWORK_SUBNET": "10.77.0.0/24",
                "SIPHON_PBX_NETWORK_IP_RANGE": "10.77.0.128/25",
                "SIPHON_PBX_TLS_PROXY_ADDRESS": "10.77.0.10",
            },
        )
        self.assertEqual(
            project["services"]["caddy"]["networks"]["default"]["ipv4_address"], "10.77.0.10"
        )
        pool = project["networks"]["default"]["ipam"]["config"][0]
        self.assertEqual((pool["subnet"], pool["ip_range"]), ("10.77.0.0/24", "10.77.0.128/25"))

    def test_the_host_namespace_proxy_has_no_bridge_address(self):
        project = self.load("telephony+tls+host", BASE + TLS + HOST + TLS_HOST)
        caddy = project["services"]["caddy"]
        self.assertEqual(caddy["network_mode"], "host")
        self.assertFalse(caddy.get("networks"))

    def test_the_host_shape_keeps_the_default_network_free_of_the_proxy_subnet(self):
        # An existing host-shape stack must upgrade with a plain `up`: a subnet on the default network would force
        # its recreation, which Docker cannot do in place. The bridged shape beside it does fix the subnet.
        host = self.load("telephony+tls+host", BASE + TLS + HOST + TLS_HOST)
        self.assertFalse(host["networks"]["default"].get("ipam", {}).get("config"))
        bridged = self.load("telephony+tls", BASE + TLS)
        self.assertEqual(
            bridged["networks"]["default"]["ipam"]["config"][0]["subnet"], "172.29.250.0/24"
        )

    def test_the_tls_layer_loads_without_the_telephony_layer_and_marks_nothing_it_lacks(self):
        project = self.load("tls without telephony", ["docker-compose.yml"] + TLS)
        self.assertEqual(
            project["services"]["init"]["environment"]["SIPHON_PBX_TLS_PROXY_LAYER"], "1"
        )
        self.assertNotIn("init-telephony", project["services"])
        # The proxy waits on nothing of siphon-pbx's, which init-telephony (where there is one) waits on it for.
        self.assertNotIn("siphon-pbx", project["services"]["caddy"].get("depends_on", {}))

    def test_apply_telephony_shares_siphon_sips_network_in_every_shape(self):
        # It asks siphon-sip to reload through the admin API, which listens on loopback in siphon-sip's
        # own namespace: anywhere else the reload cannot be asked for and every changed file is a restart.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files)
            services = project["services"]
            with self.subTest(layers=label):
                sip = services["siphon-sip"].get("network_mode")
                self.assertIn(sip, ("host", "service:telephony-net"))
                self.assertEqual(services["apply-telephony"].get("network_mode"), sip)
                # And still nothing but the signal it sends a restart with.
                self.assertEqual(services["apply-telephony"].get("cap_drop"), ["ALL"])
                self.assertEqual(services["apply-telephony"].get("cap_add"), ["KILL"])
                self.assertTrue(services["apply-telephony"].get("read_only"))

    def test_every_database_client_resolves_the_database_in_the_host_namespace(self):
        for label, files in HOST_NAMESPACE.items():
            project = self.load(label, files)
            clients = database_clients(project)
            # brand-apply, voice-bot-apply and operator-token are profiled out of `up`, and are exactly the
            # clients a check that forgot the profiles would never see, so say they were looked at.
            self.assertIn("brand-apply", clients, label)
            self.assertIn("voice-bot-apply", clients, label)
            self.assertIn("recording-delivery-apply", clients, label)
            self.assertIn("announcement-endpoint-apply", clients, label)
            self.assertIn("retention-apply", clients, label)
            self.assertIn("operator-create", clients, label)
            self.assertIn("operator-token", clients, label)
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
        self.assertNotIn(
            "postgres", mapped_names(project["services"]["recording-delivery-apply"])
        )
        self.assertNotEqual(
            project["services"]["recording-delivery-apply"].get("network_mode"), "host"
        )
        self.assertNotIn(
            "postgres", mapped_names(project["services"]["announcement-endpoint-apply"])
        )
        self.assertNotEqual(
            project["services"]["announcement-endpoint-apply"].get("network_mode"), "host"
        )
        self.assertNotIn("postgres", mapped_names(project["services"]["operator-create"]))
        self.assertNotEqual(project["services"]["operator-create"].get("network_mode"), "host")
        self.assertNotIn("postgres", mapped_names(project["services"]["operator-token"]))
        self.assertNotEqual(project["services"]["operator-token"].get("network_mode"), "host")

    def test_the_run_override_leaves_no_service_on_a_shared_local_tag(self):
        # The end-to-end runs give every image built here the run's own tag through the layer
        # image_override.py writes. A service it misses runs the shared `:local` tag, and a retag of that
        # tag by another run or a deploy makes an unchanged `up` recreate it. So: resolve each documented
        # combination WITH the generated layer, every profile included, and look at what every service
        # actually runs.
        run = "layers-check"
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            files = with_builds(files)
            project = self.load(label, files)
            # The generator's own resolve(), exactly as the runs call it, so a generator that stopped
            # asking for every profile would fail here and not only in a run.
            arguments = ["--project-directory", str(DEPLOY)]
            for name in files:
                arguments += ["-f", str(DEPLOY / name)]
            with mock.patch.dict(os.environ, LAYER_ENVIRONMENT):
                layer = image_override.override(image_override.resolve(arguments), run)
            with tempfile.NamedTemporaryFile(
                "w", suffix=".yml", delete=False, encoding="utf-8"
            ) as handle:
                json.dump(layer, handle)
                layer_path = handle.name
            try:
                merged = self.load(f"{label} with the run's layer", files + [layer_path])
            finally:
                os.unlink(layer_path)
            for name, service in merged["services"].items():
                image = service.get("image") or ""
                with self.subTest(layers=label, service=name):
                    self.assertFalse(
                        image.endswith(":local"),
                        f"{name} still runs {image}: the run's override does not cover it",
                    )
                    original = project["services"][name].get("image") or ""
                    self.assertFalse(
                        image.startswith(image_override.PUBLISHED_PBX_REPOSITORY),
                        f"{name} would pull the published image {image} in an end-to-end run",
                    )
                    if image_override.built_here(original):
                        self.assertEqual(
                            image, f"{image_override.built_here(original)}:{run}"
                        )
            # The services that slipped a hand-written list before, named so a check that saw none of them
            # cannot pass: init-prompts (the flake this exists for) and the one-shots profiled out of `up`.
            covered = image_override.covered(project)
            for name in ("init-prompts", "brand-apply", "voice-bot-apply", "recording-delivery-apply", "announcement-endpoint-apply"):
                self.assertIn(name, covered, label)
            if "voice-runtime" in project["services"]:
                self.assertEqual(
                    merged["services"]["voice-runtime"]["image"],
                    f"siphon-pbx-voice-runtime:{run}",
                )

    def test_the_turn_layer_adds_its_flags_to_the_command_each_shape_already_has(self):
        # A command is a list and compose replaces it, so each TURN layer restates the whole command. The
        # test is that nothing but the TURN flags differs from the command without the layer: a restatement
        # that drifted from the telephony or host layer would change the media window or the metrics
        # listener along with it, and nothing else would say so.
        for label, plain_files, turn_files in (
            ("published", BASE, BASE + TURN),
            ("host", BASE + HOST, BASE + HOST + TURN + TURN_HOST),
        ):
            plain = self.load(label, plain_files)["services"]["siphon-rtp"]["command"]
            turned = self.load(label, turn_files)["services"]["siphon-rtp"]["command"]
            with self.subTest(shape=label):
                self.assertEqual(turned[: len(plain)], plain)
                added = turned[len(plain) :]
                self.assertEqual(added[0:4], ["--turn-realm", "siphon-pbx", "--turn-secret-file", "/secrets/turn_secret"])
                self.assertIn("--turn-udp", added)
                self.assertIn("--turn-tcp", added)
                self.assertEqual(added[added.index("--turn-relay-ip") + 1], "192.0.2.10")
                # A relay that reaches private peers is an open door into the deployment's own network.
                self.assertNotIn("--turn-permit-private-peers", turned)
                # The positive control: without the layer, no flag of TURN is there.
                self.assertFalse([flag for flag in plain if flag.startswith("--turn")])

    def test_turns_only_starts_no_udp_listener_publishes_nothing_and_binds_tcp_where_only_the_proxy_reaches_it(self):
        # The mixed mode is the positive control: it has the UDP listener, the published 3478 and the public
        # TCP listener, and `turns-only` has none of them while keeping everything else of the command.
        mixed = self.load("mixed", BASE + TLS + TURN + TURNS)
        only = self.load("only", BASE + TLS + TURNS_ONLY)
        plain = self.load("plain", BASE + TLS)
        mixed_command = mixed["services"]["siphon-rtp"]["command"]
        command = only["services"]["siphon-rtp"]["command"]
        self.assertIn("--turn-udp", mixed_command)
        self.assertNotIn("--turn-udp", command)
        self.assertEqual(command.count("--turn-tcp"), 1)
        self.assertEqual(command[command.index("--turn-tcp") + 1], "0.0.0.0:3478")
        self.assertNotIn("--turn-permit-private-peers", command)
        self.assertEqual(command[command.index("--turn-secret-file") + 1], "/secrets/turn_secret")
        self.assertEqual(command[command.index("--turn-realm") + 1], "siphon-pbx")
        # Nothing but the TURN flags differs from the command without any TURN layer.
        plain_command = plain["services"]["siphon-rtp"]["command"]
        self.assertEqual(command[: len(plain_command)], plain_command)
        published = lambda project: {
            (port.get("published"), port.get("protocol"))
            for port in project["services"]["telephony-net"].get("ports") or []
        }
        self.assertIn(("3478", "udp"), published(mixed))
        self.assertIn(("3478", "tcp"), published(mixed))
        self.assertFalse({port for port in published(only) if port[0] == "3478"})
        self.assertEqual(published(only), published(plain))
        # What a browser is told: the one turns: URI, from the name, and no turn: URI to name.
        environment = only["services"]["siphon-pbx"]["environment"]
        self.assertEqual(environment["SIPHON_PBX_TURN_TLS"], "true")
        self.assertEqual(environment.get("SIPHON_PBX_TURN_URIS"), "")
        mixed_environment = mixed["services"]["siphon-pbx"]["environment"]
        self.assertEqual(mixed_environment["SIPHON_PBX_TURN_TLS"], "true")
        self.assertIn("turn:192.0.2.10:3478", mixed_environment["SIPHON_PBX_TURN_URIS"])
        # init-proxy renders the split, so it is told the name and the secret it must be paired with.
        for project in (only, mixed):
            proxy = project["services"]["init-proxy"]["environment"]
            self.assertEqual(proxy["SIPHON_PBX_TURN_TLS"], "true")
            self.assertEqual(proxy["SIPHON_PBX_TURN_SECRET_FILE"], "/secrets/turn_secret")

    def test_turns_only_in_the_host_namespace_binds_tcp_on_the_internal_address_and_nothing_else(self):
        files = BASE + TLS + HOST + TLS_HOST + TURNS_ONLY + TURNS_ONLY_HOST
        project = self.load("only+host", files, {"SIPHON_PBX_SIP_BIND": "192.0.2.10"})
        command = project["services"]["siphon-rtp"]["command"]
        self.assertNotIn("--turn-udp", command)
        # Not the outward-facing bind address (192.0.2.10 here): the loopback default of the internal one.
        self.assertEqual(command[command.index("--turn-tcp") + 1], "127.0.0.1:3478")
        self.assertEqual(command[command.index("--relay-bind-ip") + 1], "192.0.2.10")
        self.assertFalse(project["services"]["telephony-net"].get("ports"))
        # Positive control: the mixed host shape binds the public address and lets the proxy reach it there.
        mixed = self.load(
            "mixed+host",
            BASE + TLS + HOST + TLS_HOST + TURN + TURN_HOST + TURNS + TURNS_HOST,
            {"SIPHON_PBX_SIP_BIND": "192.0.2.10"},
        )
        mixed_command = mixed["services"]["siphon-rtp"]["command"]
        self.assertEqual(mixed_command[mixed_command.index("--turn-tcp") + 1], "192.0.2.10:3478")
        self.assertEqual(
            mixed["services"]["caddy"]["environment"]["SIPHON_PBX_TURN_TLS_UPSTREAM"], "192.0.2.10:3478"
        )

    def test_a_stack_without_the_turns_layers_carries_none_of_their_settings(self):
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            if "turns" in label:
                continue
            project = self.load(label, files)
            for name, service in project["services"].items():
                with self.subTest(layers=label, service=name):
                    self.assertNotIn("SIPHON_PBX_TURN_TLS", service.get("environment") or {})
                    self.assertNotIn("SIPHON_PBX_TURN_TLS_UPSTREAM", service.get("environment") or {})

    def test_every_turn_layer_passes_the_cluster_peers_to_the_engine_and_blank_means_none(self):
        # SIPHON_PBX_TURN_CLUSTER_PEERS reaches siphon-rtp as SIPHON_RTP_TURN_CLUSTER_PEERS in all four layers that
        # start a TURN listener, in both namespace shapes. Unset it is blank, which siphon-rtp reads as no list.
        peers = "192.0.2.10:30000-30999,198.51.100.20:30000-30999"
        shapes = {
            "turn": BASE + TURN,
            "turn+host": BASE + HOST + TURN + TURN_HOST,
            "turns-only": BASE + TLS + TURNS_ONLY,
            "turns-only+host": BASE + TLS + HOST + TLS_HOST + TURNS_ONLY + TURNS_ONLY_HOST,
        }
        for label, files in shapes.items():
            with self.subTest(layers=label):
                set_up = self.load(label, files, {"SIPHON_PBX_TURN_CLUSTER_PEERS": peers})
                self.assertEqual(
                    set_up["services"]["siphon-rtp"]["environment"]["SIPHON_RTP_TURN_CLUSTER_PEERS"], peers
                )
                blank = self.load(label, files, {"SIPHON_PBX_TURN_CLUSTER_PEERS": ""})
                self.assertEqual(
                    blank["services"]["siphon-rtp"]["environment"]["SIPHON_RTP_TURN_CLUSTER_PEERS"], ""
                )
        # The positive control beside the layers: a stack with no TURN layer carries no list.
        plain = self.load("telephony", BASE, {"SIPHON_PBX_TURN_CLUSTER_PEERS": peers})
        self.assertNotIn("SIPHON_RTP_TURN_CLUSTER_PEERS", plain["services"]["siphon-rtp"].get("environment") or {})

    def test_the_engine_trusts_a_proxy_header_from_the_one_address_the_proxy_connects_from(self):
        # Caddy writes a PROXY v2 header to siphon-rtp's TURN listener, and siphon-rtp honours one from the
        # networks named here and no others, so each topology names exactly one address (a /32), never a subnet:
        # a subnet would let any container beside the proxy forge a client's address.
        proxy_from = lambda project: project["services"]["siphon-rtp"]["environment"].get(
            "SIPHON_RTP_TURN_PROXY_PROTOCOL_FROM"
        )
        bridge = {
            "mixed": BASE + TLS + TURN + TURNS,
            "turns-only": BASE + TLS + TURNS_ONLY,
        }
        for label, files in bridge.items():
            with self.subTest(layers=label):
                # The proxy's own fixed address, from docker-compose.tls.yml.
                self.assertEqual(proxy_from(self.load(label, files)), "172.29.250.10/32")
                moved = self.load(label, files, {"SIPHON_PBX_TLS_PROXY_ADDRESS": "198.51.100.10"})
                self.assertEqual(proxy_from(moved), "198.51.100.10/32")
                self.assertEqual(
                    moved["services"]["caddy"]["networks"]["default"]["ipv4_address"], "198.51.100.10"
                )
        # Host namespace: the proxy connects to the relay's own address, so that is the source it connects from.
        mixed_host = self.load(
            "mixed+host", BASE + TLS + HOST + TLS_HOST + TURN + TURN_HOST + TURNS + TURNS_HOST
        )
        self.assertEqual(proxy_from(mixed_host), "192.0.2.10/32")
        only_host = self.load("only+host", BASE + TLS + HOST + TLS_HOST + TURNS_ONLY + TURNS_ONLY_HOST)
        self.assertEqual(proxy_from(only_host), "127.0.0.1/32")
        moved = self.load(
            "only+host",
            BASE + TLS + HOST + TLS_HOST + TURNS_ONLY + TURNS_ONLY_HOST,
            {"SIPHON_PBX_TELEPHONY_ADDRESS": "127.0.0.2"},
        )
        self.assertEqual(proxy_from(moved), "127.0.0.2/32")
        # The positive control: with no proxy in front of TURN (plain turn layer) nothing is trusted to send one.
        for label, files in {"turn": BASE + TURN, "turn+host": BASE + HOST + TURN + TURN_HOST}.items():
            with self.subTest(layers=label):
                self.assertIsNone(proxy_from(self.load(label, files)))

    def test_every_shape_runs_the_engine_with_a_full_ice_agent(self):
        # A command is a list and compose replaces it, so each layer that restates it can drop a flag. Without
        # --ice-full the engine answers a browser as ICE-lite and refuses a prompt or a bot's WebSocket takeover
        # toward one. The positive control is the flag beside it: the same command still carries its media window.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            command = self.load(label, files)["services"]["siphon-rtp"]["command"]
            with self.subTest(layers=label):
                self.assertEqual(command.count("--ice-full"), 1)
                self.assertIn("--port-max", command)

    def test_the_turn_listeners_follow_the_namespace_shape(self):
        published = self.load("telephony+turn", BASE + TURN)
        command = published["services"]["siphon-rtp"]["command"]
        self.assertEqual(command[command.index("--turn-udp") + 1], "0.0.0.0:3478")
        ports = {
            (port["published"], port["protocol"]) for port in published["services"]["telephony-net"]["ports"]
        }
        self.assertIn(("3478", "udp"), ports)
        self.assertIn(("3478", "tcp"), ports)
        # The port moves with its variable, and the URIs a browser is given follow it by default.
        moved = self.load("telephony+turn", BASE + TURN, {"SIPHON_PBX_TURN_PORT": "13478"})
        ports = {(port["published"], port["protocol"]) for port in moved["services"]["telephony-net"]["ports"]}
        self.assertIn(("13478", "udp"), ports)
        self.assertEqual(
            moved["services"]["siphon-pbx"]["environment"]["SIPHON_PBX_TURN_URIS"],
            "turn:192.0.2.10:13478,turn:192.0.2.10:13478?transport=tcp",
        )
        # In the host's namespace nothing is published, and the listener takes the bind address.
        host = self.load("telephony+turn+host", BASE + HOST + TURN + TURN_HOST, {"SIPHON_PBX_SIP_BIND": "192.0.2.10"})
        self.assertFalse(host["services"]["telephony-net"].get("ports"))
        command = host["services"]["siphon-rtp"]["command"]
        self.assertEqual(command[command.index("--turn-udp") + 1], "192.0.2.10:3478")
        self.assertEqual(command[command.index("--turn-tcp") + 1], "192.0.2.10:3478")

    def test_siphon_pbx_hears_of_turn_only_with_the_turn_layer(self):
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files)
            environment = project["services"]["siphon-pbx"].get("environment") or {}
            with self.subTest(layers=label):
                if "docker-compose.turn.yml" in files or "docker-compose.turns-only.yml" in files:
                    self.assertEqual(environment["SIPHON_PBX_TURN_SECRET_FILE"], "/secrets/turn_secret")
                    if "docker-compose.turn.yml" in files:
                        self.assertIn("transport=tcp", environment["SIPHON_PBX_TURN_URIS"])
                else:
                    self.assertFalse([name for name in environment if name.startswith("SIPHON_PBX_TURN_")])
                    for name, service in project["services"].items():
                        self.assertFalse(
                            [flag for flag in (service.get("command") or []) if str(flag).startswith("--turn")],
                            name,
                        )

    def test_no_service_hears_of_teams_without_the_teams_layer(self):
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            if "teams" in label:
                continue
            project = self.load(label, files)
            for name, service in project["services"].items():
                with self.subTest(layers=label, service=name):
                    environment = service.get("environment") or {}
                    self.assertFalse(
                        [variable for variable in environment if variable.startswith("SIPHON_PBX_TEAMS_")]
                    )

    def test_the_teams_layer_configures_both_readers_publishes_the_port_and_mounts_the_certificate(self):
        project = self.load("telephony+teams", BASE + TEAMS)
        services = project["services"]
        # The positive control for the test above: with the layer, both readers get the same settings.
        for name in ["init-telephony", "siphon-pbx"]:
            environment = services[name]["environment"]
            with self.subTest(service=name):
                self.assertEqual(environment["SIPHON_PBX_TEAMS_SBC_FQDN"], "sbc.example.com")
                self.assertEqual(
                    environment["SIPHON_PBX_TEAMS_CERTIFICATE_DIR"], TEAMS_CERTIFICATE_DIR
                )
                self.assertEqual(environment["SIPHON_PBX_TEAMS_PORT"], "5068")
                # Both readers, or siphon-sip would be told the authority while siphon-pbx never asked for
                # verification, or the other way round. Blank here: verification is opt in.
                self.assertEqual(environment["SIPHON_PBX_TEAMS_SERVER_CA"], "")
        published = [
            (port.get("published"), port.get("target"), port.get("protocol"))
            for port in services["telephony-net"].get("ports") or []
        ]
        self.assertIn(("5068", 5068, "tcp"), published)
        mounts = [
            (volume.get("source"), volume.get("target"), volume.get("read_only"))
            for volume in services["siphon-sip"].get("volumes") or []
        ]
        self.assertIn((TEAMS_CERTIFICATE_DIR, TEAMS_CERTIFICATE_DIR, True), mounts)

    def test_no_service_hears_of_whatsapp_without_the_whatsapp_layer(self):
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            if "whatsapp" in label:
                continue
            project = self.load(label, files)
            for name, service in project["services"].items():
                with self.subTest(layers=label, service=name):
                    environment = service.get("environment") or {}
                    self.assertFalse(
                        [variable for variable in environment if variable.startswith("SIPHON_PBX_WHATSAPP_")]
                    )

    def test_the_whatsapp_layer_configures_both_readers_and_publishes_and_mounts_nothing(self):
        # The positive control for the test above: with the layer, both readers get the same settings.
        project = self.load("telephony+tls+whatsapp", BASE + TLS + WHATSAPP)
        without = self.load("telephony+tls", BASE + TLS)
        for name in ["init-telephony", "siphon-pbx"]:
            environment = project["services"][name]["environment"]
            with self.subTest(service=name):
                self.assertEqual(
                    environment["SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS"], "192.0.2.0/24,2001:db8::/32"
                )
                self.assertEqual(environment["SIPHON_PBX_WHATSAPP_PROXY"], "")
                # Both readers know the TLS proxy, which the configuration requires of WhatsApp.
                self.assertEqual(environment["SIPHON_PBX_PROXY_DIR"], "/proxy")
        # Meta uses the TLS layer's listener: no port and no mount of its own.
        for name in ["telephony-net", "siphon-sip", "caddy"]:
            with self.subTest(service=name):
                self.assertEqual(
                    project["services"][name].get("ports"), without["services"][name].get("ports")
                )
                self.assertEqual(
                    project["services"][name].get("volumes"), without["services"][name].get("volumes")
                )

    def test_the_stack_whatsapp_sh_runs_loads_with_meta_s_networks_on_the_stacks_own_subnet(self):
        # The shape deploy/e2e/whatsapp.sh starts: the build layers on top of telephony, TLS and WhatsApp,
        # the stack's network on a subnet of its own, Meta's networks the range Docker allocates from in it.
        environment = {
            "SIPHON_PBX_NETWORK_SUBNET": "10.150.1.0/24",
            "SIPHON_PBX_NETWORK_IP_RANGE": "10.150.1.128/25",
            "SIPHON_PBX_TLS_PROXY_ADDRESS": "10.150.1.10",
            "SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS": "10.150.1.128/25",
            "SIPHON_PBX_WHATSAPP_PROXY": "127.0.0.1:5099",
        }
        project = self.load(
            "whatsapp.sh", with_builds(BASE + TLS + WHATSAPP), environment
        )
        for name in ["init-telephony", "siphon-pbx"]:
            with self.subTest(service=name):
                variables = project["services"][name]["environment"]
                self.assertEqual(variables["SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS"], "10.150.1.128/25")
                self.assertEqual(variables["SIPHON_PBX_WHATSAPP_PROXY"], "127.0.0.1:5099")
        # The proxy keeps the address outside Meta's range, which is what makes it not Meta.
        self.assertEqual(
            project["services"]["caddy"]["networks"]["default"]["ipv4_address"], "10.150.1.10"
        )

    def test_the_teardown_sweeps_the_whatsapp_e2e_projects_a_killed_run_leaves_behind(self):
        script = (Path(__file__).parent / "teardown.sh").read_text()
        self.assertIn('"$prefix"-whatsapp-e2e-*', script)
        self.assertIn('"$prefix"-whatsapp-e2e |', script)

    def test_the_whatsapp_layer_refuses_to_load_without_meta_s_networks(self):
        status, _, stderr = config(
            BASE + TLS + WHATSAPP, {"SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS": ""}
        )
        self.assertNotEqual(status, 0)
        self.assertIn("SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS", stderr)

    def test_the_host_layer_after_the_teams_layer_publishes_no_teams_port(self):
        # There siphon-sip binds the Teams port on the machine itself, so a publication would have Docker's
        # proxy take it first. The control is the published shape above, which does publish it.
        project = self.load("telephony+teams+host", BASE + TEAMS + HOST)
        self.assertEqual(project["services"]["telephony-net"].get("ports") or [], [])
        self.assertEqual(project["services"]["siphon-sip"].get("network_mode"), "host")
        self.assertEqual(
            project["services"]["init-telephony"]["environment"]["SIPHON_PBX_TEAMS_SBC_FQDN"],
            "sbc.example.com",
        )

    def test_init_telephony_hears_of_arnacon_only_from_the_arnacon_layer(self):
        # A siphon-sip without app_clients refuses a file carrying it, so the listener must stay out of every
        # stack that did not ask for it, even with the domain set for siphon-pbx's line bindings.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            environment = self.load(label, files)["services"]["init-telephony"]["environment"]
            with self.subTest(layers=label):
                if "arnacon" in label:
                    self.assertEqual(environment["SIPHON_PBX_ARNACON_DOMAIN"], "apps.example.com")
                else:
                    self.assertNotIn("SIPHON_PBX_ARNACON_DOMAIN", environment)
        # The listener binds every interface of the bridge, and the internal address in the host shape.
        published = self.load("telephony+arnacon", BASE + ARNACON)["services"]["init-telephony"]
        self.assertEqual(published["environment"]["SIPHON_PBX_ARNACON_LISTEN"], "")
        host = self.load("telephony+arnacon+tls+host", BASE + ARNACON + TLS + HOST + TLS_HOST)
        self.assertEqual(
            host["services"]["init-telephony"]["environment"]["SIPHON_PBX_ARNACON_LISTEN"],
            "127.0.0.1:9443",
        )

    def test_the_layer_refuses_to_load_without_its_domain(self):
        status, _, stderr = config(BASE + ARNACON, {"SIPHON_PBX_ARNACON_DOMAIN": ""})
        self.assertNotEqual(status, 0)
        self.assertIn("SIPHON_PBX_ARNACON_DOMAIN", stderr)

    def test_the_arnacon_listener_is_published_by_no_layer(self):
        # Only the proxy reaches it. The control: the same layers publish the phones' port.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files)
            published = [
                port.get("target")
                for service in project["services"].values()
                for port in service.get("ports") or []
            ]
            with self.subTest(layers=label):
                self.assertNotIn(9443, published)
                if label in PUBLISHED:
                    self.assertIn(5060, published)

    def test_the_websocket_hop_is_published_by_no_layer_and_bound_to_loopback_in_the_host_shape(self):
        # Only the TLS proxy reaches siphon-sip's WebSocket listener: across the bridge, or on the
        # machine's own loopback. The positive control is that the same layers do publish the phones' port,
        # so the check can see a publication at all.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files)
            published = [
                (port.get("published"), port.get("target"))
                for service in project["services"].values()
                for port in service.get("ports") or []
            ]
            with self.subTest(layers=label):
                self.assertNotIn("5080", [str(port[0]) for port in published])
                self.assertNotIn(5080, [port[1] for port in published])
                if label in PUBLISHED:
                    self.assertIn(5060, [port[1] for port in published])
        for label, files in HOST_NAMESPACE.items():
            environment = self.load(label, files)["services"]["init-telephony"]["environment"]
            with self.subTest(layers=label):
                self.assertEqual(environment["SIPHON_PBX_SIP_WS_LISTEN"], "127.0.0.1:5080")
        # The proxy's own side of it is the Caddyfile's default, which the host shape leaves alone, as the listener keeps its port there.
        project = self.load("telephony+tls+host", BASE + TLS + HOST + TLS_HOST)
        caddy_environment = project["services"]["caddy"]["environment"]
        self.assertEqual(caddy_environment["SIPHON_PBX_SIP_WS_UPSTREAM_PORT"], "5080")
        self.assertEqual(caddy_environment["SIPHON_PBX_SIP_TLS_UPSTREAM_PORT"], "5062")

    def test_the_log_format_reaches_siphon_pbx_and_init_telephony_in_every_shape(self):
        # One knob, two readers: siphon-pbx installs the layer and init-telephony renders siphon-sip's
        # log.format. A reader left out would log in a format of its own.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files, {"SIPHON_PBX_LOG_FORMAT": "json"})
            for name in ["siphon-pbx", "init-telephony"]:
                with self.subTest(layers=label, service=name):
                    environment = project["services"][name]["environment"]
                    self.assertEqual(environment["SIPHON_PBX_LOG_FORMAT"], "json")
        project = self.load("telephony", BASE)
        self.assertEqual(project["services"]["siphon-pbx"]["environment"]["SIPHON_PBX_LOG_FORMAT"], "")

    def test_the_kernel_firewall_layer_grants_the_capability_to_siphon_sip_alone_in_every_shape(self):
        # siphon-sip makes the netlink calls, so the capability is its own and not the namespace owner's;
        # init-telephony is told to render the block. Both shapes, because the host layer moves the
        # namespace and must not take the capability with it.
        for label, files in {
            "telephony+kernel-firewall": BASE + KERNEL_FIREWALL,
            "telephony+host+kernel-firewall": BASE + HOST + KERNEL_FIREWALL,
        }.items():
            project = self.load(label, files)
            for name, service in project["services"].items():
                with self.subTest(layers=label, service=name):
                    granted = "NET_ADMIN" in (service.get("cap_add") or [])
                    self.assertEqual(granted, name == "siphon-sip")
            environment = project["services"]["init-telephony"]["environment"]
            self.assertEqual(environment["SIPHON_PBX_SIP_KERNEL_FIREWALL"], "on")

    def test_the_kernel_firewall_layer_can_be_kept_in_the_file_list_and_switched_off(self):
        project = self.load(
            "telephony+kernel-firewall", BASE + KERNEL_FIREWALL, {"SIPHON_PBX_SIP_KERNEL_FIREWALL": "off"}
        )
        environment = project["services"]["init-telephony"]["environment"]
        self.assertEqual(environment["SIPHON_PBX_SIP_KERNEL_FIREWALL"], "off")

    def test_without_the_kernel_firewall_layer_it_is_off_and_no_service_holds_the_capability(self):
        # The positive control for the two tests above: the same assertions, on stacks that never named
        # the layer, come out the other way round.
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            if "kernel-firewall" in label:
                continue
            project = self.load(label, files)
            environment = project["services"]["init-telephony"]["environment"]
            self.assertEqual(environment["SIPHON_PBX_SIP_KERNEL_FIREWALL"], "off", label)
            for name, service in project["services"].items():
                with self.subTest(layers=label, service=name):
                    self.assertNotIn("NET_ADMIN", service.get("cap_add") or [])

    def test_no_service_hears_of_call_records_without_the_cdr_layer(self):
        extra = {"SIPHON_PBX_CDR_DIR": "/srv/cdr"}
        for label, files in {**PUBLISHED, **HOST_NAMESPACE}.items():
            project = self.load(label, files, extra)
            for name, service in project["services"].items():
                with self.subTest(layers=label, service=name):
                    environment = service.get("environment") or {}
                    self.assertFalse([v for v in environment if v.startswith("SIPHON_PBX_CDR_")])
                    targets = [volume.get("target") for volume in service.get("volumes") or []]
                    self.assertNotIn("/srv/cdr", targets)

    def test_the_cdr_layer_needs_its_directory_and_mounts_it_into_siphon_sip_at_the_same_path(self):
        status, _, stderr = config(BASE + CDR)
        self.assertNotEqual(status, 0, "the layer loaded with no SIPHON_PBX_CDR_DIR")
        self.assertIn("SIPHON_PBX_CDR_DIR", stderr)
        # The positive control for the refusal above: named, it loads.
        extra = {
            "SIPHON_PBX_CDR_DIR": "/srv/cdr",
            "SIPHON_PBX_CDR_ROTATE_SIZE_MB": "250",
            "SIPHON_PBX_CDR_HTTP_URL": "https://collector.example.com/cdr",
        }
        project = self.load("telephony+cdr", BASE + CDR, extra)
        services = project["services"]
        mounts = [
            (volume.get("source"), volume.get("target"), volume.get("read_only", False))
            for volume in services["siphon-sip"].get("volumes") or []
        ]
        self.assertIn(("/srv/cdr", "/srv/cdr", False), mounts)
        environment = services["init-telephony"]["environment"]
        self.assertEqual(environment["SIPHON_PBX_CDR_DIR"], "/srv/cdr")
        self.assertEqual(environment["SIPHON_PBX_CDR_ROTATE_SIZE_MB"], "250")
        self.assertEqual(environment["SIPHON_PBX_CDR_HTTP_URL"], "https://collector.example.com/cdr")
        # No token file named: the variable stays empty, so init-telephony asks for no token.
        self.assertEqual(environment["SIPHON_PBX_CDR_HTTP_TOKEN_FILE"], "")

    def test_a_named_token_file_is_mounted_read_only_into_init_telephony_and_nowhere_else(self):
        extra = {
            "SIPHON_PBX_CDR_DIR": "/srv/cdr",
            "SIPHON_PBX_CDR_HTTP_URL": "https://collector.example.com/cdr",
            "SIPHON_PBX_CDR_HTTP_TOKEN_FILE": "/srv/cdr-token",
        }
        project = self.load("telephony+cdr", BASE + CDR, extra)
        services = project["services"]
        self.assertEqual(
            services["init-telephony"]["environment"]["SIPHON_PBX_CDR_HTTP_TOKEN_FILE"],
            "/run/cdr_http_token",
        )
        for name, service in services.items():
            sources = [volume.get("source") for volume in service.get("volumes") or []]
            with self.subTest(service=name):
                if name == "init-telephony":
                    self.assertIn("/srv/cdr-token", sources)
                else:
                    self.assertNotIn("/srv/cdr-token", sources)
                environment = service.get("environment") or {}
                # The token's own text is in no environment: only the path of the file is ever passed.
                self.assertEqual(
                    [v for v in environment if v.startswith("SIPHON_PBX_CDR_") and v.endswith("_TOKEN")], []
                )

    def test_the_host_namespace_layer_still_loads_with_the_cdr_layer(self):
        self.load("telephony+host+cdr", BASE + HOST + CDR, {"SIPHON_PBX_CDR_DIR": "/srv/cdr"})

    def test_the_host_render_layers_move_the_hop_and_the_proxy_upstream_to_the_port_the_host_shape_uses(self):
        # deploy/e2e/docker-compose.host-render*.yml give a network-shape stack the render of the host shape's
        # TLS hop. They are only worth running if they agree with docker-compose.host.yml and
        # docker-compose.tls-host.yml on the port, so this reads that port from those and compares.
        host = self.load("telephony+tls+host", BASE + TLS + HOST + TLS_HOST)["services"]
        hop_port = host["init-telephony"]["environment"]["SIPHON_PBX_SIP_TLS_LISTEN"].rsplit(":", 1)[1]
        upstream_port = host["caddy"]["environment"]["SIPHON_PBX_SIP_TLS_UPSTREAM_PORT"]
        self.assertEqual(hop_port, upstream_port)
        rendered = self.load("host render", BASE + TLS + HOST_RENDER + HOST_RENDER_PROXY)
        services = rendered["services"]
        for name in ("init-telephony", "siphon-pbx"):
            listen = services[name]["environment"]["SIPHON_PBX_SIP_TLS_LISTEN"]
            self.assertEqual(listen.rsplit(":", 1)[1], hop_port, name)
        self.assertEqual(services["caddy"]["environment"]["SIPHON_PBX_SIP_TLS_UPSTREAM_PORT"], hop_port)
        # Still the network shape: nothing on the host's namespace, so the run needs no real port of the runner.
        for name, service in services.items():
            self.assertNotEqual(service.get("network_mode"), "host", name)
        # The control: without the layers the hop is the public port and the upstream is left to the default.
        plain = self.load("telephony+tls", BASE + TLS)["services"]
        self.assertNotIn("SIPHON_PBX_SIP_TLS_LISTEN", plain["init-telephony"]["environment"])
        self.assertNotIn("SIPHON_PBX_SIP_TLS_UPSTREAM_PORT", plain["caddy"]["environment"])


class Override(unittest.TestCase):
    def test_an_unknown_local_image_is_refused_rather_than_left_on_the_shared_tag(self):
        project = {"services": {"something-new": {"image": "something-new:local"}}}
        with self.assertRaises(image_override.UnknownLocalImage):
            image_override.override(project, "run")

    def test_the_published_image_a_compose_file_defaults_to_is_overridden_by_the_run(self):
        # The compose files default to the published release image. A run must still start from its own
        # build, so that default is overridden like the shared local tag; a pinned third-party image beside
        # it is the positive control that the override is not simply covering everything.
        project = {
            "services": {
                "postgres": {"image": "postgres:17-alpine"},
                "siphon-pbx": {"image": "ghcr.io/siphon-project/siphon-pbx:1.0.0"},
            }
        }
        self.assertEqual(
            image_override.override(project, "run"),
            {"services": {"siphon-pbx": {"image": "siphon-pbx:run"}}},
        )

    def test_only_images_built_here_are_overridden(self):
        # The positive control for the refusal above: a pinned third-party image passes through untouched,
        # and an image built here gets the run's tag.
        project = {
            "services": {
                "postgres": {"image": "postgres:17-alpine"},
                "init-prompts": {"image": "siphon-pbx:local"},
            }
        }
        layer = image_override.override(
            project, "run", extra_hosts={"init-prompts": ["carrier.test:192.0.2.1"]}
        )
        self.assertEqual(
            layer,
            {
                "services": {
                    "init-prompts": {
                        "image": "siphon-pbx:run",
                        "extra_hosts": ["carrier.test:192.0.2.1"],
                    }
                }
            },
        )



if __name__ == "__main__":
    unittest.main()