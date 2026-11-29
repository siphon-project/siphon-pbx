//! Web-call tokens: a single-use, short-lived token an organisation's backend asks for and hands to a
//! browser, which presents it on an INVITE over WebSocket to call into one flow or number of the organisation
//! without registering.
//!
//! **What is kept.** Only the token's SHA-256. A row is `issued` until a call consumes it, `used` while that
//! call is up, and `released` once it is over, with why.
//!
//! **Consumption is one transaction**, and its order is the whole of the guarantee: the token's row is locked
//! (so two INVITEs presenting one token take turns and exactly one wins), then the organisation's advisory
//! lock is taken, then the calls it already has up are counted, then the target is checked to be live, and only
//! then is the row updated. A token refused for the limit or for an unpublished target is **not** consumed: the
//! browser may try again, and nothing the organisation did not allow was spent.
//!
//! **What counts as up** is a `used` row. The live-calls count is therefore the table itself: a call that ends
//! releases its row (retrying a failed release), every process periodically releases the rows it owns that
//! none of its live calls answers to ([`reconcile_unattended`], `lost`), and a row whose process is no longer
//! running is released at the next process's startup and by the leader's sweep ([`reconcile_orphans`],
//! [`sweep`]), so neither a crash nor a release that failed can hold an organisation's limit for ever.
//!
//! **A row belongs to a process, not to a node.** The old and the new release of an upgrade in place run side
//! by side under one node id, so a node id cannot say whose call a row is. The spending process's instance id
//! is recorded with the row, and a row is released when that process stops beating, never because another
//! process shares its node id. A row spent by a release that recorded none is judged by its node id.

use std::ops::RangeInclusive;
use std::time::Duration;

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::calls::WebCallRef;
use crate::db::Database;
use crate::error::{Error, Result, parse_stored};
use crate::flows::{self, LiveFlow};
use crate::instances::{self, NodeId, Registration};
use crate::{FlowId, TenantId, is_uuid, password, time};
use siphon_pbx_flow::model::FlowDirection;

/// The INVITE header the token rides in. Read only on a call that arrived over WebSocket.
pub const HEADER: &str = "X-Siphon-Web-Call-Token";

/// What every web-call token starts with.
pub const PREFIX: &str = "swc_";

/// The random bytes in a token, written as hex after the prefix: 64 hex characters.
const TOKEN_BYTES: usize = 32;

/// How long a token may be asked to last, in seconds.
pub const TTL_SECS: RangeInclusive<u32> = 10..=120;
/// How long a token lasts when its request names no lifetime.
pub const DEFAULT_TTL_SECS: u32 = 30;

/// How many web calls an organisation may have up at once, unless an operator says otherwise.
pub const DEFAULT_CONCURRENT: u32 = 5;
/// How many web-call tokens an organisation may be issued in a minute, unless an operator says otherwise.
pub const DEFAULT_PER_MINUTE: u32 = 20;
/// What an operator may set the concurrent limit to.
pub const CONCURRENT_RANGE: RangeInclusive<u32> = 1..=1000;
/// What an operator may set the per-minute limit to.
pub const PER_MINUTE_RANGE: RangeInclusive<u32> = 1..=6000;

/// The window the per-minute limit counts over.
const RATE_WINDOW_SECS: i64 = 60;

/// How long a finished or never-used token's row is kept before the sweep deletes it.
pub const RETENTION: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The first half of the advisory lock under which an organisation's issuing and consuming take turns.
const WEB_CALL_LOCK: i32 = 0x5743_414c;

/// What a token leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One of the organisation's flows, entered at its live version.
    Flow(FlowId),
    /// A number one of the organisation's published flows claims, entered as a call to that number is.
    Number(String),
}

/// What an organisation's default flow is, as far as a web call with no named target goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefaultFlow {
    /// The one flow carrying default-flow provenance, with a live version and an inbound entry.
    Found(FlowId),
    /// No flow of the organisation carries default-flow provenance: it was never made, or was deleted.
    Missing,
    /// More than one flow carries provenance. Nothing says which one a caller means, so none is chosen.
    Ambiguous(Vec<FlowId>),
    /// The flow exists and has no published version, so it cannot take a call.
    Unpublished(FlowId),
    /// The flow's live version is an outbound flow, which a browser's call cannot enter.
    NotInbound(FlowId),
}

