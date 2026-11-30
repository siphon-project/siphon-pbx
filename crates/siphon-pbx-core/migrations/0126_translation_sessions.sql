-- A call that is being translated: the session that names it to the translator, and what it cost the call.
--
-- **`translation_sessions` is one row per translated call**, the way `transcription_sessions` (0045) is one
-- per transcribed call, and for the same reason it is a row and not memory: the media engine's socket to the
-- translator is the engine's, so it outlives a restart of this process and the translator reads its brief
-- over HTTP on a token that has to keep naming the call.
--
-- **The brief is held here because the translator reads it from another process.** The engine's `start`
-- frame names only an offerer and an answerer. Which of them is the caller is known to the call's own
-- actor, which writes `caller` when the session is opened, `callee` once somebody answers and `channels`
-- from the engine's `ws_split_started`. The brief endpoint waits for `channels` and answers with the row.
--
-- **Never the secret.** The credential is the translator's sealed secret (0116), checked on every request
-- the token appears in; `provided_by` says whose translator that is, so the right one is opened. A leaked
-- token on its own reads nothing.
--
-- Expanding: a new table and two nullable columns no older release reads. `compatible_from` stays at 125.

CREATE TABLE translation_sessions (
    token text PRIMARY KEY CHECK (length(token) BETWEEN 32 AND 128),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    -- The call, by the identifier the whole stack correlates on. Not a foreign key: the call's row is
    -- written when it ends and this one while it is up.
    sip_call_id text NOT NULL CHECK (length(sip_call_id) BETWEEN 1 AND 256),
    -- Whose translator the call reached, so the right secret is the one a brief is read with.
    provided_by text NOT NULL CHECK (provided_by IN ('organisation', 'deployment')),
    -- The parties, as the brief says them: role, name, number, language and SIP Call-ID of each.
    caller jsonb NOT NULL,
    callee jsonb,
    -- Which party is on which channel of the split, from the engine's own `ws_split_started`. Null until
    -- the split has started, and cleared each time a split is asked for again.
    channels jsonb,
    opened_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);

CREATE INDEX translation_sessions_by_expiry ON translation_sessions (expires_at);
CREATE INDEX translation_sessions_by_call ON translation_sessions (tenant_id, sip_call_id);

-- What the call history keeps of a translation: how long the parties were actually translated, and why the
-- split ended. Null for a call that was never translated, which is not the same as zero.
ALTER TABLE calls ADD COLUMN translated_secs integer CHECK (translated_secs >= 0);
ALTER TABLE calls ADD COLUMN translation_end_reason text CHECK (length(translation_end_reason) <= 64);

COMMENT ON TABLE translation_sessions IS
    'One row per call being translated, naming the call and its parties to the translator; swept when expired.';
COMMENT ON COLUMN calls.translated_secs IS
    'Seconds the call spent translated; null when it was never translated.';
COMMENT ON COLUMN calls.translation_end_reason IS
    'Why the translated stretch ended, as the media engine reported it; null when it was never translated.';
