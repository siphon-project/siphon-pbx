# Call detail records

Every call, answered or not, gets one frozen call detail record a few seconds after it ends. siphon-pbx can send
each record to a receiver of yours as a signed webhook: for billing, mediation or a CRM.

## Who receives what

- The **operator** names one receiver that gets the records of **every** organisation.
- An **organisation** may name a receiver of its own, if the operator allows it, and gets **its own** records
  there as well. Both receivers get a record when both exist.

Set them through the API (`PUT /api/v1/operator/cdr-delivery` for the operator,
`PUT /api/v1/cdr-delivery` for an organisation). The receiver's Bearer token is yours to choose. siphon-pbx makes
the **signing secret** and shows it **once**, in the answer to the write that created it (and to
`POST .../signing-secret`, which makes a new one and stops the old one verifying). Neither is ever shown again.
A receiver set later does not get records that were already frozen; the operator can queue a range again with
`POST /api/v1/operator/cdr-deliveries/resend-from`.

The operator can also set its receiver from files, for configuration management:
`siphon-pbx cdr-delivery apply <dir> --as <operator email>`, with `cdr-delivery.yaml` naming the `url`, a
`token_file` and a `signing_secret_file` (at least 32 characters, for instance `openssl rand -hex 32`).

## The request

One `POST` per record and receiver, with `Content-Type: application/json` and the record as the body.

| Header | Value |
| --- | --- |
| `Authorization` | `Bearer <your token>` |
| `X-Siphon-Event` | `cdr` |
| `X-Siphon-Timestamp` | Unix seconds when it was sent |
| `X-Siphon-Signature` | lowercase hex of `HMAC-SHA256(key = signing secret, message = timestamp + "." + body)` |

The key is the secret exactly as shown (its 64 characters as text) and the message is the timestamp, a dot and the
body **exactly as received**, before any parsing. Check the signature, then that the timestamp is recent
(five minutes is a good window), then act. Compare the signature in constant time. With OpenSSL:

```sh
printf '%s' "$timestamp.$body" | openssl dgst -sha256 -hmac "$signing_secret"
```

The address must be `https://`. Plain `http://` is accepted only to a loopback address, or to an address inside a
private network the operator named for the deployment; the address is checked again before every send.

## Answering, and retries

Answer `2xx` once you have the record. Anything else (including a redirect), a timeout or no answer is a failure
and the record is sent again after 1, 2, 4, 8, 16 and 32 minutes and then an hour: up to **8 attempts**, about two
hours. A record that still fails is kept as `dead`, which `GET /api/v1/cdr-deliveries?state=dead` shows with the
reason, and can be sent again with `POST /api/v1/cdr-deliveries/{id}/resend`.

Delivery is **at least once**. A record can arrive twice (a resend, or a crash between your answer and ours), always
with the same `cdr_id`: **dedupe on `cdr_id`**. Records are not guaranteed to arrive in the order the calls ended.

## The record

The body is the frozen record, exactly as stored. `version` moves only when a field is renamed, retyped or
changes meaning; a field may be added within a version, so ignore what you do not know. Times are RFC 3339 in UTC,
durations are milliseconds.

```json
{
  "version": 1,
  "cdr_id": "6f0c1d2e-3a4b-4c5d-8e9f-0a1b2c3d4e5f",
  "call_id": "0d9e8f7a-6b5c-4d3e-9f2a-1b0c9d8e7f6a",
  "linked_call_id": null,
  "sip_call_id": "call-1@example.com",
  "organisation": {
    "id": "3c2b1a09-8f7e-4d6c-b5a4-39281706f5e4",
    "external_ref": "CRM-1001",
    "name": "Example Office"
  },
  "direction": "inbound",
  "dialled_number": "+15550100",
  "caller": { "number": "+15550142", "name": "Test Caller", "withheld": false, "extension": null },
  "callee": { "number": "+15550100", "extension": "101" },
  "trunk": null,
  "started_at": "2026-12-01T10:00:00Z",
  "answered_at": "2026-12-01T10:00:02Z",
  "ended_at": "2026-12-01T10:00:32Z",
  "duration_ms": 32000,
  "billable_ms": 30000,
  "disposition": "answered",
  "hangup": { "by": "bridged_party", "sip_code": null, "reason": null },
  "handled_by": { "kind": "extension", "id": "101", "name": "Alex Morgan" },
  "flow": { "id": "b1a2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d", "version": 3, "last_step": "ring" },
  "legs": [],
  "recordings": [],
  "node": "pbx-node-a"
}
```

`disposition` is one of `answered`, `no_answer`, `busy`, `failed` and `cancelled`. `organisation.external_ref` is the
reference the operator gave the organisation, for the system that bills it.

The shape is published as a JSON Schema, [`cdr-v1.schema.json`](schemas/cdr-v1.schema.json), which a test checks
against the records the PBX makes.

## Pulling CDRs

The same records can be read back by cursor, for a nightly reconciliation or for a system that cannot take a
webhook. A record is returned exactly as it was frozen.

| Who | Route | Credential |
| --- | --- | --- |
| An organisation | `GET /api/v1/cdrs` at its own hostname | an organisation API token with the `cdrs:read` scope; or a session of an administrator, or of a member whose permission groups grant the calls section |
| The operator | `GET /api/v1/operator/cdrs` at the operator address | an operator token with the `cdrs:read` scope; or an operator's console session |

The operator's route reads every organisation's records, or one organisation's with `organisation=<id>` or
`external_ref=<reference>`. Both routes take `cursor` and `limit` (1 to 1000, 100 when left out). Issue the token at
the console's API tokens page.

```sh
curl -s -H "Authorization: Bearer $TOKEN" \
  "https://office.example.com/api/v1/cdrs?limit=500"
```

```json
{ "cdrs": [ { "version": 1, "cdr_id": "6f0c1d2e-...", "...": "..." } ], "next_cursor": "Mjg0MTAuMw", "more": false }
```

- **Keep calling with `next_cursor`.** Pass it back unchanged as `cursor`. It is opaque: never build, compare or
  derive anything from its contents. A cursor that is not one a page gave out is `400 invalid_cursor`.
- **`more`** is true when the page stopped at its limit with records behind it: call again straight away. False
  means you caught up for now, which is not the end for good.
- **A page may be empty, and that is not the end.** A record is readable the moment the freeze that wrote it has
  committed, and a call's record is made a few seconds after the call ends, so a poll that finds nothing new is
  simply early. Nothing is skipped: records are stored one at a time, in the order they commit, so a record that
  is not there yet is always after the cursor you hold, never behind it.
- **An empty page gives back the cursor you sent** as `next_cursor`, so a poller can always resume from the last
  value it stored. `next_cursor` is null only when you sent none and there is no record yet.
- Records come oldest first, in the order they were stored. Responses carry `Cache-Control: no-store`.

### Reconciling a webhook with a pull

Run both. The webhook gives you each record within seconds; the pull is the safety net for what a receiver outage
or a lost delivery left out. Once a night, pull from the cursor you stored after the last night's run to the end,
and **dedupe on `cdr_id`**: a record you already have is the same record, byte for byte, because it is frozen. A
`cdr_id` the pull returns and the webhook never delivered is a delivery you missed; the operator can queue it
again with `POST /api/v1/operator/cdr-deliveries/resend-from`. Store the last `next_cursor` only after the page it
came with is safely written.
