//! What siphon-rtp says about itself, which is less than the other two and is not padded out.
//!
//! The media engine serves exactly three things over HTTP, on the address `--metrics-addr` names:
//! `GET /metrics` (Prometheus text), `GET /healthz` and `GET /readyz`. There is no admin API, no per-call
//! listing and **no log surface at all** — its per-call detail is a control verb on the JSON channel
//! siphon-sip owns, and its logs go to stdout and nowhere else. Anything else on that listener is a 404,
//! including any non-GET.
//!
//! Two consequences the System view has to state rather than paper over:
//!
//!   * **There are no packet counters and no media port-window gauge.** Packets exist per call, in the
//!     CDR, and nowhere in the exposition. The closest series are `siphon_rtp_ws_tee_frames_sent_total`
//!     and `..._dropped_total`, which count audio frames handed to a WebSocket tee and are zero on a node
//!     with no bot attached — so reading them as "packets relayed" would be wrong twice over. A packets
//!     tile therefore has no source and must say so.
//!   * **An absent series is not a zero.** `siphon_rtp_cpu_permille` is emitted only once a sample exists,
//!     deliberately, so that the gauge never reports a misleading 0 on a fresh start or a platform with no
//!     `/proc/stat`. That is why [`EngineState::series`] is a map and not a struct of numbers: a key that
//!     is not there reads as absent everywhere downstream, by construction.
//!
//! The exposition carries no labels at all — every sample is a bare `name value` — which is what makes
//! the parser below three lines rather than a Prometheus text parser.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::https::{self, HttpError, Limits, Request};

/// How long the engine has to answer, and how much is read.
///
/// Loopback in the same namespace, so an answer is immediate or the engine is in trouble. The ceiling is
/// generous against 24 series of a dozen bytes each and still bounds a listener that answers with
/// something else entirely.
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_ANSWER_BYTES: usize = 256 * 1024;

/// The most series kept from one scrape, whatever the engine sends.
///
/// It emits 24 at v0.9.1 and each is a fixed name from its own source, so this is headroom for a future
/// release rather than a limit anyone expects to reach. It exists because the map is built from text the
/// reader does not control.
const MAX_SERIES: usize = 256;

/// The longest series name kept, in bytes. Every real one is well under this.
const MAX_SERIES_NAME: usize = 200;

/// Why siphon-rtp could not be read.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("the media engine could not be reached: {0}")]
    Unreachable(#[from] HttpError),
    #[error("the media engine answered {status} to {path}")]
    Refused { status: u16, path: &'static str },
}

/// What the media engine reports about itself at one moment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EngineState {
    /// `/healthz` answered. It is **always** 200 while the process is alive and never reflects drain, so
    /// this says only that the engine is running.
    pub alive: bool,
    /// `/readyz` answered 200. False when it answered 503, which is the one thing that endpoint says.
    pub ready: bool,
    /// Whether the engine is refusing new sessions. Read from `/readyz`'s 503 rather than from the
    /// `siphon_rtp_draining` gauge, so it holds even when the scrape failed.
    pub draining: bool,
    /// Every series the engine emitted, by name. **A name that is absent is absent, not zero**: see the
    /// module documentation for why that distinction is the engine's own design and not a nicety.
    pub series: BTreeMap<String, u64>,
}

impl EngineState {
    /// One series, or `None` when the engine did not emit it.
    pub fn series(&self, name: &str) -> Option<u64> {
        self.series.get(name).copied()
    }
}

/// A client for one media engine's metrics listener.
#[derive(Debug, Clone)]
pub struct Engine {
    /// `http://127.0.0.1:9091`, with no trailing slash.
    base_url: String,
}

impl Engine {
    /// A client for the engine whose metrics listener is at `base_url`.
    pub fn new(base_url: &str) -> Result<Self, EngineError> {
        let trimmed = base_url.trim().trim_end_matches('/').to_owned();
        Request::get(&format!("{trimmed}/metrics"))?;
        Ok(Self { base_url: trimmed })
    }

