-- Which default flow produced a flow, and exactly what it was: the version of the default (which shape of
-- flow it is) and the SHA-256 of the document as it was published. The operator's "bring organisations up to
-- the current default" compares the live version's hash with this one, so a flow somebody edited since is
-- never rewritten.
--
-- Both are null for every flow that is not a provisioned default, and for every default provisioned before
-- this migration: those have no provenance and are never updated by the action.
--
-- Expanding: two nullable columns. An older release names its columns when it reads or writes a flow and
-- leaves these out. `compatible_from` stays at 106.
ALTER TABLE flows
    ADD COLUMN default_flow_version text,
    ADD COLUMN default_flow_sha256 bytea,
    ADD CONSTRAINT flows_default_flow_provenance_complete CHECK (
        (default_flow_version IS NULL) = (default_flow_sha256 IS NULL)
    );
