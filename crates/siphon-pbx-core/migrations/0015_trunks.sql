-- Trunks: the SIP connections an organisation's calls come in and go out through. A trunk knows
-- siphon-pbx either by the addresses it sends from (ip) or by a username and password (digest), and
-- a digest trunk may have siphon-pbx register with it. Its password is sealed (seal.rs) with the
-- table, the column and the trunk's id bound to it, so this table alone opens nothing.
--
-- The source networks decide which trunk, and so which organisation, an incoming call from an
-- address belongs to, so no two of them overlap anywhere on the system.
--
-- Expanding: it only adds two tables.

CREATE TABLE trunks (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL,
    direction text NOT NULL CHECK (direction IN ('inbound', 'outbound', 'both')),
    -- A DNS name in the form hostnames.rs keeps it, an IPv4 address in dotted decimal, or an IPv6
    -- address in brackets.
    host text NOT NULL CHECK (
        length(host) <= 253
        AND (
            (host ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$'
             AND host !~ '(^|\.)[0-9]+$')
            OR host ~ '^((25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9]?[0-9])$'
            OR host ~ '^\[[0-9a-f:.]{2,45}\]$'
        )
    ),
    port integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
    transport text NOT NULL CHECK (transport IN ('udp', 'tcp', 'tls')),
    authentication text NOT NULL CHECK (authentication IN ('ip', 'digest')),
    -- Sent quoted in the Authorization header, not in a URI, so a login such as user@domain is a
    -- username: printable ASCII without whitespace, a double quote or a backslash. Neither it nor the
    -- realm holds ${, which siphon-sip expands in the configuration trunks are rendered into.
    username text CHECK (
        length(username) <= 128
        AND username ~ '^[\x21-\x7e]+$'
        AND username !~ '["\\]'
        AND position('${' in username) = 0
    ),
    -- Sealed, never the password itself.
    password bytea,
    -- Printable ASCII but a double quote or a backslash, as a digest challenge quotes it.
    realm text CHECK (
        length(realm) <= 253
        AND realm ~ '^[\x20-\x7e]+$'
        AND realm !~ '["\\]'
        AND position('${' in realm) = 0
    ),
    registers boolean NOT NULL DEFAULT false,
    registration_interval integer NOT NULL DEFAULT 3600
        CHECK (registration_interval BETWEEN 60 AND 86400),
    -- The user part of the Contact siphon-pbx registers, so a call sent to it finds its trunk.
    contact_user text NOT NULL UNIQUE DEFAULT replace(gen_random_uuid()::text, '-', '')
        CHECK (contact_user ~ '^[0-9a-f]{32}$'),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name),
    UNIQUE (tenant_id, id),
    CONSTRAINT trunks_digest_has_credentials
        CHECK (authentication <> 'digest' OR (username IS NOT NULL AND password IS NOT NULL)),
    CONSTRAINT trunks_ip_has_no_credentials
        CHECK (authentication <> 'ip' OR (username IS NULL AND password IS NULL AND realm IS NULL)),
    CONSTRAINT trunks_registering_needs_digest
        CHECK (NOT registers OR authentication = 'digest')
);

-- The networks a trunk's calls come from. An IPv4 network is written as IPv4: the IPv4-mapped IPv6
-- range would otherwise let one address sit in two networks that do not overlap as written. None is
-- wider than a /16 for IPv4 or a /32 for IPv6, since one organisation holding a wider network would
-- keep every other out of it.
CREATE TABLE trunk_source_networks (
    tenant_id uuid NOT NULL,
    trunk_id uuid NOT NULL,
    network cidr NOT NULL CHECK (
        NOT (family(network) = 6 AND network && '::ffff:0:0/96'::cidr)
        AND masklen(network) >= CASE family(network) WHEN 4 THEN 16 ELSE 32 END
    ),
    PRIMARY KEY (tenant_id, trunk_id, network),
    FOREIGN KEY (tenant_id, trunk_id) REFERENCES trunks (tenant_id, id) ON DELETE CASCADE,
    CONSTRAINT trunk_source_networks_exclusive EXCLUDE USING gist (network inet_ops WITH &&)
);
