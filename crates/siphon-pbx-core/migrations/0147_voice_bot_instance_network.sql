-- The networks within which a voice bot may name, by IP address, the instance that takes a call's media
-- connection: a bot behind an internal load balancer has no DNS name to put under its `instance_domain`.
--
-- At most eight entries, none empty, on the organisations' bots and on the operator's own. That each one
-- lies wholly inside a private network the deployment names (SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS) is
-- checked in Rust on every write (`voice_bots::InstanceNetwork::parse`), since the setting lives in the
-- environment and not in the database.
--
-- Expanding: a defaulted column an older release neither reads nor writes. An older release writing a bot
-- names no such column, so the row keeps the networks it had, and it refuses an address of an IP, as before.
ALTER TABLE voice_bots
    ADD COLUMN instance_network cidr[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT voice_bots_instance_network_size CHECK (cardinality(instance_network) <= 8);

ALTER TABLE deployment_voice_bot
    ADD COLUMN instance_network cidr[] NOT NULL DEFAULT '{}',
    ADD CONSTRAINT deployment_voice_bot_instance_network_size CHECK (cardinality(instance_network) <= 8);
