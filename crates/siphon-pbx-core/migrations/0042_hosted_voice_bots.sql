-- A voice bot this PBX runs itself, beside one somebody else runs.
--
-- **What changes.** 0041 said: "Nothing here says which kind a row is, because today there is only one way
-- to reach one and a column with a single legal value would be a setting nothing reads." There are two ways
-- now, so `kind` earns its place. An `endpoint` bot is what every row was: a WebSocket somebody else serves,
-- reached at `endpoint`, proving itself with `secret`. A `hosted` bot is one the deployment runs: it has no
-- endpoint of its own, because the address the media engine dials is the deployment's own runtime rather
-- than anything an administrator typed, and it names the organisation's existing speech, model and voice
-- configuration for the three jobs a conversation needs.
--
-- **Neither kind is the real one.** An endpoint bot loses nothing here — not a column, not a check, not a
-- default — and a flow's voice block cannot tell the two apart. What a flow names is a bot; how that bot is
-- reached is the bot's own business.
--
-- **A hosted bot holds no credential, and that is the point of the shape.** It names rows in `ai_models` and
-- `ai_voices`, which already hold one sealed key per provider (0028, 0030). The keys are opened per call, in
-- the process, and handed to the runtime over loopback for that call alone; nothing is copied here and there
-- is nothing new to rotate. `secret` stays null for a hosted bot — enforced below — because a bot secret
-- exists to tell one stranger's reports from another's, and the runtime is not a stranger: it authenticates
-- with the deployment's own runtime token, which is a file in the secrets volume and not a row in any table.
--
-- **The roles are composite references**, `(tenant_id, <role>_id)` against the `UNIQUE (tenant_id, id)` both
-- of those tables carry, so a bot can never name another organisation's provider. That is the same shape
-- `ai_models` uses to reach `ai_providers`, and it is the reason a cross-organisation mix-up is impossible
-- rather than merely checked. The references are left at the default (no action), so a model or a voice a
-- bot uses cannot be deleted out from under it; core refuses that first and names the bots, and this is the
-- backstop for two administrators racing between the check and the delete.
--
-- **Why a recogniser and a voice may instead be `local_*`.** The runtime image can carry models that run in
-- its own process, with no provider, no base URL and no key. Those are named by an identifier the runtime
-- passes straight to the model it loads, which is why they are free text rather than an enumeration: a model
-- list in a CHECK goes stale, and a runtime built without the local extras refuses such a brief outright
-- rather than half-serving it. There is no local language model: an open-weight model served over the `v1`
-- shape is already an `openai-compatible` provider with a base URL on the organisation's own hardware, which
-- is what `hosting = 'local'` on a provider row has always meant.
--
-- **Exactly one of each**, expressed as an exclusive-or rather than as two nullable columns nobody checks: a
-- hosted bot with both a configured recogniser and a local one would be a call whose audio goes somewhere
-- that depends on which line of code read the row first.
--
-- **Contracting, and the reason is the nullable endpoint.** A release that knows nothing of this reads
-- `endpoint` as a non-null string — `voice_bots::from_row` does `row.get::<_, String>(2)` — so listing the
-- bots of an organisation that has a hosted one fails on the row rather than showing it. Its `update` would
-- also set `endpoint` on a hosted bot, which the check below refuses outright; that half fails loudly, which
-- is what it should do, but the read does not. So `compatible_from` is raised to this version: an older
-- instance must be gone first, and going back below it is a dump restore rather than an image swap.

ALTER TABLE voice_bots ADD COLUMN kind text NOT NULL DEFAULT 'endpoint'
    CHECK (kind IN ('endpoint', 'hosted'));

-- A hosted bot is reached at the deployment's runtime, whose address is configuration rather than data.
ALTER TABLE voice_bots ALTER COLUMN endpoint DROP NOT NULL;

-- The three jobs a spoken conversation needs, each naming what the organisation already set up.
ALTER TABLE voice_bots ADD COLUMN language_model_id uuid;
ALTER TABLE voice_bots ADD COLUMN speech_to_text_id uuid;
ALTER TABLE voice_bots ADD COLUMN voice_id uuid;

-- Or a model that runs inside the runtime itself: an identifier it hands to the model it loads.
ALTER TABLE voice_bots ADD COLUMN local_speech_to_text text CHECK (
    local_speech_to_text IS NULL
    OR (length(local_speech_to_text) <= 128 AND local_speech_to_text ~ '^[\x21-\x7e]+$')
);
ALTER TABLE voice_bots ADD COLUMN local_voice text CHECK (
    local_voice IS NULL
    OR (length(local_voice) <= 128 AND local_voice ~ '^[\x21-\x7e]+$')
);

ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_language_model_fkey
    FOREIGN KEY (tenant_id, language_model_id) REFERENCES ai_models (tenant_id, id);
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_speech_to_text_fkey
    FOREIGN KEY (tenant_id, speech_to_text_id) REFERENCES ai_models (tenant_id, id);
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_voice_fkey
    FOREIGN KEY (tenant_id, voice_id) REFERENCES ai_voices (tenant_id, id);

-- An endpoint bot is exactly what it was: an address, and no model of ours anywhere near it.
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_an_endpoint_bot_is_reached_at_its_endpoint CHECK (
    kind <> 'endpoint' OR (
        endpoint IS NOT NULL
        AND language_model_id IS NULL
        AND speech_to_text_id IS NULL
        AND voice_id IS NULL
        AND local_speech_to_text IS NULL
        AND local_voice IS NULL
    )
);

-- A hosted bot names one of each role, holds no secret, and has no endpoint of its own.
ALTER TABLE voice_bots ADD CONSTRAINT voice_bots_a_hosted_bot_names_one_of_each_role CHECK (
    kind <> 'hosted' OR (
        endpoint IS NULL
        AND secret IS NULL
        AND language_model_id IS NOT NULL
        AND (speech_to_text_id IS NULL) <> (local_speech_to_text IS NULL)
        AND (voice_id IS NULL) <> (local_voice IS NULL)
    )
);

-- Refusing to delete a model a bot uses reads it by the model, which is the direction nothing else does.
CREATE INDEX voice_bots_by_language_model ON voice_bots (tenant_id, language_model_id);
CREATE INDEX voice_bots_by_speech_to_text ON voice_bots (tenant_id, speech_to_text_id);
CREATE INDEX voice_bots_by_voice ON voice_bots (tenant_id, voice_id);
