-- The caller ID a transfer destination presents to the far side: `{"kind":"caller"}`, `{"kind":"number",
-- "number":"..."}` or `{"kind":"withheld"}`. Null is what every destination did before it had one: whatever the
-- organisation's outbound flow presents. The shape and a number's ownership are checked in Rust
-- (`transfer_destinations::replace`), and again when a call uses it; here only that it is an object.
ALTER TABLE transfer_destinations
    ADD COLUMN IF NOT EXISTS caller_id jsonb CHECK (caller_id IS NULL OR jsonb_typeof(caller_id) = 'object');
