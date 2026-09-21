-- The flow a call one of the organisation's own phones places runs, unless the extension names its
-- own. Null until an administrator chooses one, and a call that finds none is refused rather than
-- placed on a guess.
--
-- ON DELETE SET NULL, not CASCADE: deleting the flow must not delete the organisation, and an
-- organisation with no outbound flow simply places no outbound calls.
ALTER TABLE tenants ADD COLUMN outbound_flow_id uuid REFERENCES flows (id) ON DELETE SET NULL;
