//! Calls this PBX places because an organisation's API token asked it to.
//!
//! **A call placed here is routed exactly as a call a phone places.** The number goes through the
//! organisation's own published outbound flow, run by the one executor ([`crate::transfer_route`]), and each
//! trunk's leg is built by the same `outbound_leg` a dialled call out uses, so it presents to the carrier
//! identically: the trunk, the number form and the caller-ID policy are the flow's, and nothing the program
//! asking says can change them. There is no second dial plan, and no `from` a program could set.
//!
//! **Two destinations, in two orders.**
//!
//!   * **A voice bot**: the number is called first, through the trunks the flow names, each a fresh
//!     `originate` with the media anchored at the engine and the bot's WebSocket named on it. The engine
//!     dials the bot when the far end answers, so the bot is the far end's media peer from the first packet
//!     and speaks first. **Until the far end answers this module drives the call; from then on the call's
//!     actor does** ([`crate::actor::run_adopted`]), so a bot on it has every action a bot in a flow has:
//!     `finished` and `failed` hang up, and it can transfer the call or ask for another.
//!   * **An extension**: its phones ring first (`originate {aor}`, so a phone registered over TLS behind NAT
//!     is reached on the connection it holds), and once one answers the number is dialled and bridged onto
//!     it, the way click-to-dial works. Ringing the number first and the person second would have the
//!     called party answer to silence and a ringing tone.
//!
//! **Every outcome is recorded.** The call's record is written whichever way it ended — refused by the
//! outbound flow, a bot that could not be reached, a far end that refused it or never answered — under the id
//! the request was answered with, naming the token and the trunk. Nothing is left up: every path that placed
//! a leg hangs it up or watches it end.
//!
//! **A call placed here is owned by its channel id**, which this side chooses and prefixes with
//! [`CHANNEL_PREFIX`]. That is how a channel siphon-sip hands back after a reconnect is told from a call that
//! arrived over SIP: one of ours whose task is still running is given back to it ([`Reattachments`]), and one
//! this process no longer knows — it restarted, and the task with the call's state went with it — is hung up
//! rather than refused, since a call this side placed is owed a BYE or a CANCEL, never a response.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use siphon_control_client::proto::sip::SipEvent;
use siphon_control_client::sip::{AorRing, OriginateMedia, OriginateOptions};
use siphon_control_client::{Call, SipClient};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::call_context::{self, BotContext, CallFacts};
use siphon_pbx_core::call_events::CallEventKind;
use siphon_pbx_core::calls::{
    CallDetails, CallRecord, EndedBy, LegEnd, LegOutcome, LegRecord, Origination,
};
use siphon_pbx_core::originate::{
    Destination, Limits, Originate, Permit, Refusal, Request, Requester,
};
use siphon_pbx_core::siphon_sip::{
    ANCHOR_PROFILE, TEAMS_ANCHOR_PROFILE, voice_bot_profile_name, whatsapp_voice_bot_profile_name,
};
use siphon_pbx_core::voice_sessions::{SessionBrief, SessionOwner, SessionToken};
use siphon_pbx_flow::executor::{Outcome, Step, TraceEntry};
use siphon_pbx_flow::ids::{ExtensionId, TrunkId};
use siphon_pbx_flow::model::{CallerId, FlowDirection};
use siphon_pbx_flow::numbers;
use tokio::sync::{mpsc, oneshot};

use crate::actor::{
    AdoptedBot, AdoptedEnd, AdoptedFlow, AdoptedRun, Adoption, CallInput, HangupCause, HangupParty,
    Services,
};
use crate::call_events::Emitter;
use crate::control::{CallControl, CallerOrigin, OutboundLeg, VerbError, WhenAnswered};
use crate::live::{LiveCall, input_for, verb_error};
use crate::reattachable::Reattachable;

/// What every channel this side places is named with, so a channel siphon-sip hands back after a reconnect
/// can be told from a call that arrived over SIP.
pub const CHANNEL_PREFIX: &str = "pbx-originate-";

/// How long an extension's phones ring before the call is given up on, when the program did not say.
const EXTENSION_RING_SECS: u64 = 30;

/// How long a call whose control connection dropped waits to be handed back on the next one before it is
/// written off. siphon-sip holds an application's channels for its reattach grace (rendered at 10 s), so a
/// little more than that: past it siphon-sip has ended the call itself.
const REATTACH_GRACE: Duration = Duration::from_secs(15);

/// How many events may wait for a placed call's driver.
const EVENT_DEPTH: usize = 64;

/// Who `originate` calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// One URI, sent to the trunk's next hop.
    Uri(String),
    /// Every phone registered at an address-of-record, over the flow each registered on.
    Aor(String),
}

/// One `originate`, as this side asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub channel: String,
    pub target: Target,
    /// The media profile the anchored leg is answered with.
    pub profile: &'static str,
    /// The bot the engine dials when the leg answers.
    pub ws_uri: Option<String>,
    /// That bot's preset and the audio settings it changes from it, which belong beside `profile` as
    /// siphon-sip's per-call `media_flags`; `None` for a leg handed to no bot.
    ///
    /// [`LivePlacer`] puts them on the originate's anchor (`OriginateMedia::Anchor { media_flags }`), and
    /// siphon-sip holds them until it answers the callee's 2xx with the engine.
    pub bot: Option<crate::control::BotLeg>,
    pub from: Option<String>,
    pub from_display: Option<String>,
    pub p_asserted_identity: Option<String>,
    pub next_hop: Option<String>,
    /// The digest account of the trunk the leg goes through, for a leg to a carrier, so that carrier's
    /// challenge is answered with this trunk's own account. `None` for a phone, another node and a trunk that
    /// authenticates by address. Its `Debug` never shows the password.
    pub credentials: Option<siphon_pbx_core::trunks::DigestAccount>,
    pub headers: Vec<(String, String)>,
    pub timeout_secs: u64,
    /// The host of the Contact the leg presents, when it goes to another node of this deployment rather
    /// than to a carrier: this node's cluster address, so that node's in-dialog requests reach this one.
    /// `None` presents siphon-sip's advertised Contact.
    pub contact_host: Option<String>,
    /// Set for a call placed to a WhatsApp user, whose digest account ([`Self::credentials`]) answers Meta's
    /// challenge. Such a call goes through the static `whatsapp` gateway group instead of a next hop, is also
    /// barred per leg, and is offered with the engine making the INVITE's offer (Meta refuses an INVITE
    /// without SDP).
    pub whatsapp: bool,
    /// Have the media engine make the INVITE's offer itself, from the profile's `offer` half (siphon-sip
    /// 1.24.0, `offer: "early"`), for a callee that refuses an INVITE without SDP (a Microsoft Teams user, since
    /// Direct Routing does) or does not offer in its 2xx (another node's siphon-sip, which anchors an offer as it does
    /// for a ring), and for every leg to a registered extension, whichever node it registered with (an app phone
    /// over WebSocket answers an INVITE without SDP `415`). A leg to a carrier goes out offerless, as it always
    /// has.
    pub early_offer: bool,
}

/// What a placed call says about itself, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// Something the flow's own actor would hear too, read by the same mapping (`live::input_for`).
    Input(CallInput),
    /// The call is over, with siphon-sip's reason and, for one that was never answered, the final response
    /// that ended it.
    Ended {
        reason: String,
        code: Option<u16>,
        /// The party whose BYE ended it, when siphon-sip says.
        initiator: Option<crate::actor::HangupParty>,
    },
    /// The control connection the call was placed on is gone, so nothing more will be heard on it. The call
    /// itself may still be up, and is handed back on the next connection if it is.
    Lost,
}

/// A call `originate` placed: what to do to it, and what it says.
pub struct Placed {
    pub control: Box<dyn CallControl>,
    pub events: mpsc::Receiver<Heard>,
    pub sip_call_id: String,
}

impl std::fmt::Debug for Placed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Placed")
            .field("sip_call_id", &self.sip_call_id)
            .finish_non_exhaustive()
    }
}

/// An `originate`'s outcome, once its reply has arrived.
pub type PlaceFuture<'a> = Pin<Box<dyn Future<Output = Result<Placed, VerbError>> + Send + 'a>>;

/// What places calls: the control plane, or a test's own fake.
pub trait Placer: Send + Sync + 'static {
    /// Whether a call could be placed now: whether the control plane is connected.
    fn connected(&self) -> bool;
    fn place(&self, placement: Placement) -> PlaceFuture<'_>;
}

/// The control-plane connection this process holds now, if it holds one. Set by the supervisor as it
/// connects and cleared as the connection ends.
#[derive(Default)]
pub struct ControlSlot {
    client: RwLock<Option<Arc<SipClient>>>,
}

impl ControlSlot {
    pub fn set(&self, client: Option<Arc<SipClient>>) {
        *self.client.write().unwrap_or_else(PoisonError::into_inner) = client;
    }

