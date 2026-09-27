-- The AI providers an organisation configures for itself, and the voices it has set up on them.
--
-- A provider row is deliberately about the *connection* and not about speech: a kind saying which
-- dialect to speak, a base URL saying where, and a key. So a later feature that recognises speech or
-- asks a language model on the same account adds a child table beside ai_voices rather than a second
-- provider table and a second credential to rotate.
--
-- The key is sealed (seal.rs) with the table, the column and the provider's id bound to it, so this
-- table alone opens nothing, and it is write-only: it goes in and never comes back out.
--
-- Nothing here is required, and that is the point. An organisation with no provider is the normal
-- state: prompts are recorded or uploaded as they always were. A prompt that was generated is an
-- ordinary prompt afterwards — its audio is in the library like any other — so it plays with no
-- network at all, which is what lets the PBX run air-gapped once its prompts exist.
--
-- Expanding: it only adds two tables, so a release that knows nothing of them keeps running.

CREATE TABLE ai_providers (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('cartesia', 'deepgram', 'openai-compatible')),
    -- Where the endpoint runs, as the administrator declares it. Nothing can verify this, so it is
    -- never the basis of a claim about what leaves the machine: what the console tells an
    -- administrator is the host of base_url, which is a fact.
    hosting text NOT NULL CHECK (hosting IN ('cloud', 'local')),
    -- The prefix each call's path is appended to: an absolute http or https URL, no query, no
    -- fragment, no trailing slash, no credentials in the authority.
    base_url text NOT NULL CHECK (
        length(base_url) <= 512
        AND base_url ~ '^https?://[^/?#@[:space:]]+(/[^?#[:space:]]*[^/?#[:space:]])?$'
    ),
    -- Sealed, never the key itself. Null where the endpoint needs none, which only a local one may be.
    api_key bytea,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name),
    UNIQUE (tenant_id, id),
    -- A key travelling in clear text would be worse than no feature at all. Plain HTTP is allowed only
    -- for a declared-local endpoint, and then only without a key unless the host is loopback. The
    -- narrower loopback test lives in Rust, where an address can be parsed; this is the coarse half.
    CONSTRAINT ai_providers_plain_http_is_local
        CHECK (base_url NOT LIKE 'http://%' OR hosting = 'local')
);

-- The voices an organisation has set up, each on one of its providers. A voice is what an
-- administrator picks in the prompt editor, so it carries a name of their choosing over the
-- provider's own identifiers.
CREATE TABLE ai_voices (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL,
    provider_id uuid NOT NULL,
    name text NOT NULL,
    -- The provider's own model identifier, printable ASCII without whitespace, as every one of them
    -- spells its models.
    model text NOT NULL CHECK (length(model) <= 128 AND model ~ '^[\x21-\x7e]+$'),
    -- The provider's own voice identifier, where its model does not name the voice by itself. Null
    -- where it does.
    voice text CHECK (length(voice) <= 128 AND voice ~ '^[\x21-\x7e]+$'),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name),
    UNIQUE (tenant_id, id),
    -- Composite, so a voice and its provider always belong to the same organisation.
    FOREIGN KEY (tenant_id, provider_id) REFERENCES ai_providers (tenant_id, id) ON DELETE CASCADE
);

CREATE INDEX ai_voices_by_provider ON ai_voices (tenant_id, provider_id);
