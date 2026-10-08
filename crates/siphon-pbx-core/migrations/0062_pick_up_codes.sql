-- A second thing a feature code can do: take over a call ringing somewhere else in the organisation.
--
-- **Why the target is not a column here.** `*8` takes whatever is ringing and `*8201` takes the call
-- ringing at 201, so which call a pickup takes comes from the digits dialled *after* the code rather than
-- from this row (`feature_codes::lookup_dialled`). One row therefore serves every extension of the
-- organisation. A target column would mean one code to create per desk, and it would not even cover the
-- form a busy-lamp key actually sends, which is the code with the watched extension appended.
--
-- That is also why `FeatureAction::takes_an_argument` exists rather than a prefix match being allowed in
-- general: without it `*721` would find `*72` and flip night mode on one mis-keyed digit.
--
-- **CONTRACTING, and `compatible_from` therefore rises to 62.** The release before this one reads
-- `feature_codes.action` through `feature_codes::from_row`, which turns a kind it does not know into
-- `Error::Corrupt` rather than skipping the row — so the moment one `pick_up` row exists, an older
-- release cannot render the organisation's feature-code list **at all**, and an administrator cannot even
-- delete the row that is doing it without reaching for SQL. Migration 0044's own comment makes exactly
-- this argument about exactly this shape, for `audit_log`'s `actor_kind`, and declines to widen it for
-- that reason. So the same verdict is taken here rather than a different one.
--
-- Note that this differs from how 0048 classified itself. That one widens `ai_models.capability`, whose
-- reader (`ai::providers`'s `from_stored`) *also* answers `Error::Corrupt` for a word it does not know,
-- and it is recorded as expanding. Which of the two readings is right is not settled here; what is
-- settled is that the safe direction for a rollback is the one that does not need a database restore to
-- be discovered, so this entry takes the stricter one.
--
-- Nothing else about a pickup needs storing. The calls that are ringing are live state, held in the
-- process that owns them (`siphon_pbx_control::ringing`), and a pickup leaves an ordinary `calls` row on
-- both sides: the picked-up caller's says it was answered by the extension that took it, and the picking
-- phone's says it dialled the code. So "who grabbed that call" is already answered by the call log.
ALTER TABLE feature_codes DROP CONSTRAINT feature_codes_action_known;
ALTER TABLE feature_codes ADD CONSTRAINT feature_codes_action_known
    CHECK (action IN ('set_toggle', 'pick_up'));

-- A pickup names no toggle, which the existing completeness constraint already requires of any action
-- that is not `set_toggle`: its second arm is `action <> 'set_toggle' AND toggle_id IS NULL AND
-- toggle_state IS NULL`. Restated here as the comment rather than redefined, so a reader looking for
-- what stops a `pick_up` row carrying a toggle finds the answer beside the constraint that admits it.

-- A pickup cannot announce anything, and this is the database's half of that rule.
--
-- Every other code does something and hangs up, so it can play a confirmation. A pickup joins two people
-- who are then talking to each other: there is no moment at which a prompt could be played to whoever
-- dialled it without playing it into their conversation. `feature_codes::check_confirmation_suits`
-- refuses it through the API with a sentence saying so; this is what stops a direct insert storing a
-- field nothing would ever read.
ALTER TABLE feature_codes ADD CONSTRAINT feature_codes_pick_up_says_nothing
    CHECK (action <> 'pick_up' OR confirmation IS NULL);
