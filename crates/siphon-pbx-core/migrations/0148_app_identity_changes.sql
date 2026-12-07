-- Which Arnacon app identities were withdrawn, so every node can end the app sessions its own siphon-sip holds
-- for them.
--
-- An app session rides the data channel its signed offer set up, and siphon-sip asks siphon-pbx again only
-- when the app places a call. So taking a line away, deleting its extension, or disabling or deleting its
-- organisation would leave a session already up until its own lifetime ran out. Each such write records the
-- identities here, in its own transaction, and each node's siphon-pbx asks its own siphon-sip to end their
-- sessions (`POST /admin/app_clients/revoke`), the way it drops cached credentials (migration 0068).
--
-- **A table of its own beside `credential_changes`, sharing its generation.** One generation keeps the
-- ordering and the pruning those changes already have, and a node keeps one place in both. The identity is
-- not a new column on `credential_changes`, because that table's `realm` is NOT NULL and an older release
-- reads it as such: a row with no realm would fail its read and stop it flushing credentials.
--
-- Expanding: one new table an older release neither reads nor writes. An older release taking a line away
-- records nothing here, so during a rolling upgrade a node of this release learns of it only through the
-- recheck siphon-sip makes before each call, which refuses an identity no longer bound.
CREATE TABLE app_identity_changes (
    generation bigint NOT NULL,
    identity text NOT NULL,
    changed_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX app_identity_changes_by_generation ON app_identity_changes (generation);
CREATE INDEX app_identity_changes_by_age ON app_identity_changes (changed_at);
