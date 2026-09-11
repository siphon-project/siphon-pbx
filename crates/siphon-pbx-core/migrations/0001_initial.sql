-- The first schema. Every table holding configuration carries tenant_id: the product is
-- single-tenant for now, and adding tenancy later would be the most invasive migration a PBX can
-- have. `instances` is the one system-wide table: it lists running siphon-pbx processes, whichever
-- tenant their calls belong to.

CREATE TABLE tenants (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    name text NOT NULL,
    time_zone text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE users (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    email text NOT NULL,
    name text NOT NULL,
    -- PBKDF2-HMAC-SHA256, self-describing: algorithm, iterations, salt and derived key.
    password_hash text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE UNIQUE INDEX users_email_key ON users (lower(email));

-- Only a hash of the session token is stored, so reading this table does not let anyone sign in.
CREATE TABLE sessions (
    token_hash bytea PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL
);
CREATE INDEX sessions_expires_at ON sessions (expires_at);

-- An extension's number is its identity: flows and queues name extensions by number.
CREATE TABLE extensions (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    number text NOT NULL,
    name text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, number)
);

CREATE TABLE prompts (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL,
    duration_ms bigint NOT NULL,
    sample_rate integer NOT NULL,
    channels smallint NOT NULL,
    audio bytea NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE mailboxes (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL,
    greeting_prompt_id uuid REFERENCES prompts (id),
    max_message_secs integer,
    created_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

-- Documents the flow crate defines (a schedule, queue settings, a flow) are stored as the JSON the
-- API exchanges; their names are generated columns so uniqueness stays a database constraint.
CREATE TABLE schedules (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    definition jsonb NOT NULL,
    name text GENERATED ALWAYS AS (definition ->> 'name') STORED,
    override_state jsonb,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE toggles (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL,
    is_on boolean NOT NULL DEFAULT false,
    changed_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE queues (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    settings jsonb NOT NULL,
    name text GENERATED ALWAYS AS (settings ->> 'name') STORED,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

-- A flow is edited as a draft (revision counts saves, for optimistic concurrency) and published as
-- immutable versions; live_version is the one new calls enter.
CREATE TABLE flows (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    draft jsonb NOT NULL,
    name text GENERATED ALWAYS AS (draft ->> 'name') STORED,
    revision integer NOT NULL DEFAULT 1,
    live_version integer,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name)
);

CREATE TABLE flow_versions (
    flow_id uuid NOT NULL REFERENCES flows (id) ON DELETE CASCADE,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    version integer NOT NULL,
    document jsonb NOT NULL,
    published_at timestamptz NOT NULL DEFAULT now(),
    published_by uuid REFERENCES users (id) ON DELETE SET NULL,
    PRIMARY KEY (flow_id, version)
);

ALTER TABLE flows
    ADD CONSTRAINT flows_live_version_fkey
    FOREIGN KEY (id, live_version) REFERENCES flow_versions (flow_id, version)
    DEFERRABLE INITIALLY DEFERRED;

-- Which flow a dialled number enters: the inbound numbers of each flow's live version. A number
-- reaches exactly one flow on the whole system, so the key is the number alone.
CREATE TABLE flow_numbers (
    number text PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    flow_id uuid NOT NULL REFERENCES flows (id) ON DELETE CASCADE
);
CREATE INDEX flow_numbers_flow_id ON flow_numbers (flow_id);

-- Running siphon-pbx processes, each refreshing last_seen while it runs. A rolling upgrade runs
-- the old and the new release side by side; a migration that the old release cannot run against
-- waits until no such process is left (see migrate.rs).
CREATE TABLE instances (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    release text NOT NULL,
    schema_version integer NOT NULL,
    started_at timestamptz NOT NULL DEFAULT now(),
    last_seen timestamptz NOT NULL DEFAULT now()
);
