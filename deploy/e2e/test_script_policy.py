"""What siphon-sip's script does with a REGISTER, with a SUBSCRIBE, and with a changed mailbox.

The live SIP behaviour (the dialog, the tags, the transport, the real bodies) is proven by the SIPp
scenarios in deploy/e2e/telephony.sh against the real stack. What is proven here is the part that has no
wire: which subscriptions are accepted, what each refusal is, that every accepted one is recorded with
siphon-pbx before the phone is told anything, that a push arriving on the script's own route becomes
exactly one NOTIFY — or a status that makes siphon-pbx drop a dialog that has gone — and that a REGISTER
the registrar refused is logged as refused rather than as accepted.

The stand-ins below mirror `siphon_sdk` (the `siphon-sip` package, whose `HttpTestHarness` does the same
job for a real installation) rather than importing it: this suite runs in CI with no network and no pip
install, and it is the gate on a script that is deployed as a file.

Every siphon API that waits on the network is awaitable from 1.10.0, and an un-awaited call returns a
coroutine, which is truthy — a bug that would silently accept an unauthenticated subscriber or drop a
NOTIFY. So the stand-ins for those APIs are AsyncMocks, an un-awaited call is turned into an error, and
the tests assert they were awaited.

The ones that stay synchronous are stand-ins that would raise if awaited, which is the whole guard needed
in that direction: `registrar.save`, `subscribe_state.accept` — which stages the SUBSCRIBE's 200 and hands
back the handle that holds a NOTIFY behind it (siphon-sip 1.11.0) — and the `local_count` property, which
from 1.11.0 reads local state only and so can no longer pin the driver.

Run with: python3 -m unittest discover -s deploy/e2e -p 'test_*.py'
"""

import importlib.util
import json
import sys
import unittest
import warnings
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import AsyncMock, Mock, patch

REPOSITORY = Path(__file__).parents[2]
SCRIPT = REPOSITORY / "deploy" / "siphon-sip" / "scripts" / "pbx_register.py"
SUMMARY_TYPE = "application/simple-message-summary"
DIALOG_TYPE = "application/dialog-info+xml"
TOKEN = "d0d0caca"


def summary_body(new_messages, old_messages, extension="201", realm="office.test"):
    """A body in the shape siphon-pbx renders it (siphon_pbx_core::message_waiting)."""
    waiting = "yes" if new_messages else "no"
    return (
        f"Messages-Waiting: {waiting}\r\n"
        f"Message-Account: sip:{extension}@{realm}\r\n"
        f"Voice-Message: {new_messages}/{old_messages} (0/0)\r\n"
    )


class Answer:
    """An http.Client response: a status and a body, as the extension hands one back."""

    def __init__(self, status, payload=None):
        self.status = status
        self.body = b"" if payload is None else json.dumps(payload).encode()


class Exchange:
    """The outbound side of the http extension: canned answers per path, and what was sent."""

    def __init__(self):
        self.answers = {}
        self.sent = []

    def client(self, *_arguments, **_keywords):
        return self

    async def __aenter__(self):
        return self

    async def __aexit__(self, *_arguments):
        return False

    async def post(self, path, body=None, headers=None):
        self.sent.append((path, json.loads(body), dict(headers or {})))
        answer = self.answers.get(path)
        if answer is None:
            raise AssertionError(f"the script posted to {path}, which the test canned no answer for")
        if isinstance(answer, Exception):
            raise answer
        return answer

    def paths(self):
        return [path for path, _payload, _headers in self.sent]

    def payload(self, path):
        for sent, payload, _headers in self.sent:
            if sent == path:
                return payload
        raise AssertionError(f"nothing was posted to {path}; only {self.paths()}")


class Response:
    """An http.Response the script returns from its route."""

    def __init__(self, status=200, headers=None, body=None):
        self.status = status
        self.headers = headers or {}
        self.body = body or b""


class Handle:
    """A stand-in for siphon-sip's SubscribeHandle."""

    def __init__(self, dialog_id="7f3a9c", expires=300):
        self.id = dialog_id
        self.expires = expires
        self.notify = AsyncMock(return_value=True)
        self.terminate = AsyncMock(return_value=True)


class Script:
    """The script loaded against a stand-in siphon module, with what it registered."""

    def __init__(self, token=TOKEN):
        self.registered = {}
        # The `@b2bua.on_invite` handlers the script registered.
        self.invite_handlers = []
        # Every `on_change` handler the script registers, by namespace.
        self.on_change = []
        self.routes = {}
        self.exchange = Exchange()
        module = ModuleType("siphon")
        module.log = Mock()
        module.auth = SimpleNamespace(
            require_digest=AsyncMock(return_value=True),
            require_proxy_digest=AsyncMock(return_value=True),
        )
        module.b2bua = SimpleNamespace(on_invite=self._on_invite)
        module.proxy = SimpleNamespace(
            on_request=self._on_request,
            subscribe_state=SimpleNamespace(
                accept=Mock(), get=AsyncMock(), local_count=0
            ),
        )
        # `registrar.save` is synchronous at siphon-sip 1.10.0 (`fn save(...) -> PyResult<bool>`) and
        # returns False when the registrar refused the binding and answered the REGISTER itself, so the
        # stand-in is a plain Mock over a bool rather than an AsyncMock.
        module.registrar = SimpleNamespace(
            on_change=self._on_change("registrar"),
            save=Mock(return_value=True),
            lookup=Mock(return_value=[]),
        )
        module.registration = SimpleNamespace(on_change=self._on_change("registration"))
        module.http = SimpleNamespace(
            route=self._route, Client=self.exchange.client, Response=Response
        )
        self.siphon = module
        environment = {}
        token_file = Path(__file__).parent / ".test-registration-token"
        if token is None:
            # A file that does not exist: the token is unreadable, as on a stack without one.
            environment["SIPHON_PBX_REGISTRATION_TOKEN_FILE"] = "/nonexistent/registration_token"
        else:
            token_file.write_text(token)
            environment["SIPHON_PBX_REGISTRATION_TOKEN_FILE"] = str(token_file)
        specification = importlib.util.spec_from_file_location("pbx_register", SCRIPT)
        self.module = importlib.util.module_from_spec(specification)
        with (
            patch.dict(sys.modules, {"siphon": module}),
            patch.dict("os.environ", environment, clear=False),
        ):
            specification.loader.exec_module(self.module)
        token_file.unlink(missing_ok=True)

    def _on_change(self, namespace):
        def register(handler):
            self.on_change.append((namespace, handler))
            return handler

        return register

    def _on_invite(self, handler):
        self.invite_handlers.append(handler)
        return handler

    def _on_request(self, method):
        def register(handler):
            self.registered[method] = handler
            return handler

        return register

    def _route(self, path, methods=None):
        def register(handler):
            self.routes[path] = (handler, [method.upper() for method in methods or ["GET"]])
            return handler

        return register

    async def serve(self, path, dialog, body, headers, method="POST"):
        """Dispatch a request at the script's route, as the extension's listener would."""
        handler, methods = self.routes[path]
        assert method in methods, f"{path} serves {methods}, not {method}"
        request = SimpleNamespace(
            method=method,
            path=path.replace("{dialog}", dialog),
            path_params={"dialog": dialog},
            query_params={},
            client="127.0.0.1:44111",
            header=lambda name: {
                key.lower(): value for key, value in headers.items()
            }.get(name.lower()),
            body=lambda: body,
        )
        return await handler(request)