/// Find the organisation's default flow: the inbound flow siphon-pbx made from the deployment's default
/// flow for it, which is the flow with default-flow provenance (`default_flow_sha256` set, migration 0114).
///
/// **Provenance, not the name.** A flow named like the default but with no provenance may be anybody's, and a
/// default provisioned before provenance was kept has none, so neither is guessed at.
///
/// **More than one is refused, never picked.** The model allows it (the name is unique but a renamed default
/// can be provisioned again, and the catch-all can move to another flow), and no rule would be right for
/// every organisation: the newest, the oldest and the one holding the catch-all each answer a different
/// question. The caller is told and names a flow.
///
/// A flow with provenance that is unpublished or outbound is reported as such, not skipped for another: the
/// default is whatever siphon-pbx made, and a caller is told what is wrong with it.
pub async fn default_flow(database: &Database, tenant: &TenantId) -> Result<DefaultFlow> {
    let connection = database.get().await?;
    let ids: Vec<FlowId> = connection
        .query(
            "SELECT id::text FROM flows
             WHERE tenant_id = $1::text::uuid AND default_flow_sha256 IS NOT NULL
             ORDER BY created_at, id",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| FlowId::new(row.get::<_, String>(0)))
        .collect();
    let flow = match <[FlowId; 1]>::try_from(ids) {
        Ok([flow]) => flow,
        Err(ids) if ids.is_empty() => return Ok(DefaultFlow::Missing),
        Err(ids) => return Ok(DefaultFlow::Ambiguous(ids)),
    };
    Ok(match flow_state(&*connection, tenant, &flow).await? {
        FlowState::Gone => DefaultFlow::Missing,
        FlowState::Unpublished => DefaultFlow::Unpublished(flow),
        FlowState::Live(live) if live.document.direction() == Some(FlowDirection::Inbound) => {
            DefaultFlow::Found(flow)
        }
        FlowState::Live(_) => DefaultFlow::NotInbound(flow),
    })
}

/// An organisation's limits on web calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// How many web calls may be up at once.
    pub concurrent: u32,
    /// How many tokens may be issued in a minute.
    pub per_minute: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            concurrent: DEFAULT_CONCURRENT,
            per_minute: DEFAULT_PER_MINUTE,
        }
    }
}

/// The organisation's limits: its own, or the defaults where an operator has set none.
pub async fn limits(database: &Database, tenant: &TenantId) -> Result<Limits> {
    let connection = database.get().await?;
    limits_in(&*connection, tenant).await
}

