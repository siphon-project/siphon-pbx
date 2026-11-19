-- Recording calls another PBX sends us (SIPREC, RFC 7866): which organisations take them, and from where.
--
-- A recording session is attributed to the organisation whose SIP domain its Request-URI names, and is taken
-- only when that organisation has switched SIPREC on and the session comes from one of the networks listed
-- for it. **An empty list refuses every session**: recording a call and keeping its audio is storage and
-- liability an organisation has to ask for, so nobody can start it for them by knowing their domain.
--
-- `deployment_siprec` is the operator's say over who may change that: while
-- `organisations_may_manage_their_own` is false only the operator can switch an organisation's SIPREC on or
-- edit its networks, and an organisation sees its settings read only.
CREATE TABLE deployment_siprec (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    organisations_may_manage_their_own boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO deployment_siprec DEFAULT VALUES;

-- An organisation's switch. No row is the same as `enabled` false.
CREATE TABLE tenant_siprec (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    enabled boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- The networks a recording client of the organisation's may send from. One network once per organisation.
CREATE TABLE tenant_siprec_sources (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    network cidr NOT NULL,
    note text NOT NULL DEFAULT '' CHECK (char_length(note) <= 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, network)
);

CREATE INDEX tenant_siprec_sources_by_tenant ON tenant_siprec_sources (tenant_id);
