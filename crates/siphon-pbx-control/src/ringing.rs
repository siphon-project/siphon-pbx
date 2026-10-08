//! Which of the organisation's calls are ringing right now, so another phone can take one over.
//!
//! **Call pickup is the one feature that needs one call to reach another**, and this is the whole of how
//! it does. A phone dials `*8` and the call that answers it has to find a *different* call — one still
//! ringing somewhere in the same organisation — stop the phones that were rung for it, and be joined to
//! the party on the other end. Nothing in a single call's own state can answer "what else is ringing".
//!
//! So: a registry beside the calls, as [`crate::queues`] is. A ringing call puts itself in while it
//! rings and takes itself out when the ring is over, and what it leaves behind is **its own mailbox** —
//! never its state. A pickup is then one message to that mailbox and one answer back, which keeps the
//! architecture's rule intact: each call's actor is the single owner of its state and the only thing
//! that issues a verb for it. Nothing here holds a [`crate::control::CallControl`], sends a verb, or
//! knows anything about SIP.
//!
//! **Why this is not the busy-lamp store.** `siphon_pbx_core::dialog_presence` also knows that an
//! extension is ringing, and it is deliberately not reused: it holds *dialogs*, reported by siphon-sip
//! for the phones watching them, and a dialog cannot be commanded. A pickup needs the mailbox of the
//! call actor that placed the ring, which only this process knows. The two also disagree about
//! coverage — the lamp store is populated only on a deployment that can push a NOTIFY, and it never sees
//! a call an extension *places* (P51) — so building pickup on it would make the feature depend on a
//! subscription somebody's phone may or may not have made.
//!
//! **One organisation's calls are never visible to another.** Every entry is filed under the tenant that
//! placed the ring, and a claim is made against one tenant, which is the organisation the picking phone's
//! own registration belongs to. There is no lookup here that crosses that.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use siphon_pbx_core::TenantId;
use siphon_pbx_flow::ids::ExtensionId;
use tokio::sync::{Mutex, mpsc};

use crate::actor::CallInput;

/// Names one ringing call, process-wide, so a log line is never ambiguous about which it means.
static NEXT_RINGING_KEY: AtomicU64 = AtomicU64::new(1);

/// The key one ringing call is known by while it rings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RingingKey(pub u64);

impl std::fmt::Display for RingingKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

/// One call that is ringing, as the registry holds it.
#[derive(Debug)]
struct Entry {
    key: RingingKey,
    /// Every extension of the organisation this call is ringing. A ring group rings several, and a
    /// directed pickup at any one of them takes this call.
    extensions: Vec<ExtensionId>,
    /// The order it was registered in, which is the order it started ringing. Group pickup takes the
    /// lowest, which is the longest-ringing call.
    ///
    /// The key is the sequence: it comes from one process-wide counter, so comparing keys compares the
    /// moment each ring started with no clock to inject and no timestamp to keep in step.
    inputs: mpsc::Sender<CallInput>,
}

/// Every ringing call in this process, by organisation.
type Registry = Arc<Mutex<HashMap<TenantId, Vec<Entry>>>>;

/// The calls ringing in this process, which a pickup searches.
#[derive(Default)]
pub struct RingingCalls {
    live: Registry,
}

impl std::fmt::Debug for RingingCalls {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RingingCalls")
            .finish_non_exhaustive()
    }
}

impl RingingCalls {
    pub fn new() -> Self {
        Self::default()
    }

