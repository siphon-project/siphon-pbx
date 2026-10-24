-- `api_tokens.scopes` gains `recordings:read`: a token that lists an organisation's recordings and
-- downloads their audio, for a program that takes recordings off the PBX without anybody's session.
--
-- **Contracting**, for the reason 0061 gives: the release before this reads a token's scopes into a closed
-- enum that refuses a value it does not know (`api_tokens::stored_scopes`), and its token list reads every
-- row of the organisation through it. Once a token with the new scope exists, an older instance fails the
-- organisation's whole token list, not only that token. `compatible_from` is therefore 79.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY['flows:read', 'flows:write', 'flows:publish', 'calls:originate', 'recordings:read']::text[]
);
