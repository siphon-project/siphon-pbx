-- Arnacon: the extensions that an Arnacon app identity calls as. The sponsor's phone app calls over HTTPS and
-- a WebRTC data channel instead of SIP; siphon-sip terminates that protocol on one app listener, and an
-- organisation's administrator binds each app identity to one of its extensions, as it binds a Microsoft
-- Teams user (migration 0066).
--
-- **`arnacon_lines.identity` is unique across the deployment, not within an organisation, deliberately, and
-- that is the opposite of `teams_lines.number`.** A call from Teams arrives on a per-organisation FQDN, so
-- the organisation is known before the number is read. The app listener is one for the whole deployment: an
-- identity reaches siphon-sip as `sip:<identity>@<domain>` and nothing in it names an organisation, so one
-- identity must map to one extension or a call would have two to choose between.
--
-- An identity is one of two forms, written lower-case, and the CHECK says the same as
-- `arnacon::check_identity`, so neither can be bypassed through the other:
--   - an ENS-style name, `<label>.<domain>.global`: DNS labels (letters, digits and hyphens, 1 to 63, neither
--     starting nor ending with a hyphen), at least three of them, the last being `global`, 253 characters
--     at most;
--   - a DID: digits only, 1 to 21 of them.
--
-- Expanding: one new table an older release does not read. An older release simply serves no Arnacon call.
-- `compatible_from` stays at 141, which migration 0141 raised it to.
CREATE TABLE arnacon_lines (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    extension_number text NOT NULL,
    identity text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    -- One app identity per extension.
    PRIMARY KEY (tenant_id, extension_number),
    -- CASCADE: an extension that is deleted takes its binding with it. The app identity is untouched.
    FOREIGN KEY (tenant_id, extension_number) REFERENCES extensions (tenant_id, number) ON DELETE CASCADE,
    CONSTRAINT arnacon_lines_identity_key UNIQUE (identity),
    CONSTRAINT arnacon_lines_identity_is_a_name_or_a_did CHECK (
        char_length(identity) <= 253
        AND identity ~ '^([0-9]{1,21}|[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+\.global)$'
    )
);

COMMENT ON TABLE arnacon_lines IS
    'An extension that an Arnacon app identity calls as: a call the app places is this extension''s, and '
    'ringing the extension rings the app. Calls are not wired to it yet.';