def register_request(extension="201", realm="office.test", credentialed=True):
    headers = {"Expires": "3600"}
    if credentialed:
        headers["Authorization"] = 'Digest username="201"'
    return SimpleNamespace(
        # A phone registers itself: From and To are the same (RFC 3261 10.2).
        from_uri=SimpleNamespace(user=extension, host=realm),
        to_uri=SimpleNamespace(user=extension, host=realm),
        auth_user=extension,
        source_ip="192.0.2.20",
        source_port=5061,
        transport="tls",
        user_agent="Test Phone 1.0",
        get_header=lambda name: headers.get(name),
        has_header=lambda name: name in headers,
        fix_nated_register=Mock(),
        reply=Mock(),
    )


def request(
    event="message-summary",
    extension="201",
    realm="office.test",
    expires="300",
    accept=SUMMARY_TYPE,
    to_tag=None,
    credentialed=True,
    subscriber=None,
    served_user=None,
):
    """A SUBSCRIBE. `extension` is the resource asked for; `subscriber` is who the digest proved.

    They are the same for message-waiting, where a phone may only watch its own mailbox. A busy lamp
    exists to watch somebody else, so they differ there and the two must not be conflated.

    `served_user` is the `P-Served-User` an S-CSCF sends with a SUBSCRIBE it hands over on ISC.
    """
    headers = {"Event": event, "Expires": expires, "Accept": accept}
    if credentialed:
        headers["Authorization"] = 'Digest username="201"'
    if served_user is not None:
        headers["P-Served-User"] = served_user
    return SimpleNamespace(
        to_uri=SimpleNamespace(user=extension, host=realm),
        auth_user=extension if subscriber is None else subscriber,
        to_tag=to_tag,
        source_ip="192.0.2.20",
        source_port=5061,
        transport="tls",
        get_header=lambda name: headers.get(name),
        has_header=lambda name: name in headers,
        reply=Mock(),
        set_reply_header=Mock(),
    )


class Registrations(unittest.IsolatedAsyncioTestCase):
    """What the log says about a REGISTER, which is the only place a refused one is visible here."""

    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.log = self.script.siphon.log
        self.exchange = self.script.exchange
        # The organisation's access rules allow the source unless a test says otherwise.
        self.exchange.answers[self.policy.REGISTRATION_ACCESS_PATH] = Answer(204)

    def tearDown(self):
        warnings.resetwarnings()

    @property
    def save(self):
        return self.script.siphon.registrar.save

    def logged(self, level):
        """Every line logged at that level, as one string."""
        return " | ".join(
            str(call.args[0]) for call in getattr(self.log, level).call_args_list if call.args
        )

    async def test_a_register_the_registrar_stored_is_logged_as_accepted(self):
        message = register_request()
        await self.policy.register(message)
        self.save.assert_called_once_with(message)
        message.fix_nated_register.assert_called_once()
        self.assertIn("REGISTER 201@office.test tenant=office.test", self.logged("info"))
        self.assertIn("from 192.0.2.20:5061/tls accepted", self.logged("info"))
        self.assertEqual(self.logged("warn"), "")

    async def test_a_register_the_registrar_refused_is_never_logged_as_accepted(self):
        # save() answers the REGISTER itself — 403 for an address-of-record that is not the authenticated
        # extension's, 423 below the shortest registration, 503 past the contacts it may hold — and says
        # so by returning False. Reading "accepted" for one of those sends whoever is debugging a phone
        # that cannot register to look everywhere but here.
        self.save.return_value = False
        message = register_request()
        await self.policy.register(message)
        refusal = self.logged("warn")
        self.assertIn("REGISTER 201@office.test tenant=office.test", refusal)
        self.assertIn("from 192.0.2.20:5061/tls refused by the registrar", refusal)
        self.assertNotIn("accepted", self.logged("info"))
        # The refusal is already on the wire: a second response here would be a second answer.
        message.reply.assert_not_called()

    async def test_a_register_that_does_not_authenticate_is_never_stored(self):
        self.script.siphon.auth.require_digest.return_value = False
        message = register_request()
        await self.policy.register(message)
        self.script.siphon.auth.require_digest.assert_awaited_once()
        self.save.assert_not_called()
        message.fix_nated_register.assert_not_called()
        self.assertIn("credentials not accepted", self.logged("warn"))
        self.assertNotIn("accepted\n", self.logged("info"))

    async def test_an_unauthenticated_register_is_challenged_without_a_warning(self):
        # The first REGISTER of every phone carries no credentials: a 401 is the normal handshake, not a
        # failure worth warning about. Only one that came with credentials and was still refused is.
        self.script.siphon.auth.require_digest.return_value = False
        await self.policy.register(register_request(credentialed=False))
        self.assertEqual(self.logged("warn"), "")
        self.assertIn("unauthenticated", self.logged("info"))


