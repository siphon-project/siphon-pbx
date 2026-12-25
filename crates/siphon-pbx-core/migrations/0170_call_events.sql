-- The live call and queue events (`GET /calls/events`): one log every node appends to and every node reads, so
-- the stream is in one order whichever node the program is connected to and a client can resume after a
-- disconnect. Rows are kept a day and swept by the leader.
--
-- `seq` is handed out under the advisory lock `call_events::append_batch` takes, so its order is commit order and
-- a reader that has passed a `seq` never finds a lower one commit later (the same invariant `cdrs` keeps).
CREATE TABLE call_events (
    seq bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    at timestamptz NOT NULL,
    kind text NOT NULL,
    call_id text,
    sip_call_id text NOT NULL,
    external_ref text,
    data jsonb NOT NULL
);
CREATE INDEX call_events_tenant_seq ON call_events (tenant_id, seq);
CREATE INDEX call_events_at ON call_events (at);

-- An organisation's API token gains `calls:events`: a program that follows the organisation's calls and queues as
-- they happen. It reads and names callers, so no other scope implies it. Operator tokens are unchanged.
--
-- **Contracting**, for the reason 0122 gives: the release before this reads a token's scopes into a closed enum
-- that refuses a value it does not know, so one token carrying `calls:events` fails its whole token list on an
-- older instance. `compatible_from` is 170.
ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check;
ALTER TABLE api_tokens ADD CONSTRAINT api_tokens_scopes_check CHECK (
    cardinality(scopes) > 0
    AND scopes <@ ARRAY[
        'flows:read', 'flows:write', 'flows:publish', 'calls:originate', 'recordings:read', 'calls:web',
        'calls:translate', 'cdrs:read', 'prompts:read', 'prompts:write', 'transfers:read', 'transfers:write',
        'queues:read', 'calls:live', 'queues:agents', 'calls:events'
    ]::text[]
);
