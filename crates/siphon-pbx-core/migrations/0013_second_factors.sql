-- A second sign-in factor from an authenticator app, for an organisation's users and for operators.
-- Each kind of account keeps it in tables of its own, as it keeps its sessions, and its rows go with
-- the account.
--
-- Contracting, though it only adds tables: a release before it knows nothing of second factors and
-- signs an account in with its password alone, so while one still runs, an account that turns a second
-- factor on could be signed in without it. Such a release has to have stopped before this applies, and
-- it refuses to start against a schema that has it.

-- The authenticator app's secret: 20 random bytes, sealed under the master key for the table, the
-- column and the account's id. Until a code proves the app holds it, confirmed_at is empty and the
-- factor is not asked for. last_used_step is the last 30-second step a code was accepted for; a code
-- for that step or an earlier one is refused. wrong_codes counts the wrong codes in a row, from the app
-- or recovery codes, over every pending sign-in of the account: the tenth locks the factor until
-- locked_until and starts the count over, and a right code starts it over too.
CREATE TABLE second_factors (
    user_id uuid PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    secret bytea NOT NULL,
    created_at timestamptz NOT NULL,
    confirmed_at timestamptz,
    last_used_step bigint,
    wrong_codes integer NOT NULL DEFAULT 0,
    locked_until timestamptz
);

CREATE TABLE operator_second_factors (
    operator_id uuid PRIMARY KEY REFERENCES operators (id) ON DELETE CASCADE,
    secret bytea NOT NULL,
    created_at timestamptz NOT NULL,
    confirmed_at timestamptz,
    last_used_step bigint,
    wrong_codes integer NOT NULL DEFAULT 0,
    locked_until timestamptz
);

-- Recovery codes, each working once. Only their SHA-256 is kept.
CREATE TABLE recovery_codes (
    user_id uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    code_hash bytea NOT NULL,
    used_at timestamptz,
    PRIMARY KEY (user_id, code_hash)
);

CREATE TABLE operator_recovery_codes (
    operator_id uuid NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
    code_hash bytea NOT NULL,
    used_at timestamptz,
    PRIMARY KEY (operator_id, code_hash)
);

-- A sign-in whose password was right and whose code is still to come: only a hash of its token, when
-- it expires, and how many wrong codes it has had. A user's belongs to the organisation it was started
-- for, like a session.
CREATE TABLE pending_sign_ins (
    token_hash bytea PRIMARY KEY,
    user_id uuid NOT NULL,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL,
    failed_attempts integer NOT NULL DEFAULT 0,
    FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX pending_sign_ins_expires_at ON pending_sign_ins (expires_at);

CREATE TABLE operator_pending_sign_ins (
    token_hash bytea PRIMARY KEY,
    operator_id uuid NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
    expires_at timestamptz NOT NULL,
    failed_attempts integer NOT NULL DEFAULT 0
);
CREATE INDEX operator_pending_sign_ins_expires_at ON operator_pending_sign_ins (expires_at);
