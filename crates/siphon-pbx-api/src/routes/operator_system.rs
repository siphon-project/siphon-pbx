//! The System view's endpoints: the live state of siphon-sip, siphon-rtp and siphon-pbx, the three
//! actions an operator may take on them, and the logs each component genuinely has.
//!
//! Everything here takes [`CurrentOperator`], which is the operator address's guard and nothing new. It
//! fails twice for anyone else: the guard begins by requiring the operator site, and a request to an
//! organisation's hostname is answered **404** by that check before any session is looked at, so a
//! tenant's user does not reach these handlers at all. That 404 is byte-identical to the one an
//! unregistered path gives, which is what makes the positive control in each refusal test the only thing
//! that can tell the guard from a route that was never mounted.
//!
//! # Three states, never two
//!
//! Every reading is a [`Reading`]: not configured, unavailable with a reason, or a value. A component
//! siphon-pbx was given no address for is not down, and one that did not answer is not idle. Neither is
//! ever rendered as a zero, because a zero is a measurement and these are the absence of one.
//!
//! # What is machine-wide, and why there is no tenant view of it
//!
//! Every number here is the whole machine's: siphon-sip holds one registrar for every organisation, the
//! engine one session table, siphon-pbx one control connection. There is nothing to narrow to one
//! organisation, so there is no read-only tenant version of this and the guard is the operator's alone.

use std::net::IpAddr;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::instances::{self, Instance};
use siphon_pbx_core::live_calls::LiveCallsSnapshot;
use siphon_pbx_core::migrate::latest_version;
use siphon_pbx_core::operators::SessionOperator;
use siphon_pbx_core::registrations::{self, OperatorTrunkRegistration};
use siphon_pbx_core::system::engine::{EngineState, SHOWN_SERIES};
use siphon_pbx_core::system::prometheus::{Range, Series};
use siphon_pbx_core::system::sip_admin::{
    ADMIN_LOG_NOTE, Ban, Binding, Done, Health, LiveCall, SipAdminError,
};
use siphon_pbx_core::{counts, db, siphon_sip};

use crate::AppState;
use crate::cluster_logs::{self, ClusterLog, LogRequest, PbxDetail, SipDetail, Source};
use crate::cluster_system::{
    self, Acted, Attempt, ClusterDone, Clustered, audited_subject, settle,
};
use crate::error::{ApiError, ApiResult};
use crate::session::{ApiJson, CurrentOperator};

/// The longest window a graph may ask for, in hours.
///
/// A week, which is what the capture and the call log already offer, and well inside Prometheus's 30 days
/// of retention. It is a ceiling rather than a list so the picker can change without the API changing,
/// and it exists because the window is what decides how much Prometheus is asked to read.
const MAX_WINDOW_HOURS: u32 = 24 * 7;

/// One reading of one component, in the only three states it can be in.
///
/// `configured` false means siphon-pbx was given no address for it, so nothing was asked and nothing is
/// missing. `unavailable` carries the reason it could not be read. `value` is present only when it was
/// read. The three are deliberately separate fields rather than an enum with a tag, because a view that
/// forgets to handle one of them then shows an empty panel rather than a plausible zero.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Reading<T> {
    pub configured: bool,
    pub unavailable: Option<String>,
    pub value: Option<T>,
}

impl<T> Reading<T> {
    /// Nothing is configured for this component.
    pub(crate) fn not_configured() -> Self {
        Self {
            configured: false,
            unavailable: None,
            value: None,
        }
    }

    /// It is configured and could not be read.
    pub(crate) fn unavailable(reason: impl std::fmt::Display) -> Self {
        Self {
            configured: true,
            unavailable: Some(reason.to_string()),
            value: None,
        }
    }

    /// It was read.
    pub(crate) fn read(value: T) -> Self {
        Self {
            configured: true,
            unavailable: None,
            value: Some(value),
        }
    }

