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
use siphon_pbx_core::{counts, instances};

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
    captured_total: AtomicU64,
    capture_refused: AtomicU64,
    capture_filtered: AtomicU64,
    capture_dropped: AtomicU64,
    capture_stored: AtomicU64,
    capture_store_failures: AtomicU64,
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

    match instances::live(&state.database).await {
        Ok(running) => {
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

    live_call_metrics(&mut out, &state.live_calls.snapshot());
    out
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
/// `/tls/allowed` for the TLS proxy to ask before it issues a certificate (`certificates.rs`). None of
/// it is published or proxied.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/metrics", get(serve))
        .route("/healthz", get(healthy))
        .route("/tls/allowed", get(crate::certificates::allowed))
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
}