class RegistrationAccess(unittest.IsolatedAsyncioTestCase):
    """The organisation's own access rules on a REGISTER: asked of siphon-pbx once the digest has passed,
    refusing only on its `403`, and registering the phone anyway, said so, on anything else."""

    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.log = self.script.siphon.log
        self.exchange = self.script.exchange
        self.path = self.policy.REGISTRATION_ACCESS_PATH

    def tearDown(self):
        warnings.resetwarnings()

    @property
    def save(self):
        return self.script.siphon.registrar.save

    def logged(self, level):
        return " | ".join(
            str(call.args[0]) for call in getattr(self.log, level).call_args_list if call.args
        )

    async def test_a_source_the_rules_refuse_is_answered_403_and_never_bound(self):
        self.exchange.answers[self.path] = Answer(403)
        message = register_request()
        await self.policy.register(message)
        message.reply.assert_called_once_with(403, "Forbidden")
        self.save.assert_not_called()
        message.fix_nated_register.assert_not_called()
        self.assertIn(
            "REGISTER 201@office.test tenant=office.test from 192.0.2.20:5061/tls refused by the "
            "access rules",
            self.logged("warn"),
        )

    async def test_a_source_the_rules_allow_is_bound_and_the_question_names_the_digest_realm(self):
        # The positive control beside the refusal: the same REGISTER, answered 204, is stored. And the
        # organisation asked about is the realm the digest was verified under, the one whose credential the
        # phone holds, so no other organisation's rules can be the ones read.
        self.exchange.answers[self.path] = Answer(204)
        message = register_request()
        await self.policy.register(message)
        self.assertEqual(
            self.exchange.payload(self.path), {"realm": "office.test", "source": "192.0.2.20"}
        )
        realm = self.script.siphon.auth.require_digest.await_args.kwargs["realm"]
        self.assertEqual(realm, "office.test")
        self.save.assert_called_once_with(message)
        message.reply.assert_not_called()
        self.assertEqual(self.logged("warn"), "")

    async def test_nothing_is_asked_before_the_digest_passes(self):
        # A stranger's REGISTER costs siphon-pbx nothing: it is challenged before any question is put.
        self.script.siphon.auth.require_digest.return_value = False
        await self.policy.register(register_request(credentialed=False))
        self.assertEqual(self.exchange.paths(), [])

    async def test_an_unreachable_siphon_pbx_registers_the_phone_anyway_and_says_so(self):
        # A PBX restart must not take every phone off at its next refresh: an outage is not a refusal.
        for answer in (OSError("connection refused"), Answer(500), Answer(404)):
            self.exchange.answers[self.path] = answer
            self.save.reset_mock()
            self.log.reset_mock()
            message = register_request()
            await self.policy.register(message)
            self.save.assert_called_once_with(message)
            message.reply.assert_not_called()
            self.assertIn("could not be checked", self.logged("warn"))

    async def test_without_the_token_no_question_is_asked_and_the_phone_registers(self):
        script = Script(token=None)
        message = register_request()
        await script.module.register(message)
        self.assertEqual(script.exchange.paths(), [])
        script.siphon.registrar.save.assert_called_once_with(message)


class RegistrationState(unittest.TestCase):
    """Registration state is siphon-pbx's to read over the control plane, so the script pushes none.

    A script that still registered an `on_change` handler would push every change to a route siphon-pbx no
    longer serves, and log a refused push for every phone that registers. The REGISTER and SUBSCRIBE
    handlers it does register are the positive control: a script that failed to load at all would register
    no `on_change` handler either.
    """

    def test_the_script_reports_no_registration_change_and_still_handles_register_and_subscribe(self):
        script = Script()
        self.assertEqual(script.on_change, [])
        self.assertIn("REGISTER", script.registered)
        self.assertIn("SUBSCRIBE", script.registered)
        self.assertFalse(hasattr(script.module, "registration_changed"))
        self.assertFalse(hasattr(script.module, "trunk_registration_changed"))


THIRD_PARTY_BODY = (
    "REGISTER sip:ims.example.test SIP/2.0\r\n"
    "From: <sip:+15550101@ims.example.test>;tag=4fa3\r\n"
    "To: <sip:+15550101@ims.example.test>\r\n"
    'Contact: <sip:001010000000001@192.0.2.10:6886>;+sip.instance="<urn:gsma:imei:35-209900-176148-1>"\r\n'
    "Content-Length: 0\r\n\r\n"
)


def third_party_register(expires="3600", body=THIRD_PARTY_BODY, source="192.0.2.30"):
    """A third-party REGISTER as an S-CSCF sends it (TS 24.229 5.4.1.7): From the S-CSCF, To the user, no
    Authorization, and the user's own REGISTER in a message/sip body."""
    headers = {
        "From": "<sip:scscf.ims.example.test:6060>;tag=scscf-3preg",
        "To": "<sip:+15550101@ims.example.test>",
        "Contact": "<sip:scscf.ims.example.test:6060>",
        "P-Associated-URI": "<sip:+15550101@ims.example.test>, <tel:+15550101>",
        "Expires": expires,
        "P-Access-Network-Info": "3GPP-E-UTRAN-FDD; utran-cell-id-3gpp=0010100010019B01",
    }
    if body is not None:
        headers["Content-Type"] = "message/sip"
    return SimpleNamespace(
        from_uri=SimpleNamespace(user=None, host="scscf.ims.example.test"),
        to_uri=SimpleNamespace(user="+15550101", host="ims.example.test"),
        auth_user=None,
        source_ip=source,
        source_port=6060,
        transport="tcp",
        user_agent=None,
        body=None if body is None else body.encode(),
        content_type=headers.get("Content-Type"),
        get_header=lambda name: headers.get(name),
        has_header=lambda name: name in headers,
        fix_nated_register=Mock(),
        reply=Mock(),
    )


