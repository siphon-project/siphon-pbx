# siphon-pbx's REGISTER and SUBSCRIBE handler — the one, minimal script in the deployment.
#
# Calls are siphon-pbx's: every INVITE is handed to it over the control plane. The one thing this script
# adds is a digest for a phone that calls on a connection it did not register on (see `invite` below).
# REGISTER is the thing siphon-sip cannot do from config, because it has no native registrar, so this
# script handles it. A REGISTER an S-CSCF sends on ISC (a third-party REGISTER, TS 24.229 5.4.1.7,
# telling which of an IMS line's devices registered to the IMS) is handed to siphon-pbx instead, which
# trusts it by the S-CSCF's address as it trusts a call the S-CSCF hands over. It authenticates each REGISTER against the database credential backend
# (`auth.backend: database`, the `sip_credentials` view siphon-pbx fills with each extension's HA1
# digests) using the address-of-record's own SIP domain as the digest realm — so every organisation's
# phones authenticate under their own domain against the one shared view — and stores the binding.
#
# SUBSCRIBE is here for the same reason: a subscription is a SIP dialog siphon-sip holds
# (`proxy.subscribe_state`), while what a subscriber is allowed to watch and what the NOTIFY says are
# siphon-pbx's, because that is where the organisations and the mailboxes are. Only the message-summary
# package (RFC 3842, the message-waiting light on a desk phone) is served; anything else is answered
# 489 rather than accepted and left silent.
#
# Registration state is not pushed from here. siphon-pbx reads it over the control plane, which reports
# every binding with the source it registered from and numbers every change, so there is no
# `@registrar.on_change` or `@registration.on_change` handler in this script. What remains needs a
# script because siphon-sip has no REGISTER handling of its own: without a handler it answers REGISTER
# 405, so the digest and the `registrar.save` below are this script's.
#
# The script keeps no state of its own. Everything durable is siphon-pbx's, over the http hop, and every
# SIP dialog is siphon-sip's, in `proxy.subscribe_state`. So there is no module-level table here.
#
# Every siphon API that waits on the network is awaitable from 1.10.0, and an un-awaited call returns a
# coroutine, which is truthy — so `auth.require_digest`, `subscribe_state.get`, `handle.notify` and
# `handle.terminate` are all awaited here, and every handler that reaches one is `async def`. Handlers
# are registered per method, so nothing but REGISTER and SUBSCRIBE pays for asyncio dispatch.
#
# The three that are deliberately *not* awaited are not oversights. `registrar.save` answers the REGISTER
# synchronously and returns whether it stored the binding. `subscribe_state.accept` is synchronous too,
# and has to be: it stages the 200 and hands back the handle that holds it. And `subscribe_state`'s
# `local_count` is a property over local state, so there is nothing in it to wait for. From siphon-sip
# 1.11.0 that is true of every `SubscribeHandle` property as well — they used to fall back to the shared
# cache, which could pin the asyncio driver from inside a property that cannot be awaited.
#
# This file is written by siphon-pbx and mounted read-only. Do not edit it here.

import json
import os
from hmac import compare_digest

from siphon import auth, b2bua, log, proxy, registrar

# The http extension is only present on a siphon binary built with it (siphon-bin is). Absent it, nothing
# here can reach siphon-pbx, and REGISTER handling is unaffected.
try:
    from siphon import http
except ImportError:
    http = None

# siphon-pbx's own HTTP listener, reached over loopback in the shared network namespace, and the shared
# token siphon-pbx requires on the ingest routes (created by init-secrets, mounted read-only).
INTERNAL_URL = os.environ.get("SIPHON_PBX_INTERNAL_URL", "http://127.0.0.1:9109")
TOKEN_PATH = os.environ.get("SIPHON_PBX_REGISTRATION_TOKEN_FILE", "/secrets/registration_token")


def _read_token():
    try:
        with open(TOKEN_PATH) as handle:
            token = handle.read().strip()
            return token or None
    except OSError:
        return None


REGISTRATION_TOKEN = _read_token()
SIPHON_PBX_REACHABLE = http is not None and REGISTRATION_TOKEN is not None
if not SIPHON_PBX_REACHABLE:
    log.info(
        "siphon-pbx cannot be reached from here (no http extension or no registration token), so neither "
        "the deployment's geo rules nor an organisation's access rules are applied to a REGISTER"
    )


async def _post(path, payload):
    # The one way this script talks to siphon-pbx: its internal routes on loopback, with the shared
    # token. Returns the response, or None when it could not be sent at all.
    body = json.dumps(payload).encode()
    headers = {
        "Authorization": f"Bearer {REGISTRATION_TOKEN}",
        "Content-Type": "application/json",
    }
    async with http.Client(base_url=INTERNAL_URL, timeout_ms=3000) as client:
        return await client.post(path, body=body, headers=headers)


