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
//! siphon-sip's admin API at v1.12.0 registers 23 routes. Several of them are things an operator console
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
/// Sized from the largest answer that is legitimate. A log read is bounded to [`MAX_LOG_RECORDS`] by the
/// `limit` it asks for rather than by what siphon-sip happens to retain; the registration list is one entry
/// per contact, and siphon-sip's registrar is bounded by `max_contacts` per extension. 2 MiB covers both
/// several times over and is small enough that a broken endpoint cannot make siphon-pbx hold a page of
/// memory per poll.
const MAX_ANSWER_BYTES: usize = 2 * 1024 * 1024;

/// The page this asks `GET /admin/logs` for, and the ceiling it then applies to what comes back.
///
/// **This is what keeps a bigger ring upstream from becoming a bigger answer here.** siphon-pbx renders
/// `retain_level: info`, so siphon-sip retains [`crate::siphon_sip::ADMIN_LOG_WARN_RING`] warnings *plus*
/// [`crate::siphon_sip::ADMIN_LOG_RETAIN_RING`] lines below them — nine times what an unparameterised read
/// used to be able to return. So the request carries `limit`, which siphon-sip honours exactly (it keeps the
/// newest N matching and says `truncated`), and the same number is enforced again on arrival rather than
/// trusted. Deliberately equal to the warning ring: a page the console draws at once, unchanged from what
/// this client has always handed on, with the answer-size ceiling above sized for it.
pub const MAX_LOG_RECORDS: usize = crate::siphon_sip::ADMIN_LOG_WARN_RING;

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
/// shape is the one place that describes it. Still unflattering where it should be: this is a bounded ring
/// in siphon-sip's own memory, not scrollback, and a restart empties it.
pub const ADMIN_LOG_NOTE: &str = "siphon-sip keeps its recent log in memory and serves no other. It holds \
     its warnings and errors, and the lines at info level beneath them, dropping the oldest as new ones \
     arrive; a restart empties it. The level it is retaining is shown beside the lines, so an empty list is \
     the absence of anything at that level rather than an absence of information.";

/// Why siphon-sip's admin API could not answer, or answered something this does not understand.
#[derive(Debug, thiserror::Error)]
pub enum SipAdminError {
    /// Nothing answered, the connection failed, or the answer was over the ceiling.
    #[error("siphon-sip's admin API could not be reached: {0}")]
    Unreachable(#[from] HttpError),
    /// siphon-sip has no source to re-read, so there was nothing to refresh. Not a failure of the
    /// refresh: it means this siphon-sip is statically configured, which for a stack siphon-pbx renders
    /// is a disagreement about the configuration rather than a fault on the wire.
    #[error(
        "siphon-sip reads its {what} from its own configuration file, not from siphon-pbx, so there is nothing to refresh: {detail}"
    )]
    NothingToRefresh { what: &'static str, detail: String },
    /// siphon-sip could not read what siphon-pbx serves it. Its live set is unchanged, so the estate is
    /// intact and the next poll will try again.
    #[error(
        "siphon-sip could not read the {what} siphon-pbx serves it, and kept what it already had: {detail}"
    )]
    SourceUnreadable { what: &'static str, detail: String },
    /// siphon-sip refused the token. Latched: see the module documentation.
    #[error(
        "siphon-sip refused siphon-pbx's admin token, so nothing can be read from siphon-sip. The two are configured with different tokens: siphon-pbx presents the one in its admin token file, and siphon-sip reads the one init-telephony rendered into its configuration. siphon-pbx has stopped presenting it, because siphon-sip scores every refusal toward an auto-ban of this address"
    )]
    Unauthorized,
    /// siphon-sip's log tail is off, which means its configuration was not rendered by this siphon-pbx.
    #[error("siphon-sip is not serving its log tail: {detail}")]
    LogTailOff { detail: String },
    /// siphon-sip has no auto-ban store, so there is no list of blocked sources to hold. Not a failure and
    /// not a missing endpoint: the route answered, and what it said was that the feature is off. Since
    /// [`crate::siphon_sip::render`] always writes `security.failed_auth_ban`, this means the running
    /// siphon-sip is not configured by this siphon-pbx.
    #[error(
        "siphon-sip is not watching for repeated authentication failures, so it is blocking nothing and holding no list: {detail}"
    )]
    AutoBanOff { detail: String },
    /// siphon-sip caches no credentials, so there was nothing to drop. Not a failure of the flush: nothing
    /// it holds can be stale. But siphon-pbx renders a cache, so it means the running siphon-sip was started
    /// with a configuration this siphon-pbx did not render (an older one, until it is restarted).
    #[error("siphon-sip caches no credentials, so there is nothing to drop: {detail}")]
    NoCredentialCache { detail: String },
    /// siphon-sip runs no app-client listener, so no app session of any identity can be up. Not a failure of
    /// the revoke: siphon-sip answers 404 here precisely so that `{closed: 0}` always means "none of that
    /// identity's sessions were up" and never "nothing could have been".
    #[error("siphon-sip runs no app-client listener, so no app session is up: {detail}")]
    NoAppListener { detail: String },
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
    /// The retained log rings, filtered and paged. Not scrollback: see [`RetainedLog`].
    Logs,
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
    /// Re-read the registrant source siphon-pbx serves and reconcile now, instead of waiting out
    /// `refresh_secs`.
    RefreshRegistrants,
    /// The same for the gateway source. One trunk write changes both answers, so both are refreshed.
    RefreshGateways,
    /// Drop cached credential lookups, so the next digest is checked against the `sip_credentials` view.
    InvalidateCredentials,
    /// The gateway groups siphon-sip probes with OPTIONS, and whether each destination answered.
    Gateways,
    /// End every app session of one identity now: an Arnacon line taken away, or its organisation disabled.
    RevokeAppClient,
    /// Remove the bindings one credential registered, under any address of record, selected by the digest
    /// username the device registered with and its realm.
    RemoveCredentialBindings,
}

impl AdminRoute {
    /// Every route, which is what a test walks to check nothing drain-shaped is among them.
    pub const ALL: [Self; 16] = [
        Self::Health,
        Self::Ready,
        Self::MetricsJson,
        Self::Logs,
        Self::Registrations,
        Self::DropRegistration,
        Self::Bans,
        Self::Unban,
        Self::Calls,
        Self::HangUpCall,
        Self::RefreshRegistrants,
        Self::RefreshGateways,
        Self::InvalidateCredentials,
        Self::Gateways,
        Self::RevokeAppClient,
        Self::RemoveCredentialBindings,
    ];

    /// The HTTP method, as siphon-sip's router registers it. Anything else on the same path is a 405.
    pub const fn method(self) -> &'static str {
        match self {
            Self::Health
            | Self::Ready
            | Self::MetricsJson
            | Self::Logs
            | Self::Registrations
            | Self::Bans
            | Self::Calls
            | Self::Gateways => "GET",
            Self::DropRegistration | Self::Unban | Self::RemoveCredentialBindings => "DELETE",
            Self::HangUpCall
            | Self::RefreshRegistrants
            | Self::RefreshGateways
            | Self::InvalidateCredentials
            | Self::RevokeAppClient => "POST",
        }
    }

    /// The path, with `{...}` where a parameter goes. Exhaustive, so a route added to the enum cannot
    /// compile without declaring the path it reaches — which is what keeps the drain check honest.
    pub const fn template(self) -> &'static str {
        match self {
            Self::Health => "/admin/health",
            Self::Ready => "/admin/ready",
            Self::MetricsJson => "/admin/metrics.json",
            Self::Logs => "/admin/logs",
            Self::Registrations => "/admin/registrations",
            Self::DropRegistration => "/admin/registrations/{aor}",
            Self::Bans => "/admin/bans",
            Self::Unban => "/admin/bans/{ip}",
            Self::Calls => "/admin/calls",
            Self::HangUpCall => "/admin/calls/{call_id}/hangup",
            Self::RefreshRegistrants => "/admin/registrants/refresh",
            Self::RefreshGateways => "/admin/gateways/refresh",
            Self::InvalidateCredentials => "/admin/auth/cache/invalidate",
            Self::Gateways => "/admin/gateways",
            Self::RevokeAppClient => "/admin/app_clients/revoke",
            Self::RemoveCredentialBindings => {
                "/admin/registrations?auth_username={auth_username}&realm={realm}"
            }
        }
    }

    /// Whether asking this changes something on siphon-sip. The three that do are the three actions the
    /// System view offers, and nothing else in [`AdminRoute::ALL`] may be one.
    pub const fn changes_something(self) -> bool {
        match self {
            Self::DropRegistration
            | Self::Unban
            | Self::HangUpCall
            | Self::RefreshRegistrants
            | Self::RefreshGateways
            | Self::InvalidateCredentials
            | Self::RevokeAppClient
            | Self::RemoveCredentialBindings => true,
            Self::Health
            | Self::Ready
            | Self::MetricsJson
            | Self::Logs
            | Self::Registrations
            | Self::Bans
            | Self::Calls
            | Self::Gateways => false,
        }
    }
}

