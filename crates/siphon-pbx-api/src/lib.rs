//! The HTTP API and the embedded web UI.
//!
//! The UI uses exactly this API; there are no private endpoints. Everything under `/api/v1` speaks
//! JSON (prompt audio excepted) and needs a session, apart from the status, setup and sign-in
//! endpoints. Requests that change something must carry the `X-Requested-With` header, which a
//! page on another site cannot add without the browser asking this server first (and it never
//! agrees), so a session cookie alone can never make a change.
//!
//! Each API request is served for the site its host names (`site.rs`): the operator address, where
//! operators create organisations and give them hostnames, or one of an organisation's hostnames,
//! where its users work. A route belongs to one kind of site and is not found on the other, and a
//! host that is neither is answered only with its status.

mod call_event_stream;
mod certificates;
mod client_address;
mod cluster_busy;
mod cluster_calls;
mod cluster_logs;
mod cluster_operator;
mod cluster_overview;
mod cluster_queue_hop;
mod cluster_queues;
mod cluster_system;
mod cluster_trunks;
mod enrolment_access;
mod error;
mod forwarded_prefix;
mod internal;
mod mcp;
mod metrics;
mod openapi;
mod operator_access;
mod rate_limit;
mod routes;
mod section;
mod session;
mod sign_in_throttle;
mod simulation;
mod single_organisation;
mod site;
mod trusted_proxy;
mod ui;
mod websocket_gate;
mod xcap;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, patch, post, put};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::hostnames::PublicAddress;
use siphon_pbx_core::message_waiting;
use siphon_pbx_core::prompts::MAX_PROMPT_BYTES;
use siphon_pbx_core::seal::MasterKey;

pub use call_event_stream::{
    BUFFERED_EVENTS, CallEventStreams, POLL_INTERVAL, STREAMS_PER_ORGANISATION,
};
pub use client_address::{ClientAddress, FORWARDED_FOR, client_address};
pub use cluster_busy::ClusterBusyView;
pub use cluster_calls::ClusterTransferRelay;
pub use cluster_calls::{Clock, DeadPeers, monotonic_clock};
pub use cluster_queue_hop::ClusterQueueTransport;
pub use error::ApiError;
pub use metrics::{Metrics, router as metrics_router};
pub use openapi::DOCUMENT as OPENAPI_DOCUMENT;
pub use operator_access::{Access as OperatorAccess, ROUTES as OPERATOR_ROUTES};
pub use rate_limit::{TOKEN_REQUESTS_PER_MINUTE, TokenLimits};
pub use routes::placed_calls::{ROUTES as ORGANISATION_TOKEN_ROUTES, TokenRoute};
pub use session::{OPERATOR_COOKIE, SESSION_COOKIE};
pub use sign_in_throttle::{SIGN_IN_FAILURES, SIGN_IN_WINDOW, SignInThrottle, TRACKED_ADDRESSES};
pub use ui::ui_is_built;
pub use xcap::{
    ASSERTED_IDENTITY, MAX_BODY_BYTES as XCAP_MAX_BODY_BYTES, XcapState, router as xcap_router,
    serve_accepted as serve_xcap_accepted,
};

/// The header a changing request must carry, and its value.
pub const REQUESTED_WITH: &str = "x-requested-with";
pub const REQUESTED_WITH_VALUE: &str = "siphon-pbx";

/// The largest JSON body accepted (a flow of a few hundred blocks is well under this).
const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;

/// The body limit of a prompt upload, new or replacing: the largest prompt and a little room, so a
/// file just over the largest prompt is refused by the size check, which says what the limit is.
pub const MAX_PROMPT_UPLOAD_BYTES: usize = MAX_PROMPT_BYTES + 64 * 1024;

/// The one-time code that authorises setup, while setup is open.
#[derive(Debug, Default)]
pub struct SetupGate {
    code: Mutex<Option<String>>,
}

impl SetupGate {
    /// A gate that accepts `code`.
    pub fn open(code: String) -> Self {
        Self {
            code: Mutex::new(Some(code)),
        }
    }

    /// A gate that accepts nothing: setup is done.
    pub fn closed() -> Self {
        Self::default()
    }

    /// Whether `candidate` is the code. Compared in constant time.
    pub fn accepts(&self, candidate: &str) -> bool {
        let guard = self
            .code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.as_deref().is_some_and(|code| {
            code.len() == candidate.len()
                && code
                    .bytes()
                    .zip(candidate.bytes())
                    .fold(0u8, |difference, (left, right)| difference | (left ^ right))
                    == 0
        })
    }

