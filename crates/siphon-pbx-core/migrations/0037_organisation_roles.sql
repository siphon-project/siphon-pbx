-- Several users per organisation, each an administrator or a member, and the extensions a user holds.
--
-- Contracting, though it only adds: a release that knows nothing of roles treats every account as an
-- administrator, so a member signing in to one would reach everything the role exists to keep from them.
-- Every running instance must be at this schema or newer first, for the same reason as 0013.

-- Every account there is was an administrator, since the first-administrator invite was the only way to
-- make one. The default only exists for the backfill: it is dropped at once, so every insert from here on
-- has to say which role it makes and none gets one by omission.
ALTER TABLE users ADD COLUMN role text NOT NULL DEFAULT 'admin' CHECK (role IN ('admin', 'member'));
ALTER TABLE users ALTER COLUMN role DROP DEFAULT;

-- A one-time link an administrator makes to add somebody to the organisation, shown once to copy. Only a
-- hash of its token is kept. The first administrator still comes through tenant_invites, which the operator
-- issues; this is how an organisation adds the rest of its people itself.
CREATE TABLE user_invites (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    email text NOT NULL,
    role text NOT NULL CHECK (role IN ('admin', 'member')),
    token_hash bytea NOT NULL UNIQUE,
    issued_by uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    accepted_at timestamptz,
    CHECK (expires_at > created_at),
    -- The administrator who made it may be removed later; the invite stays theirs by history only.
    FOREIGN KEY (tenant_id, issued_by) REFERENCES users (tenant_id, id) ON DELETE SET NULL (issued_by)
);
-- One open invite per address in an organisation: making a new one for the same address replaces it.
CREATE UNIQUE INDEX user_invites_one_open ON user_invites (tenant_id, lower(email))
    WHERE accepted_at IS NULL;

-- Who holds an extension: at most one user, and a user may hold several. Removing the user leaves the
-- extension, its phone and its mailbox exactly as they were, held by nobody.
ALTER TABLE extensions ADD COLUMN user_id uuid;
ALTER TABLE extensions ADD CONSTRAINT extensions_holder
    FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE SET NULL (user_id);
CREATE INDEX extensions_user_id ON extensions (tenant_id, user_id) WHERE user_id IS NOT NULL;
