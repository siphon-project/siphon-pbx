-- Operator API tokens: how a program works with the operator address without a browser session, such
-- as a provisioning system creating organisations. A token acts as the operator who issued it, within
-- its scopes. Only the SHA-256 of a token is kept, with its last four characters so tokens can be told
-- apart. A revoked token is kept, marked, so a use of it after revocation is recorded as that token's
-- rather than as an unknown one's; an operator's tokens go with the operator.
CREATE TABLE operator_tokens (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    operator_id uuid NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
    name text NOT NULL,
    token_hash bytea NOT NULL UNIQUE,
    hint text NOT NULL,
    scopes text[] NOT NULL CHECK (
        cardinality(scopes) > 0
        AND scopes <@ ARRAY['organisations:read', 'organisations:write', 'voice-bot:write']::text[]
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    last_used_at timestamptz,
    revoked_at timestamptz
);

-- A name tells the tokens that still work apart; a revoked one gives its name up.
CREATE UNIQUE INDEX operator_tokens_name_in_use ON operator_tokens (name) WHERE revoked_at IS NULL;

-- Which operator token a change was made with, beside the operator it acts as (actor_id). The name is
-- kept as it was, like actor_name, so an entry still says which token once the operator is gone.
ALTER TABLE audit_log
    ADD COLUMN token_id uuid,
    ADD COLUMN token_name text,
    ADD CONSTRAINT audit_log_token_named CHECK ((token_id IS NULL) = (token_name IS NULL));
