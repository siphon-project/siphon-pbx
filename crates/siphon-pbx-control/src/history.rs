//! What the adapter writes about a call: its claim on the captured traffic as it enters a flow, and
//! its record once it has ended.
//!
//! A trait so a call's actor can be tested without a database; the database history is the core
//! crate's capture claims and call table, covered by its Postgres tests.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::audit;
use siphon_pbx_core::call_recordings as calls_recordings;
use siphon_pbx_core::calls::{self, CallRecord};
use siphon_pbx_core::capture;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::instances::NodeId;

/// A write's result, once it is done: the id of the row the call was written as.
///
/// The id rather than nothing, because anything stored against the call afterwards needs it — a
/// recording's audio does — and the call cannot be found again by its Call-ID, which is not unique.
pub type RecordFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, siphon_pbx_core::Error>> + Send + 'a>>;

/// A stored recording part's measured length, once it is written.
pub type StorePartFuture<'a> =
    Pin<Box<dyn Future<Output = Result<u64, siphon_pbx_core::Error>> + Send + 'a>>;

/// Whether the call had an upload waiting on its recording, once the import is reported.
pub type ImportedFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, siphon_pbx_core::Error>> + Send + 'a>>;

/// A claim's result, once it is done: whether it was the first claim for its Call-ID.
pub type ClaimFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, siphon_pbx_core::Error>> + Send + 'a>>;

/// Whether a hop's legs found the call they belong to, once the write is done.
pub type AppendFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, siphon_pbx_core::Error>> + Send + 'a>>;

/// An audit entry's write, once it is done.
pub type AuditFuture<'a> =
    Pin<Box<dyn Future<Output = Result<(), siphon_pbx_core::Error>> + Send + 'a>>;

/// Keeps what is known about calls.
pub trait CallHistory: Send + Sync + 'static {
    /// Write a voice bot's transfer, whatever came of it, into the audit log of the call's organisation
    /// `tenant`. See `siphon_pbx_core::audit::record_voice_bot_transfer`.
    fn record_transfer<'a>(
        &'a self,
        tenant: &'a TenantId,
        transfer: &'a audit::VoiceBotTransfer<'a>,
    ) -> AuditFuture<'a>;

    /// Write a call a voice bot asked this PBX to place, whether it was placed or refused, into the audit
    /// log of the call's organisation. See `siphon_pbx_core::audit::record_voice_bot_originate`.
    fn record_originate<'a>(
        &'a self,
        tenant: &'a TenantId,
        originate: &'a audit::VoiceBotOriginate<'a>,
    ) -> AuditFuture<'a>;

    fn record<'a>(&'a self, call: &'a CallRecord) -> RecordFuture<'a>;

    /// Write a finished call this PBX placed because an API token asked it to, under the id the request
    /// was answered with and naming the token and the trunk.
    fn record_originated<'a>(
        &'a self,
        call: &'a CallRecord,
        origination: &'a calls::Origination,
    ) -> RecordFuture<'a>;

    /// Write a recording session another PBX sent (SIPREC) as a call of its own, queueing its upload in the
    /// same transaction. See `siphon_pbx_core::calls::record_siprec`.
    fn record_siprec<'a>(&'a self, call: &'a calls::SiprecCall) -> RecordFuture<'a>;

    /// Store one part of a recorded call's audio against the call `call_id` of the organisation
    /// `tenant`, and answer how long it measured.
    ///
    /// Measured from the samples by the store, never taken from what the media engine claimed: a WAV
    /// header with nothing behind it is exactly what a refused media gate produces and it reads as a
    /// complete file.
    fn store_recording_part<'a>(
        &'a self,
        tenant: &'a TenantId,
        call_id: &'a str,
        part: &'a calls_recordings::NewPart<'a>,
    ) -> StorePartFuture<'a>;

    /// Say the call's recording is imported: `stored` of its parts are in the database. Makes the call's upload
    /// due, or drops it when nothing was stored, since there is nothing to send. A failure is logged by the
    /// caller and never fails the call: the upload is also made due by the worker after a wait.
    fn recordings_imported<'a>(&'a self, call_id: &'a str, stored: u32) -> ImportedFuture<'a>;

    /// Add the legs this node placed for another node's hop to the record of the call that node owns, found
    /// by the hop's own Call-ID. `false` when that record is not written yet. See
    /// `siphon_pbx_core::calls::append_hop_legs`.
    fn append_hop_legs<'a>(
        &'a self,
        hop_sip_call_id: &'a str,
        legs: &'a [calls::LegRecord],
    ) -> AppendFuture<'a>;

    /// Claim the call's captured traffic for the organisation whose flow took it.
    fn claim<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        at: jiff::Timestamp,
    ) -> ClaimFuture<'a>;
}

