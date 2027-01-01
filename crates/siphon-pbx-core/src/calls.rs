//! The call history: one record per call that entered a flow, written when the call is over.
//!
//! A record keeps what someone asks about a call afterwards: what was dialled and by whom, which flow
//! version it entered, the final response siphon-pbx sent, how the flow says it ended and the path it
//! took. The outcome and the path are stored as the JSON the flow crate writes and read back as JSON,
//! so old records keep their shape when the flow crate's types move on.
//!
//! A call also keeps **every leg it placed**. siphon-sip is a back-to-back user agent, so each phone or
//! carrier the call rang is its own SIP dialog under a Call-ID siphon-sip generated, and that Call-ID is
//! the only way back to the leg's own captured traffic. The legs are written with the call, in the same
//! transaction, and go with it.

use std::time::SystemTime;

use serde::Serialize;
use siphon_pbx_flow::executor::{BotReport, Outcome, TraceEntry, VoiceBotVisit};
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::model::FlowDirection;
use tokio_postgres::GenericClient;

use crate::access::{Viewer, missed_call, visible_call, visible_leg};
use crate::db::Database;
use crate::error::{Error, Result, parse_stored, to_stored};
use crate::instances::NodeId;
use crate::{ApiTokenId, FlowId, TenantId, TrunkId, is_uuid, time};

/// A finished call, as the live adapter writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    pub tenant: TenantId,
    pub sip_call_id: String,
    pub dialled_number: String,
    pub caller_number: String,
    pub caller_name: String,
    /// The organisation's own extension that placed the call, when the call came from one of its
    /// registered phones: settled from the connection the INVITE arrived on, never from what the caller
    /// wrote in its `From`. `None` for a call from anywhere else, a phone of another organisation included.
    pub caller_extension: Option<ExtensionId>,
    /// The stored flow the call ran, or `None` for a call an auto-generated flow handled (an internal
    /// call to an extension), which is not stored. `flow_version` is 0 then.
    pub flow_id: Option<FlowId>,
    pub flow_version: i32,
    pub started_at: jiff::Timestamp,
    pub ended_at: jiff::Timestamp,
    /// The final response siphon-pbx sent; none when the caller hung up before one was due.
    pub final_code: Option<u16>,
    pub outcome: Outcome,
    pub trace: Vec<TraceEntry>,
    /// Every leg the call placed, in the order the control plane named them. Empty for a call that rang
    /// nobody, and for one whose every target had no registered phone: a target that yields no branch
    /// put nothing on the wire, so it gets no leg.
    pub legs: Vec<LegRecord>,
    /// What the call kept beyond what it was: see [`CallDetails`].
    pub details: CallDetails,
}

/// The facts of a call that are known while it runs and nowhere else once it is over, which whoever receives
/// the call's recording needs to describe it.
///
/// Every one is optional because "not known" is a real answer, and an older record has none of them: a
/// missing value never reads as `false` or as a default. The live adapter fills each one where it already
/// knows it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallDetails {
    /// When the caller was answered. `None` for a call that never was.
    pub answered_at: Option<jiff::Timestamp>,
    /// Who ended the call.
    pub ended_by: Option<EndedBy>,
    /// The SIP status siphon-sip reported on the call's end, when it named one: 487 for a CANCEL, 408 for a
    /// ring that ran out, the far end's own refusal. `None` for a plain BYE, which has no status.
    pub hangup_sip_code: Option<u16>,
    /// siphon-sip's own word for why the call ended (`bye`, `cancelled`, `ring timeout`), at most 64
    /// characters when stored.
    pub hangup_reason: Option<String>,
    /// Which way the call went: see [`CallDirection`].
    pub direction: Option<CallDirection>,
    /// The id the call's row is written under, when the call was given one as it began, so that a call placed
    /// on its behalf can name it before it has ended. `None` has the database choose one at record time.
    /// Ignored for a call that is written under an [`Origination`], which names its own.
    pub id: Option<String>,
    /// The root call this one was placed on behalf of: see [`Call::linked_call_id`].
    pub linked_call_id: Option<String>,
    /// Whether the caller withheld their identity.
    pub caller_withheld: Option<bool>,
    /// The trunk a call that arrived over SIP came in on, settled from its source address by the same
    /// resolution a voice bot's call context uses. `None` for a call from a phone, from an S-CSCF, or from an
    /// address no trunk of the organisation owns. It is written to `calls.trunk_id`, the column that has
    /// held "the trunk an API-placed call left through" since migration 0061: the two never meet, because an
    /// API-placed call arrived over no SIP and a SIP call placed nothing through the API, which
    /// [`Call::origin`] says either way.
    pub inbound_trunk: Option<TrunkId>,
    /// The trunk a call that left the organisation went out through: the one its answered carrier leg was
    /// placed through, else the last it tried, so the record names the carrier to price the call by. Only
    /// written where [`Self::inbound_trunk`] names none, so a call that came in over a trunk keeps that one.
    pub outbound_trunk: Option<TrunkId>,
    /// Every voice bot the call was handed to, in order, with its report.
    pub voice_bots: Vec<VoiceBotVisit>,
    /// The web-call token the call came in on, when it did.
    pub web_call: Option<WebCallRef>,
    /// How many parts the call's recording was written as: what its import is to store, and so what
    /// [`crate::recording_upload`] waits for. Zero for a call that recorded nothing, which sends nothing.
    /// Not stored on the call: it is the outbox row's `expected_parts`, written in the same transaction.
    pub recorded_parts: u32,
    /// What the call's translation came to, when a translator was attached to it at any point. `None` for a
    /// call that never was, which is not the same as one translated for no time.
    pub translation: Option<TranslationRecord>,
}

/// Which way a call went, as its record keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallDirection {
    /// A call that arrived from outside the organisation, on a number it owns.
    Inbound,
    /// A call the organisation placed to outside it, through a trunk (or an IMS line's breakout).
    Outbound,
    /// A call one of the organisation's registered extensions placed to something inside it (an extension, a
    /// ring group, a queue, a voicemail box, a feature code) that never left through a trunk.
    Internal,
}

impl CallDirection {
    /// How it is stored, and how the API reports it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
            Self::Internal => "internal",
        }
    }

    /// Read one back from storage.
    pub fn parse(stored: &str) -> Option<Self> {
        match stored {
            "inbound" => Some(Self::Inbound),
            "outbound" => Some(Self::Outbound),
            "internal" => Some(Self::Internal),
            _ => None,
        }
    }
}

impl From<FlowDirection> for CallDirection {
    fn from(direction: FlowDirection) -> Self {
        match direction {
            FlowDirection::Inbound => Self::Inbound,
            FlowDirection::Outbound => Self::Outbound,
        }
    }
}