class ThirdPartyRegisters(unittest.IsolatedAsyncioTestCase):
    """A third-party REGISTER from the S-CSCF: no digest, no binding here, the trust and the state are
    siphon-pbx's, and the S-CSCF is answered with what siphon-pbx said."""

    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.exchange = self.script.exchange
        self.exchange.answers[self.policy.IMS_REGISTRATION_PATH] = Answer(
            200, {"organisation": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "extension": "201"}
        )

    def tearDown(self):
        warnings.resetwarnings()

    async def test_it_is_handed_to_siphon_pbx_whole_and_answered_200_without_a_digest_or_a_binding(self):
        message = third_party_register()
        await self.policy.register(message)
        self.assertEqual(
            self.exchange.payload(self.policy.IMS_REGISTRATION_PATH),
            {
                "source": "192.0.2.30",
                "to": "<sip:+15550101@ims.example.test>",
                "associated": "<sip:+15550101@ims.example.test>, <tel:+15550101>",
                "expires": "3600",
                "body": THIRD_PARTY_BODY,
                "access_network_info": "3GPP-E-UTRAN-FDD; utran-cell-id-3gpp=0010100010019B01",
            },
        )
        message.reply.assert_called_once_with(200, "OK")
        self.script.siphon.auth.require_digest.assert_not_awaited()
        self.script.siphon.registrar.save.assert_not_called()

    async def test_a_deregistration_the_network_started_has_no_body_and_is_handed_over_all_the_same(self):
        message = third_party_register(expires="0", body=None)
        await self.policy.register(message)
        payload = self.exchange.payload(self.policy.IMS_REGISTRATION_PATH)
        self.assertEqual((payload["expires"], payload["body"]), ("0", None))
        message.reply.assert_called_once_with(200, "OK")

    async def test_what_siphon_pbx_refuses_is_answered_as_refused_and_never_bound(self):
        for status, reply in (
            (403, (403, "Forbidden")),
            (404, (404, "Not Found")),
            (400, (400, "Bad Request")),
            (500, (500, "Server Internal Error")),
        ):
            self.exchange.answers[self.policy.IMS_REGISTRATION_PATH] = Answer(status)
            message = third_party_register(source="203.0.113.66")
            await self.policy.register(message)
            message.reply.assert_called_once_with(*reply)
        self.script.siphon.registrar.save.assert_not_called()

    async def test_with_siphon_pbx_unreachable_the_s_cscf_is_told_so(self):
        self.exchange.answers[self.policy.IMS_REGISTRATION_PATH] = OSError("connection refused")
        message = third_party_register()
        await self.policy.register(message)
        message.reply.assert_called_once_with(503, "Service Unavailable")

    async def test_a_phones_own_register_is_challenged_and_never_taken_for_a_third_partys(self):
        # The positive control beside the rule: From and To the same, no Authorization, a body even.
        self.script.siphon.auth.require_digest.return_value = False
        message = register_request(credentialed=False)
        message.body = THIRD_PARTY_BODY.encode()
        await self.policy.register(message)
        self.script.siphon.auth.require_digest.assert_awaited_once()
        self.assertEqual(self.exchange.paths(), [])

    async def test_one_with_credentials_goes_through_the_digest_as_any_register(self):
        # Asked about as any phone's REGISTER is, once its digest passes, and never handed over as a
        # third party's.
        self.exchange.answers[self.policy.REGISTRATION_ACCESS_PATH] = Answer(204)
        message = third_party_register()
        message.has_header = lambda name: name in ("Authorization", "To", "From")
        await self.policy.register(message)
        self.script.siphon.auth.require_digest.assert_awaited_once()
        self.assertEqual(self.exchange.paths(), [self.policy.REGISTRATION_ACCESS_PATH])

    async def test_without_the_token_it_is_answered_503_and_nothing_is_bound(self):
        script = Script(token=None)
        message = third_party_register()
        await script.module.register(message)
        message.reply.assert_called_once_with(503, "Service Unavailable")
        script.siphon.registrar.save.assert_not_called()
        script.siphon.auth.require_digest.assert_not_awaited()


