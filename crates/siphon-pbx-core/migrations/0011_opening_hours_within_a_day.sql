-- Opening hours end on the day they start. Releases before this one read a weekly rule whose end was
-- at or before its start as running past midnight into the following day; this release refuses such a
-- rule, so each stored one becomes two that say the same: its days from its start to 24:00, and, unless
-- it ended at 00:00, the following days (mon becomes tue, sun becomes mon) from 00:00 to its end. The
-- two take the old rule's place, and every other rule stays as it was.
--
-- Contracting: a release before this one can still save a rule running past midnight after this has
-- run, and this release cannot read that schedule back, so such a release has to have stopped.

WITH following_day (weekday, next_weekday, next_ordinal) AS (
    VALUES ('mon', 'tue', 2), ('tue', 'wed', 3), ('wed', 'thu', 4), ('thu', 'fri', 5),
           ('fri', 'sat', 6), ('sat', 'sun', 7), ('sun', 'mon', 1)
),
rules AS (
    SELECT schedules.id AS schedule_id,
           element.ordinal,
           element.weekly_rule,
           (element.weekly_rule ->> 'end')::time <= (element.weekly_rule ->> 'start')::time
               AS past_midnight
    FROM schedules
    CROSS JOIN LATERAL jsonb_array_elements(schedules.definition -> 'weekly')
        WITH ORDINALITY AS element (weekly_rule, ordinal)
),
split AS (
    -- Every rule, one running past midnight cut off at 24:00.
    SELECT schedule_id, ordinal, 1 AS piece,
           CASE WHEN past_midnight THEN jsonb_set(weekly_rule, '{end}', '"24:00"')
                ELSE weekly_rule END AS weekly_rule
    FROM rules
    UNION ALL
    -- What ran past midnight, on the following days.
    SELECT schedule_id, ordinal, 2 AS piece,
           jsonb_build_object(
               'days', (
                   SELECT jsonb_agg(following_day.next_weekday ORDER BY following_day.next_ordinal)
                   FROM jsonb_array_elements_text(rules.weekly_rule -> 'days') AS named (weekday)
                   JOIN following_day ON following_day.weekday = named.weekday
               ),
               'start', '00:00',
               'end', rules.weekly_rule -> 'end'
           )
    FROM rules
    WHERE past_midnight AND weekly_rule ->> 'end' <> '00:00'
)
UPDATE schedules
SET definition = jsonb_set(schedules.definition, '{weekly}', rewritten.weekly)
FROM (
    SELECT schedule_id, jsonb_agg(weekly_rule ORDER BY ordinal, piece) AS weekly
    FROM split
    GROUP BY schedule_id
) AS rewritten
WHERE schedules.id = rewritten.schedule_id
  AND schedules.id IN (SELECT schedule_id FROM rules WHERE past_midnight);
