-- How an organisation's people dial: the country they are in, the prefixes that take a call out of it,
-- and the numbers that mean something special. Null until an administrator sets it, so a flow that
-- branches on where a number goes says it has no plan rather than guessing one.
ALTER TABLE tenants ADD COLUMN dialling_plan jsonb;
