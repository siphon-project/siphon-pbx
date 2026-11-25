//! A placed call, driven against a fake control plane: every way one can end is recorded, and nothing it
//! opened is left behind.

use std::sync::atomic::{AtomicBool, Ordering};

use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::siphon_sip::VOICE_BOT_PROFILE;
use siphon_pbx_core::{ApiTokenId, FlowId};
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::ids::{NodeId, PortId};
use siphon_pbx_flow::model::{Block, DialOut, Edge, Flow, Node, Position, port};
use siphon_pbx_flow::numbers::{NumberForm, NumberPlan};

use super::*;
use crate::control::{ImsLeg, PresentedCaller, RecordingFuture, RingTarget, VerbFuture};
use crate::resolve::{
    ContextSourcesFuture, ImsLineFuture, OutboundFlow, OutboundFlowFuture, PeerFuture, ReachedBot,
    RegisteredAorFuture, ResolveFuture, SipDomainFuture, TrunkRoute, TrunkRouteFuture,
    VoiceBotFuture,
};

const TENANT: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_TENANT: &str = "22222222-2222-4222-8222-222222222222";
const BOT: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const FIRST_TRUNK: &str = "cccccccc-0000-4000-8000-000000000001";
const SECOND_TRUNK: &str = "cccccccc-0000-4000-8000-000000000002";
const CALL_ID: &str = "dddddddd-0000-4000-8000-000000000001";
const TOKEN: &str = "eeeeeeee-0000-4000-8000-000000000001";

fn tenant() -> TenantId {
    TenantId::new(TENANT)
}

fn grant() -> TokenGrant {
    TokenGrant {
        id: ApiTokenId::new(TOKEN),
        name: "Backend".to_owned(),
        scopes: vec![Scope::CallsOriginate],
    }
}

fn request(destination: Destination) -> Request {
    Request {
        call_id: CALL_ID.to_owned(),
        tenant: tenant(),
        to: "+15550100".to_owned(),
        destination,
        requested_by: siphon_pbx_core::originate::Requester::Token(grant()),
    }
}

fn to_the_bot() -> Request {
    request(Destination::VoiceBot {
        bot: siphon_pbx_core::VoiceBotId::new(BOT),
        instructions: "Remind them of the appointment.".to_owned(),
    })
}

fn from_extension() -> Request {
    request(Destination::Extension {
        number: "201".to_owned(),
    })
}

fn node(id: &str, block: Block) -> Node {
    Node {
        id: NodeId::from(id),
        position: Position::default(),
        label: None,
        block,
    }
}

fn edge(from: &str, to: &str) -> Edge {
    Edge {
        from: NodeId::from(from),
        port: PortId::from(port::NEXT),
        to: NodeId::from(to),
    }
}

/// The organisation's outbound flow: a call out leaves through the two trunks, presenting a fixed number.
fn outbound(trunks: &[&str]) -> Flow {
    Flow {
        name: "Calls going out".to_owned(),
        nodes: vec![
            node("start", Block::Outbound),
            node(
                "carrier",
                Block::DialOut(DialOut {
                    trunks: trunks.iter().map(|trunk| TrunkId::from(*trunk)).collect(),
                    number: NumberForm::AsDialled,
                    caller_id: CallerId::Fixed {
                        number: "+15550119".to_owned(),
                    },
                    ring_secs: 25,
                }),
            ),
        ],
        edges: vec![edge("start", "carrier")],
    }
}

fn refusing_outbound() -> Flow {
    Flow {
        name: "Nothing goes out".to_owned(),
        nodes: vec![node("start", Block::Outbound), node("stop", Block::HangUp)],
        edges: vec![edge("start", "stop")],
    }
}

fn directory() -> StaticDirectory {
    StaticDirectory::new()
        .with_trunk(FIRST_TRUNK)
        .with_trunk(SECOND_TRUNK)
        .with_extension("201", true)
        .with_number_plan(NumberPlan {
            country_code: "1".to_owned(),
            national_prefix: "1".to_owned(),
            international_prefix: "011".to_owned(),
            emergency_numbers: vec!["911".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        })
}

struct FakeResolver {
    outbound: Option<Flow>,
    bot: Option<BotContext>,
    /// The audio settings the bot changes from its preset. None unless a test says.
    bot_audio: siphon_pbx_core::voice_bot_audio::AudioSettings,
    context_asks: Mutex<Vec<TenantId>>,
    /// The extension each read of the outbound flow was made for, in order: `None` for a call placed from none.
    flow_asks: Mutex<Vec<Option<String>>>,
    /// What each organisation's bot is told of its transfer destinations, by organisation. Nothing for one
    /// that is not here.
    transfers:
        std::collections::HashMap<TenantId, siphon_pbx_core::transfer_destinations::TransferBrief>,
}

impl FakeResolver {
    fn new(outbound: Option<Flow>) -> Self {
        Self {
            outbound,
            bot: Some(BotContext::None),
            bot_audio: siphon_pbx_core::voice_bot_audio::AudioSettings::default(),
            context_asks: Mutex::new(Vec::new()),
            flow_asks: Mutex::new(Vec::new()),
            transfers: std::collections::HashMap::new(),
        }
    }
}

impl crate::resolve::LiveFlows for FakeResolver {
    fn live_flow<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _flow: &'a siphon_pbx_core::FlowId,
    ) -> crate::resolve::LiveFlowFuture<'a> {
        // A placed call's outbound flow in these tests hands the call to no other flow.
        Box::pin(async { Ok(None) })
    }
}

