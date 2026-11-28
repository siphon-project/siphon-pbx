-- Web-call tokens: a single-use, short-lived token an organisation's backend asks for and hands to a
-- browser, which then calls into one flow or number of the organisation over WebSocket without registering.
-- Only the token's SHA-256 is kept. `state` is `issued` until a call consumes it, `used` while that call is
-- up (what the per-organisation concurrency limit counts) and `released` once it is over, with the reason.
--
-- `flow_id` is deliberately not a foreign key: a flow deleted after a token was issued is answered 404 to the
-- browser that presents it, which needs the row to survive.
CREATE TABLE web_call_tokens (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    token_hash bytea NOT NULL UNIQUE,
    flow_id uuid,
    number text,
    marker text CHECK (marker IS NULL OR marker ~ '^[A-Za-z0-9._:-]{1,64}$'),
    caller_name text CHECK (caller_name IS NULL OR char_length(caller_name) BETWEEN 1 AND 64),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    state text NOT NULL DEFAULT 'issued' CHECK (state IN ('issued', 'used', 'released')),
    used_at timestamptz,
    node_id text,
    sip_call_id text,
    released_at timestamptz,
    release_reason text CHECK (release_reason IS NULL OR release_reason IN ('ended', 'lost', 'node_lost')),
    CHECK ((flow_id IS NULL) <> (number IS NULL)),
    CHECK ((state = 'released') = (released_at IS NOT NULL))
);
CREATE INDEX web_call_tokens_tenant_state ON web_call_tokens (tenant_id, state);
CREATE INDEX web_call_tokens_tenant_created ON web_call_tokens (tenant_id, created_at);

-- What a call that came in on a web-call token says about it, kept on the call's record.
ALTER TABLE calls ADD COLUMN web_call_id uuid;
ALTER TABLE calls ADD COLUMN web_call_marker text;
CREATE INDEX calls_web_call ON calls (web_call_id) WHERE web_call_id IS NOT NULL;

-- An organisation's own limits on web calls; the deployment's defaults (5 up at once, 20 issued a minute)
-- hold for an organisation with no row.
CREATE TABLE tenant_web_call_limits (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    concurrent integer NOT NULL CHECK (concurrent BETWEEN 1 AND 1000),
    per_minute integer NOT NULL CHECK (per_minute BETWEEN 1 AND 6000)
);

-- The scope that lets a token ask for a web-call token, in both token kinds' CHECKs.
--
-- **Contracting**, for the reason 0061, 0079 and 0104 give: the release before this reads a token's scopes
-- into a closed enum that refuses a value it does not know, so one token carrying `calls:web` fails its
-- organisation's (or the operator's) whole token list on an older instance. `compatible_from` is 122.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'flows:read', 'flows:write', 'flows:publish', 'calls:originate', 'recordings:read', 'calls:web'
    ]::text[]
);
ALTER TABLE operator_tokens DROP CONSTRAINT operator_tokens_scopes_check;
ALTER TABLE operator_tokens ADD CONSTRAINT operator_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'organisations:read', 'organisations:write', 'voice-bot:write',
        'trunks:read', 'trunks:write', 'trunks:secrets',
        'extensions:read', 'extensions:write', 'extensions:credentials',
        'numbers:read', 'numbers:write',
        'flows:write', 'calls:web'
    ]::text[]
);
