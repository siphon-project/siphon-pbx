-- Live SIP registration state: which extensions' phones are currently registered, and whether each
-- registering trunk's outbound registration to its carrier is up. siphon-sip's registrar is the
-- authority; its REGISTER script pushes every change here over the http extension, because the
-- control plane does not surface registrations to a control app yet (upstream P5). State is live, not
-- configuration: a binding counts as registered only while it has not lapsed, and both tables drain
-- as bindings expire or deregister.
--
-- Expanding: it only adds two tables; a release that knows nothing of them shows no registration
-- state and phones and trunks register exactly as before.

-- One contact binding of an extension's address-of-record. A phone may register more than one, so the
-- extension is registered while any of its bindings has not lapsed. Keyed by the tenant and number
-- rather than a foreign key to extensions, so a push for a number that is momentarily unknown (a race
-- with a deletion) is stored and simply not shown, never rejected.
CREATE TABLE extension_registrations (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    -- The user part of the AoR: the extension number its credential authenticates as.
    number text NOT NULL,
    -- One Contact binding of that AoR.
    contact text NOT NULL,
    -- Where the REGISTER really came from, as the registrar recorded it (a SIP URI), or null.
    source text,
    -- When the binding lapses unless refreshed; it counts as registered only while this is in the future.
    expires_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, number, contact)
);

-- Reading an organisation's live registrations, and pruning the lapsed ones, both go by expiry.
CREATE INDEX extension_registrations_expiry ON extension_registrations (expires_at);

-- One row per registering trunk: the last state siphon-sip reported for its outbound registration to
-- the carrier. Deleting the trunk clears it.
CREATE TABLE trunk_registrations (
    tenant_id uuid NOT NULL,
    trunk_id uuid NOT NULL,
    state text NOT NULL CHECK (state IN ('registered', 'failed', 'deregistered')),
    -- When the registration lapses unless refreshed, while it is registered; null otherwise.
    expires_at timestamptz,
    -- How many attempts have failed in a row, and the last failure's SIP status when it failed.
    failure_count integer NOT NULL DEFAULT 0,
    status_code integer,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, trunk_id),
    FOREIGN KEY (tenant_id, trunk_id) REFERENCES trunks (tenant_id, id) ON DELETE CASCADE
);