    /// Close the gate once setup has been completed.
    pub fn close(&self) {
        *self
            .code
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

/// What every handler can reach.
#[derive(Clone)]
pub struct AppState {
    pub database: Database,
    pub setup: Arc<SetupGate>,
    /// The operator address: requests to its host are the operator's, and invite links take its
    /// scheme and port.
    pub public_address: PublicAddress,
    /// Mark the session cookie Secure (the UI is served over HTTPS).
    pub secure_cookies: bool,
    /// This build's version, shown in the UI and recorded in the instance registry.
    pub release: &'static str,
    /// What this process has served, for the metrics endpoint.
    pub metrics: Arc<Metrics>,
    /// What the live adapter is doing, for the metrics endpoint and the system page.
    pub live_calls: Arc<siphon_pbx_core::live_calls::LiveCalls>,
    /// How many simulations may run at once on this instance. The simulate endpoint and the MCP
    /// `simulate_flow` tool share them.
    pub simulations: Arc<tokio::sync::Semaphore>,
    /// How many requests each API token may still send to `/mcp` on this instance.
    pub token_limits: Arc<TokenLimits>,
    /// How many wrong passwords each client address may still send to the password sign-in routes on this
    /// instance, the console's and every organisation's together.
    pub sign_in_throttle: Arc<SignInThrottle>,
    /// The proxies in front of this server whose `X-Forwarded-For` is believed
    /// (`Config::trusted_proxies`). A request from anywhere else is from the address that connected, so a
    /// client reaching the HTTP port directly cannot name an address of its choosing.
    pub trusted_proxies: Arc<[siphon_pbx_core::trunks::SourceNetwork]>,
    /// This process's copy of each organisation's own address rules, which the site middleware decides every
    /// request to an organisation's hostname by. A change through this process forgets that organisation's
    /// copy at once; one through another node is seen here within `access_rules::CACHE_LIFETIME`.
    pub access_rules: Arc<siphon_pbx_core::access_rules::AccessRules>,
    /// The deployment's own country and network rules with the databases they place addresses by, which the
    /// site middleware decides every request to any site by, before an organisation's own rules. Shared
    /// with the call resolver and the registration check, so a change counts for all three at once.
    pub geo: Arc<siphon_pbx_core::geo::Geo>,
    /// The TLS proxy the deployment's address rules are loaded into, when this siphon-pbx has one
    /// (`SIPHON_PBX_PROXY_DIR`). `None`, the rules can be read but not changed: they would reach no proxy.
    pub proxy: Option<Arc<siphon_pbx_core::proxy_rules::Proxy>>,
    /// The key authenticator apps' secrets and trunk passwords are sealed under, when one is
    /// configured. Without it no second factor is turned on, an account that has one cannot finish
    /// signing in, and a trunk password is refused rather than stored.
    pub master_key: Option<Arc<MasterKey>>,
    /// How long emailing an invite may hold the request that issued it. The invite is made first and its
    /// link is answered whatever the mail server does, so this bounds only the wait.
    pub invite_email_deadline: std::time::Duration,
    /// The shared token siphon-sip's REGISTER script presents on the internal registration-ingest
    /// routes, when the telephony stack configures one. Without it those routes are not served.
    pub registration_token: Option<Arc<str>>,
    /// How a mailbox that changed reaches the phones watching it: the route siphon-sip's script serves
    /// to send a NOTIFY. Configured together with the token above, so without one nothing is pushed.
    pub sip_notifier: Option<Arc<message_waiting::Notifier>>,
    /// Which addresses the trunks whose host is a DNS name are at, resolved by a task of its own and
    /// read when a call nothing can route has to be told from a carrier's. Held here only so a trunk
    /// that changed is resolved again at once instead of at the end of the interval.
    pub trunk_hosts: Arc<siphon_pbx_core::trunk_hosts::TrunkHosts>,
    /// The voice sessions live on this instance, shared with the live adapter. A bot reads its call's
    /// brief and reports its outcome here, naming the call by the session token the adapter minted, so
    /// this is the seam between a media peer and the call it is serving.
    pub voice_sessions: Arc<siphon_pbx_core::voice_sessions::VoiceSessions>,
    /// How a bot's session request that reaches this node, for a session another node holds, is handed to
    /// that node. `None` on a node with no cluster address, which forwards nothing: a request for a session
    /// it does not hold is answered `404`, as it always was.
    pub voice_forwarding: Option<Arc<siphon_pbx_core::session_forwarding::Forwarding>>,
    /// The calls this node carries, as their actors publish them: what the live-calls view lists and ends
    /// a call through. Shared with the live adapter. Other nodes' calls are asked of those nodes over the
    /// cluster routes.
    pub live_call_registry: Arc<siphon_pbx_core::live_call_registry::LiveCallRegistry>,
    /// Which extensions are on a call or held anywhere in the cluster: the one answer the queues, the flows'
    /// Extension status block and a voice bot's destination state all read. Set once this state exists
    /// ([`ClusterBusyView`]); until then nobody is busy, which is what a node that is not clustered would say.
    pub cluster_busy: Arc<dyn siphon_pbx_core::cluster_busy::ClusterBusy>,
    /// Whether siphon-sip's script should challenge an INVITE that came on no registration's connection, and
    /// under which realm (`/internal/invite-caller`). The call resolver, set once it exists; until then every
    /// INVITE passes.
    pub invite_callers: Arc<dyn siphon_pbx_core::invite_callers::InviteCallers>,
    /// How long the lines of the queues this node runs are, which a voice bot's destination state adds to the
    /// other nodes' (`cluster_queues`). Shared with the live adapter's queue host.
    pub queue_lines: Arc<dyn siphon_pbx_core::queue_lines::QueueLines>,
    /// What another node's message about a queue is handed to: the queue host, for a queue this node owns and
    /// for a caller of another's that waits here (the `cluster_queue_hop` routes). Until it is set every such message is
    /// refused as not being for this node.
    pub queue_endpoint: Arc<dyn siphon_pbx_core::queue_hop::QueueEndpoint>,
    /// Which extensions have dialogs and which phones are watching them, shared with the live adapter:
    /// the adapter is told a dialog changed and pushes, this side accepts the subscriptions. In memory,
    /// because everything in it is derived from state that cannot outlive siphon-sip's own process —
    /// `dialog_presence`'s own comment has the full reasoning and what a restart costs.
    pub dialog_presence: Arc<siphon_pbx_core::dialog_presence::DialogPresence>,
    /// The deployment's own voice runtime, where every voice bot this PBX runs is reached. `None` means it
    /// runs none: a hosted bot cannot be created, and the brief route accepts no runtime token because
    /// there is none to accept. Set by the voice overlay and by nothing else, which is what keeps an
    /// air-gapped stack exactly as it was.
    pub voice_runtime: Option<Arc<siphon_pbx_core::voice_bots::VoiceRuntime>>,
    /// What this node mints TURN credentials with, when the TURN overlay configured a relay. `None` means
    /// the `ice-servers` route answers an empty list.
    pub turn: Option<Arc<siphon_pbx_core::turn_credentials::TurnSettings>>,
    /// The private networks a voice bot may be reached on over plain `ws://`, as the operator named them
    /// (`SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS`). Empty, as it is by default, a bot is reached over `wss://`
    /// or `ws://` to loopback written out, and nothing else. Read by every route that saves a bot's
    /// address, through `voice_bots::check_bot_endpoint`.
    pub voice_bot_private_networks: Arc<siphon_pbx_core::voice_bots::PrivateNetworks>,
    /// Where a remote announcement's endpoint may be (`remote_announcements` in the configuration): the
    /// policy every request to one is screened by, which the test of an announcement endpoint sends its
    /// request under. The default is public addresses only; the operator may widen it for an internal
    /// endpoint.
    pub announcement_destinations: Arc<siphon_pbx_core::https::Destinations>,
    /// What reaches an organisation's identity provider (`identity_providers` in the configuration): the
    /// policy every request to one is screened by, and the metadata and keys fetched from each, kept for a
    /// while. The default is public addresses only; the operator may widen it for a provider inside the
    /// deployment's network.
    pub identity_providers: Arc<siphon_pbx_core::identity_providers::Runtime>,
    /// Wakes the recording upload worker, so a resend is sent now rather than at its next poll.
    pub recording_upload_wake: siphon_pbx_core::outbox::Wake,
    /// Wakes the CDR delivery worker, so a resend is sent now rather than at its next poll.
    pub cdr_delivery_wake: siphon_pbx_core::outbox::Wake,
    /// siphon-sip's admin API, when this deployment configured one, which is how the operator console's
    /// System view reads siphon-sip's registrations, live calls, bans and recent warnings. `None` means
    /// the System view says siphon-sip is not configured for it rather than that siphon-sip is down.
    pub sip_admin: Option<Arc<siphon_pbx_core::system::sip_admin::SipAdmin>>,
    /// Raised whenever a trunk changes, so siphon-sip re-reads what siphon-pbx serves it now instead of
    /// on its next poll. Always present: raising a nudge with nothing listening is what a deployment
    /// without the admin API does, and it costs an atomic increment.
    pub provisioning_refresh: Arc<siphon_pbx_core::system::refresh::ProvisioningRefresh>,
    /// Raised by every write that changes a SIP credential, once it has committed, so this node's siphon-sip
    /// drops what it cached of it now rather than at the next pass. The change itself is already recorded
    /// in the database, which is how every other node learns of it. Always present, like the refresh above.
    pub credential_cache: Arc<siphon_pbx_core::system::credential_cache::CredentialCacheSync>,
    /// siphon-rtp's metrics listener, which is the whole of the media engine's HTTP surface.
    pub media_engine: Option<Arc<siphon_pbx_core::system::engine::Engine>>,
    /// The stack's Prometheus, which is where every rate in the System view comes from: the three
    /// components expose gauges and counters, and a counter is not a rate.
    pub prometheus: Option<Arc<siphon_pbx_core::system::prometheus::Prometheus>>,
    /// siphon-pbx's own log, in a bounded ring filled by a `tracing` layer. Always present: it is this
    /// process's own memory and needs nothing configured.
    pub log_ring: Arc<siphon_pbx_core::system::logs::LogRing>,
    /// The nodes that failed to answer an operator page's question lately (the System logs and whatever else
    /// asks the other nodes on the operator's behalf), so a page polled every few seconds does not wait out
    /// a dead node's deadline each time. See `cluster_operator`.
    pub operator_dead_peers: Arc<DeadPeers>,
    /// The networks the S-CSCFs send from (`isc.trusted_sources`), which is what a message-summary
    /// subscription handed over on ISC is trusted by. Empty means no S-CSCF, and every such subscription
    /// is refused.
    pub isc_sources: Arc<[siphon_pbx_core::trunks::SourceNetwork]>,
    /// What places a call an API token asks for: the live adapter, which holds the control plane. `None`
    /// where this process takes no calls, and then asking for one is refused as unavailable.
    pub originate: Option<Arc<dyn siphon_pbx_core::originate::Originate>>,
    /// The deployment as a Microsoft Teams Direct Routing SBC, which is what makes the gateway route serve
    /// Microsoft's proxies as the `teams` group. Off unless an SBC FQDN is configured.
    pub teams: Arc<siphon_pbx_core::config::TeamsConfig>,
    /// The address and port the Teams listener is bound at in the siphon-sip configuration this process
    /// renders (`listen.tls[]`), exactly as written there: what Microsoft's probes must leave from. The
    /// same value the rendered listener comes from, never rebuilt here. `None` when the deployment is not a
    /// Teams SBC.
    pub teams_listener: Option<Arc<str>>,
    /// The deployment as a WhatsApp Business Calling endpoint: whether Meta's networks are named, which is
    /// what lets an organisation bind a number to take WhatsApp calls. Off by default.
    pub whatsapp: Arc<siphon_pbx_core::config::WhatsAppConfig>,
    /// The deployment as an Arnacon app endpoint: the domain the app listener is served under. Off unless a
    /// domain is configured. Calls are not routed by it yet; it enables the line bindings.
    pub arnacon: Arc<siphon_pbx_core::arnacon_config::ArnaconConfig>,
    /// The chain-backed half of the Arnacon wrapper: what verifies an app's signature and what pushes to its
    /// devices. Neither is built yet, so both are `None`, and `/internal/arnacon/*` fails closed.
    pub arnacon_wrapper: Arc<siphon_pbx_core::arnacon_wrapper::Wrapper>,
    /// The node this process runs as. `/internal/registrants` serves its siphon-sip the trunks this node
    /// owns and nothing else.
    pub node: siphon_pbx_core::instances::NodeId,
    /// Whether this node has decided which trunks it owns yet, and the way to ask it to decide again now.
    /// Until the first beat, `/internal/registrants` answers `503` rather than an empty list.
    pub trunk_ownership: Arc<siphon_pbx_core::trunk_ownership::Ownership>,
    /// The windows recorded audio and captured SIP are kept for with no retention policy, which the
    /// retention views report as what a kind falls back to.
    pub retention_fallbacks: siphon_pbx_core::retention::Fallbacks,
    /// The external reference of the one organisation this deployment serves, in single-organisation mode:
    /// every request is that organisation's whatever its host, and what needs hostnames is not served (see
    /// `single_organisation`). `None`, as it is by default, hosts decide the site.
    pub single_organisation: Option<Arc<str>>,
    /// The origins allowed to frame the web interface, each in the form a browser reports it
    /// (`siphon_pbx_core::frame_ancestors`). Empty, as it is by default, no page may frame it.
    pub frame_ancestors: Arc<[String]>,
    /// The trusted reverse proxy that signs people in, when the deployment names one: then every organisation
    /// request is the user its identity headers name, if the proxy sent it, and 401 otherwise, and no session
    /// cookie is read or set (see `trusted_proxy`). `None`, as it is by default, sign-in is as it always was.
    pub trusted_proxy: Option<Arc<siphon_pbx_core::trusted_proxy::TrustedProxy>>,
    /// The poller of the call events log and the streams of `GET /calls/events` open on this node. The poller
    /// runs only while a stream is open.
    pub call_event_streams: Arc<CallEventStreams>,
}

/// The voice session routes a bot fetches its brief from and reports to. See the comment where
/// [`router`] merges them for why they sit outside `/api/v1`.
/// What one node asks another about the organisations' live calls, signed under the cluster key
/// ([`cluster_calls`]). On the cluster listener and on the main one alike, because a main listener bound to a
/// wildcard already covers the cluster address; outside `/api/v1` and every session gate for the same reason
/// the voice routes are, since what calls these is a node and not a browser.
fn cluster_calls_router() -> Router<AppState> {
    Router::new()
        .route("/cluster/queues/lines", get(cluster_queues::lines_here))
        .route("/cluster/operator/logs/sip", get(cluster_logs::sip_here))
        .route("/cluster/operator/logs/pbx", get(cluster_logs::pbx_here))
        .route(
            "/cluster/operator/system/registrations",
            get(cluster_system::registrations_here),
        )
        .route(
            "/cluster/operator/system/registrations/drop",
            post(cluster_system::drop_registration_here),
        )
        .route(
            "/cluster/operator/system/calls",
            get(cluster_system::calls_listed_here),
        )
        .route(
            "/cluster/operator/system/calls/hangup",
            post(cluster_system::hang_up_call_here),
        )
        .route(
            "/cluster/operator/system/bans",
            get(cluster_system::bans_listed_here),
        )
        .route(
            "/cluster/operator/system/bans/lift",
            post(cluster_system::lift_ban_here),
        )
        .route(
            "/cluster/operator/trunks/changed",
            post(cluster_trunks::changed_here),
        )
        .route(
            "/cluster/operator/overview",
            get(cluster_overview::overview_here),
        )
        .route("/cluster/calls/live", get(cluster_calls::list_here))
        .route("/cluster/calls/live/end", post(cluster_calls::end_here))
        .route(
            "/cluster/calls/live/history",
            post(cluster_calls::history_here),
        )
        .route(
            "/cluster/calls/live/translation",
            post(cluster_calls::translate_here),
        )
        .route(
            "/cluster/calls/live/transfer",
            post(cluster_calls::transfer_here),
        )
        .layer(DefaultBodyLimit::max(4 * 1024))
        .merge(cluster_queue_hop::router())
}

fn voice_router() -> Router<AppState> {
    Router::new()
        .route("/voice/sessions/{token}", get(routes::voice::brief))
        .route(
            "/voice/sessions/{token}/destinations",
            get(routes::voice_destinations::destinations),
        )
        .route(
            "/voice/sessions/{token}/report",
            post(routes::voice::report),
        )
        .route(
            "/voice/sessions/{token}/ready",
            post(routes::voice_ready::ready),
        )
        .route(
            "/voice/sessions/{token}/join",
            post(routes::voice_join::join),
        )
        .route(
            "/voice/sessions/{token}/transfer",
            post(routes::voice::transfer).get(routes::voice_transfer_state::transfer_state),
        )
        .route(
            "/voice/sessions/{token}/originate",
            post(routes::voice::originate),
        )
        .route(
            "/voice/sessions/{token}/recording/stop",
            post(routes::voice_recording::recording_stop),
        )
        .layer(DefaultBodyLimit::max(routes::voice::MAX_REPORT_BYTES))
}

/// What this node serves at its cluster address, when its main listener does not already cover it: the
/// voice session routes and nothing else, so another node can hand it a bot's request for a session it
/// holds (`siphon_pbx_core::session_forwarding`).
///
/// Deliberately not the whole application. The cluster address is reachable from the other nodes' network
/// and nothing else is meant to be served there; the routes here authenticate every request by the session
/// token and that session's bot's own credential, exactly as they do on the main listener, and a request
/// arriving here is never forwarded again.
pub fn cluster_router(state: AppState) -> Router {
    voice_router()
        .merge(cluster_calls_router())
        .fallback(|| async { StatusCode::NOT_FOUND })
        // Nothing here is a page, so nothing here may be framed, whoever may frame the interface.
        .layer(middleware::from_fn_with_state(
            ResponseHeaders::for_frame_ancestors(&[]),
            security_headers,
        ))
        .layer(middleware::from_fn(log_request))
        .with_state(state)
}

/// The routes siphon-sip reaches: its provisioning polls and its script's questions, authenticated by the
/// shared token and refusing any Origin (like /mcp). They carry no site: the organisation is worked out from
/// what each request names.
///
/// **Served on the internal listener alone** (`metrics::router`, bound to the telephony address and published
/// nowhere), never on the main one: the main listener is the one the TLS proxy forwards and the one a stack
/// publishes on the host, so a route here would answer the internet behind nothing but the shared token. The
/// main router answers `/internal` and everything under it `404`, so an old siphon-sip still polling the main
/// port reads a failure (which leaves its trunks registered) rather than the console's page.
pub(crate) fn internal_router() -> Router<AppState> {
    Router::new()
        .route("/internal/gateways", get(internal::gateways))
        .route("/internal/registrants", get(internal::registrants))
        .route(
            "/internal/registrants/lookup",
            get(internal::registrant_lookup),
        )
        // A lookup, but a POST: it carries SIP identities verbatim rather than URL-encoded into a
        // query string, and its answer is never to be cached anywhere.
        .route("/internal/message-waiting", post(internal::message_waiting))
        .route(
            "/internal/message-waiting/ims",
            post(internal::ims_message_waiting),
        )
        .route(
            "/internal/message-waiting/subscribed",
            post(internal::subscribed),
        )
        .route("/internal/message-waiting/ended", post(internal::ended))
        // The S-CSCF's third-party REGISTERs (TS 24.229 5.4.1.7): which devices of an IMS line are
        // registered. Trusted by the S-CSCF's address, as the IMS message-summary lookup is.
        .route(
            "/internal/ims-registrations",
            post(internal::ims_registration),
        )
        // The busy lamp's three, the same shape for the same reasons. The first is the only one of
        // the six that decides whether one extension may watch *another*, which is where the
        // boundary between two organisations on one deployment is enforced.
        .route("/internal/dialog-state", post(internal::dialog_state))
        .route(
            "/internal/dialog-state/subscribed",
            post(internal::dialog_subscribed),
        )
        .route("/internal/dialog-state/ended", post(internal::dialog_ended))
        // Whether the organisation a REGISTER's realm names takes registrations from the address it
        // came from: its own access rules, asked once the digest has passed.
        .route(
            "/internal/registration-access",
            post(internal::registration_access),
        )
        // Whether an INVITE that came on no registration's connection is challenged, and under which realm,
        // asked by the script before it hands the call over.
        .route("/internal/invite-caller", post(internal::invite_caller))
        // The Arnacon app listener's auth and wake webhooks.
        .route("/internal/arnacon/auth", post(internal::arnacon::auth))
        .route("/internal/arnacon/wake", post(internal::arnacon::wake))
        .layer(DefaultBodyLimit::max(MAX_JSON_BYTES))
}

/// The whole application: API, UI and the middleware around them.
#[allow(clippy::too_many_lines)] // the route table: one line per route, flat by design
pub fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/status", get(routes::system::status))
        // The OpenAPI document of the operator API. Public, static and read-only: it holds no secrets, and an
        // integrator needs it before they have a token.
        .route("/openapi.json", get(openapi::serve))
        // The deployment's files (its mark, logos, favicons and fonts), for the sign-in page as much as the
        // app, so they need no session. `/brand/mark` is one of them.
        .route("/brand/{kind}", get(routes::branding::asset))
        .route("/setup", post(routes::system::setup))
        .route("/setup/invite", post(routes::system::invite))
        .route(
            "/session",
            get(routes::system::session)
                .post(routes::system::sign_in)
                .delete(routes::system::sign_out),
        )
        .route("/session/password", put(routes::system::change_password))
        .route("/session/locale", put(routes::system::set_own_locale))
        .route("/session/name", put(routes::system::rename_self))
        .route(
            "/session/spoken-language",
            put(routes::system::set_own_spoken_language),
        )
        .route(
            "/session/identity-provider",
            get(routes::identity_providers::link_status)
                .delete(routes::identity_providers::unlink_own),
        )
        .route(
            "/session/identity-provider/link/start",
            get(routes::identity_providers::link_start),
        )
        .route(
            "/session/identity-provider/link",
            post(routes::identity_providers::link_complete),
        )
        .route(
            "/session/second-factor",
            get(routes::second_factor::status)
                .post(routes::second_factor::complete_sign_in)
                .delete(routes::second_factor::disable),
        )
        .route(
            "/session/second-factor/enrolment",
            post(routes::second_factor::start_enrolment),
        )
        .route(
            "/session/second-factor/enrolment/confirm",
            post(routes::second_factor::confirm_enrolment),
        )
        .route(
            "/session/second-factor/recovery-codes",
            post(routes::second_factor::regenerate_recovery_codes),
        )
        .route("/webrtc/ice-servers", get(routes::webrtc::ice_servers))
        .route(
            "/session/passkeys",
            get(routes::passkeys::list).post(routes::passkeys::finish_registration),
        )
        .route(
            "/session/passkeys/registration",
            post(routes::passkeys::start_registration),
        )
        .route(
            "/session/passkeys/{id}",
            put(routes::passkeys::rename).delete(routes::passkeys::delete),
        )
        .route(
            "/session/passkey/options",
            post(routes::passkeys::start_sign_in),
        )
        .route("/session/passkey", post(routes::passkeys::sign_in))
        // How people may sign in on this hostname, and the two routes a browser takes through the
        // organisation's identity provider. No session: they are what signing in is made of.
        .route("/session/methods", get(routes::identity_providers::methods))
        .route(
            "/session/oidc/start",
            get(routes::identity_providers::start),
        )
        .route(
            "/session/oidc/callback",
            get(routes::identity_providers::callback),
        )
        // Where an operator's one-time link is exchanged for a session inside the organisation, on that
        // organisation's own hostname. No session of any kind is needed: the token in the body is the
        // whole authorisation, and it works once.
        .route("/view", post(routes::system::exchange_view))
        // Where somebody invited to join an organisation reads their invite and creates their account, on
        // the organisation's own hostname. No session is needed: the token in the body is the whole
        // authorisation, and it works once.
        .route("/join/invite", post(routes::users::join_invite))
        .route("/join", post(routes::users::join))
        .route("/operator/setup", post(routes::operator::setup))
        // Where an invited operator reads their invite and creates their account. No session is
        // needed: the token in the body is the whole authorisation, and it works once.
        .route("/operator/join/invite", post(routes::operator::join_invite))
        .route("/operator/join", post(routes::operator::join))
        .route("/operator/operators", get(routes::operator::operators))
        .route(
            "/operator/operators/invite",
            post(routes::operator::invite_operator),
        )
        .route(
            "/operator/operators/{id}",
            delete(routes::operator::remove_operator),
        )
        // The operator's API tokens, which a program presents to act as the operator who issued them.
        // Issued and revoked only in a session: a token never mints another.
        .route(
            "/operator/tokens",
            get(routes::operator_tokens::list).post(routes::operator_tokens::issue),
        )
        .route(
            "/operator/tokens/{id}",
            delete(routes::operator_tokens::revoke),
        )
        .route(
            "/operator/session",
            get(routes::operator::session)
                .post(routes::operator::sign_in)
                .delete(routes::operator::sign_out),
        )
        .route(
            "/operator/session/password",
            put(routes::operator::change_password),
        )
        .route(
            "/operator/session/locale",
            put(routes::operator::set_own_locale),
        )
        .route(
            "/operator/session/second-factor",
            get(routes::second_factor::operator_status)
                .post(routes::second_factor::operator_complete_sign_in)
                .delete(routes::second_factor::operator_disable),
        )
        .route(
            "/operator/session/second-factor/enrolment",
            post(routes::second_factor::operator_start_enrolment),
        )
        .route(
            "/operator/session/second-factor/enrolment/confirm",
            post(routes::second_factor::operator_confirm_enrolment),
        )
        .route(
            "/operator/session/second-factor/recovery-codes",
            post(routes::second_factor::operator_regenerate_recovery_codes),
        )
        .route(
            "/operator/session/passkeys",
            get(routes::passkeys::operator_list)
                .post(routes::passkeys::operator_finish_registration),
        )
        .route(
            "/operator/session/passkeys/registration",
            post(routes::passkeys::operator_start_registration),
        )
        .route(
            "/operator/session/passkeys/{id}",
            put(routes::passkeys::operator_rename).delete(routes::passkeys::operator_delete),
        )
        .route(
            "/operator/session/passkey/options",
            post(routes::passkeys::operator_start_sign_in),
        )
        .route(
            "/operator/session/passkey",
            post(routes::passkeys::operator_sign_in),
        )
        .route(
            "/operator/organisations",
            get(routes::operator::list).post(routes::operator::create),
        )
        // The built-in dialling conventions a new organisation's plan starts from.
        .route(
            "/operator/dialling-plans",
            get(routes::operator::dialling_plans),
        )
        // Create an organisation unless one already has this external reference: what a provisioning
        // system calls, as often as it likes, to make sure an organisation exists. It never updates one.
        .route(
            "/operator/organisations/by-ref/{external_ref}",
            put(routes::operator::provision_by_reference),
        )
        .route(
            "/operator/organisations/{id}",
            get(routes::operator::get)
                .put(routes::operator::update)
                .delete(routes::operator::delete),
        )
        // Disabling refuses an organisation's calls, sign-ins and tokens and keeps its data; deleting a
        // disabled one takes its data with it.
        .route(
            "/operator/organisations/{id}/disable",
            post(routes::operator::disable),
        )
        .route(
            "/operator/organisations/{id}/enable",
            post(routes::operator::enable),
        )
        .route(
            "/operator/organisations/{id}/hostnames",
            post(routes::operator::add_hostname),
        )
        .route(
            "/operator/organisations/{id}/hostnames/{hostname}",
            delete(routes::operator::remove_hostname),
        )
        .route(
            "/operator/organisations/{id}/sip-domain",
            put(routes::operator::set_sip_domain),
        )
        // The operator's own identifier for an organisation, from their own systems. The operator's alone:
        // it is how their systems name the organisation, and a voice bot told whose call it is reads it.
        .route(
            "/operator/organisations/{id}/external-ref",
            put(routes::operator::set_external_ref),
        )
        .route(
            "/operator/organisations/{id}/dialling-plan",
            get(routes::operator::dialling_plan).put(routes::operator::update_dialling_plan),
        )
        // An organisation served through an IMS core: its IMS domain, and which extensions are reached at
        // which IMS public identity. The operator's alone, because a binding decides whose flow a call for
        // that identity runs.
        .route(
            "/operator/organisations/{id}/ims-domain",
            put(routes::operator::set_ims_domain),
        )
        .route(
            "/operator/organisations/{id}/ims-pcscf",
            put(routes::operator::set_ims_pcscf),
        )
        .route(
            "/operator/organisations/{id}/conference-factory-uri",
            put(routes::operator::set_conference_factory_uri),
        )
        .route(
            "/operator/organisations/{id}/ims-lines",
            get(routes::operator::ims_lines),
        )
        // Which devices of each IMS line are registered to the IMS, as the S-CSCF reported. Read-only.
        .route(
            "/operator/organisations/{id}/ims-registrations",
            get(routes::operator::ims_registrations),
        )
        .route(
            "/operator/organisations/{id}/ims-lines/{extension}",
            put(routes::operator::bind_ims_line).delete(routes::operator::unbind_ims_line),
        )
        // An organisation's Microsoft Teams subdomain: it is `<label>.<base>` to Teams. The operator's alone,
        // because the name has to be in DNS and in the SBC certificate. Refused where it could do nothing.
        .route("/operator/teams", get(routes::teams::operator_status))
        // Whether this deployment is an Arnacon app endpoint, and the domain it is served under.
        .route("/operator/arnacon", get(routes::arnacon::operator_status))
        .route(
            "/operator/organisations/{id}/teams-label",
            put(routes::teams::set_label).delete(routes::teams::clear_label),
        )
        // An organisation's own access rules: the operator reads them and can clear them, which is the way
        // back for an organisation that has shut itself out. Adding one is the organisation's.
        .route(
            "/operator/organisations/{id}/access",
            get(routes::access::operator_list).delete(routes::access::operator_clear),
        )
        // An organisation's trunks, which a provisioning system sets from its own records, by the trunk's name
        // (unique in the organisation). Written into the organisation's own audit log as the operator.
        .route(
            "/operator/organisations/{id}/trunks",
            get(routes::trunks::operator_list),
        )
        .route(
            "/operator/organisations/{id}/trunks/by-name/{name}",
            put(routes::trunks::operator_put),
        )
        .route(
            "/operator/organisations/{id}/trunks/{trunk_id}",
            get(routes::trunks::operator_get).delete(routes::trunks::operator_delete),
        )
        .route(
            "/operator/organisations/{id}/trunks/{trunk_id}/presented-number",
            put(routes::numbers::operator_set_presented_number),
        )
        // An organisation's own voice bots, set by name from a provisioning system. The settings, the secret
        // sealing and the audit entry are the organisation route's own, as the operator.
        .route(
            "/operator/organisations/{id}/voice-bots",
            get(routes::operator_voice_bots::list),
        )
        .route(
            "/operator/organisations/{id}/voice-bots/by-name/{name}",
            put(routes::operator_voice_bots::put),
        )
        .route(
            "/operator/organisations/{id}/voice-bots/{bot_id}",
            delete(routes::operator_voice_bots::delete),
        )
        // An organisation's extensions, which a provisioning system sets from its own records, by number, and the
        // SIP credential each phone registers with. Written into the organisation's own audit log as the operator.
        .route(
            "/operator/organisations/{id}/extensions",
            get(routes::extensions::operator_list),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}",
            get(routes::extensions::operator_get)
                .put(routes::extensions::operator_put)
                .delete(routes::extensions::operator_delete),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/registration",
            put(routes::extensions::operator_set_registration),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/outbound-caller-id",
            put(routes::extensions::operator_set_outbound_caller_id),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/outbound-flow",
            put(routes::extensions::operator_set_outbound_flow),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/mailbox",
            post(routes::extensions::operator_create_mailbox),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/credential",
            post(routes::extensions::operator_issue_credential)
                .delete(routes::extensions::operator_revoke_credential),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/credentials",
            get(routes::extensions::operator_device_credentials)
                .post(routes::extensions::operator_issue_device_credential),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/credentials/{credential_id}",
            delete(routes::extensions::operator_revoke_device_credential),
        )
        .route(
            "/operator/organisations/{id}/extensions/{number}/ice-servers",
            post(routes::extensions::operator_ice_servers),
        )
        // An organisation's numbers, which a provisioning system leads to the organisation's flows: a number, or
        // a block of consecutive numbers, is added to a flow's live version as a new published version. And the
        // default flow, which hands every call to the deployment's voice bot. Written into the organisation's own
        // audit log as the operator.
        .route(
            "/operator/organisations/{id}/numbers",
            get(routes::numbers::operator_list),
        )
        .route(
            "/operator/organisations/{id}/numbers/{number}",
            put(routes::numbers::operator_put_number)
                .delete(routes::numbers::operator_delete_number),
        )
        .route(
            "/operator/organisations/{id}/number-ranges/{range}",
            put(routes::numbers::operator_put_range).delete(routes::numbers::operator_delete_range),
        )
        .route(
            "/operator/organisations/{id}/default-flow",
            post(routes::numbers::operator_apply_default_flow)
                .put(routes::numbers::operator_amend_default_flow),
        )
        .route(
            "/operator/organisations/{id}/default-outbound-flow",
            post(routes::numbers::operator_apply_default_outbound_flow),
        )
        .route(
            "/operator/organisations/{id}/default-placed-flow",
            post(routes::default_placed_flow::operator_apply)
                .put(routes::default_placed_flow::operator_amend),
        )
        // Replacing the flow that answers the catch-all with the default-flow template, as a new version.
        .route(
            "/operator/organisations/{id}/default-flow/replace",
            post(routes::numbers::operator_replace_default_flow),
        )
        // The numbers the organisation owns, which a flow may claim only from: the operator's equivalent of the
        // administrator's `/trunks/numbers`, calling the same functions.
        .route(
            "/operator/organisations/{id}/owned-numbers",
            get(routes::numbers::operator_list_owned).post(routes::numbers::operator_add_owned),
        )
        .route(
            "/operator/organisations/{id}/owned-numbers/{entry}",
            patch(routes::numbers::operator_amend_owned)
                .delete(routes::numbers::operator_remove_owned),
        )
        // An organisation's transfer destinations, which a provisioning system sets from its own records. Written
        // into the organisation's own audit log as the operator.
        .route(
            "/operator/organisations/{id}/transfer-destinations",
            get(routes::transfer::operator_get).put(routes::transfer::operator_put),
        )
        // The origins that may open an organisation's WebSocket SIP from a browser, set from a provisioning
        // system as the organisation's administrators set them.
        .route(
            "/operator/organisations/{id}/websocket-origins",
            get(routes::websocket_origins::operator_get)
                .put(routes::websocket_origins::operator_put),
        )
        // Whether an organisation takes SIPREC recording sessions and from which networks, which the operator
        // can always set; and whether organisations may set it themselves, for all of them at once.
        .route(
            "/operator/organisations/{id}/siprec",
            get(routes::siprec::operator_get).put(routes::siprec::operator_put),
        )
        // Web-call tokens for an organisation the operator names, what became of one, and the organisation's
        // limits on them.
        .route(
            "/operator/organisations/{id}/web-calls",
            post(routes::web_calls::operator_create),
        )
        .route(
            "/operator/organisations/{id}/web-calls/{call_id}",
            get(routes::web_calls::operator_read),
        )
        .route(
            "/operator/organisations/{id}/web-call-limits",
            get(routes::web_calls::operator_limits).put(routes::web_calls::operator_set_limits),
        )
        // A call placed for an organisation the operator names, and what became of it: the organisation's own
        // `POST /calls` and `GET /calls/{id}` for a program holding an operator token.
        .route(
            "/operator/organisations/{id}/calls",
            post(routes::placed_calls::operator_originate),
        )
        .route(
            "/operator/organisations/{id}/calls/history",
            get(routes::call_history::operator_read),
        )
        .route(
            "/operator/organisations/{id}/calls/{call_id}",
            get(routes::placed_calls::operator_placed),
        )
        .route(
            "/operator/retention",
            get(routes::retention::operator_get).put(routes::retention::operator_put),
        )
        .route(
            "/operator/retention/organisations",
            get(routes::retention::operator_organisations),
        )
        // What is stored, per organisation and kind, from the leader's last measurement.
        .route("/operator/storage", get(routes::storage::operator_get))
        .route(
            "/operator/translation-limits",
            get(routes::translation_limits::operator_get)
                .put(routes::translation_limits::operator_set_deployment),
        )
        .route(
            "/operator/organisations/{id}/translation-limit",
            put(routes::translation_limits::operator_set_organisation),
        )
        .route(
            "/operator/organisations/{id}/retention/{kind}",
            put(routes::retention::operator_put_value)
                .delete(routes::retention::operator_delete_value),
        )
        .route(
            "/operator/organisations/{id}/legal-hold",
            put(routes::retention::operator_hold).delete(routes::retention::operator_release),
        )
        .route(
            "/operator/organisations/{id}/calls/{call_id}/legal-hold",
            delete(routes::retention::operator_release_call),
        )
        .route(
            "/operator/siprec",
            get(routes::siprec::operator_policy).put(routes::siprec::operator_set_policy),
        )
        // Whether organisations may let their voice bot send a caller to any number: one setting for all of them.
        .route(
            "/operator/transfer-policy",
            get(routes::transfer::operator_policy).put(routes::transfer::operator_set_policy),
        )
        // How an organisation allows its people to sign in, read-only, and the way back for one that allows
        // its identity provider only while the provider is down: every way in again, nothing else changed.
        .route(
            "/operator/organisations/{id}/sign-in-methods",
            get(routes::identity_providers::operator_methods),
        )
        .route(
            "/operator/organisations/{id}/sign-in-methods/reset",
            post(routes::identity_providers::operator_reset_methods),
        )
        .route(
            "/operator/organisations/{id}/invite",
            post(routes::operator::invite),
        )
        .route(
            "/operator/organisations/{id}/view",
            post(routes::operator::view),
        )
        // The instance's default mail server. Its password goes in and never comes back out.
        .route(
            "/operator/mail",
            get(routes::mail::operator_get)
                .put(routes::mail::operator_set)
                .delete(routes::mail::operator_delete),
        )
        .route("/operator/mail/test", post(routes::mail::operator_test))
        // The voice bot the deployment provides for every organisation. Its secret goes in and never comes
        // back out.
        // What each setting of a bot's `context` sends, for the console to draw the choice from: the same
        // catalogue an organisation reads, at the operator address.
        .route(
            "/operator/voice-bot-contexts",
            get(routes::voice::operator_contexts),
        )
        // And what each setting of its `media` does: how the media engine treats the bot's audio.
        .route(
            "/operator/voice-bot-media",
            get(routes::voice::operator_media),
        )
        // And each audio setting a bot may change from its `media` preset, with every preset's value.
        .route(
            "/operator/voice-bot-audio",
            get(routes::voice::operator_audio),
        )
        .route(
            "/operator/voice-bot",
            get(routes::voice::operator_get)
                .put(routes::voice::operator_set)
                .delete(routes::voice::operator_delete),
        )
        // The translator the deployment provides for every organisation. Its secret goes in and never comes
        // back out.
        .route(
            "/operator/translator",
            get(routes::translators::operator_get)
                .put(routes::translators::operator_set)
                .delete(routes::translators::operator_delete),
        )
        // Bringing the organisations that exist up to the current default flow, or listing what that would do.
        .route(
            "/operator/voice-bot/default-flow",
            post(routes::voice::operator_update_default_flows),
        )
        // The flow every default flow is made from, when the operator has chosen one.
        .route(
            "/operator/voice-bot/default-flow-template",
            get(routes::voice::operator_template_get)
                .put(routes::voice::operator_template_set)
                .delete(routes::voice::operator_template_delete),
        )
        // The recording notice every new organisation's flow plays first while the operator has asked for its
        // calls to be recorded: an upload at the console, as the brand's mark is, so a session and not a token.
        .route(
            "/operator/voice-bot/notice",
            get(routes::voice::operator_notice_audio)
                .put(routes::voice::operator_notice_set)
                .delete(routes::voice::operator_notice_delete)
                .layer(DefaultBodyLimit::max(MAX_PROMPT_UPLOAD_BYTES)),
        )
        // Where every organisation's recorded calls are sent, and whether an organisation may name its own.
        // The token goes in and never comes back out; the signing secret comes back once, when it is made.
        .route(
            "/operator/recording-delivery",
            get(routes::recording_delivery::operator_get)
                .put(routes::recording_delivery::operator_set)
                .delete(routes::recording_delivery::operator_delete),
        )
        .route(
            "/operator/recording-delivery/signing-secret",
            post(routes::recording_delivery::operator_rotate),
        )
        // Where every organisation's call detail records are sent, and whether an organisation may name its
        // own as well; the deliveries, one resent or a range of them after an outage of the receiver.
        .route(
            "/operator/cdr-delivery",
            get(routes::cdr_delivery::operator_get)
                .put(routes::cdr_delivery::operator_set)
                .delete(routes::cdr_delivery::operator_delete),
        )
        .route(
            "/operator/cdr-delivery/signing-secret",
            post(routes::cdr_delivery::operator_rotate),
        )
        .route(
            "/operator/cdr-deliveries",
            get(routes::cdr_delivery::operator_list),
        )
        .route(
            "/operator/cdr-deliveries/{id}/resend",
            post(routes::cdr_delivery::operator_resend),
        )
        // Every organisation's call detail records by cursor: the console, or a token with `cdrs:read`.
        .route("/operator/cdrs", get(routes::cdrs::operator_list))
        .route(
            "/operator/organisations/{id}/queues/status",
            get(routes::queue_status::operator_get),
        )
        .route(
            "/operator/organisations/{id}/queues/{queue_id}/agents",
            get(routes::queue_agents::operator_list),
        )
        .route(
            "/operator/organisations/{id}/queues/{queue_id}/agents/{number}",
            put(routes::queue_agents::operator_set),
        )
        // An organisation's prompts, for a provisioning system: list, upload, fetch and replace audio, delete.
        .route(
            "/operator/organisations/{id}/prompts",
            get(routes::prompts::operator_list)
                .post(routes::prompts::operator_create)
                .layer(DefaultBodyLimit::max(MAX_PROMPT_UPLOAD_BYTES)),
        )
        .route(
            "/operator/organisations/{id}/prompts/{prompt_id}",
            delete(routes::prompts::operator_delete),
        )
        .route(
            "/operator/organisations/{id}/prompts/{prompt_id}/audio",
            get(routes::prompts::operator_audio)
                .put(routes::prompts::operator_replace_audio)
                .layer(DefaultBodyLimit::max(MAX_PROMPT_UPLOAD_BYTES)),
        )
        .route(
            "/operator/cdr-deliveries/resend-from",
            post(routes::cdr_delivery::operator_resend_from),
        )
        // The announcement endpoint the deployment provides for every organisation. Its signing secret
        // comes back once, when it is made, and never otherwise.
        .route(
            "/operator/announcement-endpoint",
            get(routes::announcement_endpoints::operator_get)
                .put(routes::announcement_endpoints::operator_set)
                .delete(routes::announcement_endpoints::operator_delete),
        )
        .route(
            "/operator/announcement-endpoint/signing-secret",
            post(routes::announcement_endpoints::operator_rotate),
        )
        // The deployment's brand. The mark arrives as the raw body, its type read from its bytes.
        .route(
            "/operator/branding",
            get(routes::branding::operator_get).put(routes::branding::operator_set),
        )
        .route(
            "/operator/branding/mark",
            put(routes::branding::operator_set_mark)
                .delete(routes::branding::operator_clear_mark)
                .layer(DefaultBodyLimit::max(
                    routes::branding::MAX_MARK_UPLOAD_BYTES,
                )),
        )
        .route(
            "/operator/branding/assets/{kind}",
            put(routes::branding::operator_set_asset)
                .delete(routes::branding::operator_clear_asset)
                .layer(DefaultBodyLimit::max(
                    routes::branding::MAX_ASSET_UPLOAD_BYTES,
                )),
        )
        // The deployment's own country and network rules, the first part of the console's Security section.
        .route(
            "/operator/security/geo",
            get(routes::security::geo_status)
                .put(routes::security::set_geo_rules)
                .delete(routes::security::clear_geo_rules),
        )
        // The deployment's own address rules, which the TLS proxy enforces, and reloading the proxy.
        .route(
            "/operator/security/addresses",
            get(routes::security::addresses)
                .put(routes::security::set_addresses)
                .delete(routes::security::clear_addresses),
        )
        .route(
            "/operator/security/addresses/apply",
            post(routes::security::reload_proxy),
        )
        // The wide trunk networks the operator exempts from siphon-sip's abuse controls.
        .route(
            "/operator/security/carrier-networks",
            get(routes::carrier_networks::list)
                .post(routes::carrier_networks::approve)
                .delete(routes::carrier_networks::withdraw),
        )
        // The deployment's wildcard certificate, which the TLS proxy obtains through a DNS provider.
        .route(
            "/operator/security/certificate",
            get(routes::security::certificate)
                .put(routes::security::set_certificate)
                .delete(routes::security::clear_certificate),
        )
        .route("/operator/system", get(routes::system::operator_system))
        // The System view. Mounted per component rather than as one endpoint, so a siphon-sip that is
        // struggling shows as one panel saying so instead of delaying the whole page.
        .route("/operator/system/sip", get(routes::operator_system::sip))
        .route(
            "/operator/system/sip/log",
            get(routes::operator_system::sip_log),
        )
        .route(
            "/operator/system/media",
            get(routes::operator_system::media),
        )
        .route("/operator/system/pbx", get(routes::operator_system::pbx))
        // Every node of the cluster on one page: asked of the others over the signed operator fan-out.
        .route("/operator/system/cluster", get(cluster_overview::cluster))
        .route(
            "/operator/system/pbx/log",
            get(routes::operator_system::pbx_log),
        )
        .route(
            "/operator/system/registrations",
            get(routes::operator_system::registrations)
                .delete(routes::operator_system::drop_registration),
        )
        .route(
            "/operator/system/trunk-registrations",
            get(routes::operator_system::trunk_registrations),
        )
        .route("/operator/system/bans", get(routes::operator_system::bans))
        .route(
            "/operator/system/bans/{address}",
            delete(routes::operator_system::unban),
        )
        .route(
            "/operator/system/calls",
            get(routes::operator_system::calls),
        )
        .route(
            "/operator/system/calls/hangup",
            post(routes::operator_system::hang_up),
        )
        .route(
            "/operator/system/series/{name}",
            get(routes::operator_system::series),
        )
        .route("/operator/audit", get(routes::audit::operator_list))
        .route("/operator/captures", get(routes::captures::operator_list))
        .route(
            "/operator/captures/exchange",
            get(routes::captures::operator_exchange),
        )
        .route(
            "/operator/captures/exchange.pcap",
            get(routes::captures::operator_pcap),
        )
        .route(
            "/organisation",
            get(routes::system::organisation).put(routes::system::update_organisation),
        )
        .route(
            "/organisation/default-locale",
            put(routes::system::set_default_locale),
        )
        .route(
            "/organisation/second-factor-policy",
            get(routes::second_factor_policy::get).put(routes::second_factor_policy::put),
        )
        // The origins that may open the organisation's WebSocket SIP from a browser, checked by the TLS proxy
        // through the internal listener's `/ws/allowed`. Defence in depth: an empty list enforces nothing.
        .route(
            "/organisation/websocket-origins",
            get(routes::websocket_origins::get).put(routes::websocket_origins::put),
        )
        .route(
            "/organisation/dialling-plans",
            get(routes::system::dialling_plans),
        )
        .route(
            "/organisation/dialling-plan",
            get(routes::system::dialling_plan).put(routes::system::update_dialling_plan),
        )
        // The organisation's own rules about which addresses may use its web interface, enforced on its own
        // hostnames by the site middleware and nowhere else.
        .route(
            "/settings/access",
            get(routes::access::list).post(routes::access::add),
        )
        .route("/settings/access/{id}", delete(routes::access::remove))
        // Where the organisation's voice bot may hand a caller on: its named destinations and whether it may name
        // any number. Told to the bot by name and description, never by target.
        .route(
            "/settings/transfer-destinations",
            get(routes::transfer::get).put(routes::transfer::put),
        )
        .route(
            "/organisation/outbound-flow",
            get(routes::system::outbound_flow).put(routes::system::set_outbound_flow),
        )
        .route("/system", get(routes::system::system))
        // Which console sections a member may manage. An administrator's alone: not a section anyone can be
        // granted, because a grant over these would be a way to become an administrator.
        .route(
            "/permission-groups/sections",
            get(routes::permission_groups::sections),
        )
        .route(
            "/permission-groups",
            get(routes::permission_groups::list).post(routes::permission_groups::create),
        )
        .route(
            "/permission-groups/{id}",
            get(routes::permission_groups::get)
                .put(routes::permission_groups::update)
                .delete(routes::permission_groups::delete),
        )
        .route(
            "/permission-groups/{id}/members",
            put(routes::permission_groups::set_members),
        )
        // Which group, named by the identity provider or the trusted proxy, puts a person in which permission
        // group: the organisation's, with or without a provider.
        .route(
            "/group-mappings",
            get(routes::permission_groups::mappings).put(routes::permission_groups::set_mappings),
        )
        .route("/users", get(routes::users::list))
        .route("/users/invites", post(routes::users::invite))
        .route(
            "/users/invites/{id}",
            delete(routes::users::withdraw_invite),
        )
        .route("/users/{id}/role", put(routes::users::set_role))
        .route("/users/{id}/name", put(routes::users::rename))
        .route(
            "/users/{id}/spoken-language",
            put(routes::users::set_spoken_language),
        )
        .route(
            "/users/{id}/identity-provider",
            delete(routes::identity_providers::unlink_user),
        )
        .route("/users/{id}", delete(routes::users::remove))
        .route("/audit", get(routes::audit::list))
        .route(
            "/tokens",
            get(routes::tokens::list).post(routes::tokens::issue),
        )
        .route("/tokens/{id}", delete(routes::tokens::revoke))
        .route(
            "/extensions",
            get(routes::extensions::list).post(routes::extensions::create),
        )
        .route(
            "/extensions/{number}",
            put(routes::extensions::update).delete(routes::extensions::delete),
        )
        .route("/credentials", get(routes::extensions::credentials))
        .route(
            "/extensions/registrations",
            get(routes::extensions::registrations),
        )
        .route(
            "/extensions/ims-registrations",
            get(routes::extensions::ims_registrations),
        )
        .route(
            "/extensions/{number}/credential",
            post(routes::extensions::issue_credential)
                .delete(routes::extensions::revoke_credential),
        )
        .route(
            "/extensions/{number}/credentials",
            get(routes::extensions::device_credentials)
                .post(routes::extensions::issue_device_credential),
        )
        .route(
            "/extensions/{number}/credentials/{id}",
            delete(routes::extensions::revoke_device_credential),
        )
        .route(
            "/extensions/{number}/holder",
            put(routes::extensions::set_holder),
        )
        .route(
            "/extensions/{number}/outbound-caller-id",
            put(routes::extensions::set_outbound_caller_id),
        )
        .route(
            "/extensions/{number}/outbound-flow",
            put(routes::extensions::set_outbound_flow),
        )
        .route(
            "/extensions/{number}/registration",
            put(routes::extensions::set_registration),
        )
        .route(
            "/extensions/{number}/forwarding",
            put(routes::extensions::set_forwarding),
        )
        .route(
            "/extensions/{number}/do-not-disturb",
            put(routes::extensions::set_do_not_disturb),
        )
        .route(
            "/extensions/{number}/withhold-caller-id",
            put(routes::extensions::set_withhold_caller_id),
        )
        .route(
            "/extensions/{number}/reject-anonymous",
            put(routes::extensions::set_reject_anonymous),
        )
        .route(
            "/extensions/{number}/mailbox",
            post(routes::extensions::create_mailbox),
        )
        .route(
            "/extensions/{number}/provisioning",
            post(routes::provisioning::issue),
        )
        // The organisation's Microsoft Teams connection, and which of its extensions ring a Teams user. Its
        // administrator's, because they hold the Teams tenant; a number only reaches its own extensions.
        .route("/teams", get(routes::teams::connection))
        .route(
            "/teams/lines/{number}",
            put(routes::teams::bind).delete(routes::teams::unbind),
        )
        // The numbers the organisation takes WhatsApp Business Calling calls on, bound by its administrator
        // from the numbers it owns.
        .route("/whatsapp", get(routes::whatsapp::connection))
        .route(
            "/whatsapp/numbers/{number}",
            put(routes::whatsapp::bind).delete(routes::whatsapp::unbind),
        )
        // The organisation's Arnacon connection, and which of its extensions an app identity calls as. Its
        // administrator's. Calls are not wired to these bindings yet.
        .route("/arnacon", get(routes::arnacon::connection))
        .route(
            "/arnacon/lines/{number}",
            put(routes::arnacon::bind).delete(routes::arnacon::unbind),
        )
        .route(
            "/trunks",
            get(routes::trunks::list).post(routes::trunks::create),
        )
        .route("/trunks/registrations", get(routes::trunks::registrations))
        // The numbers the organisation owns, and which trunk each is assigned to. Under `/trunks` because
        // the Trunks section is where they are managed.
        .route(
            "/trunks/numbers",
            get(routes::numbers::list).post(routes::numbers::create),
        )
        .route(
            "/trunks/numbers/{id}",
            put(routes::numbers::assign).delete(routes::numbers::delete),
        )
        .route(
            "/trunks/{id}/presented-number",
            put(routes::numbers::set_presented_number),
        )
        .route("/trunks/health", get(routes::trunks::health))
        .route(
            "/trunks/{id}",
            get(routes::trunks::get)
                .put(routes::trunks::update)
                .delete(routes::trunks::delete),
        )
        .route(
            "/prompts",
            get(routes::prompts::list)
                .post(routes::prompts::create)
                .layer(DefaultBodyLimit::max(MAX_PROMPT_UPLOAD_BYTES)),
        )
        // Spoken from text by a configured voice, rather than uploaded. The audio lands in the same
        // library, so everything below it is unchanged. A JSON body, not a WAV one, so the prompt body
        // limit does not apply to it.
        .route(
            "/prompts/from-text",
            post(routes::prompts::create_from_text),
        )
        .route(
            "/prompts/{id}/audio/from-text",
            put(routes::prompts::replace_audio_from_text),
        )
        .route(
            "/prompts/{id}",
            put(routes::prompts::update).delete(routes::prompts::delete),
        )
        .route(
            "/prompts/{id}/audio",
            get(routes::prompts::audio)
                .put(routes::prompts::replace_audio)
                .layer(DefaultBodyLimit::max(MAX_PROMPT_UPLOAD_BYTES)),
        )
        .route(
            "/mailboxes",
            get(routes::mailboxes::list).post(routes::mailboxes::create),
        )
        .route(
            "/mailboxes/{id}",
            put(routes::mailboxes::update).delete(routes::mailboxes::delete),
        )
        .route(
            "/mailboxes/{id}/members",
            put(routes::mailboxes::set_members),
        )
        .route("/mailboxes/{id}/messages", get(routes::mailboxes::messages))
        .route(
            "/mailboxes/{id}/messages/{message}/audio",
            get(routes::mailboxes::message_audio),
        )
        .route(
            "/mailboxes/{id}/messages/{message}",
            delete(routes::mailboxes::delete_message),
        )
        .route(
            "/schedules",
            get(routes::schedules::list).post(routes::schedules::create),
        )
        .route(
            "/schedules/{id}",
            get(routes::schedules::get)
                .put(routes::schedules::update)
                .delete(routes::schedules::delete),
        )
        .route(
            "/schedules/{id}/override",
            put(routes::schedules::set_override).delete(routes::schedules::clear_override),
        )
        .route("/schedules/{id}/status", get(routes::schedules::status))
        .route(
            "/toggles",
            get(routes::toggles::list).post(routes::toggles::create),
        )
        .route(
            "/toggles/{id}",
            put(routes::toggles::update).delete(routes::toggles::delete),
        )
        .route(
            "/feature-codes",
            get(routes::feature_codes::list).post(routes::feature_codes::create),
        )
        .route(
            "/feature-codes/{code}",
            put(routes::feature_codes::update).delete(routes::feature_codes::delete),
        )
        .route(
            "/queues",
            get(routes::queues::list).post(routes::queues::create),
        )
        .route("/queues/status", get(routes::queue_status::get))
        .route("/queues/agents", get(routes::queue_agents::list_all))
        .route("/queues/{id}/agents", get(routes::queue_agents::list))
        .route(
            "/queues/{id}/agents/{number}",
            put(routes::queue_agents::set),
        )
        .route(
            "/queues/{id}",
            get(routes::queues::get)
                .put(routes::queues::update)
                .delete(routes::queues::delete),
        )
        .route(
            "/flows",
            get(routes::flows::list).post(routes::flows::create),
        )
        .route(
            "/flows/{id}",
            get(routes::flows::get).delete(routes::flows::delete),
        )
        .route("/flows/{id}/draft", put(routes::flows::save_draft))
        .route("/flows/{id}/publish", post(routes::flows::publish))
        .route("/flows/{id}/versions", get(routes::flows::versions))
        .route(
            "/flows/{id}/versions/{version}",
            get(routes::flows::version),
        )
        .route(
            "/flows/{id}/versions/{version}/live",
            post(routes::flows::make_live),
        )
        // The flow copilot. The availability route carries the disclosure even when nothing is set up,
        // so the page that offers to configure a model says what using it would send; `draft` answers
        // with a document and never saves or publishes one.
        .route("/flows/copilot", get(routes::copilot::availability))
        // What the designer picks from, as ids and names only, so a member granted `flows` alone can use it
        // without the lists behind the sections that own them.
        .route("/directory", get(routes::directory::get))
        .route("/flows/draft", post(routes::copilot::draft))
        // The AI providers an organisation configures for itself, and the voices on them. A provider's
        // key goes in and never comes back out.
        .route("/ai/provider-kinds", get(routes::ai::kinds))
        .route(
            "/ai/providers",
            get(routes::ai::list).post(routes::ai::create),
        )
        .route(
            "/ai/providers/{id}",
            get(routes::ai::get)
                .put(routes::ai::update)
                .delete(routes::ai::delete),
        )
        .route(
            "/ai/voices",
            get(routes::ai::list_voices).post(routes::ai::create_voice),
        )
        .route(
            "/ai/voices/{id}",
            put(routes::ai::update_voice).delete(routes::ai::delete_voice),
        )
        // The recognisers and language models on those same providers. Beside the voices rather than
        // under them: a voice speaks and these two do not, and one provider can hold one of each.
        .route(
            "/ai/models",
            get(routes::ai::list_models).post(routes::ai::create_model),
        )
        .route(
            "/ai/models/{id}",
            put(routes::ai::update_model).delete(routes::ai::delete_model),
        )
        // The organisation's own mail server, overriding the instance default. Its password goes in and
        // never comes back out.
        .route(
            "/mail",
            get(routes::mail::get)
                .put(routes::mail::set)
                .delete(routes::mail::delete),
        )
        .route("/mail/test", post(routes::mail::test))
        // The organisation's voice bots. A secret goes in and never comes back out.
        //
        // The runtime route is not under `/voice-bots`: it says what this deployment can run and what each
        // job of a bot sends, which is the same answer whatever bots an organisation has.
        .route("/voice-runtime", get(routes::voice::hosting))
        .route(
            "/voice-bots",
            get(routes::voice::list).post(routes::voice::create),
        )
        .route(
            "/voice-bots/{id}",
            get(routes::voice::get)
                .put(routes::voice::update)
                .delete(routes::voice::delete),
        )
        // The bot the operator provides, as the organisation sees it: its name, or null. Not a row of
        // `/voice-bots`, which lists what the organisation owns, edits, deletes and names in a flow; this one it
        // can do none of that to, and a client walking that list for ids would trip over it.
        .route("/provided-voice-bot", get(routes::voice::provided))
        // What an organisation sees of the announcement endpoint the deployment provides: id, name, and
        // whether it may add its own. A block may name that id beside the organisation's own endpoints.
        .route(
            "/provided-announcement-endpoint",
            get(routes::announcement_endpoints::provided),
        )
        // What each setting of a bot's `context` sends. A catalogue of this build, not of the organisation,
        // so the console says nothing about a setting the server did not.
        .route("/voice-bot-contexts", get(routes::voice::contexts))
        // What each setting of a bot's `media` does, from the same build-wide catalogue.
        .route("/voice-bot-media", get(routes::voice::media))
        // Each audio setting a bot may change from its `media` preset: what it takes, what it does, and what
        // each preset runs it at. From the same build-wide catalogue, so a console offers what this server
        // checks.
        .route("/voice-bot-audio", get(routes::voice::audio))
        // The organisation's identity provider, which an administrator alone configures.
        .route(
            "/identity-provider",
            get(routes::identity_providers::get)
                .put(routes::identity_providers::put)
                .delete(routes::identity_providers::delete),
        )
        // The organisation's announcement endpoints: the HTTPS addresses a remote announcement asks for audio.
        // Requests are signed: the signing secret comes back once, when it is made (create) or rotated, and
        // never again. The test sends one real request under the operator's
        // destination policy and says whether what came back is a WAV that plays.
        .route(
            "/announcement-endpoints",
            get(routes::announcement_endpoints::list).post(routes::announcement_endpoints::create),
        )
        .route(
            "/announcement-endpoints/{id}",
            get(routes::announcement_endpoints::get)
                .put(routes::announcement_endpoints::update)
                .delete(routes::announcement_endpoints::delete),
        )
        .route(
            "/announcement-endpoints/{id}/signing-secret",
            post(routes::announcement_endpoints::rotate),
        )
        .route(
            "/announcement-endpoints/{id}/test",
            post(routes::announcement_endpoints::test),
        )
        // The organisation's transcriber: one per organisation, because a Transcribe step names none.
        // Its secret goes in and never comes back out, and the answer carries the sentences that say
        // what a transcribed call sends to it — so a console cannot show the address without them.
        .route(
            "/transcriber",
            get(routes::transcription::get)
                .put(routes::transcription::set)
                .delete(routes::transcription::remove),
        )
        // The organisation's translator: one per organisation, because a flow step will name none. Its
        // secret goes in and never comes back out. Nothing translates a call yet.
        .route(
            "/translator",
            get(routes::translators::get)
                .put(routes::translators::set)
                .delete(routes::translators::remove),
        )
        // Whether the organisation takes SIPREC recording sessions, and from which networks. Written here only
        // while the operator lets organisations manage their own.
        .route("/siprec", get(routes::siprec::get).put(routes::siprec::put))
        // Where the organisation's recorded calls are sent, with the same rules for the secrets, and the
        // uploads waiting or done: a dead one is kept and can be sent again.
        .route(
            "/recording-delivery",
            get(routes::recording_delivery::get)
                .put(routes::recording_delivery::set)
                .delete(routes::recording_delivery::remove),
        )
        .route(
            "/recording-delivery/signing-secret",
            post(routes::recording_delivery::rotate),
        )
        .route(
            "/recording-deliveries",
            get(routes::recording_delivery::list),
        )
        .route(
            "/recording-deliveries/{id}/resend",
            post(routes::recording_delivery::resend),
        )
        // Where the organisation's own call detail records go (the operator's receiver gets them as well),
        // with the same rules for the secrets, and the deliveries to it.
        .route(
            "/cdr-delivery",
            get(routes::cdr_delivery::get)
                .put(routes::cdr_delivery::set)
                .delete(routes::cdr_delivery::remove),
        )
        .route(
            "/cdr-delivery/signing-secret",
            post(routes::cdr_delivery::rotate),
        )
        .route("/cdr-deliveries", get(routes::cdr_delivery::list))
        // The organisation's call detail records by cursor: a session in the calls section, or a token with
        // `cdrs:read`.
        .route("/cdrs", get(routes::cdrs::list))
        .route(
            "/cdr-deliveries/{id}/resend",
            post(routes::cdr_delivery::resend),
        )
        .route(
            "/calls",
            get(routes::calls::list).post(routes::placed_calls::originate),
        )
        // Before `/calls/{id}` in reading order only: a literal segment wins over a parameter in the router.
        .route("/calls/live", get(routes::live_calls::list))
        // The same events as they happen, as a server-sent events stream, for a token with `calls:events`.
        .route("/calls/events", get(routes::call_events::stream))
        // What happened to one call, while it is up and after it, for a token with `calls:history`.
        .route("/calls/history", get(routes::call_history::read))
        .route(
            "/calls/live/{id}/hang-up",
            post(routes::live_calls::hang_up),
        )
        // Translation switched on and off mid-call: a session as for the hang-up, or a token with
        // `calls:translate` for a program.
        .route(
            "/calls/live/{id}/translation",
            post(routes::live_calls::translate_on).delete(routes::live_calls::translate_off),
        )
        .route("/calls/{id}", get(routes::placed_calls::placed))
        // A token for one browser call into a flow or number, for an organisation's own backend (`calls:web`).
        .route("/web-calls", post(routes::web_calls::create))
        .route("/web-calls/{id}", get(routes::web_calls::read))
        .route("/calls/{id}/transcript", get(routes::calls::transcript))
        .route(
            "/calls/{id}/legal-hold",
            put(routes::retention::hold_call).delete(routes::retention::release_call),
        )
        .route("/retention", get(routes::retention::get))
        .route(
            "/retention/{kind}",
            put(routes::retention::put).delete(routes::retention::delete),
        )
        .route(
            "/calls/{id}/recording",
            get(routes::calls::recording).delete(routes::calls::delete_recording),
        )
        .route(
            "/calls/{id}/recording/{position}",
            get(routes::calls::recording_audio),
        )
        // An organisation's recordings across calls: the console's Recordings page, and a program holding a
        // token with `recordings:read`. The audio is call content, refused to an operator acting as the
        // organisation, as a call's own recording audio is.
        .route("/recordings", get(routes::recordings::list))
        .route("/recordings/{id}", get(routes::recordings::get))
        .route("/recordings/{id}/audio", get(routes::recordings::audio))
        .route("/captures", get(routes::captures::list))
        .route("/captures/exchange", get(routes::captures::exchange))
        .route("/captures/exchange.pcap", get(routes::captures::pcap))
        .route("/captures/extension", get(routes::captures::extension))
        .route("/captures/trunk", get(routes::captures::trunk))
        .route("/validate", post(routes::flows::validate))
        .route("/simulate", post(simulation::simulate))
        .fallback(api_not_found)
        .layer(DefaultBodyLimit::max(MAX_JSON_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), site::resolve));
    // Only in single-organisation mode: what needs hostnames, and the operator's console, answer as a route
    // that does not exist. Not added otherwise, so a deployment that sets nothing is routed as it always was.
    let api = if state.single_organisation.is_some() {
        api.layer(middleware::from_fn(single_organisation::gate))
    } else {
        api
    };
    // Only when a trusted proxy signs people in: signing in some other way, signing out and an account's own way
    // in are refused, with a code of their own.
    let api = if state.trusted_proxy.is_some() {
        api.layer(middleware::from_fn(trusted_proxy::gate))
    } else {
        api
    }
    .layer(middleware::from_fn(require_requested_with));

    // The MCP endpoint serves programs with an API token, not browsers: it is resolved to its site
    // like the API, but it needs no X-Requested-With (it refuses any request carrying an Origin).
    let mcp = Router::new()
        .route("/mcp", post(mcp::handle))
        .layer(DefaultBodyLimit::max(MAX_JSON_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), site::resolve));

    // The related origins document a browser fetches from an organisation's first hostname before it uses
    // one of its passkeys on another of its hostnames (WebAuthn Level 3 section 5.11). Resolved to its site
    // like the API, so the operator address and a host that is no site have none, rather than the UI.
    let well_known = Router::new()
        .route(
            "/.well-known/webauthn",
            get(routes::passkeys::related_origins),
        )
        .layer(middleware::from_fn_with_state(state.clone(), site::resolve));

    // The provisioning links a phone fetches. Resolved to a site like the API, so a token only
    // works on the hostnames of the organisation it was issued for, but outside /api/v1 and outside
    // the X-Requested-With gate: what follows the link is a phone, not our own page.
    let provisioning = Router::new()
        .route(
            &format!("{}/{{token}}", routes::provisioning::PROVISIONING_PATH),
            get(routes::provisioning::fetch),
        )
        .layer(middleware::from_fn_with_state(state.clone(), site::resolve));

    // What a voice bot fetches and reports to. Outside `/api/v1` and outside the X-Requested-With gate,
    // like the provisioning link a phone fetches: the thing calling these is a service the organisation
    // runs, not our own page. Not site-resolved either — the session token says which organisation the
    // call belongs to, and a bot reaching us by any of its hostnames is still that organisation's bot.
    let voice = voice_router();

    // What a transcriber fetches and posts to. Outside `/api/v1` and outside the X-Requested-With gate for
    // the same reason the voice routes are: the thing calling these is a service the organisation runs.
    // Not site-resolved either — the session token says which organisation the call belongs to.
    //
    // A router of its own rather than two more routes on `voice`, because the body limit is three orders
    // of magnitude larger: a bot's report is a few fields and a whole call's transcript is not.
    let transcription = Router::new()
        .route(
            "/transcription/sessions/{token}",
            get(routes::transcription::brief),
        )
        .route(
            "/transcription/sessions/{token}/transcript",
            post(routes::transcription::transcript),
        )
        .layer(DefaultBodyLimit::max(
            routes::transcription::MAX_TRANSCRIPT_BYTES,
        ));

    // What a translator reads about the call it holds a session for. Its own router for the reason the
    // transcriber's is: outside `/api/v1`, outside the gate, authenticated by the translator's own secret.
    let translation = Router::new().route(
        "/translation/sessions/{token}",
        get(routes::translation_session::brief),
    );

    let mut top = Router::new()
        .nest("/api/v1", api)
        .merge(voice)
        .merge(cluster_calls_router())
        .merge(transcription)
        .merge(translation)
        .merge(mcp)
        .merge(well_known)
        .merge(provisioning);
    // Served on the internal listener instead; see `internal_router`.
    top = top
        .route("/internal", any(internal_not_here))
        .route("/internal/{*rest}", any(internal_not_here));
    top.fallback(ui::serve)
        // Inside the headers below, so a refused prefix answers with them too.
        .layer(middleware::from_fn_with_state(
            state.trusted_proxy.clone(),
            forwarded_prefix::apply,
        ))
        .layer(middleware::from_fn_with_state(
            ResponseHeaders::for_frame_ancestors(&state.frame_ancestors),
            security_headers,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            metrics::count_request,
        ))
        .layer(middleware::from_fn(log_request))
        .with_state(state)
}

