-- Which siphon-pbx PROCESS spent a web-call token, beside the node it ran on. A node id is shared by the old
-- and the new release while one is upgraded in place, so it cannot say whose call a `used` row is: releasing
-- by node id would release the old process's live calls. The instance id is the process's own row in
-- `instances`, so a row is released when its process stops beating, and a process reconciles only what it owns.
-- Nullable: a token spent by a release before this one has none, and is judged by its node id as before.
ALTER TABLE web_call_tokens ADD COLUMN instance_id uuid;
CREATE INDEX web_call_tokens_used_instance ON web_call_tokens (instance_id) WHERE state = 'used';
