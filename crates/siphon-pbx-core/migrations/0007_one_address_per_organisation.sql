-- One e-mail address per organisation rather than per siphon-pbx: the same person can administer two
-- organisations, with an account and a password in each. users_tenant_email_key (0005) still keeps an
-- address to one account within an organisation.
--
-- Contracting: a release that looks accounts up by address alone, across every organisation, would
-- find two accounts for one address once this allows them, so such a release has to have stopped.

DROP INDEX users_email_key;