    /// A `Result` from one of the clients, as a reading of a configured component.
    pub(crate) fn from<E: std::fmt::Display>(result: Result<T, E>) -> Self {
        match result {
            Ok(value) => Self::read(value),
            Err(error) => Self::unavailable(error),
        }
    }
}

/// What siphon-sip says about itself.
#[derive(Debug, Clone, Serialize)]
pub struct SipSystem {
    /// Liveness and uptime. Always 200 while the process is alive, so this says only that it is running.
    pub health: Reading<Health>,
    /// Whether siphon-sip is refusing new work. Read from `/admin/ready`'s own 503.
    pub draining: Reading<bool>,
    /// siphon-sip's curated snapshot, passed through exactly as it arrived.
    ///
    /// **Its nulls are the point.** A subsystem this deployment does not run serialises as `null` rather
    /// than as a zero — upstream has tests named for that — so it is handed on as JSON rather than parsed
    /// into a struct whose defaults would replace every one of them with the zero it exists to avoid.
    pub metrics: Reading<serde_json::Value>,
}

/// What the media engine says about itself, and what it has no way of saying.
#[derive(Debug, Clone, Serialize)]
pub struct MediaSystem {
    pub state: Reading<EngineState>,
    /// The series the view draws, with the label each goes under. A name absent from
    /// [`EngineState::series`] has no value, which the view shows as no data rather than as zero.
    pub shown: Vec<ShownSeries>,
    /// Stated rather than implied: the engine exposes no packet counters and no media-window gauge at all,
    /// so those tiles have no source and the view says so instead of drawing a zero.
    pub no_packet_counters: bool,
    /// Stated for the same reason: the engine has no log surface of any kind, only stdout.
    pub no_log_surface: bool,
}

/// One series the media panel draws.
#[derive(Debug, Clone, Serialize)]
pub struct ShownSeries {
    pub name: &'static str,
    pub label: &'static str,
}

/// What siphon-pbx says about itself, read in-process rather than over a socket.
#[derive(Debug, Clone, Serialize)]
pub struct PbxSystem {
    pub release: &'static str,
    /// The schema this build expects.
    pub schema_version: i32,
    /// Every siphon-pbx running against this database. Unavailable rather than empty when the registry
    /// could not be read: an empty list would say nothing is running, which cannot be true of the process
    /// answering the request.
    pub instances: Reading<Vec<Instance>>,
    /// What is in the database. Unavailable rather than zeros when it could not be counted.
    pub counts: Reading<counts::Counts>,
    /// What the live adapter is doing. Always present: it is this process's own memory.
    pub live_calls: LiveCallsSnapshot,
    /// The Postgres server this process's connections are on, which is where its writes go, as that server
    /// sees itself. With a host list and `target_session_attrs=read-write` it is the primary of the moment,
    /// so after a failover it names the promoted one. Unavailable when the server could not be asked.
    pub database: Reading<db::Server>,
    /// How many times this process has retried a statement on a fresh connection since it started: each a
    /// failover it met (a server refusing writes) or a connection it lost.
    pub database_retries: u64,
}

/// siphon-sip's log across the cluster, and what kind of log it is.
#[derive(Debug, Clone, Serialize)]
pub struct SipLog {
    #[serde(flatten)]
    pub log: ClusterLog<SipDetail>,
    /// What this log is and is not, so nothing has to imply it: two bounded rings in siphon-sip's own
    /// memory, emptied by a restart. It is not scrollback.
    pub note: &'static str,
    /// How many records siphon-sip is configured to retain across both rings, so the view can say what the
    /// ceiling is rather than guessing. Not the page size.
    pub capacity: usize,
}

/// siphon-pbx's own log across the cluster.
#[derive(Debug, Clone, Serialize)]
pub struct PbxLog {
    #[serde(flatten)]
    pub log: ClusterLog<PbxDetail>,
}

