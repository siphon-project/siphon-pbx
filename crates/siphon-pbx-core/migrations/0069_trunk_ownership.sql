-- Which node registers each registering trunk, when more than one siphon-pbx node runs on one database.
--
-- Every node has a siphon-sip of its own, and each registers to the carriers siphon-pbx serves it. Served
-- every trunk, two nodes would each register the same account from their own address, and the carrier
-- would hold two contacts for it and fork or flap between them. So a registering trunk is owned by one
-- node at a time: `owner_node` is an `instances.node_id`, held until `owner_expires_at` by the database's
-- clock and renewed on every beat of that node (`trunk_ownership::beat`).
--
-- Moving a trunk is make-before-break: `handoff_node` names the node taking it over, from
-- `handoff_started_at`. Both nodes serve the trunk until the new one's siphon-sip reports it registered,
-- and only then does ownership change and the old node let go.
--
-- `preferred_node` pins a trunk to a node: that node takes it whenever it is live. A pin to a node that is
-- not running leaves the trunk to the others, so it is never left unregistered.
--
-- `instances.registers_trunks` says whether a process serves a siphon-sip, which is what taking part in
-- trunk ownership means: a process without one is a member but registers nothing, and counting it would
-- leave its share of the trunks with no node. `instances.cluster_address` is the address the other nodes
-- reach this one at, when one is configured.
--
-- **Expanding.** An older release reads none of these columns and writes `instances` without them, which
-- the defaults fill in: such a process is not counted as taking part, and it goes on serving its siphon-sip
-- every registering trunk, as it always did. During a rolling upgrade beside a newer node that means a
-- trunk may be registered from both for that window, which is the cost of not refusing the older release.
ALTER TABLE trunks
    ADD COLUMN owner_node text,
    ADD COLUMN owner_expires_at timestamptz,
    ADD COLUMN handoff_node text,
    ADD COLUMN handoff_started_at timestamptz,
    ADD COLUMN preferred_node text
        CHECK (preferred_node ~ '^[A-Za-z0-9][A-Za-z0-9._-]{0,62}$');
CREATE INDEX trunks_owner_node ON trunks (owner_node);

ALTER TABLE instances
    ADD COLUMN registers_trunks boolean NOT NULL DEFAULT false,
    ADD COLUMN cluster_address text;
