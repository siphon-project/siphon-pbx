-- Several operators: an operator invites another by a one-time link, shown once, which the invited
-- person opens at the operator address to create their own account.
--
-- Expanding: it only adds a table and an index. A release before it issues no invite and reads none,
-- and it never removes an operator, so nothing it does is affected.

-- Only a hash of the token is kept. An invite works once and before it expires, and one address has at
-- most one open invite: issuing another voids the earlier one. It goes with the operator who issued it,
-- so removing an operator withdraws every link they handed out that has not been used yet.
CREATE TABLE operator_invites (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    token_hash bytea NOT NULL UNIQUE,
    email text NOT NULL,
    issued_by uuid NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    accepted_at timestamptz,
    CHECK (expires_at > created_at)
);
CREATE UNIQUE INDEX operator_invites_one_open ON operator_invites (lower(email)) WHERE accepted_at IS NULL;
CREATE INDEX operator_invites_issued_by ON operator_invites (issued_by);
