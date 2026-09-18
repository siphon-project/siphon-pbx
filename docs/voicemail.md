# Voicemail

Create a mailbox on the Voicemail page and select it in a flow's voicemail block. An optional prompt
plays before the beep; without a prompt the caller hears only the beep. The message finishes when the
caller presses `#`, hangs up, or reaches the mailbox's maximum length (180 seconds by default).

Click a mailbox name to see its newest 200 messages, including caller details and duration. Messages
can be played, downloaded as WAV, and deleted. The inbox refreshes every ten seconds. Deleting an
unused mailbox also deletes its messages. Email delivery, transcription and message-waiting lamps
are not implemented yet.

## Storage and deployment

Migration 0020 adds message metadata and audio in Postgres, so database backups include voicemail.
The telephony compose stack supplies a private `recordings` volume shared with the media engine.
`init-recordings` sets directory ownership; the engine writes a random filename there. PBX imports
only the finalised, non-empty WAV, then removes the temporary file after the database write succeeds.
Failed imports are logged and the engine file is retained for recovery. No background recovery or
automatic message retention policy is configured; administrators delete messages through the inbox.

For deployments outside compose, mount the same directory at the same path in PBX and the media
engine, and set `SIPHON_PBX_RECORDINGS_DIR` (default `/recordings`). It must be writable by the engine
and readable and writable by PBX. The API never accepts or exposes filesystem paths.

## Public API

These routes require the mailbox organisation's session, like mailbox configuration:

| Method | Path | Result |
|---|---|---|
| GET | `/api/v1/mailboxes/{id}/messages` | Newest 200 messages, newest first |
| GET | `/api/v1/mailboxes/{id}/messages/{message}/audio` | PCM WAV with `Cache-Control: private, no-store` |
| DELETE | `/api/v1/mailboxes/{id}/messages/{message}` | Delete a message, 204 |

Each message has `id`, `caller_number`, `caller_name`, `received_at` (UTC), and `duration_ms`.
Deletion requires the same `X-Requested-With` header as other mutations. A mailbox or message owned
by another organisation returns 404.

`deploy/e2e/telephony.sh` sends non-silent RTP with SIPp, checks saved messages after the recording
limit, `#` key and caller hangup, decodes the downloaded WAV independently, and verifies deletion.
