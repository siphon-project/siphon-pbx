//! Which routes at the operator address an operator token may use, and with which scope.
//!
//! **One table, [`ROUTES`], is the whole decision.** Every route under `/operator` is in it, with one of
//! three answers: [`Access::Open`] (it needs nobody signed in, such as signing in), [`Access::Session`] (an
//! operator signed in at the console, never a token) or [`Access::Token`] (a session, or a token carrying
//! that scope). [`crate::session::CurrentOperator`] reads it for every request that presents a token, by the
//! route the request matched, and a route missing from it is answered as [`Access::Session`]: closed to
//! tokens until somebody decides otherwise. A test reads the router's own source for every `/operator`
//! route and fails on one the table does not name, so that decision cannot be skipped by adding a route.
//!
//! What stays [`Access::Session`] on purpose: an operator's own account and sessions; the other operators;
//! issuing and revoking tokens (a token must not mint one that outlives it); entering an organisation to act
//! as it, which is an organisation's whole configuration and its call content behind one link; the
//! deployment's mail server, whose password a write sets; the brand; the deployment's country and network
//! rules and address rules, and its policy on a voice bot sending a caller to any number, which apply to every
//! organisation at once; the System view, which lists and ends
//! every organisation's live calls; the audit log; and the captures, which are every organisation's SIP.
//!
//! A token is never accepted on an organisation's own hostname at all: those routes resolve who is asking
//! from the organisation's sessions only, so an operator token reads no organisation's calls (the history of one call, which names no audio or words, is the
//! exception that has a scope of its own, at the operator address), recordings,
//! transcripts or voicemail there. A token reaches an organisation's secrets only through a secret scope
//! (`trunks:secrets`, `extensions:credentials`): `trunks:secrets` no row of [`ROUTES`] names, it is checked in
//! the write that would set or move one; `extensions:credentials` is a row's scope, and is checked in the
//! write again. Both from [`secret_authority`].

use axum::extract::MatchedPath;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use siphon_pbx_core::audit::SecretAuthority;
use siphon_pbx_core::operator_tokens::{self, Presented, Scope};
use siphon_pbx_core::operators::SessionOperator;

use crate::AppState;
use crate::error::ApiError;

/// Who may use a route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    /// Nobody needs to be signed in: setting up, joining and signing in.
    Open,
    /// An operator signed in at the console, and never a token.
    Session,
    /// An operator signed in at the console, or a token carrying this scope.
    Token(Scope),
}

/// One route at the operator address: its method, its path as the router writes it (under `/api/v1`), and
/// who may use it.
#[derive(Debug, Clone, Copy)]
pub struct Route {
    pub method: &'static str,
    pub path: &'static str,
    pub access: Access,
}

const fn route(method: &'static str, path: &'static str, access: Access) -> Route {
    Route {
        method,
        path,
        access,
    }
}

const READ: Access = Access::Token(Scope::OrganisationsRead);
const WRITE: Access = Access::Token(Scope::OrganisationsWrite);
const VOICE_BOT: Access = Access::Token(Scope::VoiceBotWrite);
const BOTS: Access = Access::Token(Scope::OrganisationsBots);
const TRUNKS_READ: Access = Access::Token(Scope::TrunksRead);
const TRUNKS_WRITE: Access = Access::Token(Scope::TrunksWrite);
const EXTENSIONS_READ: Access = Access::Token(Scope::ExtensionsRead);
const EXTENSIONS_WRITE: Access = Access::Token(Scope::ExtensionsWrite);
const EXTENSIONS_CREDENTIALS: Access = Access::Token(Scope::ExtensionsCredentials);
const NUMBERS_READ: Access = Access::Token(Scope::NumbersRead);
const NUMBERS_WRITE: Access = Access::Token(Scope::NumbersWrite);
const FLOWS_WRITE: Access = Access::Token(Scope::FlowsWrite);
const CALLS_WEB: Access = Access::Token(Scope::CallsWeb);
const CALLS_ORIGINATE: Access = Access::Token(Scope::CallsOriginate);
const CDRS_READ: Access = Access::Token(Scope::CdrsRead);
const PROMPTS_READ: Access = Access::Token(Scope::PromptsRead);
const PROMPTS_WRITE: Access = Access::Token(Scope::PromptsWrite);
const QUEUES_READ: Access = Access::Token(Scope::QueuesRead);
const QUEUES_AGENTS: Access = Access::Token(Scope::QueuesAgents);
const CALLS_HISTORY: Access = Access::Token(Scope::CallsHistory);
const SESSION: Access = Access::Session;
const OPEN: Access = Access::Open;

