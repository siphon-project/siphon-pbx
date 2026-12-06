-- The cause a call ended with, as siphon-sip reported it on the call's end (`StasisEnd`).
--
--   hangup_sip_code  The SIP status that ended the call, when one was on the wire: 487 for a CANCEL, 408 for
--                    a ring that ran out, the far end's own refusal (486 busy). Null when siphon-sip named
--                    none (a plain BYE has no status) and for a call recorded before this was kept.
--   hangup_reason    siphon-sip's own word for why it ended (`bye`, `cancelled`, `ring timeout`, ...), at most
--                    64 characters. Null for a call recorded before this was kept.
--
-- `ended_by` now takes the party siphon-sip names for a BYE (`initiator`), and is inferred only when an older
-- siphon-sip names none, so no new value is added to it.
--
-- Expanding: two nullable columns an older release neither reads nor writes. `compatible_from` stays at 127.
ALTER TABLE calls ADD COLUMN hangup_sip_code smallint
    CHECK (hangup_sip_code BETWEEN 100 AND 699);
ALTER TABLE calls ADD COLUMN hangup_reason text
    CHECK (char_length(hangup_reason) <= 64);

COMMENT ON COLUMN calls.hangup_sip_code IS
    'The SIP status siphon-sip reported on the call''s end, or null when it named none.';
COMMENT ON COLUMN calls.hangup_reason IS
    'siphon-sip''s reason for the call''s end (bye, cancelled, ring timeout, ...), at most 64 characters.';
