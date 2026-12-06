-- The queue of calls whose CDR is yet to be frozen. A row is written in the transaction that writes the call,
-- due a settle window after the call ended (hop legs another node adds, and the callback a voice bot places,
-- land first). The freeze worker builds the CDR, inserts it into `cdrs` and deletes the row, in one
-- transaction. No foreign key to `calls`: a row whose call is gone is dropped with an error, and the call
-- history's sweep leaves a call alone while its row is here.
--
-- Expanding: a new table an older release neither reads nor writes. `compatible_from` stays at 127.
CREATE TABLE cdr_outbox (
    call_id uuid PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    due_at timestamptz NOT NULL,
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    last_error text,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX cdr_outbox_due ON cdr_outbox (due_at);
