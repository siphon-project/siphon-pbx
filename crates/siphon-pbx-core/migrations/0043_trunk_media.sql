-- What a call out over a trunk offers the carrier for its media.
--
-- **Why it is the trunk's setting.** Until now the media profile a call out was dialled with was chosen
-- entirely by **who was calling**: one profile for a caller that is one of the organisation's own phones
-- and another for anything else. The carrier's own leg was shaped by that same choice, so the transport a
-- carrier was offered fell out of the caller's NAT situation. Those are two unrelated questions and one
-- axis was answering both. The caller's half still follows the caller; this is the other half.
--
-- **`auto` infers from the signalling transport**, which is right for almost every carrier: one reached
-- over TLS has gone to the trouble of encrypting its signalling, and plaintext media beside an encrypted
-- dialog is not an arrangement anybody chooses on purpose. But TLS is hop-by-hop and mandates nothing
-- about the streams its SDP describes (RFC 3261 section 26.2.1 secures the signalling path), and a carrier
-- that signals over TLS and takes plain RTP does exist. Without `plain` that carrier would simply be
-- unreachable, which is why the inference is a default and not a rule. `srtp` is the mirror of it, for a
-- carrier reached over UDP or TCP that nevertheless wants SDES.
--
-- **EXISTING TLS TRUNKS ARE PINNED TO `plain`, DELIBERATELY, AND THAT IS THE ONE JUDGEMENT CALL HERE.**
-- A trunk that is carrying calls today was offered `RTP/AVP`, because that is all the old renderer could
-- offer it. Leaving such a row on `auto` would change what a working carrier is offered the moment this
-- release starts — silently, mid-deployment, on a leg whose failure mode is one-way audio that every
-- counter and the whole SIP ladder read as healthy. Nothing about this migration is worth that. So the
-- inference applies to trunks created from here on, and an existing TLS trunk is moved to SRTP only when
-- an operator asks for it, by setting `auto` or `srtp` on that trunk.
--
-- The consequence, stated so nobody has to discover it: a TLS trunk that predates this release reads
-- `plain` rather than `auto`, which is not what a freshly created one would read. That asymmetry is the
-- price of not moving a working carrier, and it is visible in the console rather than hidden.
--
-- **Expanding.** It adds one column with a default, so a release that knows nothing of it keeps working:
-- its SELECT names its own columns and never sees this one, and its INSERT names no `media`, which the
-- default fills. `compatible_from` therefore stays at 42. The test
-- `a_release_that_names_no_media_still_inserts_a_trunk` holds that property against the database rather
-- than leaving it asserted here.

ALTER TABLE trunks
    ADD COLUMN media text NOT NULL DEFAULT 'auto'
        CONSTRAINT trunks_media_known CHECK (media IN ('auto', 'plain', 'srtp'));

-- Every trunk that exists now was being offered plain RTP. Only TLS ones would change under `auto`, so
-- only those are pinned; a UDP or TCP trunk resolves to `plain` under `auto` anyway and is left alone, so
-- that it picks up the inference if its transport is ever changed.
UPDATE trunks SET media = 'plain' WHERE transport = 'tls';

COMMENT ON COLUMN trunks.media IS
    'What a call out offers the carrier: auto (SRTP over TLS, plain RTP over UDP/TCP), plain, or srtp.';
