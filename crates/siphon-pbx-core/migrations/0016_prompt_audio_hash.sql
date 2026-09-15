-- The SHA-256 of each prompt's audio, kept with it, so the audio's entity tag is read from the row
-- instead of being computed over the whole WAV file on every request for it.
--
-- Postgres generates it from the audio in the statement that writes the audio, and adding the column
-- fills it for every prompt already stored. A release before this one inserts prompts and replaces
-- their audio without naming the column, and the hash still follows the audio, so a stored hash never
-- describes audio that has since changed.
--
-- Expanding: it only adds a column that no statement of an older release has to name.

ALTER TABLE prompts
    ADD COLUMN audio_sha256 bytea NOT NULL GENERATED ALWAYS AS (sha256(audio)) STORED;