/// Which levels siphon-pbx's own log may be filtered to on the way out.
#[derive(Debug, Clone, Deserialize)]
pub struct LogQuery {
    /// `error` / `warn` / `info` / `debug` / `trace`. Absent means every level the process's own `RUST_LOG`
    /// admitted. An unrecognised value admits everything rather than nothing, which is the same rounding
    /// siphon-sip makes and the safe direction: the other way silently shows an empty log.
    #[serde(default)]
    pub level: Option<String>,
    /// Only this node's lines. Absent, every node's, merged.
    #[serde(default)]
    pub node: Option<String>,
    /// The `older` cursor of a page already read: the page before it.
    #[serde(default)]
    pub before: Option<String>,
    /// The `newest` cursor of a page already read: what is new since. Empty is "since nothing".
    #[serde(default)]
    pub after: Option<String>,
}

impl LogQuery {
    fn request(&self) -> Result<LogRequest, ApiError> {
        LogRequest::parse(
            self.level.as_deref(),
            self.node.as_deref(),
            self.before.as_deref(),
            self.after.as_deref(),
        )
    }
}

/// How far back a graph looks.
#[derive(Debug, Clone, Deserialize)]
pub struct WindowQuery {
    #[serde(default = "default_window_hours")]
    pub hours: u32,
}

fn default_window_hours() -> u32 {
    1
}

/// Which registration to drop.
///
/// The address of record travels in a body rather than in the path. It holds `sip:` and `@`, and it can
/// hold a port; a path segment would work, but it would mean every hop between the browser and here
/// agreeing about `%2F`, and a body has no such question. siphon-pbx percent-encodes it on the way to
/// siphon-sip, where the encoding is settled.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DropRegistration {
    pub aor: String,
    /// The node that holds the binding, as the list labelled it. Absent means every node is asked and each
    /// says whether the binding was its own.
    #[serde(default)]
    pub node: Option<String>,
}

/// Which call to end. The SIP Call-ID, in a body for the same reason.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HangUpCall {
    pub call_id: String,
    /// The node that carries the call, as the list labelled it. Absent means every node is asked and the one
    /// that carries it ends it.
    #[serde(default)]
    pub node: Option<String>,
}

