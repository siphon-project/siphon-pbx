-- Permission groups: what an administrator lets a member manage of the console beyond their own
-- extensions, voicemail and calls.
--
-- A group names a set of console sections (`flows`, `trunks`, ...). A member holds the union of the
-- sections of every group they are in; an administrator already has everything, so a group gives them
-- nothing. The sections that would let a member make themselves an administrator (users, roles, API
-- tokens, the groups themselves, access rules, the audit log, captures) are not names the CHECK accepts,
-- so no row, from the API or from anything else, can grant them.
--
-- The list of names in the CHECK is the one in `permissions::Section`; a test keeps the two equal.
-- Groups are the unit of grant on purpose: a later change maps identity-provider groups onto them.
--
-- Both tables reference the organisation's own users through the composite key, as `mailbox_members` does,
-- so a group can never hold another organisation's user. Gone with the group and with the user.
--
-- Expanding: new tables no older release reads, so it grants nothing and its members see no more than they
-- did. `compatible_from` stays at 85.
CREATE TABLE permission_groups (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    name text NOT NULL CHECK (char_length(name) BETWEEN 1 AND 80),
    sections text[] NOT NULL DEFAULT '{}'
        CHECK (sections <@ ARRAY[
            'flows', 'schedules', 'prompts', 'queues', 'extensions', 'mailboxes', 'calls',
            'feature_codes', 'trunks', 'settings', 'integrations', 'data_sharing'
        ]::text[]),
    created_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT permission_groups_tenant_id_name_key UNIQUE (tenant_id, name),
    CONSTRAINT permission_groups_tenant_id_id_key UNIQUE (tenant_id, id)
);

CREATE TABLE permission_group_members (
    tenant_id uuid NOT NULL,
    group_id uuid NOT NULL,
    user_id uuid NOT NULL,
    PRIMARY KEY (group_id, user_id),
    FOREIGN KEY (tenant_id, group_id) REFERENCES permission_groups (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE CASCADE
);
-- A user's sections are read with every request they make, by who they are.
CREATE INDEX permission_group_members_user ON permission_group_members (tenant_id, user_id);
