-- What a caller hears while the organisation's voice bot consults a destination before connecting them
-- (a warm transfer): one of the organisation's own prompts, played in a loop until the destination has
-- answered for itself. Unset, the caller waits in silence.
--
-- The key is the pair (organisation, prompt), as a mailbox greeting's is, so a setting can never name
-- another organisation's prompt; and a prompt it names cannot be deleted under it (the console refuses
-- first, naming the setting, and this refuses too).
--
-- Expanding: a nullable column on `tenants` that an older release neither reads nor writes. Such a release
-- refuses a warm transfer, so nothing it does plays a hold prompt. It carries 79 from the contracting
-- migration 79.
ALTER TABLE tenants
    ADD COLUMN transfer_hold_prompt uuid,
    ADD CONSTRAINT tenants_transfer_hold_prompt_fkey
        FOREIGN KEY (id, transfer_hold_prompt) REFERENCES prompts (tenant_id, id);
