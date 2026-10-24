-- Recordings as things of their own: an id each, where the audio came from, what it is encoded as and how
-- many channels it holds, so they can be listed across calls, fetched by id and served with the content type
-- that matches the bytes.
--
-- **`id`** is what `GET /recordings/{id}` names. A part was addressed only by its call and position, which
-- is enough inside one call and not a name a program can keep for a recording it was told about. Filled
-- for the rows already here by an UPDATE rather than by a volatile default on ADD COLUMN, which would
-- rewrite the table and copy every stored byte of audio with it; an UPDATE leaves the audio's out-of-line
-- storage where it is. The default is set afterwards, so a row an older release inserts gets one too.
--
-- **`source`** says how the audio reached us: `own` for a call through this PBX recorded by a flow's Record
-- step, which is every recording so far; `siprec` is reserved for sessions another PBX sends us to record.
-- **`format`** is how the bytes are encoded: `wav` for every recording so far; `ogg_opus` is what the media
-- engine can write instead. **`channels`** is how many: 1 for every recording so far, because the Record
-- step has asked for mono since recordings existed (`record_start {channels: mono}`). Those three defaults
-- are therefore true of every row already here, and of every row an older release inserts, which names
-- none of them.
--
-- **No transcript or summary column yet.** Nothing writes one in this release, and a column the API cannot
-- fill would either be left out of every answer or be a field that is always null. The release that
-- transcribes a recording after the call adds them, which is just as expanding then as now.
--
-- **Expanding.** Every new column has a default an older release's insert satisfies, and no statement it
-- issues reads them. It carries 67 from the contracting migration 67.
ALTER TABLE call_recordings ADD COLUMN id uuid;
UPDATE call_recordings SET id = gen_random_uuid();
ALTER TABLE call_recordings ALTER COLUMN id SET DEFAULT gen_random_uuid();
ALTER TABLE call_recordings ALTER COLUMN id SET NOT NULL;
CREATE UNIQUE INDEX call_recordings_id ON call_recordings (id);

ALTER TABLE call_recordings ADD COLUMN source text NOT NULL DEFAULT 'own'
    CHECK (source IN ('own', 'siprec'));
ALTER TABLE call_recordings ADD COLUMN format text NOT NULL DEFAULT 'wav'
    CHECK (format IN ('wav', 'ogg_opus'));
ALTER TABLE call_recordings ADD COLUMN channels smallint NOT NULL DEFAULT 1
    CHECK (channels BETWEEN 1 AND 8);

-- The list across calls reads an organisation's recordings newest first and pages on (started_at, id), so
-- the order is total and a page boundary between two parts that started in the same microsecond neither
-- repeats nor skips one.
CREATE INDEX call_recordings_newest ON call_recordings (tenant_id, started_at DESC, id DESC);

COMMENT ON COLUMN call_recordings.source IS
    'How the audio reached the PBX: own (a flow''s Record step) or siprec (another PBX sent it to be recorded).';
COMMENT ON COLUMN call_recordings.format IS
    'How the stored bytes are encoded: wav or ogg_opus. Decides the content type the audio is served with.';
