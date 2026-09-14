//! What the adapter writes about a call: its claim on the captured traffic as it enters a flow, and
//! its record once it has ended.
//!
//! A trait so a call's actor can be tested without a database; the database history is the core
//! crate's capture claims and call table, covered by its Postgres tests.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::calls::{self, CallRecord};
use siphon_pbx_core::capture;
use siphon_pbx_core::db::Database;

/// A write's result, once it is done.
pub type RecordFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), siphon_pbx_core::Error>> + Send + 'a>>;

/// A claim's result, once it is done: whether it was the first claim for its Call-ID.
pub type ClaimFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, siphon_pbx_core::Error>> + Send + 'a>>;

/// Keeps what is known about calls.
pub trait CallHistory: Send + Sync + 'static {
    fn record<'a>(&'a self, call: &'a CallRecord) -> RecordFuture<'a>;

    /// Claim the call's captured traffic for the organisation whose flow took it.
    fn claim<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        at: jiff::Timestamp,
    ) -> ClaimFuture<'a>;
}

/// Writes to the database.
#[derive(Clone)]
pub struct DatabaseHistory {
    database: Database,
}

impl DatabaseHistory {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl CallHistory for DatabaseHistory {
    fn record<'a>(&'a self, call: &'a CallRecord) -> RecordFuture<'a> {
        Box::pin(calls::record(&self.database, call))
    }

    fn claim<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        at: jiff::Timestamp,
    ) -> ClaimFuture<'a> {
        Box::pin(capture::claim(&self.database, tenant, sip_call_id, at))
    }
}
