-- Three more things a feature code can do, all to the extension of the phone that dialled it: put its
-- do-not-disturb on or off, set one of its three forwards to a number given after the code, and cancel
-- one of them or all three.
--
-- **Why the extension is not a column here.** Like a pickup's target, it is not something the row says. The
-- code acts on the extension the call came from, as the call already knows it from the registration that
-- was checked, so one row serves every phone of the organisation and the same code cannot reach a
-- colleague's settings. For the same reason the forward's target is not stored: `*72` takes the digits
-- dialled after it (`feature_codes::FeatureAction::takes_an_argument`), which is also why only an action
-- that says so may consume them, and `*721` still cannot find a code that takes none.
--
-- **CONTRACTING, and `compatible_from` therefore rises to 97, by 0062's reasoning.** The release before this
-- one reads `feature_codes.action` through `feature_codes::from_row`, which turns a kind it does not know
-- into `Error::Corrupt` rather than skipping the row, so the moment one of these rows exists an older
-- release cannot render the organisation's feature-code list at all. The same verdict as 0062, for the same
-- shape.
--
-- Two columns rather than reusing `toggle_state`: that one is held to `set_toggle` by that action's
-- completeness constraint, and a column that means two things depending on another column is how a row says
-- something no reader expected.
ALTER TABLE feature_codes
    ADD COLUMN do_not_disturb_state text,
    ADD COLUMN forward_kind text;

ALTER TABLE feature_codes DROP CONSTRAINT feature_codes_action_known;
ALTER TABLE feature_codes ADD CONSTRAINT feature_codes_action_known
    CHECK (action IN ('set_toggle', 'pick_up', 'set_do_not_disturb', 'forward', 'cancel_forward'));

-- A state is present exactly when the action is `set_do_not_disturb`, so a row can never say it while
-- naming no state, nor carry one it would never read. `IS NOT NULL` is written out in the first arm because
-- `NULL IN (...)` is NULL and a CHECK that evaluates to NULL passes: without it a row with no state at all
-- would be admitted.
ALTER TABLE feature_codes ADD CONSTRAINT feature_codes_do_not_disturb_complete CHECK (
    (action = 'set_do_not_disturb' AND do_not_disturb_state IS NOT NULL
        AND do_not_disturb_state IN ('on', 'off', 'flip'))
    OR (action <> 'set_do_not_disturb' AND do_not_disturb_state IS NULL)
);

-- Which forward, present exactly for the two forward actions. `all` is only a cancel's: there is no one
-- number to forward everything to.
ALTER TABLE feature_codes ADD CONSTRAINT feature_codes_forward_complete CHECK (
    (action = 'forward' AND forward_kind IS NOT NULL
        AND forward_kind IN ('always', 'busy', 'no_answer'))
    OR (action = 'cancel_forward' AND forward_kind IS NOT NULL
        AND forward_kind IN ('always', 'busy', 'no_answer', 'all'))
    OR (action NOT IN ('forward', 'cancel_forward') AND forward_kind IS NULL)
);

-- Whether one of these may announce: it can. The change is made, then the caller hears the confirmation and
-- is hung up on, as with a toggle. Nothing is played when it could not be made, as for a toggle.
