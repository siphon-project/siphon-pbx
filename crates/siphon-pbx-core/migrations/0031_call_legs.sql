-- Every leg a call placed, beside the leg it arrived on.
--
-- siphon-sip is a back-to-back user agent, so each phone or carrier a call rings is its own SIP dialog
-- on a Call-ID siphon-sip generates. Nothing on the wire ties such a leg to the call that placed it: the
-- B-leg INVITE carries no reference to the A-leg at all. The control plane's per-branch dial events are
-- the only join, and they name the branch by `leg_id` and by the Call-ID its INVITE carries. Recording
-- that Call-ID is what makes the leg's own captured traffic readable, since every capture read is by
-- Call-ID.
--
-- **One row per branch, not per target.** A ring group of four rings four branches and each one is
-- reported with its own outcome, so an operator can finally see which phone declined, which rang out and
-- which was cancelled because another answered. A target nobody has registered yields no branch, and so
-- gets no row: there was nothing on the wire to show.
--
-- **Written with the call, and gone with it.** The legs are part of the call's record, so they are
-- inserted in the same transaction and cascade when the call is deleted with its organisation. That is
-- also why `call_id` is a real reference and not a loose Call-ID join: unlike the capture firehose these
-- rows are bounded by the calls that made them.
--
-- What cannot wait for the end of the call is the *claim* on each leg's captured traffic, which the live
-- adapter makes as the branch is created. A claim reaches only a minute back, so one made when the call
-- ends would leave a long call's leg with its own INVITE outside the window it opens.
--
-- Expanding: one new table. A release that knows nothing of it writes no legs and reads none, which is
-- the state every call recorded before this is in. `compatible_from` stays at 27.
CREATE TABLE call_legs (
    call_id uuid NOT NULL REFERENCES calls (id) ON DELETE CASCADE,
    -- Where the leg sits among the call's legs, so they read back in the order they were placed.
    position integer NOT NULL,
    -- siphon-sip's own id for the B-leg, stable across a 401/407 or 422 retry of that leg.
    leg_id text NOT NULL,
    -- The Call-ID the leg's INVITE carries: the join to its captured traffic and to its CDR.
    sip_call_id text NOT NULL,
    -- The URI the branch actually rang. For a target given as an address-of-record this is the contact
    -- it resolved to, which is why it is kept beside the AoR rather than instead of it.
    target text NOT NULL,
    -- The registered address-of-record the branch was dialled for, when the target was one. Absent for a
    -- URI dialled as written, including a carrier.
    aor text,
    -- The extension that AoR belongs to, when the ring was for one of the organisation's own extensions.
    extension_number text,
    -- How the leg ended. `ringing` is a leg the rail never reported an outcome for, which a call that
    -- ended mid-ring can leave behind; every other value is a branch outcome the rail named. `other` is a
    -- cause a newer siphon-sip named that this release does not know: the leg was real and its Call-ID
    -- still reaches its traffic, so it is kept rather than dropped or called a rejection.
    outcome text NOT NULL CHECK (outcome IN
        ('ringing', 'answered', 'rejected', 'timeout', 'cancelled', 'unsent', 'other')),
    -- The leg's own final response, where it had one, and the reason phrase that came with it.
    code integer CHECK (code BETWEEN 100 AND 699),
    reason text,
    started_at timestamptz NOT NULL,
    -- When the rail reported the leg's outcome; null for a leg that never got one.
    ended_at timestamptz,
    -- Reading a page of calls' legs, in the order they were placed, is the only query there is, and this
    -- key serves it: no separate index, and none on `sip_call_id` either until something reads by it.
    PRIMARY KEY (call_id, position),
    CHECK (ended_at IS NULL OR ended_at >= started_at),
    CHECK ((outcome = 'ringing') = (ended_at IS NULL))
);
