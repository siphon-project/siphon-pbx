-- SIP credentials for extensions. A phone registers with a username (its extension's number), a realm
-- (its organisation's SIP domain) and a password siphon-pbx generates and shows once. Only the HA1 of
-- each digest algorithm is kept, so reading them does not hand out a password.
--
-- siphon-sip reads them through the sip_credentials view, with the query its database credential
-- backend is configured with,
--   SELECT ha1_md5, ha1_sha256 FROM sip_credentials WHERE username = $1 AND realm = $2
-- as the siphon_sip_auth role, which can read that view and nothing else. Creating the role needs the
-- CREATEROLE privilege. A role belongs to the whole Postgres server, so it is created only if missing.
--
-- Edited after it shipped, and only in how it creates the role (below): a database that applied it
-- already is unaffected, and on one that applies it now the effect is the same.
--
-- Expanding: it only adds a column, a table, a view and a role.

-- The realm of an organisation's phones: one organisation per SIP domain, in the same normalised form
-- as a hostname (hostnames.rs).
ALTER TABLE tenants ADD COLUMN sip_domain text UNIQUE CHECK (
    length(sip_domain) <= 253
    AND sip_domain ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$'
    AND sip_domain !~ '(^|\.)[0-9]+$'
);

-- One credential per extension. realm is the SIP domain its digests were made for: they only work
-- while that is still the organisation's.
CREATE TABLE extension_credentials (
    tenant_id uuid NOT NULL,
    number text NOT NULL,
    realm text NOT NULL,
    ha1_md5 text NOT NULL CHECK (ha1_md5 ~ '^[0-9a-f]{32}$'),
    ha1_sha256 text NOT NULL CHECK (ha1_sha256 ~ '^[0-9a-f]{64}$'),
    rotated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, number),
    FOREIGN KEY (tenant_id, number) REFERENCES extensions (tenant_id, number) ON DELETE CASCADE
);

-- What siphon-sip reads. A username and a realm name at most one row: numbers are unique within an
-- organisation, and SIP domains across organisations.
CREATE VIEW sip_credentials AS
    SELECT extension_credentials.number AS username,
           extension_credentials.realm,
           extension_credentials.ha1_md5,
           extension_credentials.ha1_sha256
    FROM extension_credentials
    JOIN tenants ON tenants.id = extension_credentials.tenant_id
    WHERE extension_credentials.realm = tenants.sip_domain;

-- Two databases on one server migrating at once can both find the role missing; the second to create
-- it is told it exists, which is what was wanted. A role that exists already is not created again, so a
-- runtime role without CREATEROLE migrates once `siphon-pbx init-database` has made it: Postgres checks
-- the privilege before it checks whether the role exists, so a bare CREATE would be refused regardless.
DO $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'siphon_sip_auth') THEN
        CREATE ROLE siphon_sip_auth NOLOGIN;
    END IF;
EXCEPTION
    WHEN duplicate_object OR unique_violation THEN NULL;
END
$$;
GRANT SELECT ON sip_credentials TO siphon_sip_auth;