    /// Say that this call is now ringing `extensions` of `tenant`, reachable on `inputs`.
    ///
    /// Answers the handle the call holds while it rings. Dropping that handle does **not** deregister
    /// it: a call's actor takes itself out when its ring ends, which is a thing it knows and a `Drop`
    /// cannot await. See [`Alerting::stopped`].
    pub async fn ringing(
        &self,
        tenant: &TenantId,
        extensions: Vec<ExtensionId>,
        inputs: mpsc::Sender<CallInput>,
    ) -> Alerting {
        let key = RingingKey(NEXT_RINGING_KEY.fetch_add(1, Ordering::Relaxed));
        self.live
            .lock()
            .await
            .entry(tenant.clone())
            .or_default()
            .push(Entry {
                key,
                extensions,
                inputs,
            });
        tracing::debug!(
            organisation = %tenant,
            ringing = %key,
            "a call of this organisation is ringing, and can be picked up while it is"
        );
        Alerting {
            key,
            tenant: tenant.clone(),
            live: Arc::clone(&self.live),
        }
    }

    /// Take the call a pickup should have, out of the registry.
    ///
    /// **Removing it is what the claim is**, and that is the one piece of care here: two phones pressing
    /// `*8` in the same instant must not both be handed the same ringing call, so the search and the
    /// removal happen under one lock. The loser finds nothing and is told the room is quiet, which is
    /// true by then.
    ///
    /// `at` names an extension for a directed pickup and is `None` for group pickup, which takes the
    /// longest-ringing call. A directed pickup takes a call only if it is ringing *that* extension —
    /// never the nearest other one.
    ///
    /// A claim that is then not carried out is **not** put back. The call is still there and still
    /// ringing on its own ring timeout, so nothing is lost but its availability to a second `*8` in the
    /// seconds that follow; putting it back would mean undoing a stop that may already have happened.
    pub async fn claim(&self, tenant: &TenantId, at: Option<&ExtensionId>) -> Option<Claimed> {
        let mut live = self.live.lock().await;
        let calls = live.get_mut(tenant)?;
        // Lowest key first: the registry is appended to, so this is the longest-ringing call that
        // matches. Scanning rather than trusting the order keeps that true if a removal ever reorders it.
        let position = calls
            .iter()
            .enumerate()
            .filter(|(_, entry)| match at {
                None => true,
                Some(extension) => entry.extensions.contains(extension),
            })
            .min_by_key(|(_, entry)| entry.key)
            .map(|(position, _)| position)?;
        let entry = calls.remove(position);
        if calls.is_empty() {
            live.remove(tenant);
        }
        Some(Claimed {
            key: entry.key,
            // Whose call it is, for the trace and for the flow's own event. For a directed pickup this
            // is the extension that was asked for; for a group pickup it is the first one this call was
            // ringing, which is the honest answer for a ring group — the call was ringing all of them.
            from: at.cloned().or_else(|| entry.extensions.first().cloned()),
            inputs: entry.inputs,
        })
    }

    /// How many calls are registered as ringing. For the leak test: a deployment with nothing ringing
    /// holds nothing at all, not an empty list per organisation.
    pub async fn held(&self) -> usize {
        self.live.lock().await.values().map(Vec::len).sum()
    }

    /// How many organisations have an entry. The other half of the leak test: the map itself drains.
    pub async fn organisations(&self) -> usize {
        self.live.lock().await.len()
    }
}

/// What a call holds while it is ringing: the way to take itself back out.
#[derive(Debug)]
pub struct Alerting {
    key: RingingKey,
    tenant: TenantId,
    live: Registry,
}

impl Alerting {
    /// The ring is over — answered, given up on, cancelled, or the call has ended.
    ///
    /// Idempotent, and it has to be: a call that was picked up has already been removed by the claim,
    /// and it calls this anyway on its way out rather than remembering which of the two happened.
    pub async fn stopped(&self) {
        let mut live = self.live.lock().await;
        let Some(calls) = live.get_mut(&self.tenant) else {
            return;
        };
        calls.retain(|entry| entry.key != self.key);
        if calls.is_empty() {
            live.remove(&self.tenant);
        }
    }
}

/// A ringing call a pickup has taken out of the registry, and the way to reach its actor.
#[derive(Debug)]
pub struct Claimed {
    key: RingingKey,
    from: Option<ExtensionId>,
    inputs: mpsc::Sender<CallInput>,
}