async fn limits_in(connection: &impl GenericClient, tenant: &TenantId) -> Result<Limits> {
    let row = connection
        .query_opt(
            "SELECT concurrent, per_minute FROM tenant_web_call_limits
             WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    row.map(|row| {
        Ok(Limits {
            concurrent: u32::try_from(row.get::<_, i32>(0)).map_err(|_| corrupt("limit"))?,
            per_minute: u32::try_from(row.get::<_, i32>(1)).map_err(|_| corrupt("limit"))?,
        })
    })
    .transpose()
    .map(Option::unwrap_or_default)
}

fn corrupt(what: &'static str) -> Error {
    Error::Corrupt {
        what,
        reason: "a stored number is out of range".to_owned(),
    }
}

/// Set the organisation's limits. Both are bounded ([`CONCURRENT_RANGE`], [`PER_MINUTE_RANGE`]).
pub async fn set_limits(database: &Database, tenant: &TenantId, new: Limits) -> Result<Limits> {
    if !CONCURRENT_RANGE.contains(&new.concurrent) || !PER_MINUTE_RANGE.contains(&new.per_minute) {
        return Err(Error::Invalid(format!(
            "concurrent is {} to {} and per_minute is {} to {}",
            CONCURRENT_RANGE.start(),
            CONCURRENT_RANGE.end(),
            PER_MINUTE_RANGE.start(),
            PER_MINUTE_RANGE.end()
        )));
    }
    let concurrent = i32::try_from(new.concurrent).map_err(|_| corrupt("limit"))?;
    let per_minute = i32::try_from(new.per_minute).map_err(|_| corrupt("limit"))?;
    let connection = database.get().await?;
    let written = connection
        .execute(
            "INSERT INTO tenant_web_call_limits (tenant_id, concurrent, per_minute)
             SELECT id, $2, $3 FROM tenants WHERE id = $1::text::uuid
             ON CONFLICT (tenant_id) DO UPDATE
               SET concurrent = excluded.concurrent, per_minute = excluded.per_minute",
            &[&tenant.as_str(), &concurrent, &per_minute],
        )
        .await?;
    if written == 0 {
        return Err(Error::NotFound("organisation"));
    }
    Ok(new)
}

/// A web-call token to issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWebCall {
    pub target: Target,
    /// The backend's own label for the call, kept on the call's record and sent to a bot. See
    /// [`check_marker`].
    pub marker: Option<String>,
    /// The name the call is shown as, instead of the browser's own.
    pub caller_name: Option<String>,
    /// How long the token lasts, in seconds ([`TTL_SECS`]); [`DEFAULT_TTL_SECS`] when none.
    pub ttl_secs: Option<u32>,
}

/// A token just issued. The token is in no other form and is never shown again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    pub id: String,
    pub token: String,
    pub expires_at: jiff::Timestamp,
}

/// What asking for a token came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Issuance {
    Issued(Issued),
    /// The organisation has been issued as many tokens as it may in the last minute.
    TooMany {
        limit: u32,
        retry_after: Duration,
    },
}

/// Refuse a marker that is not 1 to 64 of letters, digits and `. _ : -`.
pub fn check_marker(marker: &str) -> Result<()> {
    let fine = (1..=64).contains(&marker.len())
        && marker
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'));
    if fine {
        Ok(())
    } else {
        Err(Error::Invalid(
            "a marker is 1 to 64 characters of letters, digits and . _ : -".to_owned(),
        ))
    }
}

fn check_caller_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "caller_name is 1 to 64 characters with no control characters".to_owned(),
        ));
    }
    Ok(name.to_owned())
}