impl FlowResolver for FakeResolver {
    fn resolve<'a>(
        &'a self,
        _number: &'a str,
        _domain: Option<&'a str>,
        _source: crate::incoming::CallSource<'a>,
        _isc: Option<&'a crate::incoming::IscRequest>,
        _asserted_caller: Option<&'a str>,
        _now: jiff::Timestamp,
    ) -> ResolveFuture<'a> {
        Box::pin(async {
            Err(siphon_pbx_core::Error::Invalid(
                "a placed call resolves no INVITE".to_owned(),
            ))
        })
    }

    fn ims_line<'a>(&'a self, _tenant: &'a TenantId, _extension: &'a str) -> ImsLineFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    fn teams_reach<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _extension: &'a str,
    ) -> crate::resolve::TeamsReachFuture<'a> {
        // A placed call rings an extension's registered phones; it never asks how Teams reaches one.
        Box::pin(async { Ok(crate::resolve::TeamsReach::NotBound) })
    }

    fn peer<'a>(
        &'a self,
        _source: crate::incoming::CallSource<'a>,
        _now: jiff::Timestamp,
    ) -> PeerFuture<'a> {
        Box::pin(async { Ok(crate::resolve::Peer::Known) })
    }

    fn sip_domain<'a>(&'a self, _tenant: &'a TenantId) -> SipDomainFuture<'a> {
        Box::pin(async { Ok(Some("office.test".to_owned())) })
    }

    fn registered_aor<'a>(
        &'a self,
        _tenant: &'a TenantId,
        number: &'a str,
    ) -> RegisteredAorFuture<'a> {
        let aor = format!("sip:{number}@office.test:5061");
        Box::pin(async move { Ok(Some(aor)) })
    }

    fn registered_targets<'a>(
        &'a self,
        _tenant: &'a TenantId,
        number: &'a str,
        _now: jiff::Timestamp,
    ) -> crate::resolve::RegisteredTargetsFuture<'a> {
        let aor = format!("sip:{number}@office.test:5061");
        Box::pin(async move { Ok(vec![crate::control::RingTarget::Aor(aor)]) })
    }

    fn classify_hop<'a>(
        &'a self,
        _header: &'a str,
        _source: crate::incoming::CallSource<'a>,
        _now: jiff::Timestamp,
    ) -> crate::resolve::HopFuture<'a> {
        Box::pin(async move {
            Ok(crate::resolve::HopVerdict::Refused {
                reason: "a placed call is never a hop",
            })
        })
    }

    fn trunk_route<'a>(
        &'a self,
        _tenant: &'a TenantId,
        trunk: &'a str,
        _now: jiff::Timestamp,
    ) -> TrunkRouteFuture<'a> {
        let host = if trunk == FIRST_TRUNK {
            "first.carrier.test"
        } else {
            "second.carrier.test"
        };
        Box::pin(async move {
            Ok(Some(TrunkRoute {
                next_hop: format!("sip:{host}:5060;transport=udp"),
                identity: Some("account".to_owned()),
                carrier_identifies_us_by: siphon_pbx_core::trunks::Identification::PresentedNumber,
                diversion_headers: siphon_pbx_core::trunks::DiversionHeaders::Both,
                carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
                leaves_from: crate::resolve::LeavesFrom::Here,
                presented_number: None,
            }))
        })
    }

    fn outbound_flow<'a>(
        &'a self,
        _tenant: &'a TenantId,
        extension: Option<&'a ExtensionId>,
        _now: jiff::Timestamp,
    ) -> OutboundFlowFuture<'a> {
        self.flow_asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(extension.map(|extension| extension.as_str().to_owned()));
        let flow = self.outbound.clone().map(|flow| OutboundFlow {
            flow_id: FlowId::new("ffffffff-0000-4000-8000-000000000001"),
            version: 4,
            flow: Arc::new(flow),
            directory: Arc::new(directory()),
        });
        Box::pin(async move { Ok(flow) })
    }

    fn voice_bot<'a>(&'a self, tenant: &'a TenantId, bot: &'a str) -> VoiceBotFuture<'a> {
        // Only the organisation's own bot, the way the store is keyed.
        let found = (tenant.as_str() == TENANT && bot == BOT)
            .then_some(self.bot)
            .flatten()
            .map(|context| ReachedBot {
                endpoint: siphon_pbx_core::voice_bots::Endpoint::parse(
                    "wss://bot.example.com/media",
                )
                .expect("endpoint"),
                context,
                media: siphon_pbx_core::voice_bot_media::BotMedia::default(),
                audio: self.bot_audio,
            });
        Box::pin(async move { Ok(found) })
    }

    fn inbound_trunk<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _source: std::net::IpAddr,
        _now: jiff::Timestamp,
    ) -> crate::resolve::InboundTrunkFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    fn transfer_settings<'a>(
        &'a self,
        _tenant: &'a TenantId,
    ) -> crate::resolve::TransferSettingsFuture<'a> {
        Box::pin(async { Ok(Default::default()) })
    }

    fn context_sources<'a>(
        &'a self,
        tenant: &'a TenantId,
        _trunk_source: Option<std::net::IpAddr>,
        _now: jiff::Timestamp,
    ) -> ContextSourcesFuture<'a> {
        self.context_asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(tenant.clone());
        let tenant = tenant.clone();
        let transfer = self.transfers.get(&tenant).cloned().unwrap_or_default();
        Box::pin(async move {
            Ok(siphon_pbx_core::call_context::ContextSources {
                organisation: siphon_pbx_core::call_context::OrganisationContext {
                    id: tenant,
                    external_ref: None,
                    name: "Office".to_owned(),
                    time_zone: "Europe/Amsterdam".to_owned(),
                    locale: None,
                },
                dialling_plan: None,
                trunk: None,
                transfer,
            })
        })
    }
}

#[derive(Default)]
struct FakeHistory {
    records: Mutex<Vec<(CallRecord, Origination)>>,
}

impl CallHistory for FakeHistory {
    fn record_transfer<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _transfer: &'a siphon_pbx_core::audit::VoiceBotTransfer<'a>,
    ) -> crate::history::AuditFuture<'a> {
        // A placed call's flow is not given a voice bot in these tests, so nothing here asks to transfer.
        Box::pin(async { Ok(()) })
    }

    fn record_originate<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _originate: &'a siphon_pbx_core::audit::VoiceBotOriginate<'a>,
    ) -> crate::history::AuditFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn record<'a>(&'a self, _call: &'a CallRecord) -> crate::history::RecordFuture<'a> {
        Box::pin(async {
            Err(siphon_pbx_core::Error::Invalid(
                "a placed call is recorded as one".to_owned(),
            ))
        })
    }

    fn record_originated<'a>(
        &'a self,
        call: &'a CallRecord,
        origination: &'a Origination,
    ) -> crate::history::RecordFuture<'a> {
        self.records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((call.clone(), origination.clone()));
        let id = origination.id.clone();
        Box::pin(async move { Ok(id) })
    }

    fn record_siprec<'a>(
        &'a self,
        _call: &'a siphon_pbx_core::calls::SiprecCall,
    ) -> crate::history::RecordFuture<'a> {
        Box::pin(async {
            Err(siphon_pbx_core::Error::Invalid(
                "a placed call is not a recording session".to_owned(),
            ))
        })
    }

    fn store_recording_part<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _call_id: &'a str,
        _part: &'a siphon_pbx_core::call_recordings::NewPart<'a>,
    ) -> crate::history::StorePartFuture<'a> {
        Box::pin(async { Ok(0) })
    }

    fn recordings_imported<'a>(
        &'a self,
        _call_id: &'a str,
        _stored: u32,
    ) -> crate::history::ImportedFuture<'a> {
        Box::pin(async { Ok(false) })
    }

    fn append_hop_legs<'a>(
        &'a self,
        _hop_sip_call_id: &'a str,
        _legs: &'a [siphon_pbx_core::calls::LegRecord],
    ) -> crate::history::AppendFuture<'a> {
        Box::pin(async {
            Err(siphon_pbx_core::Error::Invalid(
                "a placed call appends no hop legs".to_owned(),
            ))
        })
    }

    fn claim<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _sip_call_id: &'a str,
        _at: jiff::Timestamp,
    ) -> crate::history::ClaimFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

struct FrozenClock;

impl Clock for FrozenClock {
    fn now(&self) -> jiff::Timestamp {
        "2026-10-19T10:00:00Z"
            .parse()
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
    }
}

/// One verb a placed call was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verb {
    Hangup,
    DialOut {
        uris: Vec<String>,
        caller: CallerOrigin,
        when_answered: WhenAnswered,
    },
    Other(&'static str),
}

/// What one placement does: refused outright, or placed and then saying what it says.
#[derive(Clone)]
enum Script {
    Refused(VerbError),
    Placed {
        /// Said at once.
        first: Vec<Heard>,
        /// Said once the call is hung up.
        on_hangup: Vec<Heard>,
        /// Said once a number is dialled onto the call.
        on_dial_out: Vec<Heard>,
        /// What the bot reports once the call is placed.
        report: Option<VoiceReport>,
    },
}

fn placed(first: Vec<Heard>) -> Script {
    Script::Placed {
        first,
        on_hangup: vec![ended("bye", None)],
        on_dial_out: Vec::new(),
        report: None,
    }
}

fn ended(reason: &str, code: Option<u16>) -> Heard {
    Heard::Ended {
        reason: reason.to_owned(),
        code,
    }
}

