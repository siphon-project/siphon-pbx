-- A third thing a model can be set up for: drafting a call flow.
--
-- Why this is a capability of its own rather than the language model that already exists. A provider row
-- is a kind plus a capability, and the pair decides "what leaves this machine" — which is the one thing
-- an organisation has to be told plainly. The language-model capability sends the text of a call's
-- transcript. Drafting a flow sends something entirely different: what an administrator typed, plus the
-- organisation's own directory — its extension numbers, trunk names, prompt names, schedules and queues.
-- Neither sentence covers the other, and `ai/providers.rs::Capability::sends` is the single definition the
-- console prints, so collapsing the two would have printed a false one.
--
-- The consequence that matters, and the reason to prefer the extra row: consent stays per capability. An
-- organisation that set a language model up to summarise its transcripts has NOT thereby agreed to send
-- its directory anywhere. It has to add a flow-copilot model, and the console says what that means.
--
-- Nothing here sends call content, so the operator-view carve-out on call content does not apply to it.
--
-- Expanding: it widens one CHECK and touches no row. An older release reads every existing row exactly as
-- before and simply cannot read a 'flow-copilot' one — of which it has none, since it cannot create one.
-- `compatible_from` therefore stays where it is.
ALTER TABLE ai_models DROP CONSTRAINT ai_models_capability_check;
ALTER TABLE ai_models ADD CONSTRAINT ai_models_capability_check
    CHECK (capability IN ('speech-to-text', 'language-model', 'flow-copilot'));

-- The language column stays a recogniser's alone. Restated because the constraint above is the one that
-- names the new capability, and a reader checking whether a copilot model takes a language should find
-- the answer beside it: it does not, and this is what refuses one.
--
-- Unchanged from 0030; kept here only as the comment. The constraint itself is not redefined, because
-- `capability = 'speech-to-text'` already excludes the new word.
