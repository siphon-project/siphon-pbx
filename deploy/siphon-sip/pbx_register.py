# siphon-pbx's REGISTER and SUBSCRIBE handler — the one, minimal script in the deployment.
#
# Calls need no script: `control.inbound` hands every INVITE to siphon-pbx over the control plane.
# REGISTER is the thing siphon-sip cannot do from config, because it has no native registrar, so this
# script handles it. It authenticates each REGISTER against the database credential backend
# (`auth.backend: database`, the `sip_credentials` view siphon-pbx fills with each extension's HA1
# digests) using the address-of-record's own SIP domain as the digest realm — so every organisation's
# phones authenticate under their own domain against the one shared view — and stores the binding. It
# registers no `@b2bua.on_invite`, so every INVITE is left to `control.inbound`.
#
# SUBSCRIBE is here for the same reason: a subscription is a SIP dialog siphon-sip holds
# (`proxy.subscribe_state`), while what a subscriber is allowed to watch and what the NOTIFY says are
# siphon-pbx's, because that is where the organisations and the mailboxes are. Only the message-summary
# package (RFC 3842, the message-waiting light on a desk phone) is served; anything else is answered
# 489 rather than accepted and left silent.
#
# It also pushes registration state back to siphon-pbx over the http extension: which extensions are
# registered (`@registrar.on_change`) and whether each registering trunk's outbound registration is up
# (`@registration.on_change`), so siphon-pbx can show it, because the control plane does not surface
# registrations to a control app yet. The push is authenticated with the shared registration token and
# is best-effort: it never delays or fails a REGISTER, and it is skipped when the http extension or the
# token is not present (a UI-only or older build).
#
# The script keeps no state of its own. Everything durable is siphon-pbx's, over that same http hop, and
# every SIP dialog is siphon-sip's, in `proxy.subscribe_state`. So there is no module-level table here
# and no lock: a lock in an `async def` handler would block the asyncio driver it runs on, and with it
# every other coroutine on that driver — which is the stall 1.10.0's awaitable APIs exist to remove.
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


async def _push(path, payload):
    # Best-effort: any failure is logged and swallowed, so a registration is never held up by it.
    if not PUSH_ENABLED:
        return
    try:
        response = await _post(path, payload)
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

# The one package served, and the body type it carries.
MESSAGE_SUMMARY = "message-summary"
MESSAGE_SUMMARY_TYPE = "application/simple-message-summary"

# siphon-pbx's internal routes: what a subscriber may watch and what the body says, and the index.
SUMMARY_PATH = "/internal/message-waiting"
SUBSCRIBED_PATH = "/internal/message-waiting/subscribed"
ENDED_PATH = "/internal/message-waiting/ended"

# The subscription lengths granted. A phone asking for longer is held to the longest; one asking for less
# than the shortest is told the minimum. RFC 6665 section 4.2.1 forbids granting longer than asked, so
# the granted value is never rounded up.
SHORTEST_SUBSCRIPTION_SECS = 60
LONGEST_SUBSCRIPTION_SECS = 3600

# How many subscribe dialogs this node holds before it refuses a new one. The count is siphon-sip's own
# (`subscribe_state.local_count`), not a tally kept here, so it cannot drift from what is really held. It
# is a live read of local state and reaches no network, so it stays a property rather than something to
# await.
MAX_SUBSCRIPTIONS = 2000

# Serving message summaries needs the http extension in both directions: its client to ask siphon-pbx,
# its server for the route siphon-pbx pushes to. Without it, or without the shared token, a subscription
# could be accepted and then left silent, so none is accepted at all: SUBSCRIBE is left to siphon-sip,
# which answers it 405.
MWI_ENABLED = PUSH_ENABLED


def _bearer(request):
    """The token in an `Authorization: Bearer` header, or None."""
    value = request.header("authorization") or ""
    scheme, _, token = value.partition(" ")
    if scheme.lower() != "bearer":
        return None
    token = token.strip()
    return token or None


