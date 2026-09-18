ALTER TABLE mailboxes ADD CONSTRAINT mailboxes_tenant_id_id UNIQUE (tenant_id, id);
CREATE TABLE voicemail_messages (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL,
    mailbox_id uuid NOT NULL,
    recording_key text NOT NULL UNIQUE,
    sip_call_id text NOT NULL,
    caller_number text,
    caller_name text,
    received_at timestamptz NOT NULL DEFAULT now(),
    duration_ms bigint NOT NULL CHECK (duration_ms > 0),
    audio bytea NOT NULL,
    FOREIGN KEY (tenant_id, mailbox_id) REFERENCES mailboxes (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX voicemail_messages_inbox ON voicemail_messages (tenant_id, mailbox_id, received_at DESC, id DESC);
