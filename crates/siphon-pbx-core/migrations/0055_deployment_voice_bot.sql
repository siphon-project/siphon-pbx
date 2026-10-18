-- The voice bot the deployment's operator provides for every organisation.
--
-- A voice block that names no bot, in an organisation with no bot of its own, resolves to this one. An
-- organisation's own bots always come first (`siphon_pbx_flow::directory::choose_voice_bot`), so a
-- deployment that sets this changes nothing for an organisation that already has a bot.
--
-- **A table of its own, not a `voice_bots` row with no organisation.** Every read of an organisation's bots
-- filters on `tenant_id`, and a NULL there would match none of them, so the row would stay unseen by those
-- queries; but it would also stop `voice_bots.tenant_id` meaning "whose bot this is" everywhere else. The
-- composite keys that tie a hosted bot's roles to its own organisation's models, the per-organisation name
-- uniqueness, the delete guard that reads the organisation's flows and the second-bot guard that counts its
-- bots would each need to learn a row that belongs to nobody. Kept apart, none of them can see it, and the
-- shape can say what this bot is: one row, reached at an endpoint, always with a secret.
--
-- **An endpoint bot only.** A bot this deployment runs itself names the organisation's own AI models and
-- voices, with that organisation's keys; a bot that serves every organisation has no organisation whose
-- providers it could name, and handing one organisation's key to calls of another is the thing those
-- composite keys exist to make impossible.
--
-- **Always with a secret.** It serves every organisation's calls, so a bot that reported without one could be
-- impersonated by anyone who saw a session token. Sealed under the master key, bound to this table, this
-- column and the row's own id, so a value lifted out of an organisation's bot does not open here.
--
-- One row at most: the key is a boolean that can only be true, as the brand's is.
--
-- Expanding: it only adds a table, which no older release reads. An older release simply sends such a call to
-- the block's unavailable port, as it always did. `compatible_from` stays at 47.
CREATE TABLE deployment_voice_bot (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    -- What a session for it is minted against, and what its secret is sealed to. Unique across the
    -- instance's bots, since every bot id is a random uuid.
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80 AND name !~ '[[:cntrl:]]'),
    endpoint text NOT NULL
        CHECK (char_length(endpoint) BETWEEN 1 AND 512 AND endpoint ~ '^wss?://[^[:space:]]+$'),
    secret bytea NOT NULL CHECK (octet_length(secret) > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
