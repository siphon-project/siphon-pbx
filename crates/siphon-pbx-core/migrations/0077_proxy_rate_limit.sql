-- The deployment's rate limit, which the TLS proxy enforces per address beside the address rules of 0076: at
-- most `events` requests from one address in any `window_seconds`, on every HTTPS site. No row, no limit.
--
-- One row at most: `id` is always true. The bounds are checked in Rust (`proxy_rules::RateLimit::check`) and
-- here as well, the floor included: fewer than 100 requests, or fewer than 100 a minute, could not carry the
-- console itself.
--
-- Expanding: a new table an older release neither reads nor writes, so such a release renders no limit into
-- the proxy. It carries 67 from the contracting migration 67.
CREATE TABLE proxy_rate_limit (
    id boolean PRIMARY KEY DEFAULT true CHECK (id),
    events integer NOT NULL CHECK (events BETWEEN 100 AND 100000),
    window_seconds integer NOT NULL CHECK (window_seconds BETWEEN 1 AND 3600),
    CHECK (events::bigint * 60 >= window_seconds::bigint * 100),
    updated_at timestamptz NOT NULL DEFAULT now()
);
