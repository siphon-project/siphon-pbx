//! Which flow a dialled number enters, with the directory that flow runs against.
//!
//! A resolver is a trait so a call's actor can be tested without a database. The live resolver reads
//! the number's live flow version and a fresh directory snapshot; both pieces are covered by the core
//! crate's Postgres tests.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use jiff::Timestamp;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::{FlowId, TenantId, directory, flows, tenants};
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::model::Flow;

/// What a dialled number leads to.
#[derive(Debug, Clone)]
pub enum Resolution {
    /// The live version of the flow claiming the number, and the directory it runs against.
    Live {
        tenant: TenantId,
        flow_id: FlowId,
        version: i32,
        flow: Arc<Flow>,
        directory: Arc<StaticDirectory>,
    },
    /// No published flow claims the number.
    Unknown,
}

/// A lookup's answer, once it arrives.
pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Resolution, siphon_pbx_core::Error>> + Send + 'a>>;

/// An organisation's SIP domain lookup, once it arrives.
pub type SipDomainFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, siphon_pbx_core::Error>> + Send + 'a>>;

/// Finds the flow a dialled number enters, and how to reach an extension.
pub trait FlowResolver: Send + Sync + 'static {
    /// The flow `number` enters, with the directory as it stands at `now`.
    fn resolve<'a>(&'a self, number: &'a str, now: Timestamp) -> ResolveFuture<'a>;
    /// The organisation's SIP domain, for building an extension's address-of-record
    /// `sip:<number>@<domain>` to dial. `None` when it has no SIP domain, so extensions cannot be
    /// dialled.
    fn sip_domain<'a>(&'a self, tenant: &'a TenantId) -> SipDomainFuture<'a>;
}

/// Resolves against the database.
#[derive(Clone)]
pub struct DatabaseResolver {
    database: Database,
}

impl DatabaseResolver {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl FlowResolver for DatabaseResolver {
    fn resolve<'a>(&'a self, number: &'a str, now: Timestamp) -> ResolveFuture<'a> {
        Box::pin(async move {
            let Some(live) = flows::live_for_number(&self.database, number).await? else {
                return Ok(Resolution::Unknown);
            };
            let directory = directory::load(&self.database, &live.tenant, now).await?;
            Ok(Resolution::Live {
                tenant: live.tenant,
                flow_id: live.flow_id,
                version: live.version,
                flow: Arc::new(live.document),
                directory: Arc::new(directory),
            })
        })
    }

    fn sip_domain<'a>(&'a self, tenant: &'a TenantId) -> SipDomainFuture<'a> {
        Box::pin(async move { tenants::sip_domain(&self.database, tenant).await })
    }
}
