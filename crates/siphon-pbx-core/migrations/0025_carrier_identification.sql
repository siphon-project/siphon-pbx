-- How the carrier recognises a call this trunk places as ours, which decides what the `From` user
-- part of a call out carries.
--
-- 'number': the number the flow chose to present, which is what a carrier that looks its source up by
-- that user expects — one answered "no network found for src number" to anything else.
-- 'account': the account this trunk authenticates as, which is what a carrier that identifies an
-- endpoint by the `From` user instead of by address expects — one whose endpoint is named after the
-- account matched nothing and challenged the INVITE for ever, however correct the digest was.
--
-- No carrier needs both, and which one a carrier needs is a property of that carrier, so it is a
-- setting of the trunk rather than a default. The number to show the called party rides
-- `P-Asserted-Identity` either way.
--
-- NOT NULL DEFAULT 'number': every trunk stored before this keeps what it does today.
--
-- Expanding: a release that knows nothing of the column never reads or writes it, and its inserts take
-- the default.
ALTER TABLE trunks ADD COLUMN carrier_identifies_us_by text NOT NULL DEFAULT 'number'
    CHECK (carrier_identifies_us_by IN ('number', 'account'));

-- Only a trunk with an account of its own can be recognised by one: a trunk authenticated by source
-- address has no username to put in the `From` user.
ALTER TABLE trunks ADD CONSTRAINT trunks_identified_by_account_needs_digest
    CHECK (carrier_identifies_us_by <> 'account' OR authentication = 'digest');
