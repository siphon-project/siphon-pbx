-- How long the deployment keeps each kind of data, and the legal hold that suspends it.
--
-- `deployment_retention` is the operator's policy: one row per kind, a default and the range an organisation
-- may choose within. **No row for a kind means that kind is kept as it always was**: the deployment's
-- configured window where there was one (recorded audio, captured SIP) and for ever otherwise. A kind that
-- has a row is always a bounded range, there is no "for ever" choice once the operator sets one.
-- `kind` lists every kind a later release sweeps as well, so adding a sweep needs no migration; a reader
-- skips a kind it does not know.
--
-- `organisations_may_change` is the operator's switch for the kind. SIP traces are never an organisation's
-- to change: one partition holds every organisation's packets.
CREATE TABLE deployment_retention (
    kind text PRIMARY KEY CHECK (kind IN (
        'call_history', 'recordings', 'transcripts', 'voicemail_heard', 'voicemail_unheard',
        'sip_traces', 'audit_log', 'delivery_outboxes'
    )),
    default_days integer NOT NULL,
    min_days integer NOT NULL,
    max_days integer NOT NULL,
    organisations_may_change boolean NOT NULL DEFAULT false,
    updated_at timestamptz NOT NULL DEFAULT now(),
    CHECK (1 <= min_days AND min_days <= default_days AND default_days <= max_days AND max_days <= 3650),
    CHECK (kind <> 'sip_traces' OR NOT organisations_may_change)
);

-- The deployment's size limits, which are not a number of days. A NULL is no limit.
CREATE TABLE deployment_retention_limits (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    voicemail_max_messages integer CHECK (voicemail_max_messages IS NULL OR voicemail_max_messages >= 1),
    sip_traces_max_bytes bigint CHECK (sip_traces_max_bytes IS NULL OR sip_traces_max_bytes >= 1),
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO deployment_retention_limits DEFAULT VALUES;

-- What an organisation set for a kind, or what the operator set for it. `set_by` is who: an organisation
-- may overwrite its own choice, and an operator's value is the organisation's to overwrite only while
-- the kind is open to organisations. Clamped into the operator's range when read, never rewritten.
CREATE TABLE tenant_retention (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    kind text NOT NULL CHECK (kind IN (
        'call_history', 'recordings', 'transcripts', 'voicemail_heard', 'voicemail_unheard',
        'audit_log', 'delivery_outboxes'
    )),
    days integer NOT NULL CHECK (days >= 1 AND days <= 3650),
    set_by text NOT NULL CHECK (set_by IN ('organisation', 'operator')),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, kind)
);

-- Legal hold. An organisation held by the operator keeps everything the sweeps would delete (SIP traces
-- excepted: a partition holds every organisation's packets). A call held keeps its own rows, its recording
-- and its transcript. `legal_hold_by` is who placed a call's hold, so an organisation cannot lift the
-- operator's.
ALTER TABLE tenants ADD COLUMN legal_hold_at timestamptz;
ALTER TABLE calls ADD COLUMN legal_hold_at timestamptz;
ALTER TABLE calls ADD COLUMN legal_hold_by text
    CHECK (legal_hold_by IS NULL OR legal_hold_by IN ('operator', 'organisation'));
ALTER TABLE calls ADD CONSTRAINT calls_legal_hold_has_a_holder
    CHECK ((legal_hold_at IS NULL) = (legal_hold_by IS NULL));
CREATE INDEX calls_legal_hold ON calls (tenant_id) WHERE legal_hold_at IS NOT NULL;
