-- An organisation's announcement endpoints: HTTPS addresses a remote announcement asks, per call, for the
-- audio to play.
--
-- `url` is an absolute https address with no user name or password (checked in Rust, where it can be
-- parsed; the CHECK here is the coarse half, so a row inserted by anything else is refused too).
-- `bearer_token` is sealed under the master key (`seal.rs`) to this table, this column and this row, so a
-- sealed value lifted into another row does not open there. Null when the endpoint takes no token.
-- `context` says how much of the call the endpoint is told, with the same values a voice bot's has
-- (`none`, `organisation`, `full`). It defaults to `full`: the point of an endpoint is to be told which call
-- it is on.
--
-- Names are the organisation's own space and unique in it, enforced here so two administrators saving the
-- same name at once cannot both win. `(tenant_id, id)` is unique so a later table can reference an endpoint
-- through a composite key and never name another organisation's.
--
-- Expanding: a new table no older release reads. `compatible_from` stays at 85.
CREATE TABLE announcement_endpoints (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL,
    url text NOT NULL CHECK (char_length(url) <= 2048 AND url ~ '^https://[^/?#@[:space:]]+'),
    bearer_token bytea,
    context text NOT NULL DEFAULT 'full' CHECK (context IN ('none', 'organisation', 'full')),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT announcement_endpoints_tenant_id_name_key UNIQUE (tenant_id, name),
    CONSTRAINT announcement_endpoints_tenant_id_id_key UNIQUE (tenant_id, id)
);
