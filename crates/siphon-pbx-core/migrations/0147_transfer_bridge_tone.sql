-- Whether a warm transfer beeps to the caller when its destination takes the call, just before the two are
-- joined, so a caller who was on hold hears that the line is about to change hands. Off for every organisation
-- until it opts in: a deployment that does not ask hears what it always did.
--
-- Expanding: a column with a default on `tenants` that an older release neither reads nor writes. Such a
-- release joins the caller without a beep, whatever this says. It carries 145 from the contracting migration
-- 145.
ALTER TABLE tenants
    ADD COLUMN transfer_bridge_tone boolean NOT NULL DEFAULT false;
