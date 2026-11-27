#!/usr/bin/env python3
"""Write the compose layer that gives every service built here the run's own image.

An end-to-end run builds its images under its own project name, so a stack never starts from an image
another run built, or one a deploy on the same machine retagged. That layer used to be a hand-written list
of service names, and a service added to the compose files without being added to the list kept the
shared `:local` tag: when anything retagged it mid-run, the next `docker compose up` saw a changed image
and recreated that service, which failed the "nothing changed" step about one run in thirteen.

So the list is derived instead. This asks compose for the project the run's own layers resolve to, every
profile included (the one-shots profiled out of `up` are run by name later and need the image too), and
overrides exactly the services whose image is one this repository builds. A `:local` image it does not
know is refused rather than left on the shared tag. test_compose_layers.py checks every documented layer
combination against this same function.

Usage:
    image_override.py --run NAME --out FILE [--extra-host SERVICE=NAME:ADDRESS]... \
        [--image SERVICE=IMAGE]... -- <docker compose global arguments>

The compose arguments are the ones the run passes before its subcommand (project name and `-f` layers),
without the override layer itself. The layer is written as JSON, which compose reads as YAML.
"""

import argparse
import json
import subprocess
import sys

# The images this repository builds, by the shared tag a deployment runs them under, and the repository
# a run's own tag goes in.
BUILT_HERE = {
    "siphon-pbx:local": "siphon-pbx",
    "siphon-pbx-voice-runtime:local": "siphon-pbx-voice-runtime",
}


# What the compose files name when SIPHON_PBX_IMAGE is unset: the published release image. A run never
# starts from it. It is overridden with the run's own build exactly as `siphon-pbx:local` is, so an
# end-to-end run cannot pull a published image in place of the one it just built.
PUBLISHED_PBX_REPOSITORY = "ghcr.io/siphon-project/siphon-pbx"


def built_here(image):
    """The repository a run's own tag goes in for an image built here, or None for any other image."""
    if image in BUILT_HERE:
        return BUILT_HERE[image]
    if image.startswith(PUBLISHED_PBX_REPOSITORY + ":"):
        return "siphon-pbx"
    return None


class UnknownLocalImage(Exception):
    pass


def resolve(compose_arguments):
    """The project those compose arguments resolve to, every profile included."""
    command = ["docker", "compose", *compose_arguments, "--profile", "*", "config", "--format", "json"]
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise RuntimeError(f"docker compose config failed: {result.stderr.strip()}")
    return json.loads(result.stdout)


def covered(project):
    """Each service that runs an image built here, with the shared tag it names."""
    services = {}
    for name, service in sorted(project.get("services", {}).items()):
        image = service.get("image") or ""
        if built_here(image):
            services[name] = image
        elif image.endswith(":local"):
            raise UnknownLocalImage(
                f"service {name} runs {image}, which image_override.py does not know how to give a "
                "run's own tag; add it to BUILT_HERE"
            )
    return services


def override(project, run, extra_hosts=None, images=None):
    """The override layer: every built-here service on the run's own tag, plus any extra settings."""
    services = {}
    for name, image in covered(project).items():
        services[name] = {"image": f"{built_here(image)}:{run}"}
    for name, image in (images or {}).items():
        services.setdefault(name, {})["image"] = image
    for name, entries in (extra_hosts or {}).items():
        services.setdefault(name, {})["extra_hosts"] = list(entries)
    return {"services": services}


def pairs(values, flag):
    parsed = {}
    for value in values:
        service, separator, setting = value.partition("=")
        if not separator or not service or not setting:
            raise SystemExit(f"{flag} wants SERVICE=VALUE, got {value!r}")
        parsed.setdefault(service, []).append(setting)
    return parsed


def main(arguments):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--run", required=True, help="the tag the run built its images under")
    parser.add_argument("--out", required=True, help="where to write the override layer")
    parser.add_argument("--extra-host", action="append", default=[], metavar="SERVICE=NAME:ADDRESS")
    parser.add_argument("--image", action="append", default=[], metavar="SERVICE=IMAGE")
    parser.add_argument("compose", nargs=argparse.REMAINDER)
    options = parser.parse_args(arguments)
    compose_arguments = options.compose
    if compose_arguments and compose_arguments[0] == "--":
        compose_arguments = compose_arguments[1:]
    if not compose_arguments:
        raise SystemExit("no compose arguments after --")
    images = {service: values[-1] for service, values in pairs(options.image, "--image").items()}
    layer = override(
        resolve(compose_arguments),
        options.run,
        extra_hosts=pairs(options.extra_host, "--extra-host"),
        images=images,
    )
    with open(options.out, "w", encoding="utf-8") as handle:
        json.dump(layer, handle, indent=2, sort_keys=True)
        handle.write("\n")
    named = ", ".join(name for name, service in layer["services"].items() if "image" in service)
    print(f"the run's own images go to: {named}")


if __name__ == "__main__":
    try:
        main(sys.argv[1:])
    except (RuntimeError, UnknownLocalImage) as error:
        print(f"image_override.py: {error}", file=sys.stderr)
        sys.exit(1)