/// Ask for a token for `tenant` at `now`.
///
/// The target is checked first: a flow or number that is not the organisation's is `NotFound`, and a flow with
/// no published version is a `Conflict`, because a token for it could only be refused later. Counting the
/// tokens issued in the last minute and adding this one take turns under the organisation's advisory lock, so
/// however many asks arrive at once, no more than the limit are issued.
pub async fn issue(
    database: &Database,
    tenant: &TenantId,
    new: &NewWebCall,
    now: jiff::Timestamp,
) -> Result<Issuance> {
    let ttl = new.ttl_secs.unwrap_or(DEFAULT_TTL_SECS);
    if !TTL_SECS.contains(&ttl) {
        return Err(Error::Invalid(format!(
            "ttl_secs is {} to {}",
            TTL_SECS.start(),
            TTL_SECS.end()
        )));
    }
    if let Some(marker) = &new.marker {
        check_marker(marker)?;
    }
    let caller_name = new
        .caller_name
        .as_deref()
        .map(check_caller_name)
        .transpose()?;
    let (flow_id, number) = match &new.target {
        Target::Flow(flow) => (Some(flow.as_str().to_owned()), None),
        Target::Number(number) => (None, Some(number.clone())),
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    match &new.target {
        Target::Flow(flow) => match flow_state(&transaction, tenant, flow).await? {
            FlowState::Gone => return Err(Error::NotFound("flow")),
            FlowState::Unpublished => {
                return Err(Error::Conflict(
                    "the flow has no published version, so it cannot take a call".to_owned(),
                ));
            }
            FlowState::Live(_) => {}
        },
        Target::Number(number) => {
            let live = flows::live_for_number_in(&transaction, number).await?;
            if !live.is_some_and(|live| live.tenant == *tenant) {
                return Err(Error::NotFound("number"));
            }
        }
    }
    lock(&transaction, tenant).await?;
    let limits = limits_in(&transaction, tenant).await?;
    let window_start = time::system_time(now - jiff::SignedDuration::from_secs(RATE_WINDOW_SECS));
    let recent = transaction
        .query_one(
            "SELECT count(*), min(created_at) FROM web_call_tokens
             WHERE tenant_id = $1::text::uuid AND created_at > $2",
            &[&tenant.as_str(), &window_start],
        )
        .await?;
    let count: i64 = recent.get(0);
    if count >= i64::from(limits.per_minute) {
        let oldest = recent
            .get::<_, Option<std::time::SystemTime>>(1)
            .map(time::timestamp)
            .transpose()?
            .unwrap_or(now);
        let frees_at = oldest + jiff::SignedDuration::from_secs(RATE_WINDOW_SECS);
        let wait = u64::try_from(frees_at.as_second() - now.as_second()).unwrap_or(1);
        transaction.commit().await?;
        return Ok(Issuance::TooMany {
            limit: limits.per_minute,
            retry_after: Duration::from_secs(wait.max(1)),
        });
    }
    let token = format!("{PREFIX}{}", password::random_hex(TOKEN_BYTES)?);
    let hash = password::token_hash(&token);
    let expires_at = now + jiff::SignedDuration::from_secs(i64::from(ttl));
    let id: String = transaction
        .query_one(
            "INSERT INTO web_call_tokens
                 (tenant_id, token_hash, flow_id, number, marker, caller_name, created_at, expires_at)
             VALUES ($1::text::uuid, $2, $3::text::uuid, $4, $5, $6, $7, $8)
             RETURNING id::text",
            &[
                &tenant.as_str(),
                &hash,
                &flow_id,
                &number,
                &new.marker,
                &caller_name,
                &time::system_time(now),
                &time::system_time(expires_at),
            ],
        )
        .await?
        .get(0);
    transaction.commit().await?;
    Ok(Issuance::Issued(Issued {
        id,
        token,
        expires_at,
    }))
}

async fn lock(transaction: &tokio_postgres::Transaction<'_>, tenant: &TenantId) -> Result<()> {
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock($1, hashtext($2))",
            &[&WEB_CALL_LOCK, &tenant.as_str()],
        )
        .await?;
    Ok(())
}

/// What a flow target is, as far as taking a call goes.
enum FlowState {
    /// There is no such flow of this organisation.
    Gone,
    /// It exists and has no live version.
    Unpublished,
    Live(LiveFlow),
}

async fn flow_state(
    connection: &impl GenericClient,
    tenant: &TenantId,
    flow: &FlowId,
) -> Result<FlowState> {
    if !is_uuid(flow.as_str()) {
        return Ok(FlowState::Gone);
    }
    let row = connection
        .query_opt(
            "SELECT flows.live_version, flow_versions.document::text
             FROM flows
             LEFT JOIN flow_versions ON flow_versions.flow_id = flows.id
                                    AND flow_versions.version = flows.live_version
             WHERE flows.id = $1::text::uuid AND flows.tenant_id = $2::text::uuid",
            &[&flow.as_str(), &tenant.as_str()],
        )
        .await?;
    let Some(row) = row else {
        return Ok(FlowState::Gone);
    };
    let version: Option<i32> = row.get(0);
    let document: Option<String> = row.get(1);
    match (version, document) {
        (Some(version), Some(document)) => Ok(FlowState::Live(LiveFlow {
            tenant: tenant.clone(),
            flow_id: flow.clone(),
            version,
            document: parse_stored("flow version", &document)?,
        })),
        _ => Ok(FlowState::Unpublished),
    }
}

