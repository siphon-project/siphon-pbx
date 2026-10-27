-- `audit_log.actor_kind` gains `voice_bot`: an organisation's audit log records every transfer its voice
-- bot asked for (or the operator's deployment bot asked for on one of its calls), whatever came of it,
-- with the bot as the actor (its id, and its name as it was then).
--
-- **Contracting.** The release before this reads `actor_kind` through `audit::list`, which turns a kind it
-- does not know into `Error::Corrupt` rather than skipping the row. Once one bot's transfer is recorded, an
-- older release fails the organisation's whole audit page, and the operator's too, not only that entry.
-- Migration 0044 declined to widen this CHECK for exactly that reason; here the record is wanted enough to
-- pay for it. `compatible_from` is therefore 83, and rolling back below it is a dump restore, not an image
-- swap.
ALTER TABLE audit_log DROP CONSTRAINT audit_log_actor_kind_check;
ALTER TABLE audit_log ADD CONSTRAINT audit_log_actor_kind_check
    CHECK (actor_kind IN ('user', 'operator', 'voice_bot'));
