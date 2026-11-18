-- What an extension does with a call placed to it, beyond ringing its phone: do-not-disturb, and forwards of
-- every call, of a call that finds the phone busy, and of one it rings for the no-answer time without being
-- answered or cannot ring at all.
--
-- A forward's target is one text value: an extension of the same organisation (2 to 6 digits, not starting
-- with 0, as an extension number is) or a number outside in international form (a `+` and 6 to 15 digits). The
-- two cannot be mistaken for each other, which is why one column holds either. The shape is checked here as
-- well as where a forward is set, as a backstop; that the extension exists, is not the extension itself and
-- that the number is no emergency number need the organisation's rows and plan, and are checked where the
-- forward is set. An extension forwarded to cannot be deleted while it is (see extensions::delete).
--
-- Expanding: four nullable or defaulted columns no release before this one reads. `compatible_from` stays at
-- the previous migration's value.
ALTER TABLE extensions
    ADD COLUMN do_not_disturb boolean NOT NULL DEFAULT false,
    ADD COLUMN forward_always text,
    ADD COLUMN forward_busy text,
    ADD COLUMN forward_no_answer text,
    ADD COLUMN forward_no_answer_seconds integer NOT NULL DEFAULT 20,
    ADD CONSTRAINT extensions_forward_no_answer_seconds_range
        CHECK (forward_no_answer_seconds BETWEEN 5 AND 120),
    ADD CONSTRAINT extensions_forward_always_shape
        CHECK (forward_always IS NULL OR forward_always ~ '^([1-9][0-9]{1,5}|\+[1-9][0-9]{5,14})$'),
    ADD CONSTRAINT extensions_forward_busy_shape
        CHECK (forward_busy IS NULL OR forward_busy ~ '^([1-9][0-9]{1,5}|\+[1-9][0-9]{5,14})$'),
    ADD CONSTRAINT extensions_forward_no_answer_shape
        CHECK (forward_no_answer IS NULL OR forward_no_answer ~ '^([1-9][0-9]{1,5}|\+[1-9][0-9]{5,14})$'),
    ADD CONSTRAINT extensions_forward_not_to_itself
        CHECK (forward_always IS DISTINCT FROM number
           AND forward_busy IS DISTINCT FROM number
           AND forward_no_answer IS DISTINCT FROM number);
