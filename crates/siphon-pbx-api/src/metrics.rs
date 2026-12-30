//! Prometheus metrics, on a listener of their own.
//!
//! Kept on a separate address from the API so the numbers are not on the public side of the system:
//! the compose stack gives Prometheus a network path to it and publishes nothing to the host. The
//! text format is small and stable enough to write by hand, so this adds no dependency. The same
//! listener answers the container health check and the TLS proxy's certificate gate
//! (`certificates.rs`).
//!
//! Counters come from the HTTP layer as requests are served; gauges are read from the database when
//! a scrape asks, which is a handful of counts.

use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use siphon_pbx_core::retention::Kind;
use siphon_pbx_core::retention_sweep::Swept;
use siphon_pbx_core::storage::{self, Measured as StorageMeasured};
use siphon_pbx_core::{TenantId, counts, instances};

use crate::AppState;

/// What the process has done since it started.
#[derive(Debug, Default)]
pub struct Metrics {
    requests_total: AtomicU64,
    responses_2xx: AtomicU64,
    responses_3xx: AtomicU64,
    responses_4xx: AtomicU64,
    responses_5xx: AtomicU64,
    request_micros: AtomicU64,
    sign_ins_total: AtomicU64,
    sign_ins_refused: AtomicU64,
    flows_published: AtomicU64,
    simulations_total: AtomicU64,
    mcp_rate_limited: AtomicU64,
    websocket_origin_refused: AtomicU64,
    captured_total: AtomicU64,
    capture_refused: AtomicU64,
    capture_filtered: AtomicU64,
    capture_dropped: AtomicU64,
    capture_stored: AtomicU64,
    capture_store_failures: AtomicU64,
    /// Rows deleted by the retention sweep, one counter per [`Kind::ALL`] entry in that order.
    retention_deleted: [AtomicU64; Kind::ALL.len()],
}