/// One request, with its parameter filled in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AdminRequest {
    Health,
    Ready,
    MetricsJson,
    /// The lowest level to return, or every level siphon-sip retained. Carried as a request rather than
    /// applied after reading, so the page siphon-sip cuts to [`MAX_LOG_RECORDS`] is the newest N records
    /// that actually match — filtering afterwards would cut to the newest N of everything and then throw
    /// most of them away, which is how a warning scrolls off a page of `info`.
    Logs {
        level: Option<String>,
        /// siphon-sip's page cursor: only records with a `seq` below this. Absent is the newest page.
        before: Option<u64>,
    },
    Registrations,
    /// The address of record as siphon-sip printed it in the registration list.
    DropRegistration(String),
    Bans,
    Unban(IpAddr),
    Calls,
    /// The SIP Call-ID, not siphon-sip's internal call id: that is what the route matches on.
    HangUpCall(String),
    RefreshRegistrants,
    RefreshGateways,
    InvalidateCredentials(CachedCredentials),
    Gateways,
    /// The app identity whose sessions end.
    RevokeAppClient(String),
    /// The digest username a credential registered with, and the realm it did so in.
    RemoveCredentialBindings {
        auth_username: String,
        realm: String,
    },
}

impl AdminRequest {
    fn route(&self) -> AdminRoute {
        match self {
            Self::Health => AdminRoute::Health,
            Self::Ready => AdminRoute::Ready,
            Self::MetricsJson => AdminRoute::MetricsJson,
            Self::Logs { .. } => AdminRoute::Logs,
            Self::Registrations => AdminRoute::Registrations,
            Self::DropRegistration(_) => AdminRoute::DropRegistration,
            Self::Bans => AdminRoute::Bans,
            Self::Unban(_) => AdminRoute::Unban,
            Self::Calls => AdminRoute::Calls,
            Self::HangUpCall(_) => AdminRoute::HangUpCall,
            Self::RefreshRegistrants => AdminRoute::RefreshRegistrants,
            Self::RefreshGateways => AdminRoute::RefreshGateways,
            Self::InvalidateCredentials(_) => AdminRoute::InvalidateCredentials,
            Self::Gateways => AdminRoute::Gateways,
            Self::RevokeAppClient(_) => AdminRoute::RevokeAppClient,
            Self::RemoveCredentialBindings { .. } => AdminRoute::RemoveCredentialBindings,
        }
    }

    /// The JSON body, for the one request that carries one. Every other admin action is its path.
    fn body(&self) -> Option<Vec<u8>> {
        match self {
            Self::InvalidateCredentials(scope) => Some(scope.body()),
            Self::RevokeAppClient(identity) => Some(
                serde_json::json!({ "identity": identity })
                    .to_string()
                    .into_bytes(),
            ),
            _ => None,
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
            // `limit` is always sent: it is what bounds the answer, and siphon-sip retains several times
            // more than this. A level the operator did not choose is left off rather than sent as a word
            // siphon-sip might not recognise — it rounds an unknown one up to every level, which is the
            // safe direction but not one to rely on.
            Self::Logs { level, before } => {
                let mut path = format!("/admin/logs?limit={MAX_LOG_RECORDS}");
                if let Some(level) = level {
                    path.push_str(&format!("&level={}", query_value(level)));
                }
                if let Some(before) = before {
                    path.push_str(&format!("&before={before}"));
                }
                path
            }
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
            // No parameter, so nothing to encode.
            Self::RefreshRegistrants => "/admin/registrants/refresh".to_owned(),
            Self::RefreshGateways => "/admin/gateways/refresh".to_owned(),
            // What to drop is in the body.
            Self::InvalidateCredentials(_) => "/admin/auth/cache/invalidate".to_owned(),
            Self::Gateways => "/admin/gateways".to_owned(),
            // Which identity is in the body.
            Self::RevokeAppClient(_) => "/admin/app_clients/revoke".to_owned(),
            // Both parameters are query values (siphon-sip v1.25.0 refuses an unknown one with a 400 that
            // names it, so nothing else is ever sent), encoded because `&` or `=` in a username would
            // otherwise add a parameter nobody asked for.
            Self::RemoveCredentialBindings {
                auth_username,
                realm,
            } => format!(
                "/admin/registrations?auth_username={}&realm={}",
                query_value(auth_username),
                query_value(realm)
            ),
        }
    }
}

/// Which cached credential lookups to drop.
///
/// siphon-sip keys its cache by realm and username (and hash column), so the same extension number in two
/// organisations is two entries, and a username is never sent without its realm: siphon-sip refuses that
/// shape rather than guess which realm was meant.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CachedCredentials {
    /// Everything this siphon-sip has cached.
    Everything,
    /// Every user of one realm.
    Realm(String),
    /// One user of one realm, every hash column of it.
    User { realm: String, username: String },
}

impl CachedCredentials {
    /// The body siphon-sip's route reads: `{}`, `{"realm"}` or `{"realm","username"}`. It refuses an unknown
    /// field rather than widen the flush, so nothing else is ever sent.
    fn body(&self) -> Vec<u8> {
        let value = match self {
            Self::Everything => serde_json::json!({}),
            Self::Realm(realm) => serde_json::json!({ "realm": realm }),
            Self::User { realm, username } => {
                serde_json::json!({ "realm": realm, "username": username })
            }
        };
        value.to_string().into_bytes()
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

/// Percent-encode one query-string value.
///
/// The same encoding as [`path_segment`] and for the same reason, kept separate because the hazard is a
/// different one: `&` and `=` in a value would add a parameter rather than break a route, so a word that
/// reached here unencoded could set a filter nobody asked for.
fn query_value(value: &str) -> String {
    path_segment(value)
}

/// One binding [`SipAdmin::drop_credential_bindings`] removed.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RemovedBinding {
    /// The address of record it was under, as siphon-sip keys it.
    pub aor: String,
    /// Its Contact URI.
    pub uri: String,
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
/// **An empty list here means the store exists and nothing is banned, and that is now a fact rather than an
/// inference.** At v1.12.0 `GET /admin/bans` answers **404** with `auto-ban not enabled` when
/// `failed_auth_ban` is not configured, which [`SipAdmin::bans`] reads as
/// [`SipAdminError::AutoBanOff`] — so the two cases never arrive in the same shape and this type only ever
/// carries the one that is a list. `security.banned_ips` in `metrics.json` discriminates too, as `null`
/// rather than `0`.
///
/// Until 1.12.0 both cases were `[]` and nothing on the read side told them apart, so this type carried the
/// list and said nothing it could not know, and "nothing is blocked" rested on siphon-pbx having rendered
/// `security.failed_auth_ban` itself. It still renders it, which is why a live box answers 200; the 404 is
/// what a siphon-sip somebody else configured now says for itself.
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
    /// Position in siphon-sip's log, increasing by one per record captured and restarting at 0 with the
    /// process: the cursor siphon-sip pages backwards by (`before`). It offers no forward cursor, so
    /// following is a re-read of the newest page that drops what a reader already has by this number.
    /// Zero from a siphon-sip too old to number its records.
    #[serde(default)]
    pub seq: u64,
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

/// One page of siphon-sip's retained log, and what it is not.
///
/// **This is not scrollback and must not be shown as any.** siphon-sip holds two bounded rings in its own
/// memory — the warnings, and the levels beneath them down to the `retain_level` siphon-pbx renders — drops
/// the oldest as new ones arrive, and starts empty on every restart. This carries the newest
/// [`MAX_LOG_RECORDS`] of them that matched.
///
/// **[`Self::retained_level`] is what makes an empty page readable.** Without it, nothing distinguishes "no
/// warnings, which is health" from "nothing was kept at all".
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RetainedLog {
    /// How many records siphon-sip holds across both rings, which is not how many are below: this page is
    /// bounded and may be filtered. siphon-sip's own count, not a length of what arrived.
    pub retained: usize,
    /// The lowest level siphon-sip kept, as it reports it: `WARN` when no `retain_level` is configured,
    /// otherwise that level. Upper case, siphon-sip's own spelling.
    pub retained_level: String,
    /// How many log-tail streams are attached to siphon-sip right now, out of
    /// [`crate::siphon_sip::ADMIN_LOG_MAX_STREAMS`].
    pub streams: usize,
    /// Oldest first, as siphon-sip orders them.
    pub records: Vec<LogRecord>,
    /// True when there are older matching records this page does not hold — siphon-sip's own answer, or this
    /// client's own cut if siphon-sip ever sent more than it was asked for. Either way the view can say the
    /// page is not all of it.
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

/// What one reconcile pass did, as siphon-sip reports it.
///
/// Worth carrying rather than discarding: `rejected` is how a trunk siphon-sip would not take shows up,
/// and it is the only place that is visible. A row whose address of record a static entry already holds
/// is counted there, which is the failure this whole provisioning path is arranged to avoid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub struct RefreshReport {
    #[serde(default)]
    pub added: usize,
    #[serde(default)]
    pub updated: usize,
    #[serde(default)]
    pub removed: usize,
    #[serde(default)]
    pub rejected: usize,
}

/// One gateway group as siphon-sip's OPTIONS prober sees it: a trunk's carrier, named by the trunk's id.
///
/// Only what a health pill needs is read; siphon-sip also reports the algorithm, the inbound limit and each
/// destination's address, weight and priority, which are left to be ignored. A group siphon-sip could not
/// build a destination for (a host that does not resolve) is not reported as down: it is reported with
/// `total: 0`, or not at all.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GatewayGroup {
    /// The group name: a trunk's id, or the Teams group.
    pub name: String,
    /// How many destinations are currently healthy.
    #[serde(default)]
    pub up: u32,
    /// How many destinations siphon-sip built for the group.
    #[serde(default)]
    pub total: u32,
    /// How many consecutive OPTIONS go unanswered before a destination is marked down.
    #[serde(default)]
    pub failure_threshold: u32,
    #[serde(default)]
    pub destinations: Vec<GatewayDestination>,
}

impl GatewayGroup {
    /// Whether no destination answers yet because siphon-sip has not had a probe answer from any of them
    /// since it built them: at least one is still `unknown`. From siphon-sip 1.30.0 such a destination is not
    /// healthy (and so not counted in `up`), but it is not down either: a node that just started, or a trunk
    /// just saved, reads like this until its first probe round trip. siphon-sip still routes to it, as a last
    /// resort, so reading it as down would say a trunk is broken when nothing is known about it yet.
    pub fn awaiting_first_probe(&self) -> bool {
        self.destinations
            .iter()
            .any(|destination| destination.state == Some(DestinationState::Unknown))
    }