/// `/internal` on the main listener: not served here, answered as no route at all.
async fn internal_not_here() -> StatusCode {
    StatusCode::NOT_FOUND
}

async fn api_not_found() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such endpoint")
}

/// Refuse changing requests that lack the `X-Requested-With` header. The refusal names the header but not
/// the value it takes: it is answered before the request is resolved to a site, so a host that is no site
/// would otherwise read the product's name in it.
///
/// A program presenting an API token — an operator's or an organisation's — with no cookie and no `Origin`,
/// needs no such header: it carries no credential a browser would attach by itself, which is all the header
/// guards against (see `operator_access::is_a_token_request`). Whether the token may make the change is
/// still decided by the route, like any other request's.
async fn require_requested_with(request: Request, next: Next) -> Response {
    let safe = matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS
    );
    let marked = request
        .headers()
        .get(REQUESTED_WITH)
        .is_some_and(|value| value == REQUESTED_WITH_VALUE);
    if safe || marked || operator_access::is_a_token_request(request.headers()) {
        next.run(request).await
    } else {
        ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "changing requests must carry the X-Requested-With header",
        )
        .into_response()
    }
}

/// The content security policy every response carries unless it sets its own, with no framing. It allows
/// only this origin (inline styles excepted: the flow canvas positions blocks with them).
const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self'; font-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

