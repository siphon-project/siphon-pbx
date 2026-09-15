//! Time schedules: opening hours and holidays in a time zone, with an optional manual override.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ScheduleId;
use siphon_pbx_flow::model::Reference;
use siphon_pbx_flow::schedule::{
    Matched, OverrideReset, Schedule, ScheduleOutcome, ScheduleOverride,
};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, parse_stored, to_stored};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name, is_uuid, time};

/// At most this many weekly rules per schedule.
pub const MAX_WEEKLY_RULES: usize = 50;
/// At most this many holidays per schedule.
pub const MAX_HOLIDAYS: usize = 500;

/// A stored schedule and its override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScheduleRecord {
    pub id: ScheduleId,
    #[serde(flatten)]
    pub schedule: Schedule,
    #[serde(rename = "override")]
    pub override_state: Option<ScheduleOverride>,
    /// Each weekly rule in words, `"Mon–Fri 08:30–17:30"`, for lists and flow blocks.
    pub summary: Vec<String>,
    pub updated_at: jiff::Timestamp,
}

/// Forcing a schedule's outcome by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverrideRequest {
    pub forced: ScheduleOutcome,
    pub reset: OverrideReset,
}

/// What a schedule says right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScheduleStatus {
    pub outcome: ScheduleOutcome,
    /// `"Wed 17:28 · within Mon–Fri 08:30–17:30"`.
    pub explanation: String,
    /// Whether an override decided the outcome.
    pub forced: bool,
    /// When the hours themselves next change the outcome, ignoring the override.
    pub next_change: Option<jiff::Timestamp>,
}

fn check_id(id: &ScheduleId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("schedule"))
    }
}

fn cleaned(schedule: &Schedule) -> Result<Schedule> {
    let mut schedule = schedule.clone();
    schedule.name = clean_name("schedule", &schedule.name)?;
    if schedule.weekly.len() > MAX_WEEKLY_RULES {
        return Err(Error::Invalid(format!(
            "a schedule may have at most {MAX_WEEKLY_RULES} weekly rules"
        )));
    }
    if schedule.holidays.len() > MAX_HOLIDAYS {
        return Err(Error::Invalid(format!(
            "a schedule may have at most {MAX_HOLIDAYS} holidays"
        )));
    }
    for holiday in &mut schedule.holidays {
        holiday.name = clean_name("holiday", &holiday.name)?;
    }
    Ok(schedule)
}

fn from_row(row: &tokio_postgres::Row) -> Result<ScheduleRecord> {
    let schedule: Schedule = parse_stored("schedule", row.get(1))?;
    Ok(ScheduleRecord {
        id: ScheduleId::from(row.get::<_, String>(0)),
        summary: schedule.weekly.iter().map(|rule| rule.describe()).collect(),
        schedule,
        override_state: row
            .get::<_, Option<&str>>(2)
            .map(|json| parse_stored("schedule override", json))
            .transpose()?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(3))?,
    })
}

const COLUMNS: &str = "id::text, definition::text, override_state::text, updated_at";

/// A schedule read with [`COLUMNS`], as it stands at `now`. An override that lasted until the hours
/// next changed and has lapsed is cleared from storage and left out of the answer. The clearing matches
/// the override as this read found it, so one set in the meantime stays.
async fn settled(
    client: &impl GenericClient,
    tenant: &TenantId,
    row: &tokio_postgres::Row,
    now: jiff::Timestamp,
) -> Result<ScheduleRecord> {
    let mut record = from_row(row)?;
    let lapsed = record
        .override_state
        .as_ref()
        .is_some_and(|state| !record.schedule.override_applies(state, now));
    if !lapsed {
        return Ok(record);
    }
    // No audit entry: nobody changed anything, the override ended the way it was set to.
    let cleared = client
        .query_opt(
            "UPDATE schedules SET override_state = NULL, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
               AND override_state = $3::text::jsonb
             RETURNING updated_at",
            &[
                &tenant.as_str(),
                &record.id.as_str(),
                &row.get::<_, Option<&str>>(2),
            ],
        )
        .await?;
    if let Some(cleared) = cleared {
        record.updated_at = time::timestamp(cleared.get::<_, SystemTime>(0))?;
    }
    record.override_state = None;
    Ok(record)
}

fn duplicate(name: &str) -> impl FnOnce() -> String + '_ {
    move || format!("a schedule named \u{201c}{name}\u{201d} already exists")
}

/// All schedules, by name, as they stand at `now`.
pub async fn list(
    database: &Database,
    tenant: &TenantId,
    now: jiff::Timestamp,
) -> Result<Vec<ScheduleRecord>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM schedules WHERE tenant_id = $1::text::uuid ORDER BY name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    let mut records = Vec::with_capacity(rows.len());
    for row in &rows {
        records.push(settled(&*connection, tenant, row, now).await?);
    }
    Ok(records)
}

/// One schedule, as it stands at `now`.
pub async fn get(
    database: &Database,
    tenant: &TenantId,
    id: &ScheduleId,
    now: jiff::Timestamp,
) -> Result<ScheduleRecord> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM schedules WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("schedule"))?;
    settled(&*connection, tenant, &row, now).await
}

