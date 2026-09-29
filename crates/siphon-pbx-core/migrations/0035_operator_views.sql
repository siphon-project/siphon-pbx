-- An operator entering an organisation and acting as it: a one-time link the operator opens on the
-- organisation's hostname, and the short-lived session it is exchanged for there.
--
-- Expanding: it only adds tables and indexes, so a release before it keeps working. What an operator
-- changes inside such a session is recorded in the organisation's own audit_log with
-- actor_kind = 'operator' and the operator's own id and name, which migration 0009 already allows, so
-- nothing here touches that table.
--
-- Both a link and a session are tied to the operator session they were made in: only a hash of each
-- token is kept, as for every other session, and the foreign key cascades, so signing out or a password
-- reset (which ends every session of the account) takes them with it. A password change keeps the session
-- it was made in, so a session opened from that one survives it, deliberately. Either way an operator
-- cannot leave a session inside someone else's organisation behind them.

-- A one-time link, made at the operator address and opened once on the organisation's hostname, where
-- it is exchanged for a session. It works once and before it expires.
CREATE TABLE operator_view_links (
    token_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    operator_session_hash bytea NOT NULL REFERENCES operator_sessions (token_hash) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX operator_view_links_expires_at ON operator_view_links (expires_at);

-- A live session inside an organisation, held in its own cookie on that organisation's hostname. It
-- reads the organisation's configuration and calls and may change most of them; what it may not do is
-- refused by siphon-pbx, not by this table.
CREATE TABLE operator_view_sessions (
    token_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    operator_session_hash bytea NOT NULL REFERENCES operator_sessions (token_hash) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX operator_view_sessions_expires_at ON operator_view_sessions (expires_at);
