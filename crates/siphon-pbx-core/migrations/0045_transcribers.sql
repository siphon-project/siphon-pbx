-- The service that turns a call's audio into a transcript, and the per-call sessions it works through.
--
-- **Two tables, because they have different lifetimes and different owners.** `transcribers` is a setting
-- an administrator makes once; `transcription_sessions` is one row per call that is being transcribed,
-- minted when the flow's Transcribe step runs.
--
-- **Why the transcriber is one per organisation and has no name.** A flow's Transcribe step names nothing
-- (`siphon_pbx_flow::model::Transcribe`), deliberately: which recogniser does the work is the
-- organisation's own setting rather than the flow's, so there is no id in a published flow version to go
-- stale when one is changed. A voice bot is the other case and is named, because what a flow chooses there
-- is *which bot takes the call* — a receptionist or an out-of-hours assistant are different conversations.
-- There is no equivalent choice here: a transcript of a call is a transcript of that call. So the
-- organisation is the key, the way it was `voice_bots`' key before 0041 gave bots names, and the argument
-- that changed for bots does not apply to this.
--
-- **What this does not hold.** No speech-recognition or language-model provider, and no key for one. The
-- transcriber holds its own credentials and runs recognition itself, the same division 0032 settled for a
-- bot: what the PBX hands it per call is only what it cannot know — which call it is on, and whether that
-- call's flow asked for a summary.
--
-- The secret is sealed (seal.rs) with the table, the column and the organisation's id bound to it, so this
-- table alone opens nothing, and it is write-only: it goes in and never comes back out. It is the
-- credential the transcriber presents to siphon-pbx when it reads a call's brief and posts the transcript,
-- so it travels from the transcriber to us over HTTPS and never in a URL. What does travel in the URL the
-- media engine dials is the call's own session token, which is not a credential: it names one call's
-- transcription and grants nothing beyond it.
--
-- **Why a session is a row and not held in memory, which is where a voice session lives.** A bot reports
-- *during* the call and its session dies with the call, so `voice_sessions` is a `Mutex<HashMap<..>>`. A
-- transcript arrives *after* the call has ended — that is the only moment there is a whole call to
-- transcribe, and it is why `call_transcripts` is a table of its own (0033). An in-memory session would
-- therefore be gone exactly when it is needed, and gone again on every restart while the engine's socket
-- to the transcriber carries on regardless, since that socket is the engine's and not ours. So the session
-- outlives the call on purpose, bounded by `expires_at` rather than by the call.
--
-- **Expanding.** It adds two tables and touches nothing. A release that knows nothing of them writes no
-- row and reads none, so an organisation on an older image simply transcribes nothing — which is what
-- every release so far has done. `compatible_from` therefore stays where 42 left it.

CREATE TABLE transcribers (
    -- The organisation, and the key: one transcriber each. See the note above on why this is not named.
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    -- Where the media engine dials the transcriber: an absolute ws or wss URL, no query, no fragment, no
    -- trailing slash, no credentials in the authority. The same shape and the same expression as a voice
    -- bot's endpoint, because it is the same kind of address reached by the same engine for the same
    -- reason; the Rust side shares one parser rather than carrying a second one.
    endpoint text NOT NULL CHECK (
        length(endpoint) <= 512
        AND endpoint ~ '^wss?://[^/?#@[:space:]]+(/[^?#[:space:]]*[^/?#[:space:]])?$'
    ),
    -- Sealed, never the secret itself. Null where the deployment has no master key to seal under, in
    -- which case nothing authenticates a posted transcript and the endpoint must be on loopback.
    secret bytea,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    -- A caller's voice in clear text across a network would be worse than no feature at all, and so would
    -- a URL somebody else's transcript can be posted from. Plain `ws://` is allowed only to a loopback
    -- address written out, which is the shape of a transcriber running beside the PBX on the same host.
    -- The narrower test lives in Rust, where an address can be parsed; this is the coarse half, and it is
    -- here as well so a row inserted by anything but that code path is still refused.
    CONSTRAINT transcribers_plain_ws_is_loopback CHECK (
        endpoint NOT LIKE 'ws://%'
        OR endpoint ~ '^ws://(127\.[0-9.]+|\[::1\])(:[0-9]+)?([/?#]|$)'
    )
);

CREATE TABLE transcription_sessions (
    -- The token the media engine carries to the transcriber in the address it dials, and the key: it is
    -- what the transcriber presents back to say which call its transcript belongs to.
    --
    -- Stored as it is, not hashed, and that is the same judgement `voice_sessions` makes about its own
    -- token: this names one call's transcription and authenticates nothing. The credential is the
    -- transcriber's sealed secret, which is checked on every request this token appears in, so a leaked
    -- token on its own posts nothing and reads nothing.
    token text PRIMARY KEY CHECK (length(token) BETWEEN 32 AND 128),
    -- Denormalised from the call, the way `call_transcripts.tenant_id` is: a posted transcript is scoped
    -- to this organisation before any call is looked up, so a session can never reach another's call.
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    -- The call, by the identifier the whole stack correlates on. Not a foreign key to `calls`: that row is
    -- written when the call *ends* and this one is written while it is still up, so a reference would
    -- refuse every session there is. `transcripts::store` resolves the Call-ID to the call at post time.
    sip_call_id text NOT NULL CHECK (length(sip_call_id) BETWEEN 1 AND 256),
    -- Whether the flow's step asked for a summary as well. The one thing about the call the transcriber
    -- cannot know, and the reason a brief exists at all: a summary sends the transcript on to a second
    -- provider, which is a second thing to have agreed to, so it is per flow and never a global setting.
    summarise boolean NOT NULL,
    opened_at timestamptz NOT NULL DEFAULT now(),
    -- When this stops naming anything. A transcript posted after it is refused exactly as an unknown
    -- token is. Bounded rather than open-ended so a token cannot be replayed indefinitely, and so the
    -- table drains: rows past this are swept whenever a session is opened.
    expires_at timestamptz NOT NULL
);

-- Sweeping the expired rows, which is what keeps this table from growing with the call log.
CREATE INDEX transcription_sessions_by_expiry ON transcription_sessions (expires_at);

-- Finding a live session for a call, for the one case that is not a lookup by token: re-issuing the tee
-- after a bridge has detached it, which has the call in hand and not the token.
CREATE INDEX transcription_sessions_by_call ON transcription_sessions (tenant_id, sip_call_id);

COMMENT ON TABLE transcribers IS
    'The service a call''s audio is streamed to for transcription: one per organisation, with a sealed secret.';
COMMENT ON TABLE transcription_sessions IS
    'One row per call being transcribed, naming the call to the transcriber; outlives the call so the transcript can arrive after it.';
