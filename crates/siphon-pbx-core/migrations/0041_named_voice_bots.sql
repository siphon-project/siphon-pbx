-- An organisation's voice bots: several of them, each with a name a flow author recognises.
--
-- **What a bot is.** A bot is the thing that talks to the caller, and it has a name because a flow says
-- which one it wants. An organisation may have several — a receptionist, an out-of-hours assistant, one
-- per language — and a bot is reached either at an endpoint somebody else runs, which is what `endpoint`
-- holds, or later by one this PBX runs itself. Both are ordinary kinds of bot and both are meant to stay;
-- neither is the real one with the other as an escape hatch. Nothing here says which kind a row is,
-- because today there is only one way to reach one and a column with a single legal value would be a
-- setting nothing reads.
--
-- That replaces the argument this table was created with, which was that a bot is a service beside the
-- PBX and so there is one of it the way there is one dialling plan. That was right for a single remote
-- bot and is what has changed: it is a record now, not a setting, so the reasoning is written down here
-- rather than left contradicting the schema.
--
-- **The one row an organisation already had keeps its `id` equal to the organisation's id, and that is
-- load-bearing rather than tidy.** Its secret is sealed (seal.rs) with the table, the column and the row
-- it lives in bound to it, and while the organisation *was* the row that binding named the organisation's
-- id. Carrying the row over with `id = tenant_id` is therefore what lets its secret still open, with no
-- re-sealing — which SQL could not do anyway, since the master key lives in the process. Every bot made
-- from now on gets a fresh id and is bound to that.
--
-- **A flow names a bot by its id, never by its name**, so renaming one leaves every published flow
-- version pointing at the same bot. A published version is immutable, and one published before a flow
-- could name a bot names none: that resolves to the organisation's bot while it has exactly one. Adding
-- a second bot is what makes it mean nothing, which is why core refuses to add one while a live flow
-- version leaves a voice block unnamed.
--
-- **Contracting, and the reason is exact.** A release that knows nothing of this writes a bot with
-- `INSERT ... ON CONFLICT (tenant_id)`, and once `tenant_id` is no longer unique that statement has no
-- constraint to match and fails outright; its reads are `query_opt` by organisation, which error on a
-- second row. So `compatible_from` is raised to this version: an older instance must be gone first, and
-- going back below it is a dump restore rather than an image swap.

ALTER TABLE voice_bots ADD COLUMN id uuid;
ALTER TABLE voice_bots ADD COLUMN name text;

-- The row each organisation already had: its id is the organisation's, which is what its sealed secret is
-- bound to, and a name that reads as a name in a picker rather than as a migration artefact.
UPDATE voice_bots SET id = tenant_id, name = 'Voice bot';

ALTER TABLE voice_bots ALTER COLUMN id SET NOT NULL;
ALTER TABLE voice_bots ALTER COLUMN id SET DEFAULT gen_random_uuid();
ALTER TABLE voice_bots ALTER COLUMN name SET NOT NULL;

-- The organisation stops being the key and becomes an ordinary column with its own reference, so the
-- cascade that took a deleted organisation's bot with it still does.
ALTER TABLE voice_bots DROP CONSTRAINT voice_bots_pkey;
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_pkey PRIMARY KEY (id);

-- Names are the organisation's own space, and unique in it: a picker showing two bots with one name
-- offers a choice nobody can make. Enforced here and not only in the API, so two administrators saving
-- the same name at once cannot both win.
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_tenant_id_name_key UNIQUE (tenant_id, name);
-- The composite key a later child table would reference, so a row of one organisation can never name a
-- bot of another. The same shape ai_providers carries.
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_tenant_id_id_key UNIQUE (tenant_id, id);