impl Claimed {
    pub fn key(&self) -> RingingKey {
        self.key
    }

    /// The extension whose call this is, as far as anything can say. `None` only for a ring that
    /// registered no extension at all, which nothing in the tree does.
    pub fn from(&self) -> Option<&ExtensionId> {
        self.from.as_ref()
    }

    /// Ask that call's own actor to be taken over by the phone on `channel`, and wait for its answer.
    ///
    /// The actor is the only thing that may issue a verb for its call, so everything the pickup does to
    /// it — stopping the phones, answering, joining the two — happens there. This carries the request
    /// and brings back what became of it.
    ///
    /// `Err` for a call whose actor has already gone, which is a call that ended between the claim and
    /// this message: a race nothing can close, and the honest answer to it is that the call is not there
    /// to be picked up.
    pub async fn ask_to_be_taken_over(
        self,
        by: ExtensionId,
        channel: String,
    ) -> Result<Result<(), String>, Gone> {
        let (answer, mut waiting) = crate::actor::PickUpAnswered::new();
        self.inputs
            .send(CallInput::PickUpByAnotherPhone {
                by,
                channel,
                answer,
            })
            .await
            .map_err(|_| Gone)?;
        // `None` is every sender gone without one being sent, which is that call's actor having ended
        // between taking the message and answering it.
        waiting.recv().await.ok_or(Gone)
    }
}

/// The ringing call's actor is no longer there to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gone;

