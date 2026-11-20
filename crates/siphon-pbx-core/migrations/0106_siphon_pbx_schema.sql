-- Every siphon-pbx table, view and sequence moves out of `public` into the schema `siphon_pbx`, so the
-- database can be shared with other applications on a managed Postgres: nothing of ours is left in a
-- schema anyone else creates in, and nothing of anyone else's is reached by a name of ours.
--
-- **Which databases this moves anything in.** Only one whose bookkeeping is still in `public`, which is how
-- the runner (migrate.rs) tells a database an earlier release migrated from one it is making now. A new
-- database is made in `siphon_pbx` from the first migration on, so there is nothing here for it to move,
-- and a `tenants` or `users` table another application keeps in `public` is never touched. The test for
-- that is the first condition below: the runner has already made `siphon_pbx.schema_migrations` in a new
-- database, and has not in one it is upgrading.
--
-- **What moves.** The tables below, with their indexes, constraints and the sequences their identity
-- columns own (a table's SET SCHEMA takes those along), the `sip_credentials` view with its grant to
-- `siphon_sip_auth`, the migration bookkeeping, and every capture partition, which is a table of its own
-- that the parent's move does not carry. This is metadata only: no row is rewritten. Nothing here made a
-- function, a type or an extension, so there is nothing else to move; `plpgsql` is the server's.
--
-- **What stays behind in `public`, on purpose.** A view `schema_migrations` over the moved bookkeeping. A
-- release before this one looks its bookkeeping up by the bare name, finds none in a search path without
-- `siphon_pbx`, and would conclude the database is empty and create every table again, in `public`, next
-- to the real ones. Through the view it finds the rows, sees this migration's `compatible_from` above
-- what it knows, and refuses to start, which is the whole point of that column. It is read-only for
-- every purpose it has, and it is never made in a database that did not have the table there before.
--
-- `siphon_sip_auth` is given USAGE on the schema, the one thing it needs to read the view by its
-- qualified name.
--
-- Contracting: a release before this one looks for its tables in `public`, so every running instance
-- must be at this schema or newer first.
CREATE SCHEMA IF NOT EXISTS siphon_pbx;

DO $$
DECLARE
    tables text[] := ARRAY[
        'ai_models', 'ai_providers', 'ai_voices', 'announcement_endpoints', 'api_tokens',
        'audit_log', 'brand_assets', 'branding', 'call_legs', 'call_recordings',
        'call_transcripts', 'calls', 'capture_claims', 'capture_packets', 'cluster_leader',
        'credential_changes', 'credential_generation', 'deployment_announcement_endpoint',
        'deployment_recording_delivery', 'deployment_transfer_policy', 'deployment_voice_bot',
        'extension_credentials', 'extension_provisioning_tokens', 'extension_registrations',
        'extensions', 'feature_codes', 'flow_catch_all', 'flow_number_ranges', 'flow_numbers',
        'flow_versions', 'flows', 'geo_rules', 'identity_provider_group_mappings',
        'identity_providers', 'ims_lines', 'ims_registrations', 'instances', 'mail_transports',
        'mailbox_members', 'mailboxes', 'message_waiting_subscriptions',
        'oidc_link_completions', 'oidc_sign_ins', 'operator_invites',
        'operator_passkey_ceremonies', 'operator_passkeys', 'operator_pending_sign_ins',
        'operator_recovery_codes', 'operator_second_factors', 'operator_sessions',
        'operator_tokens', 'operator_view_links', 'operator_view_sessions', 'operators',
        'organisation_numbers', 'passkey_ceremonies', 'passkeys', 'pending_sign_ins',
        'permission_group_members', 'permission_groups', 'prompts', 'proxy_address_rules',
        'proxy_rate_limit', 'proxy_wildcard_certificate', 'queues', 'recording_upload_outbox',
        'recovery_codes', 'schedules', 'second_factors', 'sessions', 'teams_lines',
        'tenant_access_rules', 'tenant_hostnames', 'tenant_invites',
        'tenant_recording_delivery', 'tenants', 'toggles', 'transcribers',
        'transcription_sessions', 'transfer_destinations', 'trunk_registrations',
        'trunk_source_networks', 'trunks', 'user_invites', 'users', 'voice_bots',
        'voicemail_email_outbox', 'voicemail_messages'
    ];
    table_name text;
    partition_name text;
BEGIN
    IF to_regclass('siphon_pbx.schema_migrations') IS NOT NULL
       OR to_regclass('public.schema_migrations') IS NULL THEN
        RETURN;
    END IF;
    -- The partitions first: they are found through the parent, which has to still be in `public`.
    FOR partition_name IN
        SELECT child.relname
        FROM pg_inherits
        JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
        JOIN pg_class child ON child.oid = pg_inherits.inhrelid
        WHERE parent.oid = to_regclass('public.capture_packets')
    LOOP
        EXECUTE format('ALTER TABLE public.%I SET SCHEMA siphon_pbx', partition_name);
    END LOOP;
    FOREACH table_name IN ARRAY tables LOOP
        IF to_regclass(format('public.%I', table_name)) IS NOT NULL THEN
            EXECUTE format('ALTER TABLE public.%I SET SCHEMA siphon_pbx', table_name);
        END IF;
    END LOOP;
    IF to_regclass('public.sip_credentials') IS NOT NULL THEN
        ALTER VIEW public.sip_credentials SET SCHEMA siphon_pbx;
    END IF;
    ALTER TABLE public.schema_migrations SET SCHEMA siphon_pbx;
    CREATE VIEW public.schema_migrations AS
        SELECT version, name, compatible_from, applied_at FROM siphon_pbx.schema_migrations;
END
$$;

GRANT USAGE ON SCHEMA siphon_pbx TO siphon_sip_auth;
