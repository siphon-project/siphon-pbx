-- The audit log: every change to how the system or an organisation is set up, who made it and when.
-- An entry is written in the same transaction as its change, so a refused change leaves no entry and
-- every entry describes a change that happened.
--
-- Expanding: it only adds a table.

CREATE TABLE audit_log (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- The organisation the change belongs to; NULL for a change to the system itself.
    tenant_id uuid REFERENCES tenants (id) ON DELETE CASCADE,
    at timestamptz NOT NULL DEFAULT now(),
    actor_kind text NOT NULL CHECK (actor_kind IN ('user', 'operator')),
    -- Not a foreign key, and the name as it was then: an entry outlives the account that made it.
    actor_id uuid NOT NULL,
    actor_name text NOT NULL,
    -- What happened (organisation.created, hostname.added, ...) and to what.
    action text NOT NULL,
    subject text NOT NULL
);
CREATE INDEX audit_log_tenant ON audit_log (tenant_id, id DESC);