/// What a call's translation came to, as the call's record keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslationRecord {
    /// Whole seconds the parties were translated, summed over every stretch the call had.
    pub secs: u32,
    /// Why the last stretch ended, as the media engine said it (`ws_closed`, `detached`, `call_deleted`, `switched_off`),
    /// or a reason of this PBX's own where the engine said none.
    pub end_reason: Option<String>,
}

/// The web-call token a call came in on: what its record and a voice bot's brief say of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebCallRef {
    /// The token's id, which the read-back route is asked with.
    pub id: String,
    /// The backend's own label for the call, when it gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
}

/// Who ended a call, as far as this PBX can tell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// The caller hung up or cancelled while the call was with this PBX: during a prompt, a bot, a queue, or
    /// a ring that had not been answered. A BYE on a call with no one bridged to the caller can only be the
    /// caller's.
    Caller,
    /// The party the caller was bridged to (a phone or a carrier) hung up: siphon-sip named the BYE's sender
    /// a callee. Also what a `bye` on a bridged call reads as from a siphon-sip that names no sender, where
    /// the caller and the callee cannot be told apart.
    BridgedParty,
    /// The voice bot's own report (it finished, or it failed) was the last thing that happened and this PBX
    /// hung up on it, with no prompt or other step between.
    Bot,
    /// This PBX ended it: a hang-up or reject block, a timeout, a flow error, or siphon-sip tearing the call
    /// down for a reason of its own (a session timer).
    Flow,
    /// A voice bot's transfer took the caller out of the flow, whoever ended the call afterwards.
    Transfer,
}

impl EndedBy {
    /// How it is stored, and how the API reports it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::BridgedParty => "bridged_party",
            Self::Bot => "bot",
            Self::Flow => "flow",
            Self::Transfer => "transfer",
        }
    }

    /// Read one back from storage.
    pub fn parse(stored: &str) -> Option<Self> {
        match stored {
            "caller" => Some(Self::Caller),
            "bridged_party" => Some(Self::BridgedParty),
            "bot" => Some(Self::Bot),
            "flow" => Some(Self::Flow),
            "transfer" => Some(Self::Transfer),
            _ => None,
        }
    }
}

/// What a call this PBX placed itself, because an organisation's API token asked it to, keeps besides an
/// ordinary call's record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origination {
    /// The id the record is written under, chosen when the call was asked for: it is what the request was
    /// answered with, so the program that asked can find the call in the history once it is over.
    pub id: String,
    /// The token that asked for it; none for a call a voice bot asked for.
    pub token: Option<ApiTokenId>,
    /// Who asked, as it was then, so the record still says once the token is revoked: the token's name, or
    /// `voice bot on call <Call-ID>` for the call a voice bot asked for, which is how that call is found from
    /// the one that asked.
    pub token_name: String,
    /// The trunk the call left through, when it reached one.
    pub trunk: Option<String>,
    /// Whether an operator asked for it, through the operator route: no API token did, and the record is
    /// marked so that route reads back its own calls ([`placed_by_operator`]).
    pub placed_by_operator: bool,
    /// The caller's own label for the call (`destination.external_ref`), kept so it is read back and carried
    /// in the call detail record. `None` for a call nobody labelled.
    pub external_ref: Option<String>,
}

/// One leg a call placed, as the control plane's per-branch dial events name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegRecord {
    /// siphon-sip's own id for the leg, stable across a 401/407 or 422 retry of it.
    pub leg_id: String,
    /// The Call-ID the leg's INVITE carries, which its captured traffic is filed under.
    pub sip_call_id: String,
    /// The URI the branch rang. For a target given as an address-of-record this is the contact it
    /// resolved to.
    pub target: String,
    /// The registered address-of-record the branch was dialled for, when the target was one.
    pub aor: Option<String>,
    /// The extension that address-of-record belongs to, when the ring was for one of ours.
    pub extension_number: Option<String>,
    pub started_at: jiff::Timestamp,
    /// How the leg ended, or `None` for a leg the control plane never reported an outcome for — which a
    /// call that ended mid-ring can leave behind.
    pub ended: Option<LegEnd>,
    /// What kind of leg it is.
    pub kind: LegKind,
    /// The caller ID the leg presented to the number it dialled: the number it asserted, or `withheld`.
    /// `None` for a leg that presented none and for one recorded before this was kept.
    pub presented_caller: Option<String>,
}

/// What kind of leg a [`LegRecord`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegKind {
    /// A leg a dial placed: a phone or a carrier the call rang.
    Branch,
    /// The leg a warm transfer's consult placed to the destination while the caller was on hold.
    Consult,
    /// The leg a desk phone's REFER (a blind transfer) sent the call to.
    Transfer,
}

impl LegKind {
    /// How it is stored, and how the API reports it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Consult => "consult",
            Self::Transfer => "transfer",
        }
    }

    /// Read one back from storage.
    pub fn parse(stored: &str) -> Option<Self> {
        match stored {
            "branch" => Some(Self::Branch),
            "consult" => Some(Self::Consult),
            "transfer" => Some(Self::Transfer),
            _ => None,
        }
    }
}

/// How a leg ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegEnd {
    pub outcome: LegOutcome,
    /// The leg's own final response, where it had one.
    pub code: Option<u16>,
    pub reason: Option<String>,
    pub at: jiff::Timestamp,
}

/// What became of a leg, as `DialAnswered` and `DialBranchFailed`'s `cause` say.
///
/// A leg still ringing is not a value here: that is [`LegRecord::ended`] being `None`, so a leg cannot be
/// recorded as ended without an outcome or as ringing with one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LegOutcome {
    /// This leg answered.
    Answered,
    /// The far end refused it, with its own final response.
    Rejected,
    /// It rang out.
    Timeout,
    /// siphon-sip cancelled it: another leg answered, the caller hung up, or a `6xx` ended the fork.
    Cancelled,
    /// Its INVITE never reached the transport.
    Unsent,
    /// It ended for a reason this release does not know — a newer siphon-sip naming a cause that did not
    /// exist when this was written. Kept rather than dropped: the leg was real and its Call-ID still
    /// reaches its traffic, and calling it a rejection would put words in the far end's mouth.
    Unrecognised,
}

/// What a leg still ringing is stored as. Not a [`LegOutcome`]: see that type.
const RINGING: &str = "ringing";

impl LegOutcome {
    /// How the outcome is stored, and how the API reports it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::Rejected => "rejected",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Unsent => "unsent",
            Self::Unrecognised => "other",
        }
    }

    /// Read one back, from storage or from the `cause` the control plane sent.
    ///
    /// `ringing` is deliberately not accepted: it is the absence of an outcome. A cause this release does
    /// not know is [`LegOutcome::Unrecognised`] rather than nothing, so the leg survives.
    pub fn parse(cause: &str) -> Option<Self> {
        match cause {
            "answered" => Some(Self::Answered),
            "rejected" => Some(Self::Rejected),
            "timeout" => Some(Self::Timeout),
            "cancelled" => Some(Self::Cancelled),
            "unsent" => Some(Self::Unsent),
            "other" => Some(Self::Unrecognised),
            _ => None,
        }
    }
}

