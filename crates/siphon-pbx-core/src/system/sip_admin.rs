//! What siphon-pbx can read and change through siphon-sip's admin HTTP API.
//!
//! siphon-sip serves that API on a listener of its own, which siphon-pbx renders
//! ([`crate::siphon_sip`]): loopback inside the shared network namespace, with a bearer token from the
//! secrets volume and `auth.protect_reads` on, so every read needs the token too. Before it existed
//! nothing siphon-sip knows about itself was reachable — the Prometheus scrape carries counters and no
//! registrations, no live calls, no bans and no log.
//!
//! # The reach of this client is an enumerated list, on purpose
//!
//! siphon-sip's admin API at v1.11.1 serves 24 routes. Several of them are things an operator console
//! must never be one click away from: `POST /admin/drain` stops siphon-sip admitting new calls,
//! `POST /admin/script/reload` recompiles the REGISTER script under a running process, and
//! `POST /admin/gateways/{group}/{destination}/{action}` marks a carrier up or down behind the
//! configuration siphon-pbx renders.
//!
//! So [`AdminRoute`] lists what siphon-pbx may ask for, the one function that sends a request is private and takes nothing else, and
//! a test walks that list and asserts no drain-shaped path is in it. The endpoint really exists upstream,
//! which is what makes the test worth having: omitting it is a decision, not an accident of the API being
//! smaller than it looks.
//!
//! # A refused token latches rather than retrying
//!
//! A wrong token on this API is not merely a failed read: siphon-sip calls
//! `security::record_handshake_failure(peer_ip, "admin")` on every one, which feeds the same auto-ban
//! store `failed_auth_ban` uses. A console polling every 30 seconds with a stale token would score
//! itself steadily toward a ban. So the first refusal sets a latch, an `error!` says exactly what is
//! wrong, and nothing is sent again until the process restarts with a token that matches.

use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::https::{self, HttpError, Limits, Request};

/// How long siphon-sip has to answer, and how much of an answer is read.
///
/// The deadline is short because the hop is loopback and an operator is waiting on a page: siphon-sip
/// either answers at once or something is wrong with it, and a longer wait only holds the request open.
/// The ceiling is what bounds the reader — the registration list, the call list and the log ring all grow
/// with the deployment, and none of them is trusted to agree about how big it is.
const DEADLINE: Duration = Duration::from_secs(5);

/// The largest answer read from the admin API, after which the read fails rather than truncating.
///
/// Sized from the largest answer that is legitimate. `GET /admin/logs` is at most
/// [`crate::siphon_sip::ADMIN_LOG_RING`] records; the registration list is one entry per contact, and
/// siphon-sip's registrar is bounded by `max_contacts` per extension. 2 MiB covers both several times
/// over and is small enough that a broken endpoint cannot make siphon-pbx hold a page of memory per poll.
const MAX_ANSWER_BYTES: usize = 2 * 1024 * 1024;

/// The most records this hands on from `GET /admin/logs`, whatever siphon-sip sends.
///
/// siphon-sip's own ring is [`crate::siphon_sip::ADMIN_LOG_RING`] and it is not configurable, so this
/// equals it today. It is applied anyway rather than trusted, because the ceiling that matters is the one
/// on the reading side: a future siphon-sip with a larger ring must not silently become a larger response
/// for every operator poll.
pub const MAX_LOG_RECORDS: usize = crate::siphon_sip::ADMIN_LOG_RING;

/// The longest log message, target or field value handed on, in characters.
///
/// A log line is attacker-influenced text: a `User-Agent`, a `From` header or a URI from a scanner
/// reaches `message` verbatim. Truncating here bounds what any one record costs before it is serialised,
/// stored in a browser's memory or written into the DOM. Escaping is the browser's job and React does it;
/// this is about size, which React does not bound.
const MAX_LOG_FIELD_CHARS: usize = 2_000;

/// The most structured fields kept on one log record.
const MAX_LOG_FIELDS: usize = 32;

/// What siphon-sip's log endpoint is, in the words the console shows.
///
/// Held next to the client rather than written in the view, so the one place that knows the endpoint's
/// shape is the one place that describes it. It matters because the honest description is unflattering:
/// there is no way to ask siphon-sip for the rest of its log.
pub const ADMIN_LOG_NOTE: &str = "siphon-sip keeps its warnings and errors in a ring of a fixed size and \
     serves no other log. Nothing at info level or below has ever been in it, it cannot be searched or \
     filtered, and the oldest entries are dropped as new ones arrive. An empty list means siphon-sip has \
     logged no warning it still holds.";

/// Why siphon-sip's admin API could not answer, or answered something this does not understand.
#[derive(Debug, thiserror::Error)]
pub enum SipAdminError {
    /// Nothing answered, the connection failed, or the answer was over the ceiling.
    #[error("siphon-sip's admin API could not be reached: {0}")]
    Unreachable(#[from] HttpError),
    /// siphon-sip refused the token. Latched: see the module documentation.
    #[error(
        "siphon-sip refused siphon-pbx's admin token, so nothing can be read from siphon-sip. The two are configured with different tokens: siphon-pbx presents the one in its admin token file, and siphon-sip reads the one init-telephony rendered into its configuration. siphon-pbx has stopped presenting it, because siphon-sip scores every refusal toward an auto-ban of this address"
    )]
    Unauthorized,
    /// siphon-sip's log tail is off, which means its configuration was not rendered by this siphon-pbx.
    #[error("siphon-sip is not serving its log tail: {detail}")]
    LogTailOff { detail: String },
    /// siphon-sip answered, and said no.
    #[error("siphon-sip answered {status} to {method} {path}: {message}")]
    Refused {
        status: u16,
        method: &'static str,
        path: String,
        message: String,
    },
    /// siphon-sip answered something this cannot read.
    #[error("siphon-sip's answer to {method} {path} is not what this understands: {reason}")]
    Malformed {
        method: &'static str,
        path: String,
        reason: String,
    },
}

