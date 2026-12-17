-- WhatsApp Business Calling: the numbers an organisation takes WhatsApp calls on.
--
-- Meta delivers every business number's calls from one shared set of networks to the deployment's one SIP
-- TLS listener, and names the number in the Request-URI. That number is the only thing that says which
-- organisation a call is for, so it is **unique across the deployment**: two organisations holding one
-- would leave a call with two organisations to choose between. Teams is the opposite (a derived-trunk FQDN
-- already names the organisation, so its numbers are unique per organisation only); WhatsApp has no such
-- name, which is why the number itself is the key.
--
-- **The number must be one the organisation owns** (`organisation_numbers`). That list holds spans, which
-- no foreign key can point into, so `whatsapp::bind` checks it in the binding's own transaction, under the
-- same row lock a number's removal takes, and `numbers::remove` refuses to remove an entry a WhatsApp number
-- still sits in. The CHECK says what shape a number is, so neither path can write one the other would read
-- differently.
--
-- No password is kept: Meta's SIP credential is only used for calls this PBX places toward WhatsApp, which
-- is a later change, and a column nothing reads would be a dead field.
--
-- Expanding: a new table the release before it never reads. An older release simply serves no WhatsApp
-- call. `compatible_from` is 156, the previous migration's.
CREATE TABLE whatsapp_numbers (
    -- The E.164 number in `+` and digits, as `whatsapp::check_number` writes it: 7 to 15 digits, the first
    -- not 0, which is the range `organisation_numbers` can hold.
    number text PRIMARY KEY,
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT whatsapp_numbers_number_is_e164 CHECK (number ~ '^\+[1-9][0-9]{6,14}$')
);
CREATE INDEX whatsapp_numbers_tenant ON whatsapp_numbers (tenant_id);

COMMENT ON TABLE whatsapp_numbers IS
    'A number an organisation takes WhatsApp calls on: a call from Meta''s networks to this number is this '
    'organisation''s, and runs the flow that claims it, else the organisation''s catch-all.';
