//! A call over a limited trunk: the slot it holds, from the moment it is let through until it lets go.
//!
//! The limits and the count live in Postgres ([`siphon_pbx_core::trunk_slots`]), because several nodes share
//! a trunk; this is the call's side of them. A trait so a call's actor is tested without a database, the way
//! [`crate::translation`] is.
//!
//! **Ownership is the release.** A slot is held by a [`HeldTrunk`], which the call owns: `release` gives it
//! back awaited where the order matters, and dropping one that was not released spawns the release, so a path
//! that forgets to is still covered and a slot does not outlive the call that held it. A process that dies
//! takes its slots with it: the count keeps only slots of live processes.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::trunk_slots::{self, Direction, Hold, Owner, Reached, Slot};
use siphon_pbx_core::{Error, TenantId, TrunkId};

pub type TrunkSlotFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// The trunks' limits, as a call's actor asks them.
pub trait TrunkSlots: Send + Sync + 'static {
    /// Let the call `sip_call_id` through `trunk`'s limits, taking a slot for the process `owner` names, or say
    /// which limit refuses it. See [`trunk_slots::hold`].
    fn hold<'a>(
        &'a self,
        tenant: &'a TenantId,
        trunk: &'a TrunkId,
        direction: Direction,
        sip_call_id: &'a str,
        owner: Owner<'a>,
    ) -> TrunkSlotFuture<'a, Hold>;

    /// Let go of `slot`. One already let go of is left alone.
    fn release<'a>(&'a self, slot: &'a Slot) -> TrunkSlotFuture<'a, ()>;
}

/// The trunks' limits in the database.
pub struct DatabaseTrunkSlots {
    database: Database,
}

impl DatabaseTrunkSlots {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl TrunkSlots for DatabaseTrunkSlots {
    fn hold<'a>(
        &'a self,
        tenant: &'a TenantId,
        trunk: &'a TrunkId,
        direction: Direction,
        sip_call_id: &'a str,
        owner: Owner<'a>,
    ) -> TrunkSlotFuture<'a, Hold> {
        Box::pin(async move {
            trunk_slots::hold(
                &self.database,
                tenant,
                trunk,
                direction,
                sip_call_id,
                owner,
                jiff::Timestamp::now(),
            )
            .await
        })
    }

    fn release<'a>(&'a self, slot: &'a Slot) -> TrunkSlotFuture<'a, ()> {
        Box::pin(async move {
            trunk_slots::release(&self.database, slot, jiff::Timestamp::now()).await?;
            Ok(())
        })
    }
}

/// What a call asking to go through a trunk was answered.
pub enum Admission {
    /// It goes through. `Some` holds the trunk's slot until the call lets go of it; `None` is a trunk with no
    /// limit, which holds nothing.
    Through(Option<HeldTrunk>),
    /// One of the trunk's limits refuses it now.
    Refused(Reached),
}

/// Ask `trunk`'s limits to let the call `sip_call_id` through, holding the slot for it in a [`HeldTrunk`].
pub async fn admit(
    slots: &Arc<dyn TrunkSlots>,
    owner: Owner<'_>,
    tenant: &TenantId,
    trunk: &TrunkId,
    direction: Direction,
    sip_call_id: &str,
) -> Result<Admission, Error> {
    Ok(
        match slots
            .hold(tenant, trunk, direction, sip_call_id, owner)
            .await?
        {
            Hold::Unlimited => Admission::Through(None),
            Hold::Held(slot) => Admission::Through(Some(HeldTrunk {
                slot,
                slots: Arc::clone(slots),
                sip_call_id: sip_call_id.to_owned(),
                released: false,
            })),
            Hold::Refused(reached) => Admission::Refused(reached),
        },
    )
}

/// The slot a call holds on one limited trunk, until it lets go. See the module documentation.
pub struct HeldTrunk {
    slot: Slot,
    slots: Arc<dyn TrunkSlots>,
    sip_call_id: String,
    released: bool,
}

