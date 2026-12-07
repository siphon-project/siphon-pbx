-- Requiring a second factor, by deployment or by organisation.
--
-- How a session was made, kept on the session: a sign-in through an identity provider is exempt from the
-- requirement (the provider's own factor stands in for it) and the same account signing in with a password
-- is not, so the requirement has to know which one this session is. 'invite' is a session made by
-- accepting an invite (setting an organisation up, joining it), which proves a password was just chosen.
-- A session an older release makes takes the default, which is the strictest reading.
--
-- tenants.second_factor_required_at is the moment an administrator turned the requirement on for the
-- organisation (null: they did not). The deployment's own switches are the environment's, and are written
-- to the one row of deployment_second_factor_policy at every start: when a switch was first seen on (so
-- the grace of an account starts there, and starts again if the switch is turned off and on), the grace in
-- days, and the host an operator's passkeys are made for (so a passkey made for an address the console
-- no longer answers on does not count as a second factor).
--
-- Expanding: new columns with defaults and a new table an older release never reads, so it requires
-- nothing, as it never did. It carries 141 from the migration before it.
ALTER TABLE sessions
    ADD COLUMN signed_in_with text NOT NULL DEFAULT 'password'
    CHECK (signed_in_with IN ('password', 'passkey', 'sso', 'invite'));
ALTER TABLE operator_sessions
    ADD COLUMN signed_in_with text NOT NULL DEFAULT 'password'
    CHECK (signed_in_with IN ('password', 'passkey', 'sso', 'invite'));

ALTER TABLE tenants ADD COLUMN second_factor_required_at timestamptz;

CREATE TABLE deployment_second_factor_policy (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    operators_since timestamptz,
    organisations_since timestamptz,
    grace_days integer NOT NULL DEFAULT 14 CHECK (grace_days BETWEEN 0 AND 3650),
    operator_relying_party_id text
);
INSERT INTO deployment_second_factor_policy DEFAULT VALUES;
