-- Signing in through an organisation's own identity provider (OpenID Connect, authorization code flow).
--
-- **One provider per organisation** (`identity_providers`, keyed by the organisation): the issuer, the
-- client the PBX is registered as, and which ways in the organisation allows. `methods` is an enum rather
-- than two booleans because every value it can hold leaves a way in: `password_and_passkey` (the way it
-- was before), `oidc` (the provider only) or `all`. Two booleans could say "neither", which the CHECK would
-- then have to forbid; the enum cannot say it. The client secret is sealed under the master key with this
-- table, column and the organisation bound to it, like every other secret, and is NULL for a public client
-- that relies on PKCE alone.
--
-- **Groups.** The provider's group claim (`groups_claim`, `groups` by default) is mapped on every sign-in:
-- a group named in `admin_groups` makes the person an administrator, and a row of
-- `identity_provider_group_mappings` puts them in a permission group. Both are bounded by what an
-- administrator wrote here, so the provider can grant nothing that was not mapped.
--
-- **What came from the provider is marked**, so the next sign-in can take it back without touching what an
-- administrator did by hand: `permission_group_members.from_identity_provider` and
-- `users.admin_from_identity_provider`. A membership or a role an administrator set stays false and is
-- never removed by a sign-in.
--
-- **A ceremony** (`oidc_sign_ins`) lasts from the redirect to the provider until the browser comes back.
-- The state is stored only as its SHA-256 and the nonce likewise (the ID token carries the nonce back, so
-- its hash is enough to compare), which means reading this table cannot complete anybody's sign-in. The
-- PKCE verifier has to be sent to the provider as it is, so it is stored sealed, bound to the row it is
-- in. It records the hostname the sign-in started on and is single use; how many wait at once is capped in
-- the application, as passkey ceremonies are.
--
-- **Users.** `oidc_issuer` and `oidc_subject` link an account to a person at the provider; the pair is
-- unique within an organisation. `password_hash` becomes NULL-able, for an account made by the provider
-- that has no password, and the CHECK keeps every account with at least one way in.
--
-- **CONTRACTING, and `compatible_from` therefore rises to 99.** The release before this reads
-- `users.password_hash` as a bare `String` in the password sign-in, in a password change and in the checks
-- that prove a password before a second factor or a passkey is added, which fails on NULL; once the
-- provider has made one account without a password, an older release cannot sign anybody in at all. And an
-- older release knows nothing of `methods`, so on an organisation that allows the provider only it would
-- go on accepting passwords and passkeys. Rolling back below 99 is a dump restore, not an image swap.
ALTER TABLE users ALTER COLUMN password_hash DROP NOT NULL;
ALTER TABLE users
    ADD COLUMN oidc_issuer text,
    ADD COLUMN oidc_subject text,
    ADD COLUMN admin_from_identity_provider boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT users_oidc_pair CHECK ((oidc_issuer IS NULL) = (oidc_subject IS NULL)),
    ADD CONSTRAINT users_a_way_in CHECK (password_hash IS NOT NULL OR oidc_subject IS NOT NULL);
CREATE UNIQUE INDEX users_tenant_oidc_key ON users (tenant_id, oidc_issuer, oidc_subject)
    WHERE oidc_subject IS NOT NULL;

CREATE TABLE identity_providers (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    issuer text NOT NULL CHECK (char_length(issuer) BETWEEN 9 AND 2000),
    client_id text NOT NULL CHECK (char_length(client_id) BETWEEN 1 AND 512),
    client_secret bytea,
    methods text NOT NULL DEFAULT 'all'
        CHECK (methods IN ('password_and_passkey', 'oidc', 'all')),
    auto_create_users boolean NOT NULL DEFAULT false,
    groups_claim text NOT NULL DEFAULT 'groups' CHECK (char_length(groups_claim) BETWEEN 1 AND 200),
    admin_groups text[] NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE identity_provider_group_mappings (
    tenant_id uuid NOT NULL REFERENCES identity_providers (tenant_id) ON DELETE CASCADE,
    idp_group text NOT NULL CHECK (char_length(idp_group) BETWEEN 1 AND 255),
    group_id uuid NOT NULL,
    PRIMARY KEY (tenant_id, idp_group, group_id),
    FOREIGN KEY (tenant_id, group_id) REFERENCES permission_groups (tenant_id, id) ON DELETE CASCADE
);

ALTER TABLE permission_group_members
    ADD COLUMN from_identity_provider boolean NOT NULL DEFAULT false;

CREATE TABLE oidc_sign_ins (
    state_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    hostname text NOT NULL,
    nonce_hash bytea NOT NULL,
    code_verifier bytea NOT NULL,
    return_path text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX oidc_sign_ins_tenant ON oidc_sign_ins (tenant_id);
CREATE INDEX oidc_sign_ins_expires_at ON oidc_sign_ins (expires_at);
