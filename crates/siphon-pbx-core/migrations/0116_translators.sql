-- The service that translates a call between its two parties, and the language each person speaks.
--
-- **A translator is a WebSocket server the media engine will dial with both parties of a connected call.**
-- This migration only holds what is configured: where it is, the secret it proves itself with, and the sample
-- rate it takes. Nothing reads these rows to translate a call yet; the flow step and the live path that do come
-- after it, so a deployment that configures one changes nothing about its calls until they land.
--
-- **Two tables, one per owner.** `translators` is an organisation's own, one row each, with no name, for the
-- reason `transcribers` has none (0045): a flow step will name no translator, because which service does the
-- work is the organisation's setting and not the flow's, so a published flow version holds no id to go stale.
-- `deployment_translator` is the one the deployment's operator provides for every organisation, in a table of
-- its own for the reason `deployment_voice_bot` is (0055): `translators.tenant_id` keeps meaning "whose
-- translator this is" everywhere else, and no query that reads an organisation's translator can see it.
-- Resolution is the organisation's own, else the operator's, else none
-- (`siphon_pbx_core::translators::reach`), and while the operator turns `organisations_may_add_translators`
-- off the organisation's row is ignored.
--
-- **The address is held to the transcriber's rule**: an absolute ws or wss URL with no query, no fragment and
-- no credentials, and plain `ws://` only to a loopback address written out, because both parties' voices cross
-- it. The Rust side shares `voice_bots::Endpoint` with bots and transcribers rather than parsing a third time.
--
-- **The secret is sealed under the master key** (seal.rs) with the table, the column and the row's own id
-- bound to it, and is write-only: it goes in and never comes back out. An organisation's may be null (a
-- translator on loopback that is still being set up), the operator's never is, because it serves every
-- organisation's calls.
--
-- **`sample_rate` is one of the four rates the media engine's split stream takes**: 8, 16, 24 or 48 kHz.
--
-- **`users.spoken_language`** is the language a person speaks on a call, a BCP 47 tag such as `en`, `zh-Hant`,
-- `en-GB` or `es-419`. It is not `users.locale` (0052), which is the language the console speaks to them and is
-- one of two the release has text for. Null means nobody has said. The shape is checked here as well as in Rust
-- (`siphon_pbx_flow::ids::LanguageTag`): a language of two or three letters, then optionally a script of four
-- letters and a region of two letters or three digits, in the normal case.
--
-- Expanding: it adds two tables and one nullable column, which no older release reads. An older release
-- translates nothing, as it never did. `compatible_from` stays at 106.

CREATE TABLE translators (
    -- The organisation, and the key: one translator each.
    tenant_id uuid PRIMARY KEY REFERENCES tenants (id) ON DELETE CASCADE,
    endpoint text NOT NULL CHECK (
        length(endpoint) <= 512
        AND endpoint ~ '^wss?://[^/?#@[:space:]]+(/[^?#[:space:]]*[^/?#[:space:]])?$'
    ),
    -- Sealed, never the secret itself.
    secret bytea,
    sample_rate integer NOT NULL DEFAULT 16000 CHECK (sample_rate IN (8000, 16000, 24000, 48000)),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT translators_plain_ws_is_loopback CHECK (
        endpoint NOT LIKE 'ws://%'
        OR endpoint ~ '^ws://(127\.[0-9.]+|\[::1\])(:[0-9]+)?([/?#]|$)'
    )
);

CREATE TABLE deployment_translator (
    -- One row at most: the key is a boolean that can only be true, as the operator's voice bot's is.
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    -- What its secret is sealed to.
    id uuid NOT NULL UNIQUE DEFAULT gen_random_uuid(),
    endpoint text NOT NULL CHECK (
        length(endpoint) <= 512
        AND endpoint ~ '^wss?://[^/?#@[:space:]]+(/[^?#[:space:]]*[^/?#[:space:]])?$'
    ),
    secret bytea NOT NULL CHECK (octet_length(secret) > 0),
    sample_rate integer NOT NULL DEFAULT 16000 CHECK (sample_rate IN (8000, 16000, 24000, 48000)),
    -- Off, this translator is the only one any organisation uses and an organisation cannot add its own.
    organisations_may_add_translators boolean NOT NULL DEFAULT true,
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT deployment_translator_plain_ws_is_loopback CHECK (
        endpoint NOT LIKE 'ws://%'
        OR endpoint ~ '^ws://(127\.[0-9.]+|\[::1\])(:[0-9]+)?([/?#]|$)'
    )
);

ALTER TABLE users ADD COLUMN spoken_language text CHECK (
    length(spoken_language) <= 11
    AND spoken_language ~ '^[a-z]{2,3}(-[A-Z][a-z]{3})?(-([A-Z]{2}|[0-9]{3}))?$'
);

COMMENT ON TABLE translators IS
    'The service that translates a call between its parties: one per organisation, with a sealed secret.';
COMMENT ON TABLE deployment_translator IS
    'The translator the operator provides for every organisation, and whether an organisation may add its own.';
COMMENT ON COLUMN users.spoken_language IS
    'The language the person speaks on a call, as a BCP 47 tag; not the language the console speaks to them (locale).';
