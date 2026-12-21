-- One owning node per (organisation, queue), so a queue is one line however many nodes its callers are on.
--
-- Until now every node ran its own queue engine for the same queue, which kept FIFO order and announced
-- positions per node only. A node now takes a lease on a queue before it runs the engine for it; a caller
-- on another node keeps its call and hold music where it is and drives the owner's engine across the
-- cluster. The lease is held by a process (`owner_instance`), not by a node id, so a restarted node is a
-- new owner with a new engine, and `epoch` is bumped on every change of owner so a message from a previous
-- owner can be told from the current one's. A lease is taken in one statement (never a read then a write),
-- and one whose holder stopped beating is taken over without waiting for it to lapse.
--
-- `instances.queue_owner` says a process takes part, which is what a rolling upgrade is gated on: while any
-- live member lacks it, every node keeps running its own engine, as the release before this did.
--
-- **Expanding.** A new table and a defaulted column the release before it never reads.
CREATE TABLE queue_owner_leases (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    queue_id text NOT NULL,
    owner_instance uuid NOT NULL,
    owner_node text NOT NULL,
    epoch bigint NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (tenant_id, queue_id)
);

ALTER TABLE instances ADD COLUMN queue_owner boolean NOT NULL DEFAULT false;