/// A call's leg read back from the history, flat so the console can render it as it comes.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Leg {
    pub leg_id: String,
    pub sip_call_id: String,
    pub target: String,
    pub aor: Option<String>,
    pub extension_number: Option<String>,
    /// One of [`LegOutcome`]'s values, or `ringing` for a leg that never got an outcome.
    pub outcome: String,
    pub code: Option<u16>,
    pub reason: Option<String>,
    pub started_at: jiff::Timestamp,
    pub ended_at: Option<jiff::Timestamp>,
    /// `branch`, `consult` or `transfer`: see [`LegKind`].
    pub kind: LegKind,
    /// The caller ID the leg presented to the number it dialled: the number it asserted, or `withheld`.
    /// `None` for a leg that presented none and for one recorded before this was kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presented_caller: Option<String>,
}

/// A call read back from the history.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Call {
    pub id: String,
    pub sip_call_id: String,
    pub dialled_number: String,
    pub caller_number: String,
    pub caller_name: String,
    /// The organisation's own extension that placed the call, when one of its registered phones did. Null
    /// for a call from anywhere else and for a call recorded before this was kept.
    pub caller_extension: Option<String>,
    /// For a member: the call rang one of their extensions, none of their phones answered it, and they did
    /// not place it. Null for a viewer who sees everything, for whom a call is nobody's to have missed.
    pub missed: Option<bool>,
    /// The flow the call entered, while that flow still exists.
    pub flow_id: Option<FlowId>,
    /// That flow's name as it is now, which may not be the name it had when the call came in.
    pub flow_name: Option<String>,
    pub flow_version: i32,
    pub started_at: jiff::Timestamp,
    pub ended_at: jiff::Timestamp,
    pub final_code: Option<u16>,
    pub outcome: serde_json::Value,
    pub trace: serde_json::Value,
    /// Every leg the call placed, in the order they were placed. The call's own `sip_call_id` names the
    /// leg it arrived on, which is not repeated here.
    pub legs: Vec<Leg>,
    /// `api` for a call this PBX placed because an API token asked it to, `siprec` for a recording session
    /// another PBX sent it (SIPREC), `sip` for every other call that arrived over SIP: from a phone, a carrier
    /// or an S-CSCF.
    pub origin: &'static str,
    /// The token that asked for a call placed through the API: its id while it still exists, and its name
    /// as it was then. Null for a call that arrived over SIP.
    pub api_token: Option<CallToken>,
    /// The trunk the call used, while that trunk still exists: for a call placed through the API, the one it
    /// left through; for a call that arrived over SIP, the one it came in on; for a call a phone placed out
    /// through a trunk, the one its answered carrier leg used, else the last it tried (null when it came from a
    /// phone and left through none, or from an address no trunk owns). [`Call::origin`] says which.
    pub trunk_id: Option<String>,
    /// That trunk's name as it is now.
    pub trunk_name: Option<String>,
    /// When the caller was answered. Null for a call that never was, and for one recorded before this was
    /// kept.
    pub answered_at: Option<jiff::Timestamp>,
    /// Who ended the call. Null for a call recorded before this was kept and for one placed through the API.
    pub ended_by: Option<EndedBy>,
    /// The SIP status siphon-sip reported on the call's end (487 for a CANCEL, 408 for a ring that ran out,
    /// a far end's own refusal). Null when it named none, as for a plain BYE, and for a call recorded before
    /// this was kept.
    pub hangup_sip_code: Option<u16>,
    /// siphon-sip's reason for the call's end (`bye`, `cancelled`, `ring timeout`, ...). Null for a call
    /// recorded before this was kept.
    pub hangup_reason: Option<String>,
    /// `inbound`, `outbound` or `internal`: see [`CallDirection`]. Null for a call recorded before this was kept.
    pub direction: Option<CallDirection>,
    /// The id of the root call this one was placed on behalf of (a voice bot's callback names the call the bot
    /// asked from; a callback of a callback names the first), or null for a call nobody placed on behalf of.
    /// **Not a reference**: the root may have been deleted by retention, and the row is written before the
    /// root's own, so it can name a call that is not in the history (yet).
    pub linked_call_id: Option<String>,
    /// The caller's own label for a call it placed through the API (`destination.external_ref`), which it
    /// recognises the call by. Left out of a call nobody labelled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    /// Whether the caller withheld their identity. Null for a call recorded before this was kept, which is
    /// not the same as false.
    pub caller_withheld: Option<bool>,
    /// Every voice bot the call was handed to, in order. Null for a call recorded before this was kept; an
    /// empty list is a call no bot was given.
    pub voice_bots: Option<Vec<CallVoiceBot>>,
    /// For a recording session another PBX sent (`origin` `siprec`): its final metadata, in siphon-sip's
    /// `recording_session` shape, which says who took part. Null for every other call.
    pub siprec: Option<serde_json::Value>,
    /// For a recording session another PBX sent: the recording client's address, as siphon-sip saw it. Null for
    /// every other call, and for a session recorded before this was kept.
    pub siprec_source: Option<String>,
    /// For a recording session sent to the PBX's address rather than to an organisation's domain: the
    /// participant number that selected this organisation. Null for every other call, for a session attributed
    /// by the organisation's domain, and for a session recorded before this was kept.
    pub siprec_selected_by: Option<String>,
    /// Who holds the call against deletion by age, or null when nobody does. An organisation cannot lift the
    /// operator's hold.
    pub legal_hold: Option<crate::retention::Hold>,
    /// The web-call token the call came in on, with the backend's marker: left out of a call that did not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_call: Option<WebCallRef>,
    /// Seconds the call spent translated, left out of a call that never was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translated_secs: Option<i32>,
    /// Why the last translated stretch ended (`ws_closed`, `detached`, `call_deleted`, ...), left out of a
    /// call that never was translated.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub translation_end_reason: Option<String>,
}

/// A voice bot a call was handed to, as the record kept it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct CallVoiceBot {
    /// The bot's id.
    pub id: String,
    /// Its name when the call was recorded, null when the bot was already gone.
    pub name: Option<String>,
    /// What it reported, or null when the call left it without a report.
    pub report: Option<BotReport>,
}

/// The API token a call was placed for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallToken {
    /// Null once the token has been revoked.
    pub id: Option<String>,
    pub name: String,
}

/// Where a call came from, as [`Call::origin`] names it.
const ORIGIN_API: &str = "api";
const ORIGIN_SIP: &str = "sip";
const ORIGIN_SIPREC: &str = "siprec";

