-- What a call keeps beyond what it was: the facts that are known during the call and nowhere else once it
-- is over, which whoever receives the call's recording needs to describe it.
--
-- Every column is nullable, because a call recorded before this has none of them, and so does one the
-- running release could not tell. Null always means "not known", never a value: `caller_withheld` null is
-- not "not withheld", and `ended_by` null is not "the flow hung up".
--
--   answered_at      When the caller was answered. Null for a call that was never answered.
--   ended_by         Who ended an answered or ringing call:
--                      caller        the caller hung up or cancelled, while the call was with this PBX (a
--                                    prompt, a bot, a queue, a ring that had not been answered yet);
--                      bridged_party a BYE arrived on a call the caller was bridged onto a phone or a carrier
--                                    for. siphon-sip reports it as one `bye` whichever of the two sent it, so
--                                    caller and callee cannot be told apart yet;
--                      bot           the voice bot's own report ended the conversation and this PBX hung up
--                                    on it, with nothing else between;
--                      flow          this PBX ended it: a hang-up or reject block, a timeout, an error, or
--                                    siphon-sip tearing the call down for its own reason;
--                      transfer      a voice bot's transfer took the caller out of the flow.
--   direction        `inbound` or `outbound`: the direction of the flow the call entered, or of the call an
--                    API token placed.
--   caller_withheld  Whether the caller withheld their identity (Privacy header or an anonymous From).
--   trunk_id         Already there since 0061, for the trunk a call placed through the API left through. It
--                    now also names the trunk a call that arrived over SIP came in on, settled from its
--                    source address the way a voice bot's call context settles it. Unambiguous because
--                    `api_token_name` says which of the two it is: set for an API-placed call, null for every
--                    call that arrived over SIP.
--   voice_bots       Every voice bot the call was handed to, in order, as a JSON array of
--                    {id, name, report}: `name` is the bot's name when it was recorded (null once the bot is
--                    gone), `report` is {kind: chose, option} | {kind: finished} | {kind: failed, reason} |
--                    {kind: transferred, to, mode}, or null when the call ended with the bot still on it.
--
-- **Expanding.** It only adds nullable columns, so the release before this keeps reading and writing
-- `calls` as it did. `compatible_from` stays at 85.
ALTER TABLE calls ADD COLUMN answered_at timestamptz;
ALTER TABLE calls ADD COLUMN ended_by text
    CHECK (ended_by IN ('caller', 'bridged_party', 'bot', 'flow', 'transfer'));
ALTER TABLE calls ADD COLUMN direction text CHECK (direction IN ('inbound', 'outbound'));
ALTER TABLE calls ADD COLUMN caller_withheld boolean;
ALTER TABLE calls ADD COLUMN voice_bots jsonb CHECK (jsonb_typeof(voice_bots) = 'array');
