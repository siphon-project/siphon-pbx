-- The origins an organisation names as allowed to open WebSocket SIP to it (its /sip upgrade), beyond its own
-- hostnames. An organisation with no row is not enforced at all, which is how every organisation behaved
-- before this table existed. The origin is stored in the one form it is compared in (lower case scheme, host
-- and optional port, no path); the application normalises it, and the CHECK refuses anything that is not
-- that shape, so a hand-written row cannot hold a wildcard or a path.
CREATE TABLE tenant_websocket_origins (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    origin text NOT NULL CHECK (
        char_length(origin) <= 300
        AND origin ~ '^https?://[a-z0-9.\[\]:-]+$'
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, origin)
);
