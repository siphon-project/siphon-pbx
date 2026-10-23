-- Whether a call out through a trunk leaves from the node that registers it.
--
-- Some carriers accept a call only from the address that registered the account. With several siphon-pbx
-- nodes on one database, one node owns each registering trunk (`owner_node`, migration 69), so a call out
-- placed on any other node would reach such a carrier from an address it never saw register, and be refused.
-- With this set, a node that does not own the trunk sends that leg to the owner over the signed cluster hop,
-- and the owner places it through its own siphon-sip (`siphon_pbx_core::cluster_hop`, kind `trunk`).
--
-- Only a registering trunk has an owner, so only one may set it; the CHECK holds that beside the release's
-- own refusal.
--
-- Expanding: a defaulted column an older release neither selects nor writes (it names its columns on both).
-- Such a release places every call out from the node it runs on, as it always did. It carries 67 from the
-- contracting migration 67.
ALTER TABLE trunks
    ADD COLUMN outbound_via_owner boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT trunks_outbound_via_owner_registers CHECK (NOT outbound_via_owner OR registers);
