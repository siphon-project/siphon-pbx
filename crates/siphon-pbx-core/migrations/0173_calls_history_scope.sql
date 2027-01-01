-- Both token kinds gain `calls:history`: a program that reads what happened to one call, while it is up and after
-- it: who was rung, which queue held the caller, which bot took them, and how each of those ended
-- (`GET /calls/history`). It names callers and colleagues, so no other scope implies it, and it changes no call.
--
-- **Contracting**, for the reason 0122 gives: the release before this reads a token's scopes into a closed enum
-- that refuses a value it does not know, so one token carrying `calls:history` fails its whole token list on an
-- older instance. `compatible_from` is 173.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'flows:read', 'flows:write', 'flows:publish', 'calls:originate', 'recordings:read', 'calls:web',
        'calls:translate', 'cdrs:read', 'prompts:read', 'prompts:write', 'transfers:read', 'transfers:write',
        'queues:read', 'calls:live', 'queues:agents', 'calls:events', 'calls:history'
    ]::text[]
);
ALTER TABLE operator_tokens DROP CONSTRAINT operator_tokens_scopes_check;
ALTER TABLE operator_tokens ADD CONSTRAINT operator_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'organisations:read', 'organisations:write', 'voice-bot:write', 'organisations:bots',
        'trunks:read', 'trunks:write', 'trunks:secrets',
        'extensions:read', 'extensions:write', 'extensions:credentials',
        'numbers:read', 'numbers:write',
        'flows:write', 'calls:web', 'calls:originate', 'cdrs:read', 'prompts:read', 'prompts:write',
        'queues:read', 'queues:agents', 'calls:history'
    ]::text[]
);
