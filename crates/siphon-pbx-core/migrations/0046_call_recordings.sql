-- The audio of a recorded call, in the parts the media engine wrote it as.
--
-- **Why a call has parts rather than one file, which is the whole of the engineering here.** A recording
-- is attached to the media engine's session for a call, not to the call. When a flow answers a caller to
-- play it something, the engine holds one session for that one party; when the flow then rings a phone and
-- the phone answers, siphon-sip bridges the two parties by building a *fresh* engine session for the pair
-- and deleting the one the caller had. The engine closes every recording on a session it deletes, so the
-- recording stops there, and the only way to carry on recording is to ask for a new one against the new
-- session. There is no verb that moves a recording between sessions and no append: a second ask is a
-- second file with a second id. So one recorded call is a sequence of parts, and `position` is their order.
-- Hiding that by stitching the parts into one blob was considered and rejected: the parts can legitimately
-- differ in sample rate (each is negotiated separately), so stitching means resampling, and a resampler in
-- the storage path is a place for audio to be quietly ruined. An operator is shown the parts.
--
-- **`position` is also what makes the gap visible.** A call whose conversation could not be recorded still
-- has the part that covers everything before it, so the row set says what was captured and what was not,
-- rather than a single row that silently covers less than it appears to.
--
-- **Why the audio is in Postgres.** It follows `voicemail_messages` and `call_transcripts`: one place to
-- back up, one place to apply the organisation's visibility rules to, and deletion that cannot leave a
-- file behind. The engine's own WAV is an intermediate on a private volume and is removed once imported.
-- The cost is real and is bounded by retention rather than by hope: eight-kilohertz mono is about
-- 960 KB a minute, so a day of a hundred recorded three-minute calls is roughly 280 MB, and the default
-- window of thirty days is about 8 GB. That is why the retention sweep is not optional, and why the
-- deployment's window has a ceiling rather than being free text.
--
-- **`tenant_id` is denormalised from the call** for the same two reasons `call_transcripts` gives: a read
-- can be scoped to the organisation without a join, and a write cannot attach audio to another
-- organisation's call even if its id were guessed. Both references cascade, so deleting a call or an
-- organisation takes its audio with it and no sweep has to find it.
--
-- **`recording_key` is the engine's file name**, minted here and never taken from a SIP header. It is
-- unique across the table so that importing the same engine file twice cannot store it twice — the same
-- idempotency `voicemail_messages.recording_key` has, and for the same reason: the event that says a
-- recording finished can arrive beside the caller's own hang-up.
--
-- **Expanding.** It adds one table and nothing else. A release that knows nothing of it records no calls
-- and reads none, which is the state every call before this release is in, and no statement it issues
-- names this table. `compatible_from` therefore stays at 42.

CREATE TABLE call_recordings (
    call_id uuid NOT NULL REFERENCES calls (id) ON DELETE CASCADE,
    -- Which part of the call this is, counting from one, in the order the engine wrote them.
    position integer NOT NULL CHECK (position > 0),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    recording_key text NOT NULL UNIQUE,
    started_at timestamptz NOT NULL,
    -- Measured from the samples that are actually there, never from what anything claimed: a header with
    -- no audio behind it is what a refused media gate produces, and it must not be storable as a duration.
    duration_ms bigint NOT NULL CHECK (duration_ms > 0),
    audio bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (call_id, position)
);

-- The retention sweep reads this, and so does a list of what an organisation has recorded.
CREATE INDEX call_recordings_by_tenant ON call_recordings (tenant_id, created_at DESC);

COMMENT ON TABLE call_recordings IS
    'The audio of a recorded call, one row per part. A call gains a part whenever the media engine''s '
    'session for it is replaced, which is what bridging a second party to an answered caller does.';
COMMENT ON COLUMN call_recordings.position IS
    'Which part of the call this is, counting from one, in the order the engine wrote them.';
