-- The deployment's own address rules, which the TLS proxy enforces: the operator's, the same for every
-- organisation, the console and SIP over TLS.
--
-- One row per network of one list. `list` names the list: `allow` (with any entry, the only networks that may
-- reach the deployment), `deny` (refused whatever an allow list says) and `console_allow` (with any entry,
-- the only networks that may reach the operator console). What the rows mean is decided in Rust
-- (`proxy_rules::decide`) and rendered into the proxy's configuration (`caddy::render`); a network that holds
-- every address is refused here as well as there.
--
-- Expanding: a new table an older release neither reads nor writes, so such a release renders no rules into
-- the proxy. It carries 67 from the contracting migration 67.
CREATE TABLE proxy_address_rules (
    list text NOT NULL CHECK (list IN ('allow', 'deny', 'console_allow')),
    network cidr NOT NULL CHECK (masklen(network) > 0),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (list, network)
);