/// What [`from_row`] reads, for the viewer bound as parameter `$member`. A deleted flow has left
/// `calls.flow_id` null, so the join finds no name for its calls.
fn select_calls(member: usize) -> String {
    format!(
        "SELECT calls.id::text, calls.sip_call_id, calls.dialled_number, calls.caller_number,
                calls.caller_name, calls.flow_id::text, calls.flow_version, calls.started_at,
                calls.ended_at, calls.final_code, calls.outcome::text, calls.trace::text, flows.name,
                calls.caller_extension, {}, calls.api_token_id::text, calls.api_token_name,
                calls.trunk_id::text, trunks.name, calls.answered_at, calls.ended_by, calls.direction,
                calls.caller_withheld, calls.voice_bots::text, calls.siprec::text, calls.legal_hold_by,
                calls.web_call_id::text, calls.web_call_marker, calls.translated_secs,
                calls.translation_end_reason, host(calls.siprec_source), calls.siprec_selected_by,
                calls.hangup_sip_code, calls.hangup_reason, calls.linked_call_id::text,
                calls.external_ref
         FROM calls
         LEFT JOIN flows ON flows.tenant_id = calls.tenant_id AND flows.id = calls.flow_id
         LEFT JOIN trunks ON trunks.tenant_id = calls.tenant_id AND trunks.id = calls.trunk_id",
        missed_call(member)
    )
}

/// Write a finished call and the legs it placed, in one transaction, and answer the row's own id.
///
/// The id is what anything attached to the call afterwards needs: a recording's audio is stored against it
/// ([`crate::call_recordings`]), and it cannot be found again by Call-ID, which is not unique — a caller
/// who redials reuses one. Returned rather than looked up again for that reason.
///
/// The legs go with the call rather than being written as the control plane names them: they are part of
/// the record, and a call whose record is never written placed nothing worth keeping either. What cannot
/// wait for the end is the *claim* on each leg's captured traffic, which the adapter makes as the branch
/// is created — a claim made at the end of a long call would leave the leg's early packets outside the
/// window the claim opens.
///
/// `node` is the node that took or placed the call, written on the call and on every leg, since each leg
/// was placed through that node's siphon-sip.
pub async fn record(database: &Database, node: &NodeId, call: &CallRecord) -> Result<String> {
    insert(database, node, call, None).await
}

/// A recording session another PBX sent this one (SIPREC, RFC 7866), once it has ended: kept as a call of its
/// own, so it is listed, played and delivered like a call a flow recorded.
///
/// It ran no flow, so it has no flow, no trace and no legs; its outcome is `siprec_recorded`. The caller is
/// the participant on the recording's left channel and the dialled party the one on its right, as the session
/// metadata associates them; the direction of the call it recorded is not in the metadata (RFC 7865 has no
/// such field), so it is left unknown rather than guessed.
#[derive(Debug, Clone, PartialEq)]
pub struct SiprecCall {
    pub tenant: TenantId,
    /// The recording dialog's own Call-ID, which is siphon-sip's channel for it.
    pub sip_call_id: String,
    pub caller_number: String,
    pub caller_name: String,
    pub dialled_number: String,
    pub started_at: jiff::Timestamp,
    pub ended_at: jiff::Timestamp,
    /// How many files the session was recorded as: what its import is to store.
    pub recorded_parts: u32,
    /// The recording client's own address, when it is known: a session an earlier release took has none.
    pub source: Option<std::net::IpAddr>,
    /// The participant number that selected the organisation, for a session sent to the PBX's address; `None`
    /// for a session attributed by the organisation's domain.
    pub selected_by: Option<String>,
    /// The session's final metadata, in siphon-sip's `recording_session` shape, kept on the call so its
    /// receiver is told who took part.
    pub metadata: serde_json::Value,
}

/// The outcome a [`SiprecCall`] is stored with.
pub const SIPREC_OUTCOME: &str = "siprec_recorded";

/// Write a finished recording session as a call, and answer the row's own id: [`record`] for a
/// [`SiprecCall`]. Its upload to the organisation's receiver is queued in the same transaction, as a
/// recorded call's is.
pub async fn record_siprec(
    database: &Database,
    node: &NodeId,
    call: &SiprecCall,
) -> Result<String> {
    let details = CallDetails {
        // A recording session is answered as soon as it is accepted, and the recording is of the whole of it.
        answered_at: Some(call.started_at),
        recorded_parts: call.recorded_parts,
        ..CallDetails::default()
    };
    let row = Row {
        tenant: &call.tenant,
        sip_call_id: &call.sip_call_id,
        dialled_number: &call.dialled_number,
        caller_number: &call.caller_number,
        caller_name: &call.caller_name,
        caller_extension: None,
        flow_id: None,
        flow_version: 0,
        started_at: call.started_at,
        ended_at: call.ended_at,
        final_code: Some(200),
        outcome: to_stored(
            "call outcome",
            &serde_json::json!({ "outcome": SIPREC_OUTCOME }),
        )?,
        trace: "[]".to_owned(),
        legs: &[],
        details: &details,
        siprec: Some(to_stored("SIPREC session metadata", &call.metadata)?),
        siprec_source: call.source.map(|source| source.to_string()),
        siprec_selected_by: call.selected_by.clone(),
    };
    insert_row(database, node, &row, None).await
}

/// Write a finished call this PBX placed because an API token asked it to, under the id the request was
/// answered with: [`record`], with what [`Origination`] keeps beside it.
pub async fn record_originated(
    database: &Database,
    node: &NodeId,
    call: &CallRecord,
    origination: &Origination,
) -> Result<String> {
    if !is_uuid(&origination.id) {
        return Err(Error::Invalid(format!(
            "call {} names no call id it can be written under",
            call.sip_call_id
        )));
    }
    insert(database, node, call, Some(origination)).await
}

async fn insert(
    database: &Database,
    node: &NodeId,
    call: &CallRecord,
    origination: Option<&Origination>,
) -> Result<String> {
    insert_row(database, node, &Row::of(call)?, origination).await
}

/// One call's row as it is written, whichever kind of call it is: one a flow handled ([`CallRecord`]) or a
/// recording session another PBX sent ([`SiprecCall`]). The outcome and the trace are already JSON, which is
/// what lets a recording session, which ran no flow, keep an outcome of its own.
struct Row<'a> {
    tenant: &'a TenantId,
    sip_call_id: &'a str,
    dialled_number: &'a str,
    caller_number: &'a str,
    caller_name: &'a str,
    caller_extension: Option<&'a ExtensionId>,
    flow_id: Option<&'a FlowId>,
    flow_version: i32,
    started_at: jiff::Timestamp,
    ended_at: jiff::Timestamp,
    final_code: Option<u16>,
    outcome: String,
    trace: String,
    legs: &'a [LegRecord],
    details: &'a CallDetails,
    /// The recording session's final metadata, for a row that is one.
    siprec: Option<String>,
    /// That recording client's address.
    siprec_source: Option<String>,
    /// The participant number that selected the organisation.
    siprec_selected_by: Option<String>,
}

