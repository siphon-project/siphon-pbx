-- Microsoft Teams Direct Routing: the subdomain an organisation is known to Teams by, and the extensions
-- that ring a Teams user.
--
-- The deployment is one Direct Routing SBC with one FQDN (the carrier trunk Microsoft probes with OPTIONS),
-- and each organisation is a derived trunk under it, `<label>.<base>`. Microsoft finds the customer tenant
-- by the FQDN in the Contact header of the SBC's INVITE, and names the derived trunk in what it sends us, so
-- that FQDN is how a call from Teams is told to be this organisation's and not another's.
--
-- **`tenants.teams_label` is unique across the deployment, and the operator sets it.** It has to be in DNS
-- and covered by the SBC certificate (`*.<base>`), neither of which an organisation controls, and two
-- organisations holding one label would leave a call from Teams with two organisations to choose between.
-- A single DNS label, written lower-case: letters, digits and hyphens, 1 to 63 of them, neither starting nor
-- ending with a hyphen (RFC 1035 section 2.3.1, as RFC 1123 relaxed it to allow a leading digit). The
-- CHECK says the same as `teams::check_label`, so neither can be bypassed through the other.
--
-- **`teams_lines.number` is unique within an organisation, not across the deployment, deliberately.** It is
-- the E.164 number of a Teams user, which is how Teams names the user on a call in either direction. Unlike
-- an IMS public identity (migration 0053), it is never the first thing looked up: a call from Teams has
-- already been placed in an organisation by its derived-trunk FQDN before any number is read, so a number
-- only has to be unambiguous inside that organisation. That is also why the organisation's own administrator
-- may bind it: a number they claim can only ever reach their own extensions.
--
-- Expanding: one nullable column and one new table, neither of which an older release reads. An older
-- release simply serves no Teams call. `compatible_from` is 62, carried from migration 0062, which is
-- contracting: no release older than 62 may run against this schema whatever this migration adds.
ALTER TABLE tenants ADD COLUMN teams_label text;
ALTER TABLE tenants ADD CONSTRAINT tenants_teams_label_key UNIQUE (teams_label);
ALTER TABLE tenants ADD CONSTRAINT tenants_teams_label_is_a_dns_label
    CHECK (teams_label ~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$');

CREATE TABLE teams_lines (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    extension_number text NOT NULL,
    -- The Teams user's E.164 number, `+` and digits, as `teams::check_number` writes it.
    number text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- One Teams user per extension: ringing the extension rings that user in Teams.
    PRIMARY KEY (tenant_id, extension_number),
    -- CASCADE: an extension that is deleted takes its binding with it. The Teams user is untouched.
    FOREIGN KEY (tenant_id, extension_number) REFERENCES extensions (tenant_id, number) ON DELETE CASCADE,
    CONSTRAINT teams_lines_number_key UNIQUE (tenant_id, number),
    CONSTRAINT teams_lines_number_is_e164 CHECK (number ~ '^\+[1-9][0-9]{1,14}$')
);

COMMENT ON TABLE teams_lines IS
    'An extension that rings a Microsoft Teams user: calling the extension rings the user in Teams, and a '
    'call the user places from Teams is this extension''s.';