/// Writes to the database, as the node this process runs as: every call and leg it writes names it.
#[derive(Clone)]
pub struct DatabaseHistory {
    database: Database,
    node: NodeId,
    /// Woken when a call's upload becomes due, so it is sent now rather than at the worker's next poll.
    upload_wake: Option<siphon_pbx_core::outbox::Wake>,
}

impl DatabaseHistory {
    pub fn new(database: Database, node: NodeId) -> Self {
        Self {
            database,
            node,
            upload_wake: None,
        }
    }

    /// Wake the recording upload worker whenever a call's upload becomes due.
    pub fn waking(mut self, wake: siphon_pbx_core::outbox::Wake) -> Self {
        self.upload_wake = Some(wake);
        self
    }
}

impl CallHistory for DatabaseHistory {
    fn record_transfer<'a>(
        &'a self,
        tenant: &'a TenantId,
        transfer: &'a audit::VoiceBotTransfer<'a>,
    ) -> AuditFuture<'a> {
        Box::pin(audit::record_voice_bot_transfer(
            &self.database,
            tenant,
            transfer,
        ))
    }

    fn record_originate<'a>(
        &'a self,
        tenant: &'a TenantId,
        originate: &'a audit::VoiceBotOriginate<'a>,
    ) -> AuditFuture<'a> {
        Box::pin(audit::record_voice_bot_originate(
            &self.database,
            tenant,
            originate,
        ))
    }

    fn record<'a>(&'a self, call: &'a CallRecord) -> RecordFuture<'a> {
        Box::pin(calls::record(&self.database, &self.node, call))
    }

    fn record_originated<'a>(
        &'a self,
        call: &'a CallRecord,
        origination: &'a calls::Origination,
    ) -> RecordFuture<'a> {
        Box::pin(calls::record_originated(
            &self.database,
            &self.node,
            call,
            origination,
        ))
    }

    fn record_siprec<'a>(&'a self, call: &'a calls::SiprecCall) -> RecordFuture<'a> {
        Box::pin(calls::record_siprec(&self.database, &self.node, call))
    }

    fn store_recording_part<'a>(
        &'a self,
        tenant: &'a TenantId,
        call_id: &'a str,
        part: &'a calls_recordings::NewPart<'a>,
    ) -> StorePartFuture<'a> {
        Box::pin(calls_recordings::store(
            &self.database,
            tenant,
            call_id,
            part,
        ))
    }

    fn recordings_imported<'a>(&'a self, call_id: &'a str, stored: u32) -> ImportedFuture<'a> {
        Box::pin(async move {
            let queued = siphon_pbx_core::recording_upload::recordings_imported(
                &self.database,
                call_id,
                stored,
            )
            .await?;
            if queued && let Some(wake) = &self.upload_wake {
                wake.wake();
            }
            Ok(queued)
        })
    }

    fn append_hop_legs<'a>(
        &'a self,
        hop_sip_call_id: &'a str,
        legs: &'a [calls::LegRecord],
    ) -> AppendFuture<'a> {
        Box::pin(calls::append_hop_legs(
            &self.database,
            &self.node,
            hop_sip_call_id,
            legs,
        ))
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