/// What siphon-sip says about itself: liveness, drain and its curated snapshot.
pub async fn sip(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<SipSystem>> {
    let Some(admin) = &state.sip_admin else {
        return Ok(Json(SipSystem {
            health: Reading::not_configured(),
            draining: Reading::not_configured(),
            metrics: Reading::not_configured(),
        }));
    };
    // Asked one after another rather than concurrently: the hop is loopback and three sequential requests
    // are a few milliseconds, while three at once against a siphon-sip that is struggling is three
    // connections it has to find capacity for.
    Ok(Json(SipSystem {
        health: Reading::from(admin.health().await),
        draining: Reading::from(admin.is_draining().await),
        metrics: Reading::from(admin.metrics().await),
    }))
}

/// What the media engine says about itself.
pub async fn media(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<MediaSystem>> {
    let shown = SHOWN_SERIES
        .iter()
        .map(|(name, label)| ShownSeries { name, label })
        .collect();
    let Some(engine) = &state.media_engine else {
        return Ok(Json(MediaSystem {
            state: Reading::not_configured(),
            shown,
            no_packet_counters: true,
            no_log_surface: true,
        }));
    };
    Ok(Json(MediaSystem {
        state: Reading::from(engine.state().await),
        shown,
        no_packet_counters: true,
        no_log_surface: true,
    }))
}

/// What siphon-pbx says about itself.
pub async fn pbx(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<PbxSystem>> {
    Ok(Json(PbxSystem {
        release: state.release,
        schema_version: latest_version(),
        // Not `?`-propagated: a registry that cannot be read is one panel saying so, not a System view
        // that fails whole. The existing `/operator/system` endpoint keeps its own behaviour.
        instances: Reading::from(instances::live(&state.database).await),
        counts: Reading::from(counts::system(&state.database).await),
        live_calls: state.live_calls.snapshot(),
        database: Reading::from(state.database.server().await),
        database_retries: state.database.retries(),
    }))
}

/// One page of siphon-sip's retained log, from every node of the cluster merged by time.
///
/// Takes the same `level` as [`pbx_log`], and for the same reason: siphon-pbx renders `retain_level: info`,
/// so this log holds the ordinary lines of a call as well as its warnings, and without a filter a busy node's
/// warnings would sit under them. The filter is passed to each siphon-sip rather than applied here, so each
/// node's page is its newest records that match. `node`, `before` and `after` are described on
/// [`crate::cluster_logs`].
pub async fn sip_log(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<LogQuery>,
) -> ApiResult<Json<SipLog>> {
    let request = query.request()?;
    let level = request.level.as_deref();
    let log = cluster_logs::gather(&state, Source::Sip, &request, |before| {
        cluster_logs::local_sip(&state, level, before)
    })
    .await;
    Ok(Json(SipLog {
        log,
        note: ADMIN_LOG_NOTE,
        capacity: siphon_sip::ADMIN_LOG_WARN_RING + siphon_sip::ADMIN_LOG_RETAIN_RING,
    }))
}

/// siphon-pbx's own log ring, from every node of the cluster merged by time.
pub async fn pbx_log(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<LogQuery>,
) -> ApiResult<Json<PbxLog>> {
    let request = query.request()?;
    let level = request.level.as_deref();
    let log = cluster_logs::gather(&state, Source::Pbx, &request, |before| {
        std::future::ready(cluster_logs::local_pbx(&state, level, before))
    })
    .await;
    Ok(Json(PbxLog { log }))
}

/// The sources every node's siphon-sip is currently holding banned, each row naming its node.
pub async fn bans(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Clustered<Ban>>> {
    Ok(Json(cluster_system::bans(&state).await))
}

/// Lift one ban on every node.
///
/// A ban is held by the siphon-sip that saw the failures, so lifting it on this node alone would leave the
/// source blocked on the others while the console said it was lifted. It goes to every node and the answer
/// says, per node, whether it took.
pub async fn unban(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(address): Path<String>,
) -> ApiResult<Json<ClusterDone>> {
    // Parsed here as well as by siphon-sip, so a value that is not an address is refused by siphon-pbx
    // with its own message rather than becoming siphon-sip's 400 wrapped in ours.
    let address: IpAddr = address.trim().parse().map_err(|_| {
        ApiError::invalid(
            "that is not an IP address. A ban is held against one address, never a range",
        )
    })?;
    tracing::info!(
        operator = %operator.operator_id,
        %address,
        "an operator is lifting a ban on every node's siphon-sip"
    );
    let acted = cluster_system::lift(&state, address).await;
    let done = Done::Unbanned {
        ip: address.to_string(),
    };
    let answered = answer(acted, done)?;
    recorded(
        &state,
        &operator,
        "sip.ban.lifted",
        &audited_subject(&address.to_string(), &answered.nodes),
    )
    .await;
    Ok(Json(answered))
}

/// Every registered binding every node's siphon-sip holds, each row naming its node.
pub async fn registrations(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Clustered<Binding>>> {
    Ok(Json(cluster_system::registrations(&state).await))
}

/// Every trunk's outbound registration at every live node, for every organisation.
///
/// Read from the database rather than asked of the nodes: each node's `registration_sync` wrote what its
/// siphon-sip reported, so this needs no fan-out and a node that is down does not make it fail. A node that
/// stopped beating takes its reports with it.
pub async fn trunk_registrations(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Reading<Vec<OperatorTrunkRegistration>>>> {
    Ok(Json(Reading::from(
        registrations::list_trunks_for_operator(&state.database).await,
    )))
}

/// Remove every contact of one address of record, on the node that holds it.
///
/// Nothing is sent to the phone: it finds out at its next REGISTER, which is the whole of what siphon-sip's
/// route does and is worth the view saying.
pub async fn drop_registration(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<DropRegistration>,
) -> ApiResult<Json<ClusterDone>> {
    let aor = body.aor.trim();
    if aor.is_empty() {
        return Err(ApiError::invalid("name the address of record to drop"));
    }
    tracing::info!(
        operator = %operator.operator_id,
        %aor,
        node = body.node.as_deref().unwrap_or("every node"),
        "an operator is dropping a registration on siphon-sip"
    );
    let acted = cluster_system::drop_registration(&state, aor, body.node.as_deref()).await;
    let done = Done::RegistrationDropped {
        aor: aor.to_owned(),
    };
    let answered = answer(acted, done)?;
    recorded(
        &state,
        &operator,
        "sip.registration.dropped",
        &audited_subject(aor, &answered.nodes),
    )
    .await;
    Ok(Json(answered))
}

/// The live calls every node's siphon-sip is carrying, each with its branches and its node.
pub async fn calls(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Clustered<LiveCall>>> {
    Ok(Json(cluster_system::calls(&state).await))
}

/// End one live call, on the node that carries it.
///
/// Goes to the node the list named. A node that cannot be reached is reported as that and never as an
/// ended call: the answer is an error naming the node when nothing was ended.
pub async fn hang_up(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<HangUpCall>,
) -> ApiResult<Json<ClusterDone>> {
    let call_id = body.call_id.trim();
    if call_id.is_empty() {
        return Err(ApiError::invalid("name the call to end by its Call-ID"));
    }
    tracing::info!(
        operator = %operator.operator_id,
        %call_id,
        node = body.node.as_deref().unwrap_or("every node"),
        "an operator is ending a live call on siphon-sip"
    );
    let acted = cluster_system::hang_up(&state, call_id, body.node.as_deref()).await;
    let done = Done::CallEnded {
        call_id: call_id.to_owned(),
    };
    let answered = answer(acted, done)?;
    recorded(
        &state,
        &operator,
        "sip.call.ended",
        &audited_subject(call_id, &answered.nodes),
    )
    .await;
    Ok(Json(answered))
}

/// An action's per-node results as the request's answer.
///
/// A request that only this node took part in answers exactly as it did before there was a cluster: the
/// refusal is siphon-sip's own, with its own status and code. With more than one node the results are settled
/// ([`cluster_system::settle`]): success if any node took it, and otherwise an error that names every node.
fn answer(acted: Acted, done: Done) -> Result<ClusterDone, ApiError> {
    if let ([_], Some(attempt)) = (acted.results.as_slice(), &acted.local) {
        return match attempt {
            Attempt::Done => Ok(ClusterDone {
                done,
                nodes: acted.results,
            }),
            Attempt::NotConfigured => Err(not_configured()),
            Attempt::Refused(error) => Err(refusal(error)),
        };
    }
    settle(done, acted.results)
}

/// One series over a window, for a graph.
pub async fn series(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Path(name): Path<String>,
    Query(window): Query<WindowQuery>,
) -> ApiResult<Json<Reading<Range>>> {
    // The name is resolved to one of a fixed list, which is the whole of the input handling: nothing a
    // request carries ever reaches Prometheus as an expression, so this endpoint cannot be used to ask it
    // about anything else it has scraped.
    let series = Series::from_name(&name).ok_or_else(|| {
        ApiError::invalid(format!(
            "no series is called {name:?}; the ones there are: {}",
            Series::ALL
                .iter()
                .map(|series| series.name())
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    if window.hours == 0 || window.hours > MAX_WINDOW_HOURS {
        return Err(ApiError::invalid(format!(
            "a graph looks back between 1 and {MAX_WINDOW_HOURS} hours"
        )));
    }
    let Some(prometheus) = &state.prometheus else {
        return Ok(Json(Reading::not_configured()));
    };
    Ok(Json(Reading::from(
        prometheus
            .range(series, Duration::from_secs(u64::from(window.hours) * 3_600))
            .await,
    )))
}

/// Write one of the three actions into the operator audit log, after siphon-sip has carried it out.
///
/// Ordering is deliberate and its consequence is stated rather than hidden: siphon-sip acts first, so the
/// entry describes something that has already happened. A failure to write therefore leaves the change made
/// and unrecorded, which is worth an `error!` and is not worth failing a request the operator has already
/// seen succeed — the alternative, writing first, would leave an entry for a change siphon-sip then refused.
async fn recorded(
    state: &AppState,
    operator: &SessionOperator,
    action: &'static str,
    subject: &str,
) {
    if let Err(error) =
        siphon_pbx_core::audit::record_stack_change(&state.database, operator, action, subject)
            .await
    {
        tracing::error!(
            %error,
            action,
            subject,
            operator = %operator.operator_id,
            "an operator changed the running stack and it could not be written to the audit log"
        );
    }
}

/// The refusal for an action on a node with no admin client.
///
/// An action is not a reading: an operator pressed a button, so this answers with a refusal they can act
/// on rather than with a panel that says nothing is configured.
fn not_configured() -> ApiError {
    ApiError::new(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        "sip_admin_not_configured",
        "this siphon-pbx is not configured to reach siphon-sip's admin API, so it cannot change \
         anything on siphon-sip",
    )
}

/// One of siphon-sip's refusals, as an API error that keeps its own reason and its own status.
///
/// siphon-sip's codes are carried through rather than flattened, because each says a different thing an
/// operator can act on: 404 is a target that is not there any more, 409 is a call that ended between the
/// list and the button, and 501 is a node with no B2BUA, which is a deployment fact and not a mistake.
fn refusal(error: &SipAdminError) -> ApiError {
    let status = match error {
        SipAdminError::Refused { status, .. } => match status {
            404 => axum::http::StatusCode::NOT_FOUND,
            409 => axum::http::StatusCode::CONFLICT,
            400 => axum::http::StatusCode::BAD_REQUEST,
            501 => axum::http::StatusCode::NOT_IMPLEMENTED,
            _ => axum::http::StatusCode::BAD_GATEWAY,
        },
        // A token siphon-sip refuses, or a siphon-sip that did not answer, is this deployment's problem
        // rather than the operator's request being wrong.
        SipAdminError::Unauthorized | SipAdminError::Unreachable(_) => {
            axum::http::StatusCode::BAD_GATEWAY
        }
        // Both are siphon-sip saying a feature siphon-pbx always renders is not configured on the process
        // that answered, which is this deployment's disagreement with itself rather than a bad request.
        SipAdminError::LogTailOff { .. }
        | SipAdminError::AutoBanOff { .. }
        | SipAdminError::Malformed { .. } => axum::http::StatusCode::BAD_GATEWAY,
        // None can reach this function today: the System view reads siphon-sip and ends live calls, and
        // nothing it offers refreshes a provisioning source, flushes the credential cache or ends an app
        // session (the credential sync does that). Mapped rather
        // than left to a catch-all so that exposing either here later cannot answer something misleading
        // by default. Each is this deployment's own disagreement with siphon-sip, which is what 502 says.
        SipAdminError::NothingToRefresh { .. }
        | SipAdminError::SourceUnreadable { .. }
        | SipAdminError::NoCredentialCache { .. }
        | SipAdminError::NoAppListener { .. } => axum::http::StatusCode::BAD_GATEWAY,
    };
    let code = match error {
        SipAdminError::Refused { status: 404, .. } => "not_found",
        SipAdminError::Refused { status: 409, .. } => "gone",
        SipAdminError::Unauthorized => "sip_admin_token_refused",
        _ => "sip_admin",
    };
    ApiError::new(status, code, error.to_string())
}
