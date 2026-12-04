-- A recording session another PBX sent to the PBX's address (no organisation domain in the Request-URI) is
-- attributed by the numbers its participants carry. The number that selected the organisation is kept on the
-- call, so the console can say why the organisation got the recording.
--
-- Null for every call a flow handled, for a session attributed by the organisation's domain, and for a session
-- recorded before this was kept.
--
-- Expanding: a nullable column an older release neither reads nor writes. `compatible_from` stays at 127.
ALTER TABLE calls ADD COLUMN siprec_selected_by text;

COMMENT ON COLUMN calls.siprec_selected_by IS
    'The participant number that selected the organisation for a SIPREC session sent to the PBX''s address; null for any other call.';