# The S-CSCF's third-party REGISTERs (TS 24.229 5.4.1.7): which devices of an IMS line registered to the
# IMS. Answered here, never bound in the registrar.
IMS_REGISTRATION_PATH = "/internal/ims-registrations"


def _third_party(request):
    """Whether a REGISTER is a third-party registration: From names somebody other than To (RFC 3261
    section 10.2, "the same as the To header field unless the request is a third-party registration"),
    and it carries no credentials. An S-CSCF telling an application server of a user's registration
    sends exactly that. Whether it really came from an S-CSCF is siphon-pbx's to decide, by its source."""
    if request.has_header("Authorization"):
        return False
    sender, user = request.from_uri, request.to_uri
    if sender is None or user is None:
        return False
    return (sender.user, (sender.host or "").lower()) != (user.user, (user.host or "").lower())


async def _third_party_register(request, source):
    """A third-party REGISTER from an S-CSCF: handed to siphon-pbx whole, and answered with what it
    said. Never challenged (the IMS authenticated the user, and siphon-pbx trusts the S-CSCF by its
    address) and never bound here: the user's phones are registered to the S-CSCF, not to this PBX."""
    to = request.get_header("To")
    if not SIPHON_PBX_REACHABLE:
        log.warn(f"third-party REGISTER for {to} from {source} not served: no way to reach siphon-pbx")
        request.reply(503, "Service Unavailable")
        return
    body = None
    if (request.content_type or "").split(";", 1)[0].strip().lower() == "message/sip":
        raw = request.body
        body = raw.decode("utf-8", errors="replace") if raw else None
    status, _answer = await _ask(
        IMS_REGISTRATION_PATH,
        {
            "source": request.source_ip,
            "to": to,
            # The implicit registration set: a handset without an ISIM registers an identity made from
            # its IMSI, and the IMS line's identity is one of these.
            "associated": request.get_header("P-Associated-URI"),
            "expires": request.get_header("Expires"),
            "body": body,
            "access_network_info": request.get_header("P-Access-Network-Info"),
        },
        f"the third-party REGISTER for {to}",
    )
    if status == 200:
        log.info(f"third-party REGISTER for {to} from {source} recorded")
        request.reply(200, "OK")
    elif status == 403:
        log.warn(f"third-party REGISTER for {to} from {source} refused: not from an S-CSCF")
        request.reply(403, "Forbidden")
    elif status == 404:
        log.info(f"third-party REGISTER for {to} from {source} refused: no IMS line has that identity")
        request.reply(404, "Not Found")
    elif status == 400:
        log.warn(f"third-party REGISTER for {to} from {source} refused: not one siphon-pbx can read")
        request.reply(400, "Bad Request")
    elif status == 0:
        request.reply(503, "Service Unavailable")
    else:
        log.warn(f"third-party REGISTER for {to} from {source} could not be recorded: {status}")
        request.reply(500, "Server Internal Error")


# Whether a REGISTER may come from the address it came from: the deployment's own country and network rules,
# then the realm's organisation's own access rules, both of which siphon-pbx holds.
REGISTRATION_ACCESS_PATH = "/internal/registration-access"


async def _source_allowed(request, aor, realm, source):
    """Whether the deployment and the realm's organisation let a phone register from this REGISTER's source.

    siphon-pbx decides the deployment's own country and network rules first, whatever the realm, then the
    realm's organisation's own access rules; either answers `403`.

    Asked only once the digest has passed, so a stranger's unauthenticated REGISTER costs siphon-pbx
    nothing, and the realm is then one whose credential the phone holds: only that organisation's rules are
    read, so no organisation can refuse another's phones.

    **Fails open.** Only a `403` refuses. siphon-pbx being unreachable (restarting, say), or answering
    anything else, registers the phone anyway and says so, because a refusal on an outage would take every
    phone on the deployment off at its next refresh. The rules are the organisation's preference about its
    own phones; they are not what authenticates them, the digest above is.
    """
    if not SIPHON_PBX_REACHABLE:
        return True
    status, _ = await _ask(
        REGISTRATION_ACCESS_PATH,
        {"realm": realm, "source": request.source_ip},
        f"whether {aor} may register from {source}",
    )
    if status == 204:
        return True
    if status == 403:
        return False
    log.warn(
        f"REGISTER {aor} tenant={realm} from {source}: the access rules could not be "
        f"checked (siphon-pbx said {status}); registering it anyway"
    )
    return True


