# siphon-pbx's REGISTER handler — the one, minimal script in the deployment.
#
# Calls need no script: `control.inbound` hands every INVITE to siphon-pbx over the control plane.
# REGISTER is the thing siphon-sip cannot do from config, because it has no native registrar, so this
# script handles it. It authenticates each REGISTER against the database credential backend
# (`auth.backend: database`, the `sip_credentials` view siphon-pbx fills with each extension's HA1
# digests) using the address-of-record's own SIP domain as the digest realm — so every organisation's
# phones authenticate under their own domain against the one shared view — and stores the binding. It
# registers no `@b2bua.on_invite`, so every INVITE is left to `control.inbound`.
#
# It also pushes registration state back to siphon-pbx over the http extension: which extensions are
# registered (`@registrar.on_change`) and whether each registering trunk's outbound registration is up
# (`@registration.on_change`), so siphon-pbx can show it, because the control plane does not surface
# registrations to a control app yet. The push is authenticated with the shared registration token and
# is best-effort: it never delays or fails a REGISTER, and it is skipped when the http extension or the
# token is not present (a UI-only or older build).
#
# This file is written by siphon-pbx and mounted read-only. Do not edit it here.

import json
import os

from siphon import auth, log, proxy, registrar

# The http extension and the outbound-registration namespace are only present on a siphon binary built
# with them (siphon-bin is), and `registration` only becomes real when a `registrant:` block is
# configured. Absent either, state pushing is disabled and REGISTER handling is unaffected.
try:
    from siphon import http
except ImportError:
    http = None
try:
    from siphon import registration
except ImportError:
    registration = None

# siphon-pbx's own HTTP listener, reached over loopback in the shared network namespace, and the shared
# token siphon-pbx requires on the ingest routes (created by init-secrets, mounted read-only).
INTERNAL_URL = os.environ.get("SIPHON_PBX_INTERNAL_URL", "http://127.0.0.1:8080")
TOKEN_PATH = os.environ.get("SIPHON_PBX_REGISTRATION_TOKEN_FILE", "/secrets/registration_token")


def _read_token():
    try:
        with open(TOKEN_PATH) as handle:
            token = handle.read().strip()
            return token or None
    except OSError:
        return None


REGISTRATION_TOKEN = _read_token()
PUSH_ENABLED = http is not None and REGISTRATION_TOKEN is not None
if not PUSH_ENABLED:
    log.info(
        "registration-state push is disabled (no http extension or no registration token); "
        "registrations are logged only"
    )


async def _push(path, payload):
    # Best-effort: any failure is logged and swallowed, so a registration is never held up by it.
    if not PUSH_ENABLED:
        return
    try:
        body = json.dumps(payload).encode()
        headers = {
            "Authorization": f"Bearer {REGISTRATION_TOKEN}",
            "Content-Type": "application/json",
        }
        async with http.Client(base_url=INTERNAL_URL, timeout_ms=3000) as client:
            response = await client.post(path, body=body, headers=headers)
        if response.status >= 300:
            log.warn(f"registration push to {path} was refused: {response.status}")
    except Exception as error:  # noqa: BLE001 — a push must never break registration handling
        log.warn(f"registration push to {path} failed: {error}")


@registrar.on_change
async def registration_changed(aor, event_type, contacts):
    # The authoritative registration state — an extension registering, refreshing, deregistering or
    # expiring. The registrar hands the whole current contact set, so it is pushed as is; siphon-pbx
    # replaces what it holds, and an empty set (a deregister or expiry) reads as offline.
    log.info(f"registration {event_type}: {aor} ({len(contacts)} contact(s))")
    await _push(
        "/internal/registrations",
        {
            "aor": aor,
            "event": event_type,
            "contacts": [
                {
                    "contact": contact.uri,
                    "source": contact.received,
                    "expires_secs": contact.expires,
                }
                for contact in contacts
            ],
        },
    )


async def trunk_registration_changed(aor, event_type, state):
    # A registering trunk's outbound registration to its carrier changed. `state` carries expires_in,
    # failure_count, the registrar, and status_code on a failure.
    log.info(f"trunk registration {event_type}: {aor}")
    refreshed = event_type in ("registered", "refreshed")
    await _push(
        "/internal/trunk-registrations",
        {
            "aor": aor,
            "event": event_type,
            "expires_secs": state.get("expires_in") if refreshed else None,
            "failure_count": state.get("failure_count", 0),
            "status_code": state.get("status_code"),
        },
    )


# Only when the outbound-registration namespace is real (a registrant block is configured); on the
# stub its methods raise, which must not break loading the script.
if registration is not None:
    try:
        registration.on_change(trunk_registration_changed)
    except Exception as error:  # noqa: BLE001
        log.info(f"outbound trunk registration state will not be reported here: {error}")


@proxy.on_request("REGISTER")
async def register(request):
    # Every REGISTER is logged, with the organisation it belongs to, so a phone that fails to register
    # is not invisible and each tenant's registrations are told apart.
    to_uri = request.to_uri
    # The realm is the AoR's own SIP domain, so a phone of organisation A authenticates under A's domain
    # and one of organisation B under B's — each matching the realm its HA1 in the sip_credentials view
    # was computed for. That domain is the tenant the registration belongs to.
    realm = to_uri.host
    aor = f"{to_uri.user}@{realm}"
    source = f"{request.source_ip}:{request.source_port}/{request.transport}"
    credentialed = request.has_header("Authorization")
    log.info(
        f"REGISTER {aor} tenant={realm} from {source} "
        f"{'with credentials' if credentialed else 'unauthenticated'} ua={request.user_agent}"
    )

    # `await`, not a bare call: from 1.10.0 this API is awaitable, and an un-awaited call returns a
    # coroutine, which is truthy — so `if not ...` would never be taken and every REGISTER would be
    # treated as authenticated. The handler is `async def` for the same reason.
    if not await auth.require_digest(request, realm=realm):
        # A 401 challenge has been sent; the phone retries with credentials. A REGISTER that already
        # carried credentials and still fails is a wrong password or a misconfigured authentication
        # name (a common one: an empty auth username) — the failure worth seeing, not a silent 401.
        if credentialed:
            log.warn(
                f"REGISTER {aor} tenant={realm} from {source} rejected: credentials not accepted"
            )
        return

    request.fix_nated_register()  # store the source the REGISTER really came from, not a NATed Contact
    registrar.save(request)  # sends the 200 OK with the granted Expires
    log.info(f"REGISTER {aor} tenant={realm} from {source} accepted")