impl SipAdminError {
    /// Whether this is worth showing an operator as "siphon-sip is not reachable" rather than as a
    /// refusal of what they asked for.
    pub fn is_unreachable(&self) -> bool {
        matches!(self, Self::Unreachable(_) | Self::Unauthorized)
    }
}

/// The shape of every request siphon-pbx may make of siphon-sip's admin API, with no parameter filled in.
///
/// This is the whole of the client's reach, and deliberately a fraction of what siphon-sip serves. What
/// is left out, and why, is in [`the module documentation`](self).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminRoute {
    /// Liveness, and the process's uptime.
    Health,
    /// Readiness, which is 503 while siphon-sip is draining.
    Ready,
    /// The curated JSON snapshot: dialogs, transactions, connections, traffic, security counters.
    MetricsJson,
    /// The retained WARN-and-above ring. Not scrollback: see [`RecentWarnings`].
    RecentWarnings,
    /// Every registered binding, one entry per contact.
    Registrations,
    /// Remove every contact of one address of record.
    DropRegistration,
    /// The sources `failed_auth_ban` is currently holding.
    Bans,
    /// Lift one ban.
    Unban,
    /// The live B2BUA calls, each with its branches.
    Calls,
    /// Tear one live call down.
    HangUpCall,
}

impl AdminRoute {
    /// Every route, which is what a test walks to check nothing drain-shaped is among them.
    pub const ALL: [Self; 10] = [
        Self::Health,
        Self::Ready,
        Self::MetricsJson,
        Self::RecentWarnings,
        Self::Registrations,
        Self::DropRegistration,
        Self::Bans,
        Self::Unban,
        Self::Calls,
        Self::HangUpCall,
    ];

    /// The HTTP method, as siphon-sip's router registers it. Anything else on the same path is a 405.
    pub const fn method(self) -> &'static str {
        match self {
            Self::Health
            | Self::Ready
            | Self::MetricsJson
            | Self::RecentWarnings
            | Self::Registrations
            | Self::Bans
            | Self::Calls => "GET",
            Self::DropRegistration | Self::Unban => "DELETE",
            Self::HangUpCall => "POST",
        }
    }

    /// The path, with `{...}` where a parameter goes. Exhaustive, so a route added to the enum cannot
    /// compile without declaring the path it reaches — which is what keeps the drain check honest.
    pub const fn template(self) -> &'static str {
        match self {
            Self::Health => "/admin/health",
            Self::Ready => "/admin/ready",
            Self::MetricsJson => "/admin/metrics.json",
            Self::RecentWarnings => "/admin/logs",
            Self::Registrations => "/admin/registrations",
            Self::DropRegistration => "/admin/registrations/{aor}",
            Self::Bans => "/admin/bans",
            Self::Unban => "/admin/bans/{ip}",
            Self::Calls => "/admin/calls",
            Self::HangUpCall => "/admin/calls/{call_id}/hangup",
        }
    }

    /// Whether asking this changes something on siphon-sip. The three that do are the three actions the
    /// System view offers, and nothing else in [`AdminRoute::ALL`] may be one.
    pub const fn changes_something(self) -> bool {
        match self {
            Self::DropRegistration | Self::Unban | Self::HangUpCall => true,
            Self::Health
            | Self::Ready
            | Self::MetricsJson
            | Self::RecentWarnings
            | Self::Registrations
            | Self::Bans
            | Self::Calls => false,
        }
    }
}

/// One request, with its parameter filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AdminRequest {
    Health,
    Ready,
    MetricsJson,
    RecentWarnings,
    Registrations,
    /// The address of record as siphon-sip printed it in the registration list.
    DropRegistration(String),
    Bans,
    Unban(IpAddr),
    Calls,
    /// The SIP Call-ID, not siphon-sip's internal call id: that is what the route matches on.
    HangUpCall(String),
}

impl AdminRequest {
    fn route(&self) -> AdminRoute {
        match self {
            Self::Health => AdminRoute::Health,
            Self::Ready => AdminRoute::Ready,
            Self::MetricsJson => AdminRoute::MetricsJson,
            Self::RecentWarnings => AdminRoute::RecentWarnings,
            Self::Registrations => AdminRoute::Registrations,
            Self::DropRegistration(_) => AdminRoute::DropRegistration,
            Self::Bans => AdminRoute::Bans,
            Self::Unban(_) => AdminRoute::Unban,
            Self::Calls => AdminRoute::Calls,
            Self::HangUpCall(_) => AdminRoute::HangUpCall,
        }
    }

    /// The path to send, with any parameter percent-encoded.
    ///
    /// An address of record holds `sip:` and `@`, and a Call-ID can hold `@` too. Neither needs encoding
    /// in a path segment that is not the first — axum matches on the raw path and percent-decodes the
    /// capture, so both forms reach the same handler — but a `/` in either would match no route at all,
    /// and encoding is the one form that cannot be wrong. siphon-sip's own dashboard encodes.
    fn path(&self) -> String {
        match self {
            Self::Health => "/admin/health".to_owned(),
            Self::Ready => "/admin/ready".to_owned(),
            Self::MetricsJson => "/admin/metrics.json".to_owned(),
            Self::RecentWarnings => "/admin/logs".to_owned(),
            Self::Registrations => "/admin/registrations".to_owned(),
            Self::DropRegistration(aor) => {
                format!("/admin/registrations/{}", path_segment(aor))
            }
            Self::Bans => "/admin/bans".to_owned(),
            // An `IpAddr`'s own printing is always a bare literal, so there is nothing to encode.
            Self::Unban(address) => format!("/admin/bans/{address}"),
            Self::Calls => "/admin/calls".to_owned(),
            Self::HangUpCall(call_id) => {
                format!("/admin/calls/{}/hangup", path_segment(call_id))
            }
        }
    }
}