/// The organisation a presented token was issued to, whatever state it is in, or `None` for a string that is
/// no token of this deployment. What the call path judges the call's source against before it spends the token.
pub async fn tenant_of(database: &Database, presented: &str) -> Result<Option<TenantId>> {
    if !presented.starts_with(PREFIX) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenant_id::text FROM web_call_tokens WHERE token_hash = $1",
            &[&password::token_hash(presented)],
        )
        .await?;
    Ok(row.map(|row| TenantId::new(row.get::<_, String>(0))))
}

/// A token that was consumed: the call it admits.
#[derive(Debug, Clone)]
pub struct Admitted {
    pub id: String,
    pub tenant: TenantId,
    /// The number the call enters the flow as: the number a number target names, or the dialled user of the
    /// INVITE for a flow target.
    pub number: String,
    pub flow: LiveFlow,
    pub marker: Option<String>,
    pub caller_name: Option<String>,
}

impl Admitted {
    /// What the brief and the record keep of the call.
    pub fn reference(&self) -> WebCallRef {
        WebCallRef {
            id: self.id.clone(),
            marker: self.marker.clone(),
        }
    }
}

/// What presenting a token came to. Every refusal leaves the token as it was.
#[derive(Debug, Clone)]
pub enum Consumption {
    Admitted(Box<Admitted>),
    /// No such token.
    Unknown,
    /// Already consumed by a call.
    Used,
    /// Past its lifetime and never used.
    Expired,
    /// The INVITE was addressed to another organisation's domain than the token's.
    WrongOrganisation,
    /// The organisation has as many web calls up as it may.
    OverLimit {
        limit: u32,
    },
    /// The target flow has no published version.
    Unpublished,
    /// The target flow, or the number's flow, no longer exists.
    FlowDeleted,
}

/// Present `presented` for a call to `domain_tenant`'s domain, arriving on `node` (process `instance`, the id
/// of its row in `instances`, when it has one) with the browser's `Call-ID` `sip_call_id`, at `now`; `dialled` is the user part of the Request-URI.
///
/// See the module documentation for the order, which is the guarantee. `domain_tenant` is the organisation
/// whose SIP domain the INVITE was addressed to; `None` (a domain that is nobody's) is a wrong organisation.
pub async fn consume(
    database: &Database,
    presented: &str,
    domain_tenant: Option<&TenantId>,
    dialled: &str,
    node: &NodeId,
    instance: Option<&str>,
    sip_call_id: &str,
    now: jiff::Timestamp,
) -> Result<Consumption> {
    if !presented.starts_with(PREFIX) {
        return Ok(Consumption::Unknown);
    }
    let hash = password::token_hash(presented);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let Some(row) = transaction
        .query_opt(
            "SELECT id::text, tenant_id::text, flow_id::text, number, marker, caller_name, state, expires_at
             FROM web_call_tokens WHERE token_hash = $1 FOR UPDATE",
            &[&hash],
        )
        .await?
    else {
        return Ok(Consumption::Unknown);
    };
    let id: String = row.get(0);
    let tenant = TenantId::new(row.get::<_, String>(1));
    let flow_id: Option<String> = row.get(2);
    let number: Option<String> = row.get(3);
    let marker: Option<String> = row.get(4);
    let caller_name: Option<String> = row.get(5);
    let state: String = row.get(6);
    let expires_at = time::timestamp(row.get::<_, std::time::SystemTime>(7))?;
    if state != "issued" {
        return Ok(Consumption::Used);
    }
    if expires_at <= now {
        return Ok(Consumption::Expired);
    }
    if domain_tenant != Some(&tenant) {
        return Ok(Consumption::WrongOrganisation);
    }
    lock(&transaction, &tenant).await?;
    let limits = limits_in(&transaction, &tenant).await?;
    let up: i64 = transaction
        .query_one(
            "SELECT count(*) FROM web_call_tokens
             WHERE tenant_id = $1::text::uuid AND state = 'used'",
            &[&tenant.as_str()],
        )
        .await?
        .get(0);
    if up >= i64::from(limits.concurrent) {
        return Ok(Consumption::OverLimit {
            limit: limits.concurrent,
        });
    }
    let (flow, entered_as) = match (flow_id, number) {
        (Some(flow), None) => match flow_state(&transaction, &tenant, &FlowId::new(flow)).await? {
            FlowState::Gone => return Ok(Consumption::FlowDeleted),
            FlowState::Unpublished => return Ok(Consumption::Unpublished),
            FlowState::Live(live) => (live, dialled.to_owned()),
        },
        (None, Some(number)) => match flows::live_for_number_in(&transaction, &number).await? {
            Some(live) if live.tenant == tenant => (live, number),
            _ => return Ok(Consumption::FlowDeleted),
        },
        _ => {
            return Err(Error::Corrupt {
                what: "web-call token",
                reason: "it names both a flow and a number, or neither".to_owned(),
            });
        }
    };
    transaction
        .execute(
            "UPDATE web_call_tokens
             SET state = 'used', used_at = $2, node_id = $3, sip_call_id = $4,
                 instance_id = $5::text::uuid
             WHERE id = $1::text::uuid",
            &[
                &id,
                &time::system_time(now),
                &node.as_str(),
                &sip_call_id,
                &instance,
            ],
        )
        .await?;
    transaction.commit().await?;
    Ok(Consumption::Admitted(Box::new(Admitted {
        id,
        tenant,
        number: entered_as,
        flow,
        marker,
        caller_name,
    })))
}

