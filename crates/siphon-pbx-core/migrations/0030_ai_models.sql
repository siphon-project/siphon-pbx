-- The models an organisation sets up on its AI providers for recognising speech and for asking a
-- language model, beside the voices it already sets up for speaking.
--
-- 0028 said where this would go: "a later feature that recognises speech or asks a language model on
-- the same account adds a child table beside ai_voices rather than a second provider table and a second
-- credential to rotate." This is that table. A provider row stays what it was — a dialect, a base URL
-- and one sealed key — and nothing about the existing voices changes.
--
-- A provider is therefore a kind plus a capability, and the pair decides the path a call goes to. One
-- kind serves several: the same account can speak text and recognise it, on two paths, under one key.
-- Which capabilities a kind has lives in Rust (ai/providers.rs), because it is a property of the
-- provider's published interface rather than of an organisation's data; this table records only which
-- capability each row was set up for, and that it is one of the two new ones. A voice is still a voice.
--
-- Expanding: it adds one table and widens one CHECK, so a release that knows nothing of either keeps
-- running. The one thing an older release cannot do is READ a provider whose kind is the newly allowed
-- 'messages-api' — its ProviderKind::from_stored reports a corrupt row — which affects the AI providers
-- page of an organisation that configured one and nothing else. Calls, flows and registration are
-- untouched, so this is not worth gating a rollback on.

-- 'messages-api' joins the kinds: the `v1/messages` dialect, named for its interface rather than for the
-- company that publishes it, as every kind here is. It serves a language model and nothing else, which is
-- why it could not
-- be configured at all until there was a capability to configure it for.
ALTER TABLE ai_providers DROP CONSTRAINT ai_providers_kind_check;
ALTER TABLE ai_providers ADD CONSTRAINT ai_providers_kind_check
    CHECK (kind IN ('cartesia', 'deepgram', 'openai-compatible', 'messages-api'));

CREATE TABLE ai_models (
    id uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    tenant_id uuid NOT NULL,
    provider_id uuid NOT NULL,
    -- What this model is set up to do. Speaking is not here: a voice carries its own identifier beside
    -- the model, so it stays in ai_voices where the prompt editor already reads it.
    capability text NOT NULL CHECK (capability IN ('speech-to-text', 'language-model')),
    -- An administrator's own name for it, which is what a flow step shows.
    name text NOT NULL,
    -- The provider's own model identifier, printable ASCII without whitespace, as every one of them
    -- spells its models. Deliberately free text and not an enumeration: a model list in a CHECK goes
    -- stale the week after it is written, and a self-hosted endpoint serves whatever it was started with.
    model text NOT NULL CHECK (length(model) <= 128 AND model ~ '^[\x21-\x7e]+$'),
    -- The language a recogniser should expect, as the provider spells it (a BCP 47 tag such as 'nl' or
    -- 'en-GB'). Null means let the provider decide, which every one of them can. Only meaningful for
    -- 'speech-to-text', and refused in Rust for the other, because a language model takes the transcript
    -- in whatever language it is already in.
    language text CHECK (length(language) <= 32 AND language ~ '^[A-Za-z0-9-]+$'),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    UNIQUE (tenant_id, name),
    UNIQUE (tenant_id, id),
    -- Composite, so a model and its provider always belong to the same organisation.
    FOREIGN KEY (tenant_id, provider_id) REFERENCES ai_providers (tenant_id, id) ON DELETE CASCADE,
    -- A language belongs to a recogniser. Stated here as well as in Rust because the column would
    -- otherwise read as a setting that does something on a language model, and it does not.
    CONSTRAINT ai_models_language_is_for_recognising
        CHECK (language IS NULL OR capability = 'speech-to-text')
);

CREATE INDEX ai_models_by_provider ON ai_models (tenant_id, provider_id);
-- Picking the organisation's recogniser, which is what a Transcribe step does on every call.
CREATE INDEX ai_models_by_capability ON ai_models (tenant_id, capability);