fn answered() -> Heard {
    Heard::Input(CallInput::RingAnswered)
}

fn branch(leg: &str, target: &str, outcome: Option<LegOutcome>) -> Heard {
    Heard::Input(CallInput::Branch(crate::legs::Branch {
        leg_id: leg.to_owned(),
        sip_call_id: format!("{leg}@siphon"),
        target: target.to_owned(),
        aor: None,
        ended: outcome.map(|outcome| crate::legs::BranchEnd {
            outcome,
            code: Some(if outcome == LegOutcome::Answered {
                200
            } else {
                486
            }),
            reason: None,
        }),
    }))
}

struct FakeControl {
    verbs: Arc<Mutex<Vec<Verb>>>,
    events: mpsc::Sender<Heard>,
    on_hangup: Vec<Heard>,
    on_dial_out: Vec<Heard>,
}

impl FakeControl {
    fn did(&self, verb: Verb) {
        self.verbs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(verb);
    }

    fn other(&self, name: &'static str) -> VerbFuture<'_> {
        self.did(Verb::Other(name));
        Box::pin(async { Ok(()) })
    }

    fn say(&self, heard: Vec<Heard>) {
        for heard in heard {
            let _ = self.events.try_send(heard);
        }
    }
}

impl CallControl for FakeControl {
    fn channel_id(&self) -> &str {
        "ch-originated"
    }
    fn bridge(&self, _with: String) -> VerbFuture<'_> {
        self.other("bridge")
    }
    fn record_start(
        &self,
        _path: String,
        _max_secs: u32,
        _kind: crate::control::RecordingKind,
    ) -> RecordingFuture<'_> {
        self.did(Verb::Other("record_start"));
        Box::pin(async { Ok(String::new()) })
    }
    fn record_stop(&self, _recording_id: &str) -> VerbFuture<'_> {
        self.other("record_stop")
    }
    fn answer_anchored(&self, _caller: CallerOrigin) -> VerbFuture<'_> {
        self.other("answer_anchored")
    }
    fn ring(&self) -> VerbFuture<'_> {
        self.other("ring")
    }
    fn play(&self, _path: String) -> VerbFuture<'_> {
        self.other("play")
    }
    fn play_looping(&self, _path: String) -> VerbFuture<'_> {
        self.other("play_looping")
    }
    fn stop(&self) -> VerbFuture<'_> {
        self.other("stop")
    }
    fn hangup(&self) -> VerbFuture<'_> {
        self.did(Verb::Hangup);
        self.say(self.on_hangup.clone());
        Box::pin(async { Ok(()) })
    }
    fn hangup_with_reason(&self, _reason: &'static str) -> VerbFuture<'_> {
        self.other("hangup_with_reason")
    }
    fn reject(&self, _code: u16, _phrase: &'static str) -> VerbFuture<'_> {
        self.other("reject")
    }
    fn drop_call(&self, _reason: &'static str) -> VerbFuture<'_> {
        self.other("drop")
    }
    fn dial(
        &self,
        _targets: Vec<RingTarget>,
        _timeout_ms: u64,
        _headers: Vec<(String, String)>,
        _presented: Option<PresentedCaller>,
        _when_answered: WhenAnswered,
        _caller: crate::control::CallerOrigin,
    ) -> VerbFuture<'_> {
        self.other("dial")
    }
    fn caller_through_teams(&self, _caller: crate::control::TeamsCaller) {
        // A placed call is never one that came in through Teams.
    }
    fn caller_reaches_us_at(&self, _host: String) {
        // A placed call is never another node's hop.
    }
    fn cancel_dial(&self, _reason: &'static str) -> VerbFuture<'_> {
        self.other("cancel_dial")
    }
    fn dial_out(
        &self,
        legs: Vec<OutboundLeg>,
        caller: CallerOrigin,
        _timeout_ms: u64,
        when_answered: WhenAnswered,
    ) -> VerbFuture<'_> {
        self.did(Verb::DialOut {
            uris: legs.into_iter().map(|leg| leg.uri).collect(),
            caller,
            when_answered,
        });
        self.say(self.on_dial_out.clone());
        Box::pin(async { Ok(()) })
    }
    fn answer_with_bot(
        &self,
        _caller: CallerOrigin,
        _bot: crate::control::BotLeg,
        _ws_uri: String,
    ) -> VerbFuture<'_> {
        self.other("answer_with_bot")
    }
    fn attach_bot(
        &self,
        _caller: CallerOrigin,
        _bot: crate::control::BotLeg,
        _ws_uri: String,
    ) -> VerbFuture<'_> {
        self.other("attach_bot")
    }
    fn reject_refer(&self, _code: u16, _reason: &'static str) -> VerbFuture<'_> {
        self.other("reject_refer")
    }
    fn refer(&self, _to: String) -> VerbFuture<'_> {
        self.other("refer")
    }
    fn accept_refer_to_aor(
        &self,
        _aor: String,
        _presented: Option<PresentedCaller>,
    ) -> VerbFuture<'_> {
        self.other("accept_refer_to_aor")
    }
    fn accept_refer_out(&self, _leg: OutboundLeg, _survivor: CallerOrigin) -> VerbFuture<'_> {
        self.other("accept_refer_out")
    }
    fn detach_bot(&self) -> VerbFuture<'_> {
        self.other("detach_bot")
    }
    fn attach_tee(&self, _ws_uri: String) -> VerbFuture<'_> {
        self.other("attach_tee")
    }
    fn detach_tee(&self) -> VerbFuture<'_> {
        self.other("detach_tee")
    }
    fn continue_session(&self, _onward: ImsLeg) -> VerbFuture<'_> {
        self.other("continue_session")
    }
}

/// A control plane that places each call by the next script.
struct FakePlacer {
    connected: AtomicBool,
    scripts: Mutex<Vec<Script>>,
    placements: Mutex<Vec<Placement>>,
    verbs: Arc<Mutex<Vec<Verb>>>,
    voice_sessions: Arc<siphon_pbx_core::voice_sessions::VoiceSessions>,
}

impl FakePlacer {
    fn new(
        scripts: Vec<Script>,
        voice_sessions: Arc<siphon_pbx_core::voice_sessions::VoiceSessions>,
    ) -> Self {
        Self {
            connected: AtomicBool::new(true),
            scripts: Mutex::new(scripts),
            placements: Mutex::new(Vec::new()),
            verbs: Arc::default(),
            voice_sessions,
        }
    }

    fn placements(&self) -> Vec<Placement> {
        self.placements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn verbs(&self) -> Vec<Verb> {
        self.verbs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The voice session a placement's bot address names.
fn session_of(placement: &Placement) -> Option<SessionToken> {
    let uri = placement.ws_uri.as_deref()?;
    let (_, token) = uri.split_once("session=")?;
    Some(SessionToken::new(token))
}

impl Placer for FakePlacer {
    fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    fn place(&self, placement: Placement) -> PlaceFuture<'_> {
        self.placements
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(placement.clone());
        let script = {
            let mut scripts = self.scripts.lock().unwrap_or_else(PoisonError::into_inner);
            if scripts.is_empty() {
                Script::Refused(VerbError::Connection("no script left".to_owned()))
            } else {
                scripts.remove(0)
            }
        };
        let verbs = Arc::clone(&self.verbs);
        let sessions = Arc::clone(&self.voice_sessions);
        Box::pin(async move {
            match script {
                Script::Refused(error) => Err(error),
                Script::Placed {
                    first,
                    on_hangup,
                    on_dial_out,
                    report,
                } => {
                    let (sender, events) = mpsc::channel(EVENT_DEPTH);
                    let control = FakeControl {
                        verbs,
                        events: sender,
                        on_hangup,
                        on_dial_out,
                    };
                    control.say(first);
                    if let (Some(report), Some(token)) = (report, session_of(&placement)) {
                        // The bot reports once it has the call, which is after the reply.
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                            let owner = SessionOwner {
                                tenant: tenant(),
                                bot: siphon_pbx_core::VoiceBotId::new(BOT),
                            };
                            let _ = sessions.report(&token, &owner, report);
                        });
                    }
                    Ok(Placed {
                        control: Box::new(control),
                        events,
                        sip_call_id: format!("{}@siphon", placement.channel),
                    })
                }
            }
        })
    }
}

