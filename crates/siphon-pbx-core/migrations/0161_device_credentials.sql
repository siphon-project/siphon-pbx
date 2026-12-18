-- Several SIP credentials per extension, one per device, each with an optional expiry.
--
-- Until now an extension had exactly one credential (`extension_credentials`, username = the number), so a
-- second sign-in replaced the first device's password, and one lost device could not be revoked alone. A
-- device credential is a row here with a username of its own, `<number>-<suffix>`. Extension numbers are
-- digits, so that can never be another extension's number, and it is unique per realm. The main credential
-- is unchanged and keeps its row and its username.
--
-- siphon-sip reads both through `sip_credentials`, which gains two columns after the four it had: `identity`,
-- the extension number the credential belongs to (`auth.database.identity_column`, so
-- `registrar.enforce_auth_aor_match` compares the AoR to the number and not to the device's username), and
-- `expires_at` (`auth.database.expires_column`: siphon-sip refuses the credential at and after it, cached or
-- not). The main credential has no expiry. CREATE OR REPLACE VIEW keeps the grant to siphon_sip_auth, and a
-- release before this one selects only the first four columns, which are as they were.
--
-- A device row records who issued it, so that when it expires, with nobody acting, the audit entry still
-- names an account (the audit log has no kind of actor for the system itself, and adding one would
-- contract it).
--
-- credential_changes.drops_credential_bindings marks a change that also removes the bindings the credential
-- registered (a device revoked or expired), by its digest username, which every node asks its own siphon-sip
-- to do. extension_registrations.auth_username keeps which credential registered a binding, so the page can
-- say which device is registered.
--
-- Expanding: a new table, two columns with defaults or nullable, and a view of the same first four columns.
CREATE TABLE extension_device_credentials (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL,
    number text NOT NULL,
    username text NOT NULL,
    label text CHECK (label IS NULL OR (length(label) BETWEEN 1 AND 64)),
    realm text NOT NULL,
    ha1_md5 text NOT NULL CHECK (ha1_md5 ~ '^[0-9a-f]{32}$'),
    ha1_sha256 text NOT NULL CHECK (ha1_sha256 ~ '^[0-9a-f]{64}$'),
    issued_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz,
    issued_by_kind text NOT NULL CHECK (issued_by_kind IN ('user', 'operator')),
    issued_by_id uuid NOT NULL,
    issued_by_name text NOT NULL,
    UNIQUE (realm, username),
    FOREIGN KEY (tenant_id, number) REFERENCES extensions (tenant_id, number) ON DELETE CASCADE
);
CREATE INDEX extension_device_credentials_by_extension
    ON extension_device_credentials (tenant_id, number);
CREATE INDEX extension_device_credentials_by_expiry
    ON extension_device_credentials (expires_at) WHERE expires_at IS NOT NULL;

ALTER TABLE credential_changes ADD COLUMN drops_credential_bindings boolean NOT NULL DEFAULT false;
-- IF NOT EXISTS: a test reads the directory on an older schema and stands this column in first.
ALTER TABLE extension_registrations ADD COLUMN IF NOT EXISTS auth_username text;

CREATE OR REPLACE VIEW sip_credentials AS
    SELECT extension_credentials.number AS username,
           extension_credentials.realm,
           extension_credentials.ha1_md5,
           extension_credentials.ha1_sha256,
           extension_credentials.number AS identity,
           NULL::timestamptz AS expires_at
    FROM extension_credentials
    JOIN tenants ON tenants.id = extension_credentials.tenant_id
    JOIN extensions ON extensions.tenant_id = extension_credentials.tenant_id
                   AND extensions.number = extension_credentials.number
    WHERE extension_credentials.realm = tenants.sip_domain
      AND extensions.registration_allowed
    UNION ALL
    SELECT extension_device_credentials.username,
           extension_device_credentials.realm,
           extension_device_credentials.ha1_md5,
           extension_device_credentials.ha1_sha256,
           extension_device_credentials.number AS identity,
           extension_device_credentials.expires_at
    FROM extension_device_credentials
    JOIN tenants ON tenants.id = extension_device_credentials.tenant_id
    JOIN extensions ON extensions.tenant_id = extension_device_credentials.tenant_id
                   AND extensions.number = extension_device_credentials.number
    WHERE extension_device_credentials.realm = tenants.sip_domain
      AND extensions.registration_allowed;