impl<'a> Row<'a> {
    fn of(call: &'a CallRecord) -> Result<Self> {
        Ok(Self {
            tenant: &call.tenant,
            sip_call_id: &call.sip_call_id,
            dialled_number: &call.dialled_number,
            caller_number: &call.caller_number,
            caller_name: &call.caller_name,
            caller_extension: call.caller_extension.as_ref(),
            flow_id: call.flow_id.as_ref(),
            flow_version: call.flow_version,
            started_at: call.started_at,
            ended_at: call.ended_at,
            final_code: call.final_code,
            outcome: to_stored("call outcome", &call.outcome)?,
            trace: to_stored("call trace", &call.trace)?,
            legs: &call.legs,
            details: &call.details,
            siprec: None,
            siprec_source: None,
            siprec_selected_by: None,
        })
    }
}

async fn insert_row(
    database: &Database,
    node: &NodeId,
    row: &Row<'_>,
    origination: Option<&Origination>,
) -> Result<String> {
    if row.ended_at < row.started_at {
        return Err(Error::Invalid(format!(
            "call {} cannot end before it started",
            row.sip_call_id
        )));
    }
    if let Some(code) = row.final_code
        && !(100..=699).contains(&code)
    {
        return Err(Error::Invalid(format!(
            "call {} has no SIP response code {code}",
            row.sip_call_id
        )));
    }
    check_legs(row.sip_call_id, row.legs)?;
    let final_code = row.final_code.map(i32::from);
    let flow_id = row.flow_id.map(FlowId::as_str);
    let caller_extension = row.caller_extension.map(ExtensionId::as_str);
    let id = origination
        .map(|origination| origination.id.as_str())
        .or(row.details.id.as_deref())
        .filter(|id| is_uuid(id));
    let token = origination
        .and_then(|origination| origination.token.as_ref())
        .map(ApiTokenId::as_str);
    let token_name = origination.map(|origination| origination.token_name.as_str());
    let placed_by_operator = origination.is_some_and(|origination| origination.placed_by_operator);
    let external_ref = origination.and_then(|origination| origination.external_ref.as_deref());
    // A flow names a trunk by whatever id it was drawn with, and one that is not a trunk's id names no trunk
    // rather than failing the whole record.
    let trunk = origination
        .and_then(|origination| origination.trunk.as_deref())
        .or(row.details.inbound_trunk.as_ref().map(TrunkId::as_str))
        .or(row.details.outbound_trunk.as_ref().map(TrunkId::as_str))
        .filter(|trunk| is_uuid(trunk));
    let answered_at = row.details.answered_at.map(time::system_time);
    let ended_by = row.details.ended_by.map(EndedBy::as_str);
    let hangup_sip_code = row
        .details
        .hangup_sip_code
        .filter(|code| (100..=699).contains(code))
        .and_then(|code| i16::try_from(code).ok());
    let hangup_reason = row
        .details
        .hangup_reason
        .as_deref()
        .map(|reason| reason.chars().take(64).collect::<String>());
    let direction = row.details.direction.map(CallDirection::as_str);
    // An originated call is written under the id its request was answered with; any other flow call under
    // the one it was given as it began, when it was, which is what a call placed on its behalf names.
    let linked_call_id = row
        .details
        .linked_call_id
        .as_deref()
        .filter(|linked| is_uuid(linked));
    let web_call_id = row.details.web_call.as_ref().map(|web| web.id.as_str());
    let web_call_marker = row
        .details
        .web_call
        .as_ref()
        .and_then(|web| web.marker.as_deref());
    let translated_secs = row
        .details
        .translation
        .as_ref()
        .map(|translation| i32::try_from(translation.secs).unwrap_or(i32::MAX));
    let translation_end_reason = row
        .details
        .translation
        .as_ref()
        .and_then(|translation| translation.end_reason.as_deref())
        .map(|reason| reason.chars().take(64).collect::<String>());
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let voice_bots = stored_voice_bots(&transaction, row.tenant, &row.details.voice_bots).await?;
    // The trunk and the API token a call names are looked up and KEY SHARE locked before the insert, not in a
    // subselect inside it: a subselect still sees a row whose delete is in flight, and the foreign key check
    // then waits for that delete and fails, losing the whole record. The lock waits the delete out and finds
    // no row if it committed, so the call is recorded with no trunk, as ON DELETE SET NULL would have left it;
    // and once held, it keeps a delete from landing between this lookup and the insert's check.
    let trunk: Option<String> = match trunk {
        Some(trunk) => transaction
            .query_opt(
                "SELECT id::text FROM trunks WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
                 FOR KEY SHARE",
                &[&row.tenant.as_str(), &trunk],
            )
            .await?
            .map(|found| found.get(0)),
        None => None,
    };
    let token: Option<String> = match token {
        Some(token) if is_uuid(token) => transaction
            .query_opt(
                "SELECT id::text FROM api_tokens WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
                 FOR KEY SHARE",
                &[&row.tenant.as_str(), &token],
            )
            .await?
            .map(|found| found.get(0)),
        _ => None,
    };
    let id: String = transaction
        .query_one(
            "INSERT INTO calls (id, tenant_id, sip_call_id, dialled_number, caller_number, caller_name,
                                flow_id, flow_version, started_at, ended_at, final_code, outcome, trace,
                                caller_extension, api_token_id, api_token_name, trunk_id, node_id,
                                answered_at, ended_by, direction, caller_withheld, voice_bots, siprec,
                                web_call_id, web_call_marker, translated_secs, translation_end_reason,
                                siprec_source, siprec_selected_by, hangup_sip_code, hangup_reason,
                                linked_call_id, placed_by_operator, external_ref)
             VALUES (coalesce($14::text::uuid, gen_random_uuid()), $1::text::uuid, $2, $3, $4, $5,
                     $6::text::uuid, $7, $8, $9, $10, $11::text::jsonb, $12::text::jsonb, $13,
                     $15::text::uuid, $16, $17::text::uuid,
                     $18, $19, $20, $21, $22, $23::text::jsonb, $24::text::jsonb,
                     $25::text::uuid, $26, $27, $28, $29::text::inet, $30, $31, $32,
                     $33::text::uuid, $34, $35)
             RETURNING id::text",
            &[
                &row.tenant.as_str(),
                &row.sip_call_id,
                &row.dialled_number,
                &row.caller_number,
                &row.caller_name,
                &flow_id,
                &row.flow_version,
                &time::system_time(row.started_at),
                &time::system_time(row.ended_at),
                &final_code,
                &row.outcome,
                &row.trace,
                &caller_extension,
                &id,
                &token,
                &token_name,
                &trunk,
                &node.as_str(),
                &answered_at,
                &ended_by,
                &direction,
                &row.details.caller_withheld,
                &voice_bots,
                &row.siprec,
                &web_call_id,
                &web_call_marker,
                &translated_secs,
                &translation_end_reason,
                &row.siprec_source,
                &row.siprec_selected_by,
                &hangup_sip_code,
                &hangup_reason,
                &linked_call_id,
                &placed_by_operator,
                &external_ref,
            ],
        )
        .await?
        .get(0);
    for (position, leg) in row.legs.iter().enumerate() {
        let position = i32::try_from(position)
            .map_err(|_| Error::Invalid(format!("call {} has too many legs", row.sip_call_id)))?;
        insert_leg(&transaction, &id, position, leg, node).await?;
    }
    // In the same transaction as the call's record, so a crash between the call ending and its audio being
    // imported cannot lose the upload. Nothing is queued for a call that recorded nothing, or for an
    // organisation that has no receiver.
    crate::recording_upload::enqueue(&transaction, &id, row.tenant, row.details.recorded_parts)
        .await?;
    // The same transaction again: a call that is written is a call that gets its CDR, and one that is not
    // written gets none.
    crate::cdr::enqueue(&transaction, &id, row.tenant, row.ended_at).await?;
    transaction.commit().await?;
    Ok(id)
}

