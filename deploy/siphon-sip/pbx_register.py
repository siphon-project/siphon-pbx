# siphon-pbx's REGISTER handler — the one, minimal script in the deployment.
#
# Calls need no script: `control.inbound` hands every INVITE to siphon-pbx over the control plane.
# REGISTER is the only thing siphon-sip cannot do from config, because it has no native registrar, so
# this script handles it and nothing else. It authenticates each REGISTER against the database
# credential backend (`auth.backend: database`, the `sip_credentials` view siphon-pbx fills with each
# extension's HA1 digests) using the address-of-record's own SIP domain as the digest realm — so every
# organisation's phones authenticate under their own domain against the one shared view — and stores the
# binding. It registers no `@b2bua.on_invite`, so every INVITE is left to `control.inbound`.
#
# This file is written by siphon-pbx and mounted read-only. Do not edit it here.

from siphon import auth, proxy, registrar


@proxy.on_request("REGISTER")
def register(request):
    # The realm is the AoR's own domain (the To-URI host), so a phone of organisation A authenticates
    # under A's SIP domain and one of organisation B under B's — each matching the realm its HA1 in the
    # sip_credentials view was computed for.
    realm = request.to_uri.host
    if not auth.require_digest(request, realm=realm):
        return  # the 401 challenge has been sent; the phone retries with credentials
    request.fix_nated_register()  # store the source the REGISTER really came from, not a NATed Contact
    registrar.save(request)  # sends the 200 OK with the granted Expires
