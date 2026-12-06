-- What kind of leg a row is, so a call detail record can tell the legs a call rang from the one a warm
-- transfer consulted and from the one a desk phone's blind transfer sent the call to.
--
--   branch    A leg a dial placed: a phone or a carrier the call rang. Every leg recorded before this.
--   consult   The leg a warm transfer's consult placed to the destination while the caller was on hold.
--   transfer  The leg a desk phone's REFER (a blind transfer) sent the call to: opened when the PBX accepted
--             the REFER, answered when siphon-sip reported the target in place (`PeerReplaced`), and failed
--             with the target's status when it reported the replacement did not happen (`ReplaceFailed`).
--
-- Expanding: one column with a default, which an older release neither reads nor writes (its inserts take
-- the default). `compatible_from` stays at 127.
ALTER TABLE call_legs ADD COLUMN kind text NOT NULL DEFAULT 'branch'
    CHECK (kind IN ('branch', 'consult', 'transfer'));

COMMENT ON COLUMN call_legs.kind IS
    'branch (a dial''s leg), consult (a warm transfer''s consult) or transfer (a desk phone''s blind transfer).';