    /// Read the engine's health, readiness and every series it emits.
    ///
    /// Readiness is asked first and its 503 is a normal answer. A failed scrape does not make the whole
    /// read fail: an engine that is up but whose exposition could not be read is a different fact from an
    /// engine that is down, and both are worth showing.
    pub async fn state(&self) -> Result<EngineState, EngineError> {
        let alive = self.status_of("/healthz").await? == 200;
        let ready = self.status_of("/readyz").await?;
        let scrape = self.fetch("/metrics").await?;
        let series = if scrape.status == 200 {
            parse_exposition(&String::from_utf8_lossy(&scrape.body))
        } else {
            BTreeMap::new()
        };
        Ok(EngineState {
            alive,
            ready: ready == 200,
            // 503 is the engine saying it is draining, in as many words: its body is `draining\n`.
            draining: ready == 503,
            series,
        })
    }

    async fn status_of(&self, path: &'static str) -> Result<u16, EngineError> {
        Ok(self.fetch(path).await?.status)
    }

    async fn fetch(&self, path: &'static str) -> Result<https::Response, EngineError> {
        let request = Request::get(&format!("{}{path}", self.base_url))?;
        Ok(https::send(
            request,
            Limits {
                deadline: DEADLINE,
                max_response_bytes: MAX_ANSWER_BYTES,
            },
        )
        .await?)
    }
}

/// Every `name value` sample in a Prometheus text exposition that carries no labels.
///
/// Three things are deliberate. Comment lines (`# HELP`, `# TYPE`) are skipped rather than read, because
/// the type is not information this needs and the help text is prose. A sample whose name carries labels
/// (`name{label="x"} 1`) is **dropped rather than guessed at**: the engine emits none today, and a future
/// one that does would change what its numbers mean, so silently collapsing the label away would report a
/// single series that is really several. And a value that is not a number is dropped, since the alternative
/// is inventing a zero for it.
///
/// Values are read through `f64` and rounded, because the exposition format is floating point: the engine
/// writes integers today, and `1.0` or `1e3` from a later one still arrive as the numbers they are.
fn parse_exposition(body: &str) -> BTreeMap<String, u64> {
    let mut series = BTreeMap::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim();
        if name.len() > MAX_SERIES_NAME || name.contains('{') {
            continue;
        }
        let Ok(value) = value.trim().parse::<f64>() else {
            continue;
        };
        if !value.is_finite() || value < 0.0 {
            continue;
        }
        if series.len() >= MAX_SERIES && !series.contains_key(name) {
            continue;
        }
        series.insert(name.to_owned(), value.round() as u64);
    }
    series
}

