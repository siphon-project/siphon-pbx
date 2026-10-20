-- Where each registration push stands in siphon-sip's order of events, so one that arrives late cannot
-- overwrite a newer one. siphon-sip's REGISTER script pushes every change as its own HTTP request, and
-- two of those can land out of order: a stale "no bindings" landing after a newer "registered" left a
-- phone showing offline while siphon-sip had it registered.
--
-- An extension's bindings are a replace-set, and an empty set leaves no row in extension_registrations
-- to hold the order on. So the order lives in a table of its own, one row per extension that a push with
-- an order has reached, kept after its bindings are gone. That row is the tombstone a stale "registered"
-- is refused against once the extension has deregistered. Keyed like extension_registrations (tenant and
-- number, no foreign key to extensions) for the same reason: a push for a number that is momentarily
-- unknown is still ordered, never rejected.
--
-- Expanding: a new table and a nullable column. An older release neither reads nor writes either: it
-- stores every push as it arrives, as it always did, and leaves trunk_registrations.sequence as it found
-- it. Returning to this release afterwards is safe, because the script's order is drawn from the clock
-- (see registrations::Sequence), so its next push is newer than anything an earlier run left behind.
CREATE TABLE extension_registration_order (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    number text NOT NULL,
    -- The order of the newest push applied for this extension.
    sequence bigint NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, number)
);

-- The order of the newest push applied for a trunk's outbound registration, or null when no push with an
-- order has reached it (an older script, or none yet). The row itself is the marker: a trunk's state is
-- an upsert, so it never needs a tombstone.
ALTER TABLE trunk_registrations ADD COLUMN sequence bigint;
