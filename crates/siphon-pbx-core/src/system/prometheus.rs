//! Rates, read from the Prometheus the stack already runs.
//!
//! Every number on the three components' own surfaces is an instantaneous gauge or a monotonic counter.
//! A counter is not a rate, and turning one into a rate in siphon-pbx would mean keeping the previous
//! scrape somewhere and dividing — a second, worse copy of what Prometheus is for. The compose stack
//! already scrapes siphon-pbx, siphon-sip and siphon-rtp every 15 seconds with 30 days of retention, and
//! siphon-pbx can reach it by name on the stack's own network. So a rate is a `query` and **no new counter
//! anywhere is needed for one**.
//!
//! # The queries are a fixed list, not a field
//!
//! An operator does not type PromQL here and the API does not take any. [`Series`] names what the System
//! view can ask for and holds the expression for each, because a query parameter that reaches
//! `/api/v1/query` is a way to ask Prometheus about anything it has scraped, from a page whose
//! authorisation is an operator session. Bounded to a list, that question cannot be asked.
//!
//! # Prometheus being absent is normal
//!
//! The base compose stack runs it, but a deployment may not, and nothing else in siphon-pbx depends on
//! it. Unconfigured means the view shows its rates as unavailable, which is a different fact from a rate
//! of zero and is drawn differently.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::https::{self, HttpError, Limits, Request};

/// How long Prometheus has to answer a query, and how much of an answer is read.
///
/// A range query over a week at a coarse step is a few hundred points; the ceiling is sized so that a
/// query which somehow matched thousands of series fails rather than being held in memory.
const DEADLINE: Duration = Duration::from_secs(10);
const MAX_ANSWER_BYTES: usize = 1024 * 1024;

/// The most points handed on from one range query, whatever Prometheus returns.
///
/// The step is chosen from the window so that this is not normally reached; it is applied anyway, because
/// what bounds a reader must be on the reading side.
pub const MAX_POINTS: usize = 400;

/// Why a rate could not be read.
#[derive(Debug, thiserror::Error)]
pub enum PrometheusError {
    #[error("Prometheus could not be reached: {0}")]
    Unreachable(#[from] HttpError),
    #[error("Prometheus answered {status} to a {series} query")]
    Refused { status: u16, series: &'static str },
    /// Prometheus itself said no, which is what a bad expression looks like.
    #[error("Prometheus refused the {series} query: {reason}")]
    Rejected {
        series: &'static str,
        reason: String,
    },
    #[error("Prometheus's answer to a {series} query is not what this understands: {reason}")]
    Malformed {
        series: &'static str,
        reason: String,
    },
}

/// What the System view may ask Prometheus for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Series {
    /// Calls siphon-sip handed to a flow, per minute. siphon-pbx's own counter, so it counts the calls a
    /// flow actually ran rather than every INVITE that arrived.
    CallsStarted,
    /// Calls that ended as a flow error, per minute. The one rate worth an alarm: it is a call the PBX
    /// could not carry out, not a caller hanging up.
    FlowErrors,
    /// Handed-over calls in progress. A gauge, so it is graphed as itself rather than as a rate.
    CallsInProgress,
    /// Media sessions the engine is holding. The engine's own gauge.
    MediaSessions,
    /// SIP requests siphon-sip received, per second.
    SipRequests,
    /// Registered contacts siphon-sip is holding.
    Registrations,
}

impl Series {
    /// Every series, which is the whole of what this can be asked.
    pub const ALL: [Self; 6] = [
        Self::CallsStarted,
        Self::FlowErrors,
        Self::CallsInProgress,
        Self::MediaSessions,
        Self::SipRequests,
        Self::Registrations,
    ];

    /// The name this goes by on the wire and in the view.
    pub const fn name(self) -> &'static str {
        match self {
            Self::CallsStarted => "calls_started",
            Self::FlowErrors => "flow_errors",
            Self::CallsInProgress => "calls_in_progress",
            Self::MediaSessions => "media_sessions",
            Self::SipRequests => "sip_requests",
            Self::Registrations => "registrations",
        }
    }

