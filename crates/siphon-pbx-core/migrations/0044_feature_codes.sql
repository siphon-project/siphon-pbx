-- A dialled string that is a feature rather than a destination, and a record of each time one was used.
--
-- **Why this cannot be a flow number, which is the first thing to try.** `flow_numbers.number` is a
-- primary key over the number *alone* (migration 0001), and `flows::live_for_number` matches it with no
-- organisation in the query, deliberately: a DID leads to one flow on the whole system, so the number by
-- itself settles which organisation the call belongs to. A feature code is the opposite kind of thing.
-- Every organisation wants `*72` to mean the same thing inside its own walls, so a globally unique claim
-- could hand `*72` to exactly one organisation on the deployment and leave every other one unable to
-- have the feature at all. The code therefore belongs to its organisation, which is what the primary key
-- over `(tenant_id, code)` says.
--
-- **The reserved prefix is what keeps a code from shadowing a real extension or number, and it makes the
-- collision impossible rather than merely ordered.** Three validators already fence the numeric
-- namespace, each independently:
--
--   * a flow's claimed number goes through `is_dialable` (an optional leading `+`, then 1 to 32 ASCII
--     digits and nothing else), so a flow cannot claim `*72` today and never could;
--   * an extension number is 2 to 6 digits not starting with `0` (`extensions::check_number`);
--   * a block of numbers is 7 to 15 digits not starting with `0` (`NumericNumber::parse`).
--
-- Requiring the first character to be `*` or `#` puts a feature code outside all three at once. So the
-- precedence question — which claim wins when two match — has no answer here because no dialled string
-- can ever match both. That is the same move migration 0034 made when it put a number block's floor above
-- the longest extension, and the same kind of test holds it: `a_feature_code_can_never_be_a_number`
-- compares this constraint against those three validators across the crate boundary, so loosening either
-- side alone fails a named test rather than silently opening a shadowing path.
--
-- The rest of the pattern is `[*#0-9]`, which keeps a code to what a telephone keypad can actually
-- send. Letters are excluded for that reason and not for a storage one.
--
-- **The audit log is deliberately NOT widened, and no second log is added either.** A code dialled from
-- a desk phone changes the organisation's configuration, so the organisation must be able to answer "who
-- put us in night mode at 18:03?". The obvious home is `audit_log`, and it is the wrong one twice over.
-- Its `actor_kind` CHECK allows only `user` and `operator` (migration 0009) and `audit::entries` turns an
-- unrecognised kind into `Error::Corrupt` rather than skipping the row, so a third kind would make an
-- *older* release fail to render its audit page at all the moment one of these rows existed. That is a
-- CONTRACTING change, which makes a rollback a dump restore rather than an image swap — far too dear for
-- this. And a phone is not an account, so recording it as one would be a lie that outlives the release.
--
-- A table of our own was the next idea and is also wrong, because the record already exists. A call that
-- dials a feature code is an ordinary call: it writes a `calls` row carrying the number it dialled (which
-- *is* the code) and the extension that placed it (`calls.calling_extension`, migration 0039), and its
-- path trace carries the Set override block with the note of what the toggle became. So "who put us in
-- night mode at 18:03" is answered by the call log, in more detail than a second table would have held,
-- and `toggles.changed_at` already says when the switch last moved. Adding a log beside that would be the
-- duplicate record this project refuses, not an audit trail.

-- **Expanding.** Two new tables, plus one unique key on `toggles` that `id` being a primary key already
-- implies, so it cannot fail on any existing row. No column of an existing table changes and no
-- constraint is widened or narrowed. A release that knows nothing of the tables serves no feature codes,
-- which is exactly what every release before this one did, and reads neither. `compatible_from` therefore
-- stays at 42, which 42 raised it to and which it may not go below.