/// What `security_headers` writes on every response, worked out once when the router is built.
#[derive(Clone)]
struct ResponseHeaders {
    content_security_policy: HeaderValue,
    /// The same policy for a page that names a `<base>` (a trusted proxy's path prefix): `base-uri 'self'`
    /// where the policy says `'none'`, which would make the browser ignore the element. Only that page has it.
    content_security_policy_with_base: HeaderValue,
    /// `DENY` unless an origin may frame the interface. `X-Frame-Options` cannot name an origin, so where
    /// one may, it is left out and the policy's `frame-ancestors` alone decides.
    frame_options: Option<HeaderValue>,
}

impl ResponseHeaders {
    /// The headers for a deployment that lets `origins` frame the interface; none, no page may.
    fn for_frame_ancestors(origins: &[String]) -> Self {
        let deny = Self {
            content_security_policy: HeaderValue::from_static(CONTENT_SECURITY_POLICY),
            content_security_policy_with_base: with_base(CONTENT_SECURITY_POLICY),
            frame_options: Some(HeaderValue::from_static("DENY")),
        };
        if origins.is_empty() {
            return deny;
        }
        let policy = CONTENT_SECURITY_POLICY.replace(
            "frame-ancestors 'none'",
            &format!("frame-ancestors {}", origins.join(" ")),
        );
        match HeaderValue::from_str(&policy) {
            Ok(content_security_policy) => Self {
                content_security_policy_with_base: with_base(&policy),
                content_security_policy,
                frame_options: None,
            },
            // The configuration only lets through origins that fit in a header, so this is a state built
            // some other way. Framing is then refused, the direction that exposes nothing.
            Err(error) => {
                tracing::error!(
                    %error,
                    ?origins,
                    "the frame ancestors do not fit in a header; no page may frame the interface"
                );
                deny
            }
        }
    }

