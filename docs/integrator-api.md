# Integrator API

How a system you run provisions an organisation on a siphon-pbx deployment with no browser session: with an
**operator token**, over HTTPS, in JSON. This is the contract. A route is in this document or it is not part of
it; a field not named here is refused.

Everything below sits under `/api/v1` on the **operator address** of the deployment (the one the operator
console is served on, such as `https://pbx.example.com`), never on an organisation's own hostname: a token is
nobody there.

Each section says which scope a route needs. The scopes are listed in [Scopes](#scopes). The routes are for
[trunks](#trunks), for [extensions and their SIP credentials](#extensions-and-their-sip-credentials) and for
[numbers and the default flow](#numbers-and-the-default-flow), for [prompts](#prompts) (the audio a flow or a
transfer's hold prompt plays), for [web calls](#web-calls) (a token that lets a
browser call into a flow) and for [placed calls](#placed-calls) (a call the PBX places for an organisation). Nothing else of an organisation has a route here: a
request for any other path under an organisation is refused to a token.

The machine-readable description of this API is the OpenAPI 3.1 document at `GET /api/v1/openapi.json` on the
operator address. It needs no token. It also describes the organisation and voice bot routes that are not in
this document, and `POST /api/v1/calls` (placing a call with an organisation API token; the operator's
equivalent is [below](#placed-calls)).

## Authentication

Send the token as a bearer credential:

```
Authorization: Bearer spbx_op_...
```

- **Issuing one.** An operator issues a token at the console's API tokens page, or from configuration management
  with `siphon-pbx operator-token issue` (the compose stack's `operator-token` one-shot). The variables and the
  command are in [configuration.md](configuration.md) (`SIPHON_PBX_OPERATOR_TOKEN_*`) and in the operator tokens
  section of [architecture.md](architecture.md). The token is shown once and acts as the operator who issued it,
  within its scopes, for 1 to 365 days (90 by default). Only a SHA-256 of it is stored.
- **No cookie, no `Origin`, no `X-Requested-With`.** A request that presents an `Authorization` header is decided
  by the token alone; a cookie beside it is never read. A request with an `Origin` header is refused with 403
  `token_from_a_browser`: a token is for programs.
- **A token that is not valid** (unknown, revoked or expired, one answer for all three) is 401 `invalid_token`.
- **A token without the scope the route needs** is 403 `missing_scope`. A route no token may use is 403
  `session_only`.
- Every change a token makes is recorded in the audit log as the operator, with the token's name, in the
  organisation's own log. Every refusal of a token that exists is recorded in the deployment's own log.

### Errors

Every error answer is JSON of one shape, and the `code` is what a client branches on:

```json
{ "error": { "code": "missing_scope", "message": "this operator token does not have the trunks:write scope" } }
```

The `message` is for people and may be reworded; the `code` is stable. The codes the routes in this document can
return, besides the ones above, are:

| Status | `code` | Meaning |
| --- | --- | --- |
| 404 | `not_found` | The organisation, the trunk, the extension or the flow does not exist (an id that is not an id too); or a number or block to detach that is not attached; or `"flow": "default"` where the organisation has no default flow. |
| 409 | `conflict` | The request clashes with what exists, such as a source network another organisation holds, no master key on the deployment to seal a password under, an extension a flow still uses, an organisation with no SIP domain, a mailbox the extension already has, or a number, block of numbers or catch-all another flow already holds. |
| 409 | `draft_pending` | A flow has changes nobody has published (or was never published), so a number is not attached to or detached from its live version. See [Numbers and the default flow](#numbers-and-the-default-flow). |
| 409 | `flow_exists` | The default flow was asked for and the organisation has a flow of that name. The answer carries its id as `error.flow_id`. |
| 409 | `no_deployment_voice_bot` | The default flow was asked for and the deployment has no voice bot. |
| 422 | `invalid` | The body was read and a value is refused: a setting out of range, a combination that does not fit, a name that does not match the address, a number that cannot be an extension, a `voicemail` that differs from the extension's mailbox. |
| 422 | `bad_request` | The body is JSON but not the shape the route takes: an unknown field, a missing required field, a value of the wrong type. |
| 400 | `bad_request` | The body is not JSON. |
| 415 | `bad_request` | A body was sent without `Content-Type: application/json`. |
| 503 | `database` | The database could not complete the request; repeat it. |

A response to every route in this document carries `Cache-Control: no-store`.

## Scopes

| Scope | Opens |
| --- | --- |
| `organisations:bots` | `GET` of an organisation's **own** voice bots, `PUT` of one by name and `DELETE` of one by id. A secret-bearing scope with no separate secrets scope: it sets the bot's secret, the address the call's audio is streamed to and what the bot is told about each call. It reaches neither the bot the deployment provides (`voice-bot:write`) nor any flow. |
| `trunks:read` | `GET` of an organisation's trunks. |
| `trunks:write` | Creating, changing and deleting an organisation's trunks, **except** what moves or sets a password. |
| `trunks:secrets` | Setting, replacing or clearing a trunk's password, and moving a trunk that holds one. It opens no route of its own: it is used **beside** `trunks:write`. |
| `extensions:read` | `GET` of an organisation's extensions and of an extension's device credentials (id, username, label, expiry). Never a secret. |
| `extensions:write` | Creating, renaming and deleting an organisation's extensions, giving one its mailbox, and setting its registration, outbound caller id and outbound flow. **Reaches no credential**: not to issue, rotate, revoke or read one, by any route. |
| `extensions:credentials` | Issuing, rotating and revoking the SIP credential of an extension, and issuing and revoking its device credentials. It opens the credential routes and nothing else; it does not read or write extensions, so a system that provisions phones holds it **beside** `extensions:write`. |
| `numbers:read` | `GET` of an organisation's numbers: every number, block of numbers and catch-all its live flows claim, and the flow each leads to; and `GET` of the numbers the organisation **owns**. |
| `numbers:write` | Making an organisation the **owner** of a number or a block of numbers, and taking one away; and attaching a number or a block of numbers to one of the organisation's flows, and detaching it. Each attach or detach is a new published version of that flow. It reads and edits nothing else of a flow. |
| `flows:write` | Applying the default flow, the default outbound flow and the flow its placed calls run to an organisation. It writes no other flow. |
| `calls:web` | Asking for a [web-call token](#web-calls) for an organisation, and reading back what became of one. It costs the organisation calls, so no other scope implies it. The organisation's limits on web calls are read with `organisations:read` and set with `organisations:write`. |
| `calls:originate` | [Placing a call](#placed-calls) for an organisation, and reading back what became of one. It costs the organisation calls, so no other scope implies it, and it is not an organisation API token's `calls:originate`: it opens only the two operator routes. |
| `prompts:read` | `GET` of an organisation's [prompts](#prompts) and of a prompt's audio. What a prompt holds is what callers are played, so no other scope implies it. |
| `prompts:write` | Uploading a prompt, replacing a prompt's audio and deleting a prompt that nothing uses. No other scope implies it. |
| `cdrs:read` | `GET /operator/cdrs`: every organisation's [call detail records](call-detail-records.md#pulling-cdrs) by cursor, or one organisation's. Billing data of every organisation, so no other scope implies it; it does not reach where records are delivered. |
| `queues:read` | `GET` of an organisation's [queue status](#queue-status): callers waiting, the longest wait and the agents free, as counts. No other scope implies it. |
| `queues:agents` | Reading who is [logged in to an organisation's queues](#queue-agents), logging them in and out, and putting them on a break. It changes nothing else of a queue, and no other scope implies it. |
| `calls:history` | `GET` of [what happened to one call](#call-history) of an organisation, while it is up and after it: who was rung, which queue held the caller, which bot took them, and how each ended. It names callers and colleagues, so no other scope implies it, and it changes no call. |

The scopes for organisations and the voice bot (`organisations:read`, `organisations:write`, `voice-bot:write`)
are described in [architecture.md](architecture.md). **No scope reads a flow's blocks**: an operator token has no
`flows:read`, and `flows:write` and `numbers:write` write only what their section says.

A token reaches an organisation's secrets never, unless it carries a secret scope. There are two (plus `organisations:bots`, below):
`trunks:secrets` and `extensions:credentials`; `organisations:bots` is a third that opens its own routes. Issue `trunks:secrets` only to a system you trust with the carrier
credentials of every organisation: a token that holds it can send any organisation's trunk password to a host it
names. Issue `extensions:credentials` only to a system you trust to register phones: a token that holds it can
issue a password for any extension of any organisation, and register a phone of its own as that extension.

## Trunks

A trunk is an organisation's account with a carrier. Its **name** is unique in the organisation and is the key
you provision it by. Its `id` is a UUID the server makes.

`{organisation}` below is the organisation's id, as the operator organisations routes return it. Percent-encode a
trunk name in a path (`Main carrier` is `Main%20carrier`).

### The trunk, as it is read

```json
{
  "id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
  "name": "Main carrier",
  "direction": "both",
  "host": "carrier.example.com",
  "port": 5060,
  "transport": "udp",
  "authentication": "digest",
  "carrier_identifies_us_by": "number",
  "diversion_headers": "both",
  "media": "auto",
  "username": "office-pbx",
  "has_password": true,
  "realm": "carrier.example.com",
  "registers": true,
  "registration_interval_secs": 600,
  "contact_user": "0123456789abcdef0123456789abcdef",
  "source_networks": ["198.51.100.0/24"],
  "created_at": "2026-11-20T09:00:00Z",
  "updated_at": "2026-11-20T09:00:00Z",
  "owner_node": null,
  "handoff_node": null,
  "preferred_node": null,
  "outbound_via_owner": true,
  "carries_extensions": false,
  "proxy": null,
  "registration_user": null,
  "max_concurrent_calls": 30,
  "max_calls_per_second": null,
  "calls_up": 4,
  "presented_number": null,
  "registration": { "state": "refused", "code": 403, "at": "2026-11-20T09:05:00Z" }
}
```

**The password is never in an answer.** `has_password` says whether one is stored. `contact_user`, `owner_node`,
`handoff_node` and `calls_up` are the server's: they are read, never written. `calls_up` is the calls the trunk
carries now, across every node, as its limits count them; it is null for a trunk with no limit, which counts
nothing.

**`registration` says whether the carrier accepts the trunk's registration.** It is read-only and is in the two
`GET`s below (scope `trunks:read`) and nowhere else: not in a `PUT`'s answer, and not something a body sets. It is
`{"state", "code", "at"}`, aggregated over the nodes that are running and have reported:

| `state` | When | `code` | `at` |
| --- | --- | --- | --- |
| `registered` | at least one node holds the registration | null | the latest such report |
| `refused` | none holds it and at least one node's attempt failed | the SIP status of the most recent failure, null when the carrier gave no answer | that report |
| `registering` | the trunk registers and none holds it and none failed: nothing reported yet, or a node that reports it unregistered and is about to register | null | the latest report, null when there is none |
| `not_registering` | the trunk does not register (`registers` is false) | null | null |

So one node holding the registration outweighs another that was refused, and a refusal outweighs a node that has
not got as far. A node that has stopped running is not read. `refused` is what a wrong password looks like:
the write succeeds and the carrier answers `401` or `403` afterwards, usually within seconds. There is no webhook
for a change; read it again.

### The trunk, as it is written

The body of `PUT` is exactly these fields, and an unknown field is refused 422 `bad_request`. A field marked optional
may be left out.

| Field | Type | Meaning |
| --- | --- | --- |
| `name` | string | Required. 1 to 80 characters after trimming; must equal the name in the path. |
| `direction` | `"inbound"`, `"outbound"`, `"both"` | Required. Which calls the trunk carries. |
| `host` | string | Required. A DNS name or an IP address. |
| `port` | integer | Optional. Left out, the carrier is found by DNS (SRV first, then the transport's default port); a port given turns SRV off. |
| `transport` | `"udp"`, `"tcp"`, `"tls"` | Required. |
| `authentication` | `"ip"`, `"digest"` | Required. `ip`: the trunk is known by `source_networks`, with no username, password or realm. `digest`: it has a `username` and a password, and may register. |
| `username` | string | Required for `digest`, refused for `ip`. Printable ASCII, no spaces, quotes or backslashes, at most 128. |
| `password` | string | Write-only; see below. At most 256 characters, no control characters, no `${`. |
| `realm` | string | Optional, `digest` only. Any realm the carrier challenges with, if left out. |
| `registers` | boolean | Optional, false if left out. Only a `digest` trunk registers. |
| `registration_interval_secs` | integer | Optional, 3600 if left out. 60 to 86400. |
| `source_networks` | array of strings | Optional. CIDR networks or single addresses the carrier sends from. No two overlap, and none overlaps another organisation's (409 `conflict`). |
| `carrier_identifies_us_by` | `"number"`, `"account"` | Optional, `"number"` if left out. `account` needs `digest`. |
| `diversion_headers` | `"both"`, `"history_info"`, `"diversion"`, `"none"` | Optional, `"both"` if left out. |
| `media` | `"auto"`, `"plain"`, `"srtp"` | Optional, `"auto"` if left out (SRTP over TLS, plain RTP otherwise). |
| `preferred_node` | string | Optional. A registering trunk is registered from that node whenever it is running. |
| `outbound_via_owner` | boolean | Optional, true for a trunk that registers and false for one that does not. Calls out leave from the node that registers the trunk. Only a trunk that registers may set it; an explicit false is honoured. |
| `carries_extensions` | boolean | Optional, false. Not for an `inbound` trunk. |
| `proxy` | string | Optional outbound proxy: a SIP URI such as `sip:sbc.example.com:5060;transport=udp` (`sips:` is TLS), no user part, no parameter but `transport`. Every request of the trunk is sent there while `host` stays the registrar and account domain, for a carrier whose domain has no DNS record. Resolved by A/AAAA, never SRV: with no port it goes to 5060 (5061 over TLS), so give a port when the carrier's is not that. An inbound call is recognised as the trunk's when it comes from the proxy's addresses, and `host` is then not looked up at all. Empty or null: none. Changing it on a trunk that holds a password needs `trunks:secrets`. |
| `registration_user` | string | Optional registration number: the user part of the address of record the trunk registers under (`sip:<registration number>@<host>`, the To and From of its REGISTER), for a carrier that wants a phone number there while `username` is used only in the Digest `Authorization`. A SIP user part of at most 64 characters: letters, digits, ``-_.!~*'()&=+$,?/`` and `%HH` escapes (a leading `+` is fine); no `@`, `:`, `;` or whitespace. Empty or null: the `username` is the user part. Not for an `ip` trunk. Changing it on a trunk that holds a password needs `trunks:secrets`. |
| `max_concurrent_calls` | integer | Optional, no limit if left out or null. 1 to 100000. The most calls, in and out together, the trunk carries at once, counted across every node: a call in past it is refused `503` before any flow runs, and a call out skips the trunk for the next one the flow names (or leaves by `no_route` when none has room). Counted per organisation, so two organisations' trunks on one carrier never count each other's calls. A limit set while calls are up counts only the calls that start after it. |
| `max_calls_per_second` | integer | Optional, no limit if left out or null. 1 to 100000. The most new calls, in and out together, the trunk takes in any one second, refused and skipped the same way. |

**The password.** A `digest` trunk needs one when it is created. On a change, a body with no `password` (or an
empty one) keeps the stored password. A body with a `password` replaces it. A change to `ip` authentication clears
it. The deployment must have a master key configured, or a password cannot be sealed and the answer is 409
`conflict`.

### `GET /operator/organisations/{organisation}/trunks`

Scope `trunks:read`. The organisation's trunks, by name, as an array of trunks. An organisation with none is `[]`.

- 200: the array.
- 404 `not_found`: no such organisation.

### `GET /operator/organisations/{organisation}/trunks/{trunk_id}`

Scope `trunks:read`. One trunk.

- 200: the trunk.
- 404 `not_found`: no such organisation, or no such trunk in it (another organisation's trunk id is not found
  either).

### `PUT /operator/organisations/{organisation}/trunks/by-name/{name}`

Scope `trunks:write`; `trunks:secrets` as described below. **Set the trunk of this name to exactly the body:**
create it if the organisation has none, change it if it has one. The body is the written trunk above, and its
`name` must equal `{name}` (compared after trimming, case-sensitively). This route never renames a trunk.

- **201** and the trunk: it did not exist and was created.
- **200** and the trunk: it existed and was set to the body. Sending a body that is already what is stored is
  answered 200 and changes nothing a client could see (`updated_at` moves).
- 403 `missing_scope`: the token lacks `trunks:write`, or the body needs `trunks:secrets` and the token lacks it.
- 404 `not_found`: no such organisation.
- 409 `conflict`: a source network another organisation holds, or no master key for a password.
- 422 `invalid`: a value refused, or a body whose `name` is not `{name}`; 422 `bad_request`: a body of the wrong shape.

**Idempotency.** The name is the key: repeating the request, or two requests at once, ends with one trunk and
never an error for the second. Exactly one of two concurrent first requests is answered 201 and the other 200.
The body is the whole state: a field left out takes its default, it is not kept from before (only the stored
password is kept when none is sent).

**What `trunks:secrets` governs.** Without it, the request is refused with 403 `missing_scope` (the message names
`trunks:secrets`, the refusal is recorded against the token, and nothing is written) when it would:

- set or replace a password (a non-empty `password` in the body), on a new trunk or an existing one;
- clear a stored password (change an existing `digest` trunk that holds one to `ip` authentication);
- move a trunk that holds a password: change its `host`, `port` or `transport`, which would send the stored
  password to a different destination.

A token without it can still create a trunk with no password to guard (`ip` authentication), change anything
about such a trunk, and change a `digest` trunk that holds a password in any way that sets, clears and moves
nothing (its interval, its networks, its direction, its username or realm). A `digest` trunk is created with a
password, so creating one needs `trunks:secrets`; a digest body with no password is 422 `invalid` instead.

The two secret checks are decided against the stored trunk inside the write, so a password stored by another
request while yours is in flight cannot slip through.

### `DELETE /operator/organisations/{organisation}/trunks/{trunk_id}`

Scope `trunks:write`. Delete the trunk, its stored password and its source networks. A registering trunk is
de-registered from the carrier.

- 204, no body.
- 404 `not_found`: no such organisation or trunk, which includes a trunk already deleted: **repeating a delete
  answers 404**, and the way to be idempotent is to treat that 404 as done.

### `PUT /operator/organisations/{organisation}/trunks/{trunk_id}/presented-number`

Scope `trunks:write`. **Say which of the trunk's own numbers a call out over it shows**, or leave it to the carrier.
It is read as `presented_number` on the trunk (`null` until one is set) and written only here: it is not a field of
the `PUT` by name, which leaves it as it is. It is the same function as the console's, so its rules are the
console's. Body:

```json
{ "presented_number": "+15550140" }
```

`presented_number` is one number, 7 to 15 digits not starting with 0 and with an optional leading `+`, or `null`
(or an empty string) to leave the number to the carrier. It must be one the trunk holds: **assign it to the trunk
first**, with `trunk` on [`POST .../owned-numbers`](#post-operatororganisationsorganisationowned-numbers).

- 200: the trunk, with the number set.
- 403 `missing_scope`: the token lacks `trunks:write`.
- 404 `not_found`: no such organisation, or no such trunk in it.
- 422 `invalid`: not a number of that shape, or **a number that is not one of this trunk's own numbers**, which
  includes one the organisation does not own, and one it owns but has assigned to another trunk or to none.
  Nothing is written.
- 422 `bad_request`: a field this route does not take.

A trunk stops presenting a number when it is taken out of the trunk's numbers (see
[`DELETE .../owned-numbers/{entry}`](#delete-operatororganisationsorganisationowned-numbersentry)).

### Effects of a write

A write has the same effects as the same change made in the organisation's console: siphon-sip is asked to
re-read the trunks and carriers siphon-pbx serves it, the trunk's DNS name is resolved again, and the node that
registers the trunk decides again at once. A trunk that registers is therefore registering within seconds,
without a restart of anything.

## Voice bots

An organisation's **own** voice bots, for a system that switches an organisation between the bot the deployment
provides and one of its own. Scope `organisations:bots` for all three routes, which reaches neither the
deployment's bot (`voice-bot:write`) nor any flow. A voice block that names no bot reaches the organisation's bot
while it has exactly one, and the deployment's bot while it has none; so an organisation set up this way has one.
A voice block (in a flow document: the `bot` field of `voice_bot`, `voice_menu` and `prepare_voice_bot`) can also
name the deployment's bot outright with the reserved value `"operator"`, whatever bots the organisation has of its
own; a flow naming it is refused at publish while the deployment has no bot. It is not a bot id: a bot's `id` is a
UUID, and `destination.voice_bot` of a placed call takes only ids.

- `GET /operator/organisations/{organisation}/voice-bots`: the organisation's bots, `[]` for none. Each is read as
  the organisation's own route reads it (`id`, `name`, `endpoint`, `has_secret`, `context`, `media`, `audio`,
  `prepare_url`, `instance_domain`, `instance_network`, `created_at`, `updated_at`, ...). The secret is never returned.
- `PUT /operator/organisations/{organisation}/voice-bots/by-name/{name}`: **set the bot of this name to exactly the
  body**, 201 when created and 200 when set. The body: `name` (must equal the path, else 422 `invalid`),
  `endpoint` (`wss://`, or `ws://` where the operator allows it, same screening as the organisation's route),
  `secret` (write-only, needed the first time; absent or empty on a change keeps the stored one), and optionally
  `context`, `media`, `audio`, `prepare_url`, `instance_domain` and `instance_network` (a list of one to eight CIDRs
  the bot may name an instance by IP address inside, each wholly inside a private network the deployment names, else
  422; `[]` clears it), which default as the organisation's route does.
- `DELETE /operator/organisations/{organisation}/voice-bots/{bot_id}`: 204; 404 for none or one already gone.

409 `organisation_bots_not_allowed` while the operator lets organisations use only its own bot; 409 `conflict` when
the organisation already has a bot of another name, and on a delete while a draft or live flow names the bot. Every
write is in the organisation's audit log as the operator, with the token's name.

## Transfers from a voice bot

Where an organisation's voice bot may hand a caller on. A bot asks for a transfer **by name**, to one of the
organisation's transfer destinations, or **by number**, which the organisation must allow (`allow_any_number`,
off by default). A transfer to a number, whether named directly or a destination's own number, is placed through
the organisation's **default outbound flow**, so an organisation without one refuses it (`no_outbound_flow`): give
it one with [`POST .../default-outbound-flow`](#post-operatororganisationsorganisationdefault-outbound-flow).

`allow_any_number` also lets a bot answer the prepare step with a number to `dial` instead of taking the call, in
a flow whose Prepare bot block has its `dial` port connected. That number is put to the outbound flow as a bot's
transfer to a number is, so a number the outbound flow will not place (premium or international ranges it refuses)
is refused `422 outbound_flow_refuses`; the flow's own Dial out then places it, and the dialling plan's emergency
numbers are refused whatever the outbound flow says. A number the dialling plan reads as an extension (the
organisation's own, or one on a linked phone system) is not put to the outbound flow: the Dial out sends it only
over a trunk that carries extensions.

**Letting a bot transfer to any number it names**, for a system that keeps the numbers itself and has the bot
name them:

1. `PUT .../transfer-destinations` with `"allow_any_number": true` (scope `organisations:write`);
2. `POST .../default-outbound-flow` with `{}` (scope `flows:write`), treating 409 `flow_exists` as done.

### `GET /operator/organisations/{organisation}/transfer-destinations`

Scope `organisations:read`. The organisation's transfer settings:

```json
{
  "destinations": [
    {
      "name": "sales",
      "description": "Questions about an order",
      "target": { "number": "+15550100" },
      "modes": ["cold"]
    }
  ],
  "allow_any_number": true,
  "any_number_permitted": true,
  "hold_prompt": null,
  "silent_hold": false
}
```

- `destinations`: in the order a bot is told them. `name` is what the bot names (lowercase letters, digits, `-`
  and `_`, unique), `description` what it is told the destination is for, `target` where the call goes and never
  sent to a bot (`{"extension": "201"}`, `{"number": "+15550100"}`, `{"ring_group": ["201", "202"]}` or
  `{"queue": "<queue id>"}`), and `modes` how it may be reached (`cold`, `warm`, `refer`).
- `breakout_key` (optional): for a destination whose target is a queue, the key a caller presses while waiting in the
  queue to leave it and go back to the bot that sent them there (see
  [breakout](#transferring-a-caller-into-a-queue)). One of `0`-`9`, `*` and `#`, as a one-character string. Left
  out, a queued caller has no way out but an agent or the queue's own failover. Refused `422` (`invalid`, naming
  `breakout_key`) on a destination that is not a queue, or for any other key.
- `caller_id` (optional): the caller ID the party rung sees, for a destination that is a number reached `cold` or
  `warm` (a warm transfer's consult call). `{"kind": "caller"}` is the original caller's number (a caller who
  withheld theirs stays withheld), `{"kind": "number", "number": "+15550100"}` is one of the organisation's own
  numbers, and `{"kind": "withheld"}` presents as anonymous (`Privacy: id`, RFC 3323, with no asserted identity; the `From` is the trunk's own identity, as for any withheld call out). Left out, the organisation's
  outbound flow decides, as it always did. It rides on the same identity a call out has (`From`,
  `P-Asserted-Identity`), and a trunk whose carrier will not present a number it did not assign may still
  override it. **A `refer` is placed by the caller's own side, so the PBX cannot choose what it presents:** the
  setting is ignored for a refer listed beside `cold` or `warm`, and refused for a destination whose only mode is
  `refer`. It is also refused for an extension, a ring group and a queue, which are internal. A call back placed
  to a destination (not a transfer) does not use it. A number the organisation has given up since is checked
  again when a call uses the destination: the transfer is then placed as if no `caller_id` were set, and the
  PBX logs an error. The far side is shown the number in `From` and `P-Asserted-Identity` only: no `Diversion`
  or `History-Info` names the organisation's own number. **A carrier that refuses the call because of the
  identity (`403`) is not retried with another one:** the transfer fails with the carrier's own final code, and
  the bot's transfer answer says so (`the destination could not be reached (403)`). The call record's leg names
  the caller ID it presented, see [call detail records](call-detail-records.md).
- `allow_any_number`: whether the organisation lets its bot transfer to a number it names.
- `any_number_permitted`: whether the operator lets organisations allow that. While it is `false`,
  `allow_any_number` is treated as off and cannot be turned on.
- `hold_prompt`: the `id` of one of the organisation's [prompts](#prompts), which a caller hears while the bot
  consults a destination. `null` plays the regional ringback tone on a loop, chosen from the organisation's
  dialling plan (calling code `1` North American, `44` British, anything else or no plan European). Upload the
  prompt first (`POST .../prompts`, scope `prompts:write`) and set the `id` it answers with here.
- `silent_hold`: with no `hold_prompt`, `true` leaves the caller in silence instead of the ringback tone. A set
  `hold_prompt` always wins.

### `PUT /operator/organisations/{organisation}/transfer-destinations`

Scope `organisations:write`. **Replaces the whole settings** with the body: `destinations` (required, `[]` for
none), `allow_any_number` (default `false`), `hold_prompt` (default `null`, the ringback tone) and `silent_hold` (default
`false`). A destination left out is removed
and a field left out is reset, so send everything the organisation should keep. Answers 200 with the settings as
`GET` reads them.

- 409 `any_number_not_allowed`: `allow_any_number` is `true` while the operator does not permit it. Nothing is
  written.
- 409 `conflict`: the body leaves out a destination one of the organisation's flows still names.
- 422 `invalid`: a destination does not hold up, for instance an extension or queue the organisation does not
  have, a ring of several extensions in `warm` mode, or a `caller_id` that is a number the organisation does not
  own, on a destination that is not a number, or on one reached only by `refer`.

The write is in the organisation's audit log as the operator (`transfer-destinations.replaced`), naming each
destination and its modes but never a target's number.

### Transfer settings with an organisation API token

An organisation's own API token reads and replaces the same settings at its own hostname, so an integrator that
holds one needs no operator token:

| Scope | Opens |
| --- | --- |
| `transfers:read` | `GET /api/v1/settings/transfer-destinations`: the destinations, `allow_any_number`, the hold settings and whether the operator permits any number. |
| `transfers:write` | `PUT /api/v1/settings/transfer-destinations`: replaces the whole list. No other scope implies it, and it does not read (`transfers:read` is issued beside it). |

The body and the answers are those of the operator route above, including `caller_id`, and the checks are the same
code: the same 409 and 422 answers, a `caller_id` number the organisation does not own refused, nothing written on
a refusal. There is no organisation in the path, and a token of another organisation sent here is not a token at
all (401). A token without the scope is 403 `insufficient_scope`, and a request carrying an `Origin` is refused. The
console's session reaches the same two routes unchanged. A change is in the organisation's audit log
(`transfer-destinations.replaced`) as the account that issued the token, with the token's name beside it.

### What the bot's socket sees across a warm transfer

A `warm` transfer takes the bot off the caller while it consults the destination. The bot asks on
`POST /voice/sessions/{token}/transfer` (body `destination` or `number`, `mode`, `summary`, and for a bot behind a
load balancer an optional `connect`, the `ws://` or `wss://` address of the instance that holds this caller; it is
screened as a ready callback's `connect` is, and a value that fails, or one sent with `cold` or `refer`, is
`422` with nothing placed). The audio socket carries none of what follows except the audio: no control message
tells the bot that the consult started, ended or failed.

**When the consult starts**, the bot is detached from the caller and the caller hears the hold audio. The
caller's socket then **ends**. Do not wait for, or depend on, a stop message from the PBX: none is sent. Treat any
end of that socket (a close with or without a status code, or a dropped connection) as the same event, and do
not read a close code as meaning anything. The caller's own bot session is **not** over.

**The outcome is only ever the answer to the transfer request.** That request stays open, held for at most 210
seconds, which is longer than a warm transfer can last (it rings for at most 120 seconds and then consults for
at most 60). The answer is `200 {outcome, reason?}` with `outcome` one of `completed`, `declined`, `no_answer`,
`busy`, `refused` or `failed` (a transfer to a queue is answered `queued` at once, below). Keep the request open across the hold, and do not end your side of the session
because the socket closed.

**When the consult does not go through** (declined, busy, no answer, the destination hanging up, the consult
timer running out, or the consult not being placeable), the PBX hangs the consult up, stops the hold audio and
opens a **new socket** to the bot, and only then answers the request. So:

- The new socket is dialled to the session's own address, the one the first socket used, with the same
  `?call=` (the call's SIP Call-ID) and the same `&session=` token. When the transfer request carried `connect`,
  the new socket goes to that instance instead, with the same token. A bot behind a load balancer should
  therefore name the instance in `connect`, so that the consult and the hand-back reach the process that holds
  the caller.
- It opens as the first one did: a `start` text frame (a new stream, the same call), then binary L16 audio
  frames at the rate the `start` frame announces. The caller is back on the bot's pipeline, with the same media
  settings as before the consult. Accept it for the same session and carry on with the same caller.
- The new socket can arrive **before** the answer to the transfer request. Do not treat the arrival of the socket
  as the verdict, and do not wait for the request's answer before accepting the socket.
- A caller who hangs up during the consult ends the call: the request is answered `failed` and there is no new
  socket.

**When the destination takes the call** (`completed`), the bot is not given the caller back. The caller's call
is bridged to the destination's, and the request is answered `200 {"outcome": "completed"}`. No new socket opens.
The consult's own session (a separate session, with `kind: consult` in its brief, which the same bot serves on
the destination's side) is detached at the same moment and its socket ends in the same way. After `completed`
the caller's session token stays valid only until the call hangs up, and only for stopping the call's
recording; every other route on it answers `404`.

**The recording of a warm-transferred call** is one part: when the destination answers the consult and the call
is being recorded (and the bot has not stopped the recording), the consult is mixed into the caller's recording.
The caller is on the left channel, the destination and your consult bot on the right, and the hold audio the
caller hears meanwhile is left out of the file. The consult is taken out again before the caller is bridged
to the destination, so after a `completed` the recording carries on as the next part, as for any bridged call.
It needs siphon-sip 1.24.0 on siphon-rtp 1.4.0 or later; on an older engine the call goes on exactly as before and
the consult is not in the recording.

**If the bot's own connection fails during the consult** (the bot closes it, or it breaks, before the PBX has
detached it), the PBX notes that the bot went away and lets the transfer finish. A destination that takes the
call is still put through. One that does not has nobody to give the caller back to, so no new socket is
opened, the request is still answered with the verdict, and the call leaves the voice block by its
`unavailable` exit. So do not close the caller's socket yourself during a warm transfer.

### Transferring a caller into a queue

A destination whose target is a queue puts the caller in that queue's line. It is reached **cold only**: a
destination that targets a queue and lists `warm` or `refer` is refused `422` when it is written, and a transfer
request for one of those modes to a queue is `403 {reason: "mode_not_allowed"}` with nothing placed.

`POST /voice/sessions/{token}/transfer` with `{"destination": "<queue destination>", "mode": "cold"}` is
answered `200 {"outcome": "queued"}` **as soon as the caller is in the queue**. The caller's socket **ends** at
that moment (the same way as at the start of a warm consult: do not wait for a stop message, and treat any end
of the socket as the one event). A queue that cannot take the caller is refused at once, before anything moves:
`403 {reason: "queue_closed"}` when nobody staffs it and it does not let callers join an empty line,
`queue_not_found` when it was deleted since the destination was written, and `queue_self_transfer` when the bot is
one of that queue's own agents (the caller would be offered back to a bot for ever). The caller stays with the bot.

The session stays valid while the caller waits, up to the queue's own maximum wait. A second transfer request in
that time is refused `403 {reason: "transfer_under_way"}`, and a report (`choose`, `finish`) is noted and
ignored. What comes of the wait is not another answer to the request, which has been answered:

- **An agent answers.** The caller is bridged to the agent and the session ends as after a `completed` transfer:
  the token keeps only the recording-stop route and the read of the transfer's state (below).
- **The wait runs out,** or the queue fails the caller over (nobody left to answer), and the call leaves the voice
  block by its **`queue_failover`** exit, which the flow draws to whatever should happen to a caller no agent took.
  `queue_failover` is optional: a flow that does not draw it takes `unavailable` instead, so no published flow
  needs changing and no caller is left with nothing driving the call. The bot no longer holds the call, and its token is narrowed to the read of the transfer's state alone.
- **The caller presses the destination's `breakout_key`.** The caller leaves the queue and is handed back to the
  **same bot session**, as after a warm transfer that did not go through: a new socket opens to the session's own
  address (a queued transfer has no `connect`), with the same `?call=` and the same `&session=` token, and the
  token is valid throughout. Its `start` frame carries **`"metadata": {"resumed": "breakout"}`**, so the bot can
  tell a caller coming back from a new one before any audio flows, and greet them accordingly. A first socket's
  `start` frame and a warm transfer's hand-back carry no `metadata`. The transfer then reads `breakout`, and the
  call stays in the voice block with a fresh deadline of the block's whole length. The bot may send the caller
  into the queue again. A destination with no `breakout_key` has no such exit, and any other key is ignored.
  The key is read from the caller's DTMF, so the bot should tell the caller which key it is before it sends them.
- **The caller hangs up while waiting.** The call ends, the caller leaves the queue and the session closes.

**Why a queued transfer answers at once when a warm one is held.** A warm transfer's verdict is at most three
minutes away, so its request is held open for up to 210 seconds and the answer is the verdict. A queue's wait runs
up to 7200 seconds, which no proxy or client holds a request open for, so the request is answered `queued` when
the caller is placed and the end of the wait is the call's business, not the request's.

### Reading the state of a transfer

`GET /voice/sessions/{token}/transfer` answers how the session's **latest** transfer request stands, so a bot that
was told `queued` (or whose warm request timed out on its side) can find out how it ended. It is authenticated as
the transfer request is (the session token in the path and the session's bot's own secret as a bearer credential)
and is not in the OpenAPI document, which describes `/api/v1` only.

```json
{ "state": "queued", "mode": "cold", "destination": "line" }
```

`state` is one of `pending` (a warm consult is still running, or a queue join has not been answered yet),
`queued` (the caller waits in a queue), `completed`, `breakout` (the caller left the queue by its `breakout_key` and
is back with the bot), `failover` (the queue's wait ran out or its failover fired),
or, for a transfer that did not go through, the value the transfer request answers with: `declined`, `no_answer`,
`busy`, `refused`, `failed`. `reason` is there when there is one. `mode` is `cold`, `warm` or `refer`, and the
request's `destination` or `number` is echoed back as it was sent.

- **404** when the session has made no transfer request, and the usual bare `404` for an unknown, expired or
  other bot's token or a wrong secret, so a miss says nothing about whether a session exists.
- **The latest request is the one read.** A request refused before anything was placed reads `refused`, with its
  reason. The exception is a request refused as `transfer_under_way`: it does not replace the transfer that is
  under way, which is the one the bot is waiting on.
- **After a transfer ends the call's way, the token still answers this read** (an addition to the rule that a
  completed transfer leaves only the recording stop). A `completed` transfer's token keeps the recording stop and
  this read; a queued transfer that ends by `failover` leaves the bot with no say over the call, so its token is
  narrowed to this read alone and a recording stop is `404`. Every other route is `404` either way. The reason is
  the polling bot: one that was told `queued` has nothing else to learn how the wait ended from. The token goes
  with the call.
- **One cheap read:** answered from the call's own state without waiting on anything. Poll a few seconds apart,
  not in a tight loop. The socket's `start` frame (`metadata.resumed` is `"breakout"`) is the push signal that the
  caller is back, and the poll is for the outcomes that do not reconnect the bot.

### Bringing a bot into a listened call

A Listen step gives the organisation's own listener a send-only copy of the call's audio and a session token for
the call. With that token the listener may ask for one of the organisation's voice bots to enter the running
two-party call:

`POST /voice/sessions/{token}/join`, body

```json
{ "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "mode": "take_over", "party": "caller",
  "other_party": "hold", "reason": "the caller asked to cancel the contract" }
```

- `bot` is one of the organisation's voice bots by id, or `operator` for the bot the deployment provides. It is
  resolved by the same rule a Voice bot block's is, so an operator that does not let organisations add bots of
  their own answers with its own.
- `mode` is `take_over` (the bot replaces one party), `join` (the bot is a third voice both parties hear, and it
  hears both) or `whisper` (the bot speaks to one party only, and hears both).
  In a `join` or a `whisper` the bot hears a mono mix of both parties, with no echo cancellation, noise
  suppression or speech detection on it: of the bot's audio settings only its wire rate applies, and the bot
  takes its own turns. A `take_over` gives the bot the party with the bot's settings, as a Voice bot block does,
  and if the media engine reports that the bot took the other party the PBX gives it back at once and notes why
  in the call's path.
- `party` is `caller` or `callee`. It is **required** for `take_over` (the party the bot replaces), **refused** for
  `join`, and for `whisper` is the party spoken to, the callee (the organisation's own side) when absent.
- `other_party`, for a `take_over` only (refused for the others): what the party left behind hears while the bot
  has the other, `hold` (the organisation's hold music, looped; the default) or `silence`.
- `reason` is up to 500 characters, optional. The bot is told it in its brief (`kind: "join"`, and `join` with
  the `mode`, the `party` and the `reason`) and in the `metadata.joined` of the `start` frame its socket opens
  with, so it can open with the right sentence.

The listener's own bearer secret and session token authenticate it, as every session route is. **Only a
listener's token takes it**: a token of a bot serving the call, of a consult, or of a bot that was itself brought
in is `403 {"outcome":"refused","reason":"not_a_listener"}` and nothing is sent to the call. The request is held
open until the bot is on the call or the reason it is not is known:

| Status | Body | Meaning |
|---|---|---|
| `200` | `{"outcome":"started","mode","party"?}` | The bot is on the call. |
| `409` | `{"outcome":"refused","reason"}` | `not_answered`, `no_answerer` (answered, but not connected to a second party: a prompt, a menu), `bot_on_the_call` (a voice block's bot has the call), `already_joined`, `call_busy` (a queue, a transfer's consult, a translation or a pickup owns the media), or `invalid_state` (the media engine refused for the state of the call's media). |
| `422` | `{"outcome":"refused","reason"}` | `bad_request` (a `party` that does not go with the `mode`, an unreadable body) or `bot_unavailable` (the bot is gone, or not one the organisation can reach). |
| `503` | `{"outcome":"refused","reason"}` | `unsupported` (this deployment's media engine does not offer joining) or `not_served`. |
| `410` | `{"outcome":"call_ended"}` | The call ended before the request was read, or while the bot was being brought in. |

**A refusal leaves the call exactly as it was**, and nothing a bot does can end the call. The bot's turn ends
when it reports `{"outcome":"finished"}` or `failed` on its own session (`POST /voice/sessions/{token}/report`),
or when its socket closes, and the call goes on between its two parties: a take-over gives the party back and
stops the hold music, a join or a whisper is stopped. A joined bot may report nothing else: it cannot choose,
transfer or place a call.

**The listener's copy keeps running** for as long as the bot is on, and so does the call's recording. The call's
path records when the bot came in (which bot, how, which party, why) and when it let go.

**What leaves the machine.** The audio of the party or parties the bot is given goes to the bot's own endpoint,
under the same transport rules and per-bot secret as any voice bot's, with its brief: the call id, what the bot's
`context` setting allows, and the `reason` the listener gave. Nothing else, and to nowhere else. The Listen step is
the organisation's consent for it, as it is for the copy. The route is not in the OpenAPI document, which describes
`/api/v1` only.

### Reading the state of a bot's destinations

`GET /voice/sessions/{token}/destinations` tells a bot, before it commits a caller, whether each place it may send
the caller is reachable right now: "they are on another call, shall I take a message?", "there are four people
ahead of you". It is authenticated exactly as a transfer is (the session token in the path and the session's bot's
own secret as a bearer credential; any miss is the same bare `404`) and it is not in the OpenAPI document, which
describes `/api/v1` only. A session that is a consult, is still being prepared, or has been narrowed to stopping
the recording has no destinations and is a `404`.

It lists **only the destinations the bot's voice block lets it transfer to**, in the organisation's order: the
same list a transfer is checked against, so it reveals nothing the bot cannot already name. **No phone,
registration address, number or caller** is in it.

```json
{
  "destinations": [
    { "name": "support", "kind": "extension", "state": "busy" },
    { "name": "desks", "kind": "ring_group", "available": 2, "size": 3 },
    { "name": "mobile", "kind": "number", "state": "unknown" },
    { "name": "sales", "kind": "queue", "waiting": 3, "agents_available": 1,
      "agents_present": 2, "longest_wait_secs": 42, "expected_wait_secs": null }
  ],
  "partial": false
}
```

- `extension`: `state` is `available` (registered and free), `busy` (on a call, or held in a queue's wrap-up) or
  `unavailable` (not registered). It is the very state a flow's Extension status block reads, **busy anywhere in
  the cluster**: an extension on a call another node carries is `busy` here and to that block in a flow alike.
  An extension bound to a Microsoft Teams user has no phone registered but is reachable, so it reads `available`,
  or `busy` while the cluster has it on a call; a queue judges its agents the same way. An extension with neither
  a phone nor Teams reads `unavailable`.
- `ring_group`: how many members are `available` now, of `size`, counting a Teams-bound member as above.
- `number`: always `unknown`. The PBX cannot know whether somebody outside can take a call.
- `queue`: `waiting` callers in line, `agents_available` (members free now), `agents_present` (members who are there: logged in and not away, whatever
  they are doing, so on a call counts and a break, do-not-disturb or a logged-out member does not; the queue
  status's `away` and `logged_out` are the ones left out, so `agents_available` 0 with `agents_present` above 0 is a
  queue where everybody is busy, and both 0 one where nobody is there), `longest_wait_secs` (the caller who
  has waited longest), summed over every node that runs the queue. `expected_wait_secs` is **always `null` for now**:
  the queue does not estimate a wait yet, and a made-up number would be worse than none; an estimate will fill it
  in without changing the shape. A queue is one line kept by one owning node once every live node of the cluster
  takes part; until then (a rolling upgrade) its callers are in one line **per node**, so the numbers are
  cluster-wide but the order of callers is not.
- `partial` is `true` when a live node of the cluster did not answer, so a call it carries or callers waiting on
  it are not counted: what is listed is what is known, and a count may be short. A bot may say less about it.
  `false` when every live node answered, and always on a deployment of one node.

A destination that is a queue is listed, with its callers waiting and agents available, so a bot can offer a
callback instead of sending the caller in blind; a transfer into it is [answered `queued`](#transferring-a-caller-into-a-queue).

## Prompts

A **prompt** is a recording an organisation's flows, its mailboxes and its transfer `hold_prompt` play to a caller,
named and unique by name in the organisation. A system that provisions organisations uploads them here so
`hold_prompt` and a flow have audio to point at (a transfer's `hold_prompt` is a prompt's `id`). The same operations are at an organisation's **own hostname** for
a backend holding an **organisation API token** with `prompts:read` or `prompts:write` (`GET` and `POST
/api/v1/prompts`, `GET` and `PUT /api/v1/prompts/{id}/audio`, `DELETE /api/v1/prompts/{id}`; no cookie, no
`Origin`); the console's own session reaches them too. Both are described in the OpenAPI document.

A prompt is read as:

```json
{
  "id": "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
  "name": "please-hold",
  "duration_ms": 2500,
  "sample_rate": 8000,
  "channels": 1,
  "size_bytes": 40044,
  "created_at": "2026-12-09T09:00:00Z"
}
```

Audio is uploaded as a WAV file and stored as 16-bit PCM whatever it arrived as; it is read back that way. The body
is the file itself, sent as `Content-Type: audio/wav` (anything else is 415 `media_type`), up to 20 MiB of audio
(413 above that).

```
curl -X POST 'https://pbx.example.com/api/v1/operator/organisations/ORGANISATION_ID/prompts?name=please-hold' \
  -H 'Authorization: Bearer spbx_op_...' -H 'Content-Type: audio/wav' --data-binary @please-hold.wav

curl -X POST 'https://office.example.com/api/v1/prompts?name=please-hold' \
  -H 'Authorization: Bearer spbx_...' -H 'Content-Type: audio/wav' --data-binary @please-hold.wav
```

### `GET /operator/organisations/{organisation}/prompts`

Scope `prompts:read`. The organisation's prompts by name, as an array of prompts (without audio). `[]` for none.

- 404 `not_found`: no such organisation.

### `POST /operator/organisations/{organisation}/prompts?name={name}`

Scope `prompts:write`. Add a prompt of this name from the WAV body. 201 and the prompt.

- 409 `conflict`: the organisation has a prompt of that name.
- 415 `media_type`: the body is not sent as `audio/wav`. 413: the body is over the limit.
- 422 `invalid`: not a WAV file, an encoding that is not understood, empty or too long, or the name is empty.

### `GET` and `PUT /operator/organisations/{organisation}/prompts/{prompt_id}/audio`

`GET` (scope `prompts:read`): the prompt as `audio/wav`, with an `ETag` that is the SHA-256 of the bytes; send it back
as `If-None-Match` to get a 304 while it is unchanged. `PUT` (scope `prompts:write`): replace the audio with the
WAV body, as `POST` reads it. The prompt keeps its id and name, so whatever plays it plays the new audio from the
next call on. 200 and the prompt. The refusals are `POST`'s, and 404 `not_found` for no such prompt.

### `DELETE /operator/organisations/{organisation}/prompts/{prompt_id}`

Scope `prompts:write`. 204, no body. 409 `conflict` while a flow, the transfer settings' `hold_prompt` or a mailbox
greeting uses the prompt: change that first. 404 `not_found` for no such prompt, which includes one already
deleted.

### Prompts with an organisation API token

The routes above, at the organisation's own hostname: `GET /prompts` and `POST /prompts?name=` (scopes
`prompts:read` and `prompts:write`), `GET` and `PUT /prompts/{id}/audio`, `DELETE /prompts/{id}`. The token is the
organisation's own, so there is no organisation in the path, and a token of another organisation sent here is not a
token at all (401). A request carrying an `Origin` is refused (403 `forbidden`), and a token that lacks the scope is
403 `insufficient_scope`. Every change is in the organisation's audit log as the account that issued the token, with
the token's name beside it.

## Queue status

How an organisation's queues are doing right now, for a wallboard or a supervisor's screen. Two routes give the
same answer:

| Route | Takes |
| --- | --- |
| `GET /api/v1/queues/status` at the organisation's own hostname | an organisation API token with `queues:read`, or a console session with the queues section |
| `GET /operator/organisations/{organisation}/queues/status` | an operator token with `queues:read`, or an operator's session |

```json
{
  "queues": [
    {
      "id": "00000000-0000-0000-0000-000000000000",
      "name": "Sales",
      "waiting": 3,
      "longest_wait_secs": 42,
      "agents": { "total": 6, "available": 1, "ringing": 0, "on_call": 3, "wrap_up": 1, "away": 1,
                  "logged_out": 0 },
      "today": { "entered": 120, "answered": 104, "abandoned": 9, "failed_over": 4 }
    }
  ],
  "partial": false
}
```

- Every queue of the organisation is in it, by name. An organisation without queues has an empty list.
- `waiting` and `longest_wait_secs` are added up over every node of the cluster.
- `agents.total` counts every member the queue is configured with: voice bots, and agents who log in to the queue
  and are not logged in now. Every member is in exactly one of the other counts, so they add up to `total`. The
  first that applies is the one:
  - `logged_out`: a member who logs in to the queue and is not logged in;
  - `on_call`: on a call anywhere in the cluster; a voice bot holding as many calls as its maximum;
  - `ringing`: being offered one of the queue's callers;
  - `wrap_up`: in the wrap-up after a queue call;
  - `away`: on a break from the queue, on do-not-disturb, or with no phone, app or Teams line that can be reached;
    a voice bot the organisation does not have;
  - `available`: could take a call now. An agent resting after an unanswered offer is still counted here: only the
    node running the queue knows about that rest.
- `today` counts the waits on the [call detail records](call-detail-records.md) of calls that ended today, in the
  organisation's time zone, so it adds up to what a system reading those records counts. `entered` is every wait,
  however it ended (a caller who pressed the breakout key too, so it can be more than the other three together);
  `answered`, `abandoned` and `failed_over` are the waits whose `result` says so. A call that waited in a queue twice
  counts twice. A record is made about 15 seconds after its call ends, so a call shows up here that much later, and
  a caller still in the line is in `waiting`, not here.
- `partial` is `true` when a node of the cluster could not be asked, or when the list of nodes could not be read at
  all so none was asked. The counts are then what is known and may be off.
- No caller and no agent is named. The answer is `Cache-Control: no-store`; polling every few seconds is fine
  within the token's request limit.

## Queue agents

A member of a queue whose settings say they log in (`dynamic`) is offered callers only while logged in, and any
member can take a break. A program, such as an agent's desktop, reads and sets both per queue, and an agent does it
for their own phone from their own account:

| Route | Takes |
| --- | --- |
| `GET /api/v1/queues/agents`, `GET /api/v1/queues/{id}/agents` and `PUT /api/v1/queues/{id}/agents/{number}` at the organisation's own hostname | an organisation API token with `queues:agents`, or any console session: an administrator or a member granted the queues section reaches every agent, any other member only their own (below) |
| `GET /operator/organisations/{organisation}/queues/{queue_id}/agents` and `PUT .../agents/{number}` | an operator token with `queues:agents`, or an operator's session |

`GET /api/v1/queues/agents` answers every queue with at least one agent the caller may see, by name, each with
those agents as `GET /api/v1/queues/{id}/agents` gives them:
`[{"queue": {"id": "…", "name": "Support"}, "agents": [ … ]}]`.

**An agent's own account.** A member of the organisation who is not granted the queues section reaches only the
extensions they hold, in the queues those extensions are members of: `GET /api/v1/queues/agents` lists exactly
those (it is how they find their queues), a queue none of their extensions is in is `404`, and a colleague's
extension is `404`, the same answer as one that is not a member. Their console page (You) offers the same.

`PUT` takes `logged_in`, `paused` or both, with an optional `reason` beside `paused: true`, and leaves what is not
in the body as it is. It answers with the agent; `GET` answers a list of them:

```json
{ "extension": "202", "dynamic": true, "logged_in": true, "logged_in_at": "2026-12-01T09:00:00Z",
  "paused": true, "paused_at": "2026-12-01T12:00:00Z", "pause_reason": "lunch" }
```

- Setting what it already is changes nothing: `logged_in_at` and `paused_at` stay the time of the first request. A
  repeated `paused: true` does replace the reason, by none if it gives none.
- An agent on a break (`paused`) is in the queue still and is offered no caller, whether they log in or not, and
  **does not count as staffing it**. A queue whose agents are all on a break, or logged out, has nobody, and follows
  its settings for that: `leave_when_empty` sends its waiting callers on, and `join_when_empty: false` turns new ones
  away. An agent who is logged in and busy on a call still counts, and so does one who is on a break only from
  another queue.
- `reason` is one line of at most 100 characters. It is only stored and shown, goes when the break ends, and is not
  in the audit log.
- Logging out ends the break. A break of an agent who is not logged in is `409`.
- Any of this reaches every node within a few seconds. An agent who logs out or takes a break during a call
  keeps it and is offered no other.
- A member who does not log in (`dynamic` is `false`) is always in the queue: `logged_in` is `true`, and logging them
  out is `409`. An extension that is not a member is `404`. Voice bots are not listed.
- Saving the queue's settings leaves logins and breaks alone. Taking a member out of the queue ends both.
- Each change is in the organisation's audit log (`queue.agent_logged_in`, `queue.agent_logged_out`,
  `queue.agent_paused`, `queue.agent_resumed`).

## Extensions and their SIP credentials

An extension is a number inside an organisation (2 to 6 digits, not starting with 0) with a name, usually a
mailbox of its own, and a phone that registers as it. Its **number** is unique in the organisation and is the key
you provision it by. A phone registers with a **SIP credential**: the username is the extension's number, the
realm is the organisation's SIP domain, and the password is generated by the server.

`{organisation}` is the organisation's id and `{number}` the extension's number.

### The extension, as it is read

The same JSON the organisation's own extensions list returns:

```json
{
  "number": "201",
  "name": "Front desk",
  "mailbox": "0b9d7a5e-0000-4000-8000-000000000001",
  "holder": null,
  "outbound_caller_id": null,
  "outbound_flow_id": null,
  "registration_allowed": true,
  "do_not_disturb": false,
  "forwarding": { "always": null, "busy": null, "no_answer": null, "no_answer_seconds": 20 }
}
```

`mailbox` is the id of the extension's own mailbox, or `null` when it has none. `holder`, `do_not_disturb` and
`forwarding` are the organisation's own to set and have no route here. **No answer carries a credential or its
digests**: whether an extension has one is not readable with `extensions:read`.

### `GET /operator/organisations/{organisation}/extensions`

Scope `extensions:read`. The organisation's extensions, by number length then number, as an array. An
organisation with none is `[]`.

- 200: the array.
- 404 `not_found`: no such organisation.

### `GET /operator/organisations/{organisation}/extensions/{number}`

Scope `extensions:read`. One extension.

- 200: the extension.
- 404 `not_found`: no such organisation, or no such extension in it.

### `PUT /operator/organisations/{organisation}/extensions/{number}`

Scope `extensions:write`. **Set the extension of this number to this name:** create it if the organisation has
none, rename it if it has one. The body:

| Field | Type | |
| --- | --- | --- |
| `name` | string | Required. Trimmed; not empty. A mailbox of its own is named after it, so it is renamed with it. |
| `voicemail` | boolean | Optional. **Takes effect at creation only.** See below. |

A field not named here is 422 `bad_request`.

- **201** and the extension: it did not exist and was created, with a mailbox of its own unless `voicemail` is
  `false`.
- **200** and the extension: it existed and was renamed. Repeating a request that is already what is stored is
  answered 200.
- 403 `missing_scope`: the token lacks `extensions:write`.
- 404 `not_found`: no such organisation.
- 422 `invalid`: the number is not an extension number (digits only, 2 to 6, not starting with 0), is longer
  than the organisation's dialling plan allows, or is one of its emergency numbers; the name is empty; or
  `voicemail` is refused as below.
- 422 `bad_request`: a body of the wrong shape.

**Idempotency.** The number is the key: repeating the request, or two requests at once, ends with one extension
and never an error for the second. Exactly one of two concurrent first requests is answered 201 and the other 200.

**`voicemail`.** Left out, a new extension gets a mailbox and an existing one is not asked. Given, it is applied
when the extension is created. On an extension that **exists**, a `voicemail` that differs from whether it has a
mailbox now is refused with **422 `invalid`**, and nothing is changed (not the name either): the answer says to
use the mailbox route (`POST …/mailbox`) to give an extension its mailbox. It is never silently ignored. Taking
a mailbox away, with its messages, is the organisation's to do and has no route here, so `voicemail: false`
on an extension that has one is refused too.

### `DELETE /operator/organisations/{organisation}/extensions/{number}`

Scope `extensions:write`. Delete the extension, its credential and its own mailbox with its messages. As in the organisation's console, an extension that a flow or a queue names, that is the target
of another extension's forward, or whose mailbox a flow records into is **held back**.

- 204, no body.
- 403 `missing_scope`.
- 404 `not_found`: no such organisation or extension, which includes one already deleted: **repeating a delete
  answers 404**, and the way to be idempotent is to treat that 404 as done.
- 409 `conflict`: something still uses it; the message says what.

### `PUT /operator/organisations/{organisation}/extensions/{number}/registration`

Scope `extensions:write`. Body `{"allowed": true | false}`. Whether the extension's phone may register. Off, its
REGISTER is refused, the bindings it holds are dropped on every node and nothing is rung for it; the extension
stays a valid target (it reads as unavailable) and **its credential is kept**, so on again the phone registers
with the password it has. Setting what it already is changes nothing.

- 200 and the extension. 404 `not_found`. 422 `bad_request` for any other field.

### `PUT /operator/organisations/{organisation}/extensions/{number}/outbound-caller-id`

Scope `extensions:write`. Body `{"outbound_caller_id": "+15550100"}`, or `null` for the trunk's own. The number
calls from the extension show. **It must be one of the organisation's own numbers** (the list under Trunks, see `numbers:write`), written as
digits with an optional leading `+`, 7 to 15 of them; any other is 422 `invalid` and the setting is left as it
was.

- 200 and the extension. 404 `not_found`. 422 `invalid`.

### `PUT /operator/organisations/{organisation}/extensions/{number}/outbound-flow`

Scope `extensions:write`. Body `{"outbound_flow_id": "<flow id>"}`, or `null` for the organisation's own. The
outbound flow calls placed from the extension run. It must be an outbound flow of the organisation's own: another
organisation's flow is 404 `not_found`, and an inbound flow is 422 `invalid`.

- 200 and the extension. 404 `not_found`. 422 `invalid`.

### `POST /operator/organisations/{organisation}/extensions/{number}/mailbox`

Scope `extensions:write`. No body. Give the extension the mailbox of its own: the way to turn voicemail on for an
extension that was created without it.

- **201** and the mailbox (`id`, `name`, `greeting`, `max_message_secs`, `extension`, `members`, `email_delivery`).
- 404 `not_found`: no such organisation or extension.
- 409 `conflict`: it already has one.

### `POST /operator/organisations/{organisation}/extensions/{number}/credential`

Scope `extensions:credentials` (and **only** that: `extensions:write` alone is refused). **Issue the extension's
SIP credential, or rotate it** if it has one. No body.

```json
{ "username": "201", "realm": "phones.example.com", "password": "Hk7mQ2xRwB9tVn4cYfD3sLpa" }
```

- **201** with `Cache-Control: no-store`. The `password` is **in this answer only**: the server keeps its MD5 and
  SHA-256 digests (RFC 7616) and not the password, so it cannot be shown again, is in no other answer and in no
  audit entry. Keep it from this answer, or rotate.
- **Rotating** (issuing again) invalidates the previous password at once: siphon-sip is told to drop what it
  cached of it on every node. Rotation is not idempotent by design: each request makes a new password.
- 403 `missing_scope`: the token lacks `extensions:credentials`. The message names it; the refusal is recorded in
  the deployment's audit log against the token, and nothing is written.
- 404 `not_found`: no such organisation or extension.
- 409 `conflict`: the organisation has no SIP domain yet (the operator gives it one, with
  `organisations:write`); the digests are made for it. If the SIP domain is changed afterwards the credential
  no longer matches and is issued again.

The credential is written as it is in the organisation's console: an entry `credential.issued` in the
organisation's audit log as the operator with the token's name, and siphon-sip's cache is dropped.

### `DELETE /operator/organisations/{organisation}/extensions/{number}/credential`

Scope `extensions:credentials`. Revoke the credential: the phone can no longer register.

- 204, no body, `Cache-Control: no-store`.
- 403 `missing_scope`.
- 404 `not_found`: no such organisation, extension, or **credential**, which includes one already revoked:
  repeating a revoke answers 404, and the way to be idempotent is to treat that 404 as done.

### Device credentials

An extension has one **main** credential (the routes above) and any number of **device credentials**, one per
phone or app, so a second device never replaces the first's password and a lost one is revoked alone.

- Each device has its own SIP username, `<number>-<suffix>` (for example `201-k3x9p2qa`), and registers to the
  **extension's** address of record: its calls and the extension's other devices work as for any registration.
- Revoking one removes only that device's registration. The main credential and the other devices are untouched.
- A credential with a `ttl_secs` is refused by siphon-sip once it has expired, and its registration is removed
  within about 30 seconds.
- siphon-sip keeps **at most 3 bindings per extension**, counting every device and the main credential.

### `POST /operator/organisations/{organisation}/extensions/{number}/credentials`

Scope `extensions:credentials` (and only that). Issue a credential for one more device. Body, both fields optional,
unknown fields refused (send `{}` for neither):

```json
{ "label": "laptop", "ttl_secs": 604800 }
```

- `label`: what the device is called, at most 64 characters, no control characters.
- `ttl_secs`: how long it works, 60 seconds to 365 days. Absent, it does not expire.

```json
{ "id": "7f3c1b0e-0000-4000-8000-000000000001", "username": "201-k3x9p2qa", "realm": "phones.example.com",
  "password": "Hk7mQ2xRwB9tVn4cYfD3sLpa", "expires_at": "2026-12-25T10:00:00Z" }
```

- **201** with `Cache-Control: no-store`. The `password` is in this answer only, as for the main credential.
- 403 `missing_scope`. 404 `not_found`: no such organisation or extension. 409 `conflict`: no SIP domain yet.
- 422 `invalid`: `ttl_secs` or `label` out of bounds.

Recorded in the organisation's audit log as `credential.device_issued`.

### `GET /operator/organisations/{organisation}/extensions/{number}/credentials`

Scope `extensions:read`. The extension's device credentials, oldest first, never a password and not the main
credential: `[{ "id", "username", "label", "realm", "issued_at", "expires_at", "current" }]`. `current` is false
when the organisation's SIP domain changed since: issue a new one. `Cache-Control: no-store`. 404 `not_found`.

### `DELETE /operator/organisations/{organisation}/extensions/{number}/credentials/{id}`

Scope `extensions:credentials`. Revoke one device's credential: it can no longer register and what it registered is
removed. 204, no body. 404 `not_found` for an unknown id, one of another extension or organisation, or one already
revoked or expired. Recorded as `credential.device_revoked`.

The organisation's own console and API use the same shapes at `/api/v1/extensions/{number}/credentials[/{id}]`,
for a signed-in user with the extensions section; they are not reachable with an API token.

### `POST /operator/organisations/{organisation}/extensions/{number}/ice-servers`

Scope `extensions:credentials` (and only that). The ICE servers a phone needs to set up a call through the
deployment's TURN relay. No body. The answer is the same `{"ice_servers": [...]}` as the signed-in user's
`GET /api/v1/webrtc/ice-servers`.

```json
{ "ice_servers": [ { "urls": ["turn:192.0.2.10:3478"], "username": "1767225600:ext-<organisation id>-201", "credential": "..." } ] }
```

- **200** with `Cache-Control: no-store`. Without a configured relay the list is empty.
- The credential is short-lived: its `username` starts with the expiry (Unix seconds), and the relay refuses it
  after that. **Ask again before each call** rather than keeping one.
- The username is `<expiry>:ext-<organisation id>-<extension number>`, so the relay's logs say which extension an
  allocation belongs to. It cannot be mistaken for a user's (`m-...`) or a web call's (`wc-...`).
- `turns:` URIs use the organisation's first hostname.
- 403 `missing_scope`. 404 `not_found`: no such organisation, or no such extension in it.
- 409 `no_hostname`: a relay is configured and the organisation has no hostname.

**What `extensions:credentials` governs.** A credential is a secret: whoever can issue one can register a phone as
that extension and place and receive its calls. The server therefore decides it **twice**: the route table asks
for `extensions:credentials`, and the write asks again, from how the request was authenticated. An operator signed
in to the console is refused as it is inside a view of the organisation (403 `secret_in_a_view`), and a token
without the scope is refused with 403 `missing_scope`. A token with `extensions:write` or `extensions:read` has
**no route** to read, set or rotate a credential.

### Effects of a write

A write has the same effects as the same change in the organisation's console: a registration or credential
change asks every node to drop siphon-sip's cache of the credential, so a phone switched off or rotated stops
registering within moments, not when its cached entry lapses. Every write is one entry in the organisation's
audit log (`extension.created`, `extension.updated`, `extension.deleted`, `extension.registration_set`,
`extension.outbound_caller_id_set`, `extension.outbound_flow_set`, `mailbox.created`, `credential.issued`,
`credential.revoked`, `credential.device_issued`, `credential.device_revoked`) as the operator, with the token's name; a refused request writes nothing there.

## Numbers and the default flow

A number leads to a flow because that flow's **inbound block** claims it. There are three ways a flow claims
numbers, and a call takes the most specific that matches: a **number** named outright, a **block** of consecutive
numbers (written `from` to `to`, both included, 7 to 15 digits each, the same length, not starting with 0), and
the organisation's **catch-all**, which takes every other number it has. A number leads to one flow on the whole
deployment, so one organisation cannot hold a number another does.

Attaching a number is therefore a change to a flow: **a new published version of that flow, made from its live
version with the number added to its inbound block.** The same publish an administrator makes in the console does
it, in one transaction, so what a number may be, who else may hold it and what the flow must still satisfy are
that publish's own rules, with its own refusals. A request never changes a draft that somebody is editing, and
never leaves one half-made: it either publishes the new version or changes nothing.

**A flow may claim only numbers its organisation owns.** The organisation's own list, the one its administrator
keeps under Trunks, is what an attach is held to: a number or block that is not all in it is refused, exactly as
the administrator's own publish of that flow refuses it. So a number is **owned first** (see
[the owned numbers](#post-operatororganisationsorganisationowned-numbers)) and **attached second**; with a token
and no browser, both are done here.

`{organisation}` is the organisation's id, `{number}` a dialled number (digits with an optional leading `+`;
`+15550123` and `15550123` are the same number, and the one already stored is kept as it was written) and
`{range}` a block written `from-to`, such as `15550140-15550149` or `+15550140-+15550149`. In a path, `+` is
literal and may also be sent as `%2B`.

### The numbers an organisation owns

An entry of the list is one number or one block of consecutive numbers, optionally assigned to one of the
organisation's trunks. It is read and written as the administrator's `/trunks/numbers` reads and writes it, by the
same functions, so every rule of that list is these routes' too.

```json
{ "id": "5d0e8b2a-7f41-4c93-b6a0-3e9f1c2d4a5b", "from": "+15550123", "to": "+15550123", "label": "Reception", "trunk": null, "created_at": "2026-11-20T09:00:00Z" }
```

`to` is the same as `from` for a single number.

### `GET /operator/organisations/{organisation}/owned-numbers`

Scope `numbers:read`. The organisation's own numbers and blocks, in number order, assigned to a trunk or not.

- 200: an array of entries as above, empty for an organisation with none.
- 404 `not_found`: no such organisation.

### `POST /operator/organisations/{organisation}/owned-numbers`

Scope `numbers:write`. **Make the organisation the owner of a number, or of a block of consecutive numbers.**
Body:

| Field | Type | |
| --- | --- | --- |
| `from` | string | The number, or the first of the block: digits with an optional leading `+`, 7 to 15 of them, not starting with 0. |
| `to` | string | Optional. The last number of the block, which it includes, of the same length. Left out for a single number. |
| `label` | string | Optional. At most 100 characters. |
| `trunk` | string | Optional. The id of one of the organisation's trunks to assign it to. |

```json
{ "from": "+15550140", "to": "+15550149", "label": "Reception" }
```

- **201** and the entry. It is the organisation's own list from then on: its administrator sees it under Trunks,
  and a flow of the organisation may claim it.
- 403 `missing_scope`: the token lacks `numbers:write`.
- 404 `not_found`: no such organisation, or a `trunk` that is not one of its trunks.
- 409 `conflict`: a number in the entry is **already held, by this organisation or by any other on the system**.
  A number belongs to one organisation. Nothing is written.
- 422 `invalid`: not a number or a block (the message says which end and why), or a label over the limit.
- 422 `bad_request`: a field this route does not take.

It is **not idempotent**: owning a number the organisation already owns is the 409 above, so a provisioning system
that retries reads the list first, or treats that 409 as done once it has checked whose it is.

### `PATCH /operator/organisations/{organisation}/owned-numbers/{entry}`

Scope `numbers:write`. **Move an entry to another of the organisation's trunks, relabel it, or both, in one step.**
`{entry}` is the `id` the list gives. Body, with at least one field:

| Field | Type | |
| --- | --- | --- |
| `trunk_id` | string | Optional. The id of one of the organisation's trunks to assign the entry to. Left out, the trunk stays. It is named `trunk` on the entry as it is read and added, and `trunk_id` here. |
| `label` | string | Optional. At most 100 characters; an empty string takes the label off. Left out, the label stays. |

```json
{ "trunk_id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "label": "Reception" }
```

It is one transaction and one row: **the organisation owns the number before, during and after**, so a call to it is
never refused for want of an owner, and a failed request changes nothing. The entry keeps its `id` and **the flow
the number is attached to is not touched**. A trunk that loses a number it presented stops presenting it, as when
the entry is removed.

- **200** and the entry, as the list reads it.
- 403 `missing_scope`: the token lacks `numbers:write`.
- 404 `not_found`: no such organisation, no such entry, or a `trunk_id` that is not one of its trunks (another
  organisation's trunk is not found either). Nothing is written.
- 422 `invalid`: neither field given, or a label over the limit.
- 422 `bad_request`: a field this route does not take.

### `DELETE /operator/organisations/{organisation}/owned-numbers/{entry}`

Scope `numbers:write`. Take an entry out of the organisation's own numbers; `{entry}` is the `id` the list gives.

- **204**, no body.
- 403 `missing_scope`.
- 404 `not_found`: no such organisation, or no such entry (which includes one already removed).
- 409 `conflict`: **a live flow of the organisation still claims a number in the entry, or an extension presents
  one as its caller ID.** The message says which. Detach the number from the flow first. A trunk that presented a
  number the removal leaves outside its own numbers stops presenting it, and that is recorded in the log.

### What the numbers are, as they are read

```json
{
  "numbers": [
    { "number": "+15550123", "flow_id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "flow_name": "Main line" }
  ],
  "ranges": [
    { "from": "15550140", "to": "15550149", "flow_id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "flow_name": "Main line" }
  ],
  "catch_all": { "flow_id": "7c1e9d20-3b5a-4c6d-8e7f-0a1b2c3d4e5f", "flow_name": "Every call to the voice bot" }
}
```

`numbers` are as the flow writes them, by number; `ranges` have their ends as digits without a `+`; `catch_all` is
`null` when no flow of the organisation takes every other number. What is listed is what a call is **routed**
from, the claims of the flows' live versions, and not a flow's draft.

### `GET /operator/organisations/{organisation}/numbers`

Scope `numbers:read`. Every number, block and catch-all of the organisation, each with the flow it leads to.

- 200: the object above, with empty `numbers` and `ranges` and a `null` `catch_all` for an organisation with none.
- 404 `not_found`: no such organisation.

### `PUT /operator/organisations/{organisation}/numbers/{number}`

Scope `numbers:write`. **Lead this number to this flow.** The body names the flow **one of two ways, and exactly
one**; any other field, or both, or neither, is refused:

| Field | Type | |
| --- | --- | --- |
| `flow_id` | string | The id of one of the organisation's flows, as the organisation's flow list gives it. |
| `flow` | `"default"` | The organisation's [default flow](#post-operatororganisationsorganisationdefault-flow), found by its name, `Every call to the voice bot`. |

```json
{ "flow_id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b" }
```

The answer says which flow and which version is live:

```json
{ "number": "+15550123", "flow_id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "flow_name": "Main line", "live_version": 2 }
```

- **201** and the answer: the number was not in the flow's live version, and a new version that names it is live.
  `live_version` is that version.
- **200** and the answer: the flow's live version **already names it**. Nothing was written: no new version, no
  audit entry. `live_version` is the version that was already live. A number is the same number with or without
  its leading `+`, so `15550123` is answered 200 for a flow that names `+15550123`.
- 403 `missing_scope`: the token lacks `numbers:write`.
- 404 `not_found`: no such organisation; no such flow in it (another organisation's flow id is not found
  either); or `"flow": "default"` where the organisation has no flow of that name, which says to apply it or to
  name a flow by `flow_id`.
- 409 `draft_pending`: the flow has **unpublished changes**, or has never been published. See below.
- 409 `conflict`: another flow holds the number. The message says which: `... already leads to flow "X"; remove it
  there first` for another flow of this organisation, and `... was claimed elsewhere just now; try again` when
  two publishes raced. A number another organisation owns is not this one's to attach: it is the 422 below.
  Nothing is written.
- 422 `invalid`: what the flow's validator refuses: **the number is not one the organisation owns** (the message is the
  one the administrator's own publish gives, `... is not one of the organisation's numbers: add it under Trunks
  first`; own it with [`POST .../owned-numbers`](#post-operatororganisationsorganisationowned-numbers)), the number is not a number (digits with an optional `+`) or is
  an emergency number of the organisation's plan or 112 or 911, and the message says so; the flow is outbound,
  has no inbound block, or has more than one, so which block takes the number is not for a request to say; a
  `flow_id` that is not an id; both of `flow_id` and `flow`, or neither; or `flow` of anything but `"default"`.
- 422 `bad_request`: a field this route does not take.

**Idempotency.** The number is the key. Repeating a request, or sending two at once, ends with the number once and
no error for the second: of two concurrent first requests exactly one publishes a version (201) and the other
finds it there (200). Attaching many numbers to one flow at once is safe: they queue on the flow, and each is a
version of its own, made on the version before it.

**Unpublished changes.** Publishing makes the flow's draft the new version, so an administrator's unpublished edit
would go live with the number, or be thrown away by it. A request is therefore refused with 409 `draft_pending`,
and nothing is changed, when the flow's draft differs from its live version, and when the flow was never
published. Ask the organisation's administrator to publish or discard their changes (a draft equal to the live
version is no change), then repeat the request. The check comes **after** the idempotent answer: a number the
live version already names is answered 200 whatever state the draft is in, so a retry that arrives after an
administrator has started editing is still answered.

### `DELETE /operator/organisations/{organisation}/numbers/{number}`

Scope `numbers:write`. **Take this number away from the flow of the organisation that names it**, as a new
published version of that flow without it. No body, and no flow to name: a number leads to one flow.

- **204**, no body.
- 403 `missing_scope`.
- 404 `not_found`: no such organisation, or the number is **not attached to any live flow of the organisation**,
  which includes one already detached and one that another organisation holds: **repeating a detach answers 404**,
  and the way to be idempotent is to treat that 404 as done. It is 404 and not 204 so that a number mistyped in
  a deprovisioning request is told apart from one that was removed.
- 409 `draft_pending`: the flow that names it has unpublished changes, as above.
- 422 `invalid`: the flow that names it does not validate as it stands (a refusal of the publish).

### `PUT /operator/organisations/{organisation}/number-ranges/{range}` and `DELETE`

Scope `numbers:write`. The same as a number, for a **block of consecutive numbers**, written `from-to` in the
path. The body of the `PUT` is the same (`flow_id` or `flow`), and so are the answers; the `PUT` answer carries
the ends as the request wrote them:

```json
{ "from": "+15550140", "to": "+15550149", "flow_id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "flow_name": "Main line", "live_version": 3 }
```

- A block is both ends as numbers of the **same length, 7 to 15 digits, not starting with 0, the first not higher
  than the last**. Anything else is 422 `invalid`, the message saying which end and why; so is a path that is not
  `from-to`. Written with or without the `+`, a block is the same block, and one the flow's live version already
  claims is 200 with no new version.
- A block that overlaps another **block of this flow** is 422 `invalid` (a number leads to one flow, and a flow
  does not claim a number twice); one that overlaps another **flow's** block of this organisation is 409 `conflict`; a block not all among the
  organisation's own numbers, another organisation's included, is 422 `invalid`.
- `DELETE` detaches the block **with exactly these ends**: a part of a block is a different block and is 404. A
  block not attached, or another organisation's, is 404 `not_found`.

### `POST /operator/organisations/{organisation}/default-flow`

Scope `flows:write`. **Give the organisation the default flow:** an inbound flow named `Every call to the voice
bot` that hands every call to the voice bot the deployment provides. The body is optional (below).

The flow is the **catch-all** of the organisation, so it takes every number no other flow of the organisation
claims, and anything an administrator draws later wins over it. It claims no number by name: attach numbers to it
with `PUT .../numbers/{number}` and `{"flow": "default"}`. It reaches the deployment's bot while the organisation
has no bot of its own, and the organisation's own bot from the moment it sets one up; an organisation with two
bots of its own makes that choice ambiguous, and is refused as below. It is an ordinary flow once it exists:
published as version 1, and the organisation's administrator can edit, publish again, rename or delete it.

**It needs a voice bot in the deployment, and no more.** The operator's setting that gives organisations created
from then on this flow does not govern this route: this is the operator asking for the flow for one organisation,
so it applies with that setting on or off.

**The body is optional**: none, `{}` and `{"voice_bot": null}` are the same request, and make the flow described
above, whose voice block names no bot. `{"voice_bot": "operator"}` makes the voice block name the operator's bot
(the reserved value `operator`), so adding a bot of the organisation's own later does not move this flow's calls
to it. Any other `voice_bot` is 422 `invalid`. A flow made naming `operator` is no longer the plain default, so
the operator's update of default flows reports it with no provenance and leaves it alone.

```json
{ "flow_id": "7c1e9d20-3b5a-4c6d-8e7f-0a1b2c3d4e5f", "flow_name": "Every call to the voice bot" }
```

- **201** and the answer: the flow was created and published, in one transaction.
- 403 `missing_scope`: the token lacks `flows:write`.
- 404 `not_found`: no such organisation.
- 409 `flow_exists`: the organisation has a flow of that name (whoever made it, and whether or not it is still the
  flow it was). The answer carries its id as `error.flow_id`, so a retry of this request recognises the flow its
  first attempt made; nothing is written. A request is therefore safe to repeat, and treating 409 `flow_exists`
  as done is the way to be idempotent.
- 409 `no_deployment_voice_bot`: the deployment has no voice bot. Nothing is written.
- 409 `conflict`: another flow of the organisation already holds its catch-all (`every other number of this
  organisation already leads to flow "X"; remove it there first`). Nothing is written.
- 422 `invalid`: the flow does not validate against the organisation as it is, for instance because it has two
  voice bots of its own. Nothing is written.

Two requests at once leave one flow: the second is answered 409 `flow_exists`.

### `PUT /operator/organisations/{organisation}/default-flow`

Scope `flows:write`. **Change which bot the organisation's existing default flow hands calls to**, for an
organisation that has the flow already (where `POST` answers 409 `flow_exists`). The body is required:

```json
{ "voice_bot": "operator" }
```

`"operator"` names the operator's bot; `null` goes back to no name, the organisation's own bot. It publishes a
**new version derived from the live one** (the way attaching a number does) and changes **only the bot** of the
flow's Voice bot block, and of any Prepare bot block, which has to prepare the bot the conversation is with.
Every other node, edge, label, position and hand edit is left exactly as it was. The default flow is found by its
name, `Every call to the voice bot`.

```json
{ "flow_id": "7c1e9d20-3b5a-4c6d-8e7f-0a1b2c3d4e5f", "flow_name": "Every call to the voice bot", "live_version": 3, "voice_bot": "operator" }
```

- **201** and the answer: a new version carrying the change is live.
- **200**, the same answer and no new version: the live version already names that bot. Repeating a request is
  safe, and this is decided from the live version before the draft is looked at.
- 403 `missing_scope`: the token lacks `flows:write`.
- 404 `not_found`: no such organisation, or it has no default flow (apply it with `POST`).
- 409 `no_voice_block`: the flow has no Voice bot block, for instance because an administrator removed it.
  Nothing is written.
- 409 `draft_pending`: the flow has unpublished changes, which publishing would otherwise publish or replace.
- 409 `no_deployment_voice_bot`: `operator` was asked for and the deployment has no voice bot. Clearing the name
  (`null`) needs none.
- 422 `invalid`: a `voice_bot` that is not `operator` or `null`, a body without `voice_bot`, or a field the body
  does not have; or the new version does not validate. Nothing is written.

The change is audited as `flow.voice_bot_set` against the token that made it. Like any edit, it means the
operator's update of default flows reports the flow as edited and does not write the plain default over it.

### `POST /operator/organisations/{organisation}/default-outbound-flow`

Scope `flows:write`. **Give the organisation a default outbound flow:** an outbound flow named `Calls going out`
whose one step dials the number out over **every trunk of the organisation that carries calls out** (direction
`outbound` or `both`), tried in name order, as the trunks are when each call is placed. It is published and made
the organisation's default outbound flow in one transaction. This is the flow a voice bot's transfer to a number
and a bot's callback are placed through.

**It names no trunk**, so trunks can be added, replaced and deleted without touching it. With no outbound trunk
yet it is still made, and a call through it takes no route until one is added.

The body chooses which trunk is tried first and what the carrier is sent; `{}` takes every default:

| Field | Default | |
| --- | --- | --- |
| `trunks` | `"name_order"` | Which trunk is tried first. `name_order` tries every trunk that carries calls out in name order. `inbound_first` tries **the trunk the call came in on** first, then the rest in name order: a voice bot's transfer of a call that arrived over a second carrier leaves over that carrier. Only a trunk that carries calls out leads. A call with no inbound leg (an extension's call, one placed through the API, a bot's callback) keeps name order. |
| `number` | `{"form": "e164"}` | The form the number is sent in: `e164`, `national_dialling` (needs the organisation's dialling plan), `as_dialled`, or `{"form": "digits", "strip_prefix": "...", "prepend": "..."}`. |
| `caller_id` | `{"from": "trunk"}` | What the far end is told the call is from: `trunk` (the trunk's own identity, which a carrier always accepts), `{"from": "fixed", "number": "+..."}`, `caller`, `withheld`, or `{"from": "called_number"}`. |

`{"from": "called_number"}` presents the organisation's number that the caller dialled, **when that number is
assigned to the trunk the leg leaves through** (the trunk set on the number, under the organisation's numbers).
Every other leg falls back to what `trunk` does: a call with no inbound leg, a number the organisation does not own
or has assigned to no trunk, and the legs through the other trunks when the first cannot take the call, so a
carrier is never shown a number it did not assign. Set it bare: a `number` or `trunk` written beside it is
refused `422 invalid`. The two choices are independent, and together they send a bot's transfer out over the
trunk the call came in on, as the number the caller dialled:

```json
{ "trunks": "inbound_first", "caller_id": { "from": "called_number" } }
```

The same two settings are on the flow's Dial out block (`inbound_trunk_first: true` and caller ID `called_number`),
so the flow editor, the MCP tools and the flow schema carry them.

```json
{ "flow_id": "2f4a6c8e-1b3d-4e5f-8a7b-9c0d1e2f3a4b", "flow_name": "Calls going out" }
```

- **201** and the answer: the flow was created, published and set as the default outbound flow.
- 403 `missing_scope`: the token lacks `flows:write`.
- 404 `not_found`: no such organisation.
- 409 `flow_exists`: the organisation **already has a default outbound flow**, which it keeps, or has a flow named
  `Calls going out` that is not its default (its administrator unset it, and this does not undo that). The answer
  carries the flow's id as `error.flow_id`; nothing is written. Treat it as done.
- 422 `bad_request`: a field the route does not take, or a value of the wrong shape.
- 422 `invalid`: the flow does not validate against the organisation, for instance a fixed caller id that is not a
  number. Nothing is written.

Two requests at once leave one flow: the second is answered 409 `flow_exists`.

### `POST /operator/organisations/{organisation}/default-placed-flow`

Scope `flows:write`. **Give the organisation the flow its placed calls run**, so that a call you place for it is
recorded: an outbound flow, published, that on the answer plays an optional announcement, starts the recording,
then hands the call to a voice bot. A call placed with `destination.voice_bot` runs no flow and is not recorded; a
call placed with `destination.flow` naming this flow is. The recording follows the same rules as the default
flow's: the record step plays nothing itself, and if the engine cannot record, the call is still handed to the bot.

```json
{ "voice_bot": "operator", "announcement": "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "max_secs": 900, "name": "Calls we place" }
```

| Field | Default | |
| --- | --- | --- |
| `voice_bot` | required, unless `pool` | `operator` (the bot the deployment provides) or the id of one of the organisation's own bots. Not together with `pool`. |
| `pool`, `listen` | none | See [A pool of bots and a listener](#a-pool-of-bots-and-a-listener-on-the-flows-these-routes-make). |
| `announcement` | none | The id of one of the organisation's prompts (upload one with `prompts:write`), played before the recording starts. |
| `max_secs` | `600` | The longest the conversation may last, 1 to 14400. |
| `name` | `Calls we place` | The flow's name, at most 80 characters. **An organisation keeps one flow per name**, so a second one, for another bot, is made by giving another `name`. |

```json
{ "flow_id": "2f4a6c8e-1b3d-4e5f-8a7b-9c0d1e2f3a4b", "flow_name": "Calls we place" }
```

- **201** and the answer: the flow was created and published.
- 403 `missing_scope`: the token lacks `flows:write`.
- 404 `not_found`: no such organisation.
- 409 `flow_exists`: the organisation already has a flow of that name. The answer carries its id as
  `error.flow_id`, so an integrator that lost the id finds it again without `flows:read`. Nothing is written.
- 409 `no_deployment_voice_bot`: `operator` was asked for and the deployment has no voice bot.
- 422 `invalid`: the message begins with the field that is wrong: `voice_bot` (not `operator` and not a bot of the
  organisation), `announcement` (not a prompt of the organisation), `max_secs` (outside 1 to 14400) or `name`
  (empty, or over 80 characters). A body naming a field the route does not take is 422
  `bad_request`; one with neither `voice_bot` nor `pool` is 422 `invalid` naming `voice_bot`.

`PUT` on the same path **sets the flow of that name to the body** (the same fields, `voice_bot` required and the
other settings back at their defaults when left out), as a new published version: **201** `{ "flow_id", "flow_name",
"live_version" }`, or **200** with nothing written when the live version already is that. The version it replaces
stays as it was, and a call that entered it keeps it. The flow is made again from the body, so another edit made to
its live version in the console and published (a block, a cable) does not survive. 409 `draft_pending` when the
flow has changes nobody published, which this would otherwise replace; publish or discard them first (decided after
the 200 check, so a repeat of a request already applied is still answered). 404 when the organisation has no flow
of that name; the other refusals are the `POST`'s. It is audited as
`flow.placed_call_flow_set`.

To place a call onto it, send the flow's id as the destination, with your own label if you want one:

```json
{ "to": "+15550100", "destination": { "flow": "2f4a6c8e-1b3d-4e5f-8a7b-9c0d1e2f3a4b", "external_ref": "order-1234" } }
```

to [`POST /operator/organisations/{organisation}/calls`](#post-operatororganisationsorganisationcalls). The bot
is the flow's, so `instructions` and `max_secs` are not sent beside a `flow`; the `external_ref` reaches the bot in
its brief.

### A pool of bots and a listener on the flows these routes make

These routes write flows of a fixed shape and cannot edit their blocks, so two optional fields put the two blocks
the shape lacks into the flow they make. Both are the flow editor's own settings, with the editor's names, and
both are checked by the flow validator: there is no separate rule set for the API. Without either field the flow
is exactly what it was.

`pool` is **several bots that share the voice block's calls**, in place of the one bot it names:

```json
{ "pool": { "rule": "percentage", "members": [
  { "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "weight": 3, "max_concurrent": 5 },
  { "bot": "1b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "weight": 1 } ] } }
```

`rule` is `percentage` (each member gets its `weight`'s share of the day's calls) or `load` (the member with the
fewest calls active now). A pool has two to ten of the organisation's own bots, each once; a `weight` is 1 to
1000 (1 when absent); `max_concurrent`, when given, is 1 to 10000 and counts calls across every flow of the
organisation. The reserved `operator` bot cannot be in a pool. It goes in every Voice bot block of the flow, and in
every Prepare bot block. A block names one bot or a pool, so `pool` is not sent with `voice_bot` (422 `pool:`).

`listen` is **a Listen step at the start of the flow**, streaming a live copy of the call's audio to one of the
organisation's own bots acting as a listener:

```json
{ "listen": { "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "direction": "both", "channels": "stereo", "sample_rate": 16000 } }
```

`bot` is the listener (absent: the organisation's bot while it has exactly one), `direction` is `caller`, `callee`
or `both` (the default), `channels` is `stereo` (the default, one party on each channel, which needs `direction`
`both`) or `mono`, and `sample_rate` is a multiple of 1000 from 8000 to 48000 (16000 when absent). The entry block
leads to the step, and the step's `next` and `failed` ports both lead on to where the entry led, so the call
carries on whether or not the copy started. A listener and a transcript can be on one path: each is a copy of
its own. The listener may ask for one of the organisation's bots to be brought into the call, which sends that
bot the call's audio (see [Bringing a bot into a listened call](#bringing-a-bot-into-a-listened-call)); the step
is the consent for that as well.

**Setting `listen` is the organisation's consent to the call's audio leaving the machine** for its listener, exactly
as drawing the step in the console is: the step is the only switch there is, and the operator who sets it on the
organisation's behalf is deciding for the parties who are not asked. Send it only where the organisation has agreed.

| Route | `pool` | `listen` |
| --- | --- | --- |
| `POST .../default-flow` | the voice blocks of the flow made | first block after the entry |
| `PUT .../default-flow` | the voice blocks of the live flow (with `voice_bot: null`) | refused: an amendment adds no block |
| `POST .../default-flow/replace` | the voice blocks of the template's flow | first block after the entry |
| `POST .../default-outbound-flow` | refused: the flow has no voice bot block | first block after the entry |
| `POST` and `PUT .../default-placed-flow` | the voice block, instead of `voice_bot` | first block after the entry |

A flow made with either field is the operator's own and not the plain default, so the operator's update of default
flows leaves it alone and does not write the plain default over it. A refusal is 422 `invalid` with the message
beginning with the field, `pool:` or `listen:`, and nothing is written; the validator's own words follow, for
instance a bot the organisation does not have, a weight of 0, `stereo` with one direction, or a listener beside a
transcript.

### Effects of a write

Every change to a flow is one published version, written in the organisation's audit log as the operator with the
token's name, and a call that enters the flow afterwards enters that version; a call already in progress keeps the
version it entered on. An attach or detach writes `flow.published` (`<flow> version <n>`) and
`flow.number_attached`, `flow.number_detached`, `flow.number_range_attached` or `flow.number_range_detached`
(`<number or from-to> on <flow>`); applying the default flow writes `flow.created` and `flow.published`, and
applying the default outbound flow writes those and `organisation.outbound_flow_set`, and making the flow placed calls run writes `flow.created` and `flow.published`. A request
that changed nothing (a 200, a 404) and a refused one write nothing in the organisation's log; a refusal for a
missing scope is in the deployment's own log. What a number leads to is read by calls from the moment the request
is answered: nothing is restarted.

Detaching a number a call is leading to does not end that call. A number that an extension's outbound caller id
shows is no longer one of the organisation's once it is detached, and calls from that extension then show the
trunk's number instead.

## Web calls

A **web-call token** lets a browser call into one flow (or the flow that claims one number) of an organisation
over WebSocket, without registering and without any credential of its own. The organisation's backend asks for
the token, hands it to the page, and the page puts it on its INVITE. The token is single use and lives 10 to 120
seconds (30 unless asked). Only its SHA-256 is stored.

An organisation's own backend asks at **its own hostname** with an **organisation API token** holding `calls:web`
(`POST /api/v1/web-calls`, `GET /api/v1/web-calls/{id}`; no cookie, no `Origin`). A system that provisions
organisations asks on the operator address with an operator token holding `calls:web`
(`POST /operator/organisations/{organisation}/web-calls` and the read-back below), and the browser is sent to the
organisation's first hostname. Both answers are `no-store`, and both are described in the OpenAPI document.

### `POST /web-calls` and `POST /operator/organisations/{organisation}/web-calls`

At most one target, and three optional fields (with none, the call enters the organisation's default flow):

```json
{ "flow": "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "marker": "order-1234", "caller_name": "Website visitor", "ttl_secs": 30 }
```

- `flow`: one of the organisation's flows, entered at its **live** version. Or `number`: a number one of its
  published flows claims, entered as a call to that number is. **Name neither and the call enters the
  organisation's default flow** at its live version: the inbound flow siphon-pbx made from the deployment's default
  flow for it (the flow that carries default-flow provenance; a flow merely named like it is not one). It is
  resolved when the token is asked for and its id is kept in the token, so the answer's `flow` names it and a later
  change of the default does not alter a token already issued. Naming both is 422.
- `marker`: your own label for the call (1 to 64 of letters, digits and `. _ : -`). It is kept on the call's
  record and is told to a voice bot in its brief, at `web_call.marker` beside `web_call.id`.
- `caller_name`: the name the call is shown as, in place of what the browser sends.
- `ttl_secs`: 10 to 120.

**201** and the token, which is in no other answer:

```json
{
  "id": "7c1e5a90-4b2d-4f6a-8d3e-9a0b1c2d3e4f",
  "token": "swc_<64 hex>",
  "expires_at": "2026-11-28T09:00:30Z",
  "wss_url": "wss://office.example.com/sip",
  "sip_uri": "sip:web-call@phones.office.example.com",
  "token_header": "X-Siphon-Web-Call-Token",
  "flow": "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
  "number": null,
  "marker": "order-1234",
  "ice_servers": [{ "urls": ["turn:198.51.100.10:3478"], "username": "1795900000:wc-7c1e5a90-4b2d-4f6a-8d3e-9a0b1c2d3e4f", "credential": "..." }]
}
```

The browser opens a WebSocket to `wss_url`, calls `sip_uri` with the token in the header `token_header`, and
gives `ice_servers` to its peer connection (an empty list where the deployment runs no relay). The credentials are
tagged `wc-<id>`, so the relay's log says which web call an allocation is.

- 401 `unauthorized`: no valid token of this organisation. Another organisation's token is no token here.
- 403 `forbidden`: no credential at all on a changing request, or a request from a browser (an `Origin`).
  `insufficient_scope`: the token lacks `calls:web`. (Operator routes: `missing_scope`.)
- 404 `not_found`: the flow is not the organisation's, or no published flow of it claims the number.
- 409 `conflict`: the flow has no published version. With no target named, 409 `no_default_flow` (the
  organisation has none: never made, or deleted), `default_flow_unpublished` (it has no published version),
  `default_flow_not_inbound` (its live version is an outbound flow) and `ambiguous_default_flow` (more than one flow
  carries default-flow provenance, and none is picked: name a flow). 409 `no_sip_domain`: the organisation has no SIP domain, so
  there is nothing to call. 409 `no_hostname` (operator route): the organisation has no hostname.
- 422 `invalid`: both `flow` and `number`, a value outside its bounds, an unknown field.
- 429 `rate_limited` with `Retry-After`: the organisation has been issued as many tokens as it may in the last
  minute (20 unless set). Nothing was issued.
- 503 `database`: repeat it.

### The browser's side, with JsSIP

The page needs nothing but what the backend relayed from the `201`: it never registers, so it has no account and
no password. It connects, then calls `sip_uri` with the token in `token_header` and `ice_servers` for its peer
connection (JsSIP 3.x; the console's own browser phone is built the same way):

```js
import { UA, WebSocketInterface } from "jssip";

// `issued` is the 201 above, as your backend passed it to the page.
const ua = new UA({
  sockets: [new WebSocketInterface(issued.wss_url)],
  uri: "sip:web-caller@anonymous.invalid", // nothing the INVITE says about who is calling is read
  register: false,
});

ua.on("connected", () => {
  const session = ua.call(issued.sip_uri, {
    extraHeaders: [`${issued.token_header}: ${issued.token}`],
    mediaConstraints: { audio: true, video: false },
    pcConfig: { iceServers: issued.ice_servers }, // add iceTransportPolicy: "relay" to use the relay only
  });
  // A refusal says its status: 403 (spent, expired or another organisation's), 486, 480, 404, 503.
  session.on("failed", (data) => console.log("refused", data.message?.status_code ?? "no answer"));
});
ua.start();
```

Call as soon as the token is in hand: it lives 30 seconds unless asked for longer, and JsSIP sends the INVITE only
once the browser has gathered its candidates, which with a TURN server that does not answer can take 40 seconds, so
ask for a longer `ttl_secs` where the browser's network may block the relay. `session.request.call_id` is the
Call-ID, which `GET /web-calls/{id}` returns as `sip_call_id` once the call is admitted. A call that is dropped
(no such token, or no token at all) gets no answer and fails on JsSIP's own timer.

### What the browser's call is answered with

A browser that presents a token over WebSocket is entered into the flow as a caller who never registered: it has
the media of a browser, and none of what is reserved for a registered phone (it can place no call out and use no
feature code). Every call is answered or dropped, and a refusal **does not spend the token** unless it says so.

| What | Answer |
| --- | --- |
| No such token | dropped, no answer |
| Already used, past its lifetime, or addressed to another organisation's domain | `403` |
| The organisation is disabled, or its address rules (or the deployment's country and network rules) refuse the browser | `403` |
| The organisation has as many web calls up as it may (5 unless set) | `486`; try again when one ends |
| The flow has no published version | `480` |
| The flow no longer exists | `404` |
| The database failed | `503` |

The header is read **only** on a call that arrived over WebSocket. Over WebSocket a call to a number a flow
claims is answered only for a browser that registered or presents a valid token: a bare WebSocket stranger is
dropped. Carriers over UDP, TCP and TLS are unchanged.

### `GET /web-calls/{id}` and `GET /operator/organisations/{organisation}/web-calls/{call_id}`

What became of one of the organisation's tokens:

```json
{ "id": "7c1e5a90-...", "state": "ended", "expires_at": "2026-11-28T09:00:30Z", "sip_call_id": "q1w2e3@browser", "marker": "order-1234", "call_id": "0b6c3f5e-..." }
```

`state` is `issued` (not yet presented, still valid), `expired` (never presented, past its lifetime),
`in_progress` or `ended`. `sip_call_id` is the browser's own Call-ID once it presented the token; `call_id` is the
id of the call's record once it is written, which the call history and its recording are read by. 404 `not_found`
for another organisation's token and for one that was deleted after a week.

### Web calls from your own website: the WebSocket origins

The page that makes a web call is on **your** website, so its `Origin` (`https://shop.example.com`) is not the
PBX's. By default nothing checks it, and any website could ask a visitor's browser to open WebSocket SIP to your
organisation's `/sip`. An organisation can name the origins that may, and then the TLS proxy refuses an upgrade
from any other with `403` before it reaches the SIP stack:

| Header on the upgrade | List empty (the default) | List set |
| --- | --- | --- |
| No `Origin` (a program, not a browser) | let through | let through |
| One of the list | let through | let through |
| `https://<one of the organisation's own hostnames>`, with or without a port | let through | let through |
| Any other, `null` included | let through | `403` |

The list is exact origins: `https://host` or `https://host:port`, lower case, no path, no query, no trailing slash
and **no wildcard** (`https://*.example.com` is refused, list each site). An explicit default port is dropped
(`https://example.com:443` is `https://example.com`). `http://` is accepted for `localhost` and loopback addresses
only, so an integration can be built against a local page. At most 32 entries, none twice.

`GET` and `PUT /api/v1/organisation/websocket-origins` (an administrator, or a member whose group grants
*settings*) and `GET` and `PUT /api/v1/operator/organisations/{organisation}/websocket-origins` (`organisations:read`
and `organisations:write`) read and replace the whole list: `{ "origins": ["https://shop.example.com"] }`. A
refused entry or a list over the cap is `422` and changes nothing. Every replace is in the organisation's audit log
(`websocket-origins.replaced`). A change takes effect on the next upgrade, nothing is cached; a WebSocket that is
already open stays open. The refusals are counted in `siphon_pbx_websocket_origin_refused_total`.

**This is defence in depth, not access control.** `Origin` is set by the browser and cannot be changed by the page,
so the list stops other websites from driving a visitor's browser into your SIP. A program that is not a browser
sends any `Origin` it likes, or none, so the list says nothing about who may call: that is what the single-use
web-call token, or a registered phone's credentials, are for.

### `GET` and `PUT /operator/organisations/{organisation}/web-call-limits`

`GET` needs `organisations:read` and `PUT` `organisations:write`. The body is `{ "concurrent": 5, "per_minute": 20 }`:
how many web calls the organisation may have up at once (1 to 1000) and how many tokens it may be issued in a
minute (1 to 6000). An organisation with no limits of its own has the values above. The concurrent limit is
counted across every node of the deployment. A web call that ends, and one whose node stopped, free their slot.

## Live calls

`GET /api/v1/calls/live` at the organisation's own hostname lists its calls that are up right now, for a program with
an organisation API token that carries `calls:live`. It is the list the console's live calls page shows an
administrator: per call the caller, the dialled number, the direction, the flow and the `block` the call is in, the
extensions `ringing`, who it is `connected_to` and when it started and was answered. `id` is the call's SIP Call-ID,
the `sip_call_id` of its [call detail record](call-detail-records.md).

- Calls on every node are in it, oldest first. `unreachable_nodes` names a node that did not answer, whose calls may
  be missing.
- The scope names callers, so no other scope implies it. It reads and nothing else: ending a call takes a console
  session, and switching translation takes `calls:translate`.
- An operator token has no such scope: no operator token reads an organisation's list of calls. What happened to one
  call is [`GET /calls/history`](#call-history).
- It is a snapshot to poll, not a feed: a call that rings for less than your interval may never be in one.

## Call events

`GET /api/v1/calls/events` at the organisation's own hostname is a stream of what happens to its calls and queues, as
it happens, for a program with an organisation API token that carries `calls:events`. It answers
`text/event-stream` and stays open. Use it to pop up the caller when an agent's phone rings; use
[`GET /calls/live`](#live-calls) for what is up now.

```
id: MTIz
event: call.ringing
data: {"id":"MTIz","type":"call.ringing","at":"2026-12-25T10:00:03.120Z","call_id":"c0ffee","sip_call_id":"a84b4c76e66710@192.0.2.10","external_ref":null,"extension":"201"}
```

- **Event types.** `call.started`, `call.ringing` (`extension`), `call.answered` (`extension`, absent when the answer
  was not one of the organisation's phones: a carrier answering a call that went out, or a voice bot taking a queued
  caller), `call.ended`, `queue.entered`, `queue.offered` (`agent`), `queue.answered` (`agent`) and `queue.left`
  (`reason`). Every queue event carries `queue` (`id` and `name`). `agent` is `{"extension": "201"}` or
  `{"voice_bot": "Reception"}`. `reason` is `abandoned` (the caller hung up while waiting), `timeout` (the queue's
  longest wait ran out), `failover` (no agent to offer the caller to, or all of them tried) or `breakout` (the caller
  left for another destination).
- **Every event** also has `id` (the cursor, the same as the SSE `id:`), `type` (the SSE `event:`), `at`, `call_id`
  (the id the call's [detail record](call-detail-records.md) is written under, `null` for a moment that has none yet),
  `sip_call_id` and `external_ref` (the reference a program gave when it placed the call, else `null`). One call's
  events share `call_id`, which is the CDR's.
- **Order and delivery.** Events are in the same order whichever node you are connected to, and a client that falls
  behind is brought up to date from the log, so none is skipped. A reconnect with the last `id` you handled
  repeats nothing and misses nothing, for as long as the event is kept.
- **Resuming.** Send the last `id` as `Last-Event-ID` (a browser's `EventSource` does this by itself) or as
  `?after=`; the header wins when both are sent. Without either, the stream starts at the newest event there is now.
  An id that is not one the stream gave out is `400 invalid_cursor`.
- **Retention.** Events are kept 24 hours. An id older than that answers `410 cursor_expired`: events were lost, so
  read `GET /calls/live` for what is up and follow the stream from now.
- **A comment line (`: keep-alive`) is sent every 15 seconds**, so a proxy does not close an idle stream.
- **Streams per organisation.** An organisation may have 10 streams open on a node; the 11th is `429 too_many_streams`
  with `Retry-After`.
- **`503 database`** when the node cannot read the event log within five seconds of the request; try again.
- **Token only.** The route takes no console session, and a request from a browser (an `Origin` header) is refused,
  as for the other token routes. The scope names callers, so no other scope implies it, and an operator token has
  no such scope.

## Call history

`GET /api/v1/calls/history?sip_call_id=...` at the organisation's own hostname says what happened to one call so far:
who was rung, which queue held the caller, which voice bot took them, and how each of those ended. It is for a program
with an organisation API token that carries `calls:history`, and it answers the same shape while the call is up and
after it. Name the call by its SIP Call-ID (`sip_call_id`, which a voice bot's brief and a Prepare request carry as
`call_id`) or by its own id (`call_id`, the one its [detail record](call-detail-records.md) is written under and the
call events carry); exactly one, else `422`.

A voice bot set to tell the call's context in `full` is handed the same steps, as `context.before` in its brief and
in the Prepare request, oldest first and with `secs` in place of the two timestamps; the field is left out when
nothing came before the bot.

```json
{
  "call_id": "3f1c2a9e-8d4b-4c57-9a61-0b7e5d2c4f10",
  "sip_call_id": "call-1@example.com",
  "state": "in_progress",
  "started_at": "2026-12-01T10:00:00Z",
  "ended_at": null,
  "steps": [
    { "kind": "extension", "extension": "201", "name": "Front desk", "outcome": "no_answer",
      "started_at": "2026-12-01T10:00:01Z", "ended_at": "2026-12-01T10:00:21Z" },
    { "kind": "queue", "name": "Sales", "outcome": "failover",
      "started_at": "2026-12-01T10:00:21Z", "ended_at": "2026-12-01T10:01:56Z" },
    { "kind": "voice_bot", "name": "Reception", "outcome": null,
      "started_at": "2026-12-01T10:01:56Z", "ended_at": null }
  ]
}
```

- **`state`** is `in_progress` while the call is up and `ended` after it. `ended_at` is `null` while it is up.
  `call_id` is `null` only for a call that is up and was never given one.
- **`steps`** are in the order the call went through them. A step is a block that does something to the caller: it
  rings a phone (`extension`), a ring group (`ring_group`), holds them in a queue (`queue`), gives them to a voice bot
  (`voice_bot`) or places them out to a number (`number`). Blocks that only route (a schedule, a menu, a variable) are
  not steps. A client ignores a `kind` it does not know.
- **`extension`** is the phone the step rang; for a ring group or a queue it is the one that answered, and it is left
  out when there is none. **`name`** is the extension's or the queue's own name, else the block's label in the flow
  editor, else `null`.
- **`outcome`** is the port the block was left by (`no_answer`, `busy`, `unavailable`, `failover`, `breakout`, and the
  block's own ports), `answered` when a phone or an agent took the call, and `abandoned` or `ended` when the caller was
  gone first. It is `null` for the step the call is in now, and only for that one. An extension that could not be
  rung (do not disturb, not registered) is a step with `unavailable`, begun and ended at the same moment.
- **While the call is up** the steps are read from the call itself, on whichever node carries it; after it, from the
  call's record. A call that was up before this release was installed, and whose record was written by an earlier
  one, has its kinds and outcomes but no `extension` or `name`.
- A Call-ID that a caller reused names the newest call. A call of another organisation is `404 not_found`, exactly as
  one that does not exist is, so the answer does not say that a Call-ID is somebody else's. `502 node_unreachable`
  when the call may be on a node that did not answer.
- **Token only.** The route takes no console session, and a request from a browser (an `Origin` header) is refused. The
  scope names callers and colleagues, so no other scope implies it, and it changes no call.

For an operator, `GET /operator/organisations/{organisation}/calls/history` takes the same query and answers the same
shape for the organisation it names, with an operator session or an operator token that carries `calls:history`. A
call of another organisation is `404` there too.

## Placed calls

An operator token holding `calls:originate` asks the PBX to call a number for an organisation and hand the call
to one of the organisation's voice bots or extensions, or runs one of its outbound flows on the answer. It is the operator's counterpart of an organisation's own
`POST /api/v1/calls` (an organisation API token with `calls:originate`, at its own hostname), with the same body,
the same checks, the same originator and the same limits: the organisation's own outbound flow decides the trunk,
the number form and the number shown, so there is no `from` (a body naming one is 422).

### `POST /operator/organisations/{organisation}/calls`

```json
{ "to": "+15550100", "destination": { "voice_bot": "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "instructions": "Confirm the delivery window." } }
```

- `to`: an optional `+` and up to 32 digits.
- `destination`: exactly one of `voice_bot` (one of the organisation's bots, or the one the operator provides to
  every organisation) and `extension` (a number of the organisation; its phones ring first and `to` is called once
  one answers). `instructions` (at most 4000 characters) is only beside `voice_bot`.
- `destination.flow` (instead of `voice_bot` and `extension`): the id of one of the organisation's **published
  flows that starts with the outbound block**, run once the number answers, for example an announcement, then a
  recording, then a voice bot. The call is pinned to the flow's live version when it is placed and its record names
  that flow and version; a flow published afterwards changes nothing for it. The organisation's own outbound flow still
  routes the call (trunk, number form, number shown); the named flow runs on the answer. The bot, its instructions
  and its maximum conversation are the flow's voice block's own, so `instructions` and `max_secs` beside a `flow` are
  422. A flow of another organisation or one that does not exist is 404, one with no published version 409
  `not_published`, an inbound flow 422. The recording the flow makes is stored with the call like any other.
- `destination.max_secs` (optional, only beside `voice_bot`): the longest the bot may hold the call, in seconds
  from the answer, 1 to 14400 (four hours), 600 when absent. When it is reached the PBX ends the conversation even
  while the bot is talking, and the call's record says `the conversation reached its N s limit`. Outside the range
  is 422. A voice block's `max_secs` in a flow has the same range and the same default.
- `destination.external_ref` (optional, either kind of destination): your own label for the call, 1 to 128
  printable ASCII characters with no space at either end (else 422 naming the rule). It is for finding again what
  you set up before placing the call, and it is **not** part of `instructions`, so it never reaches the model
  unless the bot puts it there. It comes back in the [bot's session brief](#what-the-bot-session-sees-for-a-placed-call),
  in the call's record (the `GET` below, and the call history) and in the call detail record
  ([`external_ref`](call-detail-records.md#the-record)). A call without one has no such key anywhere. For a `flow`
  destination it stays with the call from the answer to its end: the brief of every Voice bot block and every
  Prepare bot block the flow reaches carries it, as `external_ref` at the top level, and so does every request a
  Remote announcement block makes to its endpoint, as `external_ref` beside `call_id` and outside `context`.

**202** `{ "id": "<uuid>", "state": "in_progress" }` as soon as the call is accepted; the call is placed afterwards.
The call counts against the **organisation's** limits on calls placed through the API (5 up at once and 20 a minute
unless the deployment says otherwise), the same count its own tokens spend.

- 403 `missing_scope`: the token lacks `calls:originate`.
- 404 `not_found`: no such organisation, or a bot, extension or flow that is not the organisation's.
- 409 `not_published`: the `flow` has no published version.
- 422 `invalid`: a malformed body, a `to` that is not a number, a `from`, more than one or no destination, or a `flow` that is inbound.
- 429 `at_capacity` or `rate_limited` with `Retry-After`: the organisation is at its limit. Nothing was placed.
- 503 `not_connected`: this PBX is not connected to its SIP core, so it cannot place a call now.

The call is in the organisation's audit log as `call.originated`, by the operator the token acts as with the token
beside it, and the call's record names the token as who asked.

### `GET /operator/organisations/{organisation}/calls/{call_id}`

What became of the call: `{ "id": "<uuid>", "state": "in_progress" }` until it is over, then the call's record as
the organisation's call history shows it, with `state` `ended`. Only a call an operator placed for **this**
organisation is found: a call of another organisation, and one placed any other way (an organisation's own token, a
phone, a carrier), is 404 `not_found`. The scope is `calls:originate`. Both `GET`s (this one and the organisation's
`GET /api/v1/calls/{id}`) answer only `id` and `state` while the call is in progress; `external_ref` is in the record
once the call is over.

### What the bot session sees for a placed call

For `destination.voice_bot` the PBX places the call to `to` itself, through the organisation's outbound flow, and
hands it to the bot **once the far end answers**: there is no Prepare event and no set-up window while the far end
rings, because Prepare belongs to the Prepare bot block of a flow that an inbound call enters. Whatever you need
ready, set up before you place the call, and find it again by `external_ref`.

The bot's session brief is the one every call gets, at the session URL the bot is connected to, with these values:

- `call_id`: the SIP Call-ID of the call the PBX placed, the one its logs and captures name. It is **not** the id
  the `202` answered with.
- `external_ref`: your label, at the top level of the brief and whatever the bot's `context` setting; left out of
  the brief when the call had none.
- `instructions`: your `instructions`, or empty.
- `context`, for a bot whose `context` setting asks for it: `direction` is `outbound`; `called.number` is the number
  dialled as the outbound flow sent it to the carrier; `caller.number` is the number the outbound flow presents
  (empty name; `withheld` as the flow decides). No `trunk` and no `web_call`.

The id the `202` answered with is the id of the call's record: the `id` of `GET .../calls/{call_id}`, and the
**`call_id`** of the call detail record, so it is what matches your record to the CDR. The CDR's `sip_call_id` is the
SIP Call-ID above.
