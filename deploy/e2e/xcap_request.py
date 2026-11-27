#!/usr/bin/env python3
"""One request to the XCAP listener, the way the IMS front-end sends it, answered as JSON.

The listener is bound inside the stack's network namespace and published nowhere, and the stack's images
carry no curl, so the ims end-to-end run starts this in the pinned python image joined to that namespace. It
connects from a source address of its own (the front-end stand-in the stack was told to trust), sends what it
is told to and nothing else (no `Origin`, no identity header it was not given), and prints one JSON object:
the status, every response header with a lower-case name, and the body. Nothing in it judges the answer:
ims.sh asserts on it with jq, so a wrong status is the script's failure and not this one's.

    xcap_request.py --port 8091 --source 127.0.0.5 --token T --asserted '"sip:...", "tel:..."' \
        PUT /simservs.ngn.etsi.org/users/<xui>/simservs.xml --content-type <type> --body-file doc.xml
"""

import argparse
import http.client
import json
import sys


def request(arguments):
    connection = http.client.HTTPConnection(
        arguments.host, arguments.port, timeout=30, source_address=(arguments.source, 0)
    )
    headers = {}
    if arguments.token is not None:
        headers["Authorization"] = f"Bearer {arguments.token}"
    if arguments.asserted is not None:
        headers["X-3GPP-Asserted-Identity"] = arguments.asserted
    if arguments.content_type is not None:
        headers["Content-Type"] = arguments.content_type
    for line in arguments.header:
        name, _, value = line.partition(":")
        headers[name.strip()] = value.strip()
    body = None
    if arguments.body_file is not None:
        with open(arguments.body_file, "rb") as handle:
            body = handle.read()
    try:
        connection.request(arguments.method, arguments.path, body=body, headers=headers)
        response = connection.getresponse()
        text = response.read().decode("utf-8")
        return {
            "status": response.status,
            "headers": {name.lower(): value for name, value in response.getheaders()},
            "body": text,
        }
    finally:
        connection.close()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--source", required=True, help="the address the request is sent from")
    parser.add_argument("--token", help="the bearer token; left out, no Authorization is sent")
    parser.add_argument("--asserted", help="the X-3GPP-Asserted-Identity value; left out, none is sent")
    parser.add_argument("--content-type")
    parser.add_argument("--body-file")
    parser.add_argument("--header", action="append", default=[], help="'Name: value', repeatable")
    parser.add_argument("method")
    parser.add_argument("path")
    arguments = parser.parse_args(argv)
    json.dump(request(arguments), sys.stdout)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
