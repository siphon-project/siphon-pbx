-- What a voice bot is told about whose call it is, and the operator's own name for an organisation.
--
-- `tenants.external_ref` is the identifier the operator's own systems know an organisation by. Unique across
-- the deployment while set, so it names one organisation; printable ASCII and trimmed, so what a bot or a
-- billing system reads back is exactly what was typed and can never carry a control or bidi character.
-- Null until an operator sets one.
--
-- `context` on each bot says how much of the call a bot's brief carries: `none` (the block's instructions and
-- the Call-ID, as every brief did before this), `organisation` (whose call it is), or `full` (also who called,
-- which number, over which trunk). It defaults to `none`, so every bot already stored is told exactly what it
-- was told before, and widening it is a decision somebody makes on purpose.
--
-- Expanding: nullable or defaulted columns no older release reads. An older release writing a bot names no
-- `context`, so the row keeps the default or the value it had. `compatible_from` stays at 47.
ALTER TABLE tenants ADD COLUMN external_ref text UNIQUE
    CHECK (external_ref ~ '^[ -~]{1,128}$' AND external_ref = btrim(external_ref));

ALTER TABLE voice_bots ADD COLUMN context text NOT NULL DEFAULT 'none'
    CHECK (context IN ('none', 'organisation', 'full'));

ALTER TABLE deployment_voice_bot ADD COLUMN context text NOT NULL DEFAULT 'none'
    CHECK (context IN ('none', 'organisation', 'full'));