    /// The headers, with the policy that lets the page name its `<base>` when it does.
    fn apply_to(&self, headers: &mut axum::http::HeaderMap, names_base: bool) {
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        match &self.frame_options {
            Some(value) => {
                headers.insert(header::X_FRAME_OPTIONS, value.clone());
            }
            None => {
                headers.remove(header::X_FRAME_OPTIONS);
            }
        }
        headers.insert(
            header::REFERRER_POLICY,
            HeaderValue::from_static("same-origin"),
        );
        // A response that set its own policy keeps it: the brand mark's is stricter than this one.
        let policy = if names_base {
            &self.content_security_policy_with_base
        } else {
            &self.content_security_policy
        };
        headers
            .entry(header::CONTENT_SECURITY_POLICY)
            .or_insert_with(|| policy.clone());
    }
}

/// `policy` with `base-uri 'self'` in place of `base-uri 'none'`: the one change a page under a path prefix
/// needs, because a `<base>` is ignored under `'none'`. The rest of the policy is as it was.
fn with_base(policy: &str) -> HeaderValue {
    let with_base = policy.replace("base-uri 'none'", "base-uri 'self'");
    HeaderValue::from_str(&with_base).unwrap_or_else(|error| {
        tracing::error!(%error, policy = with_base, "the content security policy for a page under a path prefix is not a valid header; the plain policy is used, so such a page will not load its files");
        HeaderValue::from_static(CONTENT_SECURITY_POLICY)
    })
}

