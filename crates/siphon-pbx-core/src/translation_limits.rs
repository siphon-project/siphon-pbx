//! How many calls may be translated at once: the operator's caps, and the check a call's session is opened under.
//!
//! **Two optional caps.** One per organisation and one for the whole deployment, set by the operator. None
//! means unlimited; clearing a cap deletes its row. Zero is a cap: no call of that organisation may be
//! translated.
//!
//! **What is counted is a held slot.** A translated call holds one from the moment its session is opened (the
//! Translate step, or a switch-on mid-call) until it is released (the call ends, or its translation is switched
//! off). The count is made from the database and never from a process, because several nodes share one
//! database and a cap that each node enforced for itself would be a cap times the number of nodes.
//!
//! **Why the check and the start cannot race past a cap.** `check_and_hold` runs in the transaction that
//! inserts the session, and takes a transaction-scoped advisory lock first. Two nodes opening a session at the
//! same moment queue on that lock: the second one counts only after the first has committed its row, so it sees
//! the slot the first took. One lock for the whole deployment rather than one per organisation, because the
//! deployment cap spans organisations and two locks could be taken in opposite orders; opening a translation
//! session is a few times a minute, and the lock is held for two small statements.
//!
//! **A node that dies cannot leave its calls counted for ever.** A slot names the process that holds it
//! (`instance_id`, and `node_id` for a row from a release that recorded no instance), and the count keeps only
//! slots whose process is a live member of the cluster ([`crate::instances`]). A process that stops beating
//! stops counting the moment it stops being listed, with nothing having to release what it held. A session is
//! also bounded by its own expiry, so a slot cannot outlive [`crate::translation_sessions::SESSION_LIFETIME`].

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::instances::{self, NodeId};
use crate::operators::SessionOperator;

/// The highest cap that can be set. A cap above it is no cap, which is what clearing one is for.
pub const MAX_LIMIT: u32 = 100_000;

/// Held by every transaction that checks the caps and takes a slot, so those two steps are one step.
const SLOT_LOCK: i64 = 0x5452_4c4d;

/// Whose cap was reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    /// The organisation's own cap.
    Organisation,
    /// The deployment's cap, across every organisation.
    Deployment,
}

impl Scope {
    /// How the cap is named in a sentence for the person who hit it.
    pub fn noun(self) -> &'static str {
        match self {
            Self::Organisation => "the organisation's limit",
            Self::Deployment => "the deployment's limit",
        }
    }
}

/// A cap that was reached: whose, and how many calls it allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reached {
    pub scope: Scope,
    pub limit: u32,
}

impl std::fmt::Display for Reached {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "{} of {} translated {} at once is reached",
            self.scope.noun(),
            self.limit,
            if self.limit == 1 { "call" } else { "calls" }
        )
    }
}

/// The process that holds a slot: what the count asks the cluster whether it is still running.
#[derive(Debug, Clone, Copy)]
pub struct Owner<'a> {
    pub node: &'a NodeId,
    /// This process's row in `instances`, when it has one.
    pub instance: Option<&'a str>,
}

/// The SQL condition that a session row holds a slot a running process stands behind, for a query over
/// `translation_sessions` with the time as `$1` (text, cast to timestamptz).
///
/// A row naming its process is alive while that process is a live member. A row naming only a node is judged by
/// the node. **Never by the node of a row that names its process**: the old and the new release of an upgrade in
/// place share a node id, and the old one's calls are live.
fn holding() -> String {
    format!(
        "(node_id IS NOT NULL AND released_at IS NULL AND expires_at > $1::text::timestamptz
          AND ((instance_id IS NOT NULL AND instance_id IN ({}))
               OR (instance_id IS NULL AND node_id IN ({}))))",
        instances::live_instances(),
        instances::live_nodes()
    )
}

fn corrupt() -> Error {
    Error::Corrupt {
        what: "translation limit",
        reason: "a stored number is out of range".to_owned(),
    }
}

fn checked(limit: Option<u32>) -> Result<Option<i32>> {
    limit
        .map(|limit| {
            if limit > MAX_LIMIT {
                return Err(Error::Invalid(format!(
                    "the limit is 0 to {MAX_LIMIT} translated calls at once, or none to leave it unlimited"
                )));
            }
            i32::try_from(limit).map_err(|_| corrupt())
        })
        .transpose()
}

fn read(value: Option<i32>) -> Result<Option<u32>> {
    value
        .map(|value| u32::try_from(value).map_err(|_| corrupt()))
        .transpose()
}

