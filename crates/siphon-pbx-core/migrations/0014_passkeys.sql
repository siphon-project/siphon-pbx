-- Passkeys: signing in without a password, for an organisation's users and for operators. Each kind of
-- account keeps its passkeys and their ceremonies in tables of its own, as it keeps its sessions, and its
-- rows go with the account.
--
-- Expanding: a release before it knows nothing of passkeys and signs nobody in with one, so it runs against
-- this schema as it did.

-- A passkey: the credential id its authenticator made, its COSE public key and algorithm, the signature
-- counter the authenticator last reported, the name its owner gave it, the transports the browser said it
-- is reached over, and the hostname (the RP ID) it was registered on, the only one it signs in on. A
-- credential id is registered once for each kind of account (WebAuthn section 7.1). A user's passkey
-- belongs to their organisation.
CREATE TABLE passkeys (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    user_id uuid NOT NULL,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    credential_id bytea NOT NULL UNIQUE CHECK (octet_length(credential_id) BETWEEN 1 AND 1023),
    public_key bytea NOT NULL,
    algorithm integer NOT NULL CHECK (algorithm IN (-7, -8, -257)),
    sign_count bigint NOT NULL CHECK (sign_count BETWEEN 0 AND 4294967295),
    name text NOT NULL,
    transports text[] NOT NULL,
    rp_id text NOT NULL,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz,
    FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX passkeys_user_id ON passkeys (user_id);

CREATE TABLE operator_passkeys (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    operator_id uuid NOT NULL REFERENCES operators (id) ON DELETE CASCADE,
    credential_id bytea NOT NULL UNIQUE CHECK (octet_length(credential_id) BETWEEN 1 AND 1023),
    public_key bytea NOT NULL,
    algorithm integer NOT NULL CHECK (algorithm IN (-7, -8, -257)),
    sign_count bigint NOT NULL CHECK (sign_count BETWEEN 0 AND 4294967295),
    name text NOT NULL,
    transports text[] NOT NULL,
    rp_id text NOT NULL,
    created_at timestamptz NOT NULL,
    last_used_at timestamptz
);
CREATE INDEX operator_passkeys_operator_id ON operator_passkeys (operator_id);

-- A ceremony: only the SHA-256 of the challenge a browser was given, what the ceremony is for, the hostname
-- it was started on and when it expires. Each works once: finishing one deletes it, whatever became of it.
-- Registering names the account it adds a passkey to; signing in names none, since the passkey says whose it
-- is. A user's ceremony belongs to the organisation it was started for, like a session.
CREATE TABLE passkey_ceremonies (
    challenge_hash bytea PRIMARY KEY,
    purpose text NOT NULL CHECK (purpose IN ('registration', 'sign_in')),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    user_id uuid,
    rp_id text NOT NULL,
    expires_at timestamptz NOT NULL,
    CHECK ((purpose = 'registration') = (user_id IS NOT NULL)),
    FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX passkey_ceremonies_expires_at ON passkey_ceremonies (expires_at);
-- Starting a sign-in needs no session, so the sign-ins waiting on an organisation are counted before
-- another is kept, and refused past a limit.
CREATE INDEX passkey_ceremonies_sign_ins ON passkey_ceremonies (tenant_id) WHERE purpose = 'sign_in';

CREATE TABLE operator_passkey_ceremonies (
    challenge_hash bytea PRIMARY KEY,
    purpose text NOT NULL CHECK (purpose IN ('registration', 'sign_in')),
    operator_id uuid REFERENCES operators (id) ON DELETE CASCADE,
    rp_id text NOT NULL,
    expires_at timestamptz NOT NULL,
    CHECK ((purpose = 'registration') = (operator_id IS NOT NULL))
);
CREATE INDEX operator_passkey_ceremonies_expires_at ON operator_passkey_ceremonies (expires_at);