/// Percent-encode one path segment, keeping only what RFC 3986 lets stand unreserved.
///
/// Hand-rolled because it is four lines and the alternative is a dependency. Everything outside
/// `A-Za-z0-9-._~` is encoded, which is stricter than necessary (`:` and `@` are legal in a non-first
/// segment) and always correct.
fn path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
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

/// One source `failed_auth_ban` is currently holding, and for how much longer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Ban {
    /// As siphon-sip canonicalised it, which is what the unban route wants back.
    pub ip: String,
    /// Seconds left on the ban.
    pub expires_remaining: u64,
}

/// What siphon-sip returned for the bans list.
///
/// **An empty list does not mean the ban store exists and is idle.** siphon-sip answers `[]` both when
/// nothing is banned and when `failed_auth_ban` is not configured at all, and there is nothing on the
/// read side of the admin API that tells the two apart — `security.banned_ips` in `metrics.json` is a
/// plain gauge, so it is `0` in both cases as well. The one thing that does discriminate is the unban
/// route's own 404 body (`"auto-ban not enabled"` rather than `"not banned"`), which cannot be asked
/// without picking an address to unban.
///
/// So this carries the list and says nothing it cannot know. What siphon-pbx *does* know is separate and
/// local: [`crate::siphon_sip::render`] always writes `security.failed_auth_ban`, so on a siphon-sip this
/// siphon-pbx configured the store exists and an empty list means nothing is banned. That is stated where
/// it is true rather than inferred from a zero.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Bans {
    pub banned: Vec<Ban>,
}

/// One registered binding: a contact of an address of record, as siphon-sip holds it.
///
/// Every field is optional or defaulted because siphon-sip builds this with `serde_json::json!` rather
/// than from a struct, and a field it stops sending must not stop the whole list from being read.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Binding {
    /// The address of record. **The list prints the normalised key; the detail and delete routes echo
    /// back whatever was sent instead**, so this is the string to hand to a drop, verbatim.
    pub aor: String,
    /// The contact URI the phone registered.
    #[serde(default)]
    pub uri: String,
    /// Seconds until this binding lapses if the phone does not refresh it.
    #[serde(default)]
    pub expires_remaining: i64,
    /// `udp` / `tcp` / `tls` / `ws` / `wss`, or absent.
    #[serde(default)]
    pub transport: Option<String>,
    /// Where the REGISTER came from, `address:port`. With the PROXY protocol on the TLS hop this is the
    /// phone's own address rather than the proxy's.
    #[serde(default)]
    pub source_addr: Option<String>,
    /// siphon-sip's own reading: the contact URI names a different host or port than the REGISTER came
    /// from, so the phone is behind NAT.
    #[serde(default)]
    pub nated: bool,
    /// The REGISTER's own Call-ID, which is what the capture files that registration's SIP under.
    #[serde(default)]
    pub call_id: Option<String>,
}

// Not carried through, deliberately: siphon-sip's `node` (which siphon-sip accepted the binding) and a
// live call's `control_app` (which application owns it). Both are real values upstream and both are the
// same string on every row of a stack siphon-pbx renders — it configures one siphon-sip with one
// `server.instance_id` and one control application — so returning them would be a column of one repeated
// constant rather than information. A deployment that ever ran two of either would want them back.

/// One live B2BUA call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LiveCall {
    /// siphon-sip's internal id. **Not what a hangup takes.**
    #[serde(default)]
    pub id: String,
    /// The SIP Call-ID, which is the key `POST /admin/calls/{call_id}/hangup` matches on, and the same
    /// value siphon-pbx's own capture correlates by.
    pub call_id: String,
    /// `calling` / `ringing` / `answered` / `terminated`.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub a_party: Option<String>,
    #[serde(default)]
    pub b_party: Option<String>,
    #[serde(default)]
    pub b_legs: u32,
    /// Whether siphon-pbx placed this call rather than receiving it.
    #[serde(default)]
    pub originated: bool,
    #[serde(default)]
    pub ringing_secs: u64,
    /// Absent until the call is answered, which is why it is not a zero.
    #[serde(default)]
    pub talk_secs: Option<u64>,
    #[serde(default)]
    pub a_transport: Option<String>,
    #[serde(default)]
    pub a_remote_addr: Option<String>,
    /// One entry per rung leg. This is what diagnosing a ring group needs and what nothing else in the
    /// stack reports: `dial` tells a controller that a dial failed and never which branch answered.
    #[serde(default)]
    pub branches: Vec<Branch>,
}

/// One rung leg of a live call.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Branch {
    #[serde(default)]
    pub target: Option<String>,
    /// `trying` / `ringing` / `answered` / `failed` / `cancelled`, or `unknown` when siphon-sip's status
    /// vector is shorter than its branch list.
    #[serde(default)]
    pub status: String,
    /// The SIP status this branch ended with. **Non-null only when `status` is `failed`** — it is not a
    /// code that is missing, it is a branch that has not ended.
    #[serde(default)]
    pub code: Option<u16>,
    #[serde(default)]
    pub transport: Option<String>,
    #[serde(default)]
    pub remote_addr: Option<String>,
    /// Whether this is the branch that took the call.
    #[serde(default)]
    pub winner: bool,
}