/// The deployment's cap, or `None` where there is none.
pub async fn deployment(client: &impl GenericClient) -> Result<Option<u32>> {
    read(
        client
            .query_opt("SELECT concurrent FROM deployment_translation_limit", &[])
            .await?
            .map(|row| row.get(0)),
    )
}

/// The organisation's cap, or `None` where it has none.
pub async fn organisation(client: &impl GenericClient, tenant: &TenantId) -> Result<Option<u32>> {
    read(
        client
            .query_opt(
                "SELECT concurrent FROM tenant_translation_limits WHERE tenant_id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await?
            .map(|row| row.get(0)),
    )
}

/// Set the deployment's cap, or clear it with `None`. Recorded in the machine's own audit log against the
/// operator, in the transaction that changes it.
pub async fn set_deployment(
    database: &Database,
    by: &SessionOperator,
    limit: Option<u32>,
) -> Result<Option<u32>> {
    let value = checked(limit)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    match value {
        Some(value) => {
            transaction
                .execute(
                    "INSERT INTO deployment_translation_limit (concurrent) VALUES ($1)
                     ON CONFLICT (singleton) DO UPDATE SET concurrent = excluded.concurrent",
                    &[&value],
                )
                .await?;
        }
        None => {
            transaction
                .execute("DELETE FROM deployment_translation_limit", &[])
                .await?;
        }
    }
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_translation_limit.set",
        &subject(limit),
    )
    .await?;
    transaction.commit().await?;
    Ok(limit)
}

/// Set an organisation's cap, or clear it with `None`. Recorded against the organisation.
pub async fn set_organisation(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    limit: Option<u32>,
) -> Result<Option<u32>> {
    let value = checked(limit)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    match value {
        Some(value) => {
            let written = transaction
                .execute(
                    "INSERT INTO tenant_translation_limits (tenant_id, concurrent)
                     SELECT id, $2 FROM tenants WHERE id = $1::text::uuid
                     ON CONFLICT (tenant_id) DO UPDATE SET concurrent = excluded.concurrent",
                    &[&tenant.as_str(), &value],
                )
                .await?;
            if written == 0 {
                return Err(Error::NotFound("organisation"));
            }
        }
        None => {
            let known = transaction
                .query_opt(
                    "SELECT 1 FROM tenants WHERE id = $1::text::uuid",
                    &[&tenant.as_str()],
                )
                .await?;
            if known.is_none() {
                return Err(Error::NotFound("organisation"));
            }
            transaction
                .execute(
                    "DELETE FROM tenant_translation_limits WHERE tenant_id = $1::text::uuid",
                    &[&tenant.as_str()],
                )
                .await?;
        }
    }
    audit::record(
        &transaction,
        Some(tenant),
        Actor::Operator(by),
        "translation_limit.set",
        &subject(limit),
    )
    .await?;
    transaction.commit().await?;
    Ok(limit)
}

fn subject(limit: Option<u32>) -> String {
    match limit {
        Some(limit) => format!("{limit} at once"),
        None => "unlimited".to_owned(),
    }
}

/// Check the caps and take a slot for a session being opened, in `transaction`, which goes on to insert the
/// session. `None` when the caps allow it (the organisation's first, as the more specific, then the
/// deployment's), or the cap that is reached.
///
/// The lock is what makes the count and the insert one step: see the module documentation.
pub(crate) async fn check_and_hold(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    now: jiff::Timestamp,
) -> Result<Option<Reached>> {
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&SLOT_LOCK])
        .await?;
    let organisation_cap = organisation(transaction, tenant).await?;
    let deployment_cap = deployment(transaction).await?;
    if organisation_cap.is_none() && deployment_cap.is_none() {
        return Ok(None);
    }
    let held = transaction
        .query_one(
            &format!(
                "SELECT count(*) FILTER (WHERE tenant_id = $2::text::uuid), count(*)
                 FROM translation_sessions WHERE {}",
                holding()
            ),
            &[&now.to_string(), &tenant.as_str()],
        )
        .await?;
    let (in_organisation, in_deployment): (i64, i64) = (held.get(0), held.get(1));
    if let Some(limit) = organisation_cap
        && in_organisation >= i64::from(limit)
    {
        return Ok(Some(Reached {
            scope: Scope::Organisation,
            limit,
        }));
    }
    if let Some(limit) = deployment_cap
        && in_deployment >= i64::from(limit)
    {
        return Ok(Some(Reached {
            scope: Scope::Deployment,
            limit,
        }));
    }
    Ok(None)
}

