-- The caller's own label for a call it placed through the API (`destination.external_ref`): kept on the call so
-- it can be read back, told to the voice bot and carried in the call detail record. Null for every other call.
ALTER TABLE calls ADD COLUMN external_ref text
    CHECK (external_ref IS NULL OR char_length(external_ref) BETWEEN 1 AND 128);
