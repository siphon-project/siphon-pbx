-- Whether organisations may use voice bots of their own, the operator's decision.
--
-- When it is false, every voice block of every organisation resolves to the operator's bot, whatever bot it
-- names (`siphon_pbx_flow::directory::choose_voice_bot`), and an organisation cannot add a bot. Bots an
-- organisation already has stay stored and are simply not used.
--
-- **A column of the operator's own bot, not a setting of its own.** It means nothing without that bot: with
-- it false and no operator bot, no voice block anywhere could run. So it lives on that one row, and removing
-- the bot is refused while it is false (`deployment_voice_bot::delete`). Without a row it reads as true.
--
-- Expanding: a column with a default, which an older release neither selects nor writes (it names its
-- columns on both). Such a release does not enforce the setting: it lets organisations add bots and resolves
-- their voice blocks as it always did. It carries 67 from the contracting migration 67.
ALTER TABLE deployment_voice_bot
    ADD COLUMN organisations_may_add_bots boolean NOT NULL DEFAULT true;
