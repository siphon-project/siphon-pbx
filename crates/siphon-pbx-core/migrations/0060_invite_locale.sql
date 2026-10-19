-- The language an organisation's invite was issued in: its first administrator's own language once they
-- accept it, as if they had chosen it themselves. Null means nobody chose, and they fall back as every user
-- does (the organisation's default, then the browser, then English). Listed here as well as in the release,
-- as the other language columns are.
--
-- Expanding: a nullable column no older release reads. Such a release accepts the invite without it, and the
-- administrator starts with no language chosen, as they did before.
ALTER TABLE tenant_invites ADD COLUMN locale text CHECK (locale IN ('en', 'nl'));