    fn get(&self) -> Option<Arc<SipClient>> {
        self.client
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Places calls on the control plane this process is connected to.
pub struct LivePlacer {
    slot: Arc<ControlSlot>,
}

/// The media plan of `placement`'s originate: anchored at the engine on its profile, with the bot's own audio
/// settings beside it as `media_flags`, exactly as an answer or a stream_start to a bot carries them. Only
/// what the bot changes is sent, and a leg handed to no bot, or to one that changes nothing, carries no
/// `media_flags` at all, so its originate is what it always was.
///
/// The settings are checked against the engine's rules when they are saved, under the same twelve names, so a
/// map the SDK's type refuses is a mismatch between the two lists rather than anything a user wrote. It fails
/// the placement loudly rather than placing the call on the preset the bot asked to change.
pub(crate) fn originate_media(placement: &Placement) -> Result<OriginateMedia, VerbError> {
    let media_flags = match placement
        .bot
        .as_ref()
        .and_then(|bot| bot.audio.media_flags().map(|flags| (bot, flags)))
    {
        None => None,
        Some((bot, flags)) => Some(
            serde_json::from_value(serde_json::Value::Object(flags)).map_err(|error| {
                VerbError::Refused {
                    code: "bad_request".to_owned(),
                    message: format!(
                        "voice bot {}: its audio settings do not fit the control SDK's media_flags: {error}",
                        bot.bot
                    ),
                }
            })?,
        ),
    };
    Ok(OriginateMedia::Anchor {
        profile: Some(placement.profile.to_owned()),
        ws_uri: placement.ws_uri.clone(),
        media_flags,
        // A carrier leg goes out offerless: siphon-sip offers the callee's answer onward. The
        // engine makes the offer for a callee that refuses an INVITE without SDP: a WhatsApp user (Meta) and a
        // Microsoft Teams user (Direct Routing), from the profile's offer half.
        offer: (placement.whatsapp || placement.early_offer)
            .then_some(siphon_control_client::DialOffer::Early),
    })
}

/// What an originate is sent with, from the placement: the leg's identity and headers, its way to the far
/// end, and the trunk's own digest account when it goes to a carrier.
fn originate_options(placement: &Placement) -> OriginateOptions {
    OriginateOptions {
        from: placement.from.clone(),
        from_display: placement.from_display.clone(),
        to_display: None,
        next_hop: placement.next_hop.clone(),
        // The static group a WhatsApp leg goes through, which siphon-sip refuses a `next_hop` beside.
        gateway_group: placement
            .whatsapp
            .then(|| siphon_pbx_core::siphon_sip::WHATSAPP_GATEWAY_GROUP.to_owned()),
        p_asserted_identity: placement.p_asserted_identity.clone(),
        privacy: None,
        headers: placement.headers.clone(),
        timeout: Some(placement.timeout_secs),
        // A call this side placed is not one siphon-sip should keep without its owner: past the
        // reattach grace nothing drives it, so it is ended rather than left up for nobody.
        on_lost: Some("hangup".to_owned()),
        vars: Vec::new(),
        session_timer: None,
        // siphon-sip's own Contact as it advertises it, unless the leg goes to another node, which
        // reaches this one at its cluster address instead. No user of our choosing.
        contact_host: placement.contact_host.clone(),
        contact_user: None,
        // The gateway group's own setting, which is what every originate has had so far.
        // A leg to WhatsApp is barred per leg as well as by the `whatsapp` group it goes through.
        session_modification: placement
            .whatsapp
            .then_some(siphon_control_client::SessionModification::Barred),
        // The trunk's own account answers the carrier's challenge ahead of the group's, so a carrier host
        // shared by trunks with different accounts is never answered with another's. A WhatsApp leg carries
        // the business number's account the same way.
        credentials: placement
            .credentials
            .as_ref()
            .map(crate::control::client_credentials_of),
    }
}

impl LivePlacer {
    pub fn new(slot: Arc<ControlSlot>) -> Self {
        Self { slot }
    }
}

impl Placer for LivePlacer {
    fn connected(&self) -> bool {
        self.slot.get().is_some()
    }

    fn place(&self, placement: Placement) -> PlaceFuture<'_> {
        Box::pin(async move {
            let client = self
                .slot
                .get()
                .ok_or_else(|| VerbError::Connection("not connected".to_owned()))?;
            let media = match originate_media(&placement) {
                Ok(media) => media,
                Err(error) => {
                    tracing::error!(
                        channel = placement.channel,
                        %error,
                        "a voice bot's audio settings could not be put on the originate, so it is not placed"
                    );
                    return Err(error);
                }
            };
            let options = originate_options(&placement);
            let call = match &placement.target {
                Target::Uri(uri) => client
                    .originate(&placement.channel, uri, media, options)
                    .await
                    .map_err(verb_error)?,
                Target::Aor(aor) => {
                    client
                        .originate_aor(&placement.channel, aor, media, options, AorRing::default())
                        .await
                        .map_err(verb_error)?
                        .call
                }
            };
            Ok(adopt(call))
        })
    }
}

/// A placed call the SDK handed back, as this module drives it: its verbs, and its events read by the same
/// mapping a handed-over call's are.
pub fn adopt(call: Call) -> Placed {
    let sip_call_id = call.sip_call_id().unwrap_or_default().to_owned();
    let (sender, events) = mpsc::channel(EVENT_DEPTH);
    let pumped = call.clone();
    tokio::spawn(async move {
        while let Some(event) = pumped.next_event().await {
            let heard = heard_of(&event, pumped.channel_id());
            let ended = matches!(heard, Some(Heard::Ended { .. }));
            if let Some(heard) = heard
                && sender.send(heard).await.is_err()
            {
                return;
            }
            if ended {
                return;
            }
        }
        // The stream closed without the call's end: the connection is gone, not the call.
        let _ = sender.send(Heard::Lost).await;
    });
    Placed {
        control: Box::new(LiveCall::new(call)),
        events,
        sip_call_id,
    }
}

/// What one event of a placed call means to its driver, or `None` when it means nothing.
///
/// The call's end carries what a handed-over call's does not need: the final response a call that was never
/// answered was refused with (`StasisEnd {reason, code, response}`), which is how a busy number is told
/// from one that rang out. Everything else is read by the very mapping a handed-over call's events are, so
/// a placed call cannot come to hear a different call from the one the flows hear.
pub(crate) fn heard_of(event: &siphon_control_client::CallEvent, channel: &str) -> Option<Heard> {
    if event.kind == SipEvent::StasisEnd {
        let end = crate::live::StasisEnd::read(&event.payload);
        return Some(Heard::Ended {
            reason: end.reason,
            code: end.code,
            initiator: end.initiator,
        });
    }
    input_for(event, channel).map(Heard::Input)
}

/// The channels this process placed and is still driving, so one siphon-sip hands back after a reconnect
/// reaches the task that owns it.
#[derive(Default)]
pub struct Reattachments {
    state: Mutex<ReattachState>,
}

#[derive(Default)]
struct ReattachState {
    /// Every channel a driver owns now.
    live: HashSet<String>,
    /// A channel handed back before its driver noticed it had lost the old one.
    early: HashMap<String, Placed>,
    /// A driver waiting for its channel to be handed back.
    waiting: HashMap<String, oneshot::Sender<Placed>>,
}

impl Reattachments {
    /// Whether `channel` is one this side would have placed.
    pub fn is_ours(channel: &str) -> bool {
        channel.starts_with(CHANNEL_PREFIX)
    }

    fn own(&self, channel: &str) {
        self.lock().live.insert(channel.to_owned());
    }

    fn release(&self, channel: &str) {
        let mut state = self.lock();
        state.live.remove(channel);
        state.early.remove(channel);
        state.waiting.remove(channel);
    }

    /// Hand a channel siphon-sip gave back to the driver that owns it. `Err` with the call when no driver
    /// does: this process placed it before it restarted, so nothing here knows what it was for.
    pub fn deliver(&self, channel: &str, placed: Placed) -> Result<(), Placed> {
        let mut state = self.lock();
        if !state.live.contains(channel) {
            return Err(placed);
        }
        match state.waiting.remove(channel) {
            Some(waiting) => waiting.send(placed),
            None => {
                state.early.insert(channel.to_owned(), placed);
                Ok(())
            }
        }
    }

    /// Wait for `channel` to be handed back, for at most `grace`.
    async fn wait(&self, channel: &str, grace: Duration) -> Option<Placed> {
        let receiver = {
            let mut state = self.lock();
            if let Some(placed) = state.early.remove(channel) {
                return Some(placed);
            }
            let (sender, receiver) = oneshot::channel();
            state.waiting.insert(channel.to_owned(), sender);
            receiver
        };
        let handed_back = tokio::time::timeout(grace, receiver).await.ok()?.ok();
        self.lock().waiting.remove(channel);
        handed_back
    }