@proxy.on_request("REGISTER")
async def register(request):
    # A third-party REGISTER from an S-CSCF is not a phone registering here: it says which of an IMS
    # line's devices registered to the IMS. It is told apart before any digest is asked for.
    if _third_party(request):
        await _third_party_register(
            request, f"{request.source_ip}:{request.source_port}/{request.transport}"
        )
        return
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

    # The organisation's own access rules, after the digest and before anything is stored. A binding already
    # held is not torn down by a new rule: it lapses at its expiry, because its refresh is refused here.
    if not await _source_allowed(request, aor, realm, source):
        log.warn(
            f"REGISTER {aor} tenant={realm} from {source} refused by the access rules "
            f"(the deployment's country and network rules or the organisation's own; siphon-pbx's log says which)"
        )
        request.reply(403, "Forbidden")
        return

    request.fix_nated_register()  # store the source the REGISTER really came from, not a NATed Contact
    # `save()` answers the REGISTER either way, and says which it did by what it returns: the 200 OK with
    # the granted Expires when it stored the binding, or its own refusal when the registrar declined one —
    # 403 for a Contact registered under another extension's address-of-record, 423 below the shortest
    # registration, 503 past the contacts an extension may hold, 404 for an unusable AoR. It is
    # synchronous, so there is nothing to await here; it is the return value that must not be dropped.
    # This log is the only place a refused REGISTER is visible in this deployment, so it says refused when
    # it was refused: a phone that cannot register is debugged from here.
    if registrar.save(request):
        log.info(f"REGISTER {aor} tenant={realm} from {source} accepted")
    else:
        log.warn(
            f"REGISTER {aor} tenant={realm} from {source} refused by the registrar; "
            f"its own warning says which rule"
        )




# ---------------------------------------------------------------------------
# Message-waiting indication (RFC 3842), the `message-summary` event package
# ---------------------------------------------------------------------------
#
# A desk phone subscribes to its own address-of-record and is told how many messages its mailbox holds;
# the light on the phone follows the unheard count. The split: siphon-sip owns the dialog, the digest and
# the NOTIFY; siphon-pbx owns the organisations and the mailboxes, so it decides whether the subscriber
# may watch the resource and renders the body. Nothing here knows what a message summary looks like —
# the body is bytes from siphon-pbx, so there is one implementation of RFC 3842 for the first NOTIFY and
# for every later one.
#
# This script keeps no subscriptions of its own. `proxy.subscribe_state` owns each dialog, its expiry and
# its refresh; siphon-pbx keeps the index from an extension to the dialogs watching it, because it is the
# side that knows when a mailbox changed and the side whose state survives a restart. So there are two
# directions on this hop and no third copy of anything:
#
#   accepted / ended  ->  siphon-pbx, over the http extension's client, on the internal routes
#   a mailbox changed <-  siphon-pbx, over the http extension's server, on the route below
#
# A push names a dialog by the id `subscribe_state` handed out. If siphon-sip no longer holds it (it
# lapsed, or this process restarted and its dialogs went with it) the route answers 404 and siphon-pbx
# drops the index entry; the phone's next SUBSCRIBE re-establishes both. That is also what makes a light
# come right after any hiccup: every accepted SUBSCRIBE, refresh included, carries the current summary.

# The packages served, and the body type each carries.
MESSAGE_SUMMARY = "message-summary"
MESSAGE_SUMMARY_TYPE = "application/simple-message-summary"

# The busy lamp (RFC 4235): a phone watches another extension of its own organisation and is told whether
# it is idle, ringing or in a call. Who may watch whom is siphon-pbx's decision, not this script's — see
# DIALOG_PATH below. Unlike message-waiting, the subscriber and the resource are normally different
# extensions, which is the whole point of a lamp.
DIALOG = "dialog"
DIALOG_TYPE = "application/dialog-info+xml"

# What an `Allow-Events` on a refusal names, so a phone asking for something else learns what is here
# rather than only that it guessed wrong. Both packages, in the order they were added.
SERVED_PACKAGES = f"{MESSAGE_SUMMARY}, {DIALOG}"

# siphon-pbx's internal routes: what a subscriber may watch and what the body says, and the index.
SUMMARY_PATH = "/internal/message-waiting"
# The same question for an IMS subscriber whose SUBSCRIBE an S-CSCF handed over on ISC. There is no digest
# to check: the IMS authenticated the subscriber, and siphon-pbx trusts the request by the S-CSCF's source
# address, exactly as it trusts a call the S-CSCF hands over.
IMS_SUMMARY_PATH = "/internal/message-waiting/ims"
SUBSCRIBED_PATH = "/internal/message-waiting/subscribed"
ENDED_PATH = "/internal/message-waiting/ended"

# The busy lamp's three. The first is the only one of the six that decides whether one extension may
# watch *another*, which is where the boundary between two organisations on one deployment is enforced:
# this script proves the subscriber holds the organisation's credential, and siphon-pbx decides whether
# both ends belong to that organisation.
DIALOG_PATH = "/internal/dialog-state"
DIALOG_SUBSCRIBED_PATH = "/internal/dialog-state/subscribed"
DIALOG_ENDED_PATH = "/internal/dialog-state/ended"

# The subscription lengths granted. A phone asking for longer is held to the longest; one asking for less
# than the shortest is told the minimum. RFC 6665 section 4.2.1 forbids granting longer than asked, so
# the granted value is never rounded up.
SHORTEST_SUBSCRIPTION_SECS = 60
LONGEST_SUBSCRIPTION_SECS = 3600