/// The bots a call was handed to as the JSON the record keeps, each with its name as it is now.
///
/// The name is read here, where the record is written, because the flow names a bot by its id, which says
/// nothing to whoever reads the record, and a bot can be renamed or deleted later. It is looked up among
/// the organisation's own bots and then the operator's: a call may have been given either.
async fn stored_voice_bots(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    visits: &[VoiceBotVisit],
) -> Result<String> {
    let mut stored = Vec::with_capacity(visits.len());
    for visit in visits {
        let name: Option<String> = transaction
            .query_opt(
                "SELECT name FROM voice_bots WHERE tenant_id = $1::text::uuid AND id::text = $2
                 UNION ALL
                 SELECT name FROM deployment_voice_bot WHERE id::text = $2
                 LIMIT 1",
                &[&tenant.as_str(), &visit.bot.as_str()],
            )
            .await?
            .map(|row| row.get(0));
        stored.push(CallVoiceBot {
            id: visit.bot.as_str().to_owned(),
            name,
            report: visit.report.clone(),
        });
    }
    to_stored("call voice bots", &stored)
}

/// Refuse a leg that ends before it starts or carries no SIP response code, before anything is written.
fn check_legs(sip_call_id: &str, legs: &[LegRecord]) -> Result<()> {
    for leg in legs {
        if let Some(ended) = &leg.ended {
            if ended.at < leg.started_at {
                return Err(Error::Invalid(format!(
                    "leg {} of call {} cannot end before it started",
                    leg.sip_call_id, sip_call_id
                )));
            }
            if let Some(code) = ended.code
                && !(100..=699).contains(&code)
            {
                return Err(Error::Invalid(format!(
                    "leg {} of call {} has no SIP response code {code}",
                    leg.sip_call_id, sip_call_id
                )));
            }
        }
    }
    Ok(())
}

/// Write one leg of the call `call_id` at `position`, as placed by `node`'s siphon-sip.
async fn insert_leg(
    transaction: &tokio_postgres::Transaction<'_>,
    call_id: &str,
    position: i32,
    leg: &LegRecord,
    node: &NodeId,
) -> Result<()> {
    let outcome = leg
        .ended
        .as_ref()
        .map_or(RINGING, |ended| ended.outcome.as_str());
    let code = leg
        .ended
        .as_ref()
        .and_then(|ended| ended.code)
        .map(i32::from);
    let reason = leg.ended.as_ref().and_then(|ended| ended.reason.as_deref());
    let ended_at = leg.ended.as_ref().map(|ended| time::system_time(ended.at));
    transaction
        .execute(
            "INSERT INTO call_legs (call_id, position, leg_id, sip_call_id, target, aor,
                                    extension_number, outcome, code, reason, started_at, ended_at,
                                    node_id, kind, presented_caller)
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
            &[
                &call_id,
                &position,
                &leg.leg_id,
                &leg.sip_call_id,
                &leg.target,
                &leg.aor,
                &leg.extension_number,
                &outcome,
                &code,
                &reason,
                &time::system_time(leg.started_at),
                &ended_at,
                &node.as_str(),
                &leg.kind.as_str(),
                &leg.presented_caller,
            ],
        )
        .await?;
    Ok(())
}

/// Add the legs `node` placed for a call another node owns — the phone it rang for that node's signed hop —
/// to that call's record, after the legs already there. The call is found by `hop_sip_call_id`, the Call-ID
/// of the leg the owning node sent the hop on, which that node records as one of the call's own legs and
/// which is also the Call-ID this node received the hop under.
///
/// **No call record of this node's own**: the node that placed the hop owns the call, writes its record and
/// its flow's trace, and is where the call is read. What this node adds is the one thing only it knows,
/// the leg to the phone it holds the registration of, so the record shows which phone took the call and
/// under which Call-ID its traffic is filed.
///
/// Answers whether the call was found. The owning node writes its record when the call ends, which can be
/// a moment after this node's side of it ends, so `false` is a record not written yet and the caller may
/// try again. A leg already on the record (by `leg_id`) is not written twice, so a retry is safe.
pub async fn append_hop_legs(
    database: &Database,
    node: &NodeId,
    hop_sip_call_id: &str,
    legs: &[LegRecord],
) -> Result<bool> {
    check_legs(hop_sip_call_id, legs)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The call row is locked, so two appends to one call cannot take the same position.
    let Some(row) = transaction
        .query_opt(
            "SELECT calls.id::text FROM calls
             WHERE calls.id = (SELECT call_id FROM call_legs WHERE sip_call_id = $1 LIMIT 1)
             FOR UPDATE",
            &[&hop_sip_call_id],
        )
        .await?
    else {
        return Ok(false);
    };
    let call_id: String = row.get(0);
    for leg in legs {
        let next = transaction
            .query_one(
                "SELECT NOT EXISTS (SELECT 1 FROM call_legs WHERE call_id = $1::text::uuid AND leg_id = $2),
                        coalesce(max(position) + 1, 0)
                 FROM call_legs WHERE call_id = $1::text::uuid",
                &[&call_id, &leg.leg_id],
            )
            .await?;
        let (new, position): (bool, i32) = (next.get(0), next.get(1));
        if new {
            insert_leg(&transaction, &call_id, position, leg, node).await?;
        }
    }
    transaction.commit().await?;
    Ok(true)
}

/// The calls `viewer` may see that started at or after `since`, newest first, at most `limit` of them:
/// every call of the organisation for an administrator, a member's own for a member (see
/// [`crate::access`]).
pub async fn list(
    database: &Database,
    viewer: &Viewer,
    since: jiff::Timestamp,
    limit: i64,
) -> Result<Vec<Call>> {
    let sql = format!(
        "{}
         WHERE {} AND calls.started_at >= $3
         ORDER BY calls.started_at DESC, calls.id DESC
         LIMIT $4",
        select_calls(2),
        visible_call(1, 2)
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            sql.as_str(),
            &[
                &viewer.tenant().as_str(),
                &viewer.member(),
                &time::system_time(since),
                &limit,
            ],
        )
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    with_legs(&*connection, viewer, calls).await
}