    /// How many channels are owned now. The leak test's measure.
    pub fn live(&self) -> usize {
        let state = self.lock();
        state.live.len() + state.early.len() + state.waiting.len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ReattachState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where a call's actor finds the originator, which is built after the services the actors share and needs
/// them. Set once, when the originator exists; empty until then, and in a process that places no calls.
#[derive(Default)]
pub struct OriginateSlot {
    originator: std::sync::OnceLock<Arc<dyn Originate>>,
}

impl OriginateSlot {
    /// Set the originator. The first one stays.
    pub fn set(&self, originator: Arc<dyn Originate>) {
        let _ = self.originator.set(originator);
    }

    /// The originator, once there is one.
    pub fn get(&self) -> Option<Arc<dyn Originate>> {
        self.originator.get().cloned()
    }
}

/// Places the calls API tokens ask for, within each organisation's limits.
#[derive(Clone)]
pub struct Originator {
    context: Arc<Context>,
    limits: Arc<Limits>,
    /// Each call being driven: its organisation, and whether an operator asked for it.
    in_progress: Arc<Mutex<HashMap<String, (TenantId, bool)>>>,
}

/// What a placed call's driver needs.
pub struct Context {
    /// What a call's actor needs, because a call placed here is handed to one once it is answered: see
    /// [`crate::actor::run_adopted`].
    pub services: Services,
    pub placer: Arc<dyn Placer>,
    pub reattachments: Arc<Reattachments>,
    /// How long a call whose connection dropped waits to be handed back.
    pub grace: Duration,
}

impl Originator {
    pub fn new(
        services: Services,
        placer: Arc<dyn Placer>,
        reattachments: Arc<Reattachments>,
        limits: Arc<Limits>,
    ) -> Self {
        Self {
            context: Arc::new(Context {
                services,
                placer,
                reattachments,
                grace: REATTACH_GRACE,
            }),
            limits,
            in_progress: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Hand a channel siphon-sip gave back on a new connection to the call that owns it, or end it.
    ///
    /// A channel this side placed and no task here owns any more is one this process placed before it
    /// restarted: everything it was for — the bot's session, the token that asked, what the call had done
    /// so far — went with the process, so it is ended rather than driven blind. Ended with the verb a call
    /// this side placed is owed, a hang-up (a BYE, or a CANCEL while it rings), never a response: siphon is
    /// the caller on that dialog, and a caller answers nothing.
    pub async fn reattached(&self, call: Call) {
        let channel = call.channel_id().to_owned();
        self.hand_back(&channel, adopt(call)).await;
    }

    /// [`Self::reattached`], past reading the SDK's call.
    async fn hand_back(&self, channel: &str, placed: Placed) {
        if let Err(orphan) = self.context.reattachments.deliver(channel, placed) {
            tracing::error!(
                channel,
                sip_call_id = orphan.sip_call_id,
                "siphon-sip handed back a call this PBX placed before it restarted, and nothing here knows \
                 what it was for any more; hanging it up"
            );
            if let Err(error) = orphan.control.hangup().await {
                tracing::warn!(channel, %error, "the orphaned call could not be hung up");
            }
        } else {
            tracing::info!(
                channel,
                "a call this PBX placed was handed back on the new control connection and carries on"
            );
        }
    }

    /// How many calls are being driven now. The leak test's measure.
    pub fn live(&self) -> usize {
        self.in_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

impl Originate for Originator {
    fn place(&self, request: Request) -> Result<(), Refusal> {
        if !self.context.placer.connected() {
            return Err(Refusal::NotConnected);
        }
        let permit = self.limits.admit(&request.tenant, Instant::now())?;
        self.in_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                request.call_id.clone(),
                (request.tenant.clone(), request.requested_by.is_operator()),
            );
        let context = Arc::clone(&self.context);
        let in_progress = Arc::clone(&self.in_progress);
        tokio::spawn(async move {
            let call_id = request.call_id.clone();
            drive(request, &context, permit).await;
            in_progress
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&call_id);
        });
        Ok(())
    }

    fn in_progress(&self, tenant: &TenantId, call_id: &str) -> bool {
        self.in_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(call_id)
            .is_some_and(|(owner, _)| owner == tenant)
    }

    fn in_progress_for_operator(&self, tenant: &TenantId, call_id: &str) -> bool {
        self.in_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(call_id)
            .is_some_and(|(owner, by_operator)| owner == tenant && *by_operator)
    }

    fn calls_in_progress(&self, tenant: &TenantId) -> usize {
        self.in_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|(owner, _)| owner == tenant)
            .count()
    }
}

/// How a placed call ended, as its record says.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Ending {
    outcome: Outcome,
    /// The far end's final response, where one was given.
    final_code: Option<u16>,
}

impl Ending {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            outcome: Outcome::FlowError {
                node: None,
                message: message.into(),
            },
            final_code: None,
        }
    }
}

/// Where the outbound flow sends the number.
struct Routing {
    /// Each trunk the flow names that still exists, in the flow's order, with the leg it is reached by.
    /// Empty when the flow sends the number to WhatsApp, which is [`Self::whatsapp`] instead.
    legs: Vec<(TrunkId, OutboundLeg)>,
    /// The leg to a WhatsApp user, when the flow sends the number there. Only ever set for a call placed for
    /// a voice bot ([`Run::route`]); every other placed call refuses WhatsApp before it gets here.
    whatsapp: Option<OutboundLeg>,
    /// The number as the flow wrote it for the carrier.
    number: String,
    caller_id: CallerId,
    ring_secs: u64,
}

/// The final responses that move a call on to the next trunk.
///
/// **The same set a phone's own call out moves on for**, so a call placed through the API and one a phone
/// dials hunt down the outbound flow's trunks alike. A phone's call out is one sequential `dial` across those
/// trunks, which siphon-sip runs as a failover sequence on its default reroute causes
/// (`lcr::default_reroute_causes`, siphon-sip 1.14.0; this deployment renders no `lcr.reroute_causes`):
/// a carrier down or out of circuits, or a request that timed out. A definitive answer — busy, declined,
/// not found, temporarily unavailable, a 6xx — is the callee's, and is not retried through another carrier.
const REROUTE_CODES: [u16; 5] = [408, 500, 502, 503, 504];

/// Whether a call that ended with `code` on one trunk is worth trying the next for. `None` is a trunk the
/// call could not be placed on at all, which siphon-sip's hunt skips too.
fn worth_another_trunk(code: Option<u16>) -> bool {
    code.is_none_or(|code| REROUTE_CODES.contains(&code))
}

/// siphon-sip's reason on the end of an originated call whose ring timeout ran out.
const RING_TIMEOUT: &str = "ring timeout";

/// siphon-sip's reason on the end of an originated call the far end answered and the media engine could not
/// take: for a call to a bot, the engine could not reach the bot. The call is ACKed and released at once.
const MEDIA_FAILED: &str = "media_failed";

/// The code an unanswered call is recorded with: 408 Request Timeout, which is what a ring that runs out is
/// rather than the 487 its CANCEL draws.
const NO_ANSWER: u16 = 408;

/// One placed call, from the request to its record.
struct Run<'a> {
    context: &'a Context,
    request: &'a Request,
    started_at: jiff::Timestamp,
    trace: Vec<TraceEntry>,
    legs: Vec<LegRecord>,
    /// The trunk the call left through, or was last tried on.
    trunk: Option<TrunkId>,
    /// The Call-ID the record is filed under: the leg that reached the far end, or the channel when none did.
    sip_call_id: String,
    flow_id: Option<siphon_pbx_core::FlowId>,
    /// The name of the flow the call was routed by, for the live calls list.
    flow_name: String,
    version: i32,
    caller_number: String,
    caller_extension: Option<ExtensionId>,
    attempt: u32,
    /// The bot a call was handed to and what it reported, once the call is over.
    voice_bots: Vec<siphon_pbx_flow::executor::VoiceBotVisit>,
    /// The recording the call's flow made, once it is over: imported when the record is written.
    recording: Option<crate::media_intent::Recording>,
    /// How many parts of it were written.
    recorded_parts: u32,
    /// Whether the call ran a flow of the organisation, whose own ports decide what a bot that could not serve
    /// the call leads to, so the bot's failure is not what ends the record.
    ran_a_flow: bool,
    /// When the far end answered, from the event that said so. `None` for a call nobody answered.
    answered_at: Option<jiff::Timestamp>,
    /// Who ended the call, only where siphon-sip named the party whose BYE did.
    ended_by: Option<EndedBy>,
    /// The status and reason of the last attempt's `StasisEnd`.
    hangup: Option<HangupCause>,
    /// The slots this call holds on the limited trunks it goes out through, given back when it is over.
    trunk_slots: Vec<crate::trunk_slots::HeldTrunk>,
}

/// Drive one call from its request to its record.
async fn drive(request: Request, context: &Context, permit: Permit) {
    let mut run = Run {
        context,
        request: &request,
        started_at: context.services.clock.now(),
        trace: Vec::new(),
        legs: Vec::new(),
        trunk: None,
        sip_call_id: format!("{CHANNEL_PREFIX}{}", request.call_id),
        flow_id: None,
        flow_name: String::new(),
        version: 0,
        caller_number: String::new(),
        caller_extension: None,
        attempt: 0,
        voice_bots: Vec::new(),
        recording: None,
        recorded_parts: 0,
        ran_a_flow: false,
        answered_at: None,
        ended_by: None,
        hangup: None,
        trunk_slots: Vec::new(),
    };
    // Told from here to the record, for every placed call whether or not its far end ever answers: the call is
    // the request and this is where it starts, and the actor that takes over once the far end answers (a flow
    // or a bot) does not tell the start or the end of a call it was handed.
    run.tell(CallEventKind::CallStarted);
    let asked = match &request.requested_by {
        Requester::Token(grant) => format!(
            "placed because the API token \u{201c}{}\u{201d} asked for a call to {}",
            grant.name, request.to
        ),
        Requester::Operator { name } => format!(
            "placed because the operator {name} asked for a call to {}",
            request.to
        ),
        // The record names the call that asked, so the two are read together.
        Requester::VoiceBot { sip_call_id, .. } => format!(
            "placed because the voice bot on call {sip_call_id} asked for a call to {}",
            request.to
        ),
    };
    run.note(asked);
    let ending = match &request.destination {
        Destination::VoiceBot {
            bot,
            instructions,
            max_secs,
        } => {
            run.note(format!(
                "the voice bot {bot} takes it once it is answered, for at most {max_secs} s"
            ));
            run.hand_to_a_bot(bot, instructions, *max_secs).await
        }
        Destination::Flow { flow } => {
            run.note(format!("the flow {flow} runs once it is answered"));
            run.hand_to_a_flow(flow).await
        }
        Destination::Extension { number } => {
            run.note(format!(
                "extension {number} is rung first, and the number once it answers"
            ));
            run.ring_the_extension_first(number).await
        }
    };
    // The call's place under the organisation's cap is given back the moment it is over, before the record
    // is written: a slow database must not hold the organisation's next call out.
    drop(permit);
    run.release_the_trunks_but(None).await;
    run.record(ending).await;
}