struct Harness {
    placer: Arc<FakePlacer>,
    history: Arc<FakeHistory>,
    resolver: Arc<FakeResolver>,
    voice_sessions: Arc<siphon_pbx_core::voice_sessions::VoiceSessions>,
    reattachments: Arc<Reattachments>,
    context: Context,
}

fn harness(resolver: FakeResolver, scripts: Vec<Script>) -> Harness {
    let voice_sessions = Arc::new(siphon_pbx_core::voice_sessions::VoiceSessions::default());
    let placer = Arc::new(FakePlacer::new(scripts, Arc::clone(&voice_sessions)));
    let history = Arc::new(FakeHistory::default());
    let resolver = Arc::new(resolver);
    let reattachments = Arc::new(Reattachments::default());
    let context = Context {
        services: Facilities {
            resolver: resolver.clone(),
            history: history.clone(),
            clock: Arc::new(FrozenClock),
            voice_sessions: Arc::clone(&voice_sessions),
        },
        placer: placer.clone(),
        reattachments: Arc::clone(&reattachments),
        grace: Duration::from_millis(200),
    };
    Harness {
        placer,
        history,
        resolver,
        voice_sessions,
        reattachments,
        context,
    }
}

impl Harness {
    /// Drive one call to its end, and answer its record.
    async fn run(&self, request: Request) -> (CallRecord, Origination) {
        let limits = Limits::new(5, 100, Duration::from_secs(60));
        let permit = limits
            .admit(&request.tenant, Instant::now())
            .expect("admitted");
        tokio::time::timeout(
            Duration::from_secs(10),
            drive(request.clone(), &self.context, permit),
        )
        .await
        .expect("the call is driven to its end rather than left hanging");
        // Nothing the call opened is left behind: its place under the cap, its bot's session and its claim
        // on a channel all drain to nothing.
        assert_eq!(limits.up(&request.tenant), 0, "the permit was given back");
        assert_eq!(
            self.voice_sessions.live(),
            0,
            "the bot's session was closed"
        );
        assert_eq!(self.reattachments.live(), 0, "the channel was let go of");
        let mut records = self
            .history
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        assert_eq!(records.len(), 1, "the call is recorded once");
        records.remove(0)
    }
}

fn notes(record: &CallRecord) -> Vec<String> {
    record
        .trace
        .iter()
        .filter_map(|entry| match &entry.step {
            Step::Note { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_call_to_a_bot_leaves_through_the_outbound_flows_trunk_and_ends_when_the_bot_finishes() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    let (record, origination) = harness.run(to_the_bot()).await;
    assert_eq!(
        harness
            .resolver
            .flow_asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        vec![None],
        "a call placed from no extension is asked for none, and runs the organisation's flow"
    );

    let placements = harness.placer.placements();
    assert_eq!(placements.len(), 1, "answered on the first trunk");
    let placement = &placements[0];
    // The leg the outbound flow and the trunk built, exactly as a phone's call out would be.
    assert_eq!(
        placement.target,
        Target::Uri("sip:+15550100@first.carrier.test:5060".to_owned())
    );
    assert_eq!(
        placement.next_hop.as_deref(),
        Some("sip:first.carrier.test:5060;transport=udp")
    );
    assert_eq!(
        placement.from.as_deref(),
        Some("sip:+15550119@office.test"),
        "the flow's caller ID, never one the program chose"
    );
    assert_eq!(placement.profile, VOICE_BOT_PROFILE);
    assert!(
        placement.ws_uri.as_deref().is_some_and(
            |uri| uri.starts_with("wss://bot.example.com/media?call={call_id}&session=")
        ),
        "{placement:?}"
    );
    assert_eq!(placement.timeout_secs, 25, "the flow's own ring time");
    assert!(placement.channel.starts_with(CHANNEL_PREFIX));
    assert_eq!(
        harness.placer.verbs(),
        vec![Verb::Hangup],
        "the bot's finish hangs up"
    );

    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        }
    );
    assert_eq!(record.final_code, Some(200));
    assert_eq!(record.dialled_number, "+15550100");
    assert_eq!(record.sip_call_id, format!("{}@siphon", placement.channel));
    assert_eq!(
        record.flow_version, 4,
        "the outbound flow version that routed it"
    );
    assert_eq!(origination.id, CALL_ID);
    assert_eq!(origination.token, Some(ApiTokenId::new(TOKEN)));
    assert_eq!(origination.token_name, "Backend");
    assert_eq!(origination.trunk.as_deref(), Some(FIRST_TRUNK));
    assert_eq!(
        record
            .legs
            .iter()
            .map(|leg| leg.ended.as_ref().map(|ended| ended.outcome))
            .collect::<Vec<_>>(),
        vec![Some(LegOutcome::Answered)]
    );
    assert!(
        notes(&record).iter().any(|note| note.contains("Backend")),
        "{:?}",
        notes(&record)
    );
}

/// **A call placed to a bot carries the bot's own audio settings to the placer, and its brief says the
/// settings the engine runs**: the preset under the bot's own, since they travel with the originate.
#[tokio::test]
async fn a_call_placed_to_a_bot_hands_its_audio_settings_to_the_placer_and_briefs_them() {
    use siphon_pbx_core::voice_bot_audio::{self, AudioSettings};
    use siphon_pbx_core::voice_bot_media::BotMedia;
    let changed = AudioSettings {
        echo_cancellation: Some(false),
        ..AudioSettings::default()
    };
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK])));
    resolver.bot_audio = changed;
    let harness = harness(
        resolver,
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: None,
        }],
    );
    let context = &harness.context;
    let read = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let placement = harness.placer.placements().pop().expect("placed");
        let token = session_of(&placement).expect("a session");
        let owner = SessionOwner {
            tenant: tenant(),
            bot: siphon_pbx_core::VoiceBotId::new(BOT),
        };
        let brief = harness
            .voice_sessions
            .brief(&token, &owner)
            .expect("live while the call is");
        harness
            .voice_sessions
            .report(&token, &owner, VoiceReport::Finished)
            .expect("delivered");
        (placement, brief)
    };
    let limits = Limits::new(5, 100, Duration::from_secs(60));
    let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
    let ((), (placement, brief)) = tokio::join!(drive(to_the_bot(), context, permit), read);
    let bot = placement.bot.expect("a leg handed to a bot names it");
    assert_eq!(bot.bot, BOT);
    assert_eq!(bot.audio, changed);
    assert_eq!(
        brief.audio,
        voice_bot_audio::effective(BotMedia::default(), &changed),
        "the brief says what the engine runs: the preset under the bot's own settings"
    );
}