def _accepts_message_summary(accept_header):
    # An Accept header that names neither the body type nor a wildcard cannot be answered (RFC 6665
    # section 4.4.1). No Accept header at all means the package's default type, which is this one.
    for offered in accept_header.split(","):
        kind = offered.split(";", 1)[0].strip().lower()
        if kind in (MESSAGE_SUMMARY_TYPE, "*/*", "application/*"):
            return True
    return False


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
    """A SUBSCRIBE. Answered, always: accepted with a NOTIFY, or refused with a reason."""
    event = (request.get_header("Event") or "").split(";", 1)[0].strip().lower()
    if event != MESSAGE_SUMMARY:
        # Not our package. Saying which one is served beats a bare refusal.
        request.set_reply_header("Allow-Events", MESSAGE_SUMMARY)
        request.reply(489, "Bad Event")
        return
    accept = request.get_header("Accept")
    if accept and not _accepts_message_summary(accept):
        request.reply(406, "Not Acceptable")
        return
    resource = request.to_uri
    realm = resource.host if resource else None
    extension = resource.user if resource else None
    if not realm or not extension:
        request.reply(404, "Not Found")
        return
    source = f"{request.source_ip}:{request.source_port}/{request.transport}"

    # The realm is the resource's own SIP domain, so the digest proves the subscriber holds *that*
    # organisation's credential for that username: a phone of another organisation cannot reach the
    # checks below carrying this organisation's identity.
    if not await auth.require_digest(request, realm=realm):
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
        await _forget(handle.id, realm, extension)
        await handle.terminate(reason="deactivated")
        log.info(f"message-summary subscription {extension}@{realm} from {source} ended")
        return
    if requested < SHORTEST_SUBSCRIPTION_SECS:
        request.set_reply_header("Min-Expires", str(SHORTEST_SUBSCRIPTION_SECS))
        request.reply(423, "Interval Too Brief")
        return
    granted = min(requested, LONGEST_SUBSCRIPTION_SECS)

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
    recorded, _ = await _ask(
        SUBSCRIBED_PATH,
        {
            "realm": realm,
            "extension": extension,
            "dialog": handle.id,
            "expires_secs": granted,
        },
        f"the subscription of {extension}@{realm}",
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
        await _forget(handle.id, realm, extension)


async def _forget(dialog, realm, extension):
    """Tell siphon-pbx a subscription is over, so it stops pushing to a dialog that has gone."""
    ended, _ = await _ask(
        ENDED_PATH,
        {"realm": realm, "extension": extension, "dialog": dialog},
        f"the end of {extension}@{realm}'s subscription",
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


async def message_waiting(request):
    """siphon-pbx: this mailbox changed, tell the phone. The body is its, the dialog is siphon-sip's.

    Loopback only (the listener binds it) and the shared token besides, because an open route here would
    let anyone make this node send SIP to a phone.
    """
    token = _bearer(request)
    if REGISTRATION_TOKEN is None or token is None or not compare_digest(token, REGISTRATION_TOKEN):
        log.warn(f"a message-summary push from {request.client} presented no usable token")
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
        log.info(f"a message summary was pushed for the unknown subscription {dialog}")
        return http.Response(status=404, body=b"")
    try:
        sent = await handle.notify(body=body, content_type=content_type)
    except LookupError:
        # The same answer for the same fact, arrived at one await later: from siphon-sip 1.11.0 a send on
        # a handle whose dialog has been reaped raises rather than reviving it, and the sweeper can take
        # it between the lookup above and this send. Reported as gone, so siphon-pbx drops the index
        # entry; left to escape it would be a 500, and siphon-pbx would keep pushing to a dialog that no
        # longer exists until its expiry passed.
        log.info(f"the subscription {dialog} was reaped while a message summary was being pushed to it")
        return http.Response(status=404, body=b"")
    if not sent:
        log.warn(f"the message-summary NOTIFY for {dialog} was not sent")
        return http.Response(status=502, body=b"")
    log.info(f"message-summary NOTIFY sent on {dialog}")
    return http.Response(status=204, body=b"")


if MWI_ENABLED:
    proxy.on_request("SUBSCRIBE")(subscribe)
    http.route("/message-waiting/{dialog}", methods=["POST"])(message_waiting)
    log.info(
        f"message-waiting subscriptions are served (at most {MAX_SUBSCRIPTIONS} at a time), "
        f"and a mailbox that changes is pushed here"
    )
else:
    # No stub: without the http extension and the shared token there is no way to read a summary or to
    # be told a mailbox changed, so a subscription could only be accepted and then left silent.
    log.info(
        "message-waiting subscriptions are not served (no http extension or no registration token)"
    )