/// The series the System view shows, in the order it shows them, with the label it shows them under.
///
/// Held here rather than in the view so that the two cannot disagree about a name, and so that a rename
/// upstream shows up as one absent tile rather than as a zero. Everything the engine emits and this does
/// not name is still carried in [`EngineState::series`]; this is the curated set, not the whole of it.
pub const SHOWN_SERIES: [(&str, &str); 10] = [
    ("siphon_rtp_sessions", "Media sessions"),
    ("siphon_rtp_max_sessions", "Session ceiling"),
    ("siphon_rtp_transcode_sessions", "Transcoding"),
    ("siphon_rtp_conference_rooms", "Conference rooms"),
    ("siphon_rtp_conference_participants", "Participants"),
    ("siphon_rtp_load_permille", "Load"),
    ("siphon_rtp_cpu_permille", "CPU"),
    ("siphon_rtp_offers_total", "Offers"),
    ("siphon_rtp_answers_total", "Answers"),
    ("siphon_rtp_control_errors_total", "Control errors"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The exposition siphon-rtp 0.9.1 really writes, trimmed to a few series, including the shape of its
    /// comment lines. Captured from the engine's own renderer rather than written from the documentation.
    const EXPOSITION: &str = "\
# HELP siphon_rtp_sessions Active media sessions.
# TYPE siphon_rtp_sessions gauge
siphon_rtp_sessions 3
# HELP siphon_rtp_max_sessions Advertised session ceiling; 0 means unlimited.
# TYPE siphon_rtp_max_sessions gauge
siphon_rtp_max_sessions 0
# HELP siphon_rtp_offers_total Offers handled.
# TYPE siphon_rtp_offers_total counter
siphon_rtp_offers_total 128
# HELP siphon_rtp_draining Whether this node is draining.
# TYPE siphon_rtp_draining gauge
siphon_rtp_draining 0
";

    #[test]
    fn every_sample_is_read_and_the_comment_lines_are_not() {
        let series = parse_exposition(EXPOSITION);
        assert_eq!(series.get("siphon_rtp_sessions"), Some(&3));
        assert_eq!(series.get("siphon_rtp_offers_total"), Some(&128));
        // Zero is a real number here and is kept: the ceiling being 0 means unlimited, which is not the
        // same as the engine not reporting a ceiling.
        assert_eq!(series.get("siphon_rtp_max_sessions"), Some(&0));
        assert_eq!(series.get("siphon_rtp_draining"), Some(&0));
        assert_eq!(series.len(), 4, "a comment line was read as a sample");
    }

    #[test]
    fn a_series_the_engine_did_not_emit_is_absent_and_never_a_zero() {
        let state = EngineState {
            alive: true,
            ready: true,
            draining: false,
            series: parse_exposition(EXPOSITION),
        };
        // The engine emits CPU only once it has a sample, so that the gauge never reports a misleading 0.
        // Reading it as `None` is what carries that intent through to the view.
        assert_eq!(state.series("siphon_rtp_cpu_permille"), None);
        // The positive control beside it: a series that IS emitted reads as its value, so the `None`
        // above is the series being absent and not the lookup being broken.
        assert_eq!(state.series("siphon_rtp_sessions"), Some(3));
        // And a zero that is emitted reads as zero, so "absent" and "zero" are two different answers
        // from the same map.
        assert_eq!(state.series("siphon_rtp_draining"), Some(0));
    }

    #[test]
    fn the_engine_reports_no_packet_counter_and_no_media_window_so_neither_can_be_shown() {
        let series = parse_exposition(EXPOSITION);
        // Recorded as a test rather than as a comment, because the tempting mistake is to reach for the
        // WS-tee frame counters and call them packets: they count audio frames handed to a bot's
        // WebSocket, so they are zero on every ordinary call.
        for absent in [
            "siphon_rtp_packets_total",
            "siphon_rtp_packets_relayed_total",
            "siphon_rtp_packets_dropped_total",
            "siphon_rtp_ports_in_use",
            "siphon_rtp_port_min",
            "siphon_rtp_port_max",
        ] {
            assert!(!series.contains_key(absent));
        }
        // None of the names the view shows is one of those, so no tile is wired to a series that does
        // not exist.
        for (name, _) in SHOWN_SERIES {
            assert!(name.starts_with("siphon_rtp_"), "{name}");
            assert!(!name.contains("packet"), "{name} reads as a packet counter");
            assert!(!name.contains("port"), "{name} reads as a port gauge");
        }
    }

    #[test]
    fn a_labelled_sample_is_dropped_rather_than_collapsed_onto_its_name() {
        // The engine emits none today. One that did would mean several series under one name, and adding
        // them together or keeping the last would both report a number nobody can interpret.
        let series = parse_exposition(
            "siphon_rtp_sessions{node=\"a\"} 2\nsiphon_rtp_sessions{node=\"b\"} 5\nsiphon_rtp_sessions 7\n",
        );
        assert_eq!(series.get("siphon_rtp_sessions"), Some(&7));
        assert_eq!(series.len(), 1);
    }

    #[test]
    fn nothing_that_is_not_a_number_becomes_one() {
        let series =
            parse_exposition("a NaN\nb +Inf\nc -1\nd notanumber\ne\nf 1.0\ng 1e3\nh 2.6\n\n   \n");
        assert_eq!(series.get("a"), None);
        assert_eq!(series.get("b"), None);
        // A negative value is dropped rather than wrapped into an enormous unsigned one.
        assert_eq!(series.get("c"), None);
        assert_eq!(series.get("d"), None);
        assert_eq!(series.get("e"), None);
        // Floating-point spellings of integers are what the format actually allows, so they are read.
        assert_eq!(series.get("f"), Some(&1));
        assert_eq!(series.get("g"), Some(&1_000));
        assert_eq!(series.get("h"), Some(&3));
    }

    #[test]
    fn the_series_map_is_bounded_against_a_listener_answering_with_something_else() {
        let mut body = String::new();
        for index in 0..MAX_SERIES + 50 {
            body.push_str(&format!("series{index} 1\n"));
        }
        // Plus one name far too long to be a real series.
        body.push_str(&format!("{} 1\n", "x".repeat(MAX_SERIES_NAME + 1)));
        let series = parse_exposition(&body);
        assert_eq!(series.len(), MAX_SERIES);
        assert!(!series.keys().any(|name| name.len() > MAX_SERIES_NAME));
    }

    /// siphon-rtp's own exposition, captured off a running stack rather than written here.
    ///
    /// A fixture somebody typed only proves this parser agrees with itself. What this one is worth is the
    /// properties in the test below: 24 label-free series, none of them a packet counter, and the CPU gauge
    /// absent because the engine withholds it until it has a sample. Re-captured by running
    /// `deploy/e2e/telephony.sh` and reading the engine's metrics address from inside the stack's namespace.
    const CAPTURED: &str = include_str!("../../tests/fixtures/siphon_rtp_metrics.txt");

    #[test]
    fn the_engines_own_exposition_parses_to_the_series_it_really_emits() {
        let series = parse_exposition(CAPTURED);
        assert_eq!(
            series.len(),
            24,
            "siphon-rtp emitted {:?}",
            series.keys().collect::<Vec<_>>()
        );
        // Every name the view shows is in what the engine really sent, so no tile is wired to a series that
        // does not exist. This capture carries all 24 of them, `siphon_rtp_cpu_permille` included: the engine
        // withholds that one only until it has sampled, which on a stack that has been up a moment it has.
        // So what this arm proves is that the names are right, and the absent-series case is proven
        // separately against a synthetic scrape above. Asserting the CPU gauge absent *here* was the first
        // thing tried and it was wrong, which is what this comment exists to stop being reintroduced.
        for (name, _) in SHOWN_SERIES {
            assert!(series.contains_key(name), "{name} was not emitted");
        }
        // Nothing packet-shaped or port-shaped is in it, so no tile can be wired to one.
        assert!(
            !series
                .keys()
                .any(|name| name.contains("packet") || name.contains("port")),
            "{:?}",
            series.keys().collect::<Vec<_>>()
        );
        // Label-free, which is what lets the parser be three lines rather than a text-format parser.
        assert!(!series.keys().any(|name| name.contains('{')));
        // And a real gauge reads as its number, so the absences above are absences.
        assert!(series.contains_key("siphon_rtp_sessions"));
        assert_eq!(series.get("siphon_rtp_draining"), Some(&0));
    }

    #[test]
    fn a_client_needs_a_url_it_can_send_to() {
        assert!(Engine::new("http://127.0.0.1:9091").is_ok());
        assert_eq!(
            Engine::new("http://127.0.0.1:9091/")
                .expect("a client")
                .base_url,
            "http://127.0.0.1:9091"
        );
        assert!(Engine::new("127.0.0.1:9091").is_err());
    }
}
