-- A call's transcript, and the summary of it where the flow's step asked for one.
--
-- One row per call, written after the call is over: the recognising happens outside this process, on the
-- copy of the audio the media engine streamed out while the two parties talked, so the transcript arrives
-- once there is a whole call to transcribe. That is why this is a table of its own and not columns on
-- `calls` — the call record is written the moment the call ends and must not wait for anything.
--
-- The segments are stored as the JSON the transcript type writes, the same way `calls.outcome` and
-- `calls.trace` are, so a stored transcript keeps its shape when that type moves on.
--
-- **Nothing writes a row here unless a flow had a Transcribe step in it.** A call whose flow did not
-- reach that step has no row, and an organisation that has never drawn one has no rows at all. There is
-- no setting that turns this on for calls generally, which is the whole reason the step exists.
--
-- Expanding: it adds one table. A release that knows nothing of it writes none and reads none, and a
-- call's own record is untouched either way.

CREATE TABLE call_transcripts (
    -- The call itself is the key: one transcript per call, and deleting the call takes it with it.
    call_id uuid PRIMARY KEY REFERENCES calls (id) ON DELETE CASCADE,
    -- Denormalised from the call so a read can be scoped to the organisation without a join, and so a
    -- write cannot attach a transcript to another organisation's call even if its id were guessed.
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    -- The stretches of speech, each with the party who said it and when. An array, and checked to be one
    -- here as well as in Rust: a row written by anything else must still read back.
    segments jsonb NOT NULL CHECK (jsonb_typeof(segments) = 'array'),
    -- The language the recogniser reported, where it reported one. A BCP 47 tag.
    language text CHECK (length(language) <= 32 AND language ~ '^[A-Za-z0-9-]+$'),
    -- The summary, where the step asked for one and the language model produced it. Null is the normal
    -- state: a summary is a second provider and a second thing to have agreed to.
    summary text CHECK (length(summary) <= 4000),
    -- Whether anything was dropped for being over a ceiling. Stored rather than derived, because a
    -- transcript that is a prefix of a call must never read as the whole of it.
    truncated boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL DEFAULT now()
);

-- Listing an organisation's transcribed calls, newest first, without reading the segments.
CREATE INDEX call_transcripts_by_tenant ON call_transcripts (tenant_id, created_at DESC);
