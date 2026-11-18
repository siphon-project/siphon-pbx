-- An announcement endpoint is asked with a signed request, as a recording receiver is, instead of a bearer
-- token: the PBX sends `X-Siphon-Timestamp` and `X-Siphon-Signature`, an HMAC-SHA256 over the timestamp and
-- the exact body, so the endpoint can tell the request came from this PBX and was not altered or replayed.
--
-- `signing_secret` is sealed under the master key (`seal.rs`) to this table, this column and this row, as
-- the token was. It is nullable because an endpoint that existed before this migration has none: such an
-- endpoint is not called at all (an unsigned request is never sent) until its organisation rotates a secret
-- for it, which is shown once.
--
-- **Contracting.** The release before this selects `bearer_token`, so once it is dropped that release fails
-- every read of the table. `compatible_from` is therefore 90, and rolling back below it is a dump restore,
-- not an image swap.
ALTER TABLE announcement_endpoints DROP COLUMN bearer_token;
ALTER TABLE announcement_endpoints ADD COLUMN signing_secret bytea;
