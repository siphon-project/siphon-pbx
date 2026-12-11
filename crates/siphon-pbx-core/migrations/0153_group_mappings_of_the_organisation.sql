-- An organisation's group mappings become the organisation's rather than its identity provider's: the same
-- table and rows, read by the identity-provider sign-in as before and now by sign-in through a trusted
-- reverse proxy too, which maps the groups the proxy names through the same rows. A deployment signed in to
-- by a trusted proxy has no identity provider, so a mapping that needed one could not exist there.
--
-- So the foreign key to `identity_providers` is replaced by one to `tenants`. Removing the identity provider
-- no longer takes the mappings with it; removing the organisation still does.
--
-- **Expanding.** The release before this reads and writes the same columns, and its provider save still
-- replaces the organisation's mappings as a whole. Its provider removal leaves the mappings behind where it
-- used to cascade, which it never reads without a provider. `compatible_from` stays 152.
ALTER TABLE identity_provider_group_mappings
    DROP CONSTRAINT identity_provider_group_mappings_tenant_id_fkey,
    ADD CONSTRAINT identity_provider_group_mappings_tenant_id_fkey
        FOREIGN KEY (tenant_id) REFERENCES tenants (id) ON DELETE CASCADE;
