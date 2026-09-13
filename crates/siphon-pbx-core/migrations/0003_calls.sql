-- The call history: every call that entered a flow, which version it entered, the final response
-- siphon-pbx sent (none when the caller hung up first), how the flow says it ended, and the path it
-- took. Written once, when the call is over. A call keeps its record when its flow is deleted.
CREATE TABLE calls (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    sip_call_id text NOT NULL,
    dialled_number text NOT NULL,
    caller_number text NOT NULL,
    caller_name text NOT NULL,
    flow_id uuid REFERENCES flows (id) ON DELETE SET NULL,
    flow_version integer NOT NULL,
    started_at timestamptz NOT NULL,
    ended_at timestamptz NOT NULL,
    final_code integer CHECK (final_code BETWEEN 100 AND 699),
    outcome jsonb NOT NULL,
    trace jsonb NOT NULL,
    CHECK (ended_at >= started_at)
);
CREATE INDEX calls_sip_call_id ON calls (sip_call_id);
CREATE INDEX calls_tenant_started_at ON calls (tenant_id, started_at DESC);
