//! A trunk's call limits, and the slot a call over a limited trunk holds so that they hold across nodes.
//!
//! **Two optional limits per trunk, counting calls in and calls out together**, because a carrier sells one pool
//! of channels whichever side places the call: how many calls may be up over the trunk at once
//! (`max_concurrent_calls`) and how many may start over it in one second (`max_calls_per_second`). None means
//! unlimited, and a trunk with neither holds nothing, so a deployment that limits no trunk never writes here.
//!
//! **What is counted is a held slot**, a row written by the node carrying the call, from the moment the call is
//! let through until it ends ([`release`]). The count is made from the database and never from a process,
//! because several nodes share one database and a limit each node kept for itself would be the limit times the
//! number of nodes. This is the way [`crate::translation_limits`] counts translated calls.
//!
//! **Why the check and the hold cannot race past a limit.** [`hold`] counts and inserts in one transaction that
//! first takes an advisory lock keyed by the trunk. Two nodes letting a call through the same trunk at the same
//! moment queue on that lock: the second counts only after the first has committed its slot, so it sees it. A
//! lock per trunk, not per organisation or deployment, because a limit is a trunk's own and a call that holds
//! several trunks (a dial out that may fail over) holds them one transaction at a time, so no two locks are ever
//! held together and no order between them can deadlock.
//!
//! **A node that dies cannot leave its calls counted for ever.** A slot names the process that holds it, and the
//! count keeps only slots whose process is a live member of the cluster
//! ([`crate::instances`], the rule every per-call slot is counted by). A process that stops beating stops
//! counting the moment it stops being listed, with nothing having to release what it held.
//!
//! **A released slot is kept for one second**, because the rate counts the calls that *started* in the last
//! second, ended or not. After that it counts towards nothing and is deleted: by the next [`hold`] on its
//! trunk, or by [`prune`] for a trunk no call is taking.

use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::{Error, Result};
use crate::instances;
use crate::{TenantId, TrunkId};

/// The process that holds a slot: the same owner a translated call's slot names.
pub use crate::translation_limits::Owner;

/// The highest limit that can be set on a trunk, of either kind; what the database refuses above too.
pub const MAX_LIMIT: u32 = 100_000;

/// How far back the rate looks: a call that started longer ago than this no longer counts towards it.
const RATE_WINDOW: &str = "interval '1 second'";

/// Which side placed a call over the trunk. Both count towards the same limits; the side is kept for whoever
/// reads which calls a trunk is carrying.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The carrier sent the call to us.
    In,
    /// We sent the call to the carrier.
    Out,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Self::In => "in",
            Self::Out => "out",
        }
    }
}

/// Which of a trunk's limits refused a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    /// `max_concurrent_calls`: as many calls as it allows are up already.
    Concurrent,
    /// `max_calls_per_second`: as many calls as it allows started in the last second.
    Rate,
}

/// A limit that was reached: which, and the number it allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reached {
    pub limit: Limit,
    pub most: u32,
}

impl std::fmt::Display for Reached {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let calls = if self.most == 1 { "call" } else { "calls" };
        match self.limit {
            Limit::Concurrent => write!(
                formatter,
                "the trunk's limit of {} {calls} at once is reached",
                self.most
            ),
            Limit::Rate => write!(
                formatter,
                "the trunk's limit of {} new {calls} a second is reached",
                self.most
            ),
        }
    }
}

/// A slot a call holds on one trunk, until [`release`]d.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// What names the slot to [`release`].
    pub id: String,
    /// The trunk it is held on.
    pub trunk: TrunkId,
}

/// What [`hold`] answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hold {
    /// The trunk has no limit: the call goes through and holds nothing.
    Unlimited,
    /// The call goes through, holding this slot until it is released.
    Held(Slot),
    /// The call may not go through this trunk now.
    Refused(Reached),
}

fn corrupt() -> Error {
    Error::Corrupt {
        what: "trunk call limit",
        reason: "a stored number is out of range".to_owned(),
    }
}

fn read(value: Option<i32>) -> Result<Option<u32>> {
    value
        .map(|value| u32::try_from(value).map_err(|_| corrupt()))
        .transpose()
}

