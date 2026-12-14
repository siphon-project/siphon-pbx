-- The path prefix a sign-in ceremony's redirect URI carried.
--
-- A trusted proxy may serve the console under a prefix (`/pbx`), and the redirect URI sent to the identity
-- provider then holds it. The provider requires the token request to repeat that URI exactly, and the
-- callback is a different request, so the ceremony keeps the prefix it started with. Empty when the console
-- is served from the root.
--
-- **Expanding.** A column with a default the release before it never reads.
ALTER TABLE oidc_sign_ins
    ADD COLUMN redirect_prefix text NOT NULL DEFAULT '';
