-- An organisation's voice bot may be reached over plain ws:// at an address written out in a private range.
--
-- 0032 let plain `ws://` reach a loopback address written out and nothing else, as the coarse half of the
-- rule Rust enforces. A deployment may now name private networks a bot is reached on over plain `ws://`
-- (`SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS`), for a bot on a machine of the operator's own with no
-- certificate. Which networks those are is the process's setting, which this constraint cannot read, so the
-- coarse half widens to the ceiling that setting may ever name: an IPv4 address written out in 10.0.0.0/8,
-- 172.16.0.0/12, 192.168.0.0/16 (RFC 1918) or 100.64.0.0/10 (RFC 6598), or an IPv6 one in fc00::/7
-- (RFC 4193). A name, a public address and link-local stay refused here, so a row written by anything but
-- that code path still cannot point a caller's voice at the internet in clear text. Whether the address is
-- in a network the operator actually named is checked in Rust (`voice_bots::check_bot_endpoint`).
--
-- The operator's own bot (`deployment_voice_bot`, 0055) never had a plain-ws constraint of its own, so it
-- needs nothing here.
--
-- Expanding: a wider CHECK. An older release reads such a row as it reads any endpoint (it parses the
-- address and never re-checks it at read time), and it refuses to save one, as it always did. It carries 67
-- from the contracting migration 67.
ALTER TABLE voice_bots DROP CONSTRAINT voice_bots_plain_ws_is_loopback;
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_plain_ws_is_loopback_or_private CHECK (
    endpoint NOT LIKE 'ws://%'
    OR endpoint ~* (
        '^ws://('
        || '127\.[0-9.]+'
        || '|\[::1\]'
        || '|10\.[0-9.]+'
        || '|172\.(1[6-9]|2[0-9]|3[01])\.[0-9.]+'
        || '|192\.168\.[0-9.]+'
        || '|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9.]+'
        || '|\[f[cd][0-9a-f]{2}:[0-9a-f:.]*\]'
        || ')(:[0-9]+)?([/?#]|$)'
    )
);
