-- The language the app speaks to each person: a user's own choice, an operator's own choice, and the
-- language an organisation's people see until they choose one. Null means nobody has chosen, and the app
-- falls back (a user to the organisation's default, then to what the browser asks for, then English).
--
-- The languages are listed here as well as in the release, so a row written past the release cannot name a
-- language the app has no text for.
--
-- Expanding: it only adds nullable columns, which no older release reads. `compatible_from` stays at 47.
ALTER TABLE users ADD COLUMN locale text CHECK (locale IN ('en', 'nl'));
ALTER TABLE operators ADD COLUMN locale text CHECK (locale IN ('en', 'nl'));
ALTER TABLE tenants ADD COLUMN default_locale text CHECK (default_locale IN ('en', 'nl'));