/// **The originate's media plan is where a bot's own settings reach the wire**: anchored on the profile with
/// exactly what the bot changes as `media_flags`, serialised by the SDK under the engine's names, and nothing
/// for a bot that changes nothing or a leg handed to no bot, so those originates are what they always were.
#[test]
fn an_originate_to_a_bot_anchors_with_exactly_the_settings_it_changes() {
    use siphon_control_client::sip::OriginateMedia;
    use siphon_pbx_core::voice_bot_audio::AudioSettings;
    use siphon_pbx_core::voice_bot_media::BotMedia;
    let placement = |audio: Option<AudioSettings>| Placement {
        channel: "pbx-originate-1".to_owned(),
        target: Target::Uri("sip:+15550100@203.0.113.10".to_owned()),
        profile: "bot_turns",
        ws_uri: Some("ws://127.0.0.1:9101/voice".to_owned()),
        bot: audio.map(|audio| crate::control::BotLeg {
            bot: BOT.to_owned(),
            media: BotMedia::BotTurns,
            audio,
        }),
        from: None,
        from_display: None,
        p_asserted_identity: None,
        next_hop: None,
        headers: Vec::new(),
        timeout_secs: 30,
        contact_host: None,
    };
    let flags_of = |media: OriginateMedia| match media {
        OriginateMedia::Anchor {
            profile,
            ws_uri,
            media_flags,
        } => {
            assert_eq!(profile.as_deref(), Some("bot_turns"));
            assert_eq!(ws_uri.as_deref(), Some("ws://127.0.0.1:9101/voice"));
            media_flags.map(|flags| flags.to_json())
        }
        other => panic!("an originate to a bot is anchored, not {other:?}"),
    };
    let changed = AudioSettings {
        echo_cancellation: Some(false),
        ws_vad_min_speech_ms: Some(100),
        ..AudioSettings::default()
    };
    assert_eq!(
        flags_of(originate_media(&placement(Some(changed))).expect("built")),
        Some(serde_json::json!({ "echo_cancellation": false, "ws_vad_min_speech_ms": 100 })),
    );
    // The positive control above is what makes these two mean something: nothing is sent, not an empty map.
    assert_eq!(
        flags_of(originate_media(&placement(Some(AudioSettings::default()))).expect("built")),
        None
    );
    assert_eq!(
        flags_of(originate_media(&placement(None)).expect("built")),
        None
    );
}

#[tokio::test]
async fn a_bot_set_to_be_told_whose_call_it_is_reads_an_outbound_call_to_the_number_dialled() {
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK])));
    resolver.bot = Some(BotContext::Full);
    let harness = harness(
        resolver,
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: None,
        }],
    );
    // Read the brief while the call is up, the way the bot does.
    let context = &harness.context;
    let read = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let placement = harness.placer.placements().pop().expect("placed");
        let token = session_of(&placement).expect("a session");
        let owner = SessionOwner {
            tenant: tenant(),
            bot: siphon_pbx_core::VoiceBotId::new(BOT),
        };
        let brief = harness
            .voice_sessions
            .brief(&token, &owner)
            .expect("live while the call is");
        // End the conversation so the call finishes.
        harness
            .voice_sessions
            .report(&token, &owner, VoiceReport::Finished)
            .expect("delivered");
        brief
    };
    let limits = Limits::new(5, 100, Duration::from_secs(60));
    let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
    let ((), brief) = tokio::join!(drive(to_the_bot(), context, permit), read);
    let brief = serde_json::to_value(&brief).expect("json");
    assert_eq!(brief["instructions"], "Remind them of the appointment.");
    assert_eq!(brief["options"], serde_json::json!([]));
    assert_eq!(
        brief["call_id"],
        "pbx-originate-dddddddd-0000-4000-8000-000000000001-1@siphon"
    );
    assert_eq!(brief["context"]["direction"], "outbound");
    assert_eq!(brief["context"]["called"]["number"], "+15550100");
    assert_eq!(brief["context"]["caller"]["number"], "+15550119");
    assert_eq!(
        harness
            .resolver
            .context_asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        vec![tenant()],
        "the context is the calling organisation's own"
    );
}

#[tokio::test]
async fn a_far_end_that_is_busy_is_recorded_as_busy_and_not_rung_again_through_another_trunk() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![placed(vec![ended("rejected", Some(486))])],
    );
    let (record, origination) = harness.run(to_the_bot()).await;
    assert_eq!(
        harness.placer.placements().len(),
        1,
        "a busy callee is not called twice"
    );
    assert_eq!(
        record.outcome,
        Outcome::Relayed {
            number: "+15550100".to_owned(),
            code: 486
        }
    );
    assert_eq!(record.final_code, Some(486));
    assert_eq!(origination.trunk.as_deref(), Some(FIRST_TRUNK));
    assert!(
        harness.placer.verbs().is_empty(),
        "nothing left up to hang up"
    );
}

#[tokio::test]
async fn a_trunk_that_cannot_take_the_call_hands_it_to_the_next() {
    // The positive control beside the busy case: the same two trunks, the first failing rather than the
    // callee refusing, and the call reaches the number through the second.
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![
            placed(vec![ended("rejected", Some(503))]),
            Script::Placed {
                first: vec![answered()],
                on_hangup: vec![ended("bye", None)],
                on_dial_out: Vec::new(),
                report: Some(VoiceReport::Finished),
            },
        ],
    );
    let (record, origination) = harness.run(to_the_bot()).await;
    let placements = harness.placer.placements();
    assert_eq!(placements.len(), 2);
    assert_eq!(
        placements[1].next_hop.as_deref(),
        Some("sip:second.carrier.test:5060;transport=udp")
    );
    assert_ne!(
        placements[0].channel, placements[1].channel,
        "a fresh originate per trunk"
    );
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        }
    );
    assert_eq!(record.legs.len(), 2, "both attempts are on the record");
}

#[tokio::test]
async fn a_trunk_the_control_plane_refuses_to_place_on_hands_it_to_the_next() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![
            Script::Refused(VerbError::Refused {
                code: "Unavailable".to_owned(),
                message: "no route".to_owned(),
            }),
            Script::Placed {
                first: vec![answered()],
                on_hangup: vec![ended("bye", None)],
                on_dial_out: Vec::new(),
                report: Some(VoiceReport::Finished),
            },
        ],
    );
    let (record, origination) = harness.run(to_the_bot()).await;
    assert_eq!(harness.placer.placements().len(), 2);
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert!(matches!(record.outcome, Outcome::DialledOut { .. }));
}

#[tokio::test]
async fn a_number_nobody_answers_is_rung_through_the_next_trunk_as_a_phones_call_out_is() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![
            placed(vec![ended(RING_TIMEOUT, Some(487))]),
            placed(vec![ended(RING_TIMEOUT, Some(487))]),
        ],
    );
    let (record, origination) = harness.run(to_the_bot()).await;
    assert_eq!(
        harness.placer.placements().len(),
        2,
        "a ring that runs out moves on, as siphon-sip's own hunt does at its ring timeout"
    );
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert_eq!(
        record.outcome,
        Outcome::Relayed {
            number: "+15550100".to_owned(),
            code: NO_ANSWER
        }
    );
    assert_eq!(
        record.legs[0].ended.as_ref().map(|ended| ended.outcome),
        Some(LegOutcome::Timeout)
    );
}

