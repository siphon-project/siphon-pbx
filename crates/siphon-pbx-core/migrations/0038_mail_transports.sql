-- The SMTP server mail leaves through: one the operator sets for the whole instance, and one an
-- organisation may set to override it (its own sender domain, so its SPF and DKIM hold).
--
-- One row per scope. The instance default is the row with no organisation, and there is at most one;
-- an organisation has at most one of its own. What a message leaves through is the organisation's row
-- if it has one, the instance default otherwise, and neither is an error the sender is told about,
-- never a message silently dropped.
--
-- The password is sealed (seal.rs) with the table, the column and the row's id bound to it, so this
-- table alone opens nothing, and it is write-only: it goes in and never comes back out.
--
-- Expanding: it only adds one table, so a release that knows nothing of it keeps running and sends no
-- mail, which is what every release before it did.

CREATE TABLE mail_transports (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    -- The organisation whose override this is; null for the instance default.
    tenant_id uuid REFERENCES tenants (id) ON DELETE CASCADE,
    -- A host name or an IP address, written out; brackets are not stored.
    host text NOT NULL CHECK (
        length(host) BETWEEN 1 AND 253 AND host ~ '^[A-Za-z0-9.:_-]+$'
    ),
    port integer NOT NULL CHECK (port BETWEEN 1 AND 65535),
    -- How the connection is protected: STARTTLS, which is required and never merely attempted, TLS from
    -- the first byte, or none at all.
    security text NOT NULL CHECK (security IN ('starttls', 'tls', 'plain')),
    username text CHECK (length(username) BETWEEN 1 AND 256),
    -- Sealed, never the password itself.
    password bytea,
    from_address text NOT NULL CHECK (
        length(from_address) <= 254 AND from_address ~ '^[^@[:space:]]+@[^@[:space:]]+$'
    ),
    from_name text CHECK (length(from_name) BETWEEN 1 AND 128),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    -- A user name without a password, or a password without a user name, authenticates nothing.
    CONSTRAINT mail_transports_credentials_together CHECK ((username IS NULL) = (password IS NULL)),
    -- A password, a voicemail or an invite link in clear text across a network would be worse than no
    -- mail at all. A connection with no protection is allowed only to a loopback address written out,
    -- which is the shape of a relay running beside the PBX on the same host. The same rule lives in
    -- Rust, where the address is parsed; it is here as well so a row written by anything else is still
    -- refused.
    CONSTRAINT mail_transports_plain_is_loopback CHECK (
        security <> 'plain' OR host ~ '^(127\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}|::1)$'
    )
);

-- At most one instance default, and at most one override per organisation.
CREATE UNIQUE INDEX mail_transports_one_instance_default ON mail_transports ((tenant_id IS NULL))
    WHERE tenant_id IS NULL;
CREATE UNIQUE INDEX mail_transports_one_per_organisation ON mail_transports (tenant_id)
    WHERE tenant_id IS NOT NULL;
