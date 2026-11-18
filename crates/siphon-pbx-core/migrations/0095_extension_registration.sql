-- Whether an extension's phone may register. Off, siphon-sip finds no credential for it, so its REGISTER is
-- refused, and nothing is rung or accepted for it: a desk phone retired, an account suspended, an extension
-- that exists only to be a forward target. The credential itself stays, so switching registration back on
-- restores the phone with the password it already has.
--
-- sip_credentials is redefined with the same four columns, so a release before this one reads it as before
-- (and, having no way to switch registration off, never has a row it would not return). CREATE OR REPLACE
-- keeps the grant to siphon_sip_auth.
--
-- credential_changes.drops_registration marks a change that is not only a cached hash gone stale: the
-- extension's registration was switched off, so each node also removes the bindings its own siphon-sip
-- holds for it. A release before this one records no such change, which only means it never switches
-- registration off.
--
-- Expanding: two columns with defaults, and a view of unchanged shape. `compatible_from` stays at the
-- previous migration's value.
ALTER TABLE extensions ADD COLUMN registration_allowed boolean NOT NULL DEFAULT true;
ALTER TABLE credential_changes ADD COLUMN drops_registration boolean NOT NULL DEFAULT false;

CREATE OR REPLACE VIEW sip_credentials AS
    SELECT extension_credentials.number AS username,
           extension_credentials.realm,
           extension_credentials.ha1_md5,
           extension_credentials.ha1_sha256
    FROM extension_credentials
    JOIN tenants ON tenants.id = extension_credentials.tenant_id
    JOIN extensions ON extensions.tenant_id = extension_credentials.tenant_id
                   AND extensions.number = extension_credentials.number
    WHERE extension_credentials.realm = tenants.sip_domain
      AND extensions.registration_allowed;
