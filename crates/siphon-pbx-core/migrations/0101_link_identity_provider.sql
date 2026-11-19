-- Linking a signed-in person to the organisation's identity provider, and the ceremony it takes.
--
-- A link is an OpenID Connect ceremony like a sign-in, started by somebody who is already signed in:
-- `oidc_sign_ins.link_user_id` records who started it (NULL for an ordinary sign-in). The provider's
-- redirect back is cross-site, so the SameSite=Strict session cookie does not come with it and the
-- callback cannot tell who is finishing. It therefore verifies the ID token and parks the result in
-- `oidc_link_completions`, keyed by the ceremony's state hash and bound to the user who started it; a second,
-- same-site request carrying the session cookie then completes it, and only the user it is bound to
-- can. A completion nobody finishes expires with the ceremony.
--
-- EXPANDING: a nullable column and a new table. A release before this ignores both; the one case it would
-- mishandle is a link ceremony still waiting when it takes over (at most ten minutes), which it would
-- treat as a sign-in. `compatible_from` stays at 99.
ALTER TABLE oidc_sign_ins
    ADD COLUMN link_user_id uuid REFERENCES users (id) ON DELETE CASCADE;

CREATE TABLE oidc_link_completions (
    state_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    user_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    issuer text NOT NULL,
    subject text NOT NULL,
    return_path text NOT NULL,
    expires_at timestamptz NOT NULL
);
CREATE INDEX oidc_link_completions_expires_at ON oidc_link_completions (expires_at);
