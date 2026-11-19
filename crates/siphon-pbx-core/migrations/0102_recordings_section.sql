-- Recordings are a permission section of their own, apart from the call log.
--
-- Until now the `calls` section widened both the call log and every recording to a member. Hearing what was
-- said is a different power from reading who rang whom, so `recordings` is split out: `calls` keeps the call
-- log, its path traces and transcripts, `recordings` takes listing, playing, downloading and deleting
-- recordings. Every group that held `calls` gets `recordings` as well, so nobody loses what they could do;
-- an administrator then narrows it as they see fit.
--
-- The CHECK on `permission_groups.sections` names the sections, and is widened to take the new one (it is
-- the list in `permissions::Section`; a test keeps the two equal).
--
-- CONTRACTING, and `compatible_from` therefore rises to 102. The release before this reads a group's sections
-- into a closed enum, so one stored `recordings` (this migration writes it into every group that held
-- `calls`) fails the read of the group, and with it the sections of every member in it. Rolling back below 102
-- is a dump restore, not an image swap.
ALTER TABLE permission_groups DROP CONSTRAINT permission_groups_sections_check;
ALTER TABLE permission_groups
    ADD CONSTRAINT permission_groups_sections_check
    CHECK (sections <@ ARRAY[
        'flows', 'schedules', 'prompts', 'queues', 'extensions', 'mailboxes', 'calls', 'recordings',
        'feature_codes', 'trunks', 'settings', 'integrations', 'data_sharing'
    ]::text[]);

UPDATE permission_groups
SET sections = array_append(sections, 'recordings')
WHERE 'calls' = ANY (sections) AND NOT ('recordings' = ANY (sections));