# A dialog subscription is granted far less than a message-waiting one, and the reason is siphon-pbx's,
# not SIP's: it holds the index of who is watching what in memory, because everything in that index is
# derived from subscribe dialogs siphon-sip itself loses on restart. So a siphon-pbx restart leaves a
# lamp stale until each phone's next refresh, and this number is that window. Five minutes of a wrong
# lamp, not an hour. Do not raise it to match the message-waiting pair.
DIALOG_LONGEST_SUBSCRIPTION_SECS = 300

# How many subscribe dialogs this node holds before it refuses a new one. The count is siphon-sip's own
# (`subscribe_state.local_count`), not a tally kept here, so it cannot drift from what is really held. It
# is a live read of local state and reaches no network, so it stays a property rather than something to
# await.
MAX_SUBSCRIPTIONS = 2000

# Serving either package needs the http extension in both directions: its client to ask siphon-pbx, its
# server for the route siphon-pbx pushes to. Without it, or without the shared token, a subscription could
# be accepted and then left silent, so none is accepted at all: SUBSCRIBE is left to siphon-sip, which
# answers it 405. The busy lamp needs that client for a second reason — it is what asks who may watch
# whom, and this script has no way to decide that by itself.
SUBSCRIPTIONS_ENABLED = SIPHON_PBX_REACHABLE


def _bearer(request):
    """The token in an `Authorization: Bearer` header, or None."""
    value = request.header("authorization") or ""
    scheme, _, token = value.partition(" ")
    if scheme.lower() != "bearer":
        return None
    token = token.strip()
    return token or None


async def _ask(path, payload, what):
    """POST to one of siphon-pbx's internal routes. The status, and the decoded answer if there is one.

    `(0, None)` means siphon-pbx could not be asked at all, which is not the same as a refusal and is
    never treated as one.
    """
    try:
        response = await _post(path, payload)
    except Exception as error:  # noqa: BLE001 — an unreachable siphon-pbx is a 503, not a crash
        log.warn(f"{what} could not be read from siphon-pbx: {error}")
        return 0, None
    if response.status != 200:
        return response.status, None
    try:
        return 200, json.loads(response.body)
    except ValueError as error:
        log.warn(f"{what} came back unreadable: {error}")
        return 0, None


async def subscribe(request):
    """A SUBSCRIBE. Answered, always: handed to the package it asks for, or refused with a reason.

    One handler is registered for the method, so a second event package branches here rather than
    registering again. The parameters on an `Event` header are dropped before the comparison: a phone
    may send `dialog;id=blf`, and the package is the part before the first semicolon.
    """
    event = (request.get_header("Event") or "").split(";", 1)[0].strip().lower()
    if event == MESSAGE_SUMMARY:
        await _subscribe_message_summary(request)
    elif event == DIALOG:
        await _subscribe_dialog(request)
    else:
        # Not a package served here. Saying which ones are beats a bare refusal.
        request.set_reply_header("Allow-Events", SERVED_PACKAGES)
        request.reply(489, "Bad Event")


