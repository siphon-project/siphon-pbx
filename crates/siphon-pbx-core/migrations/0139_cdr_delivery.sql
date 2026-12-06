-- Sending each call detail record to a receiver: where it goes, how it is signed and the queue it waits in.
-- The shape is the recording receiver's (0087): the operator's default in a one-row table, an organisation's
-- own beside it, every secret sealed under the master key to its own row and column, the signing secret made
-- by siphon-pbx and shown once.
--
-- Unlike recordings, the two receivers are not alternatives. The operator's receiver gets EVERY organisation's
-- records (platform mediation and billing need the whole stream) and an organisation's own receiver, where the
-- operator lets it set one, gets that organisation's records as well (its own CRM needs them too). One outbox
-- row is written for each receiver there is when the record is frozen.
--
-- `organisations_may_set_their_own` is the operator's say over `tenant_cdr_delivery`: while it is false an
-- organisation cannot set a receiver and one it had gets nothing queued.
CREATE TABLE deployment_cdr_delivery (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    url text CHECK (url IS NULL OR char_length(url) BETWEEN 1 AND 2048),
    token bytea,
    signing_secret bytea,
    organisations_may_set_their_own boolean NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK ((url IS NULL) = (token IS NULL) AND (url IS NULL) = (signing_secret IS NULL))
);

INSERT INTO deployment_cdr_delivery DEFAULT VALUES;

CREATE TABLE tenant_cdr_delivery (
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    url text NOT NULL CHECK (char_length(url) BETWEEN 1 AND 2048),
    token bytea NOT NULL,
    signing_secret bytea NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now()
);

-- The records still to be sent, and the record of those that were. A row is written in the transaction that
-- freezes the CDR, one per receiver, so a crash cannot freeze a record and lose its delivery.
--
--   due        to be sent when `next_attempt_at` arrives (a worker taking it moves that ahead by a lease, so
--              one that dies mid-send leaves it to be taken up again);
--   delivered  the receiver answered 2xx;
--   dead       given up after the most attempts, or found unsendable: kept, so an administrator can see why
--              and send it again.
--
-- Delivery is at least once: a crash after the receiver answered and before the row says so sends it again,
-- so a receiver dedupes on the record's `cdr_id`. The row goes with its record (`ON DELETE CASCADE`: `cdrs`
-- is the source, and the CDR retention removes both); finished rows are pruned by the delivery outbox
-- retention.
--
-- Expanding: new tables an older release neither reads nor writes. `compatible_from` stays at 127.
CREATE TABLE cdr_delivery_outbox (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    cdr_seq bigint NOT NULL REFERENCES cdrs (seq) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    receiver text NOT NULL CHECK (receiver IN ('deployment', 'organisation')),
    state text NOT NULL DEFAULT 'due' CHECK (state IN ('due', 'delivered', 'dead')),
    attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    last_error text,
    -- The HTTP status the receiver last answered, when it answered.
    last_status integer,
    created_at timestamptz NOT NULL DEFAULT now(),
    delivered_at timestamptz,
    UNIQUE (cdr_seq, receiver)
);
CREATE INDEX cdr_delivery_outbox_due ON cdr_delivery_outbox (state, next_attempt_at);
CREATE INDEX cdr_delivery_outbox_tenant ON cdr_delivery_outbox (tenant_id, created_at DESC);
