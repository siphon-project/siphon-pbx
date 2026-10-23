-- Which addresses may use an organisation's web interface: its administrator's own allow and deny rules.
--
-- A rule belongs to one organisation and is checked only once a request has already been resolved to that
-- organisation by the hostname it was sent to, so it can refuse that organisation's own traffic and nobody
-- else's. It is never rendered into the reverse proxy's configuration or into siphon-sip's machine-wide
-- security settings: one organisation's data reaching state every organisation shares is how one could
-- shut another out.
--
-- A deny rule wins over an allow rule. Allow rules, when there are any, name the only networks that may
-- use the organisation; with none, every address may. Both are decided in Rust (`access_rules::decide`).
--
-- Expanding: a new table an older release neither reads nor writes, so such a release simply enforces no
-- rules. It carries 67 from the contracting migration 67.
CREATE TABLE tenant_access_rules (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    action text NOT NULL CHECK (action IN ('allow', 'deny')),
    network cidr NOT NULL,
    note text NOT NULL DEFAULT '' CHECK (length(note) <= 200),
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, action, network)
);
