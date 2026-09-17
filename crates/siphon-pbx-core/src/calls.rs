//! The call history: one record per call that entered a flow, written when the call is over.
//!
//! A record keeps what someone asks about a call afterwards: what was dialled and by whom, which flow
//! version it entered, the final response siphon-pbx sent, how the flow says it ended and the path it
//! took. The outcome and the path are stored as the JSON the flow crate writes and read back as JSON,
//! so old records keep their shape when the flow crate's types move on.

use std::time::SystemTime;

use serde::Serialize;
use siphon_pbx_flow::executor::{Outcome, TraceEntry};

use crate::db::Database;
use crate::error::{Error, Result, parse_stored, to_stored};
use crate::{FlowId, TenantId, time};

/// A finished call, as the live adapter writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    pub tenant: TenantId,
    pub sip_call_id: String,
    pub dialled_number: String,
    pub caller_number: String,
    pub caller_name: String,
    /// The stored flow the call ran, or `None` for a call an auto-generated flow handled (an internal
    /// call to an extension), which is not stored. `flow_version` is 0 then.
    pub flow_id: Option<FlowId>,
    pub flow_version: i32,
    pub started_at: jiff::Timestamp,
    pub ended_at: jiff::Timestamp,
    /// The final response siphon-pbx sent; none when the caller hung up before one was due.
    pub final_code: Option<u16>,
    pub outcome: Outcome,
    pub trace: Vec<TraceEntry>,
}

/// A call read back from the history.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Call {
    pub id: String,
    pub sip_call_id: String,
    pub dialled_number: String,
    pub caller_number: String,
    pub caller_name: String,
    /// The flow the call entered, while that flow still exists.
    pub flow_id: Option<FlowId>,
    /// That flow's name as it is now, which may not be the name it had when the call came in.
    pub flow_name: Option<String>,
    pub flow_version: i32,
    pub started_at: jiff::Timestamp,
    pub ended_at: jiff::Timestamp,
    pub final_code: Option<u16>,
    pub outcome: serde_json::Value,
    pub trace: serde_json::Value,
}

/// What [`from_row`] reads. A deleted flow has left `calls.flow_id` null, so the join finds no name
/// for its calls.
const SELECT_CALLS: &str =
    "SELECT calls.id::text, calls.sip_call_id, calls.dialled_number, calls.caller_number,
            calls.caller_name, calls.flow_id::text, calls.flow_version, calls.started_at,
            calls.ended_at, calls.final_code, calls.outcome::text, calls.trace::text, flows.name
     FROM calls
     LEFT JOIN flows ON flows.tenant_id = calls.tenant_id AND flows.id = calls.flow_id";

/// Write a finished call.
pub async fn record(database: &Database, call: &CallRecord) -> Result<()> {
    if call.ended_at < call.started_at {
        return Err(Error::Invalid(format!(
            "call {} cannot end before it started",
            call.sip_call_id
        )));
    }
    if let Some(code) = call.final_code
        && !(100..=699).contains(&code)
    {
        return Err(Error::Invalid(format!(
            "call {} has no SIP response code {code}",
            call.sip_call_id
        )));
    }
    let outcome = to_stored("call outcome", &call.outcome)?;
    let trace = to_stored("call trace", &call.trace)?;
    let final_code = call.final_code.map(i32::from);
    let flow_id = call.flow_id.as_ref().map(FlowId::as_str);
    let connection = database.get().await?;
    connection
        .execute(
            "INSERT INTO calls (tenant_id, sip_call_id, dialled_number, caller_number, caller_name,
                                flow_id, flow_version, started_at, ended_at, final_code, outcome, trace)
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6::text::uuid, $7, $8, $9, $10,
                     $11::text::jsonb, $12::text::jsonb)",
            &[
                &call.tenant.as_str(),
                &call.sip_call_id,
                &call.dialled_number,
                &call.caller_number,
                &call.caller_name,
                &flow_id,
                &call.flow_version,
                &time::system_time(call.started_at),
                &time::system_time(call.ended_at),
                &final_code,
                &outcome,
                &trace,
            ],
        )
        .await?;
    Ok(())
}

/// The organisation's calls that started at or after `since`, newest first, at most `limit` of them.
pub async fn list(
    database: &Database,
    tenant: &TenantId,
    since: jiff::Timestamp,
    limit: i64,
) -> Result<Vec<Call>> {
    let sql = format!(
        "{SELECT_CALLS}
         WHERE calls.tenant_id = $1::text::uuid AND calls.started_at >= $2
         ORDER BY calls.started_at DESC, calls.id DESC
         LIMIT $3"
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            sql.as_str(),
            &[&tenant.as_str(), &time::system_time(since), &limit],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// The calls carrying this SIP Call-ID, oldest first. A Call-ID names one call in practice, but a
/// caller that retries can send the same one again, so this answers a list.
pub async fn by_sip_call_id(
    database: &Database,
    tenant: &TenantId,
    sip_call_id: &str,
) -> Result<Vec<Call>> {
    let sql = format!(
        "{SELECT_CALLS}
         WHERE calls.tenant_id = $1::text::uuid AND calls.sip_call_id = $2
         ORDER BY calls.started_at, calls.id"
    );
    let connection = database.get().await?;
    let rows = connection
        .query(sql.as_str(), &[&tenant.as_str(), &sip_call_id])
        .await?;
    rows.iter().map(from_row).collect()
}

fn from_row(row: &tokio_postgres::Row) -> Result<Call> {
    let final_code = row
        .get::<_, Option<i32>>(9)
        .map(|code| {
            u16::try_from(code).map_err(|_| Error::Corrupt {
                what: "call",
                reason: format!("final code {code} out of range"),
            })
        })
        .transpose()?;
    Ok(Call {
        id: row.get(0),
        sip_call_id: row.get(1),
        dialled_number: row.get(2),
        caller_number: row.get(3),
        caller_name: row.get(4),
        flow_id: row.get::<_, Option<String>>(5).map(FlowId::new),
        flow_name: row.get(12),
        flow_version: row.get(6),
        started_at: time::timestamp(row.get::<_, SystemTime>(7))?,
        ended_at: time::timestamp(row.get::<_, SystemTime>(8))?,
        final_code,
        outcome: parse_stored("call outcome", row.get(10))?,
        trace: parse_stored("call trace", row.get(11))?,
    })
}
