-- A short-lived claim on an agent, so two nodes running the same queue never ring one agent twice.
--
-- Each node runs its own queue engine for an organisation's queue and the engines share no state, so two
-- callers waiting on different nodes were both offered the same free agent. Before a node rings an agent it
-- claims the agent here, in one statement that succeeds only when no other node holds an unexpired claim;
-- the claim is released when the offer is answered, refused or withdrawn.
--
-- The same row is how an agent's wrap-up crosses nodes: when an agent's queue call ends the node that
-- carried it writes a claim that lasts the queue's wrap-up, so no other node offers the agent until it has
-- passed. Nothing sweeps a row: a claim whose holder died is simply taken over once it has expired, and a row
-- is at most one per extension.
--
-- **Expanding.** A new table the release before it never reads, so it neither claims nor honours a claim,
-- which is how it behaved before this existed.
CREATE TABLE queue_agent_claims (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    extension text NOT NULL,
    claimed_by text NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, extension)
);