#[tokio::test]
async fn a_bot_that_cannot_serve_the_call_hangs_it_up_and_says_why() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Failed {
                reason: "no speech provider".to_owned(),
            }),
        }],
    );
    let (record, _) = harness.run(to_the_bot()).await;
    assert_eq!(harness.placer.verbs(), vec![Verb::Hangup]);
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("no speech provider")),
        "{:?}",
        record.outcome
    );
    assert_eq!(record.final_code, Some(200), "it was answered");
}

#[tokio::test]
async fn a_number_that_answers_while_the_bot_cannot_be_reached_is_recorded_as_the_bots_failure() {
    // siphon-sip ACKs and BYEs a call it answered and could not anchor, and says so in the call's end. The
    // number did not refuse anything, so the record must not say it did.
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![placed(vec![ended(MEDIA_FAILED, Some(200))])],
    );
    let (record, _) = harness.run(to_the_bot()).await;
    assert_eq!(
        harness.placer.placements().len(),
        1,
        "the number is not rung again"
    );
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("voice bot could not be reached")),
        "{:?}",
        record.outcome
    );
}

#[tokio::test]
async fn a_bot_whose_socket_goes_away_hangs_the_call_up() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![
            answered(),
            Heard::Input(CallInput::VoiceBotGone {
                reason: "the bot closed its connection".to_owned(),
            }),
        ])],
    );
    let (record, _) = harness.run(to_the_bot()).await;
    assert_eq!(harness.placer.verbs(), vec![Verb::Hangup]);
    assert!(matches!(record.outcome, Outcome::FlowError { .. }));
}

#[tokio::test]
async fn an_organisation_with_no_outbound_flow_places_nothing_and_says_so() {
    let harness = harness(FakeResolver::new(None), vec![placed(vec![answered()])]);
    let (record, origination) = harness.run(to_the_bot()).await;
    assert!(harness.placer.placements().is_empty());
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("no published outbound flow")),
        "{:?}",
        record.outcome
    );
    assert_eq!(origination.trunk, None);
    assert_eq!(record.sip_call_id, format!("{CHANNEL_PREFIX}{CALL_ID}"));
}

#[tokio::test]
async fn a_number_the_outbound_flow_refuses_is_never_placed() {
    let harness = harness(
        FakeResolver::new(Some(refusing_outbound())),
        vec![placed(vec![answered()])],
    );
    let (record, _) = harness.run(to_the_bot()).await;
    assert!(
        harness.placer.placements().is_empty(),
        "the toll gate is the flow's"
    );
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("ends the call")),
        "{:?}",
        record.outcome
    );
}

#[tokio::test]
async fn the_emergency_services_cannot_be_called_through_the_api_whatever_the_flow_allows() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![answered()])],
    );
    let (record, _) = harness
        .run(Request {
            to: "911".to_owned(),
            ..to_the_bot()
        })
        .await;
    assert!(harness.placer.placements().is_empty());
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("emergency")),
        "{:?}",
        record.outcome
    );
}

#[tokio::test]
async fn another_organisations_bot_is_not_reached_and_nothing_is_placed() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![answered()])],
    );
    let (record, _) = harness
        .run(Request {
            tenant: TenantId::new(OTHER_TENANT),
            ..to_the_bot()
        })
        .await;
    assert!(harness.placer.placements().is_empty());
    assert!(matches!(record.outcome, Outcome::FlowError { .. }));
    assert_eq!(record.tenant, TenantId::new(OTHER_TENANT));
}

#[tokio::test]
async fn an_extension_is_rung_first_and_the_number_is_dialled_onto_it_once_it_answers() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![Script::Placed {
            first: vec![
                branch("phone-1", "sip:201@192.0.2.20:5061", None),
                branch(
                    "phone-1",
                    "sip:201@192.0.2.20:5061",
                    Some(LegOutcome::Answered),
                ),
                answered(),
            ],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: vec![
                branch("carrier-1", "sip:+15550100@first.carrier.test:5060", None),
                branch(
                    "carrier-1",
                    "sip:+15550100@first.carrier.test:5060",
                    Some(LegOutcome::Answered),
                ),
                ended("bye", None),
            ],
            report: None,
        }],
    );
    let (record, origination) = harness.run(from_extension()).await;
    let placements = harness.placer.placements();
    assert_eq!(placements.len(), 1);
    assert_eq!(
        placements[0].target,
        Target::Aor("sip:201@office.test:5061".to_owned()),
        "the phone is rung at the address-of-record it registered under"
    );
    assert_eq!(placements[0].profile, PHONE_ANCHOR_PROFILE);
    assert_eq!(placements[0].ws_uri, None);
    assert_eq!(
        placements[0].from.as_deref(),
        Some("sip:+15550100@office.test"),
        "the phone is shown the number it is about to be put through to"
    );
    assert_eq!(
        harness.placer.verbs(),
        vec![Verb::DialOut {
            uris: vec![
                "sip:+15550100@first.carrier.test:5060".to_owned(),
                "sip:+15550100@second.carrier.test:5060".to_owned()
            ],
            caller: CallerOrigin::RegisteredPhone,
            when_answered: WhenAnswered::BridgeOntoTheCallersAnchor,
        }],
        "the number is dialled onto the answered phone, through every trunk the flow names"
    );
    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        }
    );
    assert_eq!(record.caller_extension, Some(ExtensionId::from("201")));
    assert_eq!(record.caller_number, "201");
    assert_eq!(
        harness
            .resolver
            .flow_asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone(),
        vec![Some("201".to_owned())],
        "the outbound flow is asked for the extension the call is placed from, so its own flow can apply"
    );
    assert_eq!(origination.trunk.as_deref(), Some(FIRST_TRUNK));
    let legs: Vec<(Option<String>, Option<LegOutcome>)> = record
        .legs
        .iter()
        .map(|leg| {
            (
                leg.extension_number.clone(),
                leg.ended.as_ref().map(|ended| ended.outcome),
            )
        })
        .collect();
    assert_eq!(
        legs,
        vec![
            (Some("201".to_owned()), Some(LegOutcome::Answered)),
            (None, Some(LegOutcome::Answered))
        ]
    );
}

#[tokio::test]
async fn an_extension_that_does_not_answer_is_never_followed_by_the_number() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![
            branch("phone-1", "sip:201@192.0.2.20:5061", None),
            ended(RING_TIMEOUT, Some(487)),
        ])],
    );
    let (record, _) = harness.run(from_extension()).await;
    assert!(harness.placer.verbs().is_empty(), "nothing is dialled");
    assert_eq!(
        record.outcome,
        Outcome::Relayed {
            number: "201".to_owned(),
            code: NO_ANSWER
        }
    );
    assert_eq!(
        record.legs[0].ended.as_ref().map(|ended| ended.outcome),
        Some(LegOutcome::Cancelled)
    );
}

#[tokio::test]
async fn an_extension_whose_number_is_busy_is_hung_up_and_the_call_recorded_busy() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: vec![Heard::Input(CallInput::RingBusy)],
            report: None,
        }],
    );
    let (record, _) = harness.run(from_extension()).await;
    assert!(matches!(
        harness.placer.verbs().as_slice(),
        [Verb::DialOut { .. }, Verb::Hangup]
    ));
    assert_eq!(
        record.outcome,
        Outcome::Relayed {
            number: "+15550100".to_owned(),
            code: 486
        }
    );
}

#[tokio::test]
async fn an_extension_with_no_phone_registered_is_recorded_unavailable() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Refused(VerbError::TargetNotFound(
            "no registered contact for sip:201@office.test".to_owned(),
        ))],
    );
    let (record, _) = harness.run(from_extension()).await;
    assert_eq!(
        record.outcome,
        Outcome::Relayed {
            number: "201".to_owned(),
            code: 480
        }
    );
}

