# Integrator API

How a system you run provisions an organisation on a siphon-pbx deployment with no browser session: with an
**operator token**, over HTTPS, in JSON. This is the contract. A route is in this document or it is not part of
it; a field not named here is refused.

Everything below sits under `/api/v1` on the **operator address** of the deployment (the one the operator
console is served on, such as `https://pbx.example.com`), never on an organisation's own hostname: a token is
nobody there.

Each section says which scope a route needs. The scopes are listed in [Scopes](#scopes). What has no route yet is
in [Not yet available](#not-yet-available).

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
| 404 | `not_found` | The organisation or the trunk does not exist (an id that is not an id too). |
| 409 | `conflict` | The request clashes with what exists, such as a source network another organisation holds, or no master key on the deployment to seal a password under. |
| 422 | `invalid` | The body was read and a value is refused: a setting out of range, a combination that does not fit, a name that does not match the address. |
| 422 | `bad_request` | The body is JSON but not the shape the route takes: an unknown field, a missing required field, a value of the wrong type. |
| 400 | `bad_request` | The body is not JSON. |
| 415 | `bad_request` | A body was sent without `Content-Type: application/json`. |
| 503 | `database` | The database could not complete the request; repeat it. |

A response to every trunk route carries `Cache-Control: no-store`.

## Scopes

| Scope | Opens |
| --- | --- |
| `trunks:read` | `GET` of an organisation's trunks. |
| `trunks:write` | Creating, changing and deleting an organisation's trunks, **except** what moves or sets a password. |
| `trunks:secrets` | Setting, replacing or clearing a trunk's password, and moving a trunk that holds one. It opens no route of its own: it is used **beside** `trunks:write`. |

The scopes for organisations and the voice bot (`organisations:read`, `organisations:write`, `voice-bot:write`)
are described in [architecture.md](architecture.md).

A token reaches an organisation's secrets never, unless it carries a secret scope. `trunks:secrets` is the only
one today. Issue it only to a system you trust with the carrier credentials of every organisation: a token that
holds it can send any organisation's trunk password to a host it names.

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
  "outbound_via_owner": false,
  "carries_extensions": false
}
```

**The password is never in an answer.** `has_password` says whether one is stored. `contact_user`, `owner_node`
and `handoff_node` are the server's: they are read, never written.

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
| `outbound_via_owner` | boolean | Optional, false. Only for a trunk that registers. |
| `carries_extensions` | boolean | Optional, false. Not for an `inbound` trunk. |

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

### Effects of a write

A write has the same effects as the same change made in the organisation's console: siphon-sip is asked to
re-read the trunks and carriers siphon-pbx serves it, the trunk's DNS name is resolved again, and the node that
registers the trunk decides again at once. A trunk that registers is therefore registering within seconds,
without a restart of anything.

## Not yet available

These have no route. A request for one is a 404, and no scope names them, so no token can be issued for them.

- **Extensions and their SIP credentials** (reading, creating, renaming, deleting, issuing and revoking a
  credential). Scopes to come: `extensions:read`, `extensions:write`, `extensions:credentials`.
- **Numbers and the organisation's default flow** (attaching a number or a range to a flow, applying the default
  voice-bot flow). Scopes to come: `numbers:read`, `numbers:write`, `flows:write`.