/// Why a web call's token was released.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    /// The call's actor ended.
    Ended,
    /// This node restarted while the call was up.
    Lost,
    /// The node that took the call stopped beating.
    NodeLost,
}

impl Release {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ended => "ended",
            Self::Lost => "lost",
            Self::NodeLost => "node_lost",
        }
    }
}

/// Release the token of an ended call, so its organisation's concurrency count falls. `false` when it was
/// not `used` (already released by a sweep).
pub async fn release(
    database: &Database,
    id: &str,
    reason: Release,
    now: jiff::Timestamp,
) -> Result<bool> {
    if !is_uuid(id) {
        return Ok(false);
    }
    let connection = database.get().await?;
    let released = connection
        .execute(
            "UPDATE web_call_tokens
             SET state = 'released', released_at = $2, release_reason = $3
             WHERE id = $1::text::uuid AND state = 'used'",
            &[&id, &time::system_time(now), &reason.as_str()],
        )
        .await?;
    Ok(released > 0)
}

/// The SQL condition that a `used` row's call has no running process behind it. A row that names its
/// process (`instance_id`) is orphaned when that process is not a live member. A row from a release that did
/// not record one is judged by its node id as it always was. **Never by the node id of a row that names its
/// process**: the old and the new release of an upgrade in place share a node id, and the old one's calls are
/// live.
fn orphaned() -> String {
    format!(
        "((instance_id IS NOT NULL AND instance_id NOT IN ({}))
          OR (instance_id IS NULL AND (node_id IS NULL OR node_id NOT IN ({}))))",
        instances::live_instances(),
        instances::live_nodes()
    )
}

/// Release every `used` row whose process is no longer running, as `lost`. Run once at startup, before a
/// call is taken: it releases what a predecessor that stopped or crashed left, and never a live process's,
/// whatever its node id (a process still draining after an upgrade in place is a live one). A crashed
/// predecessor stays a live member for the liveness window, so its rows are released by the leader's
/// [`sweep`] once it stops. Returns how many.
pub async fn reconcile_orphans(database: &Database, now: jiff::Timestamp) -> Result<u64> {
    let connection = database.get().await?;
    Ok(connection
        .execute(
            &format!(
                "UPDATE web_call_tokens
                 SET state = 'released', released_at = $1, release_reason = $2
                 WHERE state = 'used' AND {}",
                orphaned()
            ),
            &[&time::system_time(now), &Release::Lost.as_str()],
        )
        .await?)
}

/// How long a `used` row is left alone by [`reconcile_unattended`]: a call spends its token and only then
/// reaches its actor, which registers it in the node's live-call registry after loading its directory. A
/// row younger than this may be a call still on its way there, so it is never judged. A minute is far more
/// than that hand-over takes and is the period the reconcile runs at, so a call whose actor is gone holds
/// its slot for at most two periods.
pub const RECONCILE_GRACE: Duration = Duration::from_secs(60);

