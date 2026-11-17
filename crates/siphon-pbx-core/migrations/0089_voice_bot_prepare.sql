-- Where a voice bot is told about a call before it is answered, and where the bot may ask the media
-- connection to go.
--
-- `prepare_url` is an address the PBX posts a call's brief to while the caller is still ringing, so the
-- bot can get ready. The coarse half of the rule Rust enforces (`voice_bots::check_prepare_url`): `https`
-- anywhere, plain `http` only to a loopback address or an address written out in the private ranges 0070
-- allows for `ws://`, at most 512 characters, no credentials, no query string and no fragment. Whether a
-- private address is one the operator actually named is checked in Rust.
--
-- `instance_domain` is the DNS suffix under which the bot may name the instance that takes the media
-- connection: a bare lowercase name of at least two labels, with no scheme, port or wildcard, and not an
-- IP address (its last label is not all digits). Matching a host against it is done in Rust
-- (`voice_bots::InstanceDomain::covers`), on a label boundary.
--
-- Both are NULL until somebody sets them, on the organisations' bots and on the operator's own.
--
-- Expanding: nullable columns no older release reads. An older release writing a bot names neither, so
-- the row keeps the values it had. `compatible_from` stays at 85.
ALTER TABLE voice_bots
    ADD COLUMN prepare_url text,
    ADD COLUMN instance_domain text;

ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_prepare_url_shape CHECK (
    prepare_url IS NULL
    OR (
        char_length(prepare_url) <= 512
        AND prepare_url !~ '[[:space:][:cntrl:]]'
        AND prepare_url !~ '[?#]'
        AND prepare_url !~* '^https?://[^/]*@'
        AND (
            prepare_url ~* '^https://[^/]+'
            OR prepare_url ~* (
                '^http://('
                || '127\.[0-9.]+'
                || '|\[::1\]'
                || '|10\.[0-9.]+'
                || '|172\.(1[6-9]|2[0-9]|3[01])\.[0-9.]+'
                || '|192\.168\.[0-9.]+'
                || '|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9.]+'
                || '|\[f[cd][0-9a-f]{2}:[0-9a-f:.]*\]'
                || ')(:[0-9]+)?(/|$)'
            )
        )
    )
);

ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_instance_domain_shape CHECK (
    instance_domain IS NULL
    OR (
        char_length(instance_domain) <= 253
        AND instance_domain ~ '^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
        AND instance_domain !~ '\.[0-9]+$'
    )
);

ALTER TABLE deployment_voice_bot
    ADD COLUMN prepare_url text,
    ADD COLUMN instance_domain text;

ALTER TABLE deployment_voice_bot ADD CONSTRAINT deployment_voice_bot_prepare_url_shape CHECK (
    prepare_url IS NULL
    OR (
        char_length(prepare_url) <= 512
        AND prepare_url !~ '[[:space:][:cntrl:]]'
        AND prepare_url !~ '[?#]'
        AND prepare_url !~* '^https?://[^/]*@'
        AND (
            prepare_url ~* '^https://[^/]+'
            OR prepare_url ~* (
                '^http://('
                || '127\.[0-9.]+'
                || '|\[::1\]'
                || '|10\.[0-9.]+'
                || '|172\.(1[6-9]|2[0-9]|3[01])\.[0-9.]+'
                || '|192\.168\.[0-9.]+'
                || '|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9.]+'
                || '|\[f[cd][0-9a-f]{2}:[0-9a-f:.]*\]'
                || ')(:[0-9]+)?(/|$)'
            )
        )
    )
);

ALTER TABLE deployment_voice_bot ADD CONSTRAINT deployment_voice_bot_instance_domain_shape CHECK (
    instance_domain IS NULL
    OR (
        char_length(instance_domain) <= 253
        AND instance_domain ~ '^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$'
        AND instance_domain !~ '\.[0-9]+$'
    )
);