/// Every route at the operator address. IMS routes are part of how the operator sets an organisation up, so
/// they take the organisations scopes rather than one of their own.
pub const ROUTES: &[Route] = &[
    // Setting up, joining and signing in: nobody is signed in yet.
    route("POST", "/operator/setup", OPEN),
    route("POST", "/operator/join/invite", OPEN),
    route("POST", "/operator/join", OPEN),
    route("POST", "/operator/session", OPEN),
    route("DELETE", "/operator/session", OPEN),
    route("POST", "/operator/session/second-factor", OPEN),
    route("POST", "/operator/session/passkey/options", OPEN),
    route("POST", "/operator/session/passkey", OPEN),
    // The signed-in operator's own account.
    route("GET", "/operator/session", SESSION),
    route("PUT", "/operator/session/password", SESSION),
    route("PUT", "/operator/session/locale", SESSION),
    route("GET", "/operator/session/second-factor", SESSION),
    route("DELETE", "/operator/session/second-factor", SESSION),
    route("POST", "/operator/session/second-factor/enrolment", SESSION),
    route(
        "POST",
        "/operator/session/second-factor/enrolment/confirm",
        SESSION,
    ),
    route(
        "POST",
        "/operator/session/second-factor/recovery-codes",
        SESSION,
    ),
    route("GET", "/operator/session/passkeys", SESSION),
    route("POST", "/operator/session/passkeys", SESSION),
    route("POST", "/operator/session/passkeys/registration", SESSION),
    route("PUT", "/operator/session/passkeys/{id}", SESSION),
    route("DELETE", "/operator/session/passkeys/{id}", SESSION),
    // The other operators, and the tokens.
    route("GET", "/operator/operators", SESSION),
    route("POST", "/operator/operators/invite", SESSION),
    route("DELETE", "/operator/operators/{id}", SESSION),
    route("GET", "/operator/tokens", SESSION),
    route("POST", "/operator/tokens", SESSION),
    route("DELETE", "/operator/tokens/{id}", SESSION),
    // The organisations, as the operator sets them up.
    route("GET", "/operator/organisations", READ),
    route("GET", "/operator/dialling-plans", READ),
    route("POST", "/operator/organisations", WRITE),
    route(
        "PUT",
        "/operator/organisations/by-ref/{external_ref}",
        WRITE,
    ),
    route("GET", "/operator/organisations/{id}", READ),
    route("PUT", "/operator/organisations/{id}", WRITE),
    // Disabling, enabling and deleting are how a provisioning system ends a customer: the same scope that
    // creates one.
    route("DELETE", "/operator/organisations/{id}", WRITE),
    route("POST", "/operator/organisations/{id}/disable", WRITE),
    route("POST", "/operator/organisations/{id}/enable", WRITE),
    route("POST", "/operator/organisations/{id}/hostnames", WRITE),
    route(
        "DELETE",
        "/operator/organisations/{id}/hostnames/{hostname}",
        WRITE,
    ),
    route("PUT", "/operator/organisations/{id}/sip-domain", WRITE),
    route("PUT", "/operator/organisations/{id}/external-ref", WRITE),
    // Its dialling plan: how a plan reaches an organisation created before one was required.
    route("GET", "/operator/organisations/{id}/dialling-plan", READ),
    route("PUT", "/operator/organisations/{id}/dialling-plan", WRITE),
    // An organisation's own access rules: reading them, and clearing them for an organisation that has shut
    // itself out.
    route("GET", "/operator/organisations/{id}/access", READ),
    route("DELETE", "/operator/organisations/{id}/access", WRITE),
    // Which ways in an organisation allows, and the way back for one that allows its identity provider only
    // while the provider is down.
    route("GET", "/operator/organisations/{id}/sign-in-methods", READ),
    route(
        "POST",
        "/operator/organisations/{id}/sign-in-methods/reset",
        WRITE,
    ),
    route("PUT", "/operator/organisations/{id}/ims-domain", WRITE),
    route("PUT", "/operator/organisations/{id}/ims-pcscf", WRITE),
    route(
        "PUT",
        "/operator/organisations/{id}/conference-factory-uri",
        WRITE,
    ),
    route("GET", "/operator/organisations/{id}/ims-lines", READ),
    // Which devices of each IMS line are registered: how the operator's IMS set-up stands, not a call.
    route(
        "GET",
        "/operator/organisations/{id}/ims-registrations",
        READ,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/ims-lines/{extension}",
        WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/ims-lines/{extension}",
        WRITE,
    ),
    // Microsoft Teams: whether this deployment is a Teams SBC, and an organisation's subdomain under it.
    // Part of setting an organisation up, as its IMS domain is, so the organisations scopes.
    route("GET", "/operator/teams", READ),
    // Arnacon: whether this deployment is an Arnacon app endpoint, and the domain it is served under.
    route("GET", "/operator/arnacon", READ),
    route("PUT", "/operator/organisations/{id}/teams-label", WRITE),
    route("DELETE", "/operator/organisations/{id}/teams-label", WRITE),
    // Its transfer destinations: what its voice bot may hand a caller to, set from a provisioning system.
    route(
        "GET",
        "/operator/organisations/{id}/transfer-destinations",
        READ,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/transfer-destinations",
        WRITE,
    ),
    // Whether it takes SIPREC recording sessions and from where: part of setting it up, which a provisioning
    // system does from its own records.
    // The origins that may open its WebSocket SIP from a browser: part of setting it up for web calls from its
    // own site, which a provisioning system does from its own records.
    route(
        "GET",
        "/operator/organisations/{id}/websocket-origins",
        READ,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/websocket-origins",
        WRITE,
    ),
    route("GET", "/operator/organisations/{id}/siprec", READ),
    route("PUT", "/operator/organisations/{id}/siprec", WRITE),
    route("POST", "/operator/organisations/{id}/invite", WRITE),
    // A token that lets a browser call into one of its flows or numbers, and what became of one: the scope
    // that costs the organisation calls. Its limits are the organisation's setup, so the organisations scopes.
    route("POST", "/operator/organisations/{id}/web-calls", CALLS_WEB),
    route(
        "GET",
        "/operator/organisations/{id}/web-calls/{call_id}",
        CALLS_WEB,
    ),
    route("GET", "/operator/organisations/{id}/web-call-limits", READ),
    route("PUT", "/operator/organisations/{id}/web-call-limits", WRITE),
    // A call placed for it, and what became of one: the other scope that costs the organisation calls. A scope
    // of its own, as `calls:web` is, and implied by no other.
    route(
        "POST",
        "/operator/organisations/{id}/calls",
        CALLS_ORIGINATE,
    ),
    route(
        "GET",
        "/operator/organisations/{id}/calls/{call_id}",
        CALLS_ORIGINATE,
    ),
    // How long data is kept. The policy is the operator's at the console, since it decides what every
    // organisation loses and when; reading it and setting one organisation's value are a provisioning
    // system's. A legal hold stops deletion and lifting one resumes it, so those are the console's alone.
    route("GET", "/operator/retention", READ),
    route("PUT", "/operator/retention", SESSION),
    route("GET", "/operator/retention/organisations", READ),
    // What each organisation stores, read from the leader's last measurement: a provisioning system reads it
    // beside the policy.
    route("GET", "/operator/storage", READ),
    route(
        "PUT",
        "/operator/organisations/{id}/retention/{kind}",
        WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/retention/{kind}",
        WRITE,
    ),
    route("PUT", "/operator/organisations/{id}/legal-hold", SESSION),
    route("DELETE", "/operator/organisations/{id}/legal-hold", SESSION),
    route(
        "DELETE",
        "/operator/organisations/{id}/calls/{call_id}/legal-hold",
        SESSION,
    ),
    // Its own voice bots, from a provisioning system, by name. One scope for reading and writing, and the
    // secret-bearing one: it sets a bot's secret and the address its audio goes to. It is not
    // `voice-bot:write`, which is the deployment's own bot.
    route("GET", "/operator/organisations/{id}/voice-bots", BOTS),
    route(
        "PUT",
        "/operator/organisations/{id}/voice-bots/by-name/{name}",
        BOTS,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/voice-bots/{bot_id}",
        BOTS,
    ),
    // Its trunks, from a provisioning system. Reading and writing have scopes of their own, and a trunk's
    // password a third (`trunks:secrets`) that is checked beside `trunks:write` in the write itself: setting
    // or moving a secret is not a route's decision but the body's, so it is not a row here.
    route("GET", "/operator/organisations/{id}/trunks", TRUNKS_READ),
    route(
        "GET",
        "/operator/organisations/{id}/trunks/{trunk_id}",
        TRUNKS_READ,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/trunks/by-name/{name}",
        TRUNKS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/trunks/{trunk_id}/presented-number",
        TRUNKS_WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/trunks/{trunk_id}",
        TRUNKS_WRITE,
    ),
    // Its extensions, from a provisioning system, by number (unique in the organisation). Reading, writing and
    // the credential a phone registers with have a scope each: `extensions:write` reaches no credential, and a
    // credential is issued, rotated or revoked only with `extensions:credentials`, which the write checks
    // again against the core's secret authority (see [`secret_authority`]).
    route(
        "GET",
        "/operator/organisations/{id}/extensions",
        EXTENSIONS_READ,
    ),
    route(
        "GET",
        "/operator/organisations/{id}/extensions/{number}",
        EXTENSIONS_READ,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/extensions/{number}",
        EXTENSIONS_WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/extensions/{number}",
        EXTENSIONS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/extensions/{number}/registration",
        EXTENSIONS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/extensions/{number}/outbound-caller-id",
        EXTENSIONS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/extensions/{number}/outbound-flow",
        EXTENSIONS_WRITE,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/extensions/{number}/mailbox",
        EXTENSIONS_WRITE,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/extensions/{number}/credential",
        EXTENSIONS_CREDENTIALS,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/extensions/{number}/credential",
        EXTENSIONS_CREDENTIALS,
    ),
    route(
        "GET",
        "/operator/organisations/{id}/extensions/{number}/credentials",
        EXTENSIONS_READ,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/extensions/{number}/credentials",
        EXTENSIONS_CREDENTIALS,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/extensions/{number}/credentials/{credential_id}",
        EXTENSIONS_CREDENTIALS,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/extensions/{number}/ice-servers",
        EXTENSIONS_CREDENTIALS,
    ),
    // Its numbers, which lead to its flows, and the default flow. A number or a block is added to the live
    // version of a flow the request names as a new published version, so `numbers:write` reaches no other part
    // of a flow; applying the default flow or the default outbound flow writes one flow of a fixed shape, which
    // is `flows:write`. No scope reads a flow's blocks: `flows:read` is not one an operator token has.
    route("GET", "/operator/organisations/{id}/numbers", NUMBERS_READ),
    route(
        "PUT",
        "/operator/organisations/{id}/numbers/{number}",
        NUMBERS_WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/numbers/{number}",
        NUMBERS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/number-ranges/{range}",
        NUMBERS_WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/number-ranges/{range}",
        NUMBERS_WRITE,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/default-flow",
        FLOWS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/default-flow",
        FLOWS_WRITE,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/default-flow/replace",
        FLOWS_WRITE,
    ),
    // The default outbound flow: one flow of a fixed shape again, made the organisation's outbound flow.
    route(
        "POST",
        "/operator/organisations/{id}/default-outbound-flow",
        FLOWS_WRITE,
    ),
    // The flow the organisation's placed calls run, made and amended: `flows:write`, as the other default flows.
    route(
        "POST",
        "/operator/organisations/{id}/default-placed-flow",
        FLOWS_WRITE,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/default-placed-flow",
        FLOWS_WRITE,
    ),
    // The numbers it owns, which a flow may claim only from, so `numbers:write` can make a number claimable
    // and `numbers:read` can read the list.
    route(
        "GET",
        "/operator/organisations/{id}/owned-numbers",
        NUMBERS_READ,
    ),
    route(
        "POST",
        "/operator/organisations/{id}/owned-numbers",
        NUMBERS_WRITE,
    ),
    route(
        "PATCH",
        "/operator/organisations/{id}/owned-numbers/{entry}",
        NUMBERS_WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/owned-numbers/{entry}",
        NUMBERS_WRITE,
    ),
    // Entering an organisation to act as it.
    route("POST", "/operator/organisations/{id}/view", SESSION),
    // The mail server, whose password a write sets.
    route("GET", "/operator/mail", SESSION),
    route("PUT", "/operator/mail", SESSION),
    route("DELETE", "/operator/mail", SESSION),
    route("POST", "/operator/mail/test", SESSION),
    // The voice bot the deployment provides.
    route("GET", "/operator/voice-bot-contexts", VOICE_BOT),
    route("GET", "/operator/voice-bot-media", VOICE_BOT),
    route("GET", "/operator/voice-bot-audio", VOICE_BOT),
    route("GET", "/operator/voice-bot", VOICE_BOT),
    route("PUT", "/operator/voice-bot", VOICE_BOT),
    route("DELETE", "/operator/voice-bot", VOICE_BOT),
    // The translator the deployment provides, beside the bot: the same kind of service, reached by the same
    // engine, and the same scope. A token that may point every organisation's voice bot somewhere may point its
    // translator there too, so this widens nothing.
    route("GET", "/operator/translator", VOICE_BOT),
    route("PUT", "/operator/translator", VOICE_BOT),
    route("DELETE", "/operator/translator", VOICE_BOT),
    // The caps on how many calls may be translated at once, beside the translator they limit and under the same
    // scope: a token that may point every organisation's calls at a translator may bound how many are sent.
    route("GET", "/operator/translation-limits", VOICE_BOT),
    route("PUT", "/operator/translation-limits", VOICE_BOT),
    route(
        "PUT",
        "/operator/organisations/{id}/translation-limit",
        VOICE_BOT,
    ),
    // Bringing the organisations that exist up to the current default flow (or listing what it would do): the
    // operator's, beside the bot it is a default of, and a request nothing else makes.
    route("POST", "/operator/voice-bot/default-flow", VOICE_BOT),
    // The flow those default flows are made from: chosen from an organisation's live flow, read and cleared.
    route(
        "GET",
        "/operator/voice-bot/default-flow-template",
        VOICE_BOT,
    ),
    route(
        "PUT",
        "/operator/voice-bot/default-flow-template",
        VOICE_BOT,
    ),
    route(
        "DELETE",
        "/operator/voice-bot/default-flow-template",
        VOICE_BOT,
    ),
    // The recording notice new organisations hear: an audio upload at the console, as the brand's mark is, so a
    // session and not a token. A configuration-management run carries it as a file (`voice-bot apply`).
    route("GET", "/operator/voice-bot/notice", SESSION),
    route("PUT", "/operator/voice-bot/notice", SESSION),
    route("DELETE", "/operator/voice-bot/notice", SESSION),
    // Where recorded calls are sent, and its secrets: an operator at the console only. A token with a scope
    // of its own would be a credential that could redirect every organisation's recordings.
    route("GET", "/operator/recording-delivery", SESSION),
    route("PUT", "/operator/recording-delivery", SESSION),
    route("DELETE", "/operator/recording-delivery", SESSION),
    route(
        "POST",
        "/operator/recording-delivery/signing-secret",
        SESSION,
    ),
    // Where every organisation's call detail records are sent, its secrets, and the deliveries: an operator at
    // the console only, for the same reason. A token with a scope of its own would be a credential that
    // could redirect every organisation's billing records.
    route("GET", "/operator/cdr-delivery", SESSION),
    route("PUT", "/operator/cdr-delivery", SESSION),
    route("DELETE", "/operator/cdr-delivery", SESSION),
    route("POST", "/operator/cdr-delivery/signing-secret", SESSION),
    route("GET", "/operator/cdr-deliveries", SESSION),
    // The records themselves, by cursor, for every organisation or one: a reporting system's read-only scope.
    // The deliveries above stay the console's, since a token that set them could redirect the records.
    route("GET", "/operator/cdrs", CDRS_READ),
    // An organisation's prompts: what a hold prompt or a flow plays, uploaded from a provisioning system.
    route("GET", "/operator/organisations/{id}/prompts", PROMPTS_READ),
    route(
        "POST",
        "/operator/organisations/{id}/prompts",
        PROMPTS_WRITE,
    ),
    route(
        "DELETE",
        "/operator/organisations/{id}/prompts/{prompt_id}",
        PROMPTS_WRITE,
    ),
    route(
        "GET",
        "/operator/organisations/{id}/prompts/{prompt_id}/audio",
        PROMPTS_READ,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/prompts/{prompt_id}/audio",
        PROMPTS_WRITE,
    ),
    // How an organisation's queues are doing right now, as counts: a wallboard's read-only scope.
    route(
        "GET",
        "/operator/organisations/{id}/queues/status",
        QUEUES_READ,
    ),
    // Who is logged in to an organisation's queues, for the system its agents work in.
    route(
        "GET",
        "/operator/organisations/{id}/queues/{queue_id}/agents",
        QUEUES_AGENTS,
    ),
    route(
        "PUT",
        "/operator/organisations/{id}/queues/{queue_id}/agents/{number}",
        QUEUES_AGENTS,
    ),
    // What happened to one call of an organisation, while it is up and after it: a program's read-only scope.
    route(
        "GET",
        "/operator/organisations/{id}/calls/history",
        CALLS_HISTORY,
    ),
    route("POST", "/operator/cdr-deliveries/{id}/resend", SESSION),
    route("POST", "/operator/cdr-deliveries/resend-from", SESSION),
    // The announcement endpoint the deployment provides, and its signing secret: an operator at the console
    // only, as the recording receiver's is. A token with a scope of its own would be a credential that could
    // redirect every organisation's announcements.
    route("GET", "/operator/announcement-endpoint", SESSION),
    route("PUT", "/operator/announcement-endpoint", SESSION),
    route("DELETE", "/operator/announcement-endpoint", SESSION),
    route(
        "POST",
        "/operator/announcement-endpoint/signing-secret",
        SESSION,
    ),
    // Whether organisations may let their voice bot send a caller to any number, for every organisation at once.
    // Whether organisations may manage their own SIPREC settings, for every organisation at once.
    route("GET", "/operator/siprec", SESSION),
    route("PUT", "/operator/siprec", SESSION),
    route("GET", "/operator/transfer-policy", SESSION),
    route("PUT", "/operator/transfer-policy", SESSION),
    // The brand.
    route("GET", "/operator/branding", SESSION),
    route("PUT", "/operator/branding", SESSION),
    route("PUT", "/operator/branding/mark", SESSION),
    route("DELETE", "/operator/branding/mark", SESSION),
    route("PUT", "/operator/branding/assets/{kind}", SESSION),
    route("DELETE", "/operator/branding/assets/{kind}", SESSION),
    // The deployment's own country and network rules, which apply to every organisation at once.
    route("GET", "/operator/security/geo", SESSION),
    route("PUT", "/operator/security/geo", SESSION),
    route("DELETE", "/operator/security/geo", SESSION),
    // The deployment's own address rules, which the TLS proxy enforces for every site, and reloading it.
    route("GET", "/operator/security/addresses", SESSION),
    route("PUT", "/operator/security/addresses", SESSION),
    route("DELETE", "/operator/security/addresses", SESSION),
    route("POST", "/operator/security/addresses/apply", SESSION),
    // The wide trunk networks exempted from siphon-sip's abuse controls for the whole machine.
    route("GET", "/operator/security/carrier-networks", SESSION),
    route("POST", "/operator/security/carrier-networks", SESSION),
    route("DELETE", "/operator/security/carrier-networks", SESSION),
    // The deployment's wildcard certificate, whose DNS credentials a write sets.
    route("GET", "/operator/security/certificate", SESSION),
    route("PUT", "/operator/security/certificate", SESSION),
    route("DELETE", "/operator/security/certificate", SESSION),
    // The System view, which reads and ends every organisation's live calls.
    route("GET", "/operator/system", SESSION),
    route("GET", "/operator/system/sip", SESSION),
    route("GET", "/operator/system/sip/log", SESSION),
    route("GET", "/operator/system/media", SESSION),
    route("GET", "/operator/system/pbx", SESSION),
    route("GET", "/operator/system/cluster", SESSION),
    route("GET", "/operator/system/pbx/log", SESSION),
    route("GET", "/operator/system/registrations", SESSION),
    route("DELETE", "/operator/system/registrations", SESSION),
    route("GET", "/operator/system/trunk-registrations", SESSION),
    route("GET", "/operator/system/bans", SESSION),
    route("DELETE", "/operator/system/bans/{address}", SESSION),
    route("GET", "/operator/system/calls", SESSION),
    route("POST", "/operator/system/calls/hangup", SESSION),
    route("GET", "/operator/system/series/{name}", SESSION),
    // The audit log and the captures: every organisation's changes and SIP.
    route("GET", "/operator/audit", SESSION),
    route("GET", "/operator/captures", SESSION),
    route("GET", "/operator/captures/exchange", SESSION),
    route("GET", "/operator/captures/exchange.pcap", SESSION),
];

