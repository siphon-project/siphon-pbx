//! The legs one call placed, as the control plane names them.
//!
//! siphon-sip is a back-to-back user agent: each phone or carrier a call rings is its own SIP dialog on a
//! Call-ID siphon-sip generates, and the B-leg INVITE carries no reference to the call that placed it. The
//! per-branch dial events are the only join, so this is where they are collected — keyed on `leg_id`,
//! which is stable across a 401/407 or 422 retry of the same leg.
//!
//! Per call, owned by that call's actor, written out with its record and gone with it. Nothing here is
//! shared, so nothing here locks.

use std::collections::HashMap;

use siphon_pbx_core::calls::{LegEnd, LegOutcome, LegRecord};

/// A branch of a dial, as the control plane names it — on creation, and again with its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// siphon-sip's own id for the leg, stable across a 401/407 or 422 retry of it.
    pub leg_id: String,
    /// The Call-ID the leg's INVITE carries.
    pub sip_call_id: String,
    /// The URI the branch rang.
    pub target: String,
    /// The registered address-of-record the branch was dialled for, when the target was one. Absent for
    /// a URI dialled as written, which is every branch of a call going out a trunk.
    pub aor: Option<String>,
    /// How the branch ended, or `None` when it has only just been created.
    pub ended: Option<BranchEnd>,
}

/// How a branch of a dial ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchEnd {
    pub outcome: LegOutcome,
    pub code: Option<u16>,
    pub reason: Option<String>,
}

/// How many legs of one call are kept.
///
/// A ring group is a handful and a hunt down the trunks is a handful more, but a flow is a graph an
/// administrator draws: one that loops through a ring keeps placing legs for as long as the caller holds.
/// Past this the legs are counted and not kept, so a call cannot grow without bound in memory or in one
/// insert at the end. Generous enough that no real flow reaches it.
const MAX_LEGS: usize = 64;

/// The legs of one call, in the order the control plane named them.
#[derive(Debug, Default)]
pub struct Legs {
    /// `leg_id` in the order the branches were created, so the record reads in ring order.
    order: Vec<String>,
    legs: HashMap<String, LegRecord>,
    /// Branches that arrived once the call was already holding as many legs as are kept.
    dropped: usize,
}

impl Legs {
    /// Note a branch the control plane has created. A second `DialBranch` for a leg already known is the
    /// same leg retried after a challenge, so it keeps the row it has.
    pub fn created(&mut self, leg: LegRecord) {
        if self.legs.contains_key(&leg.leg_id) {
            return;
        }
        if self.legs.len() >= MAX_LEGS {
            self.dropped += 1;
            return;
        }
        self.order.push(leg.leg_id.clone());
        self.legs.insert(leg.leg_id.clone(), leg);
    }

    /// Note how a branch ended. The first outcome wins: the rail reports each branch once, and a second
    /// report would otherwise overwrite an answer with the teardown that followed it.
    ///
    /// Answers whether the leg was known, so a caller can say plainly that an outcome arrived for a
    /// branch it never saw created rather than inventing a leg from it — a leg with no creation has no
    /// target, no AoR and no start, and a row made up of blanks reads as a phone that was rung.
    pub fn ended(&mut self, leg_id: &str, end: LegEnd) -> bool {
        match self.legs.get_mut(leg_id) {
            Some(leg) => {
                if leg.ended.is_none() {
                    leg.ended = Some(end);
                }
                true
            }
            None => false,
        }
    }

    /// Note that every leg still ringing was stopped, and say how many were.
    ///
    /// **For a dial this side gave up on, whose branch reports lose a race with the call's own end.**
    /// `cancel_dial` CANCELs each phone and siphon-sip reports each as a branch that failed `cancelled`,
    /// so the outcome does arrive — but it arrives on the mailbox *behind* the queue's own "this caller
    /// now leaves by the failover route", and a flow whose failover hangs up ends the call before the
    /// actor has read that far. The leg is then written out as still ringing: a row in the call log that
    /// says a phone was left alerting on a call that is over, which is the one thing it is not.
    ///
    /// Said from this side's own knowledge rather than from the event, which is sound because an accepted
    /// `cancel_dial` *is* the knowledge: siphon-sip holds its reply until the dial has ended, and the
    /// phone's 487 is what ends it. A report that does arrive in time still wins — [`Self::ended`] keeps
    /// the first outcome — so this only ever fills in what the race would have left blank.
    pub fn all_ringing_cancelled(&mut self, at: jiff::Timestamp) -> usize {
        let open: Vec<String> = self
            .order
            .iter()
            .filter(|leg_id| {
                self.legs
                    .get(*leg_id)
                    .is_some_and(|leg| leg.ended.is_none())
            })
            .cloned()
            .collect();
        for leg_id in &open {
            self.ended(
                leg_id,
                LegEnd {
                    outcome: LegOutcome::Cancelled,
                    code: None,
                    reason: None,
                    at,
                },
            );
        }
        open.len()
    }