async def _subscribe_message_summary(request):
    """A SUBSCRIBE for the message-waiting package (RFC 3842)."""
    accept = request.get_header("Accept")
    if accept and not _accepts(accept, MESSAGE_SUMMARY_TYPE):
        request.reply(406, "Not Acceptable")
        return
    resource = request.to_uri
    realm = resource.host if resource else None
    extension = resource.user if resource else None
    if not realm or not extension:
        request.reply(404, "Not Found")
        return
    source = f"{request.source_ip}:{request.source_port}/{request.transport}"

    # Handed over by an S-CSCF on ISC (RFC 5502): an IMS subscriber watching its own mailbox. Whether the
    # request really came from an S-CSCF, and whose mailbox the served user is, are siphon-pbx's to say;
    # a P-Served-User from anywhere else is refused there rather than believed here.
    served_user = request.get_header("P-Served-User")
    organisation = None
    summary = None
    if served_user:
        status, summary = await _ask(
            IMS_SUMMARY_PATH,
            {
                "source": request.source_ip,
                # As received: siphon-pbx reads the identity out of it, parameters and all.
                "served_user": served_user,
                "resource": f"sip:{extension}@{realm}",
            },
            f"the message summary of IMS subscriber {served_user}",
        )
        if status != 200:
            _refuse(request, status, extension, realm, source)
            return
        organisation = summary["organisation"]
        realm = summary["realm"]
        extension = summary["extension"]
    # The realm is the resource's own SIP domain, so the digest proves the subscriber holds *that*
    # organisation's credential for that username: a phone of another organisation cannot reach the
    # checks below carrying this organisation's identity.
    elif not await auth.require_digest(request, realm=realm):
        if request.has_header("Authorization"):
            log.warn(
                f"SUBSCRIBE {extension}@{realm} from {source} rejected: credentials not accepted"
            )
        return

    expires_header = request.get_header("Expires")
    try:
        requested = LONGEST_SUBSCRIPTION_SECS if expires_header is None else int(expires_header)
    except ValueError:
        request.reply(400, "Bad Request")
        return
    if requested < 0:
        request.reply(400, "Bad Request")
        return

    if requested == 0:
        # An unsubscribe: the 200 goes out, then the final NOTIFY says the subscription is over. That
        # order is siphon-sip's from 1.11.0 — `accept` stages the 200 and the handle holds every NOTIFY
        # sent while this handler runs behind it — so nothing here has to arrange it.
        handle = proxy.subscribe_state.accept(request, expires=0)
        if handle is None:
            return  # 481, already sent: an in-dialog request for a dialog this node does not hold
        await _forget(handle.id, realm, extension, organisation)
        await handle.terminate(reason="deactivated")
        log.info(f"message-summary subscription {extension}@{realm} from {source} ended")
        return
    if requested < SHORTEST_SUBSCRIPTION_SECS:
        request.set_reply_header("Min-Expires", str(SHORTEST_SUBSCRIPTION_SECS))
        request.reply(423, "Interval Too Brief")
        return
    granted = min(requested, LONGEST_SUBSCRIPTION_SECS)

    if organisation is None:
        status, summary = await _ask(
            SUMMARY_PATH,
            {"realm": realm, "subscriber": request.auth_user or "", "target": extension},
            f"the message summary of {extension}@{realm}",
        )
        if status != 200:
            _refuse(request, status, extension, realm, source)
            return
    # After the await, not before it: another subscription may have been accepted while this one waited.
    # A refresh is already counted, and telling one from the other is what the To-tag is for.
    if request.to_tag is None and proxy.subscribe_state.local_count >= MAX_SUBSCRIPTIONS:
        log.warn(
            f"message-summary subscription {extension}@{realm} from {source} refused: "
            f"this node already holds {MAX_SUBSCRIPTIONS}"
        )
        request.reply(503, "Subscription Capacity Reached")
        return

    handle = proxy.subscribe_state.accept(request, expires=granted)
    if handle is None:
        return  # 481, already sent

    # Indexed before the first NOTIFY, so a phone that has been told anything is a phone siphon-pbx can
    # tell again. A subscription it cannot record is one that would go quiet, so it is ended instead of
    # left looking accepted; `probation` is RFC 6665's "the resource is there, try again shortly".
    subscribed = {
        "realm": realm,
        "extension": extension,
        "dialog": handle.id,
        "expires_secs": granted,
    }
    if organisation is not None:
        # An IMS domain may be shared by several organisations, so it cannot say whose this is.
        subscribed["organisation"] = organisation
    recorded, _ = await _ask(
        SUBSCRIBED_PATH, subscribed, f"the subscription of {extension}@{realm}"
    )
    if recorded not in (200, 204):
        log.warn(
            f"message-summary subscription {extension}@{realm} from {source} could not be recorded "
            f"(siphon-pbx said {recorded}); ending it rather than leaving it silent"
        )
        await handle.terminate(reason="probation")
        return
    log.info(
        f"message-summary subscription {extension}@{realm} from {source} accepted for {granted}s"
    )
    # RFC 6665 section 4.1.2.3: the first NOTIFY follows the 200 immediately, on a refresh as well. It
    # really does follow it from siphon-sip 1.11.0: the handle `accept` returned holds this NOTIFY until
    # the handler returns and the staged 200 has gone. Before that the NOTIFY overtook the 200, which the
    # subscriber had to tolerate; a subscriber still must (RFC 6665 allows either order from a notifier
    # that has not read this), but nothing here sends one out of order any more.
    if not await handle.notify(body=summary["body"], content_type=summary["content_type"]):
        log.warn(f"the first NOTIFY for {extension}@{realm} was not sent; ending the subscription")
        await _forget(handle.id, realm, extension, organisation)


def _accepts(accept_header, body_type):
    """Whether an Accept header can take `body_type`.

    An Accept header naming neither the body type nor a wildcard cannot be answered (RFC 6665 section
    4.4.1). No Accept header at all means the package's default type, which is each package's own, so
    the caller only asks when there is a header to read.
    """
    for offered in accept_header.split(","):
        kind = offered.split(";", 1)[0].strip().lower()
        if kind in (body_type, "*/*", "application/*"):
            return True
    return False


