//! Where a finished call is written.
//!
//! A trait so a call's actor can be tested without a database; the database history is the core
//! crate's call table, covered by its Postgres tests.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::calls::{self, CallRecord};
use siphon_pbx_core::db::Database;

/// A write's result, once it is done.
pub type RecordFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), siphon_pbx_core::Error>> + Send + 'a>>;

/// Keeps finished calls.
pub trait CallHistory: Send + Sync + 'static {
    fn record<'a>(&'a self, call: &'a CallRecord) -> RecordFuture<'a>;
}

/// Writes finished calls to the database.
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
}