impl std::fmt::Debug for HeldTrunk {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HeldTrunk")
            .field("trunk", &self.slot.trunk)
            .field("sip_call_id", &self.sip_call_id)
            .finish_non_exhaustive()
    }
}

impl HeldTrunk {
    /// The trunk the slot is held on.
    pub fn trunk(&self) -> &TrunkId {
        &self.slot.trunk
    }

    /// Give the slot back now.
    pub async fn release(mut self) {
        self.released = true;
        if let Err(error) = self.slots.release(&self.slot).await {
            tracing::error!(
                sip_call_id = self.sip_call_id,
                trunk = self.slot.trunk.as_str(),
                %error,
                "a trunk's call slot could not be given back; it stops counting when this process stops being a member"
            );
        }
    }
}

impl Drop for HeldTrunk {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let slots = Arc::clone(&self.slots);
        let slot = self.slot.clone();
        let sip_call_id = std::mem::take(&mut self.sip_call_id);
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                handle.spawn(async move {
                    if let Err(error) = slots.release(&slot).await {
                        tracing::error!(
                            sip_call_id,
                            trunk = slot.trunk.as_str(),
                            %error,
                            "a trunk's call slot could not be given back; it stops counting when this process stops being a member"
                        );
                    }
                });
            }
            Err(_) => tracing::error!(
                sip_call_id,
                trunk = slot.trunk.as_str(),
                "a trunk's call slot was dropped outside a runtime and could not be given back"
            ),
        }
    }
}