#[tokio::test]
async fn a_call_whose_connection_drops_carries_on_when_it_is_handed_back() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![answered(), Heard::Lost])],
    );
    let reattachments = Arc::clone(&harness.reattachments);
    let verbs = Arc::new(Mutex::new(Vec::new()));
    let hand_back_verbs = Arc::clone(&verbs);
    let hand_back = async move {
        // The new connection's resync names the channel; the call is the same call, now on new verbs.
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let (sender, events) = mpsc::channel(EVENT_DEPTH);
            let channel = format!("{CHANNEL_PREFIX}{CALL_ID}-1");
            let control = FakeControl {
                verbs: Arc::clone(&hand_back_verbs),
                events: sender.clone(),
                on_hangup: vec![ended("bye", None)],
                on_dial_out: Vec::new(),
            };
            let placed = Placed {
                control: Box::new(control),
                events,
                sip_call_id: format!("{channel}@siphon"),
            };
            if reattachments.deliver(&channel, placed).is_ok() {
                // And the far end hangs up on the new connection.
                let _ = sender.send(ended("bye", None)).await;
                return true;
            }
        }
        false
    };
    let limits = Limits::new(5, 100, Duration::from_secs(60));
    let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
    let ((), handed_back) = tokio::join!(drive(to_the_bot(), &harness.context, permit), hand_back);
    assert!(handed_back, "the channel was owned while the call was up");
    let records = harness
        .history
        .records
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let (record, _) = &records[0];
    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        },
        "the far end's hang-up on the new connection ended it"
    );
    assert!(
        notes(record)
            .iter()
            .any(|note| note.contains("handed back"))
    );
    assert_eq!(harness.reattachments.live(), 0);
}

#[tokio::test]
async fn a_call_whose_connection_drops_and_is_not_handed_back_is_written_off() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![answered(), Heard::Lost])],
    );
    let (record, _) = harness.run(to_the_bot()).await;
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("not handed back")),
        "{:?}",
        record.outcome
    );
}

#[test]
fn a_channel_this_process_does_not_own_is_refused_and_one_it_does_is_kept() {
    let reattachments = Reattachments::default();
    let make = || {
        let (sender, events) = mpsc::channel(1);
        Placed {
            control: Box::new(FakeControl {
                verbs: Arc::default(),
                events: sender,
                on_hangup: Vec::new(),
                on_dial_out: Vec::new(),
            }),
            events,
            sip_call_id: "x@siphon".to_owned(),
        }
    };
    let channel = format!("{CHANNEL_PREFIX}{CALL_ID}-1");
    // A process that restarted owns nothing, so what siphon-sip hands back is not its to drive.
    assert!(reattachments.deliver(&channel, make()).is_err());
    // The positive control: the same channel, owned.
    reattachments.own(&channel);
    assert!(reattachments.deliver(&channel, make()).is_ok());
    reattachments.release(&channel);
    assert_eq!(reattachments.live(), 0);
    // And a channel this side never names is not one of its own.
    assert!(Reattachments::is_ours(&channel));
    assert!(!Reattachments::is_ours("e2e-call-1"));
}

#[tokio::test]
async fn a_call_placed_before_a_restart_is_hung_up_when_handed_back_and_one_still_driven_is_kept() {
    let harness = harness(FakeResolver::new(None), Vec::new());
    let originator = Originator {
        context: Arc::new(Context {
            services: harness.context.services.clone(),
            placer: harness.placer.clone(),
            reattachments: Arc::clone(&harness.reattachments),
            grace: Duration::from_millis(200),
        }),
        limits: Limits::new(1, 100, Duration::from_secs(60)),
        in_progress: Arc::default(),
    };
    let verbs = Arc::new(Mutex::new(Vec::new()));
    let placed = || {
        let (sender, events) = mpsc::channel(1);
        Placed {
            control: Box::new(FakeControl {
                verbs: Arc::clone(&verbs),
                events: sender,
                on_hangup: Vec::new(),
                on_dial_out: Vec::new(),
            }),
            events,
            sip_call_id: "orphan@siphon".to_owned(),
        }
    };
    let channel = format!("{CHANNEL_PREFIX}{CALL_ID}-1");
    // Nothing here owns it: this process placed it before it restarted. A call this side placed is owed a
    // hang-up, never a response.
    originator.hand_back(&channel, placed()).await;
    assert_eq!(
        *verbs.lock().unwrap_or_else(PoisonError::into_inner),
        vec![Verb::Hangup]
    );
    // The positive control: one a driver owns is handed to it and left up.
    verbs.lock().unwrap_or_else(PoisonError::into_inner).clear();
    harness.reattachments.own(&channel);
    originator.hand_back(&channel, placed()).await;
    assert!(
        verbs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    );
    harness.reattachments.release(&channel);
}

#[test]
fn a_call_moves_on_to_the_next_trunk_for_exactly_what_a_phones_call_out_moves_on_for() {
    // siphon-sip's default reroute causes, which its sequential dial — a phone's call out — hunts on.
    for code in [None, Some(408), Some(500), Some(502), Some(503), Some(504)] {
        assert!(worth_another_trunk(code), "{code:?}");
    }
    for code in [
        Some(401),
        Some(403),
        Some(404),
        Some(407),
        Some(480),
        Some(486),
        Some(487),
        Some(501),
        Some(600),
        Some(603),
    ] {
        assert!(!worth_another_trunk(code), "{code:?}");
    }
}

#[tokio::test]
async fn a_call_is_refused_while_the_control_plane_is_away_and_placed_once_it_is_back() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    let originator = Originator {
        context: Arc::new(Context {
            services: harness.context.services.clone(),
            placer: harness.placer.clone(),
            reattachments: Arc::clone(&harness.reattachments),
            grace: Duration::from_millis(200),
        }),
        limits: Limits::new(1, 100, Duration::from_secs(60)),
        in_progress: Arc::default(),
    };
    harness.placer.connected.store(false, Ordering::Relaxed);
    assert_eq!(originator.place(to_the_bot()), Err(Refusal::NotConnected));
    assert!(harness.placer.placements().is_empty());
    harness.placer.connected.store(true, Ordering::Relaxed);
    assert_eq!(originator.place(to_the_bot()), Ok(()));
    assert!(originator.in_progress(&tenant(), CALL_ID));
    assert!(
        !originator.in_progress(&TenantId::new(OTHER_TENANT), CALL_ID),
        "another organisation cannot see the call"
    );
    // What deleting an organisation asks: one of this organisation's, none of the other's.
    assert_eq!(originator.calls_in_progress(&tenant()), 1);
    assert_eq!(
        originator.calls_in_progress(&TenantId::new(OTHER_TENANT)),
        0
    );
    // At its cap of one while the call is up.
    assert!(matches!(
        originator.place(to_the_bot()),
        Err(Refusal::AtCapacity { limit: 1 })
    ));
    for _ in 0..200 {
        if originator.live() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        originator.live(),
        0,
        "the call ended and is no longer in progress"
    );
    assert!(!originator.in_progress(&tenant(), CALL_ID));
    assert_eq!(
        originator.calls_in_progress(&tenant()),
        0,
        "an ended call no longer counts"
    );
    assert_eq!(
        harness
            .history
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len(),
        1
    );
}

