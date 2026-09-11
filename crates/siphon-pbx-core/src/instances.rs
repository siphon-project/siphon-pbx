//! The registry of running siphon-pbx processes.
//!
//! Each process registers when it starts, refreshes its row while it runs and removes it when it
//! stops. During a rolling upgrade this is how the new release knows an older one is still running
//! (and which schema it needs), and how the UI can show both.

use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::db::Database;
use crate::error::Result;
use crate::migrate::INSTANCE_LIVENESS;

/// How often a running process refreshes its registration. Well inside [`INSTANCE_LIVENESS`], so a
/// missed beat or two does not make it look gone.
pub const HEARTBEAT_EVERY: Duration = Duration::from_secs(10);

/// A running process as the registry records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Instance {
    pub id: String,
    pub release: String,
    pub schema_version: i32,
    pub started_at: jiff::Timestamp,
    pub last_seen: jiff::Timestamp,
}

/// This process's registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub id: String,
}

/// Register this process.
pub async fn register(
    database: &Database,
    release: &str,
    schema_version: i32,
) -> Result<Registration> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "INSERT INTO instances (release, schema_version) VALUES ($1, $2) RETURNING id::text",
            &[&release, &schema_version],
        )
        .await?;
    Ok(Registration { id: row.get(0) })
}

/// Refresh this process's registration. A row that is gone (removed by hand, or pruned after a
/// long stall) is put back, so the registry never loses a process that is still running.
pub async fn heartbeat(
    database: &Database,
    registration: &Registration,
    release: &str,
    schema_version: i32,
) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "INSERT INTO instances (id, release, schema_version) VALUES ($1::text::uuid, $2, $3)
             ON CONFLICT (id) DO UPDATE SET last_seen = now()",
            &[&registration.id, &release, &schema_version],
        )
        .await?;
    connection
        .execute(
            "DELETE FROM instances WHERE last_seen < now() - interval '1 day'",
            &[],
        )
        .await?;
    Ok(())
}

/// Remove this process's registration, on a clean shutdown.
pub async fn deregister(database: &Database, registration: &Registration) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM instances WHERE id = $1::text::uuid",
            &[&registration.id],
        )
        .await?;
    Ok(())
}

/// Processes seen within [`INSTANCE_LIVENESS`], oldest schema first.
pub async fn running(database: &Database) -> Result<Vec<Instance>> {
    let connection = database.get().await?;
    let liveness = i64::try_from(INSTANCE_LIVENESS.as_secs()).unwrap_or(i64::MAX);
    let rows = connection
        .query(
            "SELECT id::text, release, schema_version, started_at, last_seen FROM instances
             WHERE last_seen > now() - make_interval(secs => $1::bigint::double precision)
             ORDER BY schema_version, started_at",
            &[&liveness],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Instance {
                id: row.get(0),
                release: row.get(1),
                schema_version: row.get(2),
                started_at: crate::time::timestamp(row.get::<_, SystemTime>(3))?,
                last_seen: crate::time::timestamp(row.get::<_, SystemTime>(4))?,
            })
        })
        .collect()
}