/// A `used` row that [`reconcile_unattended`] released because no call on this node answers to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unattended {
    /// The token's id.
    pub id: String,
    pub tenant: TenantId,
    /// The browser's Call-ID the token was spent on, when one was kept.
    pub sip_call_id: Option<String>,
}

/// Release, as `lost`, every web call of process `instance` whose token was spent at least `grace` before `now` and
/// whose Call-ID `attended` says no live call on this node carries. What the end-of-call release could not
/// do: a release that kept failing, or an actor that died before reaching it, leaves a `used` row on a node
/// that is still beating, which the leader's sweep (a node that stopped beating) never touches.
///
/// **Race-safe in both directions.** A row younger than `grace` is never read, so a token consumed an
/// instant ago, whose call has not reached the registry yet, is left alone. The release itself repeats
/// the process, the state and the age in its `WHERE`, so a row that ended, was released by its own actor, or
/// belongs to another process between the read and the write is not touched. `attended` is asked after the
/// rows are read, so a call that registered in between counts as attended.
pub async fn reconcile_unattended(
    database: &Database,
    instance: &str,
    attended: impl Fn(&str) -> bool,
    now: jiff::Timestamp,
    grace: Duration,
) -> Result<Vec<Unattended>> {
    let cutoff = time::system_time(
        now - jiff::SignedDuration::from_secs(i64::try_from(grace.as_secs()).unwrap_or(i64::MAX)),
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT id::text, tenant_id::text, sip_call_id FROM web_call_tokens
             WHERE state = 'used' AND instance_id = $1::text::uuid
               AND (used_at IS NULL OR used_at <= $2)",
            &[&instance, &cutoff],
        )
        .await?;
    let mut released = Vec::new();
    for row in rows {
        let id: String = row.get(0);
        let sip_call_id: Option<String> = row.get(2);
        if sip_call_id.as_deref().is_some_and(&attended) {
            continue;
        }
        let done = connection
            .execute(
                "UPDATE web_call_tokens
                 SET state = 'released', released_at = $2, release_reason = $3
                 WHERE id = $1::text::uuid AND state = 'used' AND instance_id = $4::text::uuid
                   AND (used_at IS NULL OR used_at <= $5)",
                &[
                    &id,
                    &time::system_time(now),
                    &Release::Lost.as_str(),
                    &instance,
                    &cutoff,
                ],
            )
            .await?;
        if done > 0 {
            released.push(Unattended {
                id,
                tenant: TenantId::new(row.get::<_, String>(1)),
                sip_call_id,
            });
        }
    }
    Ok(released)
}

/// What one sweep did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Swept {
    /// Tokens of a node that stopped beating, released.
    pub released: u64,
    /// Rows past their retention, deleted.
    pub deleted: u64,
}

/// One sweep, as the leader: release the tokens of calls whose process is no longer a member, and delete
/// rows past [`RETENTION`]. `None` when this process does not lead.
pub async fn sweep(
    database: &Database,
    registration: &Registration,
    now: jiff::Timestamp,
) -> Result<Option<Swept>> {
    let mut connection = database.get().await?;
    let Some(transaction) = crate::leader::hold(&mut connection, registration).await? else {
        return Ok(None);
    };
    let released = transaction
        .execute(
            &format!(
                "UPDATE web_call_tokens
                 SET state = 'released', released_at = $1, release_reason = $2
                 WHERE state = 'used' AND {}",
                orphaned()
            ),
            &[&time::system_time(now), &Release::NodeLost.as_str()],
        )
        .await?;
    let cutoff = time::system_time(
        now - jiff::SignedDuration::from_secs(i64::try_from(RETENTION.as_secs()).unwrap_or(0)),
    );
    let deleted = transaction
        .execute(
            "DELETE FROM web_call_tokens
             WHERE (state = 'released' AND released_at < $1)
                OR (state = 'issued' AND expires_at < $1)",
            &[&cutoff],
        )
        .await?;
    transaction.commit().await?;
    Ok(Some(Swept { released, deleted }))
}