/// Let go of the slot a session holds, because its call ended or its translation was switched off. `true` when
/// it held one (the second of two releases finds none and says `false`).
pub async fn release(database: &Database, token: &str, now: jiff::Timestamp) -> Result<bool> {
    let connection = database.get().await?;
    Ok(connection
        .execute(
            "UPDATE translation_sessions SET released_at = $2::text::timestamptz
             WHERE token = $1 AND node_id IS NOT NULL AND released_at IS NULL",
            &[&token, &now.to_string()],
        )
        .await?
        > 0)
}

/// One organisation as the operator's limits page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationLimit {
    pub id: String,
    pub name: String,
    /// `None` where it has no cap of its own.
    pub limit: Option<u32>,
    /// Calls of the organisation translated now.
    pub in_use: u64,
}

/// The deployment's cap and how much of it is in use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentLimit {
    pub limit: Option<u32>,
    /// Calls translated now, across every organisation.
    pub in_use: u64,
}

/// What the operator reads: the deployment's cap, and each organisation's beside what it is using.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub deployment: DeploymentLimit,
    pub organisations: Vec<OrganisationLimit>,
}

/// Every cap and the slots held against it at `now`.
pub async fn overview(database: &Database, now: jiff::Timestamp) -> Result<Overview> {
    let connection = database.get().await?;
    let held = connection
        .query(
            &format!(
                "SELECT tenant_id::text, count(*) FROM translation_sessions WHERE {} GROUP BY tenant_id",
                holding()
            ),
            &[&now.to_string()],
        )
        .await?;
    let in_use = |id: &str| -> u64 {
        held.iter()
            .find(|row| row.get::<_, String>(0) == id)
            .map_or(0, |row| u64::try_from(row.get::<_, i64>(1)).unwrap_or(0))
    };
    let mut organisations = Vec::new();
    for row in connection
        .query(
            "SELECT tenants.id::text, tenants.name, limits.concurrent
             FROM tenants LEFT JOIN tenant_translation_limits AS limits ON limits.tenant_id = tenants.id
             ORDER BY tenants.name, tenants.id",
            &[],
        )
        .await?
    {
        let id: String = row.get(0);
        organisations.push(OrganisationLimit {
            in_use: in_use(&id),
            name: row.get(1),
            limit: read(row.get(2))?,
            id,
        });
    }
    Ok(Overview {
        deployment: DeploymentLimit {
            limit: deployment(&*connection).await?,
            in_use: organisations.iter().map(|entry| entry.in_use).sum(),
        },
        organisations,
    })
}

/// The seconds an organisation had translated in a period, from the calls that ended in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub translated_secs: u64,
    pub translated_calls: u64,
}

/// Translated seconds and calls per organisation for calls that ended in `[from, until)`.
///
/// **Counted when the call ends**, as the call's record is written then; a call still up is not in it. What it
/// can say reaches back as far as the call history is kept.
pub async fn usage(
    client: &impl GenericClient,
    from: jiff::Timestamp,
    until: jiff::Timestamp,
) -> Result<std::collections::BTreeMap<String, Usage>> {
    let mut totals = std::collections::BTreeMap::new();
    for row in client
        .query(
            "SELECT tenant_id::text, coalesce(sum(translated_secs), 0)::bigint, count(*)
             FROM calls
             WHERE translated_secs > 0
               AND ended_at >= $1::text::timestamptz AND ended_at < $2::text::timestamptz
             GROUP BY tenant_id",
            &[&from.to_string(), &until.to_string()],
        )
        .await?
    {
        totals.insert(
            row.get::<_, String>(0),
            Usage {
                translated_secs: u64::try_from(row.get::<_, i64>(1)).map_err(|_| corrupt())?,
                translated_calls: u64::try_from(row.get::<_, i64>(2)).map_err(|_| corrupt())?,
            },
        );
    }
    Ok(totals)
}

/// One organisation's translated time in a period, as the operator's Storage page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationUsage {
    pub id: String,
    pub name: String,
    pub translated_secs: u64,
    pub translated_calls: u64,
}

/// Translated seconds per organisation over one calendar month (UTC), for the reseller to bill by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UsageReport {
    /// The month as `YYYY-MM`.
    pub month: String,
    pub from: jiff::Timestamp,
    pub until: jiff::Timestamp,
    /// Every organisation's, summed.
    pub translated_secs: u64,
    pub translated_calls: u64,
    /// Every organisation, those with nothing included, by name.
    pub organisations: Vec<OrganisationUsage>,
}

