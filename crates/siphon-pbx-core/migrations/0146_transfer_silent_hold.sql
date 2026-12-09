-- Whether an organisation with no transfer hold prompt asks for silence while its voice bot consults a
-- destination (a warm transfer). Without a prompt and without this, the caller hears the regional ringback
-- tone, so the line does not sound dead; with it, they hear nothing, as every organisation did before.
--
-- Expanding: a column with a default on `tenants` that an older release neither reads nor writes. Such a
-- release plays silence for an organisation with no prompt, whatever this says. It carries 145 from the
-- contracting migration 145.
ALTER TABLE tenants
    ADD COLUMN transfer_silent_hold boolean NOT NULL DEFAULT false;
