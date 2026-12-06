-- The retention policy may bound call detail records. With no rule they are kept for ever, which is what a
-- billing record is; a rule is the operator's to set, and the organisation's to choose within where the
-- operator allows it.
--
-- Expanding: both CHECKs only gain a value. `compatible_from` stays at 127.
ALTER TABLE deployment_retention DROP CONSTRAINT deployment_retention_kind_check;
ALTER TABLE deployment_retention ADD CONSTRAINT deployment_retention_kind_check CHECK (kind IN (
    'call_history', 'recordings', 'transcripts', 'voicemail_heard', 'voicemail_unheard',
    'sip_traces', 'audit_log', 'delivery_outboxes', 'cdrs'
));

ALTER TABLE tenant_retention DROP CONSTRAINT tenant_retention_kind_check;
ALTER TABLE tenant_retention ADD CONSTRAINT tenant_retention_kind_check CHECK (kind IN (
    'call_history', 'recordings', 'transcripts', 'voicemail_heard', 'voicemail_unheard',
    'audit_log', 'delivery_outboxes', 'cdrs'
));