    /// The extension of the organisation the leg that answered was dialled at, when it was dialled at
    /// one.
    ///
    /// **Who the party on the other side of an answered call is, as far as this call can say.** A
    /// transfer the *caller* asks for hands that party over, so this is the number the phone it is
    /// handed to is shown — and `None`, for a carrier a call out reached, is the honest answer rather
    /// than a near miss: the request URI a call out was placed with is a number as the carrier wanted
    /// it written, not a number anybody can call back.
    pub fn answered_extension(&self) -> Option<&str> {
        self.order
            .iter()
            .filter_map(|leg_id| self.legs.get(leg_id))
            .find(|leg| {
                leg.ended
                    .as_ref()
                    .is_some_and(|ended| ended.outcome == LegOutcome::Answered)
            })
            .and_then(|leg| leg.extension_number.as_deref())
    }

    /// The SIP Call-ID of the leg that answered, when one has: the dialog siphon-sip made for the party the
    /// caller was connected to, as its `DialBranch` named it.
    pub fn answered_sip_call_id(&self) -> Option<&str> {
        self.order
            .iter()
            .filter_map(|leg_id| self.legs.get(leg_id))
            .find(|leg| {
                leg.ended
                    .as_ref()
                    .is_some_and(|ended| ended.outcome == LegOutcome::Answered)
            })
            .map(|leg| leg.sip_call_id.as_str())
    }

    /// The address-of-record of the leg that answered, when one has.
    pub fn answered_aor(&self) -> Option<&str> {
        self.order
            .iter()
            .filter_map(|leg_id| self.legs.get(leg_id))
            .find(|leg| {
                leg.ended
                    .as_ref()
                    .is_some_and(|ended| ended.outcome == LegOutcome::Answered)
            })
            .and_then(|leg| leg.aor.as_deref())
    }

    /// The URI the leg that answered rang, when one has: how an IMS line, which names no
    /// address-of-record, is traced back to the extension it was rung for.
    pub fn answered_target(&self) -> Option<&str> {
        self.order
            .iter()
            .filter_map(|leg_id| self.legs.get(leg_id))
            .find(|leg| {
                leg.ended
                    .as_ref()
                    .is_some_and(|ended| ended.outcome == LegOutcome::Answered)
            })
            .map(|leg| leg.target.as_str())
    }

    /// The extension this call dialled the leg standing on `sip_call_id` at, when it dialled one.
    ///
    /// **This is the whole of how a transfer from a party the call *dialled* is authorised.** A REFER
    /// from such a leg names its own dialog's Call-ID, which is the `leg_sip_call_id` the leg's
    /// `DialBranch` carried, so this is what turns "some leg of this call asked" into "this extension
    /// of this organisation asked". There is nothing of the asking party's to believe: the number
    /// comes from the address-of-record *we* resolved out of the directory and dialled.
    ///
    /// `None` for a leg that is not one of the organisation's extensions — a carrier a call out
    /// reached, which has no extension number — and for one this call never created or no longer
    /// holds. Both refuse, which is the safe direction: a leg whose record was dropped past the cap is
    /// one this call cannot say anything about.
    pub fn extension_of(&self, sip_call_id: &str) -> Option<&str> {
        self.legs
            .values()
            .find(|leg| leg.sip_call_id == sip_call_id)
            .and_then(|leg| leg.extension_number.as_deref())
    }

    /// How many legs are held.
    pub fn len(&self) -> usize {
        self.legs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.legs.is_empty()
    }

    /// How many branches were not kept because the call was already holding as many legs as are kept.
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// Take the legs out, in ring order, leaving the store empty.
    pub fn take(&mut self) -> Vec<LegRecord> {
        let taken = std::mem::take(&mut self.order)
            .into_iter()
            .filter_map(|leg_id| self.legs.remove(&leg_id))
            .collect();
        // `order` and `legs` are written together, so nothing should be left; clearing says so rather
        // than trusting it.
        self.legs.clear();
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(1_760_000_000 + seconds).expect("a timestamp")
    }

    fn branch(leg_id: &str, extension: &str) -> LegRecord {
        LegRecord {
            leg_id: leg_id.to_owned(),
            sip_call_id: format!("b2b-{leg_id}@example.invalid"),
            target: format!("sip:{extension}@192.0.2.10:5060"),
            aor: Some(format!("sip:{extension}@office.test")),
            extension_number: Some(extension.to_owned()),
            started_at: at(0),
            ended: None,
            kind: siphon_pbx_core::calls::LegKind::Branch,
            presented_caller: None,
        }
    }

    fn ended(outcome: LegOutcome, code: u16) -> LegEnd {
        LegEnd {
            outcome,
            code: Some(code),
            reason: Some("Request Terminated".to_owned()),
            at: at(4),
        }
    }

