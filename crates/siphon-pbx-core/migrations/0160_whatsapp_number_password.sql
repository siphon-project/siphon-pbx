-- WhatsApp Business Calling: the SIP password Meta issues for a business number, so the number can place
-- calls to WhatsApp users as well as take them.
--
-- Sealed under the master key exactly as a trunk's password is (`seal.rs`), with the number as the row it is
-- bound to, so it opens only in this column of this row. **Nullable**: a number without one still takes
-- WhatsApp calls (inbound needs no credential, Meta is recognised by its network) and only cannot place
-- them, which is what an organisation that never pastes one gets.
--
-- Expanding: a nullable column the release before it never reads; it simply never places a call to WhatsApp.
ALTER TABLE whatsapp_numbers ADD COLUMN password bytea;

COMMENT ON COLUMN whatsapp_numbers.password IS
    'The SIP password Meta issued for the business number, sealed under the master key with the number as '
    'its row. NULL: the number takes WhatsApp calls but cannot place them. Never returned by the API.';