    /// The most OPTIONS in a row any destination has missed.
    pub fn checks_missed(&self) -> u32 {
        self.destinations
            .iter()
            .map(|destination| destination.checks_missed)
            .max()
            .unwrap_or(0)
    }
}

/// One destination of a [`GatewayGroup`].
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GatewayDestination {
    pub uri: String,
    #[serde(default)]
    pub healthy: bool,
    /// Consecutive OPTIONS that went unanswered.
    #[serde(default)]
    pub checks_missed: u32,
    /// What siphon-sip makes of the destination, from 1.30.0; absent from an older siphon-sip.
    #[serde(default)]
    pub state: Option<DestinationState>,
}

/// One destination's health as siphon-sip reports it beside `healthy` (siphon-sip 1.30.0 and later).
#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DestinationState {
    /// Its group is probed and no probe of it has answered yet.
    Unknown,
    /// It answers its probes.
    Up,
    /// It stopped answering, or never answered its first probe.
    Down,
    /// Its group is not health-checked, so siphon-sip takes it as up.
    Unprobed,
    /// A state this version does not know, from a later siphon-sip.
    #[serde(other)]
    Other,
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

    /// Every gateway group siphon-sip probes, sorted by name, with its health.
    ///
    /// This node's own view: every node's siphon-sip probes on its own.
    pub async fn gateways(&self) -> Result<Vec<GatewayGroup>, SipAdminError> {
        self.json(AdminRequest::Gateways).await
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

    /// Remove every binding this siphon-sip holds for extension `username` in `realm`, whatever spelling of
    /// the address of record the phone registered under (a phone on TLS registers with the transport port
    /// in it). Returns the addresses of record it dropped, none when the phone is not registered here.
    ///
    /// This is how an extension whose registration was switched off stops being reachable at once, not
    /// when its binding lapses. It goes through the registration list rather than building the address,
    /// because the drop route wants the registrar's own key, which only the list prints.
    pub async fn drop_extension_bindings(
        &self,
        username: &str,
        realm: &str,
    ) -> Result<Vec<String>, SipAdminError> {
        self.drop_bindings_where(
            |user, domain| user == username && domain == realm,
            "dropped the binding of an extension whose registration was switched off, or that was deleted",
        )
        .await
    }

    /// Remove every binding this siphon-sip holds under `realm`, whichever user registered it. Returns the
    /// addresses of record it dropped.
    ///
    /// This is how a SIP domain no organisation holds any more (deleted, or moved to another domain) stops
    /// reaching its phones at once, before another organisation can take the domain and be rung at them.
    pub async fn drop_realm_bindings(&self, realm: &str) -> Result<Vec<String>, SipAdminError> {
        self.drop_bindings_where(
            |_, domain| domain == realm,
            "dropped a binding under a SIP domain no organisation holds any more",
        )
        .await
    }

    /// Drop each address of record the registration list prints whose user and domain `held` accepts, once,
    /// saying `why` for each. The wording is what operators and the telephony e2e read in the log.
    async fn drop_bindings_where(
        &self,
        held: impl Fn(&str, &str) -> bool,
        why: &str,
    ) -> Result<Vec<String>, SipAdminError> {
        let mut dropped: Vec<String> = Vec::new();
        for binding in self.registrations().await? {
            let held_for_it = crate::registrations::parse_aor(&binding.aor)
                .is_some_and(|(user, domain)| held(&user, domain.as_str()));
            if !held_for_it || dropped.contains(&binding.aor) {
                continue;
            }
            self.send_expecting_ok(AdminRequest::DropRegistration(binding.aor.clone()))
                .await?;
            tracing::info!(aor = %binding.aor, "{why}");
            dropped.push(binding.aor);
        }
        Ok(dropped)
    }

    /// Remove every binding the credential `auth_username` registered in `realm`, under whichever address of
    /// record it did, and say which went. Nothing registered with it is a 404 from siphon-sip, which is
    /// not a failure here: there was nothing to remove, which is what the caller wanted. That is how a
    /// revoked or expired device stops being reachable at once, while the extension's other devices, which
    /// registered with other usernames, keep their bindings.
    ///
    /// The removal goes through siphon-sip's own de-REGISTER path, so the registration events and the
    /// control plane report it like any other.
    pub async fn drop_credential_bindings(
        &self,
        auth_username: &str,
        realm: &str,
    ) -> Result<Vec<RemovedBinding>, SipAdminError> {
        #[derive(Deserialize)]
        struct Removed {
            #[serde(default)]
            removed: Vec<RemovedBinding>,
        }
        let request = AdminRequest::RemoveCredentialBindings {
            auth_username: auth_username.to_owned(),
            realm: realm.to_owned(),
        };
        let response = self.send(request.clone()).await?;
        match response.status {
            200 => {
                let removed = self.decode::<Removed>(&request, &response)?.removed;
                tracing::info!(
                    %auth_username,
                    %realm,
                    bindings = removed.len(),
                    "removed the bindings of a credential that was revoked or expired"
                );
                Ok(removed)
            }
            404 => Ok(Vec::new()),
            _ => Err(self.refusal(&request, &response)),
        }
    }

    /// The sources currently banned, or [`SipAdminError::AutoBanOff`] when siphon-sip is not watching.
    pub async fn bans(&self) -> Result<Bans, SipAdminError> {
        let request = AdminRequest::Bans;
        let response = self.send(request.clone()).await?;
        // 404 here is the ban store not existing, which is a configuration this siphon-pbx did not render —
        // said as itself rather than as "not found", which would read as a missing endpoint on a siphon-sip
        // too old to have it. Before v1.12.0 both cases were `[]` and nothing told them apart; see `Bans`.
        if response.status == 404 {
            return Err(SipAdminError::AutoBanOff {
                detail: message_in(&response.body).unwrap_or_else(|| {
                    "set security.failed_auth_ban in siphon-sip's configuration".to_owned()
                }),
            });
        }
        if response.status != 200 {
            return Err(self.refusal(&request, &response));
        }
        Ok(Bans {
            banned: self.decode(&request, &response)?,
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

    /// Make siphon-sip re-read the trunks siphon-pbx serves it and reconcile now.
    ///
    /// What turns the poll interval into a backstop: a trunk saved in the UI is live in about the time
    /// the request takes, instead of landing up to `refresh_secs` later.
    ///
    /// **Asking for this cannot introduce anything siphon-pbx did not author.** It makes siphon-sip
    /// re-read siphon-pbx's own answer, so the worst it can do is converge sooner on the state
    /// siphon-pbx already wanted. That is what separates it from the admin routes this client
    /// deliberately cannot reach, which change siphon-sip behind the configuration siphon-pbx renders.
    pub async fn refresh_registrants(&self) -> Result<RefreshReport, SipAdminError> {
        self.refresh(AdminRequest::RefreshRegistrants, "registrant source")
            .await
    }

    /// The same for the carriers a call goes out through. One trunk write changes both answers, so a
    /// refresh of one without the other would leave egress on the slow path.
    pub async fn refresh_gateways(&self) -> Result<RefreshReport, SipAdminError> {
        self.refresh(AdminRequest::RefreshGateways, "carriers")
            .await
    }

    /// Make siphon-sip drop the cached credential lookups `scope` names, so the next digest from those
    /// phones is checked against the `sip_credentials` view as it is now.
    ///
    /// Like a refresh, this cannot introduce anything siphon-pbx did not author: dropping a cached copy only
    /// makes siphon-sip read siphon-pbx's own view again.
    pub async fn invalidate_credentials(
        &self,
        scope: &CachedCredentials,
    ) -> Result<(), SipAdminError> {
        let request = AdminRequest::InvalidateCredentials(scope.clone());
        let response = self.send(request.clone()).await?;
        match response.status {
            204 | 200 => Ok(()),
            // siphon-sip's own answer when it caches nothing, said as itself rather than as a missing route.
            404 => Err(SipAdminError::NoCredentialCache {
                detail: message_in(&response.body)
                    .unwrap_or_else(|| "no credential cache".to_owned()),
            }),
            _ => Err(self.refusal(&request, &response)),
        }
    }

    /// End every app session `identity` has on this siphon-sip, and say how many there were.
    ///
    /// What makes taking an Arnacon line away take effect at once rather than at the session's own end: a
    /// session already up rides the data channel its signed offer set up, and siphon-sip rechecks it only
    /// when it places a call. Like a credential flush this introduces nothing siphon-pbx did not author: it
    /// only ends what siphon-pbx's own bindings no longer allow.
    pub async fn revoke_app_client(&self, identity: &str) -> Result<u64, SipAdminError> {
        #[derive(serde::Deserialize)]
        struct Revoked {
            closed: u64,
        }
        let request = AdminRequest::RevokeAppClient(identity.to_owned());
        let response = self.send(request.clone()).await?;
        match response.status {
            200 => Ok(self.decode::<Revoked>(&request, &response)?.closed),
            // siphon-sip's own answer when no app-client listener runs, said as itself.
            404 => Err(SipAdminError::NoAppListener {
                detail: message_in(&response.body)
                    .unwrap_or_else(|| "app clients not enabled".to_owned()),
            }),
            _ => Err(self.refusal(&request, &response)),
        }
    }

    /// One provisioning refresh, reading the two answers that are not simply success or failure.
    async fn refresh(
        &self,
        request: AdminRequest,
        what: &'static str,
    ) -> Result<RefreshReport, SipAdminError> {
        let response = self.send(request.clone()).await?;
        match response.status {
            200 => self.decode(&request, &response),
            // Upstream answers 501 when the node reads that source from its own file. Said as itself,
            // because "not implemented" would read as a siphon-sip too old to have the endpoint.
            501 => Err(SipAdminError::NothingToRefresh {
                what,
                detail: message_in(&response.body).unwrap_or_else(|| {
                    "siphon-pbx renders backend: http for it, so this disagreement is between the                      rendered file and the running process"
                        .to_owned()
                }),
            }),
            // 502 is siphon-sip failing to read siphon-pbx, with its live set left alone. The estate is
            // intact, so this is a warning and the poll is the retry.
            502 => Err(SipAdminError::SourceUnreadable {
                what,
                detail: message_in(&response.body)
                    .unwrap_or_else(|| "siphon-sip gave no reason".to_owned()),
            }),
            _ => Err(self.refusal(&request, &response)),
        }
    }

    /// One page of siphon-sip's retained log, bounded by what this client asks for as well as by what it
    /// accepts.
    ///
    /// `level` is the lowest severity to return; `None` is every level siphon-sip retained. It is passed to
    /// siphon-sip rather than applied here, so the bounded page is the newest matching records rather than
    /// the newest records that then mostly get discarded.
    ///
    /// `before` is siphon-sip's own page cursor: the `seq` of the oldest record already read, so the page is
    /// the newest matching records below it. `None` is the newest page.
    pub async fn retained_log(
        &self,
        level: Option<&str>,
        before: Option<u64>,
    ) -> Result<RetainedLog, SipAdminError> {
        let request = AdminRequest::Logs {
            level: level.map(str::to_owned),
            before,
        };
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
        // siphon-sip orders its rings oldest first, so the newest records are at the END. Cutting from the
        // front would keep the oldest and drop exactly the ones a reader opened the page for. The request
        // carries `limit`, so siphon-sip has already cut the same way; this is the ceiling applied again to
        // what actually arrived rather than trusted, because the ring upstream is now several times larger
        // than the page.
        let mut records = body.records;
        let over = records.len().saturating_sub(MAX_LOG_RECORDS);
        if over > 0 {
            records.drain(..over);
        }
        let records = records.into_iter().map(LogRecord::bounded).collect();
        Ok(RetainedLog {
            // siphon-sip's own count of what it holds, not the length of this page: with a filter and a
            // limit those are different numbers, and the one worth showing is how much there is.
            retained: body.retained,
            retained_level: body.retained_level,
            streams: body.streams,
            records,
            truncated: body.truncated || over > 0,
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
        let built = match (route.method(), request.body()) {
            ("DELETE", _) => Request::delete(&url),
            ("POST", Some(body)) => Request::post(&url, "application/json", body),
            ("POST", None) => Request::post_empty(&url),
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
        if response.status == 403 && route == AdminRoute::Logs {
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
    ///
    /// `auto-ban not enabled` reaches here from lifting a ban, which is an operator's own action and reads
    /// correctly as a refusal of it. The same words on a *read* of the ban list are a statement about the
    /// deployment rather than about the request, so they are lifted out before this is reached — see
    /// [`SipAdmin::bans`].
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
///
/// Defaulted throughout for the same reason [`Binding`] is: siphon-sip builds this with `serde_json::json!`,
/// so a field it stops sending must not stop the page from being read. `retained_level` defaults to what
/// siphon-sip reports when nothing below WARN is retained, which is the conservative reading of silence.
///
/// **Those defaults are what make a siphon-sip rollback safe, and it was checked rather than hoped for.**
/// Before v1.12.0 this body carried neither `retained_level` nor `truncated`, and `retained` was the length
/// of the answer rather than a count of what was held; the query parameters did not exist and were ignored.
/// So an older siphon-sip under this client yields `WARN` (which is exactly what such a node retains), a
/// page bounded by this client's own ceiling, and a pane that says warnings — correct on every count, with
/// nothing to special-case. The older release also does not refuse the `retain_level` siphon-pbx renders:
/// its `admin.log_tail` config is not `deny_unknown_fields`, so the keys it does not know are ignored.
#[derive(Deserialize)]
struct LogsBody {
    #[serde(default)]
    retained: usize,
    #[serde(default = "warn_level")]
    retained_level: String,
    #[serde(default)]
    streams: usize,
    #[serde(default)]
    records: Vec<LogRecord>,
    /// siphon-sip's own answer to "is there more before this page".
    #[serde(default)]
    truncated: bool,
}

/// The level siphon-sip retains with no `retain_level` configured, in its own spelling.
fn warn_level() -> String {
    "WARN".to_owned()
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
    /// A stand-in for siphon-sip's admin API on a real socket, answering `answers` in order.
    ///
    /// A real listener rather than a mock, because what is under test is the request that leaves: the
    /// method, the path and the bearer header are the three things a wrong guess about siphon-sip's
    /// router would get wrong, and a mock of this client would assert them against itself. Each
    /// `https::send` opens its own connection, so one accept is one request.
    fn serving(answers: Vec<(u16, &'static str)>) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let base_url = format!("http://{}", listener.local_addr().expect("its address"));
        let heads: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let recorded = Arc::clone(&heads);
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            for (status, body) in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                // The head, then the body its Content-Length announces (a refresh sends none, a flush of
                // cached credentials sends the JSON naming what to drop), recorded as one string.
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut byte) {
                        Ok(1) => head.push(byte[0]),
                        _ => break,
                    }
                }
                let length = String::from_utf8_lossy(&head)
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                let mut request_body = vec![0u8; length];
                let _ = stream.read_exact(&mut request_body);
                head.extend_from_slice(&request_body);
                recorded
                    .lock()
                    .expect("the recorded heads")
                    .push(String::from_utf8_lossy(&head).into_owned());
                let reason = if status == 200 { "OK" } else { "Refused" };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.flush();
            }
        });
        (base_url, heads)
    }

    const A_PASS: &str = r#"{"refreshed":true,"added":1,"updated":2,"removed":3,"rejected":4}"#;

    #[tokio::test]
    async fn a_refresh_asks_for_the_route_and_method_siphon_sip_registered_with_the_token() {
        let (base_url, heads) = serving(vec![(200, A_PASS), (200, A_PASS)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");

        let report = admin.refresh_registrants().await.expect("the pass");
        // The counts are carried through rather than discarded: `rejected` is the only place a trunk
        // siphon-sip would not take is visible at all.
        assert_eq!(
            report,
            RefreshReport {
                added: 1,
                updated: 2,
                removed: 3,
                rejected: 4
            }
        );
        admin.refresh_gateways().await.expect("the pass");

        let heads = heads.lock().expect("the recorded heads").clone();
        assert_eq!(heads.len(), 2, "{heads:?}");
        assert!(
            heads[0].starts_with("POST /admin/registrants/refresh HTTP/1.1\r\n"),
            "{}",
            heads[0]
        );
        assert!(
            heads[1].starts_with("POST /admin/gateways/refresh HTTP/1.1\r\n"),
            "{}",
            heads[1]
        );
        // Exactly the bearer form siphon-sip's middleware reads, on both.
        for head in &heads {
            assert!(
                head.to_ascii_lowercase()
                    .contains("authorization: bearer s3cret\r\n"),
                "{head}"
            );
        }
    }

    #[tokio::test]
    async fn a_credential_flush_names_exactly_what_to_drop_in_the_body_siphon_sip_reads() {
        // siphon-sip 1.15.1's route reads `{}`, `{"realm"}` or `{"realm","username"}`, refuses an unknown
        // field and answers 204. The body is asserted byte for byte, because a misspelt key is refused
        // there rather than widened, and a refused flush leaves a deleted phone's password working.
        let (base_url, heads) = serving(vec![(204, ""), (204, ""), (204, "")]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        for scope in [
            CachedCredentials::User {
                realm: "office.example.com".to_owned(),
                username: "201".to_owned(),
            },
            CachedCredentials::Realm("office.example.com".to_owned()),
            CachedCredentials::Everything,
        ] {
            admin
                .invalidate_credentials(&scope)
                .await
                .expect("the flush");
        }
        let heads = heads.lock().expect("the recorded heads").clone();
        assert_eq!(heads.len(), 3, "{heads:?}");
        for (head, body) in heads.iter().zip([
            r#"{"realm":"office.example.com","username":"201"}"#,
            r#"{"realm":"office.example.com"}"#,
            "{}",
        ]) {
            assert!(
                head.starts_with("POST /admin/auth/cache/invalidate HTTP/1.1\r\n"),
                "{head}"
            );
            let lowered = head.to_ascii_lowercase();
            assert!(
                lowered.contains("authorization: bearer s3cret\r\n"),
                "{head}"
            );
            assert!(
                lowered.contains("content-type: application/json\r\n"),
                "{head}"
            );
            assert!(head.ends_with(&format!("\r\n\r\n{body}")), "{head}");
        }
    }

    #[tokio::test]
    async fn the_bindings_of_one_extension_are_dropped_by_the_key_the_registrar_printed() {
        // Two bindings of 201 (one on TLS, whose key carries the port), one of 202, and one of a 201 in
        // another realm: only the first two go, by the strings the list printed.
        let (base_url, heads) = serving(vec![
            (
                200,
                r#"[{"aor":"sip:201@office.example.com"},
                    {"aor":"sip:201@office.example.com:5061"},
                    {"aor":"sip:202@office.example.com"},
                    {"aor":"sip:201@other.example.com"}]"#,
            ),
            (200, r#"{"status":"ok"}"#),
            (200, r#"{"status":"ok"}"#),
        ]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let dropped = admin
            .drop_extension_bindings("201", "office.example.com")
            .await
            .expect("the drop");
        assert_eq!(
            dropped,
            vec![
                "sip:201@office.example.com".to_owned(),
                "sip:201@office.example.com:5061".to_owned()
            ]
        );
        let heads = heads.lock().expect("the recorded heads").clone();
        assert_eq!(heads.len(), 3, "{heads:?}");
        assert!(heads[0].starts_with("GET /admin/registrations HTTP/1.1"));
        assert!(
            heads[1]
                .starts_with("DELETE /admin/registrations/sip%3A201%40office.example.com HTTP/1.1"),
            "{}",
            heads[1]
        );
        assert!(
            heads[2].contains("201%40office.example.com%3A5061"),
            "{}",
            heads[2]
        );

        // The positive control: an extension nobody registered drops nothing and sends no DELETE.
        let (base_url, heads) = serving(vec![(200, r#"[{"aor":"sip:202@office.example.com"}]"#)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        assert!(
            admin
                .drop_extension_bindings("201", "office.example.com")
                .await
                .expect("the drop")
                .is_empty()
        );
        assert_eq!(heads.lock().expect("heads").len(), 1);
    }

    #[tokio::test]
    async fn every_binding_under_a_withdrawn_realm_is_dropped_and_no_other() {
        // Two users of the realm (one on TLS, whose key carries the port) go; the same user in another
        // realm stays, by the strings the list printed.
        let (base_url, heads) = serving(vec![
            (
                200,
                r#"[{"aor":"sip:201@old.example.com"},
                    {"aor":"sip:202@old.example.com:5061"},
                    {"aor":"sip:201@other.example.com"}]"#,
            ),
            (200, r#"{"status":"ok"}"#),
            (200, r#"{"status":"ok"}"#),
        ]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let dropped = admin
            .drop_realm_bindings("old.example.com")
            .await
            .expect("the drop");
        assert_eq!(
            dropped,
            vec![
                "sip:201@old.example.com".to_owned(),
                "sip:202@old.example.com:5061".to_owned()
            ]
        );
        let heads = heads.lock().expect("the recorded heads").clone();
        assert_eq!(heads.len(), 3, "{heads:?}");
        assert!(
            heads[1]
                .starts_with("DELETE /admin/registrations/sip%3A201%40old.example.com HTTP/1.1")
        );
        assert!(
            heads[2].contains("202%40old.example.com%3A5061"),
            "{}",
            heads[2]
        );

        // The positive control: a realm nothing registered under drops nothing and sends no DELETE.
        let (base_url, heads) = serving(vec![(200, r#"[{"aor":"sip:201@other.example.com"}]"#)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        assert!(
            admin
                .drop_realm_bindings("old.example.com")
                .await
                .expect("the drop")
                .is_empty()
        );
        assert_eq!(heads.lock().expect("heads").len(), 1);
    }

    #[test]
    fn a_credential_is_percent_encoded_into_the_query_siphon_sip_reads() {
        // siphon-sip v1.25.0 reads `auth_username` and `realm` and answers 400 naming any other
        // parameter, so the spelling is asserted byte for byte.
        assert_eq!(
            AdminRequest::RemoveCredentialBindings {
                auth_username: "201-k3x9qa".to_owned(),
                realm: "office.example.com".to_owned(),
            }
            .path(),
            "/admin/registrations?auth_username=201-k3x9qa&realm=office.example.com"
        );
        // A `&` or `=` in a value would add a parameter if it went through raw.
        assert_eq!(
            AdminRequest::RemoveCredentialBindings {
                auth_username: "a&realm=b c".to_owned(),
                realm: "x.test".to_owned(),
            }
            .path(),
            "/admin/registrations?auth_username=a%26realm%3Db%20c&realm=x.test"
        );
        assert_eq!(
            AdminRequest::RemoveCredentialBindings {
                auth_username: "x".to_owned(),
                realm: "y".to_owned(),
            }
            .body(),
            None
        );
    }

    #[tokio::test]
    async fn the_bindings_of_one_credential_are_removed_and_nothing_bound_is_not_a_failure() {
        let (base_url, heads) = serving(vec![
            (
                200,
                r#"{"status":"removed","auth_username":"201-k3x9qa","removed":[{"aor":"sip:201@office.example.com","uri":"sip:201@192.0.2.10:5060"}]}"#,
            ),
            (404, r#"{"error":"not found","auth_username":"201-k3x9qa"}"#),
            (400, r#"{"error":"bad query","parameter":"user"}"#),
        ]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let removed = admin
            .drop_credential_bindings("201-k3x9qa", "office.example.com")
            .await
            .expect("the removal");
        assert_eq!(
            removed,
            vec![RemovedBinding {
                aor: "sip:201@office.example.com".to_owned(),
                uri: "sip:201@192.0.2.10:5060".to_owned()
            }]
        );
        // 404 is nothing bound: success with nothing removed.
        assert!(
            admin
                .drop_credential_bindings("201-k3x9qa", "office.example.com")
                .await
                .expect("a 404 is not a failure")
                .is_empty()
        );
        // The positive control for the 404 reading: any other refusal is still an error.
        let error = admin
            .drop_credential_bindings("201-k3x9qa", "office.example.com")
            .await
            .expect_err("a 400 is refused");
        assert!(
            matches!(error, SipAdminError::Refused { status: 400, .. }),
            "{error:?}"
        );
        let heads = heads.lock().expect("the recorded heads").clone();
        for head in &heads {
            assert!(
                head.starts_with(
                    "DELETE /admin/registrations?auth_username=201-k3x9qa&realm=office.example.com HTTP/1.1\r\n"
                ),
                "{head}"
            );
            assert!(
                head.to_ascii_lowercase()
                    .contains("authorization: bearer s3cret\r\n"),
                "{head}"
            );
        }
    }

    #[tokio::test]
    async fn an_app_identity_is_revoked_by_the_body_siphon_sip_reads_and_its_count_read_back() {
        // P34's route reads exactly `{"identity"}` (it denies unknown fields) and answers `{"closed": n}`;
        // 404 is no app-client listener at all, which is told apart from a revoke that was refused.
        let (base_url, heads) = serving(vec![
            (200, r#"{"closed":2}"#),
            (404, r#"{"error":"app clients not enabled"}"#),
            (
                400,
                r#"{"error":"the body must be {\"identity\": \"<identity>\"}"}"#,
            ),
        ]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        assert_eq!(
            admin
                .revoke_app_client("alice.example.global")
                .await
                .expect("the revoke"),
            2
        );
        let error = admin
            .revoke_app_client("alice.example.global")
            .await
            .expect_err("404");
        assert!(
            matches!(error, SipAdminError::NoAppListener { .. }),
            "{error:?}"
        );
        let error = admin
            .revoke_app_client("alice.example.global")
            .await
            .expect_err("400");
        assert!(
            matches!(error, SipAdminError::Refused { status: 400, .. }),
            "{error:?}"
        );
        let heads = heads.lock().expect("the recorded heads").clone();
        assert!(
            heads[0].starts_with("POST /admin/app_clients/revoke HTTP/1.1\r\n"),
            "{}",
            heads[0]
        );
        assert!(
            heads[0].ends_with("\r\n\r\n{\"identity\":\"alice.example.global\"}"),
            "{}",
            heads[0]
        );
    }

    #[tokio::test]
    async fn a_siphon_sip_that_caches_nothing_is_told_apart_from_a_refused_flush() {
        // 404 with siphon-sip's own words is a node running without a cache: nothing it holds is stale.
        // Anything else non-2xx is a flush that did not happen, which the caller retries.
        let (base_url, _) = serving(vec![
            (404, r#"{"error":"no credential cache"}"#),
            (400, r#"{"error":"invalid body"}"#),
        ]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let error = admin
            .invalidate_credentials(&CachedCredentials::Everything)
            .await
            .expect_err("404");
        assert!(
            matches!(error, SipAdminError::NoCredentialCache { .. }),
            "{error:?}"
        );
        let error = admin
            .invalidate_credentials(&CachedCredentials::Everything)
            .await
            .expect_err("400");
        assert!(
            matches!(error, SipAdminError::Refused { status: 400, .. }),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn a_refused_token_is_said_once_and_then_nothing_is_sent_again() {
        // The hazard this latch exists for: siphon-sip calls `record_handshake_failure` on every refused
        // admin request, feeding the same store `failed_auth_ban` uses. A trunk saved repeatedly with a
        // stale token would score siphon-pbx toward a ban of its own address.
        //
        // Two answers are queued but only one may ever be taken.
        let (base_url, heads) = serving(vec![(401, "{}"), (200, A_PASS)]);
        let admin = SipAdmin::new(&base_url, "stale").expect("a client");

        assert!(matches!(
            admin.refresh_registrants().await,
            Err(SipAdminError::Unauthorized)
        ));
        // Latched: refused without going near the socket, and the same for the other source and for
        // every read, since the latch is the client's and not one route's.
        assert!(matches!(
            admin.refresh_registrants().await,
            Err(SipAdminError::Unauthorized)
        ));
        assert!(matches!(
            admin.refresh_gateways().await,
            Err(SipAdminError::Unauthorized)
        ));
        assert!(matches!(
            admin.registrations().await,
            Err(SipAdminError::Unauthorized)
        ));
        assert_eq!(
            heads.lock().expect("the recorded heads").len(),
            1,
            "a refused token must be presented once and never again"
        );
    }

    #[tokio::test]
    async fn a_node_reading_its_own_file_and_a_source_it_cannot_read_are_told_apart() {
        // Both are non-200 and neither is a wrong token, and they call for different things: 501 is this
        // deployment disagreeing with itself about where siphon-sip reads its trunks, which will not fix
        // itself; 502 is siphon-sip failing to read siphon-pbx with its live set untouched, which the
        // next poll retries. Flattening them into one error would hide the first behind the second.
        let (base_url, _) = serving(vec![(501, r#"{"error":"registrant.backend is static"}"#)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let error = admin.refresh_registrants().await.expect_err("501");
        assert!(
            matches!(error, SipAdminError::NothingToRefresh { .. }),
            "{error:?}"
        );
        // And it says which source, because the message is what an operator acts on.
        assert!(error.to_string().contains("registrant source"), "{error}");

        let (base_url, _) = serving(vec![(502, r#"{"error":"connection refused"}"#)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let error = admin.refresh_gateways().await.expect_err("502");
        assert!(
            matches!(error, SipAdminError::SourceUnreadable { .. }),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("kept what it already had"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_refresh_nobody_is_listening_for_is_an_error_and_not_a_panic() {
        // What a trunk saved while siphon-sip is restarting reaches. It must be an ordinary error: the
        // poll applies the change a little later, and the save has already happened either way.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let address = listener.local_addr().expect("its address");
        drop(listener);
        let admin = SipAdmin::new(&format!("http://{address}"), "s3cret").expect("a client");
        assert!(matches!(
            admin.refresh_registrants().await,
            Err(SipAdminError::Unreachable(_))
        ));
        // And the whole pass swallows it, because nothing upstream of it can do anything about it.
        super::super::refresh::refresh_once(&admin).await;
    }

    fn number(route: AdminRoute) -> u8 {
        match route {
            AdminRoute::Health => 0,
            AdminRoute::Ready => 1,
            AdminRoute::MetricsJson => 2,
            AdminRoute::Logs => 3,
            AdminRoute::Registrations => 4,
            AdminRoute::DropRegistration => 5,
            AdminRoute::Bans => 6,
            AdminRoute::Unban => 7,
            AdminRoute::Calls => 8,
            AdminRoute::HangUpCall => 9,
            AdminRoute::RefreshRegistrants => 10,
            AdminRoute::RefreshGateways => 11,
            AdminRoute::InvalidateCredentials => 12,
            AdminRoute::Gateways => 13,
            AdminRoute::RevokeAppClient => 14,
            AdminRoute::RemoveCredentialBindings => 15,
        }
    }

    /// What `GET /admin/gateways` really answered on siphon-sip 1.15.3 (anonymised: RFC 5737 and `.test`).
    const CAPTURED_GATEWAYS: &str = include_str!("../../tests/fixtures/siphon_sip_gateways.json");

    #[test]
    fn the_gateway_list_siphon_sip_really_sent_reads_back_whole() {
        let groups: Vec<GatewayGroup> =
            serde_json::from_str(CAPTURED_GATEWAYS).expect("the capture");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "0b8f4d9e-2c1a-4f3b-9e6d-7a5c3b1e2f40");
        assert_eq!((groups[0].up, groups[0].total), (1, 1));
        assert_eq!(groups[0].failure_threshold, 3);
        assert_eq!(groups[0].destinations.len(), 1);
        assert_eq!(groups[0].destinations[0].uri, "sip:sip.carrier-a.test:5060");
        assert!(groups[0].destinations[0].healthy);
        assert_eq!(groups[0].checks_missed(), 0);
        assert_eq!(groups[1].destinations[0].uri, "sip:192.0.2.10:5060");
    }

    #[test]
    fn a_group_with_no_destinations_and_a_down_group_read_as_what_they_are() {
        // DERIVED, not captured: the captured shape with `total` and `up` zeroed and the destination list
        // emptied (a host siphon-sip could not resolve), and with the first destination unhealthy after
        // two missed OPTIONS (a carrier that stopped answering).
        let mut value: serde_json::Value = serde_json::from_str(CAPTURED_GATEWAYS).expect("json");
        value[0]["up"] = 0.into();
        value[0]["destinations"][0]["healthy"] = false.into();
        value[0]["destinations"][0]["checks_missed"] = 2.into();
        value[1]["up"] = 0.into();
        value[1]["total"] = 0.into();
        value[1]["destinations"] = serde_json::json!([]);
        let groups: Vec<GatewayGroup> = serde_json::from_value(value).expect("the derived shape");
        assert_eq!((groups[0].up, groups[0].total), (0, 1));
        assert_eq!(groups[0].checks_missed(), 2);
        assert!(!groups[0].destinations[0].healthy);
        assert_eq!((groups[1].up, groups[1].total), (0, 0));
        assert_eq!(groups[1].checks_missed(), 0);
    }

    #[test]
    fn a_destination_no_probe_has_answered_yet_is_awaited_not_down() {
        // DERIVED, not captured: the captured shape with the `state` field siphon-sip 1.30.0 writes beside
        // `healthy` (`gateways_json` in its src/admin/mod.rs at v1.30.0): a destination of a probed group that
        // has not answered a probe yet is `healthy: false` and `state: "unknown"`, so `up` counts it out.
        let mut value: serde_json::Value = serde_json::from_str(CAPTURED_GATEWAYS).expect("json");
        value[0]["up"] = 0.into();
        value[0]["destinations"][0]["healthy"] = false.into();
        value[0]["destinations"][0]["state"] = "unknown".into();
        value[1]["up"] = 0.into();
        value[1]["destinations"][0]["healthy"] = false.into();
        value[1]["destinations"][0]["state"] = "down".into();
        value[1]["destinations"][0]["checks_missed"] = 1.into();
        let groups: Vec<GatewayGroup> = serde_json::from_value(value).expect("the derived shape");
        assert_eq!(
            groups[0].destinations[0].state,
            Some(DestinationState::Unknown)
        );
        assert!(groups[0].awaiting_first_probe());
        // Positive control: a group whose destination went down on its first failed probe is not awaited.
        assert_eq!(
            groups[1].destinations[0].state,
            Some(DestinationState::Down)
        );
        assert!(!groups[1].awaiting_first_probe());
    }

    #[test]
    fn a_gateway_list_from_before_destination_states_reads_as_it_did() {
        // The capture is siphon-sip 1.15.3's, which writes no `state`: nothing is awaited and `healthy`
        // alone decides, as before.
        let groups: Vec<GatewayGroup> =
            serde_json::from_str(CAPTURED_GATEWAYS).expect("the capture");
        assert_eq!(groups[0].destinations[0].state, None);
        assert!(!groups[0].awaiting_first_probe());
        // A state a later siphon-sip adds is read as other, not refused.
        let mut value: serde_json::Value = serde_json::from_str(CAPTURED_GATEWAYS).expect("json");
        value[0]["destinations"][0]["state"] = "draining".into();
        let groups: Vec<GatewayGroup> = serde_json::from_value(value).expect("an unknown state");
        assert_eq!(
            groups[0].destinations[0].state,
            Some(DestinationState::Other)
        );
    }

    #[tokio::test]
    async fn the_gateway_list_is_asked_for_with_a_get_and_the_token() {
        let (base_url, heads) = serving(vec![(200, CAPTURED_GATEWAYS)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        let groups = admin.gateways().await.expect("the list");
        assert_eq!(groups.len(), 2);
        let heads = heads.lock().expect("the recorded heads").clone();
        assert!(
            heads[0].starts_with("GET /admin/gateways HTTP/1.1\r\n"),
            "{}",
            heads[0]
        );
        assert!(
            heads[0]
                .to_ascii_lowercase()
                .contains("authorization: bearer s3cret\r\n")
        );
    }

    #[tokio::test]
    async fn a_gateway_list_that_is_not_a_list_is_malformed_not_empty() {
        // Positive control is the test above: the same call reads a real list. An object is refused
        // rather than read as "no groups", which would be a plausible zero.
        let (base_url, _heads) = serving(vec![(200, r#"{"gateways":[]}"#)]);
        let admin = SipAdmin::new(&base_url, "s3cret").expect("a client");
        assert!(matches!(
            admin.gateways().await,
            Err(SipAdminError::Malformed { .. })
        ));
    }

    #[test]
    fn all_holds_every_route_exactly_once() {
        let mut numbers: Vec<u8> = AdminRoute::ALL.iter().copied().map(number).collect();
        numbers.sort_unstable();
        assert_eq!(numbers, (0..=15).collect::<Vec<u8>>());
    }

    #[test]
    fn nothing_this_client_can_ask_for_reaches_drain_or_any_other_way_to_change_siphon_sip() {
        // siphon-sip really serves `POST /admin/drain` and `DELETE /admin/drain` at v1.11.1, and a drain
        // stops it admitting new calls — every inbound call, for as long as nobody notices. It also
        // serves a script reload and a gateway up/down, both of which would change behaviour behind the
        // configuration siphon-pbx renders. None of them is reachable from here, and that is a decision
        // this test holds rather than an accident of the API being small.
        //
        // **`gateways` is banned by its dangerous path rather than by its name**, and `refresh` is not
        // banned at all any more. Both were blunt: siphon-sip serves two unrelated things under
        // `gateways`, and the one that matters is `/admin/gateways/{group}/{destination}/{action}`, which
        // marks a carrier up or down underneath the configuration siphon-pbx renders. A provisioning
        // refresh is the opposite of that — it makes siphon-sip re-read siphon-pbx's *own* answer, so the
        // most it can do is converge sooner on the state siphon-pbx already wanted, and it cannot
        // introduce anything siphon-pbx did not author. The exact-set assertion below is what replaces
        // the two substrings, and it is stricter: a mutating route added later fails this test by name
        // instead of slipping through for want of a banned word.
        for route in AdminRoute::ALL {
            for forbidden in [
                "drain",
                "script",
                "reload",
                "capture",
                "search",
                "gateways/{",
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

        // Every route that changes anything on siphon-sip, named exactly. Add a mutating route and this
        // fails until somebody writes it down here, which is the point: the substring bans above can only
        // catch a word that was thought of in advance, and this catches whatever was not.
        //
        // Six, not three. The two provisioning refreshes were added deliberately: each one makes
        // siphon-sip re-read an answer siphon-pbx itself serves, so neither can put siphon-sip into a
        // state siphon-pbx did not ask for, which is the line the other three sit on the far side of. The
        // credential flush is on the same side of that line: dropping a cached lookup only makes
        // siphon-sip read siphon-pbx's own `sip_credentials` view again.
        let mut changing: Vec<&str> = AdminRoute::ALL
            .iter()
            .filter(|route| route.changes_something())
            .map(|route| route.template())
            .collect();
        changing.sort_unstable();
        assert_eq!(
            changing,
            [
                "/admin/app_clients/revoke",
                "/admin/auth/cache/invalidate",
                "/admin/bans/{ip}",
                "/admin/calls/{call_id}/hangup",
                "/admin/gateways/refresh",
                "/admin/registrants/refresh",
                "/admin/registrations/{aor}",
                "/admin/registrations?auth_username={auth_username}&realm={realm}",
            ]
        );
        // And nothing else claims to be harmless while reaching a POST or a DELETE.
        for route in AdminRoute::ALL {
            if route.method() != "GET" {
                assert!(
                    route.changes_something(),
                    "{route:?} is not a GET but says it changes nothing"
                );
            }
        }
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
            (AdminRoute::Logs, "GET"),
            (AdminRoute::MetricsJson, "GET"),
            (AdminRoute::Health, "GET"),
            (AdminRoute::Ready, "GET"),
            (AdminRoute::RefreshRegistrants, "POST"),
            (AdminRoute::RefreshGateways, "POST"),
            (AdminRoute::InvalidateCredentials, "POST"),
            (AdminRoute::Gateways, "GET"),
            (AdminRoute::RevokeAppClient, "POST"),
            (AdminRoute::RemoveCredentialBindings, "DELETE"),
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

    /// A stub siphon-sip: one plain HTTP/1.1 request, answered with `status` and `body`, and a client
    /// pointed at it plus the request line it read.
    ///
    /// Written here rather than reached for from `https`'s own tests because the two want different things:
    /// that one asserts how a request is framed, this one drives [`SipAdmin`] against answers a real
    /// siphon-sip gives — a 404 where this client must not say "not found", and the query string it is
    /// supposed to be sending. Neither is reachable without a socket to answer on.
    async fn stub_siphon_sip(
        status: &str,
        body: impl Into<String>,
    ) -> (SipAdmin, tokio::sync::oneshot::Receiver<String>) {
        let body: String = body.into();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub");
        let address = listener
            .local_addr()
            .expect("the stub's address")
            .to_string();
        let answer = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            // A GET has no body, so the head is the whole request: read until the blank line.
            let mut seen = Vec::new();
            let mut buffer = [0u8; 4096];
            while !String::from_utf8_lossy(&seen).contains("\r\n\r\n") {
                match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => seen.extend_from_slice(&buffer[..count]),
                }
            }
            let _ = stream.write_all(&answer).await;
            let _ = stream.flush().await;
            let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
        });
        let client =
            SipAdmin::new(&format!("http://{address}"), "a-token").expect("a client for the stub");
        (client, receiver)
    }

    #[tokio::test]
    async fn a_ban_store_siphon_sip_does_not_have_reads_as_not_watching_rather_than_as_nothing_banned()
     {
        // **The behaviour change in siphon-sip 1.12.0, absorbed.** `GET /admin/bans` answers 404 when
        // `failed_auth_ban` is not configured, where it used to answer `[]` — indistinguishable from the
        // healthy empty list, which is why the old `Bans` documentation said the two could not be told
        // apart. Read as a plain refusal this would surface as "siphon-sip answered 404 to GET
        // /admin/bans", which reads as an endpoint that is not there.
        let (client, request) = stub_siphon_sip(
            "404 Not Found",
            r#"{"error":"auto-ban not enabled","detail":"set security.failed_auth_ban in siphon.yaml"}"#,
        )
        .await;
        let error = client.bans().await.expect_err("404 is not a list of bans");
        assert!(
            matches!(&error, SipAdminError::AutoBanOff { detail } if detail.contains("auto-ban not enabled")),
            "{error}"
        );
        // siphon-sip's own words reach the operator, rather than being replaced by ours.
        assert!(error.to_string().contains("failed_auth_ban"), "{error}");
        // Not one of the two that mean siphon-sip cannot be reached: it answered, and what it said was that
        // the feature is off.
        assert!(!error.is_unreachable(), "{error}");
        let seen = request.await.expect("the request the stub read");
        assert!(seen.starts_with("GET /admin/bans HTTP/1.1\r\n"), "{seen}");

        // **The positive control, without which the assertion above proves nothing.** The same call against
        // a siphon-sip that IS watching has to come back as a list, or "404 becomes AutoBanOff" would pass
        // just as well for a client that had stopped reading bans at all.
        let (client, _) = stub_siphon_sip("200 OK", "[]").await;
        let bans = client.bans().await.expect("an empty list is a reading");
        assert_eq!(bans, Bans { banned: Vec::new() });
        let (client, _) =
            stub_siphon_sip("200 OK", r#"[{"ip":"192.0.2.7","expires_remaining":1740}]"#).await;
        let bans = client.bans().await.expect("a ban is a reading");
        assert_eq!(
            bans.banned,
            vec![Ban {
                ip: "192.0.2.7".to_owned(),
                expires_remaining: 1_740,
            }]
        );
        // And a refusal that is not the 404 is still carried through as one, so widening the 404 arm did not
        // swallow the rest.
        let (client, _) = stub_siphon_sip("500 Internal Server Error", r#"{"error":"boom"}"#).await;
        let error = client.bans().await.expect_err("a 500 is not a list");
        assert!(
            matches!(&error, SipAdminError::Refused { status: 500, .. }),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_log_read_asks_for_a_bounded_page_and_hands_the_level_to_siphon_sip() {
        // The `limit` is what keeps a ring nine times larger than it used to be from becoming a nine-times
        // larger answer on every operator poll, and the `level` has to travel to siphon-sip rather than be
        // applied here: filtering after the cut would page the newest records of everything and then discard
        // most of them, which is how a warning scrolls off a page of `info`.
        let body = r#"{"retained":3,"retained_level":"INFO","returned":0,"truncated":false,"streams":0,"records":[]}"#;
        let (client, request) = stub_siphon_sip("200 OK", body).await;
        client.retained_log(None, None).await.expect("a page");
        let seen = request.await.expect("the request the stub read");
        assert!(
            seen.starts_with(&format!(
                "GET /admin/logs?limit={MAX_LOG_RECORDS} HTTP/1.1\r\n"
            )),
            "{seen}"
        );

        let (client, request) = stub_siphon_sip("200 OK", body).await;
        client
            .retained_log(Some("warn"), None)
            .await
            .expect("a page");
        let seen = request.await.expect("the request the stub read");
        assert!(
            seen.starts_with(&format!(
                "GET /admin/logs?limit={MAX_LOG_RECORDS}&level=warn HTTP/1.1\r\n"
            )),
            "{seen}"
        );

        // A level is encoded on the way out. Nothing in the console can send this, which is the point: the
        // encoding is what stops a value from adding a parameter nobody asked for if one ever could.
        let (client, request) = stub_siphon_sip("200 OK", body).await;
        client
            .retained_log(Some("warn&limit=99999"), None)
            .await
            .expect("a page");
        let seen = request.await.expect("the request the stub read");
        assert!(seen.contains("&level=warn%26limit%3D99999 "), "{seen}");
    }

    #[tokio::test]
    async fn a_log_read_below_a_cursor_sends_siphon_sips_own_before_and_reads_each_records_seq() {
        // siphon-sip pages backwards by `before=<seq>` and has no forward cursor, so these are the only
        // two things this client may send for position; anything else would be a parameter it ignores.
        let body = r#"{"retained":3,"retained_level":"INFO","returned":2,"truncated":true,"streams":0,"records":[{"seq":41,"timestamp_ms":1759000000000,"level":"WARN","target":"siphon::b2bua","message":"a"},{"seq":42,"timestamp_ms":1759000000001,"level":"WARN","target":"siphon::b2bua","message":"b"}]}"#;
        let (client, request) = stub_siphon_sip("200 OK", body).await;
        let page = client
            .retained_log(Some("warn"), Some(57))
            .await
            .expect("a page");
        let seen = request.await.expect("the request the stub read");
        assert!(
            seen.starts_with(&format!(
                "GET /admin/logs?limit={MAX_LOG_RECORDS}&level=warn&before=57 HTTP/1.1\r\n"
            )),
            "{seen}"
        );
        assert_eq!(
            page.records
                .iter()
                .map(|record| record.seq)
                .collect::<Vec<_>>(),
            vec![41, 42]
        );
        assert!(page.truncated);
    }

    #[tokio::test]
    async fn a_log_page_reports_the_level_siphon_sip_retained_and_how_much_it_holds() {
        // **An empty page is only readable next to the level it is empty of.** This is the field that tells
        // "no warnings, which is health" from "nothing was retained at all", and `retained` is siphon-sip's
        // own count rather than the length of the page, which a filter and a limit both make smaller.
        let (client, _) = stub_siphon_sip(
            "200 OK",
            r#"{"retained":812,"retained_level":"INFO","returned":0,"truncated":true,"streams":2,"records":[]}"#,
        )
        .await;
        let page = client
            .retained_log(Some("warn"), None)
            .await
            .expect("a page");
        assert_eq!(page.retained_level, "INFO");
        assert_eq!(page.retained, 812);
        assert_eq!(page.streams, 2);
        assert!(page.records.is_empty());
        // siphon-sip's own `truncated`, carried rather than recomputed from the page's length: with a filter
        // a short page can still have older matching records behind it.
        assert!(page.truncated);

        // A siphon-sip retaining nothing below WARN says so, and that is the case the field exists to
        // distinguish — so the two answers must not read the same.
        let (client, _) = stub_siphon_sip(
            "200 OK",
            r#"{"retained":0,"retained_level":"WARN","returned":0,"truncated":false,"streams":0,"records":[]}"#,
        )
        .await;
        let page = client.retained_log(None, None).await.expect("a page");
        assert_eq!(page.retained_level, "WARN");
        assert!(!page.truncated);

        // And a body missing the field is read as the conservative answer rather than as an empty string,
        // because siphon-sip builds this with `json!` and a field it stopped sending must not make the page
        // unreadable.
        let (client, _) = stub_siphon_sip("200 OK", r#"{"records":[]}"#).await;
        let page = client.retained_log(None, None).await.expect("a page");
        assert_eq!(page.retained_level, "WARN");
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
            seq: 1,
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
            seq: 2,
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
        // The one value that shows this came from siphon-sip and not from anything here. **This fixture is a
        // v1.11.1 capture and has not been re-taken**, which is why the number below is a number: the shape
        // it is here to hold is unchanged, and re-capturing it needs a stack to capture from.
        assert_eq!(snapshot["version"], "1.11.1");
        assert!(snapshot["sip"]["dialogs_active"].is_number());
        // An empty by-label map is a third answer again: no connections, rather than no such gauge. A
        // reader that treated `{}` as absent would report a healthy idle node as unmeasured.
        assert!(snapshot["sip"]["connections"].is_object());
        // `security.banned_ips` is a number here because the stack this was captured from had the ban store
        // configured, as every stack siphon-pbx renders does. **It is no longer the ungated gauge it was:**
        // at v1.12.0 it is `auto_ban().is_some().then(…)`, so an unconfigured store serialises `null` like
        // any other absent subsystem. Nothing reads it to decide whether the store exists — `GET /admin/bans`
        // answers that for itself now, with a 404; see `Bans`.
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

    /// A `GET /admin/logs` body carrying `count` records numbered from the oldest, as siphon-sip orders them.
    fn logs_body_of(count: usize) -> String {
        let records: Vec<serde_json::Value> = (0..count)
            .map(|index| {
                serde_json::json!({
                    "seq": index,
                    "timestamp_ms": 1_759_000_000_000u64 + index as u64,
                    "level": "WARN",
                    "target": "siphon::transport",
                    "message": format!("line {index}"),
                })
            })
            .collect();
        serde_json::json!({
            "retained": count,
            "retained_level": "INFO",
            "returned": count,
            "truncated": false,
            "streams": 0,
            "records": records,
        })
        .to_string()
    }

    #[tokio::test]
    async fn more_records_than_this_reads_keeps_the_newest_and_says_the_page_was_cut() {
        // **Driven through the real reader, not a copy of its arithmetic.** siphon-sip orders its rings oldest
        // first, so cutting from the front would keep the oldest records and drop exactly the ones a reader
        // opened the page for. The request carries `limit`, so siphon-sip has already cut the same way; this
        // is the ceiling being applied again to what actually arrived, which is what stops a retain ring
        // several times larger than the page from reaching an operator's browser whole.
        let (client, _) = stub_siphon_sip("200 OK", logs_body_of(MAX_LOG_RECORDS + 20)).await;
        let page = client.retained_log(None, None).await.expect("a page");
        assert_eq!(page.records.len(), MAX_LOG_RECORDS);
        // The newest survived and the oldest went.
        assert_eq!(
            page.records.last().map(|record| record.message.clone()),
            Some(format!("line {}", MAX_LOG_RECORDS + 19))
        );
        assert_eq!(
            page.records.first().map(|record| record.message.clone()),
            Some("line 20".to_owned())
        );
        // Said, even though siphon-sip's own `truncated` was false in that body: this client cut it, so the
        // view must not present the page as everything.
        assert!(page.truncated);

        // And a page that fits is handed on whole and NOT marked cut, or "it truncates" would pass for a
        // client that always did.
        let (client, _) = stub_siphon_sip("200 OK", logs_body_of(3)).await;
        let page = client.retained_log(None, None).await.expect("a page");
        assert_eq!(page.records.len(), 3);
        assert!(!page.truncated);
        assert_eq!(
            page.records.first().map(|record| record.message.clone()),
            Some("line 0".to_owned())
        );
    }

    #[test]
    fn a_clamp_never_cuts_a_character_in_half() {
        assert_eq!(clamp("abc".to_owned(), 3), "abc");
        assert_eq!(clamp("abcd".to_owned(), 3), "abc…");
        // Four characters, eight bytes: a byte-wise cut would produce invalid UTF-8 and this does not.
        assert_eq!(clamp("ééée".to_owned(), 2), "éé…");
    }
}
