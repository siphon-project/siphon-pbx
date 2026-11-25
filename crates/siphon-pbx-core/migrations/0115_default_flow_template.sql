-- The flow the deployment's operator made the default-flow template: a snapshot of the live version of one
-- organisation's flow, taken when the operator chose it, which every default flow is made from while it is set
-- (`new_organisation_flow`). With none stored the default is the one built in, exactly as it always was.
--
-- **A snapshot, never a link.** The document is a copy: editing, republishing or deleting the flow it came from,
-- or the organisation, changes nothing here. So the source's ids are kept as facts about where it came from and
-- name nothing (no foreign keys).
--
-- `document_sha256` is the SHA-256 of the document as Postgres renders it (`jsonb` as text, which fixes the key
-- order and the spacing), the same form a flow version's hash is taken in, in `default_flow_version`'s
-- `template/<hex>`: a changed template is a different default, so an organisation made from the old one is behind.
--
-- One row at most: the key is a boolean that can only be true, as the operator's bot's is.
--
-- Expanding: it only adds a table, which no older release reads. An older release makes the built-in default
-- flow, as it always did. `compatible_from` stays at 106.
CREATE TABLE deployment_default_flow_template (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    document jsonb NOT NULL,
    document_sha256 bytea NOT NULL CHECK (octet_length(document_sha256) = 32),
    source_organisation_id uuid NOT NULL,
    source_flow_id uuid NOT NULL,
    source_version integer NOT NULL CHECK (source_version >= 1),
    -- The operator as they were when they set it; the account may be gone since.
    set_by_operator_id uuid NOT NULL,
    set_by_name text NOT NULL,
    set_at timestamptz NOT NULL DEFAULT now()
);