/// Headers every response carries: no sniffing, framing only by the allowed origins, and the content
/// security policy (`ResponseHeaders`).
async fn security_headers(
    State(policy): State<ResponseHeaders>,
    request: Request,
    next: Next,
) -> Response {
    let mut response = next.run(request).await;
    let names_base = response
        .extensions()
        .get::<forwarded_prefix::NamesBase>()
        .is_some();
    policy.apply_to(response.headers_mut(), names_base);
    response
}

async fn log_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let started = Instant::now();
    let response = next.run(request).await;
    let status = response.status();
    let elapsed_ms = started.elapsed().as_millis();
    if status.is_server_error() {
        tracing::warn!(%method, path, status = status.as_u16(), elapsed_ms, "request failed");
    } else {
        tracing::debug!(%method, path, status = status.as_u16(), elapsed_ms, "request");
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_frame_ancestors_no_page_may_frame_the_interface() {
        let mut headers = axum::http::HeaderMap::new();
        ResponseHeaders::for_frame_ancestors(&[]).apply_to(&mut headers, false);
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            CONTENT_SECURITY_POLICY
        );
        assert!(CONTENT_SECURITY_POLICY.contains("frame-ancestors 'none';"));
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn named_frame_ancestors_are_the_policys_and_x_frame_options_is_left_out() {
        let origins = [
            "https://console.example.com".to_owned(),
            "https://cloud.example.com:8443".to_owned(),
        ];
        let mut headers = axum::http::HeaderMap::new();
        // A response that came back with one still loses it: it cannot name the origins.
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        ResponseHeaders::for_frame_ancestors(&origins).apply_to(&mut headers, false);
        assert!(!headers.contains_key(header::X_FRAME_OPTIONS));
        let policy = headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("ascii");
        assert!(
            policy.contains(
                "; frame-ancestors https://console.example.com https://cloud.example.com:8443;"
            ),
            "{policy}"
        );
        // The rest of the policy is unchanged.
        assert_eq!(
            policy.replace(
                "frame-ancestors https://console.example.com https://cloud.example.com:8443",
                "frame-ancestors 'none'"
            ),
            CONTENT_SECURITY_POLICY
        );
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    }

    #[test]
    fn only_a_page_that_names_a_base_may_name_one_and_nothing_else_is_loosened() {
        let policies = ResponseHeaders::for_frame_ancestors(&["'self'".to_owned()]);
        let mut plain = axum::http::HeaderMap::new();
        policies.apply_to(&mut plain, false);
        let mut based = axum::http::HeaderMap::new();
        policies.apply_to(&mut based, true);
        let plain = plain[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("ascii")
            .to_owned();
        let based = based[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("ascii")
            .to_owned();
        assert!(plain.contains("base-uri 'none'"), "{plain}");
        assert!(based.contains("base-uri 'self'"), "{based}");
        assert_eq!(based.replace("base-uri 'self'", "base-uri 'none'"), plain);
        assert!(based.contains("script-src 'self';"));
    }

    #[test]
    fn the_self_keyword_goes_into_the_policy_as_the_keyword() {
        let origins = [
            "'self'".to_owned(),
            "https://console.example.com".to_owned(),
        ];
        let mut headers = axum::http::HeaderMap::new();
        ResponseHeaders::for_frame_ancestors(&origins).apply_to(&mut headers, false);
        assert!(!headers.contains_key(header::X_FRAME_OPTIONS));
        let policy = headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("ascii");
        assert!(
            policy.contains("; frame-ancestors 'self' https://console.example.com;"),
            "{policy}"
        );
        assert_eq!(
            policy.replace(
                "frame-ancestors 'self' https://console.example.com",
                "frame-ancestors 'none'"
            ),
            CONTENT_SECURITY_POLICY
        );
    }

    #[test]
    fn a_response_with_its_own_policy_keeps_it_when_framing_is_allowed() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; sandbox"),
        );
        ResponseHeaders::for_frame_ancestors(&["https://console.example.com".to_owned()])
            .apply_to(&mut headers, false);
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; sandbox"
        );
    }

    #[test]
    fn frame_ancestors_that_cannot_be_a_header_refuse_framing_rather_than_break_the_header() {
        let mut headers = axum::http::HeaderMap::new();
        ResponseHeaders::for_frame_ancestors(&["https://console.example.com\n".to_owned()])
            .apply_to(&mut headers, false);
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(
            headers[header::CONTENT_SECURITY_POLICY],
            CONTENT_SECURITY_POLICY
        );
    }

    #[test]
    fn the_setup_gate_accepts_only_its_code_and_only_while_open() {
        let gate = SetupGate::open("5f2a9c".to_owned());
        assert!(gate.accepts("5f2a9c"));
        assert!(!gate.accepts("5f2a9d"));
        assert!(!gate.accepts("5f2a9"));
        assert!(!gate.accepts(""));
        gate.close();
        assert!(!gate.accepts("5f2a9c"));
        assert!(!SetupGate::closed().accepts(""));
    }
}
