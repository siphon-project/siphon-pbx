-- Locking an account after repeated wrong passwords, and ending idle sessions.
--
-- password_failures counts wrong passwords per account across every address and every node, which the
-- per-address throttle (in memory, per node) cannot. `kind` is 'user' or 'operator'; `subject` is a keyed hash
-- of the normalised e-mail address (scoped to the organisation for a user), so an address that is no account
-- is counted the same as one that is, a locked reply says nothing about which accounts exist, and no e-mail
-- address is stored in clear here. `failures` and `window_started_at` are the count in the current window;
-- `locked_until` is set when the count reaches the limit, and the count then starts again.
--
-- deployment_security_policy is the one row every node reads the lockout and the idle timeouts from, written
-- at every start from the environment (like deployment_second_factor_policy), so a node that never read the
-- environment decides as the rest do. The defaults here are the release's own: 10 wrong passwords in 15
-- minutes lock password sign-in for 15 minutes, operator sessions end after 60 idle minutes, and an
-- organisation's sessions never end for idleness (0 is off). `subject_key` is the key the subject is hashed
-- under: made here, random, and the same on every node because it is in the database.
--
-- sessions.last_seen_at and operator_sessions.last_seen_at say when a session was last used, which an idle
-- timeout reads. A session that exists now starts from when it was made.
--
-- Expanding: new tables an older release never reads and columns with defaults, so it locks nothing and ends
-- nothing, as it never did. It carries 141 from the migration before it.
CREATE TABLE password_failures (
    kind text NOT NULL CHECK (kind IN ('user', 'operator')),
    subject bytea NOT NULL,
    failures integer NOT NULL DEFAULT 0 CHECK (failures >= 0),
    window_started_at timestamptz,
    locked_until timestamptz,
    PRIMARY KEY (kind, subject)
);

CREATE TABLE deployment_security_policy (
    only_row boolean PRIMARY KEY DEFAULT true CHECK (only_row),
    lockout_failures integer NOT NULL DEFAULT 10 CHECK (lockout_failures >= 1),
    lockout_window_minutes integer NOT NULL DEFAULT 15 CHECK (lockout_window_minutes >= 1),
    lockout_minutes integer NOT NULL DEFAULT 15 CHECK (lockout_minutes >= 1),
    operator_idle_minutes integer NOT NULL DEFAULT 60 CHECK (operator_idle_minutes >= 0),
    user_idle_minutes integer NOT NULL DEFAULT 0 CHECK (user_idle_minutes >= 0),
    subject_key bytea NOT NULL
        DEFAULT decode(replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''), 'hex')
);
INSERT INTO deployment_security_policy DEFAULT VALUES;

ALTER TABLE sessions ADD COLUMN last_seen_at timestamptz;
UPDATE sessions SET last_seen_at = created_at;
ALTER TABLE sessions ALTER COLUMN last_seen_at SET DEFAULT now();
ALTER TABLE sessions ALTER COLUMN last_seen_at SET NOT NULL;

ALTER TABLE operator_sessions ADD COLUMN last_seen_at timestamptz;
UPDATE operator_sessions SET last_seen_at = created_at;
ALTER TABLE operator_sessions ALTER COLUMN last_seen_at SET DEFAULT now();
ALTER TABLE operator_sessions ALTER COLUMN last_seen_at SET NOT NULL;
