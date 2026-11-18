-- The flow a call placed from one extension runs, in place of the organisation's own outbound flow: how an
-- extension is kept from calling abroad, or sent out through another trunk. Null means the organisation's.
--
-- A composite key with the extension's organisation, as every other reference between rows is, so an
-- extension cannot name another organisation's flow. ON DELETE SET NULL on the flow column alone: deleting the
-- flow returns the extension to the organisation's flow, as it does for the organisation's own setting, and
-- never deletes the extension or clears its organisation.
--
-- Expanding: a nullable column no release before this one reads. `compatible_from` stays at the previous
-- migration's value.
ALTER TABLE extensions
    ADD COLUMN outbound_flow_id uuid,
    ADD CONSTRAINT extensions_tenant_outbound_flow_fkey
        FOREIGN KEY (tenant_id, outbound_flow_id) REFERENCES flows (tenant_id, id)
        ON DELETE SET NULL (outbound_flow_id);