impl Run<'_> {
    fn now(&self) -> jiff::Timestamp {
        self.context.services.clock.now()
    }

    /// Claim a leg this call placed for its organisation, so the organisation can read that leg's SIP.
    ///
    /// Made as the leg is created, not at the call's end: a claim only reaches back a minute, so a late one
    /// would leave a long call's opening exchange showing as no organisation's. A failure is logged and the
    /// call goes on, as it does for a leg a flow places.
    async fn claim_leg(&self, sip_call_id: &str) {
        let services = &self.context.services;
        if let Err(error) = services
            .history
            .claim(&self.request.tenant, sip_call_id, services.clock.now())
            .await
        {
            tracing::error!(
                call_id = self.request.call_id,
                leg = sip_call_id,
                %error,
                "cannot claim a leg's capture; the call detail will not show that leg's traffic"
            );
        }
    }

    /// Keep what siphon-sip's `StasisEnd` said: its status and reason, and the party whose BYE it was. A
    /// call this PBX placed has no one to infer from, so `ended_by` is set only when the party is named.
    fn note_the_end(&mut self, reason: &str, code: Option<u16>, initiator: Option<HangupParty>) {
        self.ended_by = match (reason, initiator) {
            ("bye", Some(HangupParty::Caller)) => Some(EndedBy::Caller),
            ("bye", Some(HangupParty::Callee)) => Some(EndedBy::BridgedParty),
            _ => None,
        };
        self.hangup = Some(HangupCause {
            code,
            reason: reason.chars().take(64).collect(),
        });
    }

    fn note(&mut self, text: impl Into<String>) {
        let at = self.now();
        self.trace.push(TraceEntry {
            at,
            node: None,
            step: Step::Note { text: text.into() },
        });
    }

    fn tenant(&self) -> &TenantId {
        &self.request.tenant
    }

    /// Tell the stream `kind` of this call, under the id its request gave it and the Call-ID it has now: the
    /// channel's until a leg reaches the far end.
    fn tell(&self, kind: CallEventKind) {
        let services = &self.context.services;
        Emitter::new(
            Arc::clone(&services.call_events),
            Arc::clone(&services.clock),
            self.request.tenant.clone(),
            self.sip_call_id.clone(),
            Some(self.request.call_id.clone()),
            self.request.external_ref.clone(),
        )
        .emit(kind);
    }

    fn next_channel(&mut self) -> String {
        self.attempt += 1;
        format!("{CHANNEL_PREFIX}{}-{}", self.request.call_id, self.attempt)
    }

    /// Where the organisation's outbound flow sends the number, for a call whose caller is `caller_number`.
    ///
    /// `for_a_bot` is whether the call is handed to one of the organisation's voice bots, the one placed call
    /// that may be sent to a WhatsApp user: the other two (a flow's own, an extension's phone then the number)
    /// have no media shape for it, and refuse it here, loudly, rather than place a leg Meta would fail.
    async fn route(&mut self, caller_number: &str, for_a_bot: bool) -> Result<Routing, Ending> {
        let services = &self.context.services;
        let now = self.now();
        // A call placed from an extension runs that extension's own outbound flow when it names one, as the
        // call its phone dials out itself would; a call placed from nothing runs the organisation's.
        let flow = match services
            .resolver
            .outbound_flow(self.tenant(), self.caller_extension.as_ref(), now)
            .await
        {
            Ok(Some(flow)) => flow,
            Ok(None) => {
                return Err(Ending::failed(
                    "the organisation has no published outbound flow, so it places no calls out",
                ));
            }
            Err(error) => {
                tracing::error!(organisation = %self.tenant(), %error, "the outbound flow could not be read to place a call");
                return Err(Ending::failed(format!(
                    "the organisation's outbound flow could not be read: {error}"
                )));
            }
        };
        self.flow_id = Some(flow.flow_id.clone());
        self.flow_name.clone_from(&flow.flow.name);
        self.version = flow.version;
        // Refused before the flow is asked, whatever the flow would do: a program placing a call to the
        // emergency services, on a line a person may then not be on, is not something any flow should be
        // able to permit.
        if let Some(plan) =
            siphon_pbx_flow::directory::Directory::number_plan(flow.directory.as_ref())
            && numbers::read(plan, &self.request.to).destination == numbers::Destination::Emergency
        {
            return Err(Ending::failed(
                "a call placed through the API may not reach the emergency services",
            ));
        }
        let (trunks, number, caller_id, ring_secs) =
            match crate::transfer_route::route_a_transfer_out(
                services.resolver.as_ref(),
                self.tenant(),
                &flow.flow,
                flow.directory.as_ref(),
                &self.request.to,
                caller_number,
                // A call placed through the API has no inbound leg.
                None,
                now,
            )
            .await
            {
                crate::transfer_route::Routed::OutThroughTrunks {
                    trunks,
                    number,
                    caller_id,
                    ring_secs,
                } => (trunks, number, caller_id, ring_secs),
                crate::transfer_route::Routed::NotPlaced { why } => {
                    return Err(Ending::failed(why));
                }
                crate::transfer_route::Routed::OutToWhatsApp {
                    business_number,
                    number,
                    ring_secs,
                } => {
                    return self
                        .route_to_whatsapp(&business_number, &number, ring_secs, for_a_bot)
                        .await;
                }
            };
        // A call placed from one of the organisation's extensions shows that extension's outbound caller ID
        // where the flow says to show the caller, exactly as the call its phone dials out itself would.
        let caller_id = crate::actor::caller_id_for_the_caller(
            caller_id,
            self.caller_extension.as_ref(),
            flow.directory.as_ref(),
        );
        let local_domain = services
            .resolver
            .sip_domain(self.tenant())
            .await
            .ok()
            .flatten();
        let mut legs = Vec::new();
        for trunk in &trunks {
            match services
                .resolver
                .trunk_route(self.tenant(), trunk.as_str(), now)
                .await
            {
                Ok(Some(route)) => match crate::actor::outbound_leg(
                    // An extension's phone is answered first and the number dialled beside it: no WhatsApp party.
                    CallerOrigin::RegisteredPhone,
                    &number,
                    route,
                    &caller_id.on_trunk(trunk),
                    caller_number,
                    local_domain.as_deref(),
                ) {
                    Ok(leg) => legs.push((trunk.clone(), leg)),
                    Err(reason) => tracing::warn!(
                        organisation = %self.tenant(),
                        trunk = trunk.as_str(),
                        reason,
                        "the outbound flow names a trunk whose calls leave from the node that owns it, \
                         and that node cannot be reached; skipping it"
                    ),
                },
                Ok(None) => tracing::warn!(
                    organisation = %self.tenant(),
                    trunk = trunk.as_str(),
                    "the outbound flow names a trunk that no longer exists; skipping it"
                ),
                Err(error) => tracing::error!(
                    organisation = %self.tenant(),
                    trunk = trunk.as_str(),
                    %error,
                    "a trunk could not be looked up to place a call"
                ),
            }
        }
        if legs.is_empty() {
            return Err(Ending::failed(
                "no trunk the organisation's outbound flow names can be reached",
            ));
        }
        self.note(format!(
            "the outbound flow sends it to {number} through {} trunk(s)",
            legs.len()
        ));
        Ok(Routing {
            legs,
            whatsapp: None,
            number,
            caller_id,
            ring_secs: u64::from(ring_secs).max(1),
        })
    }

    /// The leg to a WhatsApp user for a call the organisation's outbound flow sent there, or why there is none.
    ///
    /// Refused, with the call's context, for any placed call but one handed to a voice bot, and for a business
    /// number that is not bound with its password stored (or a deployment that takes no WhatsApp calls). The
    /// caller is the organisation's own API token and its own bot, so there is no caller to refuse as a
    /// carrier's or WhatsApp's: that refusal lives with the dial a phone places.
    async fn route_to_whatsapp(
        &mut self,
        business_number: &str,
        number: &str,
        ring_secs: u16,
        for_a_bot: bool,
    ) -> Result<Routing, Ending> {
        if !for_a_bot {
            tracing::error!(
                organisation = %self.tenant(),
                call_id = self.request.call_id,
                business_number,
                number,
                "{}",
                crate::transfer_route::WHATSAPP_NOT_HERE
            );
            return Err(Ending::failed(crate::transfer_route::WHATSAPP_NOT_HERE));
        }
        let reach = self
            .context
            .services
            .resolver
            .whatsapp_route(self.tenant(), business_number)
            .await;
        let route = match reach {
            Ok(crate::resolve::WhatsAppReach::Ready(route)) => route,
            Ok(crate::resolve::WhatsAppReach::Refused(reason)) => {
                tracing::error!(
                    organisation = %self.tenant(),
                    call_id = self.request.call_id,
                    business_number,
                    number,
                    reason,
                    "a call placed for a voice bot cannot be sent to WhatsApp"
                );
                return Err(Ending::failed(format!(
                    "the call cannot be sent to WhatsApp: {reason}"
                )));
            }
            Err(error) => {
                tracing::error!(
                    organisation = %self.tenant(),
                    call_id = self.request.call_id,
                    business_number,
                    number,
                    %error,
                    "the business number's WhatsApp account could not be read"
                );
                return Err(Ending::failed(format!(
                    "the business number's WhatsApp account could not be read: {error}"
                )));
            }
        };
        let leg = crate::whatsapp_dial::whatsapp_leg(route, business_number, number);
        self.note(format!(
            "the outbound flow sends it to {number} on WhatsApp, from {business_number}"
        ));
        Ok(Routing {
            legs: Vec::new(),
            whatsapp: Some(leg),
            number: number.to_owned(),
            // The business number is what the call presents; no other identity is written.
            caller_id: CallerId::Trunk,
            ring_secs: u64::from(ring_secs).max(1),
        })
    }

    /// Call the number and hand it to the bot once it answers.
    async fn hand_to_a_bot(
        &mut self,
        bot: &siphon_pbx_core::VoiceBotId,
        instructions: &str,
        max_secs: u16,
    ) -> Ending {
        let routing = match self.route("", true).await {
            Ok(routing) => routing,
            Err(ending) => return ending,
        };
        let services = &self.context.services;
        let reached = match services
            .resolver
            .voice_bot(self.tenant(), bot.as_str())
            .await
        {
            Ok(Some(reached)) => reached,
            Ok(None) => return Ending::failed("the voice bot is not one of the organisation's"),
            Err(error) => {
                return Ending::failed(format!(
                    "the voice bot's address could not be read: {error}"
                ));
            }
        };
        let owner = SessionOwner {
            tenant: self.tenant().clone(),
            bot: bot.clone(),
        };
        let mut last = Ending::failed("no trunk could place the call");
        // The trunks the flow named, or the one leg to WhatsApp when it sent the number there.
        let attempts: Vec<(Option<&TrunkId>, &OutboundLeg)> = routing
            .legs
            .iter()
            .map(|(trunk, leg)| (Some(trunk), leg))
            .chain(routing.whatsapp.iter().map(|leg| (None, leg)))
            .collect();
        for (trunk, leg) in attempts {
            if let Some(trunk) = trunk
                && !self.may_go_out_through(trunk).await
            {
                continue;
            }
            self.trunk = trunk.cloned();
            let context = match reached.context {
                BotContext::None => None,
                level => {
                    let facts = CallFacts {
                        request_uri: leg.uri.clone(),
                        called_number: Some(routing.number.clone()),
                        // The number was dialled out as the flow sent it; no inbound lookup matched one.
                        routed_number: None,
                        caller_number: presented_user(leg).unwrap_or_default(),
                        caller_name: String::new(),
                        caller_withheld: routing.caller_id == CallerId::Withheld,
                        asserted_number: None,
                        direction: Some(FlowDirection::Outbound),
                        web_call: None,
                    };
                    match services
                        .resolver
                        .context_sources(self.tenant(), None, self.now())
                        .await
                    {
                        Ok(sources) => call_context::build(level, &facts, sources),
                        Err(error) => {
                            return Ending::failed(format!(
                                "what the voice bot is to be told about the call could not be read: {error}"
                            ));
                        }
                    }
                }
            };
            let token = match services.voice_sessions.mint() {
                Ok(token) => token,
                Err(error) => {
                    return Ending::failed(format!("a voice session could not be opened: {error}"));
                }
            };
            let brief = SessionBrief {
                external_ref: self.request.external_ref.clone(),
                // Named once siphon-sip has placed the call and said what its Call-ID is.
                call_id: String::new(),
                instructions: instructions.to_owned(),
                options: Vec::new(),
                deadline_secs: max_secs,
                media: reached.media,
                // What the engine runs: the preset under the bot's own settings, which travel with the
                // originate (see `Placement::bot`).
                audio: siphon_pbx_core::voice_bot_audio::effective(reached.media, &reached.audio),
                context,
                kind: siphon_pbx_core::voice_sessions::SessionKind::Call,
                web_call: None,
                summary: None,
                join: None,
            };
            let reports = services.voice_sessions.open(token.clone(), &owner, brief);
            let channel = self.next_channel();
            let placement = Placement {
                channel: channel.clone(),
                target: Target::Uri(leg.uri.clone()),
                // The called party is reached through a carrier, so it takes no source hint; the bot's own
                // media setting picks the treatment, by the rule every hand-over to a bot uses.
                // Toward WhatsApp the half that faces the far end is Meta's (SDES-SRTP and Opus), which is the
                // WhatsApp bot profile's; toward a carrier it takes no source hint.
                profile: if leg.whatsapp {
                    whatsapp_voice_bot_profile_name(reached.media)
                } else {
                    voice_bot_profile_name(reached.media, false)
                },
                ws_uri: Some(reached.endpoint.for_call(token.as_str())),
                bot: Some(crate::control::BotLeg {
                    bot: owner.bot.as_str().to_owned(),
                    media: reached.media,
                    audio: reached.audio,
                    resumed: None,
                    joined: None,
                }),
                from: leg.from.clone(),
                from_display: None,
                p_asserted_identity: leg.p_asserted_identity.clone(),
                next_hop: (!leg.whatsapp).then(|| leg.next_hop.clone()),
                credentials: leg.credentials.clone(),
                headers: leg.headers.clone(),
                timeout_secs: routing.ring_secs,
                contact_host: leg.relay.as_ref().map(|relay| relay.contact_host.clone()),
                whatsapp: leg.whatsapp,
                early_offer: false,
            };
            let adoption = Adoption {
                // Named once siphon-sip has placed the call and said what its Call-ID is.
                sip_call_id: String::new(),
                tenant: self.tenant().clone(),
                number: routing.number.clone(),
                request_uri: leg.uri.clone(),
                caller_withheld: routing.caller_id == CallerId::Withheld,
                call_id: self.request.call_id.clone(),
                linked_call_id: self
                    .request
                    .requested_by
                    .linked_call_id()
                    .map(str::to_owned),
                external_ref: self.request.external_ref.clone(),
                run: AdoptedRun::Bot(AdoptedBot {
                    bot: siphon_pbx_flow::ids::VoiceBotId::from(bot.as_str()),
                    token: token.clone(),
                    reports,
                    ws_uri: placement.ws_uri.clone().unwrap_or_default(),
                    media: reached.media,
                    audio: reached.audio,
                    instructions: instructions.to_owned(),
                    max_secs,
                }),
            };
            let attempt = self
                .attempt(placement, Some(&token), adoption, &routing.number)
                .await;
            services.voice_sessions.close(&token);
            match attempt {
                Attempt::Over(ending) => return ending,
                Attempt::NextTrunk(ending) => {
                    self.release_the_trunks_but(None).await;
                    self.note(format!(
                        "trunk {} did not take the call ({}); a phone's call out would move on, and so does this",
                        trunk.map_or("whatsapp", TrunkId::as_str),
                        ending
                            .final_code
                            .map_or_else(|| "no response".to_owned(), |code| code.to_string())
                    ));
                    last = ending;
                }
            }
        }
        last
    }

    /// Call the number and run one of the organisation's flows once it answers.
    ///
    /// **The flow is read once, before anything rings, and the call is pinned to that version.** A flow
    /// published while the number rings changes nothing for this call, and the call's record names the flow and
    /// version it ran. The organisation's outbound flow still decides the trunk, the number form and the number
    /// shown, exactly as for every other call placed here: it only routes, and the named flow runs on the answer.
    ///
    /// The call is placed with no bot and on the plain anchor profile, so the far end answers into the media
    /// engine and the flow's blocks (a prompt, a recording, a voice bot) are carried out on a call that is
    /// answered and anchored, which is the state the executor is started in (`CallExecutor::start_answered`).
    async fn hand_to_a_flow(&mut self, flow: &siphon_pbx_core::FlowId) -> Ending {
        let routing = match self.route("", false).await {
            Ok(routing) => routing,
            Err(ending) => return ending,
        };
        let services = &self.context.services;
        let to_run = match services
            .resolver
            .flow_to_run(self.tenant(), flow, self.now())
            .await
        {
            Ok(Some(found)) => found,
            Ok(None) => {
                return Ending::failed(
                    "the flow to run is not a published flow of the organisation",
                );
            }
            Err(error) => {
                tracing::error!(call_id = self.request.call_id, organisation = %self.tenant(), %flow, %error, "the flow a placed call is to run could not be read");
                return Ending::failed(format!("the flow to run could not be read: {error}"));
            }
        };
        if to_run.flow.direction() != Some(FlowDirection::Outbound) {
            return Ending::failed("the flow to run does not start with the outbound block");
        }
        if let (Some(routed_by), routed_version) = (self.flow_id.take(), self.version) {
            self.note(format!(
                "routed by the outbound flow {routed_by} version {routed_version}"
            ));
        }
        // From here the record names the flow the call runs, not the one that routed it.
        self.flow_id = Some(to_run.flow_id.clone());
        self.version = to_run.version;
        self.ran_a_flow = true;
        self.note(format!(
            "runs flow {} version {}",
            to_run.flow_id, to_run.version
        ));
        let mut last = Ending::failed("no trunk could place the call");
        for (trunk, leg) in &routing.legs {
            if !self.may_go_out_through(trunk).await {
                continue;
            }
            self.trunk = Some(trunk.clone());
            let channel = self.next_channel();
            let placement = Placement {
                channel,
                target: Target::Uri(leg.uri.clone()),
                // A carrier's far end, answered plain at the engine: the flow's own blocks decide what is
                // then attached to the audio.
                profile: ANCHOR_PROFILE,
                ws_uri: None,
                bot: None,
                from: leg.from.clone(),
                from_display: None,
                p_asserted_identity: leg.p_asserted_identity.clone(),
                next_hop: (!leg.whatsapp).then(|| leg.next_hop.clone()),
                credentials: leg.credentials.clone(),
                headers: leg.headers.clone(),
                timeout_secs: routing.ring_secs,
                contact_host: leg.relay.as_ref().map(|relay| relay.contact_host.clone()),
                whatsapp: leg.whatsapp,
                early_offer: false,
            };
            let adoption = Adoption {
                // Named once siphon-sip has placed the call and said what its Call-ID is.
                sip_call_id: String::new(),
                tenant: self.tenant().clone(),
                number: routing.number.clone(),
                request_uri: leg.uri.clone(),
                caller_withheld: routing.caller_id == CallerId::Withheld,
                call_id: self.request.call_id.clone(),
                linked_call_id: self
                    .request
                    .requested_by
                    .linked_call_id()
                    .map(str::to_owned),
                external_ref: self.request.external_ref.clone(),
                run: AdoptedRun::Flow(AdoptedFlow {
                    flow_id: to_run.flow_id.clone(),
                    version: to_run.version,
                    flow: Arc::clone(&to_run.flow),
                    directory: Arc::clone(&to_run.directory),
                }),
            };
            match self
                .attempt(placement, None, adoption, &routing.number)
                .await
            {
                Attempt::Over(ending) => return ending,
                Attempt::NextTrunk(ending) => {
                    self.release_the_trunks_but(None).await;
                    self.note(format!(
                        "trunk {} did not take the call ({}); a phone's call out would move on, and so does this",
                        trunk,
                        ending
                            .final_code
                            .map_or_else(|| "no response".to_owned(), |code| code.to_string())
                    ));
                    last = ending;
                }
            }
        }
        last
    }

    /// One `originate` through one trunk, with the bot named on it, followed to its end.
    ///
    /// **Until the far end answers this follows the call itself**: the ring, a refusal, a ring that runs out, a
    /// connection that drops. Once it answers the bot holds the call and it is handed to the call's actor
    /// ([`Self::serve_with_the_actor`]), which is what every other call a bot serves is driven by.
    ///
    /// `token` is the bot's session when the engine is to dial a bot on the answer; a call that runs a flow
    /// has none, because its far end is answered and anchored and a voice block, if the flow has one, opens
    /// its own session when the flow reaches it.
    async fn attempt(
        &mut self,
        placement: Placement,
        token: Option<&SessionToken>,
        mut adoption: Adoption,
        number: &str,
    ) -> Attempt {
        let channel = placement.channel.clone();
        let target = match &placement.target {
            Target::Uri(uri) | Target::Aor(uri) => uri.clone(),
        };
        self.context.reattachments.own(&channel);
        let placed = self.context.placer.place(placement).await;
        let mut placed = match placed {
            Ok(placed) => placed,
            Err(error) => {
                self.context.reattachments.release(&channel);
                tracing::warn!(channel, %error, "the call could not be placed through this trunk");
                self.leg_tried(&channel, &target, LegOutcome::Unsent, None);
                return Attempt::NextTrunk(Ending {
                    outcome: Outcome::FlowError {
                        node: None,
                        message: format!("the call could not be placed: {error}"),
                    },
                    final_code: None,
                });
            }
        };
        self.sip_call_id.clone_from(&placed.sip_call_id);
        self.claim_leg(&placed.sip_call_id).await;
        adoption.sip_call_id.clone_from(&placed.sip_call_id);
        if let Some(token) = token {
            self.context
                .services
                .voice_sessions
                .name_call(token, &placed.sip_call_id);
        }
        let leg_started = self.now();
        let ending = loop {
            match placed.events.recv().await {
                Some(Heard::Input(CallInput::RingAnswered)) => {
                    self.answered_at = Some(self.now());
                    self.note(if token.is_some() {
                        format!("{number} answered, and the voice bot has the call")
                    } else {
                        format!("{number} answered, and the flow runs")
                    });
                    break self
                        .serve_with_the_actor(
                            placed,
                            adoption,
                            &channel,
                            &target,
                            leg_started,
                            number,
                        )
                        .await;
                }
                Some(Heard::Input(CallInput::VoiceBotAttached { sample_rate, .. })) => {
                    tracing::info!(
                        channel,
                        sample_rate,
                        "the media engine opened the voice bot's socket on a call placed through the API"
                    );
                }
                Some(Heard::Input(CallInput::VoiceBotGone { reason })) => {
                    self.note(format!("the voice bot went away: {reason}"));
                    hang_up(placed.control.as_ref(), &channel).await;
                    break Ending::failed(format!("the voice bot went away: {reason}"));
                }
                Some(Heard::Input(_)) => {}
                Some(Heard::Ended {
                    reason,
                    code,
                    initiator,
                }) => {
                    self.note_the_end(&reason, code, initiator);
                    self.context.reattachments.release(&channel);
                    if reason == MEDIA_FAILED {
                        // The far end answered and the engine could not take the call into the bot, so
                        // siphon-sip released it: the bot was unavailable, and the number did not refuse.
                        self.leg_ended(
                            &placed.sip_call_id,
                            &channel,
                            &target,
                            leg_started,
                            LegOutcome::Answered,
                            code,
                        );
                        let (noted, message) = if token.is_some() {
                            (
                                "the voice bot could not be given the call",
                                "the call was answered and the voice bot could not be reached",
                            )
                        } else {
                            (
                                "the media engine could not take the call",
                                "the call was answered and the media engine could not take it",
                            )
                        };
                        self.note(format!("{number} answered and {noted}"));
                        break Ending {
                            outcome: Outcome::FlowError {
                                node: None,
                                message: message.to_owned(),
                            },
                            final_code: code,
                        };
                    }
                    if reason == RING_TIMEOUT {
                        self.leg_ended(
                            &placed.sip_call_id,
                            &channel,
                            &target,
                            leg_started,
                            LegOutcome::Timeout,
                            code,
                        );
                        self.note(format!("{number} did not answer"));
                        // A phone's call out moves on at its ring timeout too: siphon-sip's sequential hunt
                        // maps it to 408, which is one of its reroute causes.
                        return Attempt::NextTrunk(Ending {
                            outcome: Outcome::Relayed {
                                number: number.to_owned(),
                                code: NO_ANSWER,
                            },
                            final_code: Some(NO_ANSWER),
                        });
                    }
                    self.leg_ended(
                        &placed.sip_call_id,
                        &channel,
                        &target,
                        leg_started,
                        LegOutcome::Rejected,
                        code,
                    );
                    let ending = Ending {
                        outcome: code.map_or_else(
                            || Outcome::FlowError {
                                node: None,
                                message: format!(
                                    "the call ended before it was answered ({reason})"
                                ),
                            },
                            |code| Outcome::Relayed {
                                number: number.to_owned(),
                                code,
                            },
                        ),
                        final_code: code,
                    };
                    if worth_another_trunk(code) {
                        return Attempt::NextTrunk(ending);
                    }
                    self.note(format!(
                        "{number} refused the call ({})",
                        code.map_or_else(|| reason.clone(), |code| code.to_string())
                    ));
                    break ending;
                }
                Some(Heard::Lost) | None => match self
                    .context
                    .reattachments
                    .wait(&channel, self.context.grace)
                    .await
                {
                    Some(handed_back) => {
                        self.note("the control connection dropped, and the call was handed back on the next one");
                        placed = handed_back;
                    }
                    None => {
                        self.context.reattachments.release(&channel);
                        break Ending::failed(
                            "the control connection was lost and the call was not handed back",
                        );
                    }
                },
            }
        };
        self.context.reattachments.release(&channel);
        Attempt::Over(ending)
    }

    /// A call whose far end answered and whose bot holds it, driven to its end by the call's actor.
    ///
    /// **The actor is the whole of what the bot may do to the call**: transfer it (cold, warm, by REFER), place
    /// a call back, report that it finished, chose or could not serve it, and hit the longest a conversation may
    /// run. This side only carries what siphon-sip says about the call into the actor's mailbox, follows the call
    /// to its new handle if the connection drops and it is handed back, and writes the record from what the
    /// flow did.
    async fn serve_with_the_actor(
        &mut self,
        placed: Placed,
        adoption: Adoption,
        channel: &str,
        target: &str,
        leg_started: jiff::Timestamp,
        number: &str,
    ) -> Ending {
        let Placed {
            control,
            events,
            sip_call_id,
        } = placed;
        let control = Arc::new(Reattachable::new(control));
        let (sender, mailbox) = mpsc::channel(EVENT_DEPTH);
        let pump = tokio::spawn(carry_events(
            events,
            channel.to_owned(),
            sender.clone(),
            Arc::clone(&control),
            Arc::clone(&self.context.reattachments),
            self.context.grace,
        ));
        let end = crate::actor::run_adopted(
            adoption,
            control.as_ref(),
            mailbox,
            sender,
            &self.context.services,
        )
        .await;
        // The call's own end follows a hang-up within moments; waited for, bounded, so the record holds it. A
        // call that is still up (a transfer joined the parties) has the pump's end when it ends, and is left
        // to siphon-sip until then.
        let mut pump = pump;
        match tokio::time::timeout(Duration::from_secs(10), &mut pump).await {
            Ok(Ok(noted)) => {
                for text in noted {
                    self.note(text);
                }
            }
            Ok(Err(error)) => {
                tracing::error!(channel, %error, "the task carrying a placed call's events ended abnormally");
            }
            Err(_) => pump.abort(),
        }
        self.leg_ended(
            &sip_call_id,
            channel,
            target,
            leg_started,
            LegOutcome::Answered,
            Some(200),
        );
        self.record_what_the_actor_did(end, number)
    }

    /// What the flow that served the call did, as this call's record keeps it.
    fn record_what_the_actor_did(&mut self, end: AdoptedEnd, number: &str) -> Ending {
        let AdoptedEnd {
            outcome,
            trace,
            mut legs,
            final_code,
            bot_failure,
            voice_bots,
            recording,
            recorded_parts,
            ended_by,
            hangup,
        } = end;
        self.voice_bots = voice_bots;
        self.recording = recording;
        self.recorded_parts = recorded_parts;
        self.ended_by = ended_by;
        if hangup.is_some() {
            self.hangup = hangup;
        }
        self.trace.extend(trace);
        self.legs.append(&mut legs);
        // The far end answered, whatever the conversation then came to.
        let final_code = final_code.or(Some(200));
        match (outcome, bot_failure) {
            (outcome @ Outcome::Transferred { .. }, _) => Ending {
                outcome,
                final_code,
            },
            (_, Some(reason)) if !self.ran_a_flow => Ending {
                outcome: Outcome::FlowError {
                    node: None,
                    message: format!("the voice bot could not serve the call: {reason}"),
                },
                final_code,
            },
            (outcome @ Outcome::FlowError { .. }, _) => Ending {
                outcome,
                final_code,
            },
            _ => Ending {
                outcome: Outcome::DialledOut {
                    number: number.to_owned(),
                },
                final_code,
            },
        }
    }

    /// Ring the extension, and dial the number onto it once it answers.
    async fn ring_the_extension_first(&mut self, extension: &str) -> Ending {
        let services = &self.context.services;
        self.caller_extension = Some(ExtensionId::from(extension));
        self.caller_number = extension.to_owned();
        // Routed before anything rings, so a number the flow refuses rings nobody.
        let routing = match self.route(extension, false).await {
            Ok(routing) => routing,
            Err(ending) => return ending,
        };
        // An extension bound to a Teams user is rung through Microsoft, as a ring reaches it: its registrar
        // address has no contact. The Teams user is shown the number they are about to be put through to.
        let teams = crate::resolve::teams_leg(
            services.resolver.as_ref(),
            self.tenant(),
            extension,
            &self.request.to,
            "",
            false,
        )
        .await;
        let (placement, rung_at, origin) = match teams {
            crate::resolve::TeamsLookup::Unreachable(why) => {
                return Ending::failed(format!(
                    "the extension is bound to a Microsoft Teams user who cannot be reached: {why}"
                ));
            }
            crate::resolve::TeamsLookup::Leg(leg) => {
                let channel = self.next_channel();
                let identity = leg.identity();
                let hop = leg.first_hop();
                let placement = Placement {
                    channel,
                    target: Target::Uri(hop.uri.clone()),
                    profile: TEAMS_ANCHOR_PROFILE,
                    ws_uri: None,
                    bot: None,
                    from: identity.from,
                    from_display: identity.from_display,
                    p_asserted_identity: identity.p_asserted_identity,
                    next_hop: Some(hop.next_hop.clone()),
                    credentials: None,
                    headers: identity.headers,
                    timeout_secs: EXTENSION_RING_SECS,
                    contact_host: Some(leg.contact_host().to_owned()),
                    // Direct Routing refuses an INVITE without SDP, and this leg has nobody to offer from.
                    early_offer: true,
                    whatsapp: false,
                };
                // Microsoft's media processors signal the address their media leaves, so the number is
                // dialled as for a caller that is not one of our phones: no source hint.
                (placement, hop.uri.clone(), CallerOrigin::Elsewhere)
            }
            crate::resolve::TeamsLookup::NotBound => match self.phone_placement(extension).await {
                Ok(placed) => placed,
                Err(ending) => return ending,
            },
        };
        let channel = placement.channel.clone();
        self.context.reattachments.own(&channel);
        let mut placed = match self.context.placer.place(placement).await {
            Ok(placed) => placed,
            Err(VerbError::TargetNotFound(_)) => {
                self.context.reattachments.release(&channel);
                self.note(format!("extension {extension} has no phone registered"));
                return Ending {
                    outcome: Outcome::Relayed {
                        number: extension.to_owned(),
                        code: 480,
                    },
                    final_code: Some(480),
                };
            }
            Err(error) => {
                self.context.reattachments.release(&channel);
                return Ending::failed(format!("the extension could not be rung: {error}"));
            }
        };
        self.sip_call_id.clone_from(&placed.sip_call_id);
        self.claim_leg(&placed.sip_call_id).await;
        let ending = self
            .extension_then_number(&mut placed, &channel, extension, &rung_at, &routing, origin)
            .await;
        self.context.reattachments.release(&channel);
        ending
    }

    /// The placement that rings `extension`'s own phones, at its address-of-record, with the address it is
    /// rung at and the origin the number is then dialled for.
    async fn phone_placement(
        &mut self,
        extension: &str,
    ) -> Result<(Placement, String, CallerOrigin), Ending> {
        let services = &self.context.services;
        let domain = match services.resolver.sip_domain(self.tenant()).await {
            Ok(Some(domain)) => domain,
            Ok(None) => {
                return Err(Ending::failed(
                    "the organisation has no SIP domain, so its extensions cannot be rung",
                ));
            }
            Err(error) => {
                return Err(Ending::failed(format!(
                    "the organisation's SIP domain could not be read: {error}"
                )));
            }
        };
        // Where the extension is registered decides how it is reached: this node's phones by address-of-record,
        // a phone held only by another node through that node.
        let reach = match crate::extension_reach::reach_extension(
            services.resolver.as_ref(),
            self.tenant(),
            extension,
            &domain,
            services.clock.now(),
        )
        .await
        {
            Ok(reach) => reach,
            Err(error) => {
                tracing::error!(
                    extension,
                    %error,
                    "where an extension is registered could not be read, so the call placed to it is not made"
                );
                return Err(Ending::failed(format!(
                    "the extension's registration could not be read: {error}"
                )));
            }
        };
        let approach = crate::extension_reach::Approach::of(reach);
        let channel = self.next_channel();
        // The phone is shown the number it is about to be put through to, at the organisation's own domain,
        // so its display and its call log name the party rather than this PBX.
        let shown = crate::control::PresentedCaller::at(&self.request.to, "", &domain);
        let placement = Placement {
            channel,
            profile: approach.anchor_profile(),
            target: approach.target.clone(),
            ws_uri: None,
            bot: None,
            from: shown.as_ref().map(|shown| shown.uri.clone()),
            from_display: shown.map(|_| self.request.to.clone()),
            p_asserted_identity: None,
            next_hop: approach.next_hop.clone(),
            credentials: None,
            headers: approach.headers.clone(),
            timeout_secs: EXTENSION_RING_SECS,
            contact_host: approach.contact_host.clone(),
            whatsapp: false,
            early_offer: approach.early_offer,
        };
        Ok((placement, approach.aor.clone(), approach.origin()))
    }

    /// Wait for the extension to answer, then dial the number onto it. `origin` is what the extension's leg
    /// is to the dial: one of our phones, which takes the source hint, or a Teams user, which does not.
    async fn extension_then_number(
        &mut self,
        placed: &mut Placed,
        channel: &str,
        extension: &str,
        aor: &str,
        routing: &Routing,
        origin: CallerOrigin,
    ) -> Ending {
        let number = routing.number.clone();
        let mut extension_answered = false;
        let mut number_answered = false;
        let mut dialling = false;
        // In the order the control plane named them, so the record reads in ring order.
        let mut branches: Vec<LegRecord> = Vec::new();
        let mut outside_failure: Option<Ending> = None;
        // Listed among the organisation's live calls for as long as this runs, as a call in a flow is, so it
        // can be seen and ended from the console; the guard takes it off the list on every way out.
        let mut shown = self.shown_live(extension, &number);
        let (live, mut asks) = self.context.services.live_calls.register(shown.clone());
        // The extension's phone is ringing from the moment the placement was accepted.
        self.tell(CallEventKind::CallRinging {
            extension: extension.to_owned(),
        });
        let mut ended_from_the_console: Option<String> = None;
        loop {
            let heard = tokio::select! {
                heard = placed.events.recv() => heard.unwrap_or(Heard::Lost),
                Some(ask) = asks.recv() => {
                    if let Some(by) = self.answer_a_live_request(placed.control.as_ref(), ask).await {
                        ended_from_the_console = Some(by);
                    }
                    continue;
                }
            };
            match heard {
                Heard::Input(CallInput::Branch(branch)) => {
                    let outside = dialling;
                    let started = self.now();
                    let index = match branches.iter().position(|leg| leg.leg_id == branch.leg_id) {
                        Some(index) => index,
                        None => {
                            self.claim_leg(&branch.sip_call_id).await;
                            branches.push(LegRecord {
                                leg_id: branch.leg_id.clone(),
                                sip_call_id: branch.sip_call_id.clone(),
                                target: branch.target.clone(),
                                aor: branch.aor.clone(),
                                extension_number: (!outside).then(|| extension.to_owned()),
                                started_at: started,
                                ended: None,
                                kind: siphon_pbx_core::calls::LegKind::Branch,
                                presented_caller: None,
                            });
                            branches.len() - 1
                        }
                    };
                    let entry = &mut branches[index];
                    if let Some(end) = &branch.ended
                        && entry.ended.is_none()
                    {
                        entry.ended = Some(LegEnd {
                            outcome: end.outcome,
                            code: end.code,
                            reason: end.reason.clone(),
                            at: self.now(),
                        });
                        if end.outcome == LegOutcome::Answered {
                            if outside {
                                number_answered = true;
                                // The far end of the number, which is no extension of ours.
                                self.tell(CallEventKind::CallAnswered { extension: None });
                                self.answered_at.get_or_insert(self.now());
                                let carrying = routing
                                    .legs
                                    .iter()
                                    .find(|(_, leg)| leg.uri == branch.target)
                                    .map(|(trunk, _)| trunk.clone());
                                // Every other trunk's slot is given back; when which one answered cannot be
                                // told, every slot is kept, so the count errs high and never low.
                                if let Some(carrying) = carrying {
                                    self.release_the_trunks_but(Some(&carrying)).await;
                                    self.trunk = Some(carrying);
                                }
                                self.note(format!(
                                    "{number} answered and is connected to extension {extension}"
                                ));
                                shown.answered_at = self.answered_at;
                                live.publish(shown.clone());
                            } else if !extension_answered {
                                extension_answered = true;
                                self.tell(CallEventKind::CallAnswered {
                                    extension: Some(extension.to_owned()),
                                });
                            }
                        }
                    }
                }
                Heard::Input(CallInput::RingAnswered) if !dialling => {
                    if !extension_answered {
                        self.tell(CallEventKind::CallAnswered {
                            extension: Some(extension.to_owned()),
                        });
                    }
                    extension_answered = true;
                }
                Heard::Input(
                    failure @ (CallInput::RingBusy
                    | CallInput::RingNoAnswer
                    | CallInput::RingUnavailable { .. }),
                ) if dialling => {
                    let code = match failure {
                        CallInput::RingBusy => 486,
                        CallInput::RingNoAnswer => NO_ANSWER,
                        CallInput::RingUnavailable { code } => code.unwrap_or(480),
                        _ => 480,
                    };
                    self.note(format!(
                        "{number} did not take the call ({code}); hanging up the extension"
                    ));
                    self.release_the_trunks_but(None).await;
                    outside_failure = Some(Ending {
                        outcome: Outcome::Relayed {
                            number: number.clone(),
                            code,
                        },
                        final_code: Some(code),
                    });
                    hang_up(placed.control.as_ref(), channel).await;
                }
                // The engine parted the joined pair: both legs are up with no audio, so the call is ended.
                Heard::Input(CallInput::BridgeParted {
                    reason: parted,
                    peer_sip_call_id,
                }) => {
                    tracing::error!(
                        sip_call_id = self.sip_call_id,
                        peer_sip_call_id,
                        reason = parted,
                        "the media engine parted a joined pair, which leaves both legs up with no audio; \
                         ending the call"
                    );
                    self.note(format!(
                        "the media engine parted the joined call ({parted}); hanging up"
                    ));
                    outside_failure.get_or_insert_with(|| {
                        Ending::failed(format!(
                            "the media engine parted the joined call ({parted})"
                        ))
                    });
                    hang_up(placed.control.as_ref(), channel).await;
                }
                Heard::Input(_) => {}
                Heard::Ended {
                    reason,
                    code,
                    initiator,
                } => {
                    self.note_the_end(&reason, code, initiator);
                    if let Some(by) = ended_from_the_console.take() {
                        // As a call in a flow records it: this PBX ended it, and the path says who asked.
                        self.ended_by = Some(EndedBy::Flow);
                        self.note(format!("ended by {by}"));
                    }
                    let at = self.now();
                    for leg in &mut branches {
                        if leg.ended.is_none() {
                            leg.ended = Some(LegEnd {
                                outcome: LegOutcome::Cancelled,
                                code: None,
                                reason: None,
                                at,
                            });
                        }
                    }
                    self.legs.append(&mut branches);
                    if number_answered {
                        self.note(format!("the call ended ({reason})"));
                        return Ending {
                            outcome: Outcome::DialledOut { number },
                            final_code: Some(200),
                        };
                    }
                    if let Some(failure) = outside_failure {
                        return failure;
                    }
                    if extension_answered {
                        // The extension hung up while the number was still being dialled.
                        self.note(format!(
                            "extension {extension} hung up before {number} answered"
                        ));
                        return Ending {
                            outcome: Outcome::CallerHungUp { node: None },
                            final_code: None,
                        };
                    }
                    let code = if reason == RING_TIMEOUT {
                        NO_ANSWER
                    } else {
                        code.unwrap_or(480)
                    };
                    self.note(format!(
                        "extension {extension} did not take the call ({code})"
                    ));
                    return Ending {
                        outcome: Outcome::Relayed {
                            number: extension.to_owned(),
                            code,
                        },
                        final_code: Some(code),
                    };
                }
                Heard::Lost => match self
                    .context
                    .reattachments
                    .wait(channel, self.context.grace)
                    .await
                {
                    Some(handed_back) => {
                        self.note("the control connection dropped, and the call was handed back on the next one");
                        *placed = handed_back;
                        continue;
                    }
                    None => {
                        return Ending::failed(
                            "the control connection was lost and the call was not handed back",
                        );
                    }
                },
            }
            if extension_answered && !dialling {
                dialling = true;
                // The extension took it: nothing of ours is ringing now, the number is.
                shown.ringing.clear();
                live.publish(shown.clone());
                self.note(format!(
                    "extension {extension} answered ({aor}); dialling {number}"
                ));
                let mut legs: Vec<OutboundLeg> = Vec::with_capacity(routing.legs.len());
                // Named by the first trunk dialled until the answer says which one carried it.
                self.trunk = None;
                for (trunk, leg) in &routing.legs {
                    if self.may_go_out_through(trunk).await {
                        self.trunk.get_or_insert_with(|| trunk.clone());
                        legs.push(leg.clone());
                    }
                }
                if legs.is_empty() {
                    self.note(format!(
                        "no trunk has room to dial {number}; hanging up the extension"
                    ));
                    outside_failure = Some(Ending::failed(
                        "every trunk the outbound flow names is at its limit",
                    ));
                    hang_up(placed.control.as_ref(), channel).await;
                } else if let Err(error) = placed
                    .control
                    .dial_out(
                        legs,
                        origin,
                        routing.ring_secs * 1000,
                        WhenAnswered::BridgeOntoTheCallersAnchor,
                    )
                    .await
                {
                    self.note(format!("{number} could not be dialled: {error}"));
                    outside_failure = Some(Ending::failed(format!(
                        "the number could not be dialled: {error}"
                    )));
                    hang_up(placed.control.as_ref(), channel).await;
                }
            }
        }
    }

    /// What the live calls list shows of a call placed from `extension` to `number` while its extension is
    /// rung: the extension as the caller and as the one ringing, the number as dialled, outbound.
    fn shown_live(
        &self,
        extension: &str,
        number: &str,
    ) -> siphon_pbx_core::live_call_registry::LiveCall {
        siphon_pbx_core::live_call_registry::LiveCall {
            id: self.sip_call_id.clone(),
            tenant: self.tenant().clone(),
            node: self.context.services.live_calls.node().to_string(),
            caller_number: self.caller_number.clone(),
            caller_name: String::new(),
            dialled_number: number.to_owned(),
            caller_extension: Some(extension.to_owned()),
            direction: FlowDirection::Outbound.as_str().to_owned(),
            flow_id: self.flow_id.as_ref().map(|id| id.as_str().to_owned()),
            flow_name: self.flow_name.clone(),
            flow_version: self.version,
            block: None,
            ringing: vec![extension.to_owned()],
            connected_to: None,
            started_at: self.started_at,
            answered_at: None,
            translation: siphon_pbx_core::live_call_registry::TranslationState::Off,
            // An extension rung for a placed call: no voice bot holds its audio.
            bot: None,
            call_id: None,
            steps: Vec::new(),
        }
    }

    /// Answer what the console asked of this call. An end is carried out as a call in a flow carries it out,
    /// with the same `Reason` on the BYE, and returns who asked once the hang-up was sent. A translation is
    /// refused: this driver holds no flow to put a translator on the call.
    async fn answer_a_live_request(
        &mut self,
        control: &dyn CallControl,
        ask: siphon_pbx_core::live_call_registry::LiveRequest,
    ) -> Option<String> {
        use siphon_pbx_core::live_call_registry::{
            EndReply, LiveRequest, TranslationRefusal, TranslationReply,
        };
        match ask {
            LiveRequest::End(request) => {
                let (reply, ended) = match control
                    .hangup_with_reason(crate::actor::ENDED_FROM_THE_CONSOLE)
                    .await
                {
                    Ok(()) => {
                        tracing::info!(
                            sip_call_id = self.sip_call_id,
                            by = request.by,
                            "a call placed through the API was ended from the console"
                        );
                        (EndReply::Ended, Some(request.by.clone()))
                    }
                    Err(VerbError::Gone) => (EndReply::AlreadyGone, None),
                    Err(error) => {
                        tracing::error!(
                            sip_call_id = self.sip_call_id,
                            by = request.by,
                            %error,
                            "a call placed through the API could not be ended from the console; it carries on"
                        );
                        (EndReply::Failed(error.to_string()), None)
                    }
                };
                let _ = request.reply.send(reply);
                ended
            }
            LiveRequest::Translation(request) => {
                let _ = request
                    .reply
                    .send(TranslationReply::Refused(TranslationRefusal::Failed {
                        reason:
                            "a call placed through the API to an extension cannot be translated"
                                .to_owned(),
                    }));
                None
            }
            // This driver registers none of its legs by Call-ID, so no node's transfer is routed to it; a
            // request that reached it all the same is answered with the refusal a transfer it cannot carry
            // out gets, not left waiting.
            LiveRequest::Transfer(request) => {
                tracing::warn!(
                    sip_call_id = self.sip_call_id,
                    from = %request.from,
                    "a transfer another node asked about reached a call placed through the API, which \
                     carries none out; refusing it"
                );
                let (code, reason) = crate::cluster::TRANSFER_FROM_A_HOP;
                let _ =
                    request
                        .reply
                        .send(siphon_pbx_core::transfer_relay::TransferAnswer::Declined {
                            code,
                            reason: reason.to_owned(),
                        });
                None
            }
        }
    }

    /// Keep a leg this driver placed through a trunk.
    fn leg_ended(
        &mut self,
        sip_call_id: &str,
        channel: &str,
        target: &str,
        started_at: jiff::Timestamp,
        outcome: LegOutcome,
        code: Option<u16>,
    ) {
        let at = self.now();
        self.legs.push(LegRecord {
            leg_id: channel.to_owned(),
            sip_call_id: sip_call_id.to_owned(),
            target: target.to_owned(),
            aor: None,
            extension_number: None,
            started_at,
            ended: Some(LegEnd {
                outcome,
                code,
                reason: None,
                at: at.max(started_at),
            }),
            kind: siphon_pbx_core::calls::LegKind::Branch,
            presented_caller: None,
        });
    }

    /// A trunk `originate` refused before anything went on the wire.
    fn leg_tried(&mut self, channel: &str, target: &str, outcome: LegOutcome, code: Option<u16>) {
        let now = self.now();
        self.leg_ended(channel, channel, target, now, outcome, code);
    }

    async fn record(mut self, ending: Ending) {
        let services = &self.context.services;
        let ended_at = self.now().max(self.started_at);
        match &ending.outcome {
            Outcome::FlowError { message, .. } => tracing::warn!(
                call_id = self.request.call_id,
                organisation = %self.request.tenant,
                message,
                "a call placed through the API did not go through"
            ),
            other => tracing::info!(
                call_id = self.request.call_id,
                organisation = %self.request.tenant,
                outcome = ?other,
                "a call placed through the API ended"
            ),
        }
        self.trace.push(TraceEntry {
            at: ended_at,
            node: None,
            step: Step::Finished {
                outcome: ending.outcome.clone(),
            },
        });
        let record = CallRecord {
            tenant: self.request.tenant.clone(),
            sip_call_id: self.sip_call_id.clone(),
            dialled_number: self.request.to.clone(),
            caller_number: self.caller_number.clone(),
            caller_name: String::new(),
            caller_extension: self.caller_extension.clone(),
            flow_id: self.flow_id.clone(),
            flow_version: self.version,
            started_at: self.started_at,
            ended_at,
            final_code: ending.final_code,
            outcome: ending.outcome,
            trace: std::mem::take(&mut self.trace),
            legs: std::mem::take(&mut self.legs),
            // A call this PBX places is outbound and shows its own extension's number, so nothing is
            // withheld. When it was answered, how it ended and who hung up are what siphon-sip's events
            // said, and stay null where they said nothing.
            details: CallDetails {
                answered_at: self.answered_at,
                ended_by: self.ended_by,
                hangup_sip_code: self.hangup.as_ref().and_then(|cause| cause.code),
                hangup_reason: self.hangup.as_ref().map(|cause| cause.reason.clone()),
                direction: Some(siphon_pbx_core::calls::CallDirection::Outbound),
                // A callback a voice bot asked for names the root of the call that asked.
                linked_call_id: self
                    .request
                    .requested_by
                    .linked_call_id()
                    .map(str::to_owned),
                caller_withheld: Some(false),
                voice_bots: std::mem::take(&mut self.voice_bots),
                recorded_parts: self.recorded_parts,
                ..CallDetails::default()
            },
        };
        let origination = Origination {
            id: self.request.call_id.clone(),
            token: self
                .request
                .requested_by
                .token()
                .map(|grant| grant.id.clone()),
            token_name: self.request.requested_by.name(),
            trunk: self.trunk.as_ref().map(|trunk| trunk.as_str().to_owned()),
            placed_by_operator: self.request.requested_by.is_operator(),
            external_ref: self.request.external_ref.clone(),
        };
        let recording = self.recording.take();
        match services
            .history
            .record_originated(&record, &origination)
            .await
        {
            // The audio the call's own flow recorded is stored against the row that now exists, the way a
            // call that rang in has it stored from the same step.
            Ok(call_id) => {
                self.tell(CallEventKind::CallEnded);
                if let Some(recording) = recording {
                    crate::actor::import_the_recording(
                        &call_id,
                        &record.tenant,
                        recording,
                        services,
                    )
                    .await;
                }
            }
            Err(error) => {
                self.tell(CallEventKind::CallEnded);
                tracing::error!(call_id = self.request.call_id, %error, "a call placed through the API could not be recorded");
                if recording.is_some_and(|recording| !recording.written.is_empty()) {
                    tracing::error!(
                        call_id = self.request.call_id,
                        "the call was recorded but its record could not be written, so its audio cannot be stored against it; the engine's files are left on the volume"
                    );
                }
            }
        }
    }
}