    #[test]
    fn a_ring_group_keeps_one_leg_per_branch_in_the_order_they_were_placed() {
        let mut legs = Legs::default();
        legs.created(branch("leg-1", "201"));
        legs.created(branch("leg-2", "202"));
        legs.created(branch("leg-3", "203"));
        assert!(legs.ended("leg-2", ended(LegOutcome::Answered, 200)));
        assert!(legs.ended("leg-1", ended(LegOutcome::Cancelled, 487)));
        assert!(legs.ended("leg-3", ended(LegOutcome::Rejected, 486)));
        let taken = legs.take();
        assert_eq!(
            taken
                .iter()
                .map(|leg| leg.leg_id.as_str())
                .collect::<Vec<_>>(),
            ["leg-1", "leg-2", "leg-3"],
            "the order is the order the branches were created, not the order they ended"
        );
        assert_eq!(
            taken[1].ended.as_ref().map(|end| end.outcome),
            Some(LegOutcome::Answered)
        );
    }

    #[test]
    fn the_same_branch_named_twice_is_one_leg_and_keeps_its_first_outcome() {
        // A leg retried after a 401/407 keeps its `leg_id`, so the second `DialBranch` is the same leg.
        let mut legs = Legs::default();
        legs.created(branch("leg-1", "201"));
        legs.created(branch("leg-1", "201"));
        assert_eq!(legs.len(), 1);
        assert!(legs.ended("leg-1", ended(LegOutcome::Answered, 200)));
        assert!(legs.ended("leg-1", ended(LegOutcome::Cancelled, 487)));
        let taken = legs.take();
        assert_eq!(taken.len(), 1);
        assert_eq!(
            taken[0].ended.as_ref().map(|end| end.outcome),
            Some(LegOutcome::Answered),
            "the teardown that follows an answer must not overwrite it"
        );
    }

    #[test]
    fn an_outcome_for_a_branch_that_was_never_created_invents_no_leg() {
        // The one case that would put a row on the call detail for a phone nobody rang.
        let mut legs = Legs::default();
        assert!(!legs.ended("leg-unknown", ended(LegOutcome::Timeout, 408)));
        assert!(legs.is_empty());
        assert!(legs.take().is_empty());
    }

    #[test]
    fn the_leg_that_answered_is_the_one_whose_address_of_record_is_reported() {
        let mut legs = Legs::default();
        legs.created(branch("leg-1", "201"));
        legs.created(branch("leg-2", "202"));
        assert_eq!(legs.answered_aor(), None, "nobody has answered yet");
        legs.ended("leg-1", ended(LegOutcome::Cancelled, 487));
        assert_eq!(
            legs.answered_aor(),
            None,
            "a cancelled branch is not an answer"
        );
        legs.ended("leg-2", ended(LegOutcome::Answered, 200));
        assert_eq!(legs.answered_aor(), Some("sip:202@office.test"));
    }

    #[test]
    fn a_leg_still_ringing_when_the_call_ends_is_kept_as_ringing() {
        let mut legs = Legs::default();
        legs.created(branch("leg-1", "201"));
        let taken = legs.take();
        assert_eq!(taken.len(), 1);
        assert!(
            taken[0].ended.is_none(),
            "a leg the rail never reported must not claim an outcome"
        );
    }

    #[test]
    fn the_store_drains_to_baseline_once_every_leg_it_was_given_is_taken() {
        // The steady-state check: ring after ring on the one call, every branch reported, and the store
        // is back to empty with nothing left in either half of it.
        let mut legs = Legs::default();
        for ring in 0..8 {
            for branch_number in 0..4 {
                let leg_id = format!("ring-{ring}-branch-{branch_number}");
                legs.created(branch(&leg_id, "201"));
                assert!(legs.ended(&leg_id, ended(LegOutcome::Timeout, 408)));
            }
        }
        assert_eq!(legs.len(), 32, "every branch of every ring is held");
        assert_eq!(legs.take().len(), 32);
        assert!(legs.is_empty(), "the store did not drain");
        assert_eq!(legs.len(), 0);
        assert_eq!(legs.order.len(), 0, "the ring order outlived the legs");
        assert_eq!(legs.legs.len(), 0);
        // Taking again on a drained store answers nothing and leaves it drained.
        assert!(legs.take().is_empty());
        assert!(legs.is_empty());
    }

    #[test]
    fn a_flow_that_rings_for_ever_cannot_grow_the_call_without_bound() {
        let mut legs = Legs::default();
        for leg_number in 0..(MAX_LEGS * 3) {
            legs.created(branch(&format!("leg-{leg_number}"), "201"));
        }
        assert_eq!(legs.len(), MAX_LEGS, "the store is capped");
        assert_eq!(
            legs.dropped(),
            MAX_LEGS * 2,
            "and says what it did not keep"
        );
        // The positive control: under the cap nothing is dropped, so the cap is what the assertion above
        // measured rather than a store that drops everything.
        let mut few = Legs::default();
        few.created(branch("leg-1", "201"));
        assert_eq!(few.dropped(), 0);
        assert_eq!(few.len(), 1);
    }
}
