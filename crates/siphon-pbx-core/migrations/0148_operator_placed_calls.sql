-- An operator token gains `calls:originate`: a provisioning program that places a call for an organisation it
-- manages (`POST /operator/organisations/{id}/calls`), as an organisation's own backend does with its API token.
--
-- **Contracting**, for the reason 0122 gives: the release before this reads a token's scopes into a closed enum
-- that refuses a value it does not know, so one operator token carrying the scope fails its whole token list on
-- an older instance. `compatible_from` is 148.
ALTER TABLE operator_tokens DROP CONSTRAINT operator_tokens_scopes_check;
ALTER TABLE operator_tokens ADD CONSTRAINT operator_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'organisations:read', 'organisations:write', 'voice-bot:write', 'organisations:bots',
        'trunks:read', 'trunks:write', 'trunks:secrets',
        'extensions:read', 'extensions:write', 'extensions:credentials',
        'numbers:read', 'numbers:write',
        'flows:write', 'calls:web', 'calls:originate', 'cdrs:read', 'prompts:read', 'prompts:write'
    ]::text[]
);

-- Marks a call an operator placed, so the operator route reads back those and no others. The name of who asked
-- (the operator token's, else the operator's) is kept in `api_token_name`, as for a call a token placed.
ALTER TABLE calls ADD COLUMN placed_by_operator boolean NOT NULL DEFAULT false;
