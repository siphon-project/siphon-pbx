-- A trunk's call limits, and the slots that make them hold across nodes.
--
-- **Two optional limits on a trunk, NULL meaning unlimited:** how many calls may be up over it at once
-- (`max_concurrent_calls`, the carrier's channels) and how many may start over it in one second
-- (`max_calls_per_second`). Both count calls in and calls out together, because a carrier sells one pool of
-- channels whichever side places the call.
--
-- **A call over a limited trunk holds a slot**, a row in `trunk_call_slots`, from the moment it is let through
-- until it ends. The limit counts the slots in the database, never in a process: several nodes share it, and a
-- limit each node kept for itself would be the limit times the number of nodes. A slot names the process that
-- holds it (`instance_id`, and `node_id` for a process that has no instance row), so a process that dies
-- stops counting the moment it stops beating (`instances`), without anything having to release what it held.
--
-- `released_at` is set when the call ends rather than the row being deleted at once, because the second limit
-- counts the calls that STARTED in the last second, ended or not. A released row older than that window holds
-- nothing and counts towards nothing, and is deleted by the next slot taken on its trunk.
--
-- A trunk with no limit holds no slots at all, so a deployment that sets none never writes here.
--
-- Expanding: two nullable columns and a table no older release reads. IF NOT EXISTS on the columns, as 0131
-- does, because a test that reads trunks before migrating that far adds them itself.
ALTER TABLE trunks
    ADD COLUMN IF NOT EXISTS max_concurrent_calls integer
        CHECK (max_concurrent_calls BETWEEN 1 AND 100000);
ALTER TABLE trunks
    ADD COLUMN IF NOT EXISTS max_calls_per_second integer
        CHECK (max_calls_per_second BETWEEN 1 AND 100000);

CREATE TABLE trunk_call_slots (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    trunk_id uuid NOT NULL REFERENCES trunks (id) ON DELETE CASCADE,
    direction text NOT NULL CHECK (direction IN ('in', 'out')),
    -- The SIP Call-ID of the call holding it, for anyone reading which calls a trunk is carrying.
    call_id text NOT NULL CHECK (length(call_id) BETWEEN 1 AND 1024),
    node_id text NOT NULL CHECK (length(node_id) <= 128),
    instance_id uuid,
    held_at timestamptz NOT NULL,
    released_at timestamptz
);

-- What both limits read: one trunk's slots, newest first.
CREATE INDEX trunk_call_slots_trunk ON trunk_call_slots (trunk_id, held_at);

COMMENT ON COLUMN trunks.max_concurrent_calls IS
    'The most calls, in and out together, that may be up over this trunk at once; null means unlimited.';
COMMENT ON COLUMN trunks.max_calls_per_second IS
    'The most calls, in and out together, that may start over this trunk in one second; null means unlimited.';
COMMENT ON TABLE trunk_call_slots IS
    'A call let through a limited trunk: held until released_at, counted only while its process is live.';
