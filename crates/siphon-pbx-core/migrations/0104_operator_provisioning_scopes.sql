-- `operator_tokens.scopes` gains the scopes that let a provisioning system work with an organisation's
-- trunks, and the ones its extensions, numbers and default flow will take. The CHECK admits all of them
-- now so it is written once; the release only issues the ones whose routes exist.
--
-- **Contracting**, for the reason 0061 and 0079 give for `api_tokens`: the release before this reads a
-- token's scopes into a closed enum that refuses a value it does not know
-- (`operator_tokens::stored_scopes`), and its token list reads every row through it. Once a token with a
-- new scope exists, an older instance fails the operator's whole token list and cannot authenticate that
-- token, not only that one. `compatible_from` is therefore 104.
ALTER TABLE operator_tokens DROP CONSTRAINT operator_tokens_scopes_check;
ALTER TABLE operator_tokens ADD CONSTRAINT operator_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'organisations:read', 'organisations:write', 'voice-bot:write',
        'trunks:read', 'trunks:write', 'trunks:secrets',
        'extensions:read', 'extensions:write', 'extensions:credentials',
        'numbers:read', 'numbers:write',
        'flows:write'
    ]::text[]
);