/// One event of a placed call, as it arrives off the rail.
fn rail_event(name: &str, payload: serde_json::Value) -> siphon_control_client::CallEvent {
    let frame = siphon_control_client::proto::EventFrame::new(
        name,
        "pbx-originate-1",
        "pbx",
        "call-1",
        "sip-call-1",
        payload,
    );
    siphon_control_client::CallEvent {
        kind: frame.sip_kind(),
        payload: frame.payload.clone(),
        frame,
    }
}

/// **Driven through the mapping the rail really uses**, because the driver's own tests above script
/// `Heard`s straight into its channel and would pass with this mapping deleted.
#[test]
fn what_a_placed_call_says_on_the_rail_reaches_its_driver() {
    let channel = "pbx-originate-1";
    assert_eq!(
        heard_of(
            &rail_event(
                "StasisEnd",
                serde_json::json!({"reason": "rejected", "code": 486, "response": "Busy Here"})
            ),
            channel
        ),
        Some(ended("rejected", Some(486))),
        "a refusal carries its final response, which is how busy is told from a ring that ran out"
    );
    assert_eq!(
        heard_of(
            &rail_event(
                "StasisEnd",
                serde_json::json!({"reason": RING_TIMEOUT, "code": 487})
            ),
            channel
        ),
        Some(ended(RING_TIMEOUT, Some(487)))
    );
    assert_eq!(
        heard_of(
            &rail_event(
                "ChannelStateChange",
                serde_json::json!({"state": "answered", "code": 200})
            ),
            channel
        ),
        Some(answered())
    );
    assert!(matches!(
        heard_of(
            &rail_event(
                "DialAnswered",
                serde_json::json!({"leg_id": "leg-1", "leg_sip_call_id": "b@siphon", "code": 200})
            ),
            channel
        ),
        Some(Heard::Input(CallInput::Branch(_)))
    ));
    assert_eq!(
        heard_of(
            &rail_event(
                "DialFailed",
                serde_json::json!({"code": 486, "timed_out": false})
            ),
            channel
        ),
        Some(Heard::Input(CallInput::RingBusy))
    );
    // The control: ringing is nothing for the driver to act on, and comes through as nothing.
    assert_eq!(
        heard_of(
            &rail_event(
                "ChannelStateChange",
                serde_json::json!({"state": "ringing", "code": 180})
            ),
            channel
        ),
        None
    );
}

/// **A call a voice bot asked for is the bot's, not a token's, and names the call that asked.** It is
/// placed as an API-placed bot call is: the same bot is handed the answered call, its brief says what the
/// asking bot said it is for, and carries the call's own organisation's destinations and nobody else's. Its
/// record has no token and says which call asked, in its trace and in the name it is filed under.
#[tokio::test]
async fn a_call_a_voice_bot_asked_for_names_the_call_that_asked_and_briefs_only_its_own_organisations_destinations()
 {
    use siphon_pbx_core::transfer_destinations::{BriefDestination, TransferBrief, TransferMode};
    let brief_of = |name: &str| TransferBrief {
        destinations: vec![BriefDestination {
            name: name.into(),
            description: format!("the {name} line"),
            modes: vec![TransferMode::Cold],
        }],
        any_number: false,
    };
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK])));
    resolver.bot = Some(BotContext::Organisation);
    resolver.transfers.insert(tenant(), brief_of("support"));
    resolver
        .transfers
        .insert(TenantId::new(OTHER_TENANT), brief_of("rival"));
    let harness = harness(
        resolver,
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: None,
        }],
    );
    let mut asked = to_the_bot();
    asked.requested_by = siphon_pbx_core::originate::Requester::VoiceBot {
        bot: siphon_pbx_core::VoiceBotId::new(BOT),
        sip_call_id: "asking-call@example.invalid".to_owned(),
    };
    let context = &harness.context;
    let read = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let placement = harness.placer.placements().pop().expect("placed");
        let token = session_of(&placement).expect("a session");
        let owner = SessionOwner {
            tenant: tenant(),
            bot: siphon_pbx_core::VoiceBotId::new(BOT),
        };
        let brief = harness
            .voice_sessions
            .brief(&token, &owner)
            .expect("live while the call is");
        harness
            .voice_sessions
            .report(&token, &owner, VoiceReport::Finished)
            .expect("delivered");
        (placement, brief)
    };
    let limits = Limits::new(5, 100, Duration::from_secs(60));
    let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
    let ((), (placement, brief)) = tokio::join!(drive(asked, context, permit), read);
    // The same bot, handed the answered call on a session of its own.
    assert_eq!(placement.bot.expect("a bot's leg").bot, BOT);
    let brief = serde_json::to_value(&brief).expect("json");
    assert_eq!(brief["instructions"], "Remind them of the appointment.");
    assert_eq!(brief["kind"], "call");
    let destinations = brief["context"]["destinations"]
        .as_array()
        .expect("the organisation's destinations");
    assert_eq!(destinations.len(), 1, "{destinations:?}");
    assert_eq!(destinations[0]["name"], "support");
    assert!(
        !brief.to_string().contains("rival"),
        "another organisation's destination reached the brief: {brief}"
    );
    let records = harness
        .history
        .records
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let [(record, origination)] = records.as_slice() else {
        panic!("one call recorded: {records:?}");
    };
    assert_eq!(origination.id, CALL_ID);
    assert_eq!(origination.token, None, "no token asked");
    assert_eq!(
        origination.token_name,
        "voice bot on call asking-call@example.invalid"
    );
    assert!(
        notes(record)
            .iter()
            .any(|note| note.contains("the voice bot on call asking-call@example.invalid asked")),
        "{:?}",
        notes(record)
    );
}

/// A call placed through the API cannot ask for another yet: it has no block to say which destinations its bot
/// may use. The request is answered refused at once, so the bot is not left holding it, and the call goes on.
#[tokio::test]
async fn a_bot_on_a_call_placed_through_the_api_is_refused_a_call_back_and_its_call_goes_on() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: None,
        }],
    );
    let context = &harness.context;
    let read = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        let placement = harness.placer.placements().pop().expect("placed");
        let token = session_of(&placement).expect("a session");
        let owner = SessionOwner {
            tenant: tenant(),
            bot: siphon_pbx_core::VoiceBotId::new(BOT),
        };
        let (reply, answer) = siphon_pbx_core::voice_sessions::OriginateReply::new();
        harness
            .voice_sessions
            .report(
                &token,
                &owner,
                VoiceReport::Originate(siphon_pbx_core::voice_sessions::OriginateRequest {
                    to: siphon_pbx_core::voice_sessions::TransferAsked::Number(
                        "+15550142".to_owned(),
                    ),
                    instructions: "Call them back.".to_owned(),
                    reply,
                }),
            )
            .expect("delivered");
        let answered = answer.await.expect("answered");
        // Still up: it is the bot's own finish that ends it.
        assert!(
            harness.placer.verbs().is_empty(),
            "{:?}",
            harness.placer.verbs()
        );
        harness
            .voice_sessions
            .report(&token, &owner, VoiceReport::Finished)
            .expect("delivered");
        answered
    };
    let limits = Limits::new(5, 100, Duration::from_secs(60));
    let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
    let ((), answered) = tokio::join!(drive(to_the_bot(), context, permit), read);
    assert!(
        matches!(
            answered,
            siphon_pbx_core::voice_sessions::OriginateAnswer::Refused {
                code: "not_yet_supported_on_placed_calls",
                ..
            }
        ),
        "{answered:?}"
    );
}
