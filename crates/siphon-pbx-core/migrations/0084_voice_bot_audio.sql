-- A voice bot's own audio settings, on top of its `media` preset: each key one of the media engine's
-- per-call processing settings (`siphon_pbx_core::voice_bot_audio`), each optional, and an absent key means
-- the preset's value. `{}` is every setting as the preset has it, which is what every bot had before this.
--
-- The value is checked in Rust on every write (the engine's own ranges); the CHECK here keeps the column an
-- object, so nothing but a map of settings can ever be read back as one.
--
-- Expanding: a defaulted column on each bot table that no older release reads. An older release writing a
-- bot names no `audio`, so the row keeps `{}` or the value it had, and it hands every bot over with no
-- per-call settings, as it always did. It carries 83 from the contracting migration 83.
ALTER TABLE voice_bots ADD COLUMN audio jsonb NOT NULL DEFAULT '{}'
    CHECK (jsonb_typeof(audio) = 'object');

ALTER TABLE deployment_voice_bot ADD COLUMN audio jsonb NOT NULL DEFAULT '{}'
    CHECK (jsonb_typeof(audio) = 'object');
