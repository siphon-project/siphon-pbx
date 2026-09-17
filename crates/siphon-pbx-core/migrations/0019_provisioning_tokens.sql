-- One-time provisioning links. An administrator asks for one for an extension; the token in the link
-- is good once, for a few minutes, and fetching it returns the phone's configuration and spends it.
--
-- What that configuration carries is the extension's MD5 HA1, which authenticates as the extension
-- just as its password does. So the link is a credential, and is treated like one: only the SHA-256
-- of the token is stored (the link itself exists only in the answer that issued it), it expires on
-- its own, and it is spent on first use. Issuing a new one for an extension voids any earlier link
-- that has not been used, so a link left in a chat window stops working the moment a new one is made.
--
-- Expanding: it only adds a table.
CREATE TABLE extension_provisioning_tokens (
    token_hash bytea PRIMARY KEY,
    tenant_id uuid NOT NULL,
    number text NOT NULL,
    issued_by uuid REFERENCES users (id) ON DELETE SET NULL,
    issued_at timestamptz NOT NULL DEFAULT now(),
    expires_at timestamptz NOT NULL,
    used_at timestamptz,
    CHECK (expires_at > issued_at),
    FOREIGN KEY (tenant_id, number) REFERENCES extensions (tenant_id, number) ON DELETE CASCADE
);

-- At most one link an extension can still be provisioned with; issuing deletes the one before it.
CREATE UNIQUE INDEX extension_provisioning_tokens_one_open
    ON extension_provisioning_tokens (tenant_id, number) WHERE used_at IS NULL;
