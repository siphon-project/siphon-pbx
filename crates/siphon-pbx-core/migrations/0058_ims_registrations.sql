-- The IMS registration state of an IMS line's devices, as the S-CSCF reports it.
--
-- An IMS line's phones (the user's mobile and, beside it, a desk phone with a private identity of its own)
-- register to the S-CSCF, never to this PBX. When the user's service profile has a REGISTER criterion naming
-- the PBX, the S-CSCF tells it of every registration, re-registration and de-registration with a third-party
-- REGISTER (TS 24.229 5.4.1.7), the user's own REGISTER in its message/sip body. One row is one device of
-- the line as that body names it: by its `+sip.instance` when it gives one, else by its Contact.
--
-- State is live, not configuration: a row counts as registered while its state is `registered` and
-- `expires_at` has not passed. A third-party REGISTER with Expires 0 ends the public identity's
-- registration, and with it every device of the line. Rows are pruned a day after they stopped mattering.
--
-- Expanding: one new table, which no older release reads. An older release answers no third-party REGISTER
-- and shows no IMS registration state. `compatible_from` stays at 47.
CREATE TABLE ims_registrations (
    tenant_id uuid NOT NULL,
    extension_number text NOT NULL,
    -- What tells this device from the line's others: its `+sip.instance`, else its Contact URI.
    device text NOT NULL CHECK (length(device) BETWEEN 1 AND 512),
    -- The Contact URI the device registered, without its parameters.
    contact text NOT NULL CHECK (length(contact) BETWEEN 1 AND 512),
    -- The private identity the device registered with (the username of its Authorization), which tells the
    -- desk phone (the line's `desk_impi`) from the mobile. Null when the REGISTER carried none.
    private_identity text CHECK (length(private_identity) <= 256),
    -- The access type of its P-Access-Network-Info (`3GPP-E-UTRAN-FDD`, `IEEE-802.11`, ...), never the
    -- cell or the location after it. Null when the REGISTER carried none.
    access text CHECK (length(access) <= 64),
    state text NOT NULL CHECK (state IN ('registered', 'deregistered')),
    -- When the registration lapses unless refreshed; for a deregistered device, when it was deregistered.
    expires_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, extension_number, device),
    -- CASCADE: unbinding the line, or deleting its extension, takes the state with it.
    FOREIGN KEY (tenant_id, extension_number) REFERENCES ims_lines (tenant_id, extension_number)
        ON DELETE CASCADE
);

CREATE INDEX ims_registrations_expiry ON ims_registrations (expires_at);

COMMENT ON TABLE ims_registrations IS
    'The IMS registration state of an IMS line''s devices, from the S-CSCF''s third-party REGISTERs '
    '(TS 24.229 5.4.1.7).';
