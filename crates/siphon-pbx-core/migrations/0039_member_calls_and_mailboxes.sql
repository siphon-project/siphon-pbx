-- What an organisation's members may see beyond the mailboxes of the extensions they hold: the shared
-- mailboxes an administrator gives them, and the calls that were theirs.
--
-- Expanding: a release that knows nothing of it grants no shared mailbox and records no calling extension,
-- so its members see less than this one shows them and never more. `compatible_from` stays at 37.

-- Who an administrator has given a shared mailbox to. Only a mailbox a team shares takes members: a
-- personal mailbox is its extension's holder's, and a second way into it would be a second answer to whose
-- it is. That is enforced where members are set, and the read ignores a row on a personal mailbox anyway,
-- so a row that somehow got there grants nothing. Gone with the mailbox and with the user.
CREATE TABLE mailbox_members (
    tenant_id uuid NOT NULL,
    mailbox_id uuid NOT NULL,
    user_id uuid NOT NULL,
    PRIMARY KEY (mailbox_id, user_id),
    FOREIGN KEY (tenant_id, mailbox_id) REFERENCES mailboxes (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, user_id) REFERENCES users (tenant_id, id) ON DELETE CASCADE
);
-- A member's own mailboxes are read by who they are.
CREATE INDEX mailbox_members_user ON mailbox_members (tenant_id, user_id);

-- The organisation's own extension that placed the call, when it was one of its registered phones. Null for
-- a call from anywhere else (a carrier, a phone of another organisation) and for every call recorded before
-- this: there is no way to tell afterwards, so nothing is backfilled.
ALTER TABLE calls ADD COLUMN caller_extension text;

-- A member's calls are found through the extensions they hold: the legs that rang one of them.
CREATE INDEX call_legs_extension ON call_legs (extension_number, call_id)
    WHERE extension_number IS NOT NULL;