/// The calls carrying this SIP Call-ID that `viewer` may see, oldest first. A Call-ID names one call in
/// practice, but a caller that retries can send the same one again, so this answers a list.
pub async fn by_sip_call_id(
    database: &Database,
    viewer: &Viewer,
    sip_call_id: &str,
) -> Result<Vec<Call>> {
    let sql = format!(
        "{}
         WHERE {} AND calls.sip_call_id = $3
         ORDER BY calls.started_at, calls.id",
        select_calls(2),
        visible_call(1, 2)
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            sql.as_str(),
            &[&viewer.tenant().as_str(), &viewer.member(), &sip_call_id],
        )
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    with_legs(&*connection, viewer, calls).await
}

/// The calls `viewer` may see that were placed on behalf of the call `root` (their `linked_call_id` is it), oldest
/// first: a voice bot's callbacks of one call, however deep the chain. The root itself is not among them.
///
/// Not found is an empty list, and so is an id that is no UUID's: the root may be long gone, and the link
/// outlives it.
pub async fn linked_to(database: &Database, viewer: &Viewer, root: &str) -> Result<Vec<Call>> {
    if !is_uuid(root) {
        return Ok(Vec::new());
    }
    let sql = format!(
        "{}
         WHERE {} AND calls.linked_call_id = $3::text::uuid
         ORDER BY calls.started_at, calls.id",
        select_calls(2),
        visible_call(1, 2)
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            sql.as_str(),
            &[&viewer.tenant().as_str(), &viewer.member(), &root],
        )
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    with_legs(&*connection, viewer, calls).await
}

/// The call `id` of `tenant` once it is over, whoever placed it or took it: `NotFound` for one of another
/// organisation, one still in progress and an id that is no UUID alike.
pub async fn by_id(database: &Database, tenant: &TenantId, id: &str) -> Result<Call> {
    if !is_uuid(id) {
        return Err(Error::NotFound("call"));
    }
    let sql = format!(
        "{}
         WHERE calls.tenant_id = $1::text::uuid AND calls.id = $3::text::uuid",
        select_calls(2)
    );
    let connection = database.get().await?;
    let member: Option<&str> = None;
    let rows = connection
        .query(sql.as_str(), &[&tenant.as_str(), &member, &id])
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    with_legs(&*connection, &Viewer::Everything(tenant.clone()), calls)
        .await?
        .into_iter()
        .next()
        .ok_or(Error::NotFound("call"))
}

/// The call `id` of `tenant` that the API token `token` placed, once it is over.
///
/// **Only a call that token placed**: a token able to place calls reads back what became of its own and of
/// nothing else, so it is no way into the organisation's call history. Not found is the answer for a call it
/// did not place, one of another organisation, and one still in progress alike.
pub async fn placed_by(
    database: &Database,
    tenant: &TenantId,
    token: &ApiTokenId,
    id: &str,
) -> Result<Call> {
    if !is_uuid(id) {
        return Err(Error::NotFound("call"));
    }
    let sql = format!(
        "{}
         WHERE calls.tenant_id = $1::text::uuid AND calls.id = $3::text::uuid
           AND calls.api_token_id = $4::text::uuid",
        select_calls(2)
    );
    let connection = database.get().await?;
    let member: Option<&str> = None;
    let rows = connection
        .query(
            sql.as_str(),
            &[&tenant.as_str(), &member, &id, &token.as_str()],
        )
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    with_legs(&*connection, &Viewer::Everything(tenant.clone()), calls)
        .await?
        .into_iter()
        .next()
        .ok_or(Error::NotFound("call"))
}

/// The call `id` of `tenant` that an operator placed, once it is over.
///
/// **Only a call an operator placed through the operator route**: the operator token that may place calls
/// reads back what operators placed and nothing else, so it is no way into an organisation's call history.
/// Not found is the answer for a call placed any other way, one of another organisation, and one still in
/// progress alike.
pub async fn placed_by_operator(database: &Database, tenant: &TenantId, id: &str) -> Result<Call> {
    if !is_uuid(id) {
        return Err(Error::NotFound("call"));
    }
    let sql = format!(
        "{}
         WHERE calls.tenant_id = $1::text::uuid AND calls.id = $3::text::uuid
           AND calls.placed_by_operator",
        select_calls(2)
    );
    let connection = database.get().await?;
    let member: Option<&str> = None;
    let rows = connection
        .query(sql.as_str(), &[&tenant.as_str(), &member, &id])
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    with_legs(&*connection, &Viewer::Everything(tenant.clone()), calls)
        .await?
        .into_iter()
        .next()
        .ok_or(Error::NotFound("call"))
}

/// The call `id` of `tenant` as the CDR is built from it: the whole call with its legs, whatever its viewer
/// would be allowed to see, and the node that owned it. `None` when the call is gone.
pub(crate) async fn for_cdr(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &str,
) -> Result<Option<(Call, Option<String>)>> {
    if !is_uuid(id) {
        return Ok(None);
    }
    let sql = format!(
        "{}
         WHERE calls.tenant_id = $1::text::uuid AND calls.id = $3::text::uuid",
        select_calls(2)
    );
    let member: Option<&str> = None;
    let rows = client
        .query(sql.as_str(), &[&tenant.as_str(), &member, &id])
        .await?;
    let calls = rows.iter().map(from_row).collect::<Result<Vec<Call>>>()?;
    let Some(call) = with_legs(client, &Viewer::Everything(tenant.clone()), calls)
        .await?
        .into_iter()
        .next()
    else {
        return Ok(None);
    };
    let node: Option<String> = client
        .query_one(
            "SELECT node_id FROM calls WHERE id = $1::text::uuid",
            &[&id],
        )
        .await?
        .get(0);
    Ok(Some((call, node)))
}

