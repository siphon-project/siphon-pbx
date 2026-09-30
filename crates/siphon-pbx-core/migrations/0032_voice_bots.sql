-- The voice bot an organisation configures, and the secret it proves itself with.
--
-- **SUPERSEDED BY 0041, and the argument this table was created with is the thing that changed.** It was
-- one row per organisation, on the reasoning that a bot is a service beside the PBX and so there is one
-- of it the way there is one dialling plan, and a flow's voice block named none for that reason. That was
-- sound for a single remote bot. An organisation may now have several, each with a name a flow author
-- picks from, reached either at an endpoint somebody else runs or later by one this PBX runs itself; 0041
-- gives this table an id of its own and a name, and carries the row below over as the first such bot.
-- Read 0041 before concluding anything about the shape of this table from what follows.
--
-- **What this does not hold.** No speech, language-model or synthesis provider, and no key for one.
-- The bot runs recognition, the model and synthesis itself and holds its own credentials, so copying
-- them through here on every call would multiply the places one can leak and make rotating one
-- meaningless. What the PBX hands a bot per call is only what the bot cannot know: what the block is
-- for, which options it may report, and which call it is on.
--
-- The secret is sealed (seal.rs) with the table, the column and the organisation's id bound to it, so
-- this table alone opens nothing, and it is write-only: it goes in and never comes back out. It is the
-- credential a bot presents to siphon-pbx when it reads a call's brief and reports a decision — so it
-- travels from the bot to us over HTTPS, and never in a URL. What does travel in the bot's URL is the
-- call's own session token, which is not a credential: it names one live call and grants nothing
-- beyond it, it is minted per call, and it dies with the call.
--
-- Expanding: it only adds one table, so a release that knows nothing of it keeps running. An
-- organisation with no row is the normal state and every voice block then takes its unavailable port.

CREATE TABLE voice_bots (
    -- The organisation, and the primary key: one bot each, until 0041 makes it an ordinary column.
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    -- Where the media engine dials the bot: an absolute ws or wss URL, no query, no fragment, no
    -- trailing slash, no credentials in the authority. The engine appends the call's own parameters.
    endpoint text NOT NULL CHECK (
        length(endpoint) <= 512
        AND endpoint ~ '^wss?://[^/?#@[:space:]]+(/[^?#[:space:]]*[^/?#[:space:]])?$'
    ),
    -- Sealed, never the secret itself. Null where the deployment has no master key to seal under, in
    -- which case nothing authenticates a bot's report and the endpoint must be on loopback.
    secret bytea,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    -- A caller's voice in clear text across a network would be worse than no feature at all, and so
    -- would a URL a bot's own reply can be forged from. Plain `ws://` is allowed only to a loopback
    -- address written out, which is the shape of a bot running beside the PBX on the same host. The
    -- narrower test lives in Rust, where an address can be parsed; this is the coarse half, and it is
    -- here as well so a row inserted by anything but that code path is still refused.
    CONSTRAINT voice_bots_plain_ws_is_loopback CHECK (
        endpoint NOT LIKE 'ws://%'
        OR endpoint ~ '^ws://(127\.[0-9.]+|\[::1\])(:[0-9]+)?([/?#]|$)'
    )
);