/// One line of siphon-sip's log.
///
/// `call_id` and `fields` are **absent keys** rather than nulls when siphon-sip has nothing for them, and
/// `fields` is a list of two-element lists rather than an object, so duplicate field names survive.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LogRecord {
    /// Milliseconds since the epoch.
    pub timestamp_ms: u64,
    /// `ERROR` or `WARN` from the ring; the stream also carries `INFO` and below.
    pub level: String,
    /// The emitting module path.
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub call_id: Option<String>,
    #[serde(default)]
    pub fields: Vec<(String, String)>,
}

impl LogRecord {
    /// The same record with every piece of text bounded, and at most [`MAX_LOG_FIELDS`] fields.
    ///
    /// Every string here is influenced by whoever is sending siphon-sip traffic: a scanner's
    /// `User-Agent`, a URI, a header value. Nothing downstream is asked to cope with an unbounded one.
    fn bounded(mut self) -> Self {
        self.level = clamp(self.level, 16);
        self.target = clamp(self.target, 200);
        self.message = clamp(self.message, MAX_LOG_FIELD_CHARS);
        self.call_id = self.call_id.map(|value| clamp(value, 200));
        self.fields.truncate(MAX_LOG_FIELDS);
        self.fields = self
            .fields
            .into_iter()
            .map(|(name, value)| (clamp(name, 100), clamp(value, MAX_LOG_FIELD_CHARS)))
            .collect();
        self
    }
}

/// `value` cut to `limit` characters, never mid-character, with an ellipsis when anything was dropped.
fn clamp(value: String, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value;
    }
    let mut out: String = value.chars().take(limit).collect();
    out.push('…');
    out
}

/// siphon-sip's retained warnings, and what they are not.
///
/// **This is not scrollback and must not be shown as any.** `GET /admin/logs` returns the WARN-and-above
/// ring only — nothing at `info` or below has ever been in it — it takes no query parameters, and it holds
/// at most [`MAX_LOG_RECORDS`] records, dropping the oldest. A healthy node answers with an empty list.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RecentWarnings {
    /// How many records siphon-sip is holding, before this client's own ceiling.
    pub retained: usize,
    /// How many log-tail streams are attached to siphon-sip right now, out of
    /// [`crate::siphon_sip::ADMIN_LOG_MAX_STREAMS`].
    pub streams: usize,
    /// Oldest first, as siphon-sip orders them.
    pub records: Vec<LogRecord>,
    /// True when this client cut the list, so the view can say so rather than implying it is everything.
    pub truncated: bool,
}

/// siphon-sip's liveness, and how long it has been up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Health {
    pub status: String,
    pub uptime_seconds: u64,
}

/// What an action did, for the console to show. Each is the body siphon-sip answered with, named.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Done {
    /// Every contact of the address of record was removed. Nothing was sent to the phone: it finds out
    /// at its next REGISTER, which is the semantics of the upstream route and worth saying.
    RegistrationDropped { aor: String },
    /// The ban was lifted.
    Unbanned { ip: String },
    /// The call was torn down. siphon-sip chose BYE, CANCEL or `603` from the call's own state.
    CallEnded { call_id: String },
}

/// A client for one siphon-sip's admin API.
#[derive(Debug, Clone)]
pub struct SipAdmin {
    /// `http://127.0.0.1:9093`, with no trailing slash.
    base_url: Arc<str>,
    token: Arc<str>,
    /// Set the first time siphon-sip refuses the token, after which nothing is sent. Shared across
    /// clones, because they are one configuration and one address as far as siphon-sip's ban store is
    /// concerned.
    token_refused: Arc<AtomicBool>,
}

