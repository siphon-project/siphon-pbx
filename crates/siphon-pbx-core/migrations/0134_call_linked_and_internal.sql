-- Calls that belong together point at the root call, and a call between the organisation's own parties is
-- told apart from one that crossed a carrier.
--
--   linked_call_id  The `calls.id` of the call this one was placed on behalf of, or, when that call was itself
--                   placed on behalf of another, of the root of the chain (the same idea as a linked id on a
--                   PBX's call detail records). A voice bot's callback names the call the bot asked from.
--                   Null for a call nobody placed on behalf of. **Not a foreign key**: the root may already be
--                   gone by retention, and it is written before the root's own row is (a call is recorded when
--                   it ends), so a reference would refuse the record or tie two retention clocks together.
--   direction       Gains `internal`: a call one of the organisation's registered extensions placed to something
--                   inside the organisation (an extension, a ring group, a queue, a voicemail box, a feature
--                   code) that never left through a trunk.
--
-- Expanding: a nullable column an older release neither reads nor writes, and a CHECK widened by one value
-- that an older release never writes. `compatible_from` stays at 127. An older release that lists calls
-- while an `internal` row exists refuses that page (it reads the stored direction strictly), so such a row
-- should not be written until the older nodes have drained; the value is only written by this release.
ALTER TABLE calls ADD COLUMN linked_call_id uuid;

CREATE INDEX calls_linked_call_id_idx ON calls (tenant_id, linked_call_id)
    WHERE linked_call_id IS NOT NULL;

COMMENT ON COLUMN calls.linked_call_id IS
    'The root call this one was placed on behalf of (calls.id of the root, which may no longer exist), or null.';

ALTER TABLE calls DROP CONSTRAINT calls_direction_check;
ALTER TABLE calls ADD CONSTRAINT calls_direction_check
    CHECK (direction IN ('inbound', 'outbound', 'internal'));
