-- Several organisations on one siphon-pbx: the operators who run the system, the hostnames each
-- organisation answers on, and the invites that bring in an organisation's first administrator.
--
-- Expanding: it only adds tables and an index, so a release before it keeps working. The index that
-- keeps e-mail addresses unique across every organisation stays for now; dropping it is a later,
-- contracting migration.

-- Operators run the system: they create organisations and give them hostnames. An operator is not a
-- member of any organisation, and an operator's session is never a user's.
CREATE TABLE operators (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    email text NOT NULL,
    name text NOT NULL,
    -- PBKDF2-HMAC-SHA256, in the same self-describing form as users.password_hash.
    password_hash text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX operators_email_key ON operators (lower(email));

-- Only a hash of the session token is stored, as for users' sessions.
CREATE TABLE operator_sessions (
    token_hash bytea PRIMARY KEY,
    operator_id uuid NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX operator_sessions_expires_at ON operator_sessions (expires_at);

-- The hostnames an organisation's web UI and API answer on, one organisation per hostname. Stored in
-- the one form siphon-pbx compares them in (hostnames.rs): lower case, no trailing dot, and a DNS
-- name rather than an IP address.
CREATE TABLE tenant_hostnames (
    hostname text PRIMARY KEY CHECK (
        length(hostname) <= 253
        AND hostname ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)*$'
        AND hostname !~ '(^|\.)[0-9]+$'
    ),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX tenant_hostnames_tenant_id ON tenant_hostnames (tenant_id);

-- An invite for an organisation's first administrator. Only a hash of its token is kept. It works
-- once and before it expires, and an organisation has at most one open invite at a time.
CREATE TABLE tenant_invites (
    token_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    email text NOT NULL,
    issued_by uuid REFERENCES operators (id) ON DELETE SET NULL,
    issued_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    accepted_at timestamptz,
    CHECK (expires_at > issued_at)
);
CREATE UNIQUE INDEX tenant_invites_one_open ON tenant_invites (tenant_id) WHERE accepted_at IS NULL;

-- E-mail addresses unique within an organisation.
CREATE UNIQUE INDEX users_tenant_email_key ON users (tenant_id, lower(email));
