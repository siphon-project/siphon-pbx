-- A trunk set to carry extensions takes numbers shaped like the organisation's own extensions out to the other
-- phone system behind it, which an unclaimed short number is otherwise refused as a wrong extension. Off for
-- every trunk that exists, so nothing that was refused or placed before changes.
ALTER TABLE trunks
    ADD COLUMN carries_extensions boolean NOT NULL DEFAULT false;
