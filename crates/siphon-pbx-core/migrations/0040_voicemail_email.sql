-- Email a new voicemail message to the people its mailbox belongs to: the holder of a mailbox of an
-- extension's own, the members of a shared one.
--
-- Expanding: a release that knows nothing of it leaves every mailbox at 'off' and queues nothing, so a
-- message it records during a rolling upgrade is not emailed, which is what every release before it did.
-- `compatible_from` stays at 37.

-- Whether a new message is emailed, and whether the recording goes with it. Off unless an administrator
-- turns it on: attaching sends recorded speech off the box, which is a decision, never a default.
ALTER TABLE mailboxes ADD COLUMN email_delivery text NOT NULL DEFAULT 'off'
    CHECK (email_delivery IN ('off', 'notify', 'attach'));

-- The messages still to be emailed. A row is written in the same statement that stores the message, so a
-- message that is stored is one that will be emailed, whatever happens to the process afterwards; the mail
-- itself is sent later by a worker, outside the call and outside that statement, so a mail server that is
-- slow or down never holds a call up. The row is deleted once the message is settled: delivered to every
-- recipient, given up on after the most attempts, or found to have nothing to send (no recipient, no mail
-- server). Gone with the message, so a message deleted before it is sent is never sent.
CREATE TABLE voicemail_email_outbox (
    message_id uuid PRIMARY KEY REFERENCES voicemail_messages (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    -- How many times a worker has taken it up, this one included while it is being sent.
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    -- When it may next be taken up. A worker taking it moves this ahead by a lease, so a worker that dies
    -- mid-send leaves it to be taken up again rather than lost.
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    -- The addresses this message is done with, delivered or refused as not an address, so a retry after a
    -- partial failure does not send a second copy to anybody.
    handled_recipients text[] NOT NULL DEFAULT '{}',
    -- Why the last attempt did not finish, for whoever reads the table while it is retried.
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX voicemail_email_outbox_due ON voicemail_email_outbox (next_attempt_at);