/// The prefix the API is mounted under, which a matched path carries and [`ROUTES`] does not.
const MOUNT: &str = "/api/v1";

/// Who may use the route `path` (as the router matched it) with `method`. A route the table does not name
/// is [`Access::Session`]: closed to tokens.
pub fn access(method: &str, path: &str) -> Access {
    let path = path.strip_prefix(MOUNT).unwrap_or(path);
    ROUTES
        .iter()
        .find(|route| route.method == method && route.path == path)
        .map_or(Access::Session, |route| route.access)
}

/// The token in the request's one `Authorization: Bearer` header; `None` when there is no such header,
/// there are several, or it is not a bearer credential.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// Whether a request is a program presenting an API token and nothing a browser would add: an operator's
/// token or an organisation's, no cookie and no `Origin`. Such a request needs no `X-Requested-With` (see
/// `lib.rs`). One rule for both kinds of token, so there is one answer to "is this a browser".
///
/// That header exists so a session cookie, which a browser attaches by itself, can never make a change from
/// another site. A request with no cookie has no ambient credential to abuse, and a page on another site
/// cannot add an `Authorization` header without the browser asking this server first, which it never agrees
/// to; the missing `Origin` keeps a browser out altogether, as `/mcp` does.
pub fn is_a_token_request(headers: &HeaderMap) -> bool {
    !headers.contains_key(header::COOKIE)
        && !headers.contains_key(header::ORIGIN)
        && bearer(headers).is_some_and(|token| {
            // Every operator token also starts with the organisation prefix; both are named so the rule
            // does not depend on that.
            token.starts_with(operator_tokens::PREFIX)
                || token.starts_with(siphon_pbx_core::api_tokens::PREFIX)
        })
}