/// Fill in each call's legs, in one query for the whole page of calls.
///
/// One query rather than one per call: the call log lists up to five hundred at a time and most of them
/// placed no leg at all. A member is given only the legs that rang their own extensions.
async fn with_legs(
    connection: &impl GenericClient,
    viewer: &Viewer,
    mut calls: Vec<Call>,
) -> Result<Vec<Call>> {
    if calls.is_empty() {
        return Ok(calls);
    }
    let ids: Vec<&str> = calls.iter().map(|call| call.id.as_str()).collect();
    let rows = connection
        .query(
            &format!(
                "SELECT call_id::text, leg_id, sip_call_id, target, aor, extension_number, outcome,
                        code, reason, started_at, ended_at, kind, presented_caller
                 FROM call_legs
                 WHERE call_id = ANY ($1::text[]::uuid[]) AND {}
                 ORDER BY call_id, position",
                visible_leg(2)
            ),
            &[&ids, &viewer.member()],
        )
        .await?;
    let mut by_call: std::collections::HashMap<String, Vec<Leg>> = std::collections::HashMap::new();
    for row in &rows {
        let code = row
            .get::<_, Option<i32>>(7)
            .map(|code| {
                u16::try_from(code).map_err(|_| Error::Corrupt {
                    what: "call leg",
                    reason: format!("response code {code} out of range"),
                })
            })
            .transpose()?;
        let ended_at = row
            .get::<_, Option<SystemTime>>(10)
            .map(time::timestamp)
            .transpose()?;
        // The column's CHECK allows only these, so anything else is a database written by something that
        // is not this release. Refused rather than passed through: the console reads the outcome as what
        // the phone did, and a value it does not know would read as no outcome at all.
        let outcome: String = row.get(6);
        if outcome != RINGING && LegOutcome::parse(&outcome).is_none() {
            return Err(Error::Corrupt {
                what: "call leg",
                reason: format!("outcome {outcome} is not one this release knows"),
            });
        }
        let kind: String = row.get(11);
        let kind = LegKind::parse(&kind).ok_or_else(|| Error::Corrupt {
            what: "call leg",
            reason: format!("kind {kind} is not one this release knows"),
        })?;
        by_call.entry(row.get(0)).or_default().push(Leg {
            leg_id: row.get(1),
            sip_call_id: row.get(2),
            target: row.get(3),
            aor: row.get(4),
            extension_number: row.get(5),
            outcome,
            code,
            reason: row.get(8),
            started_at: time::timestamp(row.get::<_, SystemTime>(9))?,
            ended_at,
            kind,
            presented_caller: row.get(12),
        });
    }
    for call in &mut calls {
        if let Some(legs) = by_call.remove(&call.id) {
            call.legs = legs;
        }
    }
    Ok(calls)
}

fn from_row(row: &tokio_postgres::Row) -> Result<Call> {
    let final_code = row
        .get::<_, Option<i32>>(9)
        .map(|code| {
            u16::try_from(code).map_err(|_| Error::Corrupt {
                what: "call",
                reason: format!("final code {code} out of range"),
            })
        })
        .transpose()?;
    let token_name: Option<String> = row.get(16);
    let api_token = token_name.map(|name| CallToken {
        id: row.get(15),
        name,
    });
    let siprec = row
        .get::<_, Option<String>>(24)
        .map(|stored| parse_stored::<serde_json::Value>("SIPREC session metadata", &stored))
        .transpose()?
        .map(crate::siprec::tidy);
    let legal_hold = row
        .get::<_, Option<String>>(25)
        .map(|stored| {
            crate::retention::Hold::parse(&stored).ok_or_else(|| Error::Corrupt {
                what: "call",
                reason: format!("legal_hold_by {stored} is not one this release knows"),
            })
        })
        .transpose()?;
    let web_call = row.get::<_, Option<String>>(26).map(|id| WebCallRef {
        id,
        marker: row.get(27),
    });
    Ok(Call {
        translated_secs: row.get(28),
        translation_end_reason: row.get(29),
        siprec_source: row.get(30),
        siprec_selected_by: row.get(31),
        hangup_sip_code: row
            .get::<_, Option<i16>>(32)
            .and_then(|code| u16::try_from(code).ok()),
        hangup_reason: row.get(33),
        legal_hold,
        web_call,
        origin: if api_token.is_some() {
            ORIGIN_API
        } else if siprec.is_some() {
            ORIGIN_SIPREC
        } else {
            ORIGIN_SIP
        },
        siprec,
        api_token,
        trunk_id: row.get(17),
        trunk_name: row.get(18),
        answered_at: row
            .get::<_, Option<SystemTime>>(19)
            .map(time::timestamp)
            .transpose()?,
        ended_by: row
            .get::<_, Option<String>>(20)
            .map(|stored| {
                EndedBy::parse(&stored).ok_or_else(|| Error::Corrupt {
                    what: "call",
                    reason: format!("ended_by {stored} is not one this release knows"),
                })
            })
            .transpose()?,
        direction: row
            .get::<_, Option<String>>(21)
            .map(|stored| {
                CallDirection::parse(&stored).ok_or_else(|| Error::Corrupt {
                    what: "call",
                    reason: format!("direction {stored} is not one this release knows"),
                })
            })
            .transpose()?,
        linked_call_id: row.get(34),
        external_ref: row.get(35),
        caller_withheld: row.get(22),
        voice_bots: row
            .get::<_, Option<String>>(23)
            .map(|stored| parse_stored("call voice bots", &stored))
            .transpose()?,
        id: row.get(0),
        sip_call_id: row.get(1),
        dialled_number: row.get(2),
        caller_number: row.get(3),
        caller_name: row.get(4),
        caller_extension: row.get(13),
        missed: row.get(14),
        flow_id: row.get::<_, Option<String>>(5).map(FlowId::new),
        flow_name: row.get(12),
        flow_version: row.get(6),
        started_at: time::timestamp(row.get::<_, SystemTime>(7))?,
        ended_at: time::timestamp(row.get::<_, SystemTime>(8))?,
        final_code,
        outcome: parse_stored("call outcome", row.get(10))?,
        trace: parse_stored("call trace", row.get(11))?,
        // Filled in by `with_legs`, in one query for the whole page.
        legs: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_stored_leg_outcome_reads_back_as_the_one_that_wrote_it() {
        for outcome in [
            LegOutcome::Answered,
            LegOutcome::Rejected,
            LegOutcome::Timeout,
            LegOutcome::Cancelled,
            LegOutcome::Unsent,
        ] {
            assert_eq!(
                LegOutcome::parse(outcome.as_str()),
                Some(outcome),
                "{outcome:?}"
            );
        }
    }

    #[test]
    fn a_leg_still_ringing_is_not_an_outcome() {
        // The absence of an outcome is `LegRecord::ended` being None, so nothing may parse the stored
        // stand-in back into one: a leg that read as ended would claim the phone did something it never
        // did.
        assert_eq!(LegOutcome::parse(RINGING), None);
        assert_eq!(LegOutcome::parse("something-new"), None);
    }

    #[test]
    fn the_outcomes_the_console_reads_are_the_ones_the_database_allows() {
        // The column's CHECK lists them; a value added here and not there is an insert that fails at the
        // end of a real call, where nothing can be done about it.
        let allowed = include_str!("../migrations/0031_call_legs.sql");
        for outcome in [
            LegOutcome::Answered,
            LegOutcome::Rejected,
            LegOutcome::Timeout,
            LegOutcome::Cancelled,
            LegOutcome::Unsent,
        ] {
            assert!(
                allowed.contains(&format!("'{}'", outcome.as_str())),
                "the call_legs outcome check does not allow {outcome:?}"
            );
        }
        assert!(allowed.contains(&format!("'{RINGING}'")));
    }
}