/// Create a schedule.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    schedule: &Schedule,
) -> Result<ScheduleRecord> {
    let schedule = cleaned(schedule)?;
    let definition = to_stored("schedule", &schedule)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO schedules (tenant_id, definition) VALUES ($1::text::uuid, $2::text::jsonb)
                 RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &definition],
        )
        .await
        .map_err(|error| conflict_on_duplicate(duplicate(&schedule.name))(error))?;
    let record = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "schedule.created",
        &record.schedule.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(record)
}

/// Replace a schedule's hours and holidays. The override stays while it still applies at `now`.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ScheduleId,
    schedule: &Schedule,
    now: jiff::Timestamp,
) -> Result<ScheduleRecord> {
    check_id(id)?;
    let schedule = cleaned(schedule)?;
    let definition = to_stored("schedule", &schedule)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE schedules SET definition = $3::text::jsonb, updated_at = now()
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str(), &definition],
        )
        .await
        .map_err(|error| conflict_on_duplicate(duplicate(&schedule.name))(error))?
        .ok_or(Error::NotFound("schedule"))?;
    let record = settled(&transaction, tenant, &row, now).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "schedule.updated",
        &record.schedule.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(record)
}

/// Force a schedule's outcome from now on, until it is cleared or the hours next change.
pub async fn set_override(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ScheduleId,
    request: OverrideRequest,
    now: jiff::Timestamp,
) -> Result<ScheduleRecord> {
    check_id(id)?;
    let state = ScheduleOverride {
        forced: request.forced,
        set_at: now,
        reset: request.reset,
    };
    let json = to_stored("schedule override", &state)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE schedules SET override_state = $3::text::jsonb, updated_at = now()
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str(), &json],
        )
        .await?
        .ok_or(Error::NotFound("schedule"))?;
    let record = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "schedule.override_set",
        &record.schedule.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(record)
}

/// Clear a schedule's override.
pub async fn clear_override(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ScheduleId,
) -> Result<ScheduleRecord> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE schedules SET override_state = NULL, updated_at = now()
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("schedule"))?;
    let record = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "schedule.override_cleared",
        &record.schedule.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(record)
}

/// What a schedule says at `now`, the override included.
pub fn status(record: &ScheduleRecord, now: jiff::Timestamp) -> ScheduleStatus {
    let evaluation = record
        .schedule
        .effective(now, record.override_state.as_ref());
    ScheduleStatus {
        outcome: evaluation.outcome,
        explanation: record.schedule.explain(&evaluation),
        forced: matches!(evaluation.matched, Matched::Forced { .. }),
        next_change: record.schedule.next_change_after(now),
    }
}

/// Delete a schedule no flow uses.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ScheduleId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(&transaction, tenant, Reference::Schedule(id), "schedule").await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM schedules WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("schedule"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "schedule.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn office() -> Schedule {
        serde_json::from_str(
            r#"{ "name": " Office hours ", "time_zone": "Europe/Amsterdam",
                 "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ],
                 "holidays": [ { "name": "Christmas", "from": "2026-12-25", "to": "2026-12-25", "annual": true } ] }"#,
        )
        .expect("schedule")
    }

    fn record(override_state: Option<ScheduleOverride>) -> ScheduleRecord {
        ScheduleRecord {
            id: ScheduleId::from("office"),
            schedule: cleaned(&office()).expect("valid"),
            override_state,
            summary: vec!["Mon–Fri 08:30–17:30".to_owned()],
            updated_at: "2026-09-01T00:00:00Z".parse().expect("timestamp"),
        }
    }

    #[test]
    fn status_explains_the_hours_and_the_next_change() {
        // Wednesday 16 September 2026, 17:28 in Amsterdam (CEST, UTC+2).
        let now = "2026-09-16T15:28:00Z".parse().expect("timestamp");
        let status = status(&record(None), now);
        assert_eq!(status.outcome, ScheduleOutcome::Inside);
        assert_eq!(status.explanation, "Wed 17:28 · within Mon–Fri 08:30–17:30");
        assert!(!status.forced);
        assert_eq!(
            status.next_change,
            Some("2026-09-16T15:30:00Z".parse().expect("timestamp"))
        );
    }

    #[test]
    fn an_override_until_the_next_change_lapses_at_that_change() {
        let set_at: jiff::Timestamp = "2026-09-16T15:00:00Z".parse().expect("timestamp");
        let closed = record(Some(ScheduleOverride {
            forced: ScheduleOutcome::Outside,
            set_at,
            reset: OverrideReset::NextChange,
        }));
        let before = status(&closed, "2026-09-16T15:29:00Z".parse().expect("timestamp"));
        assert_eq!(before.outcome, ScheduleOutcome::Outside);
        assert!(before.forced);
        let after = status(&closed, "2026-09-16T15:31:00Z".parse().expect("timestamp"));
        assert_eq!(after.outcome, ScheduleOutcome::Outside);
        assert!(!after.forced);
    }

    #[test]
    fn names_are_cleaned_and_sizes_bounded() {
        assert_eq!(cleaned(&office()).expect("valid").name, "Office hours");
        let mut crowded = office();
        crowded.holidays = vec![crowded.holidays[0].clone(); MAX_HOLIDAYS + 1];
        assert!(cleaned(&crowded).is_err());
    }
}
