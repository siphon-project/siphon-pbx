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
SCRIPT = REPOSITORY / "deploy" / "siphon-sip" / "pbx_register.py"
SUMMARY_TYPE = "application/simple-message-summary"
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
        self.routes = {}
        self.exchange = Exchange()
        module = ModuleType("siphon")
        module.log = Mock()
        module.auth = SimpleNamespace(require_digest=AsyncMock(return_value=True))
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
            on_change=lambda handler: handler, save=Mock(return_value=True)
        )
        module.registration = SimpleNamespace(on_change=lambda handler: handler)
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
):
    headers = {"Event": event, "Expires": expires, "Accept": accept}
    if credentialed:
        headers["Authorization"] = 'Digest username="201"'
    return SimpleNamespace(
        to_uri=SimpleNamespace(user=extension, host=realm),
        auth_user=extension,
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

    def test_the_subscribe_handler_and_the_push_route_are_both_registered(self):
        self.assertEqual(self.script.registered["SUBSCRIBE"], self.policy.subscribe)
        handler, methods = self.script.routes["/message-waiting/{dialog}"]
        self.assertEqual(handler, self.policy.message_waiting)
        self.assertEqual(methods, ["POST"])

    def test_both_sides_of_the_hop_name_the_same_paths(self):
        # The script and siphon-pbx are deployed together but written apart; a renamed path on either
        # side is a push that lands nowhere, so the two literals are compared here.
        notifier = (REPOSITORY / "crates/siphon-pbx-core/src/message_waiting.rs").read_text()
        self.assertIn("POST /message-waiting/{dialog} HTTP/1.1", notifier)
        routes = (REPOSITORY / "crates/siphon-pbx-api/src/lib.rs").read_text()
        for path in (self.policy.SUMMARY_PATH, self.policy.SUBSCRIBED_PATH, self.policy.ENDED_PATH):
            self.assertIn(f'"{path}"', routes)

    def test_nothing_is_registered_when_siphon_pbx_cannot_be_asked(self):
        # No stub: with no token there is no way to read a summary or to be told a mailbox changed, so
        # SUBSCRIBE is left to siphon-sip rather than accepted and left silent.
        without = Script(token=None)
        self.assertNotIn("SUBSCRIBE", without.registered)
        self.assertEqual(without.routes, {})
        self.assertFalse(without.module.MWI_ENABLED)

    async def test_an_unsupported_event_package_is_refused_with_the_one_that_is_served(self):
        message = await self.subscribe(event="dialog;id=blf")
        message.reply.assert_called_once_with(489, "Bad Event")
        message.set_reply_header.assert_called_once_with("Allow-Events", "message-summary")
        self.accept.assert_not_called()
        self.assertEqual(self.exchange.sent, [])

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


if __name__ == "__main__":
    unittest.main()