class Subscriptions(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.handle = Handle()
        self.accept.return_value = self.handle
        self.exchange = self.script.exchange
        self.exchange.answers[self.policy.SUMMARY_PATH] = Answer(
            200, {"body": summary_body(2, 1), "content_type": SUMMARY_TYPE}
        )
        self.exchange.answers[self.policy.SUBSCRIBED_PATH] = Answer(204)
        self.exchange.answers[self.policy.ENDED_PATH] = Answer(204)

    def tearDown(self):
        warnings.resetwarnings()

    @property
    def accept(self):
        return self.script.siphon.proxy.subscribe_state.accept

    async def subscribe(self, **arguments):
        message = request(**arguments)
        await self.policy.subscribe(message)
        return message

    def test_the_subscribe_handler_and_both_push_routes_are_registered(self):
        # One handler for the method, dispatching on the package inside, and one push route per package
        # served by one handler — forwarding a rendered body onto a dialog is the same either way.
        self.assertEqual(self.script.registered["SUBSCRIBE"], self.policy.subscribe)
        for route in ("/message-waiting/{dialog}", "/dialog-state/{dialog}"):
            handler, methods = self.script.routes[route]
            self.assertEqual(handler, self.policy.notify_subscription, route)
            self.assertEqual(methods, ["POST"], route)

    def test_both_sides_of_the_hop_name_the_same_paths(self):
        # The script and siphon-pbx are deployed together but written apart; a renamed path on either
        # side is a push that lands nowhere, so the two literals are compared here. Both packages, in
        # both directions: the routes this script serves, and the ones it posts to.
        notifier = (REPOSITORY / "crates/siphon-pbx-core/src/message_waiting.rs").read_text()
        for route in ("/message-waiting/{dialog}", "/dialog-state/{dialog}"):
            self.assertIn(f"POST {route} HTTP/1.1", notifier)
            self.assertIn(route, dict(self.script.routes))
        routes = (REPOSITORY / "crates/siphon-pbx-api/src/lib.rs").read_text()
        for path in (
            self.policy.SUMMARY_PATH,
            self.policy.SUBSCRIBED_PATH,
            self.policy.ENDED_PATH,
            self.policy.DIALOG_PATH,
            self.policy.DIALOG_SUBSCRIBED_PATH,
            self.policy.DIALOG_ENDED_PATH,
        ):
            self.assertIn(f'"{path}"', routes)

    def test_nothing_is_registered_when_siphon_pbx_cannot_be_asked(self):
        # No stub: with no token there is no way to read a summary or to be told a mailbox changed, so
        # SUBSCRIBE is left to siphon-sip rather than accepted and left silent.
        without = Script(token=None)
        self.assertNotIn("SUBSCRIBE", without.registered)
        self.assertEqual(without.routes, {})
        self.assertFalse(without.module.SUBSCRIPTIONS_ENABLED)

    async def test_an_unsupported_event_package_is_refused_with_the_ones_that_are_served(self):
        # `presence` is a real package this deployment does not serve. It used to be `dialog`, which is
        # served from this release on — so the case moved rather than the rule changing, and a phone is
        # still told both of what is here rather than only that it guessed wrong.
        message = await self.subscribe(event="presence;id=blf", accept=None)
        message.reply.assert_called_once_with(489, "Bad Event")
        message.set_reply_header.assert_called_once_with(
            "Allow-Events", "message-summary, dialog"
        )
        self.accept.assert_not_called()
        self.assertEqual(self.exchange.sent, [])

    async def test_the_package_is_read_without_its_parameters(self):
        # A phone sends `dialog;id=blf`; the package is the part before the first semicolon. Reading the
        # whole header would refuse every real busy-lamp subscription with a 489.
        self.exchange.answers[self.policy.DIALOG_PATH] = Answer(204)
        self.exchange.answers[self.policy.DIALOG_SUBSCRIBED_PATH] = Answer(
            200, {"body": "<dialog-info/>", "content_type": DIALOG_TYPE}
        )
        message = await self.subscribe(
            event="dialog;id=blf", accept=DIALOG_TYPE, extension="201", subscriber="202"
        )
        message.reply.assert_not_called()
        self.accept.assert_called_once()

    async def test_an_accept_header_that_cannot_take_the_summary_is_refused(self):
        message = await self.subscribe(accept="application/pidf+xml")
        message.reply.assert_called_once_with(406, "Not Acceptable")
        self.accept.assert_not_called()
        # A wildcard, a list including the type, and no Accept header at all are all fine.
        for accept in ("*/*", "application/pidf+xml, application/simple-message-summary", None):
            accepted = await self.subscribe(accept=accept)
            accepted.reply.assert_not_called()

    async def test_a_subscription_that_does_not_authenticate_is_never_accepted(self):
        self.script.siphon.auth.require_digest.return_value = False
        await self.subscribe()
        self.script.siphon.auth.require_digest.assert_awaited_once()
        self.accept.assert_not_called()
        self.assertEqual(self.exchange.sent, [])

    async def test_a_phone_watching_another_extension_is_forbidden(self):
        self.exchange.answers[self.policy.SUMMARY_PATH] = Answer(403)
        message = await self.subscribe()
        message.reply.assert_called_once_with(403, "Forbidden")
        self.accept.assert_not_called()

    async def test_an_extension_no_mailbox_notifies_is_not_given_an_empty_subscription(self):
        self.exchange.answers[self.policy.SUMMARY_PATH] = Answer(404)
        message = await self.subscribe()
        message.reply.assert_called_once_with(404, "Not Found")
        self.accept.assert_not_called()

    async def test_siphon_pbx_out_of_reach_is_a_503_and_not_an_accepted_subscription(self):
        for unreachable in (Answer(500), ConnectionRefusedError("nothing there")):
            self.exchange.answers[self.policy.SUMMARY_PATH] = unreachable
            message = await self.subscribe()
            message.reply.assert_called_once_with(503, "Service Unavailable")
            self.accept.assert_not_called()

    async def test_an_accepted_subscription_is_recorded_before_the_phone_is_told_anything(self):
        await self.subscribe(expires="7200")
        # Never longer than asked for, and never longer than the longest granted.
        self.assertEqual(self.accept.call_args.kwargs["expires"], 3600)
        self.assertEqual(
            self.exchange.paths(), [self.policy.SUMMARY_PATH, self.policy.SUBSCRIBED_PATH]
        )
        self.assertEqual(
            self.exchange.payload(self.policy.SUBSCRIBED_PATH),
            {
                "realm": "office.test",
                "extension": "201",
                "dialog": "7f3a9c",
                "expires_secs": 3600,
            },
        )
        self.handle.notify.assert_awaited_once_with(
            body=summary_body(2, 1), content_type=SUMMARY_TYPE
        )
        for _path, _payload, headers in self.exchange.sent:
            self.assertEqual(headers["Authorization"], f"Bearer {TOKEN}")

    async def test_a_subscription_siphon_pbx_cannot_record_is_ended_rather_than_left_silent(self):
        self.exchange.answers[self.policy.SUBSCRIBED_PATH] = Answer(500)
        await self.subscribe()
        self.handle.terminate.assert_awaited_once_with(reason="probation")
        self.handle.notify.assert_not_awaited()

    async def test_a_subscription_shorter_than_the_minimum_is_told_the_minimum(self):
        message = await self.subscribe(expires="10")
        message.set_reply_header.assert_called_once_with("Min-Expires", "60")
        message.reply.assert_called_once_with(423, "Interval Too Brief")
        self.accept.assert_not_called()

    async def test_an_expires_that_is_not_a_number_is_a_bad_request(self):
        message = await self.subscribe(expires="soon")
        message.reply.assert_called_once_with(400, "Bad Request")
        self.accept.assert_not_called()

    async def test_an_unsubscribe_ends_the_subscription_here_and_at_siphon_pbx(self):
        await self.subscribe(expires="0", to_tag="notifier")
        self.assertEqual(self.accept.call_args.kwargs["expires"], 0)
        self.assertEqual(self.exchange.paths(), [self.policy.ENDED_PATH])
        self.assertEqual(
            self.exchange.payload(self.policy.ENDED_PATH),
            {"realm": "office.test", "extension": "201", "dialog": "7f3a9c"},
        )
        self.handle.terminate.assert_awaited_once_with(reason="deactivated")

    async def test_an_in_dialog_request_this_node_does_not_hold_is_left_at_its_481(self):
        self.accept.return_value = None
        message = await self.subscribe(to_tag="stale")
        message.reply.assert_not_called()  # accept() has already sent the 481
        self.assertEqual(self.exchange.paths(), [self.policy.SUMMARY_PATH])

    async def test_a_refresh_is_recorded_again_and_notified_again(self):
        await self.subscribe()
        await self.subscribe(to_tag="notifier")
        self.assertEqual(self.exchange.paths().count(self.policy.SUBSCRIBED_PATH), 2)
        self.assertEqual(self.handle.notify.await_count, 2)

    async def test_a_first_notify_siphon_sip_would_not_send_ends_the_subscription(self):
        self.handle.notify.return_value = False
        await self.subscribe()
        self.handle.notify.assert_awaited_once()
        self.assertEqual(self.exchange.paths()[-1], self.policy.ENDED_PATH)

    async def test_the_cap_is_siphon_sips_own_count_and_never_refuses_a_refresh(self):
        self.policy.MAX_SUBSCRIPTIONS = 4
        self.script.siphon.proxy.subscribe_state.local_count = 4
        refused = await self.subscribe()
        refused.reply.assert_called_once_with(503, "Subscription Capacity Reached")
        self.accept.assert_not_called()
        refreshed = await self.subscribe(to_tag="notifier")
        refreshed.reply.assert_not_called()
        self.accept.assert_called_once()

    async def test_a_resource_without_a_user_or_a_host_is_not_looked_up(self):
        for broken in ({"extension": None}, {"realm": None}):
            message = await self.subscribe(**broken)
            message.reply.assert_called_once_with(404, "Not Found")
            self.assertEqual(self.exchange.sent, [])


class ImsSubscriptions(unittest.IsolatedAsyncioTestCase):
    """A message-summary SUBSCRIBE an S-CSCF handed over on ISC: no digest, the trust is siphon-pbx's."""

    SERVED = "<sip:+15550101@ims.example.test>;sescase=orig;regstate=reg"
    ORGANISATION = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"

    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.handle = Handle()
        self.script.siphon.proxy.subscribe_state.accept.return_value = self.handle
        self.exchange = self.script.exchange
        self.exchange.answers[self.policy.IMS_SUMMARY_PATH] = Answer(
            200,
            {
                "organisation": self.ORGANISATION,
                "realm": "ims.example.test",
                "extension": "201",
                "body": summary_body(1, 0, realm="ims.example.test"),
                "content_type": SUMMARY_TYPE,
            },
        )
        self.exchange.answers[self.policy.SUBSCRIBED_PATH] = Answer(204)
        self.exchange.answers[self.policy.ENDED_PATH] = Answer(204)

    def tearDown(self):
        warnings.resetwarnings()

    async def subscribe(self, **arguments):
        message = request(
            extension="+15550101",
            realm="ims.example.test",
            credentialed=False,
            served_user=self.SERVED,
            **arguments,
        )
        message.source_ip = "192.0.2.30"
        await self.policy.subscribe(message)
        return message

    async def test_an_s_cscf_subscription_is_asked_about_without_a_digest_and_recorded_for_its_organisation(
        self,
    ):
        await self.subscribe()
        self.script.siphon.auth.require_digest.assert_not_awaited()
        self.assertEqual(
            self.exchange.paths(), [self.policy.IMS_SUMMARY_PATH, self.policy.SUBSCRIBED_PATH]
        )
        self.assertEqual(
            self.exchange.payload(self.policy.IMS_SUMMARY_PATH),
            {
                "source": "192.0.2.30",
                "served_user": self.SERVED,
                "resource": "sip:+15550101@ims.example.test",
            },
        )
        self.assertEqual(
            self.exchange.payload(self.policy.SUBSCRIBED_PATH),
            {
                "realm": "ims.example.test",
                "organisation": self.ORGANISATION,
                "extension": "201",
                "dialog": "7f3a9c",
                "expires_secs": 300,
            },
        )
        self.handle.notify.assert_awaited_once_with(
            body=summary_body(1, 0, realm="ims.example.test"), content_type=SUMMARY_TYPE
        )

    async def test_what_siphon_pbx_refuses_is_refused_and_never_accepted(self):
        for status, reply in ((403, (403, "Forbidden")), (404, (404, "Not Found"))):
            self.exchange.answers[self.policy.IMS_SUMMARY_PATH] = Answer(status)
            message = await self.subscribe()
            message.reply.assert_called_once_with(*reply)
        self.script.siphon.proxy.subscribe_state.accept.assert_not_called()

    async def test_an_ims_unsubscribe_is_forgotten_under_its_organisation(self):
        await self.subscribe(expires="0")
        self.assertEqual(
            self.exchange.payload(self.policy.ENDED_PATH),
            {
                "realm": "ims.example.test",
                "organisation": self.ORGANISATION,
                "extension": "201",
                "dialog": "7f3a9c",
            },
        )


class Pushes(unittest.IsolatedAsyncioTestCase):
    """The route siphon-pbx pushes a changed mailbox to."""

    ROUTE = "/message-waiting/{dialog}"

    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.handle = Handle()
        self.script.siphon.proxy.subscribe_state.get.return_value = self.handle

    def tearDown(self):
        warnings.resetwarnings()

    async def push(self, dialog="7f3a9c", token=TOKEN, payload=None, body=None):
        headers = {"content-type": "application/json"}
        if token is not None:
            headers["authorization"] = f"Bearer {token}"
        if body is None:
            body = json.dumps(
                payload
                if payload is not None
                else {"body": summary_body(3, 0), "content_type": SUMMARY_TYPE}
            ).encode()
        return await self.script.serve(self.ROUTE, dialog, body, headers)

    async def test_a_push_becomes_exactly_one_notify_on_that_dialog(self):
        answer = await self.push()
        self.assertEqual(answer.status, 204)
        self.script.siphon.proxy.subscribe_state.get.assert_awaited_once_with("7f3a9c")
        self.handle.notify.assert_awaited_once_with(
            body=summary_body(3, 0), content_type=SUMMARY_TYPE
        )

    async def test_a_push_without_the_shared_token_sends_nothing(self):
        for token in (None, "", "not-the-token", TOKEN[:-1]):
            answer = await self.push(token=token)
            self.assertEqual(answer.status, 401)
            self.handle.notify.assert_not_awaited()
            self.script.siphon.proxy.subscribe_state.get.assert_not_awaited()

    async def test_a_push_that_is_not_a_summary_sends_nothing(self):
        for body in (b"", b"{", b"[]", json.dumps({"body": "x"}).encode()):
            answer = await self.push(body=body)
            self.assertEqual(answer.status, 400)
            self.handle.notify.assert_not_awaited()

    async def test_a_dialog_siphon_sip_no_longer_holds_is_reported_so_it_is_dropped(self):
        self.script.siphon.proxy.subscribe_state.get.return_value = None
        answer = await self.push(dialog="gone")
        self.assertEqual(answer.status, 404)

    async def test_a_notify_that_could_not_be_sent_is_not_reported_as_a_lost_dialog(self):
        self.handle.notify.return_value = False
        answer = await self.push()
        self.assertEqual(answer.status, 502)
        self.handle.notify.assert_awaited_once()

    async def test_a_dialog_reaped_between_the_lookup_and_the_notify_is_reported_as_gone(self):
        # From siphon-sip 1.11.0 a send on a handle whose dialog the sweeper has already taken raises
        # LookupError instead of reviving it from the cache, and the sweeper can take it between the two
        # awaits here. That is the same fact as a lookup that found nothing, so it gets the same answer:
        # 404, which makes siphon-pbx drop the index entry. Escaping, it would be a 500 and siphon-pbx
        # would go on pushing to a dialog that no longer exists.
        self.handle.notify.side_effect = LookupError("subscribe_state dialog '7f3a9c' not found")
        answer = await self.push()
        self.assertEqual(answer.status, 404)
        self.handle.notify.assert_awaited_once()



class DialogSubscriptions(unittest.IsolatedAsyncioTestCase):
    """The busy lamp's half of the SUBSCRIBE handler.

    What this can prove is the script's side: the digest identity is what is sent for authorisation, the
    answer is turned into the right SIP response, and nothing is accepted that could then go silent. It
    cannot prove the authorisation *decision*, which is siphon-pbx's and is tested against a real
    database in `crates/siphon-pbx-api` — the script deliberately knows nothing about organisations.
    """

    def setUp(self):
        warnings.filterwarnings("error", message="coroutine .* was never awaited")
        self.script = Script()
        self.policy = self.script.module
        self.handle = Handle()
        self.accept.return_value = self.handle
        self.exchange = self.script.exchange
        self.exchange.answers[self.policy.DIALOG_PATH] = Answer(204)
        self.exchange.answers[self.policy.DIALOG_SUBSCRIBED_PATH] = Answer(
            200, {"body": "<dialog-info/>", "content_type": DIALOG_TYPE}
        )
        self.exchange.answers[self.policy.DIALOG_ENDED_PATH] = Answer(204)

    def tearDown(self):
        warnings.resetwarnings()

    @property
    def accept(self):
        return self.script.siphon.proxy.subscribe_state.accept

    async def subscribe(self, **arguments):
        arguments.setdefault("event", "dialog")
        arguments.setdefault("accept", DIALOG_TYPE)
        message = request(**arguments)
        await self.policy.subscribe(message)
        return message

    async def test_a_phone_watching_another_extension_is_accepted_and_told_at_once(self):
        # The ordinary case, and the one that distinguishes this package from message-waiting: 202 is
        # watching 201, which message-waiting refuses outright.
        message = await self.subscribe(extension="201", subscriber="202")
        message.reply.assert_not_called()
        self.accept.assert_called_once()
        self.assertEqual(
            self.exchange.paths(),
            [self.policy.DIALOG_PATH, self.policy.DIALOG_SUBSCRIBED_PATH],
        )
        # The first NOTIFY follows the 200 (RFC 6665 section 4.1.2.3), carrying the body siphon-pbx
        # rendered rather than anything built here.
        self.handle.notify.assert_awaited_once_with(
            body="<dialog-info/>", content_type=DIALOG_TYPE
        )

    async def test_the_identity_sent_for_authorisation_is_the_one_the_digest_proved(self):
        # The whole authorisation decision rests on this value. Taken from the From header instead, a
        # phone could name any extension it liked and be authorised as it.
        await self.subscribe(extension="201", subscriber="202")
        asked = self.exchange.payload(self.policy.DIALOG_PATH)
        self.assertEqual(asked["subscriber"], "202", "the digest identity, not the resource")
        self.assertEqual(asked["target"], "201")
        self.assertEqual(asked["realm"], "office.test")

    async def test_a_watcher_siphon_pbx_refuses_is_told_403_and_an_entitled_one_is_accepted(self):
        # The refusal and its positive control, in one test and on one path. Asserting only the refusal
        # would pass just as well for a handler that refused everybody, which is the shape that has
        # caught this project out before.
        self.exchange.answers[self.policy.DIALOG_PATH] = Answer(403)
        refused = await self.subscribe(extension="201", subscriber="301")
        refused.reply.assert_called_once_with(403, "Forbidden")
        self.accept.assert_not_called()
        # Nothing was recorded for a subscription that was never accepted.
        self.assertEqual(self.exchange.paths(), [self.policy.DIALOG_PATH])

        # The same path, the same handler, an entitled watcher: accepted.
        self.exchange.answers[self.policy.DIALOG_PATH] = Answer(204)
        allowed = await self.subscribe(extension="201", subscriber="202")
        allowed.reply.assert_not_called()
        self.accept.assert_called_once()

    async def test_a_subscription_siphon_pbx_cannot_record_is_ended_rather_than_left_silent(self):
        # No stub: a subscription that is accepted and then never pushed to is a lamp that is wrong for
        # as long as the phone keeps refreshing it.
        self.exchange.answers[self.policy.DIALOG_SUBSCRIBED_PATH] = Answer(503)
        await self.subscribe(extension="201", subscriber="202")
        self.handle.terminate.assert_awaited_once_with(reason="probation")
        self.handle.notify.assert_not_awaited()

    async def test_an_accept_header_that_cannot_take_the_document_is_refused(self):
        message = await self.subscribe(accept="application/simple-message-summary")
        message.reply.assert_called_once_with(406, "Not Acceptable")
        self.accept.assert_not_called()
        # A wildcard, a list naming the type, and no Accept header at all are all fine.
        for accept in ("*/*", "application/*", f"application/pidf+xml, {DIALOG_TYPE}", None):
            self.accept.reset_mock()
            fine = await self.subscribe(accept=accept, extension="201", subscriber="202")
            fine.reply.assert_not_called()
            self.accept.assert_called_once()

    async def test_an_unsubscribe_forgets_it_and_sends_the_final_notify(self):
        message = await self.subscribe(expires="0", extension="201", subscriber="202")
        message.reply.assert_not_called()
        self.accept.assert_called_once_with(message, expires=0)
        self.assertEqual(self.exchange.paths(), [self.policy.DIALOG_ENDED_PATH])
        self.handle.terminate.assert_awaited_once_with(reason="deactivated")

    async def test_a_grant_is_capped_at_the_window_a_restart_would_leave_stale(self):
        # Not RFC 6665's hour: siphon-pbx holds the index of who watches what in memory, so a restart
        # leaves a lamp stale until the next refresh and this number is that window.
        await self.subscribe(expires="7200", extension="201", subscriber="202")
        self.accept.assert_called_once_with(unittest.mock.ANY, expires=300)
        self.assertEqual(
            self.exchange.payload(self.policy.DIALOG_SUBSCRIBED_PATH)["expires_secs"], 300
        )

    async def test_too_brief_a_subscription_is_told_the_minimum(self):
        message = await self.subscribe(expires="5")
        message.set_reply_header.assert_called_once_with("Min-Expires", "60")
        message.reply.assert_called_once_with(423, "Interval Too Brief")
        self.accept.assert_not_called()

    async def test_a_siphon_pbx_that_cannot_be_asked_is_a_503_and_never_an_acceptance(self):
        # Nothing it could not ask about is treated as permission. The distinction matters: a refusal is
        # a decision, an unreachable siphon-pbx is not one, and accepting on the second would hand out a
        # lamp nobody authorised.
        self.exchange.answers[self.policy.DIALOG_PATH] = RuntimeError("no route to siphon-pbx")
        message = await self.subscribe(extension="201", subscriber="202")
        message.reply.assert_called_once_with(503, "Service Unavailable")
        self.accept.assert_not_called()


def invite_call(user="201", host="office.test", remote="198.51.100.7:51234", transport="TLS", flow=True):
    """A stand-in for siphon-sip's Call as `@b2bua.on_invite` receives it."""
    return SimpleNamespace(
        from_uri=SimpleNamespace(user=user, host=host),
        source_ip=remote.rpartition(":")[0].strip("[]"),
        flow=SimpleNamespace(remote_addr=remote, transport=transport) if flow else None,
        auth_user=None,
        handover=Mock(),
    )


class InviteCallers(unittest.IsolatedAsyncioTestCase):
    """An INVITE on no registration's connection: handed over, or challenged first when siphon-pbx says so.

    Every path ends in exactly one handover, except an armed challenge, which is siphon-sip's 407 to send:
    a registered `@b2bua.on_invite` that sets no action drops the call silently.
    """

    def setUp(self):
        self.script = Script()
        self.siphon = self.script.siphon
        self.exchange = self.script.exchange
        self.path = self.script.module.INVITE_CALLER_PATH
        self.invite = self.script.module.invite

    def test_the_handler_is_registered_and_hands_over_to_the_app_siphon_pbx_renders(self):
        self.assertEqual(self.script.invite_handlers, [self.invite])
        config = (REPOSITORY / "crates" / "siphon-pbx-core" / "src" / "config.rs").read_text()
        self.assertIn(
            f'pub const DEFAULT_CONTROL_APP: &str = "{self.script.module.CONTROL_APP}";', config
        )

    def test_no_handler_is_registered_when_siphon_pbx_cannot_be_asked(self):
        # The control: `control.inbound` keeps every INVITE, as before the script had a handler.
        self.assertEqual(Script(token=None).invite_handlers, [])

    async def test_a_phone_on_the_connection_it_registered_is_handed_over_without_asking(self):
        self.siphon.registrar.lookup.return_value = [
            SimpleNamespace(received="sip:203.0.113.9:5060;transport=udp"),
            SimpleNamespace(received="sip:198.51.100.7:51234;transport=tls"),
        ]
        call = invite_call()
        await self.invite(call)
        self.siphon.registrar.lookup.assert_called_once_with("sip:201@office.test")
        call.handover.assert_called_once_with("pbx")
        self.assertEqual(self.exchange.sent, [])
        self.siphon.auth.require_proxy_digest.assert_not_awaited()

    async def test_another_connection_is_asked_about_in_the_registrars_binding_form(self):
        self.siphon.registrar.lookup.return_value = [
            SimpleNamespace(received="sip:198.51.100.7:40000;transport=tls")
        ]
        self.exchange.answers[self.path] = Answer(200, {"pass": True})
        call = invite_call()
        await self.invite(call)
        self.assertEqual(
            self.exchange.payload(self.path),
            {
                "source_ip": "198.51.100.7",
                "source_port": 51234,
                "transport": "tls",
                "from_host": "office.test",
            },
        )
        self.assertEqual(self.exchange.sent[0][2]["Authorization"], f"Bearer {TOKEN}")
        call.handover.assert_called_once_with("pbx")
        self.siphon.auth.require_proxy_digest.assert_not_awaited()

    async def test_an_ipv6_source_is_sent_without_its_brackets_as_the_call_path_writes_it(self):
        self.exchange.answers[self.path] = Answer(200, {"pass": True})
        await self.invite(invite_call(remote="[2001:db8::7]:5061"))
        payload = self.exchange.payload(self.path)
        self.assertEqual((payload["source_ip"], payload["source_port"]), ("2001:db8::7", 5061))

    async def test_a_challenge_that_is_not_answered_yet_leaves_the_407_to_siphon_sip(self):
        self.exchange.answers[self.path] = Answer(200, {"challenge": "office.test"})
        self.siphon.auth.require_proxy_digest.return_value = False
        call = invite_call()
        await self.invite(call)
        self.siphon.auth.require_proxy_digest.assert_awaited_once_with(call, realm="office.test")
        call.handover.assert_not_called()

    async def test_an_answered_challenge_hands_the_call_over_with_who_answered_it(self):
        self.exchange.answers[self.path] = Answer(200, {"challenge": "office.test"})

        async def answered(call, realm):
            call.auth_user = "201"
            return True

        self.siphon.auth.require_proxy_digest.side_effect = answered
        call = invite_call()
        await self.invite(call)
        call.handover.assert_called_once_with(
            "pbx", vars={"auth_user": "201", "auth_realm": "office.test"}
        )

    async def test_whatever_cannot_be_decided_is_handed_over_unchallenged(self):
        cases = {
            "unreachable": ConnectionError("refused"),
            "refused": Answer(500),
            "unreadable": Answer(200, ["not", "an", "answer"]),
            "empty realm": Answer(200, {"challenge": ""}),
        }
        for name, answer in cases.items():
            with self.subTest(name):
                self.siphon.auth.require_proxy_digest.reset_mock()
                self.exchange.answers[self.path] = answer
                call = invite_call()
                await self.invite(call)
                call.handover.assert_called_once_with("pbx")
                self.siphon.auth.require_proxy_digest.assert_not_awaited()

    async def test_an_invite_siphon_sip_has_no_flow_or_sender_for_is_handed_over_unasked(self):
        for call in (invite_call(flow=False), invite_call(user=None), invite_call(host="")):
            await self.invite(call)
            call.handover.assert_called_once_with("pbx")
        self.assertEqual(self.exchange.sent, [])

    async def test_a_failure_while_deciding_is_logged_and_the_call_still_handed_over(self):
        self.siphon.registrar.lookup.side_effect = RuntimeError("registrar unavailable")
        call = invite_call()
        await self.invite(call)
        call.handover.assert_called_once_with("pbx")
        self.siphon.log.error.assert_called_once()


if __name__ == "__main__":
    unittest.main()
