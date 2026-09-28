-- The voice-bot endpoint an organisation configures, and the secret a bot proves itself with.
--
-- One row per organisation: a bot is a service the organisation runs beside the PBX, so there is one
-- of it the way there is one dialling plan, not a list to choose from per call. A flow's voice block
-- names no endpoint for that reason — it says what the bot is for, and where the bot is is a setting.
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
    -- The organisation, and the primary key: one endpoint each.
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
