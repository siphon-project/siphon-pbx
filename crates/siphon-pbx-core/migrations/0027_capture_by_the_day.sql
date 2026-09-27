-- Captured traffic is partitioned by the day, not by the month, and keepalives are not kept at all.
--
-- **Why the grain had to change.** Retention is counted in days, and a partition is dropped only once
-- every hour it covers is past the window. A month per partition cannot serve a window of a week: the
-- month holding today is droppable only when the whole month is a week past, so a setting that says
-- seven days kept up to five weeks of traffic. Deleting the rows instead was the alternative and was
-- rejected: at tens of thousands of packets a day every sweep would leave that many dead tuples in a
-- live partition for autovacuum to reclaim, where dropping a table costs nothing and leaves no bloat.
-- A day is also the finest grain a setting counted in days can be honoured to, so nothing finer is
-- worth the partition count.
--
-- **What happens to what is already stored.** A daily range cannot be created over a day a monthly
-- partition already covers, so the monthly partitions are detached, the days of the new window are
-- created, the rows still inside the window are carried over, and the detached tables are dropped. The
-- window carried over is the new default of seven days: a deployment configured for longer loses the
-- excess once, here, because the grain it was stored at cannot be split. Capture is a rolling trace of
-- what the stack has been saying, not a record anything is owed, so that is a price worth one upgrade.
-- On a two-trunk, two-phone deployment this carries roughly eighty thousand rows.
--
-- **Keepalives are left behind on the way through.** OPTIONS transactions were 38% of every SIP packet
-- stored there, and nothing reads them: a keepalive that succeeded says a peer answered, which the
-- registration state each trunk pushes already reports. New ones are refused at ingest; the ones
-- already stored would otherwise sit here for the rest of the window, so the carry-over drops them
-- too, by the same rule the ingest uses — the method on a request's first line, and the method `CSeq`
-- names for a response, since half of them are `200 OK` and `401 Unauthorized` answers that name no
-- method of their own.
DO $$
DECLARE
    legacy text[];
    partition_name text;
    day date;
    -- Both ends are UTC midnights, because the day a partition is named for and the day the retention
    -- cuts at are worked out in UTC; a bare date_trunc would follow the session's time zone instead.
    keep_from timestamptz :=
        (date_trunc('day', now() AT TIME ZONE 'UTC') - interval '7 days') AT TIME ZONE 'UTC';
    keep_to timestamptz :=
        (date_trunc('day', now() AT TIME ZONE 'UTC') + interval '3 days') AT TIME ZONE 'UTC';
BEGIN
    SELECT coalesce(array_agg(child.relname::text), '{}')
      INTO legacy
      FROM pg_inherits
      JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
      JOIN pg_class child ON child.oid = pg_inherits.inhrelid
     WHERE parent.relname = 'capture_packets';

    FOREACH partition_name IN ARRAY legacy LOOP
        EXECUTE format('ALTER TABLE capture_packets DETACH PARTITION %I', partition_name);
    END LOOP;

    -- The days of the window, plus the days ahead the collector needs so a sender whose clock runs
    -- fast has somewhere to write before housekeeping next runs.
    -- The bounds say the offset for the same reason: a bare date would mean midnight wherever the
    -- session is set, and a partition the collector then makes from a UTC day would overlap it.
    day := (keep_from AT TIME ZONE 'UTC')::date;
    WHILE day < (keep_to AT TIME ZONE 'UTC')::date LOOP
        EXECUTE format(
            'CREATE TABLE IF NOT EXISTS capture_packets_%s PARTITION OF capture_packets
             FOR VALUES FROM (%L) TO (%L)',
            to_char(day, 'YYYY_MM_DD'),
            to_char(day, 'YYYY-MM-DD') || ' 00:00:00+00',
            to_char(day + 1, 'YYYY-MM-DD') || ' 00:00:00+00');
        day := day + 1;
    END LOOP;

    FOREACH partition_name IN ARRAY legacy LOOP
        -- `id` is left out so the identity assigns new ones; the rows go in captured order, which is
        -- the order every read asks for.
        EXECUTE format(
            'INSERT INTO capture_packets (
                 captured_at, call_id, protocol, transport, source_address, source_port,
                 destination_address, destination_port, capture_id, node, summary, payload,
                 tenant_id, extension_number, trunk_id)
             SELECT captured_at, call_id, protocol, transport, source_address, source_port,
                 destination_address, destination_port, capture_id, node, summary, payload,
                 tenant_id, extension_number, trunk_id
             FROM %I
             WHERE captured_at >= %L AND captured_at < %L
               AND NOT (protocol = 1 AND encode(payload, ''escape'')
                        ~* ''(^|\r|\n)cseq[ \t]*:[^\r\n]*[ \t]options[ \t]*(\r|\n|$)'')
             ORDER BY captured_at, id',
            partition_name, keep_from, keep_to);
        EXECUTE format('DROP TABLE %I', partition_name);
    END LOOP;
END
$$;