async def _subscribe_dialog(request):
    """A SUBSCRIBE for the dialog package (RFC 4235): a busy lamp watching another extension.

    The shape is message-waiting's, with one difference that matters: the subscriber and the resource are
    normally *different* extensions, so there is no self-only rule here. What replaces it is siphon-pbx's
    answer at DIALOG_PATH, which requires both ends to belong to the one organisation the realm resolves
    to. This script's job is to prove the subscriber holds that organisation's credential for the
    username it claims, which is what the digest below does.
    """
    accept = request.get_header("Accept")
    if accept and not _accepts(accept, DIALOG_TYPE):
        request.reply(406, "Not Acceptable")
        return
    resource = request.to_uri
    realm = resource.host if resource else None
    target = resource.user if resource else None
    if not realm or not target:
        request.reply(404, "Not Found")
        return
    source = f"{request.source_ip}:{request.source_port}/{request.transport}"

    # The realm is the resource's own SIP domain, so a phone of another organisation cannot reach the
    # checks below carrying this organisation's identity. It is also what tells siphon-pbx which
    # organisation to resolve both ends against.
    if not await auth.require_digest(request, realm=realm):
        if request.has_header("Authorization"):
            log.warn(f"SUBSCRIBE {target}@{realm} from {source} rejected: credentials not accepted")
        return

    # Who is asking, as the digest proved them — never what the request claimed in its From. This is the
    # value siphon-pbx checks against the organisation, so taking it from anywhere else would be the
    # whole authorisation decision made on a header anyone can write.
    subscriber = request.auth_user or ""

    expires_header = request.get_header("Expires")
    try:
        requested = (
            DIALOG_LONGEST_SUBSCRIPTION_SECS if expires_header is None else int(expires_header)
        )
    except ValueError:
        request.reply(400, "Bad Request")
        return
    if requested < 0:
        request.reply(400, "Bad Request")
        return

    if requested == 0:
        # An unsubscribe: the 200 goes out, then the final NOTIFY says the subscription is over.
        handle = proxy.subscribe_state.accept(request, expires=0)
        if handle is None:
            return  # 481, already sent: an in-dialog request for a dialog this node does not hold
        await _forget_dialog(handle.id, realm, target)
        await handle.terminate(reason="deactivated")
        log.info(f"dialog subscription {target}@{realm} from {source} ended")
        return
    if requested < SHORTEST_SUBSCRIPTION_SECS:
        request.set_reply_header("Min-Expires", str(SHORTEST_SUBSCRIPTION_SECS))
        request.reply(423, "Interval Too Brief")
        return
    granted = min(requested, DIALOG_LONGEST_SUBSCRIPTION_SECS)

    # May this subscriber watch this extension? Asked before anything is accepted, so a refusal costs no
    # dialog and the phone is told which rule refused it.
    status, _ = await _ask(
        DIALOG_PATH,
        {"realm": realm, "subscriber": subscriber, "target": target},
        f"whether {subscriber}@{realm} may watch {target}",
    )
    if status not in (200, 204):
        _refuse_dialog(request, status, subscriber, target, realm, source)
        return

    # After the await, for the reason the message-waiting path gives: another subscription may have been
    # accepted while this one waited, and a refresh is already counted.
    if request.to_tag is None and proxy.subscribe_state.local_count >= MAX_SUBSCRIPTIONS:
        log.warn(
            f"dialog subscription {target}@{realm} from {source} refused: "
            f"this node already holds {MAX_SUBSCRIPTIONS}"
        )
        request.reply(503, "Subscription Capacity Reached")
        return

    handle = proxy.subscribe_state.accept(request, expires=granted)
    if handle is None:
        return  # 481, already sent

    # Recorded and given its first document in one step, because the version the document carries counts
    # per subscription and the subscription does not exist until the accept above.
    recorded, document = await _ask(
        DIALOG_SUBSCRIBED_PATH,
        {
            "realm": realm,
            "extension": target,
            "dialog": handle.id,
            "expires_secs": granted,
        },
        f"the dialog subscription of {target}@{realm}",
    )
    if recorded != 200 or not document:
        # A subscription siphon-pbx cannot record is one that would go quiet, so it is ended rather than
        # left looking accepted. `probation` is RFC 6665's "the resource is there, try again shortly",
        # which is the right answer when this node is simply full.
        log.warn(
            f"dialog subscription {target}@{realm} from {source} could not be recorded "
            f"(siphon-pbx said {recorded}); ending it rather than leaving it silent"
        )
        await handle.terminate(reason="probation")
        return
    log.info(
        f"dialog subscription {target}@{realm} from {source} accepted for {granted}s "
        f"(watcher {subscriber})"
    )
    # RFC 6665 section 4.1.2.3: the first NOTIFY follows the 200 immediately, on a refresh as well. It is
    # also what makes a lamp come right after any hiccup, since every accepted SUBSCRIBE carries the
    # extension's state as it is now.
    if not await handle.notify(body=document["body"], content_type=document["content_type"]):
        log.warn(f"the first dialog NOTIFY for {target}@{realm} was not sent; ending the subscription")
        await _forget_dialog(handle.id, realm, target)


async def _forget_dialog(dialog, realm, extension):
    """Tell siphon-pbx a dialog subscription is over, so it stops pushing to a dialog that has gone."""
    ended, _ = await _ask(
        DIALOG_ENDED_PATH,
        {"realm": realm, "extension": extension, "dialog": dialog},
        f"the end of {extension}@{realm}'s dialog subscription",
    )
    if ended not in (200, 204):
        log.warn(
            f"siphon-pbx still has {extension}@{realm}'s dialog subscription (said {ended}); "
            f"it is dropped when its expiry passes or the next push for it is refused"
        )


