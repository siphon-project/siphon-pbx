-- The retention sweep deletes an organisation's audit rows by age, in batches: it needs `(tenant_id, at)` to find
-- the oldest ones without reading the whole log. Rows of no organisation (tenant_id NULL) are indexed too.
--
-- Expanding: it only adds an index. An older release neither reads nor needs it.
CREATE INDEX audit_log_tenant_at ON audit_log (tenant_id, at);