/// The report for `month` (`YYYY-MM`), or for the month `now` is in when none is named.
pub async fn report(
    client: &impl GenericClient,
    month: Option<&str>,
    now: jiff::Timestamp,
) -> Result<UsageReport> {
    let month = month.map_or_else(|| month_of(now), str::to_owned);
    let (from, until) = parse_month(&month)?;
    let totals = usage(client, from, until).await?;
    let mut organisations = Vec::new();
    for row in client
        .query("SELECT id::text, name FROM tenants ORDER BY name, id", &[])
        .await?
    {
        let id: String = row.get(0);
        let used = totals.get(&id).copied().unwrap_or(Usage {
            translated_secs: 0,
            translated_calls: 0,
        });
        organisations.push(OrganisationUsage {
            id,
            name: row.get(1),
            translated_secs: used.translated_secs,
            translated_calls: used.translated_calls,
        });
    }
    Ok(UsageReport {
        month,
        from,
        until,
        translated_secs: organisations
            .iter()
            .map(|entry| entry.translated_secs)
            .sum(),
        translated_calls: organisations
            .iter()
            .map(|entry| entry.translated_calls)
            .sum(),
        organisations,
    })
}

/// The first instant of the calendar month `year`-`month` (UTC), and of the next one.
pub fn month_bounds(year: i16, month: i8) -> Result<(jiff::Timestamp, jiff::Timestamp)> {
    let invalid = || Error::Invalid("month is a year and a month such as 2026-11".to_owned());
    // `Date::new`, not `civil::date`, which panics on a month that is not one: this is read from a query string.
    let start = jiff::civil::Date::new(year, month, 1).map_err(|_| invalid())?;
    let first = start
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .map_err(|_| invalid())?;
    let next = first
        .checked_add(jiff::Span::new().months(1))
        .map_err(|_| invalid())?;
    Ok((first.timestamp(), next.timestamp()))
}

/// Parse `YYYY-MM`.
pub fn parse_month(text: &str) -> Result<(jiff::Timestamp, jiff::Timestamp)> {
    let invalid = || Error::Invalid("month is a year and a month such as 2026-11".to_owned());
    let (year, month) = text.split_once('-').ok_or_else(invalid)?;
    if year.len() != 4 || month.len() != 2 {
        return Err(invalid());
    }
    month_bounds(
        year.parse().map_err(|_| invalid())?,
        month.parse().map_err(|_| invalid())?,
    )
}

/// The month `now` is in, as `YYYY-MM`.
pub fn month_of(now: jiff::Timestamp) -> String {
    let zoned = now.to_zoned(jiff::tz::TimeZone::UTC);
    format!("{:04}-{:02}", zoned.year(), zoned.month())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_month_runs_from_its_first_instant_to_the_next_months() {
        let (from, until) = parse_month("2026-11").expect("a month");
        assert_eq!(from.to_string(), "2026-11-01T00:00:00Z");
        assert_eq!(until.to_string(), "2026-12-01T00:00:00Z");
        let (from, until) = parse_month("2026-12").expect("a month");
        assert_eq!(from.to_string(), "2026-12-01T00:00:00Z");
        assert_eq!(until.to_string(), "2027-01-01T00:00:00Z");
    }

    #[test]
    fn something_that_is_not_a_month_is_refused() {
        for text in [
            "",
            "2026",
            "2026-13",
            "2026-00",
            "26-11",
            "2026-1",
            "2026-11-01",
            "abcd-ef",
        ] {
            assert!(parse_month(text).is_err(), "{text:?} is not a month");
        }
    }

    #[test]
    fn the_month_of_a_moment_is_named_as_it_is_asked_for() {
        let now: jiff::Timestamp = "2026-11-30T23:59:59Z".parse().expect("time");
        assert_eq!(month_of(now), "2026-11");
        assert!(parse_month(&month_of(now)).expect("a month").0 <= now);
    }

    #[test]
    fn a_reached_limit_names_whose_it_is_and_how_many_it_allows() {
        let one = Reached {
            scope: Scope::Organisation,
            limit: 1,
        };
        assert_eq!(
            one.to_string(),
            "the organisation's limit of 1 translated call at once is reached"
        );
        let many = Reached {
            scope: Scope::Deployment,
            limit: 20,
        };
        assert_eq!(
            many.to_string(),
            "the deployment's limit of 20 translated calls at once is reached"
        );
    }

    #[test]
    fn a_limit_past_the_bound_is_refused_and_zero_is_a_limit() {
        assert!(checked(Some(MAX_LIMIT + 1)).is_err());
        assert_eq!(checked(Some(0)).expect("zero"), Some(0));
        assert_eq!(checked(None).expect("none"), None);
    }
}