def _refuse_dialog(request, status, subscriber, target, realm, source):
    """What siphon-pbx answered, as SIP."""
    if status == 403:
        # Either end not being an extension of this organisation lands here. The log says both, because
        # which one it was is the difference between a misconfigured lamp key and a phone of another
        # organisation reaching for this one's.
        log.warn(
            f"SUBSCRIBE {target}@{realm} from {source} refused: {subscriber} and {target} are not "
            f"both extensions of that organisation"
        )
        request.reply(403, "Forbidden")
    elif status == 404:
        log.info(f"SUBSCRIBE {target}@{realm} from {source} refused: no such organisation")
        request.reply(404, "Not Found")
    elif status == 503:
        log.warn(f"SUBSCRIBE {target}@{realm} from {source} refused: siphon-pbx holds as many as it will")
        request.reply(503, "Subscription Capacity Reached")
    else:
        log.warn(
            f"SUBSCRIBE {target}@{realm} from {source} could not be answered: "
            f"siphon-pbx said {status}"
        )
        request.reply(503, "Service Unavailable")


async def _forget(dialog, realm, extension, organisation=None):
    """Tell siphon-pbx a subscription is over, so it stops pushing to a dialog that has gone."""
    ended_push = {"realm": realm, "extension": extension, "dialog": dialog}
    if organisation is not None:
        ended_push["organisation"] = organisation
    ended, _ = await _ask(
        ENDED_PATH, ended_push, f"the end of {extension}@{realm}'s subscription"
    )
    if ended not in (200, 204):
        # Not fatal: the row carries the expiry siphon-sip granted, and a push to a dialog that is gone
        # is answered 404 and drops it. Worth seeing, because until then it is a push that cannot land.
        log.warn(
            f"siphon-pbx still has {extension}@{realm}'s subscription (said {ended}); "
            f"it is dropped when its expiry passes or the next push for it is refused"
        )


def _refuse(request, status, extension, realm, source):
    # What siphon-pbx answered, as SIP. Anything other than a decision it made means it could not
    # answer, which is a 503 and not a refusal of the subscriber.
    if status == 403:
        log.warn(f"SUBSCRIBE {extension}@{realm} from {source} refused: not its own mailbox")
        request.reply(403, "Forbidden")
    elif status == 404:
        log.info(f"SUBSCRIBE {extension}@{realm} from {source} refused: it owns no mailbox")
        request.reply(404, "Not Found")
    else:
        log.warn(
            f"SUBSCRIBE {extension}@{realm} from {source} could not be answered: "
            f"siphon-pbx said {status}"
        )
        request.reply(503, "Service Unavailable")


async def notify_subscription(request):
    """siphon-pbx: something a phone is watching changed, tell it. The body is its, the dialog is ours.

    One handler for both packages, registered on a route each. What it does is the same either way —
    forward a body siphon-pbx rendered onto a subscribe dialog siphon-sip holds — and the package is
    already settled by the dialog the push names, so there is nothing here to branch on. It was
    `message_waiting` while there was one package.

    Loopback only (the listener binds it) and the shared token besides, because an open route here would
    let anyone make this node send SIP to a phone.
    """
    token = _bearer(request)
    if REGISTRATION_TOKEN is None or token is None or not compare_digest(token, REGISTRATION_TOKEN):
        log.warn(f"a push from {request.client} presented no usable token")
        return http.Response(status=401, body=b"")
    dialog = request.path_params.get("dialog") or ""
    try:
        pushed = json.loads(request.body())
        body = pushed["body"]
        content_type = pushed["content_type"]
    except (ValueError, KeyError, TypeError):
        return http.Response(status=400, body=b"")
    handle = await proxy.subscribe_state.get(dialog)
    if handle is None:
        # Nothing holds that dialog any more: it lapsed, or this process restarted. Saying so is what
        # makes siphon-pbx drop it instead of pushing to it forever.
        log.info(f"a document was pushed for the unknown subscription {dialog}")
        return http.Response(status=404, body=b"")
    try:
        sent = await handle.notify(body=body, content_type=content_type)
    except LookupError:
        # The same answer for the same fact, arrived at one await later: from siphon-sip 1.11.0 a send on
        # a handle whose dialog has been reaped raises rather than reviving it, and the sweeper can take
        # it between the lookup above and this send. Reported as gone, so siphon-pbx drops the index
        # entry; left to escape it would be a 500, and siphon-pbx would keep pushing to a dialog that no
        # longer exists until its expiry passed.
        log.info(f"the subscription {dialog} was reaped while a document was being pushed to it")
        return http.Response(status=404, body=b"")
    if not sent:
        log.warn(f"the NOTIFY for {dialog} was not sent")
        return http.Response(status=502, body=b"")
    log.info(f"NOTIFY sent on {dialog} ({content_type})")
    return http.Response(status=204, body=b"")


