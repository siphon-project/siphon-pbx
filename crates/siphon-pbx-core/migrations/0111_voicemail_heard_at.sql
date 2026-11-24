-- When a voicemail message was first heard, so a heard message can be kept for a window counted from the
-- hearing and not from its arrival.
--
-- Null for a message not yet heard, and for one heard before this column existed: the retention sweep ages
-- such a message from `received_at`. A release that does not know the column still marks messages heard and
-- leaves it null, which reads the same way, so a rolling upgrade loses nothing.
--
-- Expanding: one nullable column, no default, no rewrite.
ALTER TABLE voicemail_messages ADD COLUMN heard_at timestamptz;
