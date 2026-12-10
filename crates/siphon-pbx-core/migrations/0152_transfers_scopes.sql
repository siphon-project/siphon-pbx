-- An organisation's API token gains `transfers:read` and `transfers:write`: an integrator that reads and sets
-- where the organisation's voice bots may hand a caller on (`/settings/transfer-destinations`). Operator tokens
-- are unchanged: they reach the same settings at `/operator/organisations/{id}/transfer-destinations`.
--
-- **Contracting**, for the reason 0122 gives: the release before this reads a token's scopes into a closed enum
-- that refuses a value it does not know, so one token carrying either scope fails its whole token list on an
-- older instance. `compatible_from` is 152.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'flows:read', 'flows:write', 'flows:publish', 'calls:originate', 'recordings:read', 'calls:web',
        'calls:translate', 'cdrs:read', 'prompts:read', 'prompts:write', 'transfers:read', 'transfers:write'
    ]::text[]
);
