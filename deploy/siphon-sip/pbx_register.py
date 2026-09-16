# siphon-pbx's REGISTER handler — the one, minimal script in the deployment.
#
# Calls need no script: `control.inbound` hands every INVITE to siphon-pbx over the control plane.
# REGISTER is the thing siphon-sip cannot do from config, because it has no native registrar, so this
# script handles it. It authenticates each REGISTER against the database credential backend
# (`auth.backend: database`, the `sip_credentials` view siphon-pbx fills with each extension's HA1
# digests) using the address-of-record's own SIP domain as the digest realm — so every organisation's
# phones authenticate under their own domain against the one shared view — and stores the binding. It
# also logs every REGISTER and every registration change, so a phone that fails to register is not
# invisible while siphon-pbx cannot yet see registrations over the control plane. It registers no
# `@b2bua.on_invite`, so every INVITE is left to `control.inbound`.
#
# This file is written by siphon-pbx and mounted read-only. Do not edit it here.

from siphon import auth, log, proxy, registrar


@registrar.on_change
def registration_changed(aor, event_type, contacts):
    # The authoritative registration state — an extension registering, refreshing, deregistering or
    # expiring — logged so it is visible even when no REGISTER reaches the handler below (an expiry, a
    # rebind). siphon-pbx will show this in the UI once the control plane surfaces registration events;
    # until then it is here in the log.
    log.info(f"registration {event_type}: {aor} ({len(contacts)} contact(s))")


@proxy.on_request("REGISTER")
def register(request):
    # Every REGISTER is logged, with the organisation it belongs to, so a phone that fails to register
    # is not invisible and each tenant's registrations are told apart. siphon-pbx cannot see
    # registrations itself yet (the control plane does not surface them), so this is where they show.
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

    if not auth.require_digest(request, realm=realm):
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
