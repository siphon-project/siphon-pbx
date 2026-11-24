-- What the deployment stores, per organisation and per kind of data, as the leader last measured it.
--
-- Measuring is a scan of the tables that hold the data, so it runs on the leader at the retention sweep's
-- cadence and writes the answer here: the operator's Storage page and the gauge read this snapshot and never
-- scan. The whole snapshot is replaced in one transaction, so a reader sees one measurement or the next.
--
-- `tenant_id` is NULL for what belongs to no organisation (captured SIP, one partition for every organisation).
-- `kind` has no CHECK, so a later release can measure another kind without a migration; a reader skips a kind
-- it does not know.
--
-- Expanding: a new table. An older release neither reads nor writes it.
CREATE TABLE storage_measurements (
    tenant_id uuid REFERENCES tenants (id) ON DELETE CASCADE,
    kind text NOT NULL,
    bytes bigint NOT NULL CHECK (bytes >= 0),
    row_count bigint NOT NULL CHECK (row_count >= 0),
    -- When the oldest item of the kind was made; NULL when there is none.
    oldest_at timestamptz,
    measured_at timestamptz NOT NULL
);

CREATE UNIQUE INDEX storage_measurements_key
    ON storage_measurements ((coalesce(tenant_id, '00000000-0000-0000-0000-000000000000'::uuid)), kind);
