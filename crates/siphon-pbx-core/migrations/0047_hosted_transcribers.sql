-- A transcriber this PBX runs itself, beside one somebody else runs.
--
-- **What changes.** 0045 said the transcriber "holds its own credentials and runs recognition itself",
-- because there was one way to reach one: a WebSocket address an administrator typed. There are two ways
-- now, so `kind` earns its place, exactly as 0042 gave it to `voice_bots`. An `endpoint` transcriber is
-- what every row was: a WebSocket somebody else serves, reached at `endpoint`, proving itself with
-- `secret`. A `hosted` transcriber is one the deployment runs: it has no endpoint of its own, because the
-- address the media engine dials is the deployment's own runtime rather than anything an administrator
-- typed, and it names the organisation's existing recogniser for the one job a transcript needs.
--
-- **Neither kind is the real one.** An endpoint transcriber loses nothing here — not a column, not a
-- check, not a default — and a flow's Transcribe step cannot tell the two apart. What a flow names is
-- nothing at all (`siphon_pbx_flow::model::Transcribe` names no transcriber, which is 0045's own argument
-- for why this table is keyed on the organisation); how the organisation's transcriber is reached is the
-- transcriber's own business.
--
-- **A hosted transcriber holds no credential, and that is the point of the shape.** It names a row in
-- `ai_models`, which already holds one sealed key per provider (0028, 0030). The key is opened per call,
-- in the process, and handed to the runtime over loopback for that call alone; nothing is copied here and
-- there is nothing new to rotate. `secret` stays null for a hosted transcriber — enforced below — because
-- a transcriber secret exists to tell one stranger's posts from another's, and the runtime is not a
-- stranger: it authenticates with the deployment's own runtime token, which is a file in the secrets
-- volume and not a row in any table.
--
-- **The roles are composite references**, `(tenant_id, <role>_id)` against the `UNIQUE (tenant_id, id)`
-- `ai_models` carries, so a transcriber can never name another organisation's provider. That is the same
-- shape `voice_bots` uses since 0042, and it is the reason a cross-organisation mix-up is impossible
-- rather than merely checked. The references are left at the default (no action), so a model a
-- transcriber uses cannot be deleted out from under it; core refuses that first and says so in a
-- sentence, and this is the backstop for two administrators racing between the check and the delete.
--
-- **Why a recogniser may instead be `local_speech_to_text`.** The runtime image can carry a recogniser
-- that runs in its own process, with no provider, no base URL and no key. It is named by an identifier
-- the runtime passes straight to the model it loads, which is why it is free text rather than an
-- enumeration: a model list in a CHECK goes stale, and a runtime built without the local extras refuses
-- such a brief outright rather than half-serving it. Same column shape and same expression as 0042's.
--
-- **Exactly one recogniser**, expressed as an exclusive-or rather than as two nullable columns nobody
-- checks: a hosted transcriber with both a configured recogniser and a local one would be a call whose
-- audio goes somewhere that depends on which line of code read the row first.
--
-- **The language model is optional, and only a summary needs it.** A Transcribe step's `summarise` is per
-- flow (0045), so whether a language model is ever reached is not a property of this row — an
-- organisation that only wants transcripts configures none and nothing is ever sent to one. Where a flow
-- does ask for a summary and none is named, the runtime posts the transcript and says loudly that the
-- summary was not made; it is the same thing that happens when somebody else's transcriber cannot
-- summarise, so it is not a new state. A *required* language model would instead make every organisation
-- configure a provider it may never use, and asking for the transcript would then imply agreeing to a
-- second one. It is NOT NULL-able-by-kind the way the recogniser is, deliberately.
--
-- **Contracting, and the reason is the nullable endpoint — the same one 0042 had.** A release that knows
-- nothing of this reads `endpoint` as a non-null string in two places: `transcribers::from_row` does
-- `row.get::<_, String>(0)`, so showing an organisation's transcriber fails on the row, and
-- `transcribers::endpoint` does the same on the path that starts a transcription, so every transcribed
-- call on such a release fails rather than taking the step's `failed` port. Its `set` would also write
-- `endpoint` over a hosted transcriber, which the check below refuses outright; that half fails loudly,
-- which is what it should do, but the two reads do not. So `compatible_from` is raised to this version:
-- an older instance must be gone first, and going back below it is a dump restore rather than an image
-- swap.

ALTER TABLE transcribers ADD COLUMN kind text NOT NULL DEFAULT 'endpoint'
    CHECK (kind IN ('endpoint', 'hosted'));

-- A hosted transcriber is reached at the deployment's runtime, whose address is configuration rather than
-- data. The two endpoint CHECKs 0045 wrote are unaffected: a CHECK that evaluates to NULL passes, and
-- both of them are about the text of an address that is now absent.
ALTER TABLE transcribers ALTER COLUMN endpoint DROP NOT NULL;

-- What hears the call, naming what the organisation already set up.
ALTER TABLE transcribers ADD COLUMN speech_to_text_id uuid;

-- Or a recogniser that runs inside the runtime itself: an identifier it hands to the model it loads.
ALTER TABLE transcribers ADD COLUMN local_speech_to_text text CHECK (
    local_speech_to_text IS NULL
    OR (length(local_speech_to_text) <= 128 AND local_speech_to_text ~ '^[\x21-\x7e]+$')
);

-- What writes the summary, where a flow's step asks for one. See the note above on why this is optional.
ALTER TABLE transcribers ADD COLUMN language_model_id uuid;

ALTER TABLE transcribers ADD CONSTRAINT transcribers_speech_to_text_fkey
    FOREIGN KEY (tenant_id, speech_to_text_id) REFERENCES ai_models (tenant_id, id);
ALTER TABLE transcribers ADD CONSTRAINT transcribers_language_model_fkey
    FOREIGN KEY (tenant_id, language_model_id) REFERENCES ai_models (tenant_id, id);

-- An endpoint transcriber is exactly what it was: an address, and no model of ours anywhere near it.
ALTER TABLE transcribers
    ADD CONSTRAINT transcribers_an_endpoint_transcriber_is_reached_at_its_endpoint CHECK (
        kind <> 'endpoint' OR (
            endpoint IS NOT NULL
            AND speech_to_text_id IS NULL
            AND local_speech_to_text IS NULL
            AND language_model_id IS NULL
        )
    );

-- A hosted transcriber names one recogniser, holds no secret, and has no endpoint of its own.
ALTER TABLE transcribers
    ADD CONSTRAINT transcribers_a_hosted_transcriber_names_one_recogniser CHECK (
        kind <> 'hosted' OR (
            endpoint IS NULL
            AND secret IS NULL
            AND (speech_to_text_id IS NULL) <> (local_speech_to_text IS NULL)
        )
    );

-- Refusing to delete a model a transcriber uses reads it by the model, which is the direction nothing
-- else does. One row per organisation, so these are small — and they are the same two indexes 0042 added
-- to `voice_bots` for the same read.
CREATE INDEX transcribers_by_speech_to_text ON transcribers (tenant_id, speech_to_text_id);
CREATE INDEX transcribers_by_language_model ON transcribers (tenant_id, language_model_id);

COMMENT ON COLUMN transcribers.kind IS
    'Whether the transcriber is a WebSocket somebody else serves, or one this deployment runs itself.';
