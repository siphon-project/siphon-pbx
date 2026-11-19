-- A recording session another PBX sent us (SIPREC) is kept as a call of its own. `siprec` holds the session's
-- final metadata (participants, streams, which participant sends which stream) in siphon-sip's
-- `recording_session` shape, and its presence is what marks the row as one: a call a flow handled has none.
--
-- Expanding: a nullable column an older release neither reads nor writes. `compatible_from` stays at 99.
ALTER TABLE calls ADD COLUMN siprec jsonb CHECK (siprec IS NULL OR jsonb_typeof(siprec) = 'object');
