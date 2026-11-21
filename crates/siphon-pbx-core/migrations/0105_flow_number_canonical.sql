-- A claimed number has one spelling in the claim index: the digits, with no leading `+`. Routing has always
-- matched a DID with or without the `+`, but `flow_numbers` was keyed on the literal text, so `15550123`
-- and `+15550123` were two claims that the database kept apart and the router could not tell apart: two
-- flows of one organisation could both claim one number, and, for a number `organisation_numbers` cannot
-- hold (a short one, one with a leading zero), two organisations could.
--
-- **Expanding.** It rewrites rows to a spelling the release before this already finds (its lookup tries both
-- spellings of a number) and adds a unique index. What the old release can still do wrong is bounded: it may
-- write a number under the other spelling, and if that number is already held the index refuses the insert,
-- which its publish reports as a claim made elsewhere just now, the way it reports a lost race. So
-- `compatible_from` stays where the migration before left it.
--
-- A rewrite that would make two flows' rows one is not resolved here: which flow keeps a number is the operator's
-- call, so the migration stops and names every such number with the flows and organisations that hold it.
DO $$
DECLARE
    clash record;
    report text := '';
BEGIN
    FOR clash IN
        SELECT canonical,
               string_agg(format('flow "%s" of organisation "%s" (stored as %s)',
                                 flows.name, tenants.name, claimed.number),
                          '; ' ORDER BY tenants.name, flows.name) AS holders
        FROM (SELECT flow_numbers.*,
                     CASE WHEN number ~ '^\+[0-9]+$' THEN substr(number, 2) ELSE number END AS canonical
              FROM flow_numbers) AS claimed
        JOIN flows ON flows.id = claimed.flow_id
        JOIN tenants ON tenants.id = claimed.tenant_id
        GROUP BY canonical
        HAVING count(DISTINCT claimed.flow_id) > 1
        ORDER BY canonical
    LOOP
        report := report || format(E'\n  %s is claimed by %s', clash.canonical, clash.holders);
    END LOOP;
    IF report <> '' THEN
        RAISE EXCEPTION 'cannot give each claimed number one spelling, these are claimed twice (once with and once without the leading +); remove the claim from all but one flow, then start again:%', report;
    END IF;
END
$$;

-- One flow naming a number under both spellings (the release before allowed it) already holds it once;
-- the spelling with the `+` is the extra row.
DELETE FROM flow_numbers AS spelled
WHERE spelled.number ~ '^\+[0-9]+$'
  AND EXISTS (SELECT 1 FROM flow_numbers AS bare
              WHERE bare.number = substr(spelled.number, 2) AND bare.flow_id = spelled.flow_id);

UPDATE flow_numbers SET number = substr(number, 2) WHERE number ~ '^\+[0-9]+$';

CREATE UNIQUE INDEX flow_numbers_canonical
    ON flow_numbers ((CASE WHEN number ~ '^\+[0-9]+$' THEN substr(number, 2) ELSE number END));