/// The trunks' limits in memory, for a call's actor under test: a limit per trunk, and the slots held now.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::Mutex;

    use super::*;
    use siphon_pbx_core::trunk_slots::Limit;

    #[derive(Default)]
    pub(crate) struct FakeTrunkSlots {
        state: Mutex<State>,
    }

    #[derive(Default)]
    struct State {
        /// Each limited trunk's most calls at once. A trunk not here is unlimited.
        limits: BTreeMap<String, u32>,
        /// The slots held now, by id, with their trunk.
        held: BTreeMap<String, String>,
        /// Every slot ever taken, by trunk and direction, for a test to read.
        taken: Vec<(String, Direction)>,
        released: BTreeSet<String>,
        /// The trunk of every slot given back, in the order they were.
        released_in_order: Vec<String>,
        next: u64,
        /// The next hold fails, as a database that cannot be reached does.
        fail_next: bool,
    }

    impl FakeTrunkSlots {
        pub(crate) fn limited(self, trunk: &str, most: u32) -> Self {
            self.lock().limits.insert(trunk.to_owned(), most);
            self
        }

        pub(crate) fn failing(self) -> Self {
            self.lock().fail_next = true;
            self
        }

        /// How many slots are held on `trunk` now.
        pub(crate) fn held_on(&self, trunk: &str) -> usize {
            self.lock()
                .held
                .values()
                .filter(|held| held.as_str() == trunk)
                .count()
        }

        /// How many slots are held now, on any trunk.
        pub(crate) fn held_total(&self) -> usize {
            self.lock().held.len()
        }

        /// Every slot ever taken, in order, by trunk and direction.
        pub(crate) fn taken(&self) -> Vec<(String, Direction)> {
            self.lock().taken.clone()
        }

        /// The trunk of every slot given back, in the order it was.
        pub(crate) fn released_in_order(&self) -> Vec<String> {
            self.lock().released_in_order.clone()
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, State> {
            self.state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
    }

    impl TrunkSlots for FakeTrunkSlots {
        fn hold<'a>(
            &'a self,
            _tenant: &'a TenantId,
            trunk: &'a TrunkId,
            direction: Direction,
            _sip_call_id: &'a str,
            _owner: Owner<'a>,
        ) -> TrunkSlotFuture<'a, Hold> {
            Box::pin(async move {
                let mut state = self.lock();
                if std::mem::take(&mut state.fail_next) {
                    return Err(Error::Invalid("the database cannot be reached".to_owned()));
                }
                let Some(&most) = state.limits.get(trunk.as_str()) else {
                    return Ok(Hold::Unlimited);
                };
                let up = state
                    .held
                    .values()
                    .filter(|held| held.as_str() == trunk.as_str())
                    .count();
                if up >= usize::try_from(most).unwrap_or(usize::MAX) {
                    return Ok(Hold::Refused(Reached {
                        limit: Limit::Concurrent,
                        most,
                    }));
                }
                state.next += 1;
                let id = format!("slot-{}", state.next);
                state.held.insert(id.clone(), trunk.as_str().to_owned());
                state.taken.push((trunk.as_str().to_owned(), direction));
                Ok(Hold::Held(Slot {
                    id,
                    trunk: trunk.clone(),
                }))
            })
        }

        fn release<'a>(&'a self, slot: &'a Slot) -> TrunkSlotFuture<'a, ()> {
            Box::pin(async move {
                let mut state = self.lock();
                if state.held.remove(&slot.id).is_some() {
                    state.released_in_order.push(slot.trunk.as_str().to_owned());
                }
                state.released.insert(slot.id.clone());
                Ok(())
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeTrunkSlots;
    use super::*;
    use siphon_pbx_core::instances::NodeId;

    fn owner(node: &NodeId) -> Owner<'_> {
        Owner {
            node,
            instance: None,
        }
    }

    #[tokio::test]
    async fn a_held_trunk_gives_its_slot_back_when_released_and_when_dropped() {
        let fake = Arc::new(FakeTrunkSlots::default().limited("carrier", 2));
        let slots: Arc<dyn TrunkSlots> = Arc::clone(&fake) as Arc<dyn TrunkSlots>;
        let node = NodeId::parse("pbx-node-a").expect("node");
        let tenant = TenantId::new("00000000-0000-0000-0000-000000000001".to_owned());
        let trunk = TrunkId::new("carrier".to_owned());

        let Admission::Through(Some(first)) = admit(
            &slots,
            owner(&node),
            &tenant,
            &trunk,
            Direction::In,
            "one@example.invalid",
        )
        .await
        .expect("admit") else {
            panic!("the first call holds a slot");
        };
        let Admission::Through(Some(second)) = admit(
            &slots,
            owner(&node),
            &tenant,
            &trunk,
            Direction::Out,
            "two@example.invalid",
        )
        .await
        .expect("admit") else {
            panic!("the second call holds a slot");
        };
        assert!(matches!(
            admit(
                &slots,
                owner(&node),
                &tenant,
                &trunk,
                Direction::In,
                "three@example.invalid"
            )
            .await
            .expect("admit"),
            Admission::Refused(_)
        ));
        assert_eq!(fake.held_on("carrier"), 2);

        first.release().await;
        assert_eq!(fake.held_on("carrier"), 1, "released, awaited");
        drop(second);
        // The drop spawns its release; let it run.
        tokio::task::yield_now().await;
        assert_eq!(fake.held_on("carrier"), 0, "released by the drop");
    }

    #[tokio::test]
    async fn a_trunk_with_no_limit_lets_the_call_through_holding_nothing() {
        let fake = Arc::new(FakeTrunkSlots::default());
        let slots: Arc<dyn TrunkSlots> = Arc::clone(&fake) as Arc<dyn TrunkSlots>;
        let node = NodeId::parse("pbx-node-a").expect("node");
        let tenant = TenantId::new("00000000-0000-0000-0000-000000000001".to_owned());
        let trunk = TrunkId::new("carrier".to_owned());
        assert!(matches!(
            admit(
                &slots,
                owner(&node),
                &tenant,
                &trunk,
                Direction::In,
                "one@example.invalid"
            )
            .await
            .expect("admit"),
            Admission::Through(None)
        ));
        assert!(fake.taken().is_empty());
    }
}