impl std::fmt::Display for Gone {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the ringing call ended before it could be picked up")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(name: &str) -> TenantId {
        TenantId::new(name)
    }

    fn mailbox() -> mpsc::Sender<CallInput> {
        mpsc::channel(4).0
    }

    #[tokio::test]
    async fn a_directed_pickup_takes_the_call_ringing_at_the_extension_it_names() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        let _first = ringing
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;
        let _second = ringing
            .ringing(&office, vec![ExtensionId::from("202")], mailbox())
            .await;

        let claimed = ringing
            .claim(&office, Some(&ExtensionId::from("202")))
            .await
            .expect("202's call");
        assert_eq!(claimed.from(), Some(&ExtensionId::from("202")));
        // And 201's is still there, which is what says the claim took the one it was asked for rather
        // than simply the first.
        assert_eq!(ringing.held().await, 1, "only one call was claimed");
    }

    #[tokio::test]
    async fn group_pickup_takes_the_longest_ringing_call() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        let _first = ringing
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;
        let _second = ringing
            .ringing(&office, vec![ExtensionId::from("202")], mailbox())
            .await;
        let claimed = ringing.claim(&office, None).await.expect("a call");
        assert_eq!(claimed.from(), Some(&ExtensionId::from("201")));

        // The positive control, in the pair: registered the other way round, the other one is taken. So
        // this measures the order and not a store that always answers 201.
        let reversed = RingingCalls::new();
        let _later = reversed
            .ringing(&office, vec![ExtensionId::from("202")], mailbox())
            .await;
        let _earlier = reversed
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;
        assert_eq!(
            reversed.claim(&office, None).await.expect("a call").from(),
            Some(&ExtensionId::from("202"))
        );
    }

    /// A directed pickup aimed at a phone that is not ringing takes nothing, even while another phone of
    /// the same organisation is — with the group claim beside it as the control.
    #[tokio::test]
    async fn a_directed_pickup_does_not_fall_back_to_whatever_is_ringing() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        let _call = ringing
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;
        assert!(
            ringing
                .claim(&office, Some(&ExtensionId::from("202")))
                .await
                .is_none(),
            "202 is not ringing, so there is nothing for a pickup aimed at it to take"
        );
        assert!(
            ringing.claim(&office, None).await.is_some(),
            "the same call must be claimable by group pickup, or the assertion above proves nothing"
        );
    }

    /// A ring group rings several extensions, and a directed pickup at any one of them takes the call.
    #[tokio::test]
    async fn a_ring_group_is_picked_up_by_a_pickup_aimed_at_any_of_its_members() {
        for aimed_at in ["201", "202", "203"] {
            let ringing = RingingCalls::new();
            let office = tenant("office");
            let _group = ringing
                .ringing(
                    &office,
                    ["201", "202", "203"]
                        .iter()
                        .map(|at| ExtensionId::from(*at))
                        .collect(),
                    mailbox(),
                )
                .await;
            let claimed = ringing
                .claim(&office, Some(&ExtensionId::from(aimed_at)))
                .await
                .expect("the group's call");
            assert_eq!(
                claimed.from(),
                Some(&ExtensionId::from(aimed_at)),
                "a directed pickup shows the phone the extension it was aimed at"
            );
        }
    }

    /// **The multi-tenant gate, which is the one thing here that must not be wrong.** Another
    /// organisation's ringing call is invisible, and the pair proves it: the same claim against the
    /// organisation that owns the call succeeds.
    #[tokio::test]
    async fn one_organisations_ringing_call_cannot_be_picked_up_by_another() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        let elsewhere = tenant("elsewhere");
        let _call = ringing
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;

        assert!(
            ringing
                .claim(&elsewhere, Some(&ExtensionId::from("201")))
                .await
                .is_none(),
            "a directed pickup must not reach another organisation's call"
        );
        assert!(
            ringing.claim(&elsewhere, None).await.is_none(),
            "nor must a group pickup"
        );
        assert!(
            ringing
                .claim(&office, Some(&ExtensionId::from("201")))
                .await
                .is_some(),
            "the organisation that owns the call must be able to take it, or the two above prove nothing"
        );
    }

    /// Two phones pressing the code at once: one gets the call and the other finds nothing.
    #[tokio::test]
    async fn one_ringing_call_is_handed_to_exactly_one_pickup() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        let _call = ringing
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;
        assert!(ringing.claim(&office, None).await.is_some());
        assert!(
            ringing.claim(&office, None).await.is_none(),
            "a claimed call must not be handed out twice"
        );
    }

    /// The steady-state leak check: ring after ring, each deregistered, and the store is back to holding
    /// nothing — not an empty list per organisation.
    #[tokio::test]
    async fn the_store_drains_to_baseline_once_every_ring_is_over() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        for round in 0..16 {
            let alerting = ringing
                .ringing(&office, vec![ExtensionId::from("201")], mailbox())
                .await;
            assert_eq!(ringing.held().await, 1, "round {round}");
            alerting.stopped().await;
            assert_eq!(ringing.held().await, 0, "round {round}");
            assert_eq!(ringing.organisations().await, 0, "round {round}");
        }
        // A ring that was picked up is removed by the claim, and the call calls `stopped` anyway on its
        // way out. That second call must not panic or disturb anything.
        let alerting = ringing
            .ringing(&office, vec![ExtensionId::from("201")], mailbox())
            .await;
        assert!(ringing.claim(&office, None).await.is_some());
        alerting.stopped().await;
        alerting.stopped().await;
        assert_eq!(ringing.held().await, 0);
        assert_eq!(ringing.organisations().await, 0);
    }

    #[tokio::test]
    async fn a_call_whose_actor_has_gone_answers_that_it_is_gone() {
        let ringing = RingingCalls::new();
        let office = tenant("office");
        // A mailbox whose receiver is dropped at once: a call that ended between the claim and the ask.
        let (inputs, receiver) = mpsc::channel(4);
        drop(receiver);
        let _call = ringing
            .ringing(&office, vec![ExtensionId::from("201")], inputs)
            .await;
        let claimed = ringing.claim(&office, None).await.expect("a call");
        assert_eq!(
            claimed
                .ask_to_be_taken_over(ExtensionId::from("202"), "ch-2".to_owned())
                .await,
            Err(Gone)
        );
    }
}
