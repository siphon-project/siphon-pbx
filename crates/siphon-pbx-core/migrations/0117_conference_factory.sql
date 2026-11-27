-- The URI an organisation's IMS core takes a conference factory request at (TS 24.605 §5.3.1.2).
--
-- A handset that merges a three-way call sends an INVITE to the network's conference factory URI and then
-- REFERs the other parties to the conference focus the core answers with. The core's originating filter
-- criteria may hand that INVITE to this PBX like any other originating call, and the PBX must not treat it
-- as a number dialled: rewritten to `sip:<user>@<IMS domain>;user=phone` it no longer names the factory, and
-- the REFERs that follow are refused. An originating INVITE whose Request-URI is this URI is therefore
-- continued to the core unchanged.
--
-- Stored in the canonical form `siphon_pbx_core::ims_lines::canonical_conference_factory` produces: scheme
-- and host lower-case, the user as given, no port, no parameters, no headers. A Request-URI is compared
-- against it on scheme, user and host alone. Null, the default, is an organisation whose calls are all
-- read as before.
--
-- The column is named for the conference, not for the IMS: a PBX that hosts the conference itself, where the
-- core has no focus of its own, will take a mode beside it, and the factory URI is what it answers at.
--
-- Expanding: one nullable column of `tenants` that an older release does not read. `compatible_from`
-- stays at 106.
ALTER TABLE tenants ADD COLUMN conference_factory_uri text;
ALTER TABLE tenants ADD CONSTRAINT tenants_conference_factory_uri_is_a_sip_uri
    CHECK (conference_factory_uri ~ '^sips?:[^@\s]+@[^@\s]+$');
