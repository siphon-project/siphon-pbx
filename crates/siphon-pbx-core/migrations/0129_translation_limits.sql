-- A cap on how many calls may be translated at once, and the bookkeeping that makes it hold across nodes.
--
-- **Two optional caps, none meaning unlimited.** `deployment_translation_limit` is one row at most (the key
-- is a boolean that can only be true, as `deployment_translator`'s is) and caps every organisation's translated
-- calls together; `tenant_translation_limits` caps one organisation's. Having no row IS the unlimited state, so
-- clearing a cap deletes its row. Zero is allowed and means "no call of this organisation may be translated",
-- which a reseller uses for an organisation that has not bought the feature.
--
-- **A translated call holds a slot from the moment its session is opened until it is released**, and the cap
-- counts held slots in the database, never in a process: several nodes share it. The slot is on the session's
-- own row, three nullable columns:
--   * `node_id` and `instance_id` say which process holds it, so a process that dies stops counting the moment
--     it stops beating (`instances`), without anything having to run to release what it held;
--   * `released_at` is set when the call ends or its translation is switched off.
-- A row that names no node (every session before this migration) holds nothing, so an upgrade in place cannot
-- make a running call count against a cap it was never checked against.
--
-- Expanding: two new tables and three nullable columns no older release reads. `compatible_from` stays at 127, where 0127 left it.

CREATE TABLE deployment_translation_limit (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    concurrent integer NOT NULL CHECK (concurrent BETWEEN 0 AND 100000)
);

CREATE TABLE tenant_translation_limits (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    concurrent integer NOT NULL CHECK (concurrent BETWEEN 0 AND 100000)
);

ALTER TABLE translation_sessions ADD COLUMN node_id text CHECK (length(node_id) <= 128);
ALTER TABLE translation_sessions ADD COLUMN instance_id uuid;
ALTER TABLE translation_sessions ADD COLUMN released_at timestamptz;

-- What the cap counts: the slots still held. Small, because it is only the calls translated now.
CREATE INDEX translation_sessions_holding ON translation_sessions (tenant_id)
    WHERE node_id IS NOT NULL AND released_at IS NULL;

-- What the usage view sums: a month of translated calls without scanning the whole call log.
CREATE INDEX calls_translated ON calls (ended_at) WHERE translated_secs > 0;

COMMENT ON TABLE deployment_translation_limit IS
    'The most calls the whole deployment may have translated at once; no row means unlimited.';
COMMENT ON TABLE tenant_translation_limits IS
    'The most calls one organisation may have translated at once; no row means unlimited.';
COMMENT ON COLUMN translation_sessions.node_id IS
    'The node whose call holds a translation slot on this session; null for a session that holds none.';
COMMENT ON COLUMN translation_sessions.released_at IS
    'When the call let go of its translation slot (it ended or was switched off); null while it holds one.';
