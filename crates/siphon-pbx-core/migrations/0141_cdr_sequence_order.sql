-- A pull orders `cdrs` by `seq` alone. The writing transaction's id (`xid`) and the visibility horizon it served
-- are gone: that horizon is the oldest transaction running anywhere on the database server, so any long
-- transaction (another freeze, a sweep, a backup, another application's database) hid committed records from a
-- pull. Rows are now only inserted under one advisory lock (`cdr::insert`), which makes `seq` order the commit
-- order, so the last `seq` read is a cursor that cannot skip a row.
--
-- **Contracting**: it drops a column. `cdrs` has not been released, so nothing older reads it, and
-- `compatible_from` is 141 all the same, as the rule for a drop says.
DROP INDEX cdrs_by_position;
DROP INDEX cdrs_by_tenant_position;
ALTER TABLE cdrs DROP COLUMN xid;
CREATE INDEX cdrs_by_tenant_position ON cdrs (tenant_id, seq);
