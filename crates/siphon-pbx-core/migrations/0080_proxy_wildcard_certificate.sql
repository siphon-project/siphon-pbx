-- The deployment's wildcard certificate: one `*.<base>` certificate the TLS proxy obtains from its ACME
-- authority by a DNS-01 challenge through Route 53 or Cloudflare, and serves for every name one label under
-- the base. An organisation's hostname under the base then never gets a certificate of its own, so it never
-- appears in a certificate transparency log. No row, no wildcard: every name is issued on demand, as before.
--
-- `base` is the name the wildcard sits on, written without the `*.`. It is checked in Rust
-- (`wildcard_certificate::parse_base`), and here only for the shape of a lowercase DNS name of two labels or
-- more.
--
-- The DNS provider's secret is sealed under the master key, bound to this table, its column and the row's
-- own id, as a mail server's password is: `secret` is Route 53's secret access key or Cloudflare's API token,
-- and `zone_token` is Cloudflare's optional zone-read token. Route 53's region, access key id and hosted zone
-- id identify an account and a zone, not prove access to them, so they are kept as they are written.
--
-- One row at most: the key is a boolean that can only be true.
--
-- Expanding: a new table an older release neither reads nor writes, so such a release renders no wildcard
-- site and issues every name on demand. It carries 79 from the contracting migration 79.
CREATE TABLE proxy_wildcard_certificate (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    -- What the sealed values are bound to.
    id uuid NOT NULL UNIQUE,
    base text NOT NULL CHECK (
        char_length(base) BETWEEN 3 AND 251
        AND base ~ '^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$'
    ),
    provider text NOT NULL CHECK (provider IN ('route53', 'cloudflare')),
    region text CHECK (region ~ '^[a-z][a-z0-9-]{0,31}$'),
    access_key_id text CHECK (access_key_id ~ '^[A-Z0-9]{16,128}$'),
    hosted_zone_id text CHECK (hosted_zone_id ~ '^[A-Z0-9]{1,32}$'),
    secret bytea NOT NULL CHECK (octet_length(secret) > 0),
    zone_token bytea CHECK (octet_length(zone_token) > 0),
    -- Each provider's own fields, and none of the other's.
    CHECK (
        (provider = 'route53' AND region IS NOT NULL AND access_key_id IS NOT NULL
            AND zone_token IS NULL)
        OR (provider = 'cloudflare' AND region IS NULL AND access_key_id IS NULL
            AND hosted_zone_id IS NULL)
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now()
);
