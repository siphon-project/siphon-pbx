-- Which SIP credentials changed, so every node can drop what its own siphon-sip has cached of them.
--
-- siphon-sip caches each credential lookup for a while (`auth.database.cache_ttl_secs`), and every node has a
-- siphon-sip of its own, with a cache of its own, whose admin API only that node can reach. So a credential
-- written on one node is recorded here, in the same transaction as the write, and each node's siphon-pbx
-- reads what changed since it last looked and asks its own siphon-sip to drop those entries.
--
-- The generation is one row, bumped by every write that records a change. Bumping it takes that row's lock
-- until the writing transaction ends, so generations commit in the order they were drawn: a reader that sees
-- generation N has seen every change at or below it, which a sequence (whose values commit in any order)
-- could not promise. Credential writes are an administrator pressing a button, so serialising them costs
-- nothing anyone could measure.
--
-- Old changes are pruned; `pruned_through` says how far, so a node that has not looked since then knows it
-- may have missed some and drops its whole cache instead.
--
-- Expanding: two tables an older release neither reads nor writes. An older release writing a credential
-- records no change, so during a rolling upgrade a node of this release learns of it only when its cache
-- runs out, which is the bound the cache length is chosen for.
CREATE TABLE credential_generation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    generation bigint NOT NULL DEFAULT 0 CHECK (generation >= 0),
    pruned_through bigint NOT NULL DEFAULT 0 CHECK (pruned_through >= 0 AND pruned_through <= generation)
);
INSERT INTO credential_generation DEFAULT VALUES;

-- One change: a user in a realm, or a whole realm when username is null. A generation may hold several
-- changes, or none (a write for an organisation with no SIP domain still bumps it).
CREATE TABLE credential_changes (
    generation bigint NOT NULL,
    realm text NOT NULL,
    username text,
    changed_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX credential_changes_by_generation ON credential_changes (generation);
CREATE INDEX credential_changes_by_age ON credential_changes (changed_at);
