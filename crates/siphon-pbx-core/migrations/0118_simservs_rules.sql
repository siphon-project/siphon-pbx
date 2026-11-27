-- What a simservs (XCAP, TS 24.623) client wrote for an IMS line's call diversions, beyond what the
-- extension's own forward columns can say, and the no-answer time widened to 180 seconds.
--
-- **Behaviour stays in `extensions.forward_*`.** A call is diverted by those columns, whoever set them: the
-- console, a feature code or XCAP. These tables only shape what a GET renders back, so a client reads
-- the rule ids and the targets it wrote, as it wrote them:
--
-- - `simservs_rules`: one row per diversion rule, by the kind of condition it has. `rule_id` is the rule's
--   id attribute and `target_as_written` its forward-to target as the client wrote it (a `tel:` or `sip:`
--   URI, or digits). `resolved_target` is what that target is stored as in the forward column (an extension
--   number, or a number in international form), so a row is believed only while the column still says the
--   same: a forward changed from the console or a phone makes the row stale, and the document is then
--   rendered from the column alone. `deactivated` is the rule's `rule-deactivated` condition and
--   `audio_only` its `media` condition. A rule that is deactivated, or in a service that is switched off,
--   has its column cleared, so it does nothing, and the row keeps its target for when it is switched on.
--   The kinds are the conditions a rule can have; `not_reachable` and `not_registered` have no column of
--   their own, because the PBX has one no-answer behaviour that covers them.
-- - `simservs_services`: a row for each IMS line whose communication-diversion service is switched off.
--   No row means on, which is what every line is.
--
-- Both go with the IMS line when it is unbound, so a line bound again starts from what its columns say.
--
-- `forward_no_answer_seconds` is widened from 5-120 to 5-180, the longest no-reply timer TS 24.604 lets a
-- handset set that the PBX now honours. Every stored value stays valid.
--
-- Expanding: two new tables an older release does not read, and a wider CHECK that every row an older release
-- wrote satisfies. `compatible_from` stays at 106.
CREATE TABLE simservs_rules (
    tenant_id uuid NOT NULL,
    extension_number text NOT NULL,
    kind text NOT NULL,
    rule_id text NOT NULL,
    target_as_written text NOT NULL,
    resolved_target text NOT NULL,
    deactivated boolean NOT NULL DEFAULT false,
    audio_only boolean NOT NULL DEFAULT false,
    PRIMARY KEY (tenant_id, extension_number, kind),
    CONSTRAINT simservs_rules_rule_id_key UNIQUE (tenant_id, extension_number, rule_id),
    FOREIGN KEY (tenant_id, extension_number) REFERENCES ims_lines (tenant_id, extension_number)
        ON DELETE CASCADE,
    CONSTRAINT simservs_rules_kind_known
        CHECK (kind IN ('always', 'busy', 'no_answer', 'not_reachable', 'not_registered')),
    CONSTRAINT simservs_rules_rule_id_length CHECK (length(rule_id) BETWEEN 1 AND 64),
    CONSTRAINT simservs_rules_target_length CHECK (length(target_as_written) BETWEEN 1 AND 255)
);

CREATE TABLE simservs_services (
    tenant_id uuid NOT NULL,
    extension_number text NOT NULL,
    PRIMARY KEY (tenant_id, extension_number),
    FOREIGN KEY (tenant_id, extension_number) REFERENCES ims_lines (tenant_id, extension_number)
        ON DELETE CASCADE
);

COMMENT ON TABLE simservs_services IS
    'IMS lines whose communication-diversion service an XCAP client switched off; its rules are kept in '
    'simservs_rules with their forward columns cleared.';

ALTER TABLE extensions DROP CONSTRAINT extensions_forward_no_answer_seconds_range;
ALTER TABLE extensions ADD CONSTRAINT extensions_forward_no_answer_seconds_range
    CHECK (forward_no_answer_seconds BETWEEN 5 AND 180);
