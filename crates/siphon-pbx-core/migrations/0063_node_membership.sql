-- More than one siphon-pbx node on one database: which node each process is, and one leader among them.
--
-- `instances.node_id` names the node a process runs as. Every row written before this is a single-node
-- deployment's, which ran as the default node, so the default fills them in.
--
-- `cluster_leader` is the lease for the work only one process may do: at most one row, naming the
-- process that holds it and when it runs out by the database's clock. It belongs to that process's
-- `instances` row, so a process that deregisters on a clean stop takes its lease with it and another node
-- takes over at its next beat.
--
-- **Expanding.** An older release writes `instances` without a node id, which the default fills in, and
-- never reads `cluster_leader`. While one still runs beside this release its sweeps keep their advisory
-- locks, so for that window a sweep may run once on each side; every sweep is idempotent, so the cost is
-- doing the same delete twice. `compatible_from` stays at 62, the previous migration's.
ALTER TABLE instances ADD COLUMN node_id text NOT NULL DEFAULT 'siphon-pbx';

CREATE TABLE cluster_leader (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    instance_id uuid NOT NULL REFERENCES instances (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL
);
