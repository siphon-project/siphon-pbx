-- The key a caller presses while waiting in a queue a voice bot transferred them into, to leave the queue and go
-- back to the bot. One of 0-9, * and #; null is no way out, which is what every destination was before it had one.
-- That it is one of those keys and only on a queue destination is checked in Rust
-- (`transfer_destinations::replace`); here only that it is a single character.
ALTER TABLE transfer_destinations
    ADD COLUMN IF NOT EXISTS breakout_key text CHECK (breakout_key IS NULL OR char_length(breakout_key) = 1);