impl Metrics {
    fn record(&self, status: StatusCode, elapsed_micros: u64) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.request_micros
            .fetch_add(elapsed_micros, Ordering::Relaxed);
        let bucket = match status.as_u16() {
            200..=299 => &self.responses_2xx,
            300..=399 => &self.responses_3xx,
            400..=499 => &self.responses_4xx,
            _ => &self.responses_5xx,
        };
        bucket.fetch_add(1, Ordering::Relaxed);
    }

    /// A sign-in was attempted; `accepted` says whether it worked.
    pub fn sign_in(&self, accepted: bool) {
        self.sign_ins_total.fetch_add(1, Ordering::Relaxed);
        if !accepted {
            self.sign_ins_refused.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A flow version was published.
    pub fn flow_published(&self) {
        self.flows_published.fetch_add(1, Ordering::Relaxed);
    }

    /// A call was simulated.
    pub fn simulated(&self) {
        self.simulations_total.fetch_add(1, Ordering::Relaxed);
    }

    /// An MCP request was refused because its token had sent its limit.
    pub fn mcp_rate_limited(&self) {
        self.mcp_rate_limited.fetch_add(1, Ordering::Relaxed);
    }

    /// A WebSocket upgrade was refused because its Origin is not one its organisation lists.
    pub fn websocket_origin_refused(&self) {
        self.websocket_origin_refused
            .fetch_add(1, Ordering::Relaxed);
    }

    /// A HEP packet arrived; `kept` says whether it was one this can file under a call.
    pub fn captured(&self, kept: bool) {
        self.captured_total.fetch_add(1, Ordering::Relaxed);
        if !kept {
            self.capture_refused.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// A HEP packet arrived and was understood, and is deliberately not stored: a keepalive, which
    /// nothing reads. Counted apart from a refusal, which is a packet this could make nothing of.
    pub fn capture_filtered(&self) {
        self.captured_total.fetch_add(1, Ordering::Relaxed);
        self.capture_filtered.fetch_add(1, Ordering::Relaxed);
    }

    /// A captured packet was thrown away because the writer was behind.
    pub fn capture_dropped(&self) {
        self.capture_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Captured packets were written.
    pub fn capture_stored(&self, packets: u64) {
        self.capture_stored.fetch_add(packets, Ordering::Relaxed);
    }

    /// A retention sweep this process ran as the leader finished; each step adds the rows it deleted to its
    /// kind. A step that deleted nothing adds nothing.
    pub fn retention_deleted(&self, steps: &[Swept]) {
        for step in steps {
            if let Some(index) = Kind::ALL.iter().position(|kind| *kind == step.kind) {
                self.retention_deleted[index].fetch_add(step.rows, Ordering::Relaxed);
            }
        }
    }

    /// A batch of captured packets could not be written.
    pub fn capture_store_failed(&self) {
        self.capture_store_failures.fetch_add(1, Ordering::Relaxed);
    }
}

fn metric(out: &mut String, name: &str, kind: &str, help: &str, value: impl std::fmt::Display) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
    let _ = writeln!(out, "{name} {value}");
}

/// Everything this process can say about itself, in the Prometheus text format.
pub async fn render(state: &AppState) -> String {
    let metrics = &state.metrics;
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "# HELP siphon_pbx_build_info The running release.");
    let _ = writeln!(out, "# TYPE siphon_pbx_build_info gauge");
    let _ = writeln!(
        out,
        "siphon_pbx_build_info{{release=\"{}\"}} 1",
        state.release
    );

    // First, and from the pool itself rather than a query, so a scrape still says how full the pool is while
    // every connection is held, which is exactly when it is wanted.
    database_pool_metrics(&mut out, state.database.pool_status());

    let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
    metric(
        &mut out,
        "siphon_pbx_http_requests_total",
        "counter",
        "HTTP requests served.",
        load(&metrics.requests_total),
    );
    for (class, counter) in [
        ("2xx", &metrics.responses_2xx),
        ("3xx", &metrics.responses_3xx),
        ("4xx", &metrics.responses_4xx),
        ("5xx", &metrics.responses_5xx),
    ] {
        if class == "2xx" {
            let _ = writeln!(
                out,
                "# HELP siphon_pbx_http_responses_total HTTP responses by status class."
            );
            let _ = writeln!(out, "# TYPE siphon_pbx_http_responses_total counter");
        }
        let _ = writeln!(
            out,
            "siphon_pbx_http_responses_total{{class=\"{class}\"}} {}",
            load(counter)
        );
    }
    metric(
        &mut out,
        "siphon_pbx_http_request_seconds_total",
        "counter",
        "Time spent serving HTTP requests.",
        format!("{:.6}", load(&metrics.request_micros) as f64 / 1_000_000.0),
    );
    metric(
        &mut out,
        "siphon_pbx_sign_ins_total",
        "counter",
        "Sign-in attempts.",
        load(&metrics.sign_ins_total),
    );
    metric(
        &mut out,
        "siphon_pbx_sign_ins_refused_total",
        "counter",
        "Sign-in attempts refused.",
        load(&metrics.sign_ins_refused),
    );
    metric(
        &mut out,
        "siphon_pbx_flow_versions_published_total",
        "counter",
        "Flow versions published.",
        load(&metrics.flows_published),
    );
    metric(
        &mut out,
        "siphon_pbx_simulations_total",
        "counter",
        "Calls run through the simulator.",
        load(&metrics.simulations_total),
    );
    metric(
        &mut out,
        "siphon_pbx_mcp_rate_limited_total",
        "counter",
        "MCP requests refused because their API token had sent its limit.",
        load(&metrics.mcp_rate_limited),
    );

    metric(
        &mut out,
        "siphon_pbx_websocket_origin_refused_total",
        "counter",
        "WebSocket upgrades on /sip refused because their Origin is not one the organisation lists.",
        load(&metrics.websocket_origin_refused),
    );

    metric(
        &mut out,
        "siphon_pbx_capture_packets_total",
        "counter",
        "HEP packets received.",
        load(&metrics.captured_total),
    );
    metric(
        &mut out,
        "siphon_pbx_capture_refused_total",
        "counter",
        "HEP packets that were not readable or named no call.",
        load(&metrics.capture_refused),
    );
    metric(
        &mut out,
        "siphon_pbx_capture_filtered_total",
        "counter",
        "Captured packets not stored because they are keepalives.",
        load(&metrics.capture_filtered),
    );
    metric(
        &mut out,
        "siphon_pbx_capture_dropped_total",
        "counter",
        "Captured packets thrown away because the writer was behind.",
        load(&metrics.capture_dropped),
    );
    metric(
        &mut out,
        "siphon_pbx_capture_stored_total",
        "counter",
        "Captured packets written to the database.",
        load(&metrics.capture_stored),
    );
    metric(
        &mut out,
        "siphon_pbx_capture_store_failures_total",
        "counter",
        "Batches of captured packets that could not be written.",
        load(&metrics.capture_store_failures),
    );

    match counts::system(&state.database).await {
        Ok(counts) => {
            metric(
                &mut out,
                "siphon_pbx_database_up",
                "gauge",
                "Whether the database answered the last scrape.",
                1,
            );
            metric(
                &mut out,
                "siphon_pbx_extensions",
                "gauge",
                "Configured extensions.",
                counts.extensions,
            );
            metric(
                &mut out,
                "siphon_pbx_flows",
                "gauge",
                "Configured flows.",
                counts.flows,
            );
            metric(
                &mut out,
                "siphon_pbx_flows_live",
                "gauge",
                "Flows with a live version.",
                counts.flows_live,
            );
            metric(
                &mut out,
                "siphon_pbx_flow_numbers",
                "gauge",
                "Numbers that lead to a flow.",
                counts.flow_numbers,
            );
            metric(
                &mut out,
                "siphon_pbx_queues",
                "gauge",
                "Configured queues.",
                counts.queues,
            );
            metric(
                &mut out,
                "siphon_pbx_prompts",
                "gauge",
                "Prompts in the announcement library.",
                counts.prompts,
            );
            metric(
                &mut out,
                "siphon_pbx_schedules",
                "gauge",
                "Configured schedules.",
                counts.schedules,
            );
            metric(
                &mut out,
                "siphon_pbx_mailboxes",
                "gauge",
                "Configured mailboxes.",
                counts.mailboxes,
            );
            metric(
                &mut out,
                "siphon_pbx_sessions_active",
                "gauge",
                "Sign-ins that have not expired.",
                counts.sessions,
            );
            metric(
                &mut out,
                "siphon_pbx_schema_version",
                "gauge",
                "The database schema this release is at.",
                counts.schema_version,
            );
        }
        Err(error) => {
            tracing::warn!(%error, "metrics could not read the database");
            metric(
                &mut out,
                "siphon_pbx_database_up",
                "gauge",
                "Whether the database answered the last scrape.",
                0,
            );
        }
    }

    let mut leads = false;
    match instances::live(&state.database).await {
        Ok(running) => {
            leads = running
                .iter()
                .any(|instance| instance.leader && instance.node_id == state.node.as_str());
            metric(
                &mut out,
                "siphon_pbx_instances_running",
                "gauge",
                "siphon-pbx processes running against this database. More than one during a rolling upgrade, or when several nodes share it.",
                running.len(),
            );
            metric(
                &mut out,
                "siphon_pbx_leaders",
                "gauge",
                "Live siphon-pbx processes holding the leader lease, which runs the deployment-wide sweeps. One when healthy; zero means nothing is expiring recordings or captures.",
                running.iter().filter(|instance| instance.leader).count(),
            );
        }
        Err(error) => tracing::warn!(%error, "metrics could not read the instance registry"),
    }

    match siphon_pbx_core::recording_upload::counts(&state.database).await {
        Ok(counts) => {
            metric(
                &mut out,
                "siphon_pbx_recording_uploads_due",
                "gauge",
                "Recorded calls whose upload to the organisation's receiver is waiting to be sent or tried again. Stays above zero while a receiver is down.",
                counts.due,
            );
            metric(
                &mut out,
                "siphon_pbx_recording_uploads_awaiting_recordings",
                "gauge",
                "Recorded calls whose upload is waiting for the call's audio to be imported.",
                counts.awaiting_recordings,
            );
            metric(
                &mut out,
                "siphon_pbx_recording_uploads_dead",
                "gauge",
                "Recorded calls whose upload was given up. They are kept and can be sent again from the console; alert when this is above zero.",
                counts.dead,
            );
        }
        Err(error) => {
            tracing::warn!(%error, "metrics could not read the recording upload outbox");
        }
    }

    cdr_freeze_metrics(&mut out, state).await;
    cdr_delivery_metrics(&mut out, state).await;

    retention_deleted_metrics(&mut out, metrics);
    // Only the leader reports what is stored, so a deployment of several nodes reports it once: every node
    // answers a scrape, and the snapshot is the deployment's, not the node's.
    if leads {
        match stored_snapshot(state).await {
            Ok(Some(snapshot)) => stored_bytes_metrics(&mut out, &snapshot.entries),
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "metrics could not read the storage snapshot"),
        }
    }

    live_call_metrics(&mut out, &state.live_calls.snapshot());
    out
}

async fn stored_snapshot(
    state: &AppState,
) -> siphon_pbx_core::error::Result<Option<storage::Snapshot>> {
    let connection = state.database.get().await?;
    storage::load(&*connection).await
}

/// The rows the retention sweep has deleted since this process started, per kind. Rendered whether or not
/// this process is the leader, so a graph shows zero rather than a gap; only the leader's moves.
async fn cdr_freeze_metrics(out: &mut String, state: &AppState) {
    match siphon_pbx_core::cdr_freeze::depth(&state.database).await {
        Ok(depth) => {
            metric(
                out,
                "siphon_pbx_cdr_freeze_queue",
                "gauge",
                "Calls whose call detail record is waiting to be frozen, the settle window after a call included.",
                depth.queued,
            );
            metric(
                out,
                "siphon_pbx_cdr_freeze_due",
                "gauge",
                "Calls whose call detail record should have been frozen by now. Stays above zero when the freeze is failing or behind; alert on it.",
                depth.due,
            );
        }
        Err(error) => tracing::warn!(%error, "metrics could not read the CDR freeze queue"),
    }
    let frozen = siphon_pbx_core::cdr_freeze::counters();
    metric(
        out,
        "siphon_pbx_cdr_frozen_total",
        "counter",
        "Call detail records this process froze.",
        frozen.frozen,
    );
    metric(
        out,
        "siphon_pbx_cdr_dropped_total",
        "counter",
        "Queue entries this process dropped because their call was no longer in the history, so no record exists for them.",
        frozen.dropped,
    );
    metric(
        out,
        "siphon_pbx_cdr_freeze_failures_total",
        "counter",
        "Attempts to freeze a call detail record that failed and were put back for a later try.",
        frozen.failed,
    );
}

/// The CDR delivery outbox by state, and what this process delivered and gave up.
async fn cdr_delivery_metrics(out: &mut String, state: &AppState) {
    match siphon_pbx_core::cdr_webhook::counts(&state.database).await {
        Ok(counts) => labelled(
            out,
            "siphon_pbx_cdr_deliveries",
            "gauge",
            "Call detail record deliveries in the outbox, by state: due (waiting or being retried), delivered (not yet pruned) and dead (given up, kept for a resend; alert when above zero).",
            "state",
            [
                ("due", counts.due),
                ("delivered", counts.delivered),
                ("dead", counts.dead),
            ]
            .into_iter()
            .map(|(name, count)| (name, u64::try_from(count).unwrap_or(0))),
        ),
        Err(error) => tracing::warn!(%error, "metrics could not read the CDR delivery outbox"),
    }
    let delivery = siphon_pbx_core::cdr_webhook::counters();
    metric(
        out,
        "siphon_pbx_cdr_delivered_total",
        "counter",
        "Call detail records this process delivered to a receiver.",
        delivery.delivered,
    );
    metric(
        out,
        "siphon_pbx_cdr_delivery_dead_total",
        "counter",
        "Call detail record deliveries this process gave up on: the most attempts made, or found unsendable.",
        delivery.dead,
    );
    metric(
        out,
        "siphon_pbx_cdr_delivery_retries_total",
        "counter",
        "Call detail record delivery attempts that failed and were put back for another.",
        delivery.retried,
    );
}

fn retention_deleted_metrics(out: &mut String, metrics: &Metrics) {
    labelled(
        out,
        "siphon_pbx_retention_deleted_total",
        "counter",
        "Rows deleted by the retention sweep since this process started, by kind. Only the leader sweeps.",
        "kind",
        Kind::ALL
            .iter()
            .zip(&metrics.retention_deleted)
            .map(|(kind, counter)| (kind.as_str(), counter.load(Ordering::Relaxed))),
    );
}

/// Bytes stored per kind and organisation, from the leader's last measurement. Captured SIP, and the audit
/// rows of changes to the system itself, belong to no organisation and carry `organisation="deployment"`: a
/// fixed word, which an organisation's id (a UUID) can never be.
fn stored_bytes_metrics(out: &mut String, entries: &[StorageMeasured]) {
    let _ = writeln!(
        out,
        "# HELP siphon_pbx_stored_bytes Bytes stored, by kind and organisation, as the leader last measured them. Captured SIP and system audit rows are the organisation \"deployment\"."
    );
    let _ = writeln!(out, "# TYPE siphon_pbx_stored_bytes gauge");
    for entry in entries {
        let organisation = entry.tenant.as_ref().map_or("deployment", TenantId::as_str);
        let _ = writeln!(
            out,
            "siphon_pbx_stored_bytes{{kind=\"{}\",organisation=\"{organisation}\"}} {}",
            entry.kind.as_str(),
            entry.bytes
        );
    }
}

/// A metric with one label, one line per label value.
fn labelled<V: std::fmt::Display>(
    out: &mut String,
    name: &str,
    kind: &str,
    help: &str,
    label: &str,
    values: impl Iterator<Item = (V, u64)>,
) {
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {kind}");
    for (value, count) in values {
        let _ = writeln!(out, "{name}{{{label}=\"{value}\"}} {count}");
    }
}

/// How full the database pool is. Every call's flow is looked up through it.
fn database_pool_metrics(out: &mut String, status: siphon_pbx_core::db::PoolStatus) {
    metric(
        out,
        "siphon_pbx_database_pool_connections",
        "gauge",
        "How many database connections the pool holds at most.",
        status.size,
    );
    metric(
        out,
        "siphon_pbx_database_pool_in_use",
        "gauge",
        "Database connections borrowed now.",
        status.in_use,
    );
    metric(
        out,
        "siphon_pbx_database_pool_idle",
        "gauge",
        "Database connections open and not borrowed.",
        status.idle,
    );
    metric(
        out,
        "siphon_pbx_database_pool_waiting",
        "gauge",
        "Callers waiting for a database connection.",
        status.waiting,
    );
    metric(
        out,
        "siphon_pbx_database_slow_acquires_total",
        "counter",
        "Database connections that took longer than half a second to get.",
        status.slow_acquires,
    );
}

/// What the live adapter is doing. Rendered whether or not this process takes live calls, so a graph
/// shows zero rather than a gap.
fn live_call_metrics(out: &mut String, live: &siphon_pbx_core::live_calls::LiveCallsSnapshot) {
    metric(
        out,
        "siphon_pbx_live_calls_configured",
        "gauge",
        "Whether this process takes calls from siphon-sip's control plane.",
        u8::from(live.configured),
    );
    metric(
        out,
        "siphon_pbx_control_connected",
        "gauge",
        "Whether siphon-sip's control plane answered the last time it was asked.",
        u8::from(live.connected),
    );
    metric(
        out,
        "siphon_pbx_control_connect_failures_total",
        "counter",
        "Failed attempts to connect to siphon-sip's control plane.",
        live.connect_failures,
    );
    metric(
        out,
        "siphon_pbx_calls_started_total",
        "counter",
        "Calls siphon-sip handed over.",
        live.started,
    );
    metric(
        out,
        "siphon_pbx_calls_in_progress",
        "gauge",
        "Handed-over calls not over yet.",
        live.in_progress,
    );
    labelled(
        out,
        "siphon_pbx_calls_ended_total",
        "counter",
        "Handed-over calls that are over, by how they ended.",
        "outcome",
        live.ended.iter().map(|(outcome, count)| (*outcome, *count)),
    );
    labelled(
        out,
        "siphon_pbx_web_calls_refused_total",
        "counter",
        "Calls presenting a web-call token that were refused or dropped, by reason.",
        "reason",
        live.web_refused
            .iter()
            .map(|(reason, count)| (*reason, *count)),
    );
    metric(
        out,
        "siphon_pbx_web_calls_reconciled_total",
        "counter",
        "Web-call tokens this node released as lost because no live call answered to them.",
        live.web_reconciled,
    );
    labelled(
        out,
        "siphon_pbx_translation_seconds_total",
        "counter",
        "Seconds of translated calls this process has counted, by organisation id, as each translated stretch closed.",
        "organisation",
        live.translation_seconds
            .iter()
            .map(|(organisation, seconds)| (organisation.as_str(), *seconds)),
    );
    metric(
        out,
        "siphon_pbx_processes_sharing_node_id",
        "gauge",
        "Other running processes that have shared this one's SIPHON_PBX_NODE_ID for longer than a rolling upgrade takes to drain; 0 when none.",
        live.processes_sharing_node_id,
    );
    labelled(
        out,
        "siphon_pbx_call_final_responses_total",
        "counter",
        "Final responses siphon-pbx sent to handed-over calls, by code.",
        "code",
        live.responses
            .iter()
            .map(|(code, count)| (code.as_str(), *count)),
    );
    labelled(
        out,
        "siphon_pbx_flow_steps_unsupported_total",
        "counter",
        "Flow steps the connected siphon-sip could not carry out, by command.",
        "command",
        live.unsupported
            .iter()
            .map(|(command, count)| (*command, *count)),
    );
}

async fn serve(State(state): State<AppState>) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        render(&state).await,
    )
        .into_response()
}

