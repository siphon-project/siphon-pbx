-- The number a call placed from an extension shows the called party: one of the organisation's own numbers,
-- or none, in which case the call shows its trunk's number instead. Without it a flow that presents "the
-- caller" sent the carrier the bare extension, which a carrier cannot place.
--
-- Whether it is one of the organisation's own numbers is checked in Rust when it is set, against the numbers
-- its flows claim: those change as flows are published, so a constraint here could only be stale.
--
-- Expanding: a nullable column no release before this one reads. `compatible_from` stays at the previous
-- migration's value.
ALTER TABLE extensions ADD COLUMN outbound_caller_id text;