/// 401 for a token that is not one, has been revoked or has expired. One answer for all three, so a token
/// does not tell its holder which; the audit log does tell the operator.
fn invalid_token() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_token",
        "the operator token is not valid: it is unknown, revoked or expired",
    )
}

/// What the operator making a request may do with an organisation's stored secrets of the kind `scope`
/// names: everything for a token issued with it, the rest for a token without it, and nothing for an
/// operator in a console session, which has no scope to show and whose secrets are never an organisation's.
/// The one place a token's secret scope becomes the core's [`SecretAuthority`].
pub fn secret_authority(operator: &SessionOperator, scope: Scope) -> SecretAuthority {
    match &operator.via_token {
        Some(token) if token.scopes.contains(&scope) => SecretAuthority::Granted,
        Some(_) => SecretAuthority::WithoutTheScope(scope.as_str()),
        None => SecretAuthority::ClosedInAView,
    }
}

/// Record in the deployment's audit log that a token was refused a secret it has no scope for, saying what it
/// asked and which scope it lacked. A refusal that is not a route's scope is otherwise not seen by
/// [`by_token`]. Nothing for an operator in a console session, which holds no token; a refusal that cannot
/// be recorded is logged and still answered.
pub async fn record_secret_refusal(
    state: &AppState,
    operator: &SessionOperator,
    asked: &str,
    scope: &str,
) {
    if operator.via_token.is_none() {
        return;
    }
    if let Err(recording) = operator_tokens::record_refusal(
        &state.database,
        operator,
        &format!("{asked}: needs {scope}"),
    )
    .await
    {
        tracing::error!(%recording, operator = %operator.operator_id, asked, scope, "a refused secret write could not be recorded in the audit log");
    }
}

