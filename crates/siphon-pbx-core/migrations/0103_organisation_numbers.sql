-- The numbers an organisation owns, as a list of its own. Until now a number existed only as a claim by
-- a flow (flow_numbers, flow_number_ranges), so a trunk could not be given a number of its own and an
-- extension's outbound caller ID had to be a number some flow happened to claim.
--
-- One row per number or per block of consecutive numbers; a single number is a block of one. The span
-- model is the one flow_number_ranges keeps (see 0034): the half-open span of the numbers' own values,
-- both ends inside E.164's range, 7 to 15 digits and none starting with `0`, so a value says which number
-- it is. That is also what bounds a number here: a short number or one with a leading zero cannot be held
-- in this table, so such a number cannot be an outbound caller ID, and a flow claiming one is not held to
-- this list.
CREATE TABLE organisation_numbers (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    -- The trunk the number is delivered over and presented on, if it has been given one. A deleted trunk
    -- leaves its numbers with the organisation, unassigned.
    trunk_id uuid,
    span int8range NOT NULL,
    label text CHECK (label IS NULL OR (length(label) BETWEEN 1 AND 100)),
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT organisation_numbers_trunk_fkey
        FOREIGN KEY (tenant_id, trunk_id) REFERENCES trunks (tenant_id, id) ON DELETE SET NULL (trunk_id),
    -- The same bounds flow_number_ranges holds, for the same reasons: non-empty, bounded both ways (an
    -- unbounded end makes lower()/upper() NULL and a NULL comparison passes a check), 7 to 15 digits.
    CONSTRAINT organisation_numbers_bounds CHECK (
        NOT isempty(span)
        AND NOT lower_inf(span) AND NOT upper_inf(span)
        AND lower(span) >= 1000000
        AND upper(span) - 1 <= 999999999999999
    ),
    -- No number is held twice anywhere on the system, whichever organisation holds it: a call to a number
    -- has to lead to one organisation. Refused when written, not resolved when a call arrives.
    CONSTRAINT organisation_numbers_exclusive EXCLUDE USING gist (span WITH &&)
);
CREATE INDEX organisation_numbers_tenant ON organisation_numbers (tenant_id);
CREATE INDEX organisation_numbers_trunk ON organisation_numbers (trunk_id);

-- The number a trunk shows the called party when a flow's caller ID is "the trunk's own number". Kept as
-- written (digits, a leading `+` optional). It must lie inside one of the trunk's own numbers: the code
-- checks it when it is set and clears it when the number it names is removed or given to another trunk. A
-- trunk with none leaves the number to its carrier, as every trunk did before.
ALTER TABLE trunks ADD COLUMN presented_number text
    CHECK (presented_number IS NULL OR presented_number ~ '^\+?[1-9][0-9]{6,14}$');

-- Backfill from what the flows claim today, so the list starts as the numbers the organisation already
-- answers. A number goes to the organisation's only trunk when it has exactly one, and stays unassigned
-- when it has none or several, which is for the organisation to say. Blocks first: a number a flow names
-- inside a block of its own is already held by that block, and ON CONFLICT DO NOTHING skips it (as it does
-- the second spelling of a number two claims name with and without the `+`).
INSERT INTO organisation_numbers (tenant_id, trunk_id, span)
SELECT claim.tenant_id,
       (SELECT CASE WHEN count(*) = 1 THEN (array_agg(trunks.id))[1] END
        FROM trunks WHERE trunks.tenant_id = claim.tenant_id),
       claim.span
FROM flow_number_ranges AS claim
ORDER BY lower(claim.span)
ON CONFLICT DO NOTHING;

INSERT INTO organisation_numbers (tenant_id, trunk_id, span)
SELECT claim.tenant_id,
       (SELECT CASE WHEN count(*) = 1 THEN (array_agg(trunks.id))[1] END
        FROM trunks WHERE trunks.tenant_id = claim.tenant_id),
       int8range(claim.value, claim.value + 1, '[)')
FROM (SELECT flow_numbers.tenant_id,
             regexp_replace(flow_numbers.number, '^\+', '')::bigint AS value
      FROM flow_numbers
      WHERE flow_numbers.number ~ '^\+?[1-9][0-9]{6,14}$') AS claim
ORDER BY claim.value, claim.tenant_id
ON CONFLICT DO NOTHING;
