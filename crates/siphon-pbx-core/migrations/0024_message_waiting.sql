-- What a message-waiting indication needs (RFC 3842), on top of the mailbox an extension already owns.
--
-- Which extension's light a mailbox drives is not stored: it is the extension the mailbox belongs to
-- (`mailboxes.extension_number`, migration 0023). A phone subscribes to its own address-of-record and the
-- body names that account, so the only mailbox whose counts can truthfully appear in it is the one that
-- extension owns. A second column saying which light to drive could disagree with ownership, and then a
-- phone would be told another mailbox's counts under its own account — or told it has no mailbox while
-- owning a full one.

-- A message counts as new until its audio has been played back, which is what the light means.
ALTER TABLE voicemail_messages ADD COLUMN heard boolean NOT NULL DEFAULT false;
CREATE INDEX voicemail_messages_unheard ON voicemail_messages (tenant_id, mailbox_id)
    WHERE NOT heard;

-- Which subscription dialogs are watching which extension's summary, so a mailbox that changes can be
-- told to the phones watching it. siphon-sip holds the dialogs and hands out their ids; it offers a
-- script no way to ask which ones it holds, so the index from an extension to its dialogs is kept here.
--
-- No foreign key to extensions, for the same reason extension_registrations has none: a row arrives from
-- siphon-sip for a number that may be momentarily unknown, and a race must not fail the subscription.
-- `expires_at` is the subscription siphon-sip granted; a lapsed row is cleared when the extension's
-- dialogs are next read, and one naming a dialog siphon-sip has forgotten is cleared when a push for it
-- comes back unknown.
CREATE TABLE message_waiting_subscriptions (
    dialog_id text PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    number text NOT NULL,
    realm text NOT NULL,
    expires_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX message_waiting_subscriptions_extension
    ON message_waiting_subscriptions (tenant_id, number);
CREATE INDEX message_waiting_subscriptions_expiry ON message_waiting_subscriptions (expires_at);
