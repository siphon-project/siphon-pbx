-- Registration state comes over siphon-sip's control plane, and every registration, call and leg row names
-- the node that wrote it.
--
-- Each node has a siphon-sip of its own, and so a registrar of its own. siphon-pbx reads that registrar
-- over the control plane: the whole state when it connects, then each change as an event numbered by
-- siphon-sip. So a binding and a trunk's outbound registration are a node's, and two nodes on one
-- database must not overwrite each other's: a binding is keyed by the node and the address-of-record
-- siphon-sip keys it under, and a trunk's state by the trunk and the node.
--
-- Both tables hold live state, not configuration, and every node re-reads its own state from siphon-sip
-- whenever it connects. So the rows an older release wrote are deleted rather than given a node they
-- might not have come from: for the seconds between this migration and the node's first read, its
-- phones read as offline.
--
-- The order the REGISTER script drew for its pushes (0065) goes with the pushes: siphon-sip numbers each
-- change itself now, per process, and that order is held by the node that applies it.
--
-- Calls and their legs record the node too. A row written before this has none: which node wrote it is
-- not known, and is left null rather than guessed.
--
-- **Contracting.** The trunk state's key changes, and an older release upserts it with
-- `ON CONFLICT (tenant_id, trunk_id)`, which no longer names a unique key; it would also insert a binding
-- with no node, which is refused. So nothing older than this release may run against this schema.

DELETE FROM extension_registrations;
ALTER TABLE extension_registrations DROP CONSTRAINT extension_registrations_pkey;
-- The node whose siphon-sip holds the binding: `instances.node_id`.
ALTER TABLE extension_registrations ADD COLUMN node_id text NOT NULL;
ALTER TABLE extension_registrations ALTER COLUMN aor SET NOT NULL;
ALTER TABLE extension_registrations ADD PRIMARY KEY (node_id, aor, contact);
-- Ringing an extension and listing an organisation's registrations both go by the extension.
CREATE INDEX extension_registrations_extension ON extension_registrations (tenant_id, number);
-- Matching an INVITE's source to the phone that sent it.
CREATE INDEX extension_registrations_source ON extension_registrations (source);

DROP TABLE extension_registration_order;

DELETE FROM trunk_registrations;
ALTER TABLE trunk_registrations DROP COLUMN sequence;
ALTER TABLE trunk_registrations DROP CONSTRAINT trunk_registrations_pkey;
-- The node whose siphon-sip registers the trunk to its carrier.
ALTER TABLE trunk_registrations ADD COLUMN node_id text NOT NULL;
ALTER TABLE trunk_registrations ADD PRIMARY KEY (tenant_id, trunk_id, node_id);

-- The node that took or placed the call, and the node whose siphon-sip placed each leg.
ALTER TABLE calls ADD COLUMN node_id text;
ALTER TABLE call_legs ADD COLUMN node_id text;
