-- The announcement endpoint the deployment's operator provides for every organisation.
--
-- A remote announcement block in any organisation may name this endpoint beside the organisation's own
-- (`announcement_endpoints`). It is the counterpart of the voice bot the operator provides
-- (`deployment_voice_bot`, migration 55), and kept apart for the same reasons.
--
-- **A table of its own, not an `announcement_endpoints` row with no organisation.** Every read of an
-- organisation's endpoints filters on `tenant_id`, and `(tenant_id, name)` and `(tenant_id, id)` mean "whose
-- endpoint this is" everywhere else: the organisation's list, its name uniqueness, its delete guard and its
-- directory. A row that belongs to nobody would have to be taught to each of them. Kept apart, none of them
-- can see it, and the shape can say what it is: one row, reached at an https address, always with a signing
-- secret.
--
-- **Always with a signing secret.** It serves every organisation's calls, and the secret is what tells this
-- deployment's requests from a stranger's. Sealed under the master key, bound to this table, this column and
-- the row's own id, so a value lifted out of an organisation's endpoint does not open here.
--
-- `context` says how much of a call the endpoint is told, with an organisation endpoint's values. Because it
-- serves every organisation, `organisation` and `full` tell it the calling organisation's own details.
-- `organisations_may_add_endpoints` is the operator's decision whether an organisation may add endpoints of
-- its own: off, an organisation cannot add one or move one it has, and the endpoints it already has keep
-- working. Removing the endpoint is refused while it is off (`deployment_announcement_endpoint::delete`).
--
-- One row at most: the key is a boolean that can only be true.
--
-- Expanding: it only adds a table, which no older release reads. An older release sends such a block to its
-- unavailable port, as it does for an endpoint it does not know. `compatible_from` stays at 90.
CREATE TABLE deployment_announcement_endpoint (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    -- What a flow names it by, and what its signing secret is sealed to. A random uuid like every endpoint's,
    -- so it can never be mistaken for one of an organisation's.
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80 AND name !~ '[[:cntrl:]]'),
    url text NOT NULL CHECK (char_length(url) <= 2048 AND url ~ '^https://[^/?#@[:space:]]+'),
    signing_secret bytea NOT NULL CHECK (octet_length(signing_secret) > 0),
    context text NOT NULL DEFAULT 'full' CHECK (context IN ('none', 'organisation', 'full')),
    organisations_may_add_endpoints boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