async fn healthy() -> &'static str {
    "ok\n"
}

/// The internal listener: `/metrics` for Prometheus, `/healthz` for a container check, and
/// `/tls/allowed` for the TLS proxy to ask before it issues a certificate (`certificates.rs`), and
/// `/ws/allowed` for it to ask before it lets a browser's WebSocket upgrade through (`websocket_gate.rs`),
/// and, when the shared token is configured, siphon-sip's `/internal` routes (`internal_router`). None of it
/// is published or proxied.
///
/// In single-organisation mode there is no hostname to allow a certificate for, so `/tls/allowed` is not
/// mounted and answers 404 as any unknown route does; `/ws/allowed` is, since the proxy in front of that
/// mode's organisation gates its upgrades the same way.
pub fn router(state: AppState) -> Router {
    let router = Router::new()
        .route("/metrics", get(serve))
        .route("/healthz", get(healthy))
        .route("/ws/allowed", get(crate::websocket_gate::allowed));
    let router = if state.single_organisation.is_some() {
        router
    } else {
        router.route("/tls/allowed", get(crate::certificates::allowed))
    };
    // siphon-sip's routes, here and on no other listener. Mounted only when the shared token is configured.
    let router = if state.registration_token.is_some() {
        router.merge(crate::internal_router())
    } else {
        router
    };
    router
        .fallback(|| async { StatusCode::NOT_FOUND })
        .with_state(state)
}

