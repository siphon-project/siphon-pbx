-- How the media engine treats a voice bot's audio: who owns turn taking on the call.
--
-- `engine_turns` is what every bot had: noise suppression, echo cancellation, the engine's neural speech
-- detector, barge-in in the engine and a 16 kHz wire. `bot_turns` keeps echo cancellation and the wire rate
-- and drops the suppressor, the detector and barge-in, for a bot whose model detects speech and interruptions
-- itself. `raw` keeps only the wire rate. Each is a media profile the renderer writes for siphon-sip, chosen
-- per call at hand-over (`siphon_sip::voice_bot_profile_name`).
--
-- Expanding: a defaulted column on each bot table that no older release reads. An older release writing a
-- bot names no `media`, so the row keeps the default or the value it had, and it answers every bot under the
-- `engine_turns` profiles, as it always did. It carries 67 from the contracting migration 67.
ALTER TABLE voice_bots ADD COLUMN media text NOT NULL DEFAULT 'engine_turns'
    CHECK (media IN ('engine_turns', 'bot_turns', 'raw'));

ALTER TABLE deployment_voice_bot ADD COLUMN media text NOT NULL DEFAULT 'engine_turns'
    CHECK (media IN ('engine_turns', 'bot_turns', 'raw'));
