-- What a pool of voice bots has taken today, and the places its bots hold right now, so a voice block can
-- spread its calls over several bots by percentage or by load, whichever node a call lands on.
--
-- `pool_member_taken` counts the calls a member took on an organisation-local day. A row is made the
-- first time a member takes a call that day, so "midnight" is the date changing under the counter and
-- needs no job; the old days are pruned as the pool is used. The count goes up in the transaction that
-- records the member taking the call (its session connects), never when the call ends. `pool` is an opaque
-- identity the caller names (a voice bot pool names its sorted bots), so another kind of pool can share
-- this table.
--
-- `pool_member_places` is one row per call holding a place on a member now: chosen, and not yet let go of.
-- It is how a member's active calls and its maximum are counted across nodes. A row carries the node that
-- wrote it and counts only while that node is a live member, so a node that died takes its places with it
-- without anything having to find them; they are deleted when the call lets go, and swept when they belong to
-- a node that is gone. `taken` says the member has taken the call, and a place not yet taken counts towards
-- the day's share anyway, so two calls chosen a moment apart do not both go to one member.
--
-- **Expanding.** Two new tables the release before it never reads.
CREATE TABLE pool_member_taken (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    pool text NOT NULL,
    member text NOT NULL,
    local_day date NOT NULL,
    taken bigint NOT NULL DEFAULT 0 CHECK (taken >= 0),
    PRIMARY KEY (tenant_id, pool, member, local_day)
);

CREATE INDEX pool_member_taken_by_day ON pool_member_taken (local_day);

CREATE TABLE pool_member_places (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    pool text NOT NULL,
    member text NOT NULL,
    node_id text NOT NULL,
    taken boolean NOT NULL DEFAULT false,
    placed_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX pool_member_places_by_member ON pool_member_places (tenant_id, member);
CREATE INDEX pool_member_places_by_node ON pool_member_places (node_id);
