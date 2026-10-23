-- The deployment's own country and network (ASN) rules: the operator's, the same for every organisation, its
-- web interface, the console, its calls and its phones' registrations.
--
-- One row per entry of one list. `kind` names the list's dimension, `action` whether it allows or denies, and
-- `value` the entry: an ISO 3166 alpha-2 country code or an autonomous system number written out in decimal,
-- or `UNK` in either for an address the database cannot place. What the rows mean is decided in Rust
-- (`geo::decide`): a deny entry that holds the address refuses it, and a non-empty allow list admits only
-- what it holds. A dimension whose database is not loaded has its rules ignored, which fails open.
--
-- Expanding: a new table an older release neither reads nor writes, so such a release simply enforces no
-- geo rules. It carries 67 from the contracting migration 67.
CREATE TABLE geo_rules (
    kind text NOT NULL CHECK (kind IN ('country', 'asn')),
    action text NOT NULL CHECK (action IN ('allow', 'deny')),
    value text NOT NULL CHECK (
        value = 'UNK'
        OR (kind = 'country' AND value ~ '^[A-Z]{2}$')
        OR (kind = 'asn' AND value ~ '^[0-9]{1,10}$')
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, action, value)
);
