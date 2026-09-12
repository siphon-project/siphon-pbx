//! How much of everything there is, for the metrics endpoint.
//!
//! System-wide rather than per tenant: these are the numbers an operator graphs, and a scrape has no
//! session. One query, so a scrape costs one round trip.

use serde::Serialize;

use crate::db::Database;
use crate::error::Result;
use crate::migrate::latest_version;

/// The size of the configuration, as of now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Counts {
    pub extensions: i64,
    pub flows: i64,
    pub flows_live: i64,
    pub flow_numbers: i64,
    pub queues: i64,
    pub prompts: i64,
    pub schedules: i64,
    pub mailboxes: i64,
    /// Sign-ins that have not expired.
    pub sessions: i64,
    pub schema_version: i32,
}

/// Count everything in one round trip.
pub async fn system(database: &Database) -> Result<Counts> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT
                 (SELECT count(*) FROM extensions),
                 (SELECT count(*) FROM flows),
                 (SELECT count(*) FROM flows WHERE live_version IS NOT NULL),
                 (SELECT count(*) FROM flow_numbers),
                 (SELECT count(*) FROM queues),
                 (SELECT count(*) FROM prompts),
                 (SELECT count(*) FROM schedules),
                 (SELECT count(*) FROM mailboxes),
                 (SELECT count(*) FROM sessions WHERE expires_at > now())",
            &[],
        )
        .await?;
    Ok(Counts {
        extensions: row.get(0),
        flows: row.get(1),
        flows_live: row.get(2),
        flow_numbers: row.get(3),
        queues: row.get(4),
        prompts: row.get(5),
        schedules: row.get(6),
        mailboxes: row.get(7),
        sessions: row.get(8),
        schema_version: latest_version(),
    })
}
