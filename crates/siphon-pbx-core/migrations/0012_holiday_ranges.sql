-- Holidays cover a range of dates, and optionally only some hours of each. Releases before this one
-- stored a holiday as one date, { "name", "date", "annual" }; this release reads { "name", "from",
-- "to", "annual" }, with "hours" only when a holiday has them, and refuses a holiday with a "date". So
-- each stored holiday becomes a range from its date to the same date, which covers the same whole day.
-- Its name, whether it is annual and its place among the schedule's holidays stay as they were, and a
-- schedule without such a holiday is left alone.
--
-- Contracting: a release before this one cannot read a holiday once this has run, and a holiday it
-- saves afterwards has a date this release cannot read, so such a release has to have stopped.

UPDATE schedules
SET definition = jsonb_set(schedules.definition, '{holidays}', rewritten.holidays)
FROM (
    SELECT schedules.id AS schedule_id,
           jsonb_agg(
               CASE WHEN element.holiday ? 'date'
                    THEN (element.holiday - 'date')
                         || jsonb_build_object('from', element.holiday -> 'date',
                                               'to', element.holiday -> 'date')
                    ELSE element.holiday END
               ORDER BY element.ordinal
           ) AS holidays
    FROM schedules
    CROSS JOIN LATERAL jsonb_array_elements(schedules.definition -> 'holidays')
        WITH ORDINALITY AS element (holiday, ordinal)
    GROUP BY schedules.id
    HAVING bool_or(element.holiday ? 'date')
) AS rewritten
WHERE schedules.id = rewritten.schedule_id;
