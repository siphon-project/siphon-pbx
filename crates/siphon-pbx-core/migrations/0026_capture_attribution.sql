-- Which organisation a captured packet concerns, and which of its peers, decided from the packet.
--
-- `capture_claims` answers that for a call and cannot answer it for anything else. A call is claimed by
-- the flow that took its INVITE, but a REGISTER, an OPTIONS keepalive and a message-summary SUBSCRIBE
-- never reach a flow at all — siphon-sip's registrar and script answer them — so every one of them read
-- as belonging to nobody, on a list that called them calls. The organisation is knowable without a
-- flow: the address-of-record names a SIP domain, which is unique to one organisation, and a peer
-- address names a trunk, whose source networks may not overlap another trunk's.
--
-- **Per packet, not per Call-ID, deliberately.** A Call-ID is whatever the sender wrote. A side table
-- keyed by one would let a stranger name an organisation in a message of their own and be granted every
-- packet sharing that Call-ID, an organisation's real call included, so the grant an organisation reads
-- its capture through would be attacker-chosen. Attributing each packet from its own content cannot do
-- that: a message that names two organisations is refused rather than picked between, and a message
-- that names none stays with the operator.
--
-- **No foreign keys, on purpose.** This is the firehose: every SIP message and RTCP report the stack
-- sends lands here. An extension taken away or a trunk deleted must not rewrite a month of partitions,
-- so the read side joins these columns loosely and a row naming something gone simply matches nothing.
-- `tenant_id` is not a reference either, for the same reason; a deleted organisation's rows fall out of
-- every query because no session can name its id, and the retention drops them with their partition.
--
-- Expanding: three nullable columns and three partial indexes. A release that knows nothing of them
-- writes NULL, which reads as unattributed, exactly like every row stored before this.
ALTER TABLE capture_packets
    ADD COLUMN tenant_id uuid,
    ADD COLUMN extension_number text,
    ADD COLUMN trunk_id uuid;

-- The organisation's own capture list, and the scope every one of its reads is narrowed by.
CREATE INDEX capture_packets_organisation ON capture_packets (tenant_id, captured_at DESC)
    WHERE tenant_id IS NOT NULL;

-- One phone's or one carrier's recent SIP, which is what the extension and trunk pages trace. Partial,
-- because only a small part of the firehose names a peer and an index over the rest would be paid for
-- on every insert and read by nothing.
CREATE INDEX capture_packets_extension
    ON capture_packets (tenant_id, extension_number, captured_at DESC)
    WHERE extension_number IS NOT NULL;

CREATE INDEX capture_packets_trunk ON capture_packets (tenant_id, trunk_id, captured_at DESC)
    WHERE trunk_id IS NOT NULL;