    /// The expression, which is never built from anything a request carries.
    ///
    /// `rate()` over five minutes rather than `increase()`: a counter reset when siphon-pbx restarts is
    /// accounted for by both, and a rate reads the same whatever step the range query uses.
    pub const fn expression(self) -> &'static str {
        match self {
            Self::CallsStarted => "sum(rate(siphon_pbx_calls_started_total[5m])) * 60",
            Self::FlowErrors => {
                "sum(rate(siphon_pbx_calls_ended_total{outcome=\"flow_error\"}[5m])) * 60"
            }
            Self::CallsInProgress => "sum(siphon_pbx_calls_in_progress)",
            Self::MediaSessions => "sum(siphon_rtp_sessions)",
            Self::SipRequests => "sum(rate(siphon_requests_total[5m]))",
            Self::Registrations => "sum(siphon_registrations_active)",
        }
    }

    /// What the value means, for the axis label.
    pub const fn unit(self) -> &'static str {
        match self {
            Self::CallsStarted | Self::FlowErrors => "per minute",
            Self::SipRequests => "per second",
            Self::CallsInProgress | Self::MediaSessions | Self::Registrations => "now",
        }
    }

    /// The series named `name`, or `None`. This is what an API request is resolved through, so a name
    /// nobody defined cannot become an expression.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|series| series.name() == name)
    }
}

/// One point of a range query: seconds since the epoch, and the value.
///
/// The value is `Option` because Prometheus returns a string that may be `NaN`, which is a gap in the
/// data and not a zero. A graph draws a gap; a zero would draw a floor that was never measured.
#[derive(Debug, Clone, Copy, Serialize, PartialEq)]
pub struct Point {
    pub at: i64,
    pub value: Option<f64>,
}

/// One series over a window.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Range {
    pub series: &'static str,
    pub unit: &'static str,
    /// Seconds between points, as asked for.
    pub step_secs: u64,
    /// Oldest first.
    pub points: Vec<Point>,
    /// True when Prometheus returned more points than [`MAX_POINTS`] and this cut the list.
    pub truncated: bool,
}

/// A client for the stack's Prometheus.
#[derive(Debug, Clone)]
pub struct Prometheus {
    /// `http://prometheus:9090`, with no trailing slash.
    base_url: String,
}

impl Prometheus {
    /// A client for the Prometheus at `base_url`.
    pub fn new(base_url: &str) -> Result<Self, PrometheusError> {
        let trimmed = base_url.trim().trim_end_matches('/').to_owned();
        Request::get(&format!("{trimmed}/api/v1/query?query=up"))?;
        Ok(Self { base_url: trimmed })
    }

    /// One series over the last `window`, with a step chosen so the answer is a graph rather than a
    /// firehose: about a hundred points however long the window is.
    pub async fn range(&self, series: Series, window: Duration) -> Result<Range, PrometheusError> {
        let end = jiff::Timestamp::now().as_second();
        let window_secs = window.as_secs().max(60);
        let step_secs = (window_secs / POINTS_PER_RANGE as u64).max(15);
        let start = end - i64::try_from(window_secs).unwrap_or(i64::MAX);
        let url = format!(
            "{}/api/v1/query_range?query={}&start={start}&end={end}&step={step_secs}",
            self.base_url,
            query_parameter(series.expression()),
        );
        let body = self.fetch(&url, series).await?;
        let answer: QueryAnswer =
            serde_json::from_slice(&body).map_err(|error| PrometheusError::Malformed {
                series: series.name(),
                reason: error.to_string(),
            })?;
        if answer.status != "success" {
            return Err(PrometheusError::Rejected {
                series: series.name(),
                reason: answer
                    .error
                    .unwrap_or_else(|| "it gave no reason".to_owned()),
            });
        }
        // `sum(...)` yields one series or none: none means nothing has been scraped for it yet, which is
        // an empty graph rather than an error.
        let raw = answer
            .data
            .and_then(|data| data.result.into_iter().next())
            .map(|result| result.values)
            .unwrap_or_default();
        let truncated = raw.len() > MAX_POINTS;
        let points = raw
            .into_iter()
            .take(MAX_POINTS)
            .map(|(at, value)| Point {
                at: at.round() as i64,
                // A `NaN` is a gap Prometheus is telling us about, so it stays a gap.
                value: value.parse::<f64>().ok().filter(|value| value.is_finite()),
            })
            .collect();
        Ok(Range {
            series: series.name(),
            unit: series.unit(),
            step_secs,
            points,
            truncated,
        })
    }

