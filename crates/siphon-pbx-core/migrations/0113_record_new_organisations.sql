-- Whether an organisation the operator creates starts with a recording notice and a record step in front of
-- the voice bot, and the one notice the operator uploads for it.
--
-- **Columns of the operator's bot, as `default_flow_for_new_organisations` is.** The flow they shape is the
-- one that setting creates, so neither means anything without the bot: kept on its row they cannot outlive
-- it, and removing the bot takes the notice with it.
--
-- The notice is stored the way a prompt's audio is (16-bit PCM WAV, measured on the way in, migration 16's
-- digest beside it) and is copied into each new organisation's own `prompts` table, where it is an ordinary
-- prompt the organisation can rename, replace or delete.
--
-- The setting cannot be on without a notice, enforced here as well as in the code that writes it. Off by
-- default: a deployment that sets nothing creates organisations exactly as it always did.
--
-- Expanding: it only adds columns that default to off or to nothing. An older release names its columns when
-- it reads the row, leaves these out when it writes one, and creates organisations without a record step, as
-- it always did. `compatible_from` stays at 106.
ALTER TABLE deployment_voice_bot
    ADD COLUMN record_new_organisations boolean NOT NULL DEFAULT false,
    ADD COLUMN notice_audio bytea,
    ADD COLUMN notice_duration_ms bigint,
    ADD COLUMN notice_sample_rate integer,
    ADD COLUMN notice_channels smallint,
    ADD COLUMN notice_audio_sha256 bytea GENERATED ALWAYS AS (sha256(notice_audio)) STORED,
    ADD COLUMN notice_updated_at timestamptz,
    ADD CONSTRAINT deployment_voice_bot_notice_complete CHECK (
        (notice_audio IS NULL) = (notice_duration_ms IS NULL)
        AND (notice_audio IS NULL) = (notice_sample_rate IS NULL)
        AND (notice_audio IS NULL) = (notice_channels IS NULL)
        AND (notice_audio IS NULL) = (notice_updated_at IS NULL)
    ),
    ADD CONSTRAINT deployment_voice_bot_record_needs_notice CHECK (
        NOT record_new_organisations OR notice_audio IS NOT NULL
    );
