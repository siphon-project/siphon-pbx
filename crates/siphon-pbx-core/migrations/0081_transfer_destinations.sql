-- Where an organisation's voice bot may hand a caller on: its named transfer destinations, whether it may
-- also send a caller to any number, and the operator's say over that last one.
--
-- A destination is what a model chooses by name and what it is told about: its `name` (unique within the
-- organisation), its `description`, and the `modes` it may be reached in. Its `target` (an extension, a
-- number, a ring of extensions or a queue) is the PBX's and is never sent to a bot. The target's shape and
-- every name it holds are checked in Rust against the organisation's own extensions and queues
-- (`transfer_destinations::replace`); here only that it is an object.
--
-- `tenants.allow_any_number` is the organisation's choice, off by default. The operator can forbid it for
-- every organisation (`deployment_transfer_policy`, exactly one row, written here so a write can hold it): while
-- forbidden an organisation cannot turn it on, and one that had it on is treated as off, as an
-- organisation's own bots are when `organisations_may_add_bots` is off.
--
-- Expanding: two new tables and a defaulted column, none of which an older release reads or writes. Such a
-- release tells a bot no destinations. It carries 79 from the contracting migration 79.
CREATE TABLE transfer_destinations (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (name ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    description text NOT NULL CHECK (char_length(description) BETWEEN 1 AND 500),
    target jsonb NOT NULL CHECK (jsonb_typeof(target) = 'object'),
    modes text[] NOT NULL CHECK (
        cardinality(modes) BETWEEN 1 AND 3
        AND modes <@ ARRAY['cold', 'warm', 'refer']::text[]
    ),
    -- The order the administrator listed them in, which is the order a bot is told them in.
    position integer NOT NULL CHECK (position >= 0),
    PRIMARY KEY (tenant_id, name),
    UNIQUE (tenant_id, position)
);

ALTER TABLE tenants
    ADD COLUMN allow_any_number boolean NOT NULL DEFAULT false;

CREATE TABLE deployment_transfer_policy (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    organisations_may_allow_any_number boolean NOT NULL DEFAULT true,
    updated_at timestamptz NOT NULL DEFAULT now()
);

INSERT INTO deployment_transfer_policy DEFAULT VALUES;
