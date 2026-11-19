-- Each way to sign in is its own switch: a password, a passkey, the organisation's identity provider.
--
-- `identity_providers.methods` was one of three fixed choices (`password_and_passkey`, `oidc`, `all`), which
-- could not say a passkey and the provider with no password. It becomes three booleans, read from the old
-- choice so nobody's way in changes: passwords and passkeys were allowed together unless the provider only
-- was chosen, and the provider unless passwords and passkeys only was. The CHECK keeps at least one on, which
-- is what the enum guaranteed by having no value for none.
--
-- **CONTRACTING, and `compatible_from` therefore rises to 100.** The release before this selects `methods`,
-- which is dropped, and could not represent a combination such as the provider and a passkey with no
-- password: kept in step, it would still accept the password an administrator switched off. Rolling back
-- below 100 is a dump restore, not an image swap.
ALTER TABLE identity_providers
    ADD COLUMN allow_password boolean NOT NULL DEFAULT true,
    ADD COLUMN allow_passkey boolean NOT NULL DEFAULT true,
    ADD COLUMN allow_oidc boolean NOT NULL DEFAULT true;
UPDATE identity_providers
SET allow_password = methods <> 'oidc',
    allow_passkey = methods <> 'oidc',
    allow_oidc = methods <> 'password_and_passkey';
ALTER TABLE identity_providers
    DROP COLUMN methods,
    ADD CONSTRAINT identity_providers_a_way_in CHECK (allow_password OR allow_passkey OR allow_oidc);
