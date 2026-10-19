-- Whether an organisation the operator creates starts with an inbound flow that hands every call to the
-- operator's voice bot, so one given a trunk answers on its first number without anyone drawing a flow.
--
-- **A column of the operator's bot, not a setting of its own.** The flow it creates reaches that bot and
-- nothing else, so the setting means nothing without it: kept on the bot's row, it cannot be on while there is
-- no bot, and removing the bot takes the setting with it. Setting the bot again starts with it off.
--
-- Off by default: a deployment that sets nothing creates organisations exactly as it always did.
--
-- Expanding: it only adds a column with a default. An older release names its columns when it reads the row,
-- leaves this one out when it writes one (so the default applies), and creates organisations without a flow,
-- as it always did. `compatible_from` stays at 47.
ALTER TABLE deployment_voice_bot
    ADD COLUMN default_flow_for_new_organisations boolean NOT NULL DEFAULT false;