if SUBSCRIPTIONS_ENABLED:
    # One handler for the method, dispatching on the package inside; one push route per package.
    proxy.on_request("SUBSCRIBE")(subscribe)
    http.route("/message-waiting/{dialog}", methods=["POST"])(notify_subscription)
    http.route("/dialog-state/{dialog}", methods=["POST"])(notify_subscription)
    log.info(
        f"subscriptions are served for {SERVED_PACKAGES} (at most {MAX_SUBSCRIPTIONS} at a time), "
        f"and a mailbox or an extension's dialog state that changes is pushed here"
    )
else:
    # No stub: without the http extension and the shared token there is no way to read a summary, to
    # learn who may watch whom, or to be told anything changed — so a subscription of either package
    # could only be accepted and then left silent.
    log.info("subscriptions are not served (no http extension or no registration token)")


# --- INVITE ----------------------------------------------------------------------------------------------
#
# siphon-pbx names the caller of an INVITE by the connection it arrived on, the one a phone registered
# from. A phone that calls on another connection (a second node of the same SIP domain, a new TCP or TLS
# connection) is nobody, and its call is dropped. Here such an INVITE is asked for the extension's own
# digest, under its organisation's domain, against the same `sip_credentials` view a REGISTER is checked
# against, and the call is handed over carrying who answered it. siphon-pbx takes that extension as the
# caller only when it exists in that domain's organisation, may register, and is the user the From names.
#
# A registered `@b2bua.on_invite` turns `control.inbound` off, so this handler hands every INVITE over
# itself, exactly as `control.inbound` would: siphon-pbx renders it with this one app in deferred mode
# and nothing else, which is a handover with no other argument. Whatever goes wrong while deciding hands
# the INVITE over unchallenged, which is what it was before; returning without an action would drop it.
# Repeated wrong digests are siphon-sip's to punish: `security.failed_auth_ban` scores an INVITE's digest
# the same as a REGISTER's.

# siphon_pbx_core::config::DEFAULT_CONTROL_APP, the only app siphon-pbx renders into `control.inbound`.
CONTROL_APP = "pbx"
INVITE_CALLER_PATH = "/internal/invite-caller"


def _invite_source(call):
    """`(ip, port, transport)` of the connection an INVITE came on, or None when siphon-sip has no flow."""
    flow = call.flow
    if flow is None:
        return None
    _address, separator, port = flow.remote_addr.rpartition(":")
    if not separator or not port.isdigit():
        return None
    return call.source_ip, int(port), flow.transport.lower()


def _binding(source):
    """A source in the form the registrar records a binding's `received` in, and siphon-pbx compares."""
    ip, port, transport = source
    return f"sip:{ip}:{port};transport={transport}"


def _on_its_registration(sender, source):
    # The common case, answered from the registrar alone: the phone calls on the connection it registered.
    binding = _binding(source)
    contacts = registrar.lookup(f"sip:{sender.user}@{sender.host}")
    return any(contact.received == binding for contact in contacts)


async def _admit(call):
    sender = call.from_uri
    source = _invite_source(call)
    if sender is None or source is None or not sender.user or not sender.host:
        call.handover(CONTROL_APP)
        return
    if _on_its_registration(sender, source):
        call.handover(CONTROL_APP)
        return
    ip, port, transport = source
    status, answer = await _ask(
        INVITE_CALLER_PATH,
        {"source_ip": ip, "source_port": port, "transport": transport, "from_host": sender.host},
        "whether to challenge an INVITE",
    )
    if status != 200:
        if status != 0:
            log.warn(f"siphon-pbx answered {status} on whether to challenge an INVITE from {ip}")
        call.handover(CONTROL_APP)
        return
    realm = answer.get("challenge") if isinstance(answer, dict) else None
    if not isinstance(realm, str) or not realm:
        call.handover(CONTROL_APP)
        return
    # Armed or refused here: siphon-sip sends the 407 (or the refusal), and the caller's next INVITE
    # comes back through this handler with its credentials.
    if not await auth.require_proxy_digest(call, realm=realm):
        return
    call.handover(CONTROL_APP, vars={"auth_user": call.auth_user or "", "auth_realm": realm})


async def invite(call):
    try:
        await _admit(call)
    except Exception as error:  # noqa: BLE001 — a failure to decide is today's handover, never a drop
        log.error(
            f"deciding whether to challenge an INVITE from {call.source_ip} failed ({error}); "
            "handing it over unchallenged"
        )
        call.handover(CONTROL_APP)


if SIPHON_PBX_REACHABLE:
    b2bua.on_invite(invite)
else:
    # Without siphon-pbx there is nobody to ask which domain is an organisation's, so no handler is
    # registered and `control.inbound` hands every INVITE over as it always has.
    log.info("INVITEs on no registration's connection are not challenged (siphon-pbx cannot be asked)")