/// How one trunk's attempt ended.
enum Attempt {
    /// The call is over; this is how.
    Over(Ending),
    /// This trunk could not take it, and the next may.
    NextTrunk(Ending),
}

/// The user part of the identity a leg presents, which is the caller a bot set to be told is told of.
fn presented_user(leg: &OutboundLeg) -> Option<String> {
    let uri = leg.p_asserted_identity.as_deref()?;
    let user = uri.strip_prefix("sip:")?.split('@').next()?;
    (!user.is_empty()).then(|| user.to_owned())
}

/// Hang a placed call up, saying so when it does not go through. A call already gone is not worth a word.
async fn hang_up(control: &dyn CallControl, channel: &str) {
    match control.hangup().await {
        Ok(()) | Err(VerbError::Gone) => {}
        Err(error) => {
            tracing::warn!(channel, %error, "a call placed through the API could not be hung up")
        }
    }
}

/// Carry what siphon-sip says about a call the actor now drives into its mailbox, until the call ends.
///
/// A connection that drops is not the call's end: the call is waited for on its channel, and when it is handed
/// back the actor's control follows it to the new handle and the events carry on from there. One that is not
/// handed back within the grace ends the call for the actor as a failure, which it answers by hanging up.
async fn carry_events(
    mut events: mpsc::Receiver<Heard>,
    channel: String,
    mailbox: mpsc::Sender<CallInput>,
    control: Arc<Reattachable>,
    reattachments: Arc<Reattachments>,
    grace: Duration,
) -> Vec<&'static str> {
    let mut noted = Vec::new();
    loop {
        match events.recv().await {
            Some(Heard::Input(input)) => {
                if mailbox.send(input).await.is_err() {
                    return noted;
                }
            }
            Some(Heard::Ended {
                reason,
                code,
                initiator,
            }) => {
                let _ = mailbox
                    .send(CallInput::Ended {
                        reason,
                        code,
                        initiator,
                    })
                    .await;
                return noted;
            }
            Some(Heard::Lost) | None => match reattachments.wait(&channel, grace).await {
                Some(handed_back) => {
                    tracing::info!(
                        channel,
                        "the control connection dropped, and the call was handed back on the next one"
                    );
                    control.follow(handed_back.control);
                    events = handed_back.events;
                    noted.push(
                        "the control connection dropped, and the call was handed back on the next one",
                    );
                }
                None => {
                    tracing::error!(
                        channel,
                        "the control connection was lost and the call was not handed back"
                    );
                    let _ = mailbox
                        .send(CallInput::Ended {
                            reason:
                                "the control connection was lost and the call was not handed back"
                                    .to_owned(),
                            code: None,
                            initiator: None,
                        })
                        .await;
                    return noted;
                }
            },
        }
    }
}

#[cfg(test)]
mod tests;
mod trunk_limits;
