-- An extension reached through an IMS core, and the IMS domain an organisation's public identities live in.
--
-- When siphon-pbx runs as an application server on the IMS Service Control interface (ISC), the phones are
-- not registered here: they are IMS subscribers, registered to the S-CSCF, and the S-CSCF hands their calls
-- to this PBX with a `P-Served-User` naming whose call it is. An IMS line is what ties that served user to an
-- extension of one organisation, so the PBX can run that organisation's flow for the call and ring the
-- extension back through the S-CSCF.
--
-- **The PBX only references a public identity, it never provisions one.** The subscriber, its private
-- identities and its credentials belong to the home subscriber server; this row says "calls served for this
-- IMPU are this extension's". So nothing here is a credential, and deleting the row unbinds the extension
-- without touching the subscriber.
--
-- **`impu` is unique across the whole deployment, not per organisation, and that is the security of the
-- feature.** A served user arriving on ISC is looked up by this column alone, before any organisation is
-- known, exactly as a DID finds its flow by number alone (`flow_numbers`, migration 0001). Two organisations
-- holding one IMPU would make whichever row the lookup found decide whose flow a stranger's call runs, so the
-- database refuses the second claim outright. The same holds for `msisdn`, the telephone number a `tel:` URI
-- or a `user=phone` SIP URI of the same subscriber carries: it is the other spelling of the one identity.
--
-- **`ims_domain` is not unique**, deliberately. Several organisations may share the operator's own IMS
-- domain, with the organisation in the user part of their public identities; a domain of their own is the
-- other model. The column is what the PBX writes an IMS URI it builds in: a company number presented on a
-- call going out, and a number dialled out.
--
-- Expanding: one new table and two nullable columns, none of which an older release reads. An older
-- release simply serves no call on ISC as an IMS line. `compatible_from` stays at 47.
ALTER TABLE tenants ADD COLUMN ims_domain text;
-- The organisation's internet-facing P-CSCF, as a name: where a desk phone that is an IMS subscriber
-- registers over TLS, which a provisioning link points it at. Unset, no desk phone can be provisioned
-- as an IMS subscriber.
ALTER TABLE tenants ADD COLUMN ims_pcscf text;

CREATE TABLE ims_lines (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    extension_number text NOT NULL,
    -- The SIP URI public identity, stored in canonical form (`sip:` scheme, lower-case host, no
    -- parameters other than `user=phone` dropped), which `ims_lines::canonical_impu` produces and the
    -- lookup compares against.
    impu text NOT NULL,
    -- The E.164 number of the same subscriber, `+` and digits, when it has one: what a `tel:` URI or a
    -- telephone-number SIP URI of it names.
    msisdn text,
    -- The desk phone's own private identity (IMPI), its digest username when it registers the user's
    -- public identity through the internet P-CSCF. Distinct from the mobile's, which the PBX never
    -- needs. Only the identity: the credential behind it is the home subscriber server's, never here.
    desk_impi text,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- One IMS line per extension: mobile and desk phone share the subscriber's public identity, and the
    -- S-CSCF forks to both, so an extension needs no second row to ring two devices.
    PRIMARY KEY (tenant_id, extension_number),
    -- CASCADE: an extension that is deleted takes its binding with it. The subscriber is untouched.
    FOREIGN KEY (tenant_id, extension_number) REFERENCES extensions (tenant_id, number) ON DELETE CASCADE,
    CONSTRAINT ims_lines_impu_key UNIQUE (impu),
    CONSTRAINT ims_lines_msisdn_key UNIQUE (msisdn),
    CONSTRAINT ims_lines_desk_impi_key UNIQUE (desk_impi),
    CONSTRAINT ims_lines_desk_impi_is_an_nai CHECK (desk_impi ~ '^[^@\s<>"]+@[^@\s<>"]+$'),
    CONSTRAINT ims_lines_impu_is_a_sip_uri CHECK (impu ~ '^sips?:[^@\s]+@[^@\s]+$'),
    CONSTRAINT ims_lines_msisdn_is_e164 CHECK (msisdn ~ '^\+[1-9][0-9]{1,14}$')
);

COMMENT ON TABLE ims_lines IS
    'An extension reached through an IMS core: calls the S-CSCF hands over for this public identity run '
    'the organisation''s flow, and ringing the extension rings the identity back through the S-CSCF.';
