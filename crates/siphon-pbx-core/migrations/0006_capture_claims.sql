-- Which organisation a captured call belongs to. Packets arrive before siphon-pbx knows whose call they
-- are (the INVITE is captured before its flow is looked up), so a call is claimed by its Call-ID once its
-- dialled number has found a flow. An organisation sees only the calls it claimed; traffic no flow took
-- (a number nobody owns, a scan) stays with the operator.
--
-- Expanding: it adds a table, filled from the call history that already exists.

CREATE TABLE capture_claims (
    call_id text PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    claimed_at timestamptz NOT NULL
);
CREATE INDEX capture_claims_tenant_claimed_at ON capture_claims (tenant_id, claimed_at DESC);
CREATE INDEX capture_claims_claimed_at ON capture_claims (claimed_at);

-- Calls already in the history claim their capture from when they started.
INSERT INTO capture_claims (call_id, tenant_id, claimed_at)
SELECT DISTINCT ON (sip_call_id) sip_call_id, tenant_id, started_at
FROM calls
ORDER BY sip_call_id, started_at;
