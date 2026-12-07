-- The carrier networks the operator has approved as exempt from siphon-sip's abuse controls.
--
-- An organisation's trunk source networks are rendered into siphon-sip's `security.trusted_cidrs`, which
-- exempts them from the ban store, the rate limit, the scanner block and the APIBAN feed for the whole
-- machine. A narrow network (an IPv4 /24 or longer, an IPv6 /48 or longer) is still exempted as entered; a
-- wider one only when it lies within a network listed here (`carrier_networks::exempt`). A wider network that
-- is not approved still identifies its trunk for routing, as before: only the exemption needs the operator.
--
-- One row per approved network, deployment-wide rather than per trunk, so an organisation editing its trunk
-- never silently drops an approval, and the operator audits one list.
--
-- Expanding: a new table an older release neither reads nor writes, so such a release exempts every trunk
-- network as it always did. It carries 141 from the migration before it.
CREATE TABLE carrier_network_approvals (
    network cidr PRIMARY KEY CHECK (masklen(network) > 0),
    approved_at timestamptz NOT NULL DEFAULT now(),
    approved_by text NOT NULL
);
