-- `api_tokens.scopes` gains `calls:translate`: a token that switches a live call's translation on and off, for
-- a program (a CRM, a desk application) that drives it from its own screen.
--
-- **Contracting**, for the reason 0122 gives: the release before this reads a token's scopes into a closed enum
-- that refuses a value it does not know, so one token carrying `calls:translate` fails its organisation's whole
-- token list on an older instance. `compatible_from` is 127.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'flows:read', 'flows:write', 'flows:publish', 'calls:originate', 'recordings:read', 'calls:web',
        'calls:translate'
    ]::text[]
);
