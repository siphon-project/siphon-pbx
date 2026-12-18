//! The pools' counters in memory, for the adapter's tests: the same rule the live Postgres backend applies
//! ([`siphon_pbx_flow::distribution::choose`]) over the same kind of numbers, with a log of what was asked.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use siphon_pbx_core::TenantId;
use siphon_pbx_core::bot_pools::{BotPools, Place, PoolFuture};
use siphon_pbx_flow::distribution::{Candidate, Day, Ledger, choose};
use siphon_pbx_flow::ids::VoiceBotId;
use siphon_pbx_flow::model::BotPool;

#[derive(Default)]
struct State {
    ledger: Ledger,
    next: u64,
    /// The places held now: the place's id and its bot.
    places: BTreeMap<String, String>,
    /// Places that have taken the call, so a take counts once.
    taken_places: Vec<String>,
    /// What was asked, in order: `choose:<bot>`, `none`, `take:<bot>`, `release:<bot>`.
    log: Vec<String>,
}

#[derive(Default)]
pub(crate) struct FakePools {
    state: Mutex<State>,
}

impl FakePools {
    /// A bot that already holds `count` calls, as if other calls held it.
    pub(crate) fn with_active(self, bot: &str, count: u32) -> Self {
        self.lock().ledger.set_active(bot, count);
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn log(&self) -> Vec<String> {
        self.lock().log.clone()
    }

    /// How many places are held now.
    pub(crate) fn held(&self) -> usize {
        self.lock().places.len()
    }
}

impl BotPools for FakePools {
    fn choose<'a>(
        &'a self,
        _tenant: &'a TenantId,
        pool: &'a BotPool,
        excluded: &'a [VoiceBotId],
        at: jiff::Timestamp,
    ) -> PoolFuture<'a, Option<Place>> {
        Box::pin(async move {
            let mut state = self.lock();
            let identity = pool.identity();
            let day = Day::of(at, "UTC");
            let candidates: Vec<Candidate> = pool
                .members
                .iter()
                .map(|member| {
                    let standing = state.ledger.standing(&identity, member.bot.as_str(), &day);
                    Candidate {
                        weight: member.weight,
                        taken: standing.taken,
                        active: standing.active,
                        eligible: !excluded.contains(&member.bot)
                            && member
                                .max_concurrent
                                .is_none_or(|most| standing.active < most),
                    }
                })
                .collect();
            let Some(member) =
                choose(pool.rule, &candidates).and_then(|index| pool.members.get(index))
            else {
                state.log.push("none".to_owned());
                return Ok(None);
            };
            state.next += 1;
            let id = format!("place-{}", state.next);
            state.ledger.occupy(member.bot.as_str());
            state
                .places
                .insert(id.clone(), member.bot.as_str().to_owned());
            state.log.push(format!("choose:{}", member.bot));
            Ok(Some(Place {
                id,
                pool: identity,
                bot: member.bot.clone(),
            }))
        })
    }

    fn take<'a>(
        &'a self,
        _tenant: &'a TenantId,
        place: &'a Place,
        at: jiff::Timestamp,
    ) -> PoolFuture<'a, ()> {
        Box::pin(async move {
            let mut state = self.lock();
            if state.places.contains_key(&place.id) && !state.taken_places.contains(&place.id) {
                state.taken_places.push(place.id.clone());
                let day = Day::of(at, "UTC");
                state.ledger.take(&place.pool, place.bot.as_str(), &day);
                state.log.push(format!("take:{}", place.bot));
            }
            Ok(())
        })
    }

    fn release<'a>(&'a self, _tenant: &'a TenantId, place: &'a Place) -> PoolFuture<'a, ()> {
        Box::pin(async move {
            let mut state = self.lock();
            if state.places.remove(&place.id).is_some() {
                state.ledger.vacate(place.bot.as_str());
                state.log.push(format!("release:{}", place.bot));
            }
            Ok(())
        })
    }
}