/// 403 for a route no token may use.
fn session_only() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "session_only",
        "this needs an operator signed in at the operator console; an operator token cannot do it",
    )
}

/// 403 for a token without the scope a route needs.
fn missing_scope(scope: Scope) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "missing_scope",
        format!(
            "this operator token does not have the {} scope",
            scope.as_str()
        ),
    )
}

/// 403 for a token sent by a browser.
fn from_a_browser() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "token_from_a_browser",
        "an operator token is for programs: send it without an Origin header",
    )
}

/// Record a refusal of a token that exists, and answer it. A refusal that cannot be recorded is still
/// answered: the request is refused whatever the audit log does.
async fn refuse(
    state: &AppState,
    operator: &SessionOperator,
    asked: &str,
    reason: &str,
    answer: ApiError,
) -> ApiError {
    if let Err(error) =
        operator_tokens::record_refusal(&state.database, operator, &format!("{asked}: {reason}"))
            .await
    {
        tracing::error!(%error, operator = %operator.operator_id, asked, reason, "a refused operator token could not be recorded in the audit log");
    }
    answer
}

/// The operator a request presenting an `Authorization` header acts as, if its token may use the route it
/// matched; otherwise the refusal, recorded when the token exists. The session cookie is never read here:
/// a request that presents a token is the token's, whatever else it carries.
pub async fn by_token(parts: &Parts, state: &AppState) -> Result<SessionOperator, ApiError> {
    if parts.headers.contains_key(header::ORIGIN) {
        return Err(from_a_browser());
    }
    let presented = bearer(&parts.headers).ok_or_else(invalid_token)?;
    let path = parts
        .extensions
        .get::<MatchedPath>()
        .map_or("", MatchedPath::as_str);
    let method = parts.method.as_str();
    let asked = format!("{method} {}", path.strip_prefix(MOUNT).unwrap_or(path));
    match operator_tokens::authenticate(&state.database, presented).await? {
        Presented::Unknown => {
            tracing::info!(asked, "an unknown operator token was refused");
            Err(invalid_token())
        }
        Presented::Revoked(operator) => {
            Err(refuse(state, &operator, &asked, "revoked", invalid_token()).await)
        }
        Presented::Expired(operator) => {
            Err(refuse(state, &operator, &asked, "expired", invalid_token()).await)
        }
        Presented::Valid(grant) => match access(method, path) {
            Access::Token(scope) if grant.allows(scope) => Ok(grant.operator),
            Access::Token(scope) => Err(refuse(
                state,
                &grant.operator,
                &asked,
                &format!("needs {}", scope.as_str()),
                missing_scope(scope),
            )
            .await),
            Access::Session | Access::Open => Err(refuse(
                state,
                &grant.operator,
                &asked,
                "not for tokens",
                session_only(),
            )
            .await),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use axum::http::HeaderValue;

    use super::*;

    /// Every `(method, path)` the router mounts under `/operator`, read from the router's own source: each
    /// `.route(` call's path and the method routers chained on it. Reading the source rather than a list kept
    /// beside it is the point: a route added to the router is in this set whether or not anyone thought of
    /// the table.
    fn mounted_operator_routes() -> BTreeSet<(String, String)> {
        let source = include_str!("lib.rs");
        let mut mounted = BTreeSet::new();
        for chunk in source.split(".route(").skip(1) {
            let Some(path) = chunk
                .split('"')
                .nth(1)
                .filter(|path| path.starts_with("/operator"))
            else {
                continue;
            };
            // The method routers sit between the path and the next route; a nested call such as
            // `.layer(DefaultBodyLimit::max(..))` holds none of these words.
            let body = chunk.split(".route(").next().unwrap_or(chunk);
            for (word, method) in [
                ("get(", "GET"),
                ("post(", "POST"),
                ("put(", "PUT"),
                ("patch(", "PATCH"),
                ("delete(", "DELETE"),
            ] {
                let named = body.match_indices(word).any(|(at, _)| {
                    at == 0 || matches!(body.as_bytes()[at - 1], b'.' | b'(' | b' ' | b'\n' | b',')
                });
                if named {
                    mounted.insert((method.to_owned(), path.to_owned()));
                }
            }
        }
        mounted
    }

    #[test]
    fn every_operator_route_the_router_mounts_is_in_the_table_and_nothing_else_is() {
        let mounted = mounted_operator_routes();
        // A positive control on the reader itself: it finds routes, including ones it would be easy to miss.
        assert!(mounted.len() > 60, "{mounted:?}");
        for expected in [
            ("POST", "/operator/organisations"),
            (
                "DELETE",
                "/operator/organisations/{id}/ims-lines/{extension}",
            ),
            ("PUT", "/operator/branding/mark"),
            ("GET", "/operator/captures/exchange.pcap"),
        ] {
            assert!(
                mounted.contains(&(expected.0.to_owned(), expected.1.to_owned())),
                "the reader missed {expected:?}"
            );
        }
        let table: BTreeSet<(String, String)> = ROUTES
            .iter()
            .map(|route| (route.method.to_owned(), route.path.to_owned()))
            .collect();
        assert_eq!(table.len(), ROUTES.len(), "a route is in the table twice");
        let unclassified: Vec<_> = mounted.difference(&table).collect();
        assert!(
            unclassified.is_empty(),
            "operator routes with no entry in ROUTES (decide who may use each): {unclassified:?}"
        );
        let stale: Vec<_> = table.difference(&mounted).collect();
        assert!(
            stale.is_empty(),
            "ROUTES names routes the router does not mount: {stale:?}"
        );
    }

    #[test]
    fn a_route_the_table_does_not_name_is_closed_to_tokens() {
        assert_eq!(
            access("GET", "/api/v1/operator/organisations"),
            Access::Token(Scope::OrganisationsRead)
        );
        assert_eq!(
            access("POST", "/api/v1/operator/organisations"),
            Access::Token(Scope::OrganisationsWrite)
        );
        assert_eq!(
            access("POST", "/api/v1/operator/organisations/{id}/view"),
            Access::Session
        );
        assert_eq!(
            access("PATCH", "/api/v1/operator/organisations"),
            Access::Session
        );
        assert_eq!(
            access("GET", "/api/v1/operator/unheard-of"),
            Access::Session
        );
        assert_eq!(access("GET", ""), Access::Session);
    }

    #[test]
    fn the_routes_no_token_may_use_are_the_ones_named_for_it() {
        for (method, path) in [
            ("POST", "/operator/organisations/{id}/view"),
            ("GET", "/operator/session"),
            ("PUT", "/operator/session/password"),
            ("POST", "/operator/tokens"),
            ("DELETE", "/operator/tokens/{id}"),
            ("POST", "/operator/operators/invite"),
            ("PUT", "/operator/mail"),
            ("GET", "/operator/system/calls"),
            ("POST", "/operator/system/calls/hangup"),
            ("GET", "/operator/captures/exchange.pcap"),
            ("GET", "/operator/audit"),
            ("PUT", "/operator/security/geo"),
            ("PUT", "/operator/security/addresses"),
            ("POST", "/operator/security/addresses/apply"),
            ("GET", "/operator/security/certificate"),
            ("PUT", "/operator/security/certificate"),
            ("DELETE", "/operator/security/certificate"),
            ("PUT", "/operator/transfer-policy"),
            ("PUT", "/operator/siprec"),
            ("PUT", "/operator/cdr-delivery"),
            ("POST", "/operator/cdr-delivery/signing-secret"),
            ("GET", "/operator/cdr-deliveries"),
            ("POST", "/operator/cdr-deliveries/{id}/resend"),
            ("POST", "/operator/cdr-deliveries/resend-from"),
        ] {
            assert_eq!(access(method, path), Access::Session, "{method} {path}");
        }
    }

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(name.clone(), HeaderValue::from_str(value).expect("header"));
        }
        headers
    }

    #[test]
    fn only_an_api_token_with_no_cookie_and_no_origin_is_a_token_request() {
        let token = "Bearer spbx_op_00ff";
        assert!(is_a_token_request(&headers(&[(
            header::AUTHORIZATION,
            token
        )])));
        assert!(!is_a_token_request(&headers(&[
            (header::AUTHORIZATION, token),
            (header::COOKIE, "siphon_pbx_operator=00ff"),
        ])));
        assert!(!is_a_token_request(&headers(&[
            (header::AUTHORIZATION, token),
            (header::ORIGIN, "https://pbx.example.com"),
        ])));
        // An organisation's token is one too, on the same terms: no cookie and no Origin.
        assert!(is_a_token_request(&headers(&[(
            header::AUTHORIZATION,
            "Bearer spbx_00ff"
        )])));
        assert!(!is_a_token_request(&headers(&[
            (header::AUTHORIZATION, "Bearer spbx_00ff"),
            (header::COOKIE, "siphon_pbx_session=00ff"),
        ])));
        assert!(!is_a_token_request(&headers(&[
            (header::AUTHORIZATION, "Bearer spbx_00ff"),
            (header::ORIGIN, "https://office.example.com"),
        ])));
        // Something that is not one of our tokens at all is not.
        assert!(!is_a_token_request(&headers(&[(
            header::AUTHORIZATION,
            "Bearer 0123456789abcdef"
        )])));
        assert!(!is_a_token_request(&headers(&[(
            header::AUTHORIZATION,
            "Basic c3BieF9vcF8="
        )])));
        assert!(!is_a_token_request(&headers(&[
            (header::AUTHORIZATION, token),
            (header::AUTHORIZATION, token),
        ])));
        assert!(!is_a_token_request(&HeaderMap::new()));
    }
}
