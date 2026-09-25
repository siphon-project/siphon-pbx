-- A mailbox of one extension's own, which is what a flow means by "the mailbox of the extension this
-- call was ringing". The extension it belongs to is recorded on the mailbox itself rather than as a
-- flag beside it, so there is one answer to whether an extension has a mailbox and no second place
-- for it to disagree: an administrator takes one away by deleting it and gives it back by creating
-- one. A mailbox a team shares leaves this null, as every mailbox there is today does.
ALTER TABLE mailboxes ADD COLUMN extension_number text;
ALTER TABLE mailboxes ADD CONSTRAINT mailboxes_extension
    FOREIGN KEY (tenant_id, extension_number) REFERENCES extensions (tenant_id, number)
    ON DELETE CASCADE ON UPDATE CASCADE;
CREATE UNIQUE INDEX mailboxes_one_per_extension ON mailboxes (tenant_id, extension_number)
    WHERE extension_number IS NOT NULL;

-- A personal mailbox is named after its extension and renamed with it, so two people of the same
-- name each get one: uniqueness by name now holds among the mailboxes an administrator names, which
-- is the picker it was there for.
ALTER TABLE mailboxes DROP CONSTRAINT mailboxes_tenant_id_name_key;
CREATE UNIQUE INDEX mailboxes_shared_name ON mailboxes (tenant_id, name)
    WHERE extension_number IS NULL;

-- The extensions that already exist get one too, as a new extension now does. Opting out is a choice
-- an administrator makes, and no organisation should have to make it once per extension to get the
-- behaviour every PBX already has.
INSERT INTO mailboxes (tenant_id, name, extension_number)
SELECT tenant_id, name || ' (' || number || ')', number FROM extensions;
