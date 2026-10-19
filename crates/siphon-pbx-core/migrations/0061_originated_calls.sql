-- Calls an organisation's own backend asks this PBX to place, with an API token.
--
-- `api_tokens.scopes` gains `calls:originate`, the one scope that lets a token place a call.
--
-- `calls` keeps, for a call placed that way, the token that asked for it (and its name as it was then, so
-- the record outlives the token) and the trunk the call left through. All three are null for every call a
-- phone or a carrier started, which is every call recorded before this.
--
-- The audit log needs nothing new: a call placed by a token is recorded with the token columns 0059 added,
-- under the actor kinds the log already knows.
--
-- **Contracting.** The release before this reads a token's scopes into a closed enum that refuses a value
-- it does not know (`api_tokens::stored_scopes`), and its token list reads every row of the organisation
-- through it: once a token with the new scope exists, an older instance fails the organisation's whole
-- token list, not only that token. `compatible_from` is therefore 61.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY['flows:read', 'flows:write', 'flows:publish', 'calls:originate']::text[]
);

ALTER TABLE calls ADD COLUMN api_token_id uuid REFERENCES api_tokens (id) ON DELETE SET NULL;
ALTER TABLE calls ADD COLUMN api_token_name text;
ALTER TABLE calls ADD COLUMN trunk_id uuid REFERENCES trunks (id) ON DELETE SET NULL;
-- A call placed by a token names the token as it was, whether or not the token still exists; nothing else
-- names one.
ALTER TABLE calls ADD CONSTRAINT calls_api_token_named
    CHECK (api_token_id IS NULL OR api_token_name IS NOT NULL);
