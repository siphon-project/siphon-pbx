-- A registration number for a trunk: the user part of the address-of-record it registers under
-- (`sip:<registration number>@<host>`), for a carrier that wants a phone number there while the account
-- username is used only in the Digest Authorization. NULL registers under the username, which is every trunk
-- that exists, so nothing changes.
--
-- The CHECK is the SIP user part of RFC 3261 section 25.1 (alphanumerics, marks, user-unreserved characters
-- and %HH escapes) without `;`, which the API refuses too: `@`, `:`, `;`, whitespace and anything else fall
-- outside it.
--
-- Expanding: one nullable column no older release reads. `compatible_from` stays at 127. IF NOT EXISTS, as 0130
-- does, because a test that reads trunks before migrating that far adds the column itself.
ALTER TABLE trunks
    ADD COLUMN IF NOT EXISTS registration_user text CHECK (
        registration_user IS NULL OR (
            length(registration_user) BETWEEN 1 AND 64
            AND registration_user ~ '^([A-Za-z0-9_.!~*''()&=+$,?/-]|%[0-9A-Fa-f]{2})+$'
        )
    );
