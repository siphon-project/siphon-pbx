-- Whether an extension rejects calls from anonymous callers (TS 24.611 anonymous communication rejection,
-- ACR).
--
-- On, a call placed to the extension itself (a direct dial, a terminating call to its IMS line, a number the
-- extension claims) whose caller withheld their identity (`Privacy: id`, `user` or `header`, or an anonymous
-- From) is refused with `433 Anonymity Disallowed` (RFC 5079), before the extension's forwards and its
-- do-not-disturb are read. A ring group or a queue the extension is a member of is not the extension itself:
-- the group skips this member for such a caller and rings the others. Set from the console and the API, and
-- from an IMS line's handset over XCAP (an `incoming-communication-barring` rule with the `anonymous`
-- condition and `<allow>false</allow>`).
--
-- `simservs_barring` keeps what an XCAP client wrote for that rule beyond what the column can say: the rule's
-- id, and whether the rule or the service is switched off. A row is believed only while the column still
-- agrees with it (rule on and service on if and only if the column is on); a column changed from the console
-- makes the row stale and the document is then rendered from the column alone. It goes with the IMS line when
-- the line is unbound.
--
-- Expanding: a new column with a default and a new table that an older release neither reads nor writes.
-- `compatible_from` stays at 106.
ALTER TABLE extensions ADD COLUMN IF NOT EXISTS reject_anonymous boolean NOT NULL DEFAULT false;

CREATE TABLE simservs_barring (
    tenant_id uuid NOT NULL,
    extension_number text NOT NULL,
    rule_id text,
    deactivated boolean NOT NULL DEFAULT false,
    service_active boolean NOT NULL DEFAULT true,
    PRIMARY KEY (tenant_id, extension_number),
    FOREIGN KEY (tenant_id, extension_number) REFERENCES ims_lines (tenant_id, extension_number)
        ON DELETE CASCADE,
    CONSTRAINT simservs_barring_rule_id_length CHECK (rule_id IS NULL OR length(rule_id) BETWEEN 1 AND 64)
);

COMMENT ON TABLE simservs_barring IS
    'What an XCAP client wrote for an IMS line''s anonymous communication rejection rule beyond '
    'extensions.reject_anonymous: the rule id, and whether the rule or the service is switched off.';
