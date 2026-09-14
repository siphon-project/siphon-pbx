-- References between rows never cross organisations. Every write already takes its organisation from
-- the session or the number it acts for, so no existing row changes; a bug that mixed two
-- organisations now fails as a constraint violation instead of linking one organisation's data to
-- another's.
--
-- Expanding: each single-column foreign key is replaced, in this one transaction, by a composite key
-- with the same action, so nothing a release before this one writes is refused.

ALTER TABLE users ADD CONSTRAINT users_tenant_id_id_key UNIQUE (tenant_id, id);
ALTER TABLE flows ADD CONSTRAINT flows_tenant_id_id_key UNIQUE (tenant_id, id);
ALTER TABLE prompts ADD CONSTRAINT prompts_tenant_id_id_key UNIQUE (tenant_id, id);

ALTER TABLE sessions
    DROP CONSTRAINT sessions_user_id_fkey,
    ADD CONSTRAINT sessions_tenant_user_fkey
        FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE CASCADE;

ALTER TABLE flow_versions
    DROP CONSTRAINT flow_versions_flow_id_fkey,
    ADD CONSTRAINT flow_versions_tenant_flow_fkey
        FOREIGN KEY (tenant_id, flow_id) REFERENCES flows (tenant_id, id) ON DELETE CASCADE,
    DROP CONSTRAINT flow_versions_published_by_fkey,
    ADD CONSTRAINT flow_versions_tenant_published_by_fkey
        FOREIGN KEY (tenant_id, published_by) REFERENCES users (tenant_id, id)
        ON DELETE SET NULL (published_by);

ALTER TABLE flow_numbers
    DROP CONSTRAINT flow_numbers_flow_id_fkey,
    ADD CONSTRAINT flow_numbers_tenant_flow_fkey
        FOREIGN KEY (tenant_id, flow_id) REFERENCES flows (tenant_id, id) ON DELETE CASCADE;

ALTER TABLE mailboxes
    DROP CONSTRAINT mailboxes_greeting_prompt_id_fkey,
    ADD CONSTRAINT mailboxes_tenant_greeting_prompt_fkey
        FOREIGN KEY (tenant_id, greeting_prompt_id) REFERENCES prompts (tenant_id, id);

-- A call keeps its record, and its organisation, when its flow is deleted: only flow_id is cleared.
ALTER TABLE calls
    DROP CONSTRAINT calls_flow_id_fkey,
    ADD CONSTRAINT calls_tenant_flow_fkey
        FOREIGN KEY (tenant_id, flow_id) REFERENCES flows (tenant_id, id) ON DELETE SET NULL (flow_id);
