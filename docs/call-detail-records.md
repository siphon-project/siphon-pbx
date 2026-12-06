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