/// How many web calls of the organisation are up: the rows the concurrency limit counts.
pub async fn live_count(database: &Database, tenant: &TenantId) -> Result<u64> {
    let connection = database.get().await?;
    let count: i64 = connection
        .query_one(
            "SELECT count(*) FROM web_call_tokens
             WHERE tenant_id = $1::text::uuid AND state = 'used'",
            &[&tenant.as_str()],
        )
        .await?
        .get(0);
    Ok(u64::try_from(count).unwrap_or(0))
}

/// Where a web call stands, as the read-back reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Issued and not yet presented, within its lifetime.
    Issued,
    /// Never presented, and past its lifetime.
    Expired,
    /// Presented, and the call is up.
    InProgress,
    /// The call is over.
    Ended,
}

/// What became of one token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebCall {
    pub id: String,
    pub state: State,
    pub expires_at: jiff::Timestamp,
    /// The browser's own Call-ID, once the token was presented.
    pub sip_call_id: Option<String>,
    pub marker: Option<String>,
    /// The id of the call's record, once it has been written.
    pub call_id: Option<String>,
}

/// What became of the organisation's token `id`, at `now`. Another organisation's token is not found.
pub async fn read(
    database: &Database,
    tenant: &TenantId,
    id: &str,
    now: jiff::Timestamp,
) -> Result<WebCall> {
    if !is_uuid(id) {
        return Err(Error::NotFound("web call"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT token.state, token.expires_at, token.sip_call_id, token.marker,
                    (SELECT calls.id::text FROM calls
                     WHERE calls.web_call_id = token.id AND calls.tenant_id = token.tenant_id
                     LIMIT 1)
             FROM web_call_tokens AS token
             WHERE token.id = $1::text::uuid AND token.tenant_id = $2::text::uuid",
            &[&id, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("web call"))?;
    let stored: String = row.get(0);
    let expires_at = time::timestamp(row.get::<_, std::time::SystemTime>(1))?;
    let state = match stored.as_str() {
        "issued" if expires_at > now => State::Issued,
        "issued" => State::Expired,
        "used" => State::InProgress,
        "released" => State::Ended,
        other => {
            return Err(Error::Corrupt {
                what: "web-call token",
                reason: format!("{other:?} is not a state this release knows"),
            });
        }
    };
    Ok(WebCall {
        id: id.to_owned(),
        state,
        expires_at,
        sip_call_id: row.get(2),
        marker: row.get(3),
        call_id: row.get(4),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_is_one_to_sixty_four_of_the_allowed_characters() {
        assert!(check_marker("order-1234:a.b_c").is_ok());
        assert!(check_marker(&"a".repeat(64)).is_ok());
        assert!(check_marker(&"a".repeat(65)).is_err());
        assert!(check_marker("").is_err());
        assert!(check_marker("has space").is_err());
        assert!(check_marker("semi;colon").is_err());
        assert!(check_marker("caf\u{e9}").is_err());
    }

    #[test]
    fn a_caller_name_is_trimmed_and_bounded() {
        assert_eq!(check_caller_name("  Ada  ").as_deref().ok(), Some("Ada"));
        assert!(check_caller_name("   ").is_err());
        assert!(check_caller_name(&"a".repeat(65)).is_err());
        assert!(check_caller_name("a\nb").is_err());
    }

    #[test]
    fn the_defaults_are_the_planned_five_and_twenty_inside_the_bounds() {
        let limits = Limits::default();
        assert_eq!((limits.concurrent, limits.per_minute), (5, 20));
        assert!(CONCURRENT_RANGE.contains(&limits.concurrent));
        assert!(PER_MINUTE_RANGE.contains(&limits.per_minute));
        assert!(TTL_SECS.contains(&DEFAULT_TTL_SECS));
    }

    #[test]
    fn the_header_is_the_one_the_plan_names() {
        assert_eq!(HEADER, "X-Siphon-Web-Call-Token");
    }
}