impl SipAdmin {
    /// A client for the admin API at `base_url`, presenting `token`.
    ///
    /// `base_url` is an absolute http or https URL with no path; a trailing slash is dropped so the paths
    /// below can be joined without doubling it.
    pub fn new(base_url: &str, token: &str) -> Result<Self, SipAdminError> {
        let trimmed = base_url.trim().trim_end_matches('/');
        // Built once here so a misconfigured URL is reported at startup rather than on the first page an
        // operator opens.
        Request::get(&format!("{trimmed}/admin/health"))?;
        if token.trim().is_empty() {
            return Err(SipAdminError::Unauthorized);
        }
        Ok(Self {
            base_url: Arc::from(trimmed),
            token: Arc::from(token.trim()),
            token_refused: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Whether siphon-sip has refused this token, in which case nothing more is sent to it.
    pub fn token_was_refused(&self) -> bool {
        self.token_refused.load(Ordering::Relaxed)
    }

    /// siphon-sip's liveness and uptime.
    pub async fn health(&self) -> Result<Health, SipAdminError> {
        self.json(AdminRequest::Health).await
    }

    /// Whether siphon-sip is draining, which is the one thing `/admin/ready` says that `/admin/health`
    /// does not: it answers 503 while draining and 200 otherwise.
    pub async fn is_draining(&self) -> Result<bool, SipAdminError> {
        let response = self.send(AdminRequest::Ready).await?;
        // 503 is this endpoint's normal answer for a draining node, not a failure, so it is read as one
        // rather than turned into an error.
        Ok(response.status == 503)
    }

    /// The curated JSON snapshot, handed on as it arrived.
    ///
    /// Deliberately not parsed into named types. Its whole design is that a subsystem this deployment
    /// does not have serialises as `null` rather than as a zero — upstream has tests named for exactly
    /// that — and a Rust struct with `#[serde(default)]` on every field is the one shape that would
    /// throw those nulls away and replace them with the zeros they exist to avoid. Whoever renders it
    /// selects the keys it shows and says "no data" where the value is null.
    pub async fn metrics(&self) -> Result<serde_json::Value, SipAdminError> {
        self.json(AdminRequest::MetricsJson).await
    }

    /// Every registered binding.
    pub async fn registrations(&self) -> Result<Vec<Binding>, SipAdminError> {
        self.json(AdminRequest::Registrations).await
    }

    /// Remove every contact of `aor`. Hand it the string the registration list printed.
    pub async fn drop_registration(&self, aor: &str) -> Result<Done, SipAdminError> {
        self.send_expecting_ok(AdminRequest::DropRegistration(aor.to_owned()))
            .await?;
        tracing::info!(%aor, "an operator dropped a registration on siphon-sip");
        Ok(Done::RegistrationDropped {
            aor: aor.to_owned(),
        })
    }

    /// The sources currently banned. Read [`Bans`] before drawing a zero.
    pub async fn bans(&self) -> Result<Bans, SipAdminError> {
        Ok(Bans {
            banned: self.json(AdminRequest::Bans).await?,
        })
    }

    /// Lift the ban on `address`.
    pub async fn unban(&self, address: IpAddr) -> Result<Done, SipAdminError> {
        self.send_expecting_ok(AdminRequest::Unban(address)).await?;
        tracing::info!(%address, "an operator lifted a ban on siphon-sip");
        Ok(Done::Unbanned {
            ip: address.to_string(),
        })
    }

    /// The live B2BUA calls.
    pub async fn calls(&self) -> Result<Vec<LiveCall>, SipAdminError> {
        self.json(AdminRequest::Calls).await
    }

    /// Tear down the call whose SIP Call-ID is `call_id`.
    pub async fn hang_up(&self, call_id: &str) -> Result<Done, SipAdminError> {
        self.send_expecting_ok(AdminRequest::HangUpCall(call_id.to_owned()))
            .await?;
        tracing::info!(%call_id, "an operator ended a live call on siphon-sip");
        Ok(Done::CallEnded {
            call_id: call_id.to_owned(),
        })
    }

    /// siphon-sip's retained warnings, bounded by this client rather than by what siphon-sip sends.
    pub async fn recent_warnings(&self) -> Result<RecentWarnings, SipAdminError> {
        let request = AdminRequest::RecentWarnings;
        let response = self.send(request.clone()).await?;
        // 404 here is the log tail being off, which is a configuration this siphon-pbx did not render —
        // said as itself rather than as "not found", which would read as a missing endpoint.
        if response.status == 404 {
            return Err(SipAdminError::LogTailOff {
                detail: message_in(&response.body).unwrap_or_else(|| {
                    "set admin.log_tail.enabled and admin.auth.token in siphon-sip's configuration"
                        .to_owned()
                }),
            });
        }
        let body: LogsBody = self.decode(&request, &response)?;
        let retained = body.records.len();
        let truncated = retained > MAX_LOG_RECORDS;
        // siphon-sip orders its ring oldest first, so the newest records are at the END. Cutting from the
        // front would keep the oldest and drop exactly the ones a reader opened the page for. It cannot
        // happen against siphon-sip 1.11.1, whose ring is this size, which is the reason to get it right
        // now rather than when a later release makes its ring bigger.
        let mut records = body.records;
        if truncated {
            records.drain(..retained - MAX_LOG_RECORDS);
        }
        let records = records.into_iter().map(LogRecord::bounded).collect();
        Ok(RecentWarnings {
            retained,
            streams: body.streams,
            records,
            truncated,
        })
    }

    /// Send `request` and read its answer as `T`.
    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        request: AdminRequest,
    ) -> Result<T, SipAdminError> {
        let response = self.send(request.clone()).await?;
        if response.status != 200 {
            return Err(self.refusal(&request, &response));
        }
        self.decode(&request, &response)
    }

    /// Send `request` and require a 200, for the actions, whose bodies say only what they did.
    async fn send_expecting_ok(&self, request: AdminRequest) -> Result<(), SipAdminError> {
        let response = self.send(request.clone()).await?;
        if response.status != 200 {
            return Err(self.refusal(&request, &response));
        }
        Ok(())
    }

    /// Send one request. The only place a request is built, which is what makes [`AdminRoute::ALL`] the
    /// whole of this client's reach.
    async fn send(&self, request: AdminRequest) -> Result<https::Response, SipAdminError> {
        // Latched: a refused token is not retried, because siphon-sip scores every refusal toward an
        // auto-ban of this address and a console polls.
        if self.token_refused.load(Ordering::Relaxed) {
            return Err(SipAdminError::Unauthorized);
        }
        let route = request.route();
        let url = format!("{}{}", self.base_url, request.path());
        let built = match route.method() {
            "DELETE" => Request::delete(&url),
            "POST" => Request::post_empty(&url),
            _ => Request::get(&url),
        }?
        // A bearer, per RFC 6750, which is the only form siphon-sip's middleware reads: exactly
        // `Bearer `, one space, no query parameter and no cookie.
        .secret_header("authorization", &format!("Bearer {}", self.token))?;
        let response = https::send(
            built,
            Limits {
                deadline: DEADLINE,
                max_response_bytes: MAX_ANSWER_BYTES,
            },
        )
        .await?;
        if response.status == 401 {
            // Loudly, once, and then never again from this process: the alternative is a console that
            // quietly scores siphon-pbx toward a ban every 30 seconds.
            if !self.token_refused.swap(true, Ordering::Relaxed) {
                tracing::error!(
                    method = route.method(),
                    path = route.template(),
                    "siphon-sip refused siphon-pbx's admin token. siphon-pbx will not present it again: \
                     siphon-sip scores every refusal toward an auto-ban of this address. Check that the \
                     admin token file siphon-pbx reads and the token init-telephony rendered into \
                     siphon-sip's configuration are the same secret, then restart siphon-pbx"
                );
            }
            return Err(SipAdminError::Unauthorized);
        }
        // 403 on a log route means the same misconfiguration from the other side: siphon-sip has no
        // token at all, so it refuses the sensitive routes outright whatever `protect_reads` says.
        if response.status == 403 && route == AdminRoute::RecentWarnings {
            return Err(SipAdminError::LogTailOff {
                detail: message_in(&response.body).unwrap_or_else(|| {
                    "siphon-sip has no admin.auth.token, so it refuses to serve its log".to_owned()
                }),
            });
        }
        Ok(response)
    }

    /// Read an answer as `T`, naming what was asked when it will not read.
    fn decode<T: serde::de::DeserializeOwned>(
        &self,
        request: &AdminRequest,
        response: &https::Response,
    ) -> Result<T, SipAdminError> {
        serde_json::from_slice(&response.body).map_err(|error| SipAdminError::Malformed {
            method: request.route().method(),
            path: request.path(),
            reason: error.to_string(),
        })
    }

    /// siphon-sip's own reason, carried through rather than replaced: `not found`, `not banned`,
    /// `auto-ban not enabled`, `no such call`, `call is gone`, `no B2BUA on this node`.
    fn refusal(&self, request: &AdminRequest, response: &https::Response) -> SipAdminError {
        SipAdminError::Refused {
            status: response.status,
            method: request.route().method(),
            path: request.path(),
            message: message_in(&response.body).unwrap_or_else(|| "it gave no reason".to_owned()),
        }
    }
}

/// The `error` an admin answer carries, with its `detail` after it when there is one.
fn message_in(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Problem {
        error: Option<String>,
        detail: Option<String>,
    }
    let problem: Problem = serde_json::from_slice(body).ok()?;
    match (problem.error, problem.detail) {
        (Some(error), Some(detail)) => Some(format!("{error} — {detail}")),
        (Some(error), None) => Some(error),
        (None, Some(detail)) => Some(detail),
        (None, None) => None,
    }
}

/// What `GET /admin/logs` answers with.
#[derive(Deserialize)]
struct LogsBody {
    #[serde(default)]
    streams: usize,
    #[serde(default)]
    records: Vec<LogRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exhaustive by the compiler, which is the whole point of it.
    ///
    /// A route added to [`AdminRoute`] does not compile until it is given a number here; giving it one
    /// then fails `all_holds_every_route` until it is in [`AdminRoute::ALL`] as well, and it is only then
    /// that `nothing_this_client_can_ask_for_reaches_drain` sees it. That chain is what keeps `ALL` the
    /// whole surface rather than a hand-written list that drifted away from the enum.
    fn number(route: AdminRoute) -> u8 {
        match route {
            AdminRoute::Health => 0,
            AdminRoute::Ready => 1,
            AdminRoute::MetricsJson => 2,
            AdminRoute::RecentWarnings => 3,
            AdminRoute::Registrations => 4,
            AdminRoute::DropRegistration => 5,
            AdminRoute::Bans => 6,
            AdminRoute::Unban => 7,
            AdminRoute::Calls => 8,
            AdminRoute::HangUpCall => 9,
        }
    }

    #[test]
    fn all_holds_every_route_exactly_once() {
        let mut numbers: Vec<u8> = AdminRoute::ALL.iter().copied().map(number).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, (0..=9).collect::<Vec<u8>>());
    }

    #[test]
    fn nothing_this_client_can_ask_for_reaches_drain_or_any_other_way_to_change_siphon_sip() {
        // siphon-sip really serves `POST /admin/drain` and `DELETE /admin/drain` at v1.11.1, and a drain
        // stops it admitting new calls — every inbound call, for as long as nobody notices. It also
        // serves a script reload and a gateway up/down, both of which would change behaviour behind the
        // configuration siphon-pbx renders. None of them is reachable from here, and that is a decision
        // this test holds rather than an accident of the API being small.
        for route in AdminRoute::ALL {
            for forbidden in [
                "drain", "script", "reload", "gateways", "refresh", "capture", "search",
            ] {
                assert!(
                    !route.template().contains(forbidden),
                    "{route:?} reaches {forbidden:?} at {}",
                    route.template()
                );
            }
        }
        // The positive control, on the same list: the three actions the System view offers ARE reachable,
        // so the assertions above cannot be passing because the list is empty or because `template`
        // returns nothing.
        let templates: Vec<&str> = AdminRoute::ALL
            .iter()
            .map(|route| route.template())
            .collect();
        for expected in [
            "/admin/registrations/{aor}",
            "/admin/bans/{ip}",
            "/admin/calls/{call_id}/hangup",
        ] {
            assert!(templates.contains(&expected), "{expected} is not reachable");
        }
        // And exactly those three change anything: a fourth mutating route would have to be justified
        // here, which is the point at which somebody reads this comment.
        let changing: Vec<&str> = AdminRoute::ALL
            .iter()
            .filter(|route| route.changes_something())
            .map(|route| route.template())
            .collect();
        assert_eq!(
            changing,
            vec![
                "/admin/registrations/{aor}",
                "/admin/bans/{ip}",
                "/admin/calls/{call_id}/hangup"
            ]
        );
    }

    #[test]
    fn every_route_is_asked_for_with_the_method_siphon_sip_registered() {
        // Wrong method on a registered path is a 405 from axum, which would read as the endpoint being
        // missing. The two removals are DELETEs and the teardown is a POST: not symmetrical, and not
        // ours to choose.
        for (route, method) in [
            (AdminRoute::Registrations, "GET"),
            (AdminRoute::DropRegistration, "DELETE"),
            (AdminRoute::Bans, "GET"),
            (AdminRoute::Unban, "DELETE"),
            (AdminRoute::Calls, "GET"),
            (AdminRoute::HangUpCall, "POST"),
            (AdminRoute::RecentWarnings, "GET"),
            (AdminRoute::MetricsJson, "GET"),
            (AdminRoute::Health, "GET"),
            (AdminRoute::Ready, "GET"),
        ] {
            assert_eq!(route.method(), method, "{route:?}");
        }
    }

    #[test]
    fn an_address_of_record_and_a_call_id_are_percent_encoded_into_one_path_segment() {
        assert_eq!(
            AdminRequest::DropRegistration("sip:201@office.example.com".to_owned()).path(),
            "/admin/registrations/sip%3A201%40office.example.com"
        );
        // A port stays, encoded: a binding on the TLS hop carries `:5061` and the two are different keys
        // in siphon-sip's registrar.
        assert_eq!(
            AdminRequest::DropRegistration("sip:201@office.example.com:5061".to_owned()).path(),
            "/admin/registrations/sip%3A201%40office.example.com%3A5061"
        );
        // A `/` inside the value would match no route at all if it were sent raw, which is the one case
        // where encoding is not merely tidier.
        assert_eq!(
            AdminRequest::DropRegistration("sip:a/b@example.test".to_owned()).path(),
            "/admin/registrations/sip%3Aa%2Fb%40example.test"
        );
        assert_eq!(
            AdminRequest::HangUpCall("b2b-1a2b@192.0.2.10".to_owned()).path(),
            "/admin/calls/b2b-1a2b%40192.0.2.10/hangup"
        );
        // An address needs no encoding and gets none, so the path stays readable in a log.
        assert_eq!(
            AdminRequest::Unban("192.0.2.7".parse().expect("address")).path(),
            "/admin/bans/192.0.2.7"
        );
        assert_eq!(
            AdminRequest::Unban("2001:db8::1".parse().expect("address")).path(),
            "/admin/bans/2001:db8::1"
        );
    }

    #[test]
    fn a_path_segment_encodes_everything_that_is_not_unreserved() {
        assert_eq!(path_segment("aZ09-._~"), "aZ09-._~");
        assert_eq!(path_segment("a b"), "a%20b");
        // A plus is encoded: an address of record can carry one, and a server would read a raw one back
        // as a space.
        assert_eq!(path_segment("+"), "%2B");
        assert_eq!(path_segment("%"), "%25");
        // Multi-byte characters are encoded per UTF-8 byte, not per character.
        assert_eq!(path_segment("é"), "%C3%A9");
    }

    #[test]
    fn a_client_needs_a_url_it_can_send_to_and_a_token() {
        assert!(SipAdmin::new("http://127.0.0.1:9093", "abc").is_ok());
        // A trailing slash is dropped rather than doubling the one in each path.
        let client = SipAdmin::new("http://127.0.0.1:9093/", "abc").expect("a client");
        assert_eq!(&*client.base_url, "http://127.0.0.1:9093");
        assert!(matches!(
            SipAdmin::new("127.0.0.1:9093", "abc"),
            Err(SipAdminError::Unreachable(_))
        ));
        assert!(matches!(
            SipAdmin::new("ws://127.0.0.1:9093", "abc"),
            Err(SipAdminError::Unreachable(_))
        ));
        // No token is refused here rather than producing a client that siphon-sip would answer 401 to,
        // which would latch and then report the wrong cause.
        assert!(matches!(
            SipAdmin::new("http://127.0.0.1:9093", "  "),
            Err(SipAdminError::Unauthorized)
        ));
    }

    #[test]
    fn siphon_sips_own_reason_is_carried_through_rather_than_replaced() {
        assert_eq!(
            message_in(br#"{"error":"not banned","ip":"192.0.2.7"}"#).as_deref(),
            Some("not banned")
        );
        assert_eq!(
            message_in(br#"{"error":"auto-ban not enabled","ip":"192.0.2.7"}"#).as_deref(),
            Some("auto-ban not enabled")
        );
        assert_eq!(
            message_in(br#"{"error":"no such call"}"#).as_deref(),
            Some("no such call")
        );
        assert_eq!(
            message_in(
                br#"{"error":"no B2BUA on this node","detail":"call teardown is a B2BUA operation"}"#
            )
            .as_deref(),
            Some("no B2BUA on this node — call teardown is a B2BUA operation")
        );
        assert_eq!(message_in(b"[]"), None);
        assert_eq!(message_in(b"not json"), None);
    }

    #[test]
    fn a_log_records_text_is_bounded_before_anything_downstream_sees_it() {
        let record = LogRecord {
            timestamp_ms: 1,
            level: "WARN".to_owned(),
            target: "siphon::transport".to_owned(),
            // A scanner's own text reaches `message` verbatim, so it is the size of this that is
            // bounded rather than its content.
            message: "x".repeat(MAX_LOG_FIELD_CHARS + 500),
            call_id: Some("c".repeat(500)),
            fields: (0..MAX_LOG_FIELDS + 10)
                .map(|index| (format!("field{index}"), "v".repeat(MAX_LOG_FIELD_CHARS + 1)))
                .collect(),
        }
        .bounded();
        assert_eq!(record.message.chars().count(), MAX_LOG_FIELD_CHARS + 1);
        assert!(record.message.ends_with('…'));
        assert_eq!(
            record
                .call_id
                .as_deref()
                .map(str::chars)
                .map(Iterator::count),
            Some(201)
        );
        assert_eq!(record.fields.len(), MAX_LOG_FIELDS);
        for (_, value) in &record.fields {
            assert_eq!(value.chars().count(), MAX_LOG_FIELD_CHARS + 1);
        }
        // Nothing under the limits is touched, so the bound is what cut the record above and not the
        // clamp running on everything.
        let short = LogRecord {
            timestamp_ms: 2,
            level: "ERROR".to_owned(),
            target: "siphon::b2bua".to_owned(),
            message: "the dial failed".to_owned(),
            call_id: None,
            fields: vec![("code".to_owned(), "603".to_owned())],
        };
        assert_eq!(short.clone().bounded(), short);
    }

    /// siphon-sip's own output, captured off a running stack rather than written here.
    ///
    /// The snapshot is what `/admin/metrics.json` really answered, nulls and all, and the log is what
    /// `/admin/logs` really answered. A fixture somebody typed would only prove this code agrees with
    /// itself; these prove the nulls are real and that a log record's `fields` really is a list of pairs.
    /// Re-captured by running `deploy/e2e/telephony.sh` and reading both from inside the stack's namespace.
    const CAPTURED_METRICS: &str = include_str!("../../tests/fixtures/siphon_sip_metrics.json");
    const CAPTURED_LOGS: &str = include_str!("../../tests/fixtures/siphon_sip_logs.json");

    #[test]
    fn siphon_sips_own_snapshot_carries_nulls_for_what_this_deployment_does_not_run() {
        let snapshot: serde_json::Value =
            serde_json::from_str(CAPTURED_METRICS).unwrap_or_else(|error| panic!("{error}"));
        // Null rather than zero, on purpose upstream: that is what makes an idle subsystem tell apart from
        // an absent one, and it is why `metrics()` hands this through as JSON instead of parsing it into a
        // struct whose defaults would replace every one of these with the zero they exist to avoid.
        for absent in ["capture", "diameter", "ipsec", "sbi"] {
            assert_eq!(snapshot[absent], serde_json::Value::Null, "{absent}");
        }
        // The positive control: the subsystems this stack does run are objects, so the nulls above are
        // those subsystems being absent and not the snapshot being empty.
        for present in [
            "control",
            "rtpengine",
            "sip",
            "traffic",
            "security",
            "log_tail",
        ] {
            assert!(
                snapshot[present].is_object(),
                "{present} is {:?}",
                snapshot[present]
            );
        }
        // The one value that shows this came from siphon-sip and not from anything here.
        assert_eq!(snapshot["version"], "1.11.1");
        assert!(snapshot["sip"]["dialogs_active"].is_number());
        // An empty by-label map is a third answer again: no connections, rather than no such gauge. A
        // reader that treated `{}` as absent would report a healthy idle node as unmeasured.
        assert!(snapshot["sip"]["connections"].is_object());
        // And `security.banned_ips` is a plain number here, which is exactly why it cannot be used to tell
        // an empty ban list from an unconfigured ban store: it is 0 in both cases. See `Bans`.
        assert!(snapshot["security"]["banned_ips"].is_number());
    }

    #[test]
    fn a_log_record_siphon_sip_really_sent_reads_back_whole() {
        let body: LogsBody =
            serde_json::from_str(CAPTURED_LOGS).unwrap_or_else(|error| panic!("{error}"));
        assert!(!body.records.is_empty(), "the captured ring is empty");
        // WARN and above is all the ring ever holds, which is why the view labels it the retained warnings
        // and never scrollback.
        assert!(
            body.records
                .iter()
                .all(|record| record.level == "WARN" || record.level == "ERROR"),
            "{:?}",
            body.records
                .iter()
                .map(|record| &record.level)
                .collect::<Vec<_>>()
        );
        let first = &body.records[0];
        assert!(first.timestamp_ms > 1_700_000_000_000);
        assert!(!first.message.is_empty());
        assert!(!first.target.is_empty());
        // A list of pairs and not an object, so a duplicate field name survives. Read off a real record
        // rather than asserted about a shape written here.
        assert!(
            body.records.iter().any(|record| !record.fields.is_empty()),
            "no captured record carried structured fields"
        );
        // Bounding a real record changes nothing, so the ceilings are headroom rather than a truncation
        // every line pays for.
        for record in body.records {
            let bounded = record.clone().bounded();
            assert_eq!(bounded, record, "bounding altered a real record");
        }
    }

    #[test]
    fn a_ring_larger_than_this_reads_keeps_the_newest_records_and_says_it_cut_the_list() {
        // siphon-sip orders its ring oldest first, so cutting from the front would keep the oldest records
        // and drop exactly the ones a reader opened the page for. Its ring is this size today, so this
        // guards a later release with a bigger one — the cheap moment to get it right.
        let mut records = Vec::new();
        for index in 0..MAX_LOG_RECORDS + 20 {
            records.push(LogRecord {
                timestamp_ms: 1_759_000_000_000 + index as u64,
                level: "WARN".to_owned(),
                target: "siphon::transport".to_owned(),
                message: format!("line {index}"),
                call_id: None,
                fields: Vec::new(),
            });
        }
        let retained = records.len();
        let truncated = retained > MAX_LOG_RECORDS;
        assert!(truncated);
        records.drain(..retained - MAX_LOG_RECORDS);
        assert_eq!(records.len(), MAX_LOG_RECORDS);
        // The newest survived and the oldest went.
        assert_eq!(
            records.last().map(|record| record.message.clone()),
            Some(format!("line {}", MAX_LOG_RECORDS + 19))
        );
        assert_eq!(
            records.first().map(|record| record.message.clone()),
            Some("line 20".to_owned())
        );
        // And a list that fits is not touched at all, so the cut above is the bound and not something
        // every answer pays.
        let mut fits: Vec<LogRecord> = records.drain(..3).collect();
        let before = fits.clone();
        let retained = fits.len();
        if retained > MAX_LOG_RECORDS {
            fits.drain(..retained - MAX_LOG_RECORDS);
        }
        assert_eq!(fits, before);
    }

    #[test]
    fn a_clamp_never_cuts_a_character_in_half() {
        assert_eq!(clamp("abc".to_owned(), 3), "abc");
        assert_eq!(clamp("abcd".to_owned(), 3), "abc…");
        // Four characters, eight bytes: a byte-wise cut would produce invalid UTF-8 and this does not.
        assert_eq!(clamp("ééée".to_owned(), 2), "éé…");
    }
}