/// Let a call over `trunk` through its limits and take a slot for it, or say which limit refuses it.
///
/// `call_id` is the call's SIP Call-ID, kept beside the slot for whoever reads what a trunk is carrying. The
/// concurrent limit is judged before the rate, as the one a carrier is most likely to have sold. A trunk that
/// is not the organisation's is [`Error::NotFound`].
///
/// The lock is what makes the count and the insert one step: see the module documentation.
pub async fn hold(
    database: &Database,
    tenant: &TenantId,
    trunk: &TrunkId,
    direction: Direction,
    call_id: &str,
    owner: Owner<'_>,
    now: jiff::Timestamp,
) -> Result<Hold> {
    let now = now.to_string();
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // One call at a time per trunk, across every node, until this transaction ends.
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext('trunk_call_slots'), hashtext($1))",
            &[&trunk.as_str()],
        )
        .await?;
    let limits = transaction
        .query_opt(
            "SELECT max_concurrent_calls, max_calls_per_second FROM trunks
             WHERE id = $1::text::uuid AND tenant_id = $2::text::uuid",
            &[&trunk.as_str(), &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("trunk"))?;
    let concurrent = read(limits.get(0))?;
    let rate = read(limits.get(1))?;
    if concurrent.is_none() && rate.is_none() {
        transaction.commit().await?;
        return Ok(Hold::Unlimited);
    }
    // What holds nothing and counts towards nothing any more goes first, so a busy trunk's rows stay a
    // second's worth of calls plus the ones that are up.
    transaction
        .execute(
            &format!(
                "DELETE FROM trunk_call_slots
                 WHERE trunk_id = $1::text::uuid AND {}",
                spent("$2")
            ),
            &[&trunk.as_str(), &now],
        )
        .await?;
    let counted = transaction
        .query_one(
            &format!(
                "SELECT count(*) FILTER (WHERE {}),
                        count(*) FILTER (WHERE held_at > $2::text::timestamptz - {RATE_WINDOW})
                 FROM trunk_call_slots WHERE trunk_id = $1::text::uuid",
                held_now()
            ),
            &[&trunk.as_str(), &now],
        )
        .await?;
    let (up, started): (i64, i64) = (counted.get(0), counted.get(1));
    if let Some(most) = concurrent
        && up >= i64::from(most)
    {
        transaction.commit().await?;
        return Ok(Hold::Refused(Reached {
            limit: Limit::Concurrent,
            most,
        }));
    }
    if let Some(most) = rate
        && started >= i64::from(most)
    {
        transaction.commit().await?;
        return Ok(Hold::Refused(Reached {
            limit: Limit::Rate,
            most,
        }));
    }
    let id: String = transaction
        .query_one(
            "INSERT INTO trunk_call_slots
                 (tenant_id, trunk_id, direction, call_id, node_id, instance_id, held_at)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6::text::uuid, $7::text::timestamptz)
             RETURNING id::text",
            &[
                &tenant.as_str(),
                &trunk.as_str(),
                &direction.as_str(),
                &call_id,
                &owner.node.as_str(),
                &owner.instance,
                &now,
            ],
        )
        .await?
        .get(0);
    transaction.commit().await?;
    Ok(Hold::Held(Slot {
        id,
        trunk: trunk.clone(),
    }))
}

/// The SQL condition that a slot counts towards its trunk's calls at once now: not released, and held by a live
/// process. The one rule [`hold`] counts by and a trunk's read shows.
fn held_now() -> String {
    format!(
        "released_at IS NULL AND {}",
        instances::held_by_a_live_process()
    )
}

/// A scalar subquery for the calls up on the trunk whose row is `trunks` in the outer query, as [`hold`]
/// counts them, or NULL for a trunk with no limit, which holds no slots and so counts nothing.
pub(crate) fn calls_up(trunks: &str) -> String {
    format!(
        "CASE WHEN {trunks}.max_concurrent_calls IS NULL AND {trunks}.max_calls_per_second IS NULL THEN NULL
         ELSE (SELECT count(*) FROM trunk_call_slots
               WHERE trunk_call_slots.trunk_id = {trunks}.id AND {}) END",
        held_now()
    )
}

/// Let go of `slot`, because its call ended or did not go out over its trunk after all. `true` when it was
/// held (the second of two releases finds it released and says `false`).
pub async fn release(database: &Database, slot: &Slot, now: jiff::Timestamp) -> Result<bool> {
    let connection = database.get().await?;
    Ok(connection
        .execute(
            "UPDATE trunk_call_slots SET released_at = $3::text::timestamptz
             WHERE id = $1::text::uuid AND trunk_id = $2::text::uuid AND released_at IS NULL",
            &[&slot.id, &slot.trunk.as_str(), &now.to_string()],
        )
        .await?
        > 0)
}

/// Delete every slot, on any trunk, that holds nothing and counts towards nothing any more: released, or held
/// by a process that is gone, and started before the rate's window. [`hold`] does this for its own trunk; this
/// is for the trunks no call is taking. Returns how many went.
pub async fn prune(database: &Database, now: jiff::Timestamp) -> Result<u64> {
    let connection = database.get().await?;
    Ok(connection
        .execute(
            &format!("DELETE FROM trunk_call_slots WHERE {}", spent("$1")),
            &[&now.to_string()],
        )
        .await?)
}

/// The SQL condition that a slot is spent, for a query with the time as the parameter `now` names (`"$2"`):
/// its call ended or its process is gone, and it started before the rate's window.
fn spent(now: &str) -> String {
    format!(
        "held_at <= {now}::text::timestamptz - {RATE_WINDOW}
         AND (released_at IS NOT NULL OR NOT {})",
        instances::held_by_a_live_process()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reached_limit_says_which_one_and_how_many_calls_it_allows() {
        let concurrent = Reached {
            limit: Limit::Concurrent,
            most: 1,
        };
        assert_eq!(
            concurrent.to_string(),
            "the trunk's limit of 1 call at once is reached"
        );
        let rate = Reached {
            limit: Limit::Rate,
            most: 30,
        };
        assert_eq!(
            rate.to_string(),
            "the trunk's limit of 30 new calls a second is reached"
        );
    }

    #[test]
    fn a_direction_is_stored_as_the_word_the_database_checks_for() {
        assert_eq!(Direction::In.as_str(), "in");
        assert_eq!(Direction::Out.as_str(), "out");
        assert_eq!(
            serde_json::to_value(Limit::Concurrent).expect("json"),
            serde_json::json!("concurrent")
        );
    }

    #[test]
    fn a_spent_slot_is_judged_by_the_parameter_it_is_given_the_time_in() {
        let condition = spent("$2");
        assert!(condition.contains("$2::text::timestamptz"), "{condition}");
        assert!(!condition.contains("$1"), "{condition}");
    }
}