/// Count every request served by the API.
pub(crate) async fn count_request(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let response = next.run(request).await;
    let micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    state.metrics.record(response.status(), micros);
    response
}

#[cfg(test)]
mod tests {
    use siphon_pbx_core::storage::Kind as StorageKind;

    use super::*;

    #[test]
    fn counters_land_in_the_right_bucket() {
        let metrics = Metrics::default();
        metrics.record(StatusCode::OK, 1_500);
        metrics.record(StatusCode::NOT_FOUND, 500);
        metrics.record(StatusCode::INTERNAL_SERVER_ERROR, 2_000);
        metrics.sign_in(true);
        metrics.sign_in(false);
        assert_eq!(metrics.requests_total.load(Ordering::Relaxed), 3);
        assert_eq!(metrics.responses_2xx.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.responses_4xx.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.responses_5xx.load(Ordering::Relaxed), 1);
        assert_eq!(metrics.request_micros.load(Ordering::Relaxed), 4_000);
        assert_eq!(metrics.sign_ins_total.load(Ordering::Relaxed), 2);
        assert_eq!(metrics.sign_ins_refused.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn refused_mcp_requests_are_counted() {
        let metrics = Metrics::default();
        metrics.mcp_rate_limited();
        metrics.mcp_rate_limited();
        assert_eq!(metrics.mcp_rate_limited.load(Ordering::Relaxed), 2);
    }

    fn swept(kind: Kind, rows: u64) -> Swept {
        Swept {
            kind,
            rows,
            bytes: rows * 1_000,
        }
    }

    fn deleted_lines(metrics: &Metrics) -> Vec<String> {
        let mut out = String::new();
        retention_deleted_metrics(&mut out, metrics);
        out.lines()
            .filter(|line| line.starts_with("siphon_pbx_retention_deleted_total{"))
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_sweep_adds_exactly_the_rows_it_deleted_to_each_kind() {
        let metrics = Metrics::default();
        // The positive control: every kind is rendered, at zero, before anything was deleted.
        let before = deleted_lines(&metrics);
        assert_eq!(before.len(), Kind::ALL.len(), "{before:?}");
        assert!(before.iter().all(|line| line.ends_with(" 0")), "{before:?}");

        metrics.retention_deleted(&[
            swept(Kind::Recordings, 3),
            swept(Kind::CallHistory, 40),
            swept(Kind::Recordings, 2),
        ]);
        let after = deleted_lines(&metrics);
        assert!(
            after.contains(&"siphon_pbx_retention_deleted_total{kind=\"recordings\"} 5".to_owned()),
            "{after:?}"
        );
        assert!(
            after.contains(
                &"siphon_pbx_retention_deleted_total{kind=\"call_history\"} 40".to_owned()
            ),
            "{after:?}"
        );
        assert!(
            after.contains(&"siphon_pbx_retention_deleted_total{kind=\"audit_log\"} 0".to_owned()),
            "{after:?}"
        );

        // A sweep that deleted nothing leaves every counter where it was.
        metrics.retention_deleted(&[swept(Kind::Recordings, 0), swept(Kind::AuditLog, 0)]);
        metrics.retention_deleted(&[]);
        assert_eq!(deleted_lines(&metrics), after);
    }

    #[test]
    fn stored_bytes_are_labelled_by_kind_and_organisation_and_the_traces_by_the_deployment() {
        let entry = |tenant: Option<&str>, kind, bytes| StorageMeasured {
            tenant: tenant.map(|tenant| TenantId::new(tenant.to_owned())),
            kind,
            bytes,
            rows: 1,
            oldest_at: None,
        };
        let mut out = String::new();
        stored_bytes_metrics(
            &mut out,
            &[
                entry(Some("tenant-a"), StorageKind::Recordings, 111),
                entry(Some("tenant-b"), StorageKind::Recordings, 222),
                entry(None, StorageKind::SipTraces, 333),
            ],
        );
        for line in [
            "# TYPE siphon_pbx_stored_bytes gauge",
            "siphon_pbx_stored_bytes{kind=\"recordings\",organisation=\"tenant-a\"} 111",
            "siphon_pbx_stored_bytes{kind=\"recordings\",organisation=\"tenant-b\"} 222",
            "siphon_pbx_stored_bytes{kind=\"sip_traces\",organisation=\"deployment\"} 333",
        ] {
            assert!(
                out.lines().any(|candidate| candidate == line),
                "missing {line:?} in\n{out}"
            );
        }
    }

    #[test]
    fn a_metric_is_rendered_with_its_help_and_type() {
        let mut out = String::new();
        metric(
            &mut out,
            "siphon_pbx_flows",
            "gauge",
            "Configured flows.",
            3,
        );
        assert_eq!(
            out,
            "# HELP siphon_pbx_flows Configured flows.\n# TYPE siphon_pbx_flows gauge\nsiphon_pbx_flows 3\n"
        );
    }

    #[test]
    fn live_call_numbers_are_rendered_with_their_labels() {
        use siphon_pbx_core::live_calls::{CallOutcome, LiveCalls};
        let live = LiveCalls::default();
        live.set_configured();
        live.set_connected(true);
        live.call_started();
        live.call_ended(CallOutcome::FlowError, Some(500), &["answer"]);
        // A dropped call, which answered nothing: the series an operator reads to see whether the SIP
        // port is being swept, and the one that must not also show up among the responses.
        live.call_started();
        live.call_ended(CallOutcome::Dropped, None, &[]);
        let mut out = String::new();
        live_call_metrics(&mut out, &live.snapshot());
        for line in [
            "siphon_pbx_live_calls_configured 1",
            "siphon_pbx_control_connected 1",
            "siphon_pbx_calls_started_total 2",
            "siphon_pbx_calls_in_progress 0",
            "# TYPE siphon_pbx_calls_ended_total counter",
            "siphon_pbx_calls_ended_total{outcome=\"flow_error\"} 1",
            "siphon_pbx_calls_ended_total{outcome=\"dropped\"} 1",
            "siphon_pbx_calls_ended_total{outcome=\"hung_up\"} 0",
            "siphon_pbx_call_final_responses_total{code=\"500\"} 1",
            "siphon_pbx_call_final_responses_total{code=\"404\"} 0",
            "siphon_pbx_call_final_responses_total{code=\"other\"} 0",
            "siphon_pbx_flow_steps_unsupported_total{command=\"answer\"} 1",
        ] {
            assert!(
                out.lines().any(|candidate| candidate == line),
                "missing {line:?} in\n{out}"
            );
        }
    }

    #[test]
    fn refused_web_calls_are_counted_by_reason_beside_a_zero_for_every_other() {
        use siphon_pbx_core::live_calls::{LiveCalls, WebCallRefusal};
        let live = LiveCalls::default();
        live.web_call_refused(WebCallRefusal::Expired);
        live.web_call_refused(WebCallRefusal::Expired);
        live.web_call_refused(WebCallRefusal::OverLimit);
        let mut out = String::new();
        live_call_metrics(&mut out, &live.snapshot());
        for line in [
            "# TYPE siphon_pbx_web_calls_refused_total counter",
            "siphon_pbx_web_calls_refused_total{reason=\"expired\"} 2",
            "siphon_pbx_web_calls_refused_total{reason=\"over_limit\"} 1",
            "siphon_pbx_web_calls_refused_total{reason=\"used\"} 0",
            "siphon_pbx_web_calls_refused_total{reason=\"unknown\"} 0",
        ] {
            assert!(
                out.lines().any(|candidate| candidate == line),
                "missing {line:?} in\n{out}"
            );
        }
    }

    #[test]
    fn reconciled_web_calls_are_counted_and_zero_before_any_is() {
        use siphon_pbx_core::live_calls::LiveCalls;
        let live = LiveCalls::default();
        let mut out = String::new();
        live_call_metrics(&mut out, &live.snapshot());
        assert!(
            out.lines()
                .any(|line| line == "siphon_pbx_web_calls_reconciled_total 0")
        );
        live.web_calls_reconciled(2);
        live.web_calls_reconciled(1);
        live.set_processes_sharing_node_id(2);
        let mut out = String::new();
        live_call_metrics(&mut out, &live.snapshot());
        assert!(
            out.lines()
                .any(|line| line == "siphon_pbx_web_calls_reconciled_total 3"),
            "{out}"
        );
        assert!(
            out.lines()
                .any(|line| line == "siphon_pbx_processes_sharing_node_id 2"),
            "{out}"
        );
    }

    #[test]
    fn translated_seconds_are_a_counter_per_organisation_and_declared_before_any_is_counted() {
        use siphon_pbx_core::live_calls::LiveCalls;
        let live = LiveCalls::default();
        let mut out = String::new();
        live_call_metrics(&mut out, &live.snapshot());
        assert!(
            out.lines()
                .any(|line| line == "# TYPE siphon_pbx_translation_seconds_total counter"),
            "{out}"
        );
        assert!(
            !out.contains("siphon_pbx_translation_seconds_total{"),
            "no organisation has had a call translated, so none has a series"
        );
        live.translated("00000000-0000-4000-8000-000000000001", 40);
        live.translated("00000000-0000-4000-8000-000000000002", 5);
        live.translated("00000000-0000-4000-8000-000000000001", 20);
        let mut out = String::new();
        live_call_metrics(&mut out, &live.snapshot());
        for line in [
            "siphon_pbx_translation_seconds_total{organisation=\"00000000-0000-4000-8000-000000000001\"} 60",
            "siphon_pbx_translation_seconds_total{organisation=\"00000000-0000-4000-8000-000000000002\"} 5",
        ] {
            assert!(
                out.lines().any(|candidate| candidate == line),
                "missing {line:?} in\n{out}"
            );
        }
    }

    #[test]
    fn the_database_pool_is_told_by_how_full_it_is_and_how_often_it_was_slow() {
        let mut out = String::new();
        database_pool_metrics(
            &mut out,
            siphon_pbx_core::db::PoolStatus {
                size: 16,
                in_use: 16,
                idle: 0,
                waiting: 6,
                slow_acquires: 5,
            },
        );
        for line in [
            "# TYPE siphon_pbx_database_pool_connections gauge",
            "siphon_pbx_database_pool_connections 16",
            "siphon_pbx_database_pool_in_use 16",
            "siphon_pbx_database_pool_idle 0",
            "siphon_pbx_database_pool_waiting 6",
            "# TYPE siphon_pbx_database_slow_acquires_total counter",
            "siphon_pbx_database_slow_acquires_total 5",
        ] {
            assert!(
                out.lines().any(|candidate| candidate == line),
                "{line} missing from:\n{out}"
            );
        }
    }
}