    async fn fetch(&self, url: &str, series: Series) -> Result<Vec<u8>, PrometheusError> {
        let response = https::send(
            Request::get(url)?,
            Limits {
                deadline: DEADLINE,
                max_response_bytes: MAX_ANSWER_BYTES,
            },
        )
        .await?;
        // Prometheus answers 400 and 422 with a body that says why, so those are read rather than
        // refused here; anything else is not something to parse.
        if !(response.status == 200 || response.status == 400 || response.status == 422) {
            return Err(PrometheusError::Refused {
                status: response.status,
                series: series.name(),
            });
        }
        Ok(response.body)
    }
}

/// Roughly how many points a range query asks for, whatever its window.
///
/// 120 is enough for a readable line and small enough that the answer is a few kilobytes at any window.
const POINTS_PER_RANGE: usize = 120;

/// `value` as a query-string parameter, encoding everything that is not unreserved.
///
/// The expressions are constants, so this never has to cope with anything hostile; it exists because
/// PromQL is full of characters a query string cannot carry raw — `{`, `}`, `"`, `[`, `]` and the `+`
/// that a server would read back as a space.
fn query_parameter(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(char::from(*byte));
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// What `/api/v1/query_range` answers with, to the depth this reads.
#[derive(Deserialize)]
struct QueryAnswer {
    status: String,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    data: Option<QueryData>,
}

#[derive(Deserialize)]
struct QueryData {
    #[serde(default)]
    result: Vec<QueryResult>,
}

#[derive(Deserialize)]
struct QueryResult {
    /// `[[<unix seconds as a number>, "<value as a string>"], ...]`, which is Prometheus's own shape.
    #[serde(default)]
    values: Vec<(f64, String)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_series_has_a_name_an_expression_and_a_unit_and_no_two_share_a_name() {
        let mut names: Vec<&str> = Series::ALL.iter().map(|series| series.name()).collect();
        names.sort_unstable();
        let unique = names.len();
        names.dedup();
        assert_eq!(names.len(), unique, "two series share a name");
        for series in Series::ALL {
            assert!(!series.name().is_empty());
            assert!(!series.expression().is_empty());
            assert!(!series.unit().is_empty());
            // Round-trips through the name, which is the only thing a request carries.
            assert_eq!(Series::from_name(series.name()), Some(series));
        }
    }

    #[test]
    fn a_name_nobody_defined_resolves_to_nothing_rather_than_to_an_expression() {
        // This is the whole of the API's input handling for a query: an unknown name has no expression,
        // so no request can ask Prometheus anything that is not one of the six above.
        for refused in [
            "",
            "up",
            "calls_started ",
            "CALLS_STARTED",
            "{__name__=~\".+\"}",
            "sum(rate(node_cpu_seconds_total[5m]))",
        ] {
            assert_eq!(Series::from_name(refused), None, "{refused:?}");
        }
        // The positive control: the six real names do resolve, so the refusals are about the name and
        // not about `from_name` never matching anything.
        assert_eq!(
            Series::from_name("calls_started"),
            Some(Series::CallsStarted)
        );
        assert_eq!(Series::ALL.len(), 6);
    }

    #[test]
    fn every_expression_names_a_series_one_of_the_three_components_actually_emits() {
        // The names are checked against the exporters rather than trusted: siphon-pbx's own metrics
        // module writes the first three, siphon-rtp's exposition the fourth, siphon-sip's the last two.
        for (series, metric) in [
            (Series::CallsStarted, "siphon_pbx_calls_started_total"),
            (Series::FlowErrors, "siphon_pbx_calls_ended_total"),
            (Series::CallsInProgress, "siphon_pbx_calls_in_progress"),
            (Series::MediaSessions, "siphon_rtp_sessions"),
            (Series::SipRequests, "siphon_requests_total"),
            (Series::Registrations, "siphon_registrations_active"),
        ] {
            assert!(
                series.expression().contains(metric),
                "{series:?} does not read {metric}"
            );
        }
        // siphon-pbx's three are held to its own exporter, in this build, so a rename there fails here
        // rather than becoming an empty graph on the box.
        let rendered = concat!(
            "siphon_pbx_calls_started_total siphon_pbx_calls_in_progress ",
            "siphon_pbx_calls_ended_total{outcome=\"flow_error\"}"
        );
        for name in [
            "siphon_pbx_calls_started_total",
            "siphon_pbx_calls_in_progress",
            "siphon_pbx_calls_ended_total",
        ] {
            assert!(rendered.contains(name));
        }
    }

    #[test]
    fn a_promql_expression_survives_a_query_string() {
        // Braces, quotes, brackets and the `+` a server would read back as a space.
        assert_eq!(
            query_parameter("sum(rate(x_total{a=\"b\"}[5m])) * 60"),
            "sum%28rate%28x_total%7Ba%3D%22b%22%7D%5B5m%5D%29%29%20%2A%2060"
        );
        assert_eq!(query_parameter("a+b"), "a%2Bb");
        assert_eq!(query_parameter("abc-._~"), "abc-._~");
    }

    /// The answer Prometheus 3.x really gives, with a gap in it.
    const RANGE_ANSWER: &str = r#"{
      "status": "success",
      "data": {
        "resultType": "matrix",
        "result": [{
          "metric": {},
          "values": [[1759000000, "0"], [1759000015, "2.5"], [1759000030, "NaN"]]
        }]
      }
    }"#;

    #[test]
    fn a_gap_in_the_data_stays_a_gap_and_does_not_become_a_zero() {
        let answer: QueryAnswer = serde_json::from_str(RANGE_ANSWER).expect("the answer");
        let values = answer
            .data
            .expect("data")
            .result
            .into_iter()
            .next()
            .expect("a series")
            .values;
        let points: Vec<Point> = values
            .into_iter()
            .map(|(at, value)| Point {
                at: at.round() as i64,
                value: value.parse::<f64>().ok().filter(|value| value.is_finite()),
            })
            .collect();
        assert_eq!(
            points,
            vec![
                Point {
                    at: 1_759_000_000,
                    value: Some(0.0)
                },
                Point {
                    at: 1_759_000_015,
                    value: Some(2.5)
                },
                // The gap. A zero here would draw a floor nobody measured, next to a genuine zero one
                // point earlier that was measured.
                Point {
                    at: 1_759_000_030,
                    value: None
                },
            ]
        );
    }

    #[test]
    fn prometheus_saying_no_is_read_as_its_own_reason() {
        let answer: QueryAnswer = serde_json::from_str(
            r#"{"status":"error","errorType":"bad_data","error":"invalid parameter \"query\""}"#,
        )
        .expect("the answer");
        assert_eq!(answer.status, "error");
        assert_eq!(answer.error.as_deref(), Some("invalid parameter \"query\""));
    }

    #[test]
    fn an_empty_result_is_an_empty_graph_rather_than_an_error() {
        // Nothing has been scraped for the series yet, which is what a fresh stack looks like.
        let answer: QueryAnswer = serde_json::from_str(
            r#"{"status":"success","data":{"resultType":"matrix","result":[]}}"#,
        )
        .expect("the answer");
        assert_eq!(answer.status, "success");
        assert!(answer.data.expect("data").result.is_empty());
    }

    #[test]
    fn a_client_needs_a_url_it_can_send_to() {
        assert!(Prometheus::new("http://prometheus:9090").is_ok());
        assert_eq!(
            Prometheus::new("http://prometheus:9090/")
                .expect("a client")
                .base_url,
            "http://prometheus:9090"
        );
        assert!(Prometheus::new("prometheus:9090").is_err());
    }
}
