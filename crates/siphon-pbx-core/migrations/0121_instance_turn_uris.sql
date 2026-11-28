-- The TURN URIs each running node's relay is reached at (`SIPHON_PBX_TURN_URIS`), written with the
-- heartbeat, so a browser asking for ICE servers is told where every live node's relay is. NULL is a node
-- with no relay. A node that stops beating leaves the membership ([`crate::instances::live`]) and its URIs
-- with it, without anything having to delete them.
--
-- Expanding: a new nullable column that an older release neither reads nor writes, which keeps beating
-- without it. `compatible_from` stays at 106.
ALTER TABLE instances ADD COLUMN IF NOT EXISTS turn_uris text[];