-- So a feature code can reference a toggle *of its own organisation* with one composite foreign key. The
-- same move migration 0004 made for users, flows and prompts, and for the same reason: without it the
-- reference would have to be to `toggles (id)` alone, which any organisation's toggle would satisfy.
ALTER TABLE toggles ADD CONSTRAINT toggles_tenant_id_id_key UNIQUE (tenant_id, id);

CREATE TABLE feature_codes (
    tenant_id uuid NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    code text NOT NULL,
    name text NOT NULL,
    action text NOT NULL,
    -- Set exactly when `action = 'set_toggle'`, which the completeness constraint below holds. Composite
    -- with the organisation so a code can only ever name a toggle of its own organisation: a bare
    -- reference to `toggles (id)` would be satisfied by any organisation's toggle, and a code that flipped
    -- somebody else's night mode is precisely the cross-organisation reach this must not have.
    toggle_id uuid,
    toggle_state text,
    -- What the caller hears when the code did what it says, if anything. Optional, and a prompt of the
    -- organisation's own library rather than anything generated: there is no sensible default phrase,
    -- since the one worth saying names the switch ("the office is now closed") and only the operator
    -- knows what that is. With none set the call is simply hung up, which is what a desk phone's user
    -- reads as "it took" — the universal convention for a feature code with no announcement.
    --
    -- Nothing is played when the action could NOT be carried out, deliberately: the one thing worse
    -- than silence here is hearing "the office is now closed" when the switch did not move. The call
    -- log carries the reason, which is where an operator looks.
    confirmation uuid,
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, code),
    -- A name an operator can read in a list, unique inside the organisation like every other named thing.
    UNIQUE (tenant_id, name),
    -- RESTRICT, not CASCADE, and that is deliberate. Cascading would make deleting a toggle silently
    -- remove the code that flips it, which is the same shape of silent config loss the house refuses
    -- everywhere else: a prompt or a schedule still used by a flow cannot be deleted either, it is
    -- refused naming the user. `toggles::delete` makes that refusal a readable message; this is the
    -- backstop for two operators racing between the check and the delete.
    FOREIGN KEY (tenant_id, toggle_id) REFERENCES toggles (tenant_id, id) ON DELETE RESTRICT,
    -- Composite and RESTRICT for both the same reasons as the toggle above.
    FOREIGN KEY (tenant_id, confirmation) REFERENCES prompts (tenant_id, id) ON DELETE RESTRICT,
    -- The reserved namespace, argued at length above: a code starts with `*` or `#`, then 1 to 15 more
    -- of what a keypad sends, so 2 to 16 characters in all — exactly what `feature_codes::CODE_LENGTH`
    -- admits. It read `{0,15}` first, which would have let a direct insert store a bare `*` that
    -- `check_code` refuses, and a backstop looser than the code it backs is not a backstop.
    CONSTRAINT feature_codes_reserved_prefix CHECK (code ~ '^[*#][*#0-9]{1,15}$'),
    CONSTRAINT feature_codes_action_known CHECK (action IN ('set_toggle')),
    -- An action's own fields are present exactly when that action is the one stored, so a row can never
    -- say `set_toggle` while naming no toggle. Without this the enum would be a suggestion and the code
    -- reading it would need a fallback for a state the database should never have allowed.
    CONSTRAINT feature_codes_set_toggle_complete CHECK (
        (action = 'set_toggle'
            AND toggle_id IS NOT NULL
            AND toggle_state IN ('on', 'off', 'flip'))
        OR (action <> 'set_toggle' AND toggle_id IS NULL AND toggle_state IS NULL)
    )
);

COMMENT ON TABLE feature_codes IS
    'A dialled string that is a feature rather than a destination, per organisation. The code must start '
    'with * or #, which is what keeps it outside every number and extension namespace.';

CREATE INDEX feature_codes_toggle_id ON feature_codes (tenant_id, toggle_id)
    WHERE toggle_id IS NOT NULL;

CREATE INDEX feature_codes_confirmation ON feature_codes (tenant_id, confirmation)
    WHERE confirmation IS NOT NULL;
