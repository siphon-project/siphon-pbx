-- The call detail record: one frozen, immutable JSON record per call, kept apart from the call history.
--
-- `calls` is the working record: it is rewritten by hop legs a few seconds after the call, carries holds, can
-- be deleted by the call history's retention and is read through the viewer's access rules. A CDR is what a
-- billing or mediation system reads, so it is a snapshot (`record`, built by `cdr::build` and never updated)
-- with its own retention. There is deliberately **no foreign key to `calls`**: a CDR outlives its call's
-- history. `call_id` is unique, which makes the freeze idempotent (`ON CONFLICT DO NOTHING`).
--
-- Pulling in order without skipping a row: `seq` is an identity, and identity values are handed out in
-- insertion order but become visible in commit order, so a reader that remembered the highest `seq` it saw
-- could miss a row from a transaction that committed later with a lower one. `xid` is the id of the writing
-- transaction (`pg_current_xact_id()`); a page only returns rows whose `xid` is below
-- `pg_snapshot_xmin(pg_current_snapshot())`, i.e. whose transaction can no longer be in flight, ordered by
-- `(xid, seq)`. A cursor on `(xid, seq)` therefore never has an uncommitted row behind it.
--
-- Expanding: a new table an older release neither reads nor writes. `compatible_from` stays at 127.
CREATE TABLE cdrs (
    seq bigint GENERATED ALWAYS AS IDENTITY,
    xid xid8 NOT NULL DEFAULT pg_current_xact_id(),
    call_id uuid NOT NULL UNIQUE,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    started_at timestamptz NOT NULL,
    ended_at timestamptz NOT NULL,
    record jsonb NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (seq)
);

CREATE INDEX cdrs_by_position ON cdrs (xid, seq);
CREATE INDEX cdrs_by_tenant_position ON cdrs (tenant_id, xid, seq);
CREATE INDEX cdrs_by_tenant_started ON cdrs (tenant_id, started_at DESC);
-- The retention sweep deletes by end time.
CREATE INDEX cdrs_by_tenant_ended ON cdrs (tenant_id, ended_at);

COMMENT ON TABLE cdrs IS
    'One frozen record per call (cdr::build). Immutable, no foreign key to calls: it outlives the call history.';
COMMENT ON COLUMN cdrs.xid IS
    'The writing transaction''s id: a pull only returns rows below the snapshot xmin, ordered (xid, seq).';
