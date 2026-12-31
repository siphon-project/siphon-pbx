//! A placed call, driven against a fake control plane: every way one can end is recorded, and nothing it
//! opened is left behind.

use crate::trunk_slots::fake::FakeTrunkSlots;
use std::sync::atomic::{AtomicBool, Ordering};

use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::siphon_sip::{PHONE_ANCHOR_PROFILE, VOICE_BOT_PROFILE};
use siphon_pbx_core::{ApiTokenId, FlowId};
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::ids::{NodeId, PortId};
use siphon_pbx_flow::model::{Block, DialOut, Edge, Flow, Node, Position, port};
use siphon_pbx_flow::numbers::{NumberForm, NumberPlan};

use super::*;
use crate::clock::Clock;
use crate::control::{
    ImsLeg, NodeLeg, PresentedCaller, RecordingFuture, RingTarget, TeamsLeg, TeeShape, VerbFuture,
};
use crate::history::CallHistory;
use crate::resolve::FlowResolver;
use crate::resolve::{
    ContextSourcesFuture, ImsLineFuture, OutboundFlow, OutboundFlowFuture, PeerFuture, ReachedBot,
    RegisteredAorFuture, ResolveFuture, SipDomainFuture, TrunkRoute, TrunkRouteFuture,
    VoiceBotFuture,
};
use siphon_pbx_core::call_events::CallEventKind;
use siphon_pbx_core::voice_sessions::VoiceReport;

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
        external_ref: None,
        requested_by: siphon_pbx_core::originate::Requester::Token(grant()),
    }
}

fn to_the_bot() -> Request {
    request(Destination::VoiceBot {
        bot: siphon_pbx_core::VoiceBotId::new(BOT),
        instructions: "Remind them of the appointment.".to_owned(),
        max_secs: siphon_pbx_core::originate::DEFAULT_CONVERSATION_SECS,
    })
}

fn to_the_bot_for(max_secs: u16) -> Request {
    request(Destination::VoiceBot {
        bot: siphon_pbx_core::VoiceBotId::new(BOT),
        instructions: "Remind them of the appointment.".to_owned(),
        max_secs,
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
                    every_outbound_trunk: false,
                    whatsapp: None,
                    to: None,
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

/// The flow a call placed with a flow runs, when a test names one.
const NAMED_FLOW: &str = "ffffffff-0000-4000-8000-0000000000aa";

struct FakeResolver {
    outbound: Option<Flow>,
    /// The flow `flow_to_run` answers with, at version 7. Nothing unless a test says.
    to_run: Option<Flow>,
    /// The flows each read of a named flow was for, in order.
    run_asks: Mutex<Vec<String>>,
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
    /// What each organisation lets a bot transfer a call to, by organisation. Nothing for one that is not here.
    settings:
        std::collections::HashMap<TenantId, siphon_pbx_core::transfer_destinations::ForATransfer>,
    /// Where every trunk's calls leave from, as this node's resolver says. [`LeavesFrom::Here`] unless a
    /// test says it is another node that registered the trunk.
    leaves_from: crate::resolve::LeavesFrom,
    /// The digest account each named trunk opens to; a trunk not here authenticates by address.
    accounts: Vec<(&'static str, siphon_pbx_core::trunks::DigestAccount)>,
    /// Trunks whose password will not open, which the resolver answers with an error.
    unopenable: Vec<&'static str>,
    /// The one extension bound to a Teams user, and how Teams reaches them. None unless a test says.
    teams: Option<(&'static str, crate::resolve::TeamsDestination)>,
    /// What the registrar answers for every extension: one phone at `sip:<number>@office.test:5061` unless a
    /// test says where the extension is.
    registered: Option<Vec<crate::control::RingTarget>>,
}

impl FakeResolver {
    /// Every extension is registered as `targets` say, on this node, another node, or both.
    fn registered_as(mut self, targets: Vec<crate::control::RingTarget>) -> Self {
        self.registered = Some(targets);
        self
    }

    /// Extension `extension` is bound to the Teams user `number`, reached through Microsoft's first proxy
    /// at the organisation's derived trunk.
    fn with_teams_user(mut self, extension: &'static str, number: &str) -> Self {
        self.teams = Some((
            extension,
            crate::resolve::TeamsDestination {
                number: number.to_owned(),
                contact_host: "office.sbc.example.test".to_owned(),
                proxies: vec![("sip.pstnhub.microsoft.com".to_owned(), 5061)],
                verify_server: false,
            },
        ));
        self
    }

    fn new(outbound: Option<Flow>) -> Self {
        Self {
            outbound,
            to_run: None,
            run_asks: Mutex::new(Vec::new()),
            bot: Some(BotContext::None),
            bot_audio: siphon_pbx_core::voice_bot_audio::AudioSettings::default(),
            context_asks: Mutex::new(Vec::new()),
            flow_asks: Mutex::new(Vec::new()),
            transfers: std::collections::HashMap::new(),
            settings: std::collections::HashMap::new(),
            leaves_from: crate::resolve::LeavesFrom::Here,
            accounts: Vec::new(),
            unopenable: Vec::new(),
            teams: None,
            registered: None,
        }
    }

    /// `flow` is the live version, 7, of the flow a call placed with a flow runs.
    fn with_the_flow_to_run(mut self, flow: Flow) -> Self {
        self.to_run = Some(flow);
        self
    }

    /// Every trunk is one another node registered, and its calls leave from that node.
    fn with_trunks_owned_by_another_node(mut self) -> Self {
        self.leaves_from = crate::resolve::LeavesFrom::Owner(crate::resolve::OwnerHop {
            node: "node-a".to_owned(),
            next_hop: "sip:198.51.100.2:5060;transport=tcp".to_owned(),
            contact_host: "198.51.100.3".to_owned(),
            signer: siphon_pbx_core::cluster_hop::TrunkHopSigner::new(
                Arc::new(siphon_pbx_core::cluster_hop::HopKey::derive(
                    &siphon_pbx_core::seal::MasterKey::new([5; 32]),
                )),
                &siphon_pbx_core::instances::NodeId::parse("node-b").expect("node"),
                TENANT,
                FIRST_TRUNK,
                1_700_000_000,
            )
            .expect("a signer"),
        });
        self
    }

    /// `tenant` lets a bot transfer a call as `settings` say.
    fn with_settings(
        mut self,
        tenant: &str,
        settings: siphon_pbx_core::transfer_destinations::ForATransfer,
    ) -> Self {
        self.settings.insert(TenantId::new(tenant), settings);
        self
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
    fn whatsapp_route<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _business_number: &'a str,
    ) -> crate::resolve::WhatsAppReachFuture<'a> {
        Box::pin(async {
            Ok(crate::resolve::WhatsAppReach::Refused(
                "this fake places no WhatsApp calls",
            ))
        })
    }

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

    fn web_call<'a>(
        &'a self,
        _token: &'a str,
        _domain: Option<&'a str>,
        _dialled: &'a str,
        _source: crate::incoming::CallSource<'a>,
        _node: &'a siphon_pbx_core::instances::NodeId,
        _instance: Option<&'a str>,
        _sip_call_id: &'a str,
        _now: jiff::Timestamp,
    ) -> crate::resolve::WebCallFuture<'a> {
        Box::pin(async {
            Err(siphon_pbx_core::Error::Invalid(
                "a placed call presents no web-call token".to_owned(),
            ))
        })
    }

    fn release_web_call<'a>(
        &'a self,
        _id: &'a str,
        _now: jiff::Timestamp,
    ) -> crate::resolve::ReleaseFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn release_refused_reattach<'a>(
        &'a self,
        _node: &'a siphon_pbx_core::instances::NodeId,
        _sip_call_id: &'a str,
        _now: jiff::Timestamp,
    ) -> crate::resolve::ReleasedCountFuture<'a> {
        Box::pin(async { Ok(0) })
    }

    fn ims_line<'a>(&'a self, _tenant: &'a TenantId, _extension: &'a str) -> ImsLineFuture<'a> {
        Box::pin(async { Ok(None) })
    }

    fn app_domain(&self) -> Option<&str> {
        None
    }

    fn teams_reach<'a>(
        &'a self,
        _tenant: &'a TenantId,
        extension: &'a str,
    ) -> crate::resolve::TeamsReachFuture<'a> {
        // Every extension rings its phones, unless a test bound one to a Teams user.
        let reach = match self.teams.as_ref() {
            Some((bound, destination)) if *bound == extension => {
                crate::resolve::TeamsReach::Reach(destination.clone())
            }
            _ => crate::resolve::TeamsReach::NotBound,
        };
        Box::pin(async move { Ok(reach) })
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
        let targets = self.registered.clone().unwrap_or_else(|| {
            vec![crate::control::RingTarget::Aor(format!(
                "sip:{number}@office.test:5061"
            ))]
        });
        Box::pin(async move { Ok(targets) })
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
        let credentials = self
            .accounts
            .iter()
            .find(|(id, _)| *id == trunk)
            .map(|(_, account)| account.clone());
        let unopenable = self.unopenable.contains(&trunk);
        Box::pin(async move {
            if unopenable {
                return Err(siphon_pbx_core::Error::Corrupt {
                    what: "trunk",
                    reason: "its password will not open".to_owned(),
                });
            }
            Ok(Some(TrunkRoute {
                credentials,
                proxy_hop: None,
                next_hop: format!("sip:{host}:5060;transport=udp"),
                identity: Some("account".to_owned()),
                carrier_identifies_us_by: siphon_pbx_core::trunks::Identification::PresentedNumber,
                diversion_headers: siphon_pbx_core::trunks::DiversionHeaders::Both,
                carrier_media: siphon_pbx_core::trunks::CarrierMedia::Plain,
                leaves_from: self.leaves_from.clone(),
                presented_number: None,
            }))
        })
    }

    fn flow_to_run<'a>(
        &'a self,
        tenant: &'a TenantId,
        flow: &'a FlowId,
        _now: jiff::Timestamp,
    ) -> OutboundFlowFuture<'a> {
        self.run_asks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(flow.as_str().to_owned());
        // Only the organisation's own flow, the way the store is keyed.
        let found = (tenant.as_str() == TENANT && flow.as_str() == NAMED_FLOW)
            .then(|| self.to_run.clone())
            .flatten()
            .map(|document| OutboundFlow {
                flow_id: flow.clone(),
                version: 7,
                flow: Arc::new(document),
                directory: Arc::new(directory().with_voice_bot(BOT)),
            });
        Box::pin(async move { Ok(found) })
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
        tenant: &'a TenantId,
    ) -> crate::resolve::TransferSettingsFuture<'a> {
        let settings = self.settings.get(tenant).cloned().unwrap_or_default();
        Box::pin(async move { Ok(settings) })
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

/// One row of the organisation's audit log a bot's transfer wrote: organisation, the call it was asked from,
/// what was asked for, how, and what came of it.
type AuditedTransfer = (TenantId, String, String, String, String, Option<String>);

/// One row a bot's request for a call wrote: organisation, the call it was asked from, what was asked for and why
/// it was refused, when it was.
type AuditedOriginate = (TenantId, String, String, Option<String>);

#[derive(Default)]
struct FakeHistory {
    records: Mutex<Vec<(CallRecord, Origination)>>,
    transfers: Mutex<Vec<AuditedTransfer>>,
    originates: Mutex<Vec<AuditedOriginate>>,
    claims: Mutex<Vec<(TenantId, String)>>,
}

impl FakeHistory {
    fn claimed(&self) -> Vec<(TenantId, String)> {
        self.claims
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl CallHistory for FakeHistory {
    fn record_transfer<'a>(
        &'a self,
        tenant: &'a TenantId,
        transfer: &'a siphon_pbx_core::audit::VoiceBotTransfer<'a>,
    ) -> crate::history::AuditFuture<'a> {
        self.transfers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((
                tenant.clone(),
                transfer.sip_call_id.to_owned(),
                transfer.to.to_owned(),
                transfer.mode.to_owned(),
                transfer.verdict.to_owned(),
                transfer.reason.map(str::to_owned),
            ));
        Box::pin(async { Ok(()) })
    }

    fn record_originate<'a>(
        &'a self,
        tenant: &'a TenantId,
        originate: &'a siphon_pbx_core::audit::VoiceBotOriginate<'a>,
    ) -> crate::history::AuditFuture<'a> {
        self.originates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((
                tenant.clone(),
                originate.sip_call_id.to_owned(),
                originate.to.to_owned(),
                originate.refused.map(str::to_owned),
            ));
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
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        _at: jiff::Timestamp,
    ) -> crate::history::ClaimFuture<'a> {
        self.claims
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((tenant.clone(), sip_call_id.to_owned()));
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
    /// A hang-up carrying this `Reason`, as an end from the console sends.
    HangupWithReason(&'static str),
    DialOut {
        uris: Vec<String>,
        caller: CallerOrigin,
        when_answered: WhenAnswered,
    },
    /// Phones rung, by address of record, beside the bot.
    Dial(Vec<String>),
    /// A REFER sent to the far end, naming this.
    Refer(String),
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
        initiator: None,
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
    /// Said once phones are rung beside the bot, or the call is bridged to another.
    on_dial: Vec<Heard>,
    /// What each REFER sent is answered with, in order; one past the end is not answered.
    on_refer: Arc<Mutex<Vec<Vec<Heard>>>>,
    /// Who each ring beside the bot showed the phones as the caller, in order.
    presented: Arc<Mutex<Vec<Option<PresentedCaller>>>>,
    /// Whether a prompt played finishes at once, as the media engine reports it.
    plays_finish: bool,
    /// The address each bot attached to the call was dialled at, in order.
    attached: Arc<Mutex<Vec<String>>>,
    /// The sessions a bot's brief is read from the moment the engine dials it, and what each said.
    voice_sessions: Arc<siphon_pbx_core::voice_sessions::VoiceSessions>,
    attached_briefs: Arc<Mutex<Vec<siphon_pbx_core::voice_sessions::SessionBrief>>>,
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
        self.did(Verb::Other("bridge"));
        // Joined to another party, which then hangs up as the call's own far end does in the other tests.
        self.say(self.on_dial.clone());
        Box::pin(async { Ok(()) })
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
    fn record_add_source(
        &self,
        _recording_id: &str,
        _source_channel: &str,
        _placement: crate::control::SourcePlacement,
    ) -> VerbFuture<'_> {
        self.other("record_add_source")
    }
    fn record_remove_source(&self, _recording_id: &str, _source_channel: &str) -> VerbFuture<'_> {
        self.other("record_remove_source")
    }
    fn answer_anchored(&self, _caller: CallerOrigin) -> VerbFuture<'_> {
        self.other("answer_anchored")
    }
    fn call_is_being_forwarded(&self) -> VerbFuture<'_> {
        self.other("call_is_being_forwarded")
    }
    fn ring(&self) -> VerbFuture<'_> {
        self.other("ring")
    }
    fn play(&self, _path: String) -> VerbFuture<'_> {
        self.did(Verb::Other("play"));
        if self.plays_finish {
            self.say(vec![Heard::Input(CallInput::PlaybackFinished)]);
        }
        Box::pin(async { Ok(()) })
    }
    fn play_looping(&self, _path: String) -> VerbFuture<'_> {
        self.other("play_looping")
    }
    fn play_tone_looping(&self, _tone: String) -> VerbFuture<'_> {
        self.other("play_tone_looping")
    }
    fn stop(&self) -> VerbFuture<'_> {
        self.other("stop")
    }
    fn hangup(&self) -> VerbFuture<'_> {
        self.did(Verb::Hangup);
        self.say(self.on_hangup.clone());
        Box::pin(async { Ok(()) })
    }
    fn hangup_with_reason(&self, reason: &'static str) -> VerbFuture<'_> {
        self.did(Verb::HangupWithReason(reason));
        self.say(self.on_hangup.clone());
        Box::pin(async { Ok(()) })
    }
    fn reject(&self, _code: u16, _phrase: &'static str) -> VerbFuture<'_> {
        self.other("reject")
    }
    fn drop_call(&self, _reason: &'static str) -> VerbFuture<'_> {
        self.other("drop")
    }
    fn dial(
        &self,
        targets: Vec<RingTarget>,
        _timeout_ms: u64,
        _headers: Vec<(String, String)>,
        presented: Option<PresentedCaller>,
        _when_answered: WhenAnswered,
        _caller: crate::control::CallerOrigin,
    ) -> VerbFuture<'_> {
        self.presented
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(presented);
        self.did(Verb::Dial(
            targets
                .into_iter()
                .map(|target| match target {
                    RingTarget::Aor(aor) => aor,
                    other => format!("{other:?}"),
                })
                .collect(),
        ));
        self.say(self.on_dial.clone());
        Box::pin(async { Ok(()) })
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
        bot: crate::control::BotLeg,
        ws_uri: String,
    ) -> VerbFuture<'_> {
        if let Some((_, token)) = ws_uri.split_once("session=") {
            let owner = SessionOwner {
                tenant: tenant(),
                bot: siphon_pbx_core::VoiceBotId::new(bot.bot.as_str()),
            };
            if let Ok(brief) = self.voice_sessions.brief(&SessionToken::new(token), &owner) {
                self.attached_briefs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(brief);
            }
        }
        self.attached
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(ws_uri);
        self.other("attach_bot")
    }
    fn take_over_party(
        &self,
        _party: siphon_pbx_core::call_join::JoinParty,
        _origin: CallerOrigin,
        _bot: crate::control::BotLeg,
        _ws_uri: String,
    ) -> VerbFuture<'_> {
        self.other("take_over_party")
    }
    fn join_bot(
        &self,
        _whisper_to: Option<siphon_pbx_core::call_join::JoinParty>,
        _origin: CallerOrigin,
        _bot: crate::control::BotLeg,
        _ws_uri: String,
    ) -> VerbFuture<'_> {
        self.other("join_bot")
    }
    fn end_join(&self) -> VerbFuture<'_> {
        self.other("end_join")
    }
    fn hold_party(
        &self,
        _party: siphon_pbx_core::call_join::JoinParty,
        _source: crate::control::HoldSource,
    ) -> VerbFuture<'_> {
        self.other("hold_party")
    }
    fn release_party(&self, _party: siphon_pbx_core::call_join::JoinParty) -> VerbFuture<'_> {
        self.other("release_party")
    }
    fn reject_refer(&self, _code: u16, _reason: &'static str) -> VerbFuture<'_> {
        self.other("reject_refer")
    }
    fn accept_refer_controller(&self, _timeout_secs: u32) -> VerbFuture<'_> {
        self.other("accept_refer_controller")
    }
    fn complete_refer(&self, _code: u16, _reason: &'static str) -> VerbFuture<'_> {
        self.other("complete_refer")
    }
    fn unbridge(&self) -> VerbFuture<'_> {
        self.other("unbridge")
    }
    fn refer(&self, to: String) -> VerbFuture<'_> {
        self.did(Verb::Refer(to));
        let answer = {
            let mut answers = self.on_refer.lock().unwrap_or_else(PoisonError::into_inner);
            if answers.is_empty() {
                Vec::new()
            } else {
                answers.remove(0)
            }
        };
        self.say(answer);
        Box::pin(async { Ok(()) })
    }
    fn accept_refer_to_aor(
        &self,
        _aor: String,
        _presented: Option<PresentedCaller>,
        _survivor: CallerOrigin,
        _browser_only: bool,
        _via: crate::control::TransferVia,
    ) -> VerbFuture<'_> {
        self.other("accept_refer_to_aor")
    }
    fn accept_refer_to_node(
        &self,
        _leg: NodeLeg,
        _presented: Option<PresentedCaller>,
        _survivor: CallerOrigin,
        _via: crate::control::TransferVia,
    ) -> VerbFuture<'_> {
        self.other("accept_refer_to_node")
    }
    fn accept_refer_out(
        &self,
        _leg: OutboundLeg,
        _survivor: CallerOrigin,
        _via: crate::control::TransferVia,
    ) -> VerbFuture<'_> {
        self.other("accept_refer_out")
    }
    fn accept_refer_to_teams(
        &self,
        _leg: TeamsLeg,
        _survivor: CallerOrigin,
        _via: crate::control::TransferVia,
    ) -> VerbFuture<'_> {
        self.other("accept_refer_to_teams")
    }
    fn accept_refer_to_report_later(&self, _timeout_secs: u32) -> VerbFuture<'_> {
        self.other("accept_refer_to_report_later")
    }
    fn complete_refer(&self, _code: u16, _reason: String) -> VerbFuture<'_> {
        self.other("complete_refer")
    }
    fn detach_bot(&self) -> VerbFuture<'_> {
        self.other("detach_bot")
    }
    fn attach_tee(&self, _stream_id: String, _ws_uri: String, _shape: TeeShape) -> VerbFuture<'_> {
        self.other("attach_tee")
    }
    fn detach_tee(&self, _stream_id: String) -> VerbFuture<'_> {
        self.other("detach_tee")
    }
    fn attach_split(&self, _ws_uri: String, _sample_rate: u32) -> VerbFuture<'_> {
        self.other("attach_split")
    }
    fn detach_split(&self) -> VerbFuture<'_> {
        self.other("detach_split")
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
    /// What a call placed from here says once phones are rung beside its bot, and once a REFER is sent.
    on_dial: Mutex<Vec<Heard>>,
    on_refer: Arc<Mutex<Vec<Vec<Heard>>>>,
    presented: Arc<Mutex<Vec<Option<PresentedCaller>>>>,
    /// Whether a prompt played on a call placed from here finishes at once.
    plays_finish: AtomicBool,
    /// The address each bot attached to a call placed from here was dialled at.
    attached: Arc<Mutex<Vec<String>>>,
    /// What the session of each bot attached to a call placed from here said to it, read as the bot reads it
    /// the moment the engine dials it.
    attached_briefs: Arc<Mutex<Vec<siphon_pbx_core::voice_sessions::SessionBrief>>>,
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
            on_dial: Mutex::new(Vec::new()),
            on_refer: Arc::default(),
            presented: Arc::default(),
            plays_finish: AtomicBool::new(false),
            attached: Arc::default(),
            attached_briefs: Arc::default(),
        }
    }

    /// The briefs read at each attach, filling as calls placed from here attach their bots.
    fn briefs_read_at_attach(
        &self,
    ) -> Arc<Mutex<Vec<siphon_pbx_core::voice_sessions::SessionBrief>>> {
        Arc::clone(&self.attached_briefs)
    }

    /// Calls placed from here say `heard` once phones are rung beside their bot.
    fn when_phones_ring(&self, heard: Vec<Heard>) {
        *self.on_dial.lock().unwrap_or_else(PoisonError::into_inner) = heard;
    }

    /// The next REFER sent on a call placed from here is answered with `heard`; each call of this is one REFER.
    fn when_referred(&self, heard: Vec<Heard>) {
        self.on_refer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(heard);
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

    /// Who each ring beside a bot on a call placed from here showed the phones as the caller.
    fn presented(&self) -> Vec<Option<PresentedCaller>> {
        self.presented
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
        let on_dial = self
            .on_dial
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let on_refer = Arc::clone(&self.on_refer);
        let presented = Arc::clone(&self.presented);
        let plays_finish = self.plays_finish.load(Ordering::Relaxed);
        let attached = Arc::clone(&self.attached);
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
                        presented,
                        verbs,
                        events: sender,
                        on_hangup,
                        on_dial_out,
                        on_dial,
                        on_refer,
                        plays_finish,
                        attached: Arc::clone(&attached),
                        voice_sessions: Arc::clone(&self.voice_sessions),
                        attached_briefs: Arc::clone(&self.attached_briefs),
                    };
                    control.say(first);
                    if let (Some(report), None) = (report.clone(), session_of(&placement)) {
                        // A call that runs a flow has no session until the flow's voice block opens one: the
                        // bot reports once it has been attached, on the session named in the address.
                        let sessions = Arc::clone(&sessions);
                        tokio::spawn(async move {
                            for _ in 0..200 {
                                tokio::time::sleep(Duration::from_millis(20)).await;
                                let dialled = attached
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .first()
                                    .cloned();
                                if let Some(address) = dialled
                                    && let Some((_, token)) = address.split_once("session=")
                                {
                                    let owner = SessionOwner {
                                        tenant: tenant(),
                                        bot: siphon_pbx_core::VoiceBotId::new(BOT),
                                    };
                                    let _ =
                                        sessions.report(&SessionToken::new(token), &owner, report);
                                    return;
                                }
                            }
                        });
                    }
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

/// What a bot's request for a call back reaches: it records what it is asked to place.
#[derive(Default)]
struct RecordingOriginator {
    placed: Mutex<Vec<Request>>,
}

impl RecordingOriginator {
    fn placed(&self) -> Vec<Request> {
        self.placed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl siphon_pbx_core::originate::Originate for RecordingOriginator {
    fn place(&self, request: Request) -> Result<(), Refusal> {
        self.placed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        Ok(())
    }

    fn in_progress(&self, _tenant: &TenantId, _call_id: &str) -> bool {
        false
    }

    fn in_progress_for_operator(&self, _tenant: &TenantId, _call_id: &str) -> bool {
        false
    }

    fn calls_in_progress(&self, _tenant: &TenantId) -> usize {
        0
    }
}

struct Harness {
    events: Arc<crate::call_events::RecordedEvents>,
    originator: Arc<RecordingOriginator>,
    placer: Arc<FakePlacer>,
    history: Arc<FakeHistory>,
    resolver: Arc<FakeResolver>,
    voice_sessions: Arc<siphon_pbx_core::voice_sessions::VoiceSessions>,
    reattachments: Arc<Reattachments>,
    trunk_slots: Arc<FakeTrunkSlots>,
    context: Context,
}

fn harness(resolver: FakeResolver, scripts: Vec<Script>) -> Harness {
    harness_with_slots(resolver, scripts, FakeTrunkSlots::default())
}

/// A harness whose trunks have the limits `trunk_slots` sets.
fn harness_with_slots(
    resolver: FakeResolver,
    scripts: Vec<Script>,
    trunk_slots: FakeTrunkSlots,
) -> Harness {
    let voice_sessions = Arc::new(siphon_pbx_core::voice_sessions::VoiceSessions::default());
    let placer = Arc::new(FakePlacer::new(scripts, Arc::clone(&voice_sessions)));
    let history = Arc::new(FakeHistory::default());
    let resolver = Arc::new(resolver);
    let reattachments = Arc::new(Reattachments::default());
    let originator = Arc::new(RecordingOriginator::default());
    let slot = Arc::new(OriginateSlot::default());
    slot.set(originator.clone());
    let trunk_slots = Arc::new(trunk_slots);
    let mut context = Context {
        services: crate::actor::tests::services_for_a_placed_call(
            resolver.clone(),
            history.clone(),
            Arc::clone(&voice_sessions),
            Arc::new(FrozenClock),
            placer.clone(),
            slot,
            Limits::new(5, 100, Duration::from_secs(60)),
        ),
        placer: placer.clone(),
        reattachments: Arc::clone(&reattachments),
        grace: Duration::from_millis(200),
    };
    context.services.trunk_slots =
        Arc::clone(&trunk_slots) as Arc<dyn crate::trunk_slots::TrunkSlots>;
    let events = Arc::new(crate::call_events::RecordedEvents::default());
    context.services.call_events = Arc::clone(&events) as Arc<dyn crate::call_events::CallEvents>;
    Harness {
        events,
        originator,
        placer,
        history,
        resolver,
        voice_sessions,
        reattachments,
        trunk_slots,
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
        assert_eq!(
            self.trunk_slots.held_total(),
            0,
            "every trunk slot the call took was given back"
        );
        assert!(
            self.context.services.live_calls.is_empty(),
            "the call was taken off the live calls list"
        );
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

/// A registrar-bound carrier accepts a call only from the address that registered, so a call placed here
/// through a trunk another node registers is handed to that node, signed, rather than sent to the carrier.
#[tokio::test]
async fn a_placed_call_through_a_trunk_another_node_registers_leaves_via_that_node() {
    let script = || Script::Placed {
        first: vec![answered()],
        on_hangup: vec![ended("bye", None)],
        on_dial_out: Vec::new(),
        report: Some(VoiceReport::Finished),
    };
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_trunks_owned_by_another_node(),
        vec![script()],
    );
    harness.run(to_the_bot()).await;
    let placements = harness.placer.placements();
    assert_eq!(placements.len(), 1);
    let placement = &placements[0];
    assert_eq!(
        placement.next_hop.as_deref(),
        Some("sip:198.51.100.2:5060;transport=tcp"),
        "the leg goes to the node that registered the trunk, not to the carrier"
    );
    assert_eq!(placement.contact_host.as_deref(), Some("198.51.100.3"));
    assert!(
        placement
            .headers
            .iter()
            .any(|(name, _)| name == siphon_pbx_core::cluster_hop::HEADER),
        "the signed hop rides the leg: {placement:?}"
    );

    // The control: the same call on the node that registered the trunk goes to the carrier, unsigned.
    let harness = self::harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![script()],
    );
    harness.run(to_the_bot()).await;
    let placements = harness.placer.placements();
    assert_eq!(
        placements[0].next_hop.as_deref(),
        Some("sip:first.carrier.test:5060;transport=udp")
    );
    assert!(placements[0].contact_host.is_none());
    assert!(
        !placements[0]
            .headers
            .iter()
            .any(|(name, _)| name == siphon_pbx_core::cluster_hop::HEADER)
    );
}

/// A placed call has no inbound leg to claim by the caller's Call-ID, but the leg it places is the
/// organisation's own traffic and is claimed as it is created: a claim reaches back only a minute, so a late
/// claim would leave the call's capture showing as no organisation's.
#[tokio::test]
async fn a_placed_call_claims_the_leg_it_places_for_its_organisation() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    let (record, _) = harness.run(to_the_bot()).await;
    let claimed = harness.history.claimed();
    assert!(
        claimed.contains(&(tenant(), record.sip_call_id.clone())),
        "the placed leg {} is claimed for the organisation: {claimed:?}",
        record.sip_call_id
    );
    // The positive control beside the negative: nothing is claimed for another organisation.
    assert!(
        claimed
            .iter()
            .all(|(claimed_for, _)| *claimed_for == tenant()),
        "only the placing organisation claims: {claimed:?}"
    );
}

/// A trunk that refuses is a leg that was placed all the same, and its capture is the organisation's.
#[tokio::test]
async fn every_leg_a_placed_call_tries_is_claimed_not_only_the_one_that_answers() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![
            Script::Placed {
                first: vec![ended("rejected", Some(503))],
                on_hangup: Vec::new(),
                on_dial_out: Vec::new(),
                report: None,
            },
            Script::Placed {
                first: vec![answered()],
                on_hangup: vec![ended("bye", None)],
                on_dial_out: Vec::new(),
                report: Some(VoiceReport::Finished),
            },
        ],
    );
    harness.run(to_the_bot()).await;
    let claimed = harness.history.claimed();
    assert_eq!(
        claimed.len(),
        2,
        "both placed legs are claimed, the refused one too: {claimed:?}"
    );
}

/// The extension path: the phone is rung by a placed leg, and the number dialled onto it is a leg of its
/// own; both are the organisation's.
#[tokio::test]
async fn the_legs_of_an_extension_first_call_are_claimed_as_they_appear() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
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
                Heard::Ended {
                    reason: "bye".to_owned(),
                    code: None,
                    initiator: Some(crate::actor::HangupParty::Callee),
                },
            ],
            report: None,
        }],
    );
    harness.run(from_extension()).await;
    let claimed: Vec<String> = harness
        .history
        .claimed()
        .into_iter()
        .map(|(_, call_id)| call_id)
        .collect();
    for expected in ["phone-1@siphon", "carrier-1@siphon"] {
        assert!(
            claimed.iter().any(|call_id| call_id == expected),
            "{expected} is claimed: {claimed:?}"
        );
    }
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
    assert!(
        record.details.answered_at.is_some(),
        "the far end answered the call the bot holds"
    );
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
        credentials: None,
        channel: "pbx-originate-1".to_owned(),
        target: Target::Uri("sip:+15550100@203.0.113.10".to_owned()),
        profile: "bot_turns",
        ws_uri: Some("ws://127.0.0.1:9101/voice".to_owned()),
        bot: audio.map(|audio| crate::control::BotLeg {
            bot: BOT.to_owned(),
            media: BotMedia::BotTurns,
            audio,
            resumed: None,
            joined: None,
        }),
        from: None,
        from_display: None,
        p_asserted_identity: None,
        next_hop: None,
        headers: Vec::new(),
        timeout_secs: 30,
        contact_host: None,
        whatsapp: false,
        early_offer: false,
    };
    let flags_of = |media: OriginateMedia| match media {
        OriginateMedia::Anchor {
            profile,
            ws_uri,
            media_flags,
            offer,
        } => {
            assert_eq!(profile.as_deref(), Some("bot_turns"));
            assert!(offer.is_none(), "a bot's originate goes out offerless");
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

/// The brief the bot reads while a call to it is up, and the origination the call is recorded with, for `request`.
async fn brief_and_origination_of(request: Request) -> (serde_json::Value, Origination) {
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
        let brief = harness
            .voice_sessions
            .brief(&token, &owner)
            .expect("live while the call is");
        harness
            .voice_sessions
            .report(&token, &owner, VoiceReport::Finished)
            .expect("delivered");
        brief
    };
    let limits = Limits::new(5, 100, Duration::from_secs(60));
    let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
    let ((), brief) = tokio::join!(drive(request, context, permit), read);
    let origination = harness
        .history
        .records
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .first()
        .expect("the call is recorded")
        .1
        .clone();
    (serde_json::to_value(&brief).expect("json"), origination)
}

#[tokio::test]
async fn a_labelled_call_tells_its_bot_and_its_record_the_label_and_an_unlabelled_one_neither() {
    // The control first: nothing labelled, nothing said, in the brief or the record.
    let (brief, origination) = brief_and_origination_of(to_the_bot()).await;
    assert!(brief.get("external_ref").is_none(), "{brief}");
    assert_eq!(origination.external_ref, None);

    let (brief, origination) = brief_and_origination_of(Request {
        external_ref: Some("order-1234".to_owned()),
        ..to_the_bot()
    })
    .await;
    assert_eq!(brief["external_ref"], "order-1234");
    // Beside the instructions, never inside them: the label is not part of what the model is told.
    assert_eq!(brief["instructions"], "Remind them of the appointment.");
    assert_eq!(origination.external_ref.as_deref(), Some("order-1234"));
}

#[tokio::test]
async fn a_placed_call_tells_its_bot_the_length_it_may_hold_the_call_for_and_defaults_to_ten_minutes()
 {
    // The control first: nobody said, so it is today's ten minutes.
    let (brief, _) = brief_and_origination_of(to_the_bot()).await;
    assert_eq!(brief["deadline_secs"], 600);
    // Beyond what a flow's voice block may be set to, which is why the placed call carries its own limit.
    let (brief, _) = brief_and_origination_of(to_the_bot_for(14_400)).await;
    assert_eq!(brief["deadline_secs"], 14_400);
}

#[tokio::test]
async fn the_length_a_placed_call_asked_for_is_where_its_conversation_is_cut() {
    // A bot that never reports is one still talking. With a limit of one second the call is cut there, and
    // its record says it was the limit, not that the bot failed to report.
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: None,
        }],
    );
    let (record, _) = harness.run(to_the_bot_for(1)).await;
    assert!(
        matches!(
            &record.outcome,
            Outcome::FlowError { message, .. }
                if message.contains("the conversation reached its 1 s limit")
                    && !message.contains("did not report")
        ),
        "{:?}",
        record.outcome
    );
    // The control: a bot that reports in time leaves no limit in the record.
    let harness = self::harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    let (record, _) = harness.run(to_the_bot_for(1)).await;
    assert!(
        !matches!(&record.outcome, Outcome::FlowError { .. }),
        "{:?}",
        record.outcome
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
    assert_eq!(record.details.hangup_sip_code, Some(486));
    assert_eq!(record.details.hangup_reason.as_deref(), Some("rejected"));
    assert_eq!(
        record.details.answered_at, None,
        "nobody answered a busy number"
    );
    assert_eq!(record.details.ended_by, None, "no BYE named a party");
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

/// A call placed from an extension bound to a Teams user rings the Teams user through Microsoft's first
/// proxy, with an early offer from the Teams anchor profile (Direct Routing refuses an INVITE without SDP)
/// and the organisation's derived trunk as the Contact host, and dials the number onto them once they
/// answer as a party that takes no source hint. Its positive control is the test below: the same call from
/// an unbound extension rings the registrar address, offerless.
#[tokio::test]
async fn a_teams_bound_extension_is_rung_through_microsoft_first_and_the_number_dialled_onto_it() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_teams_user("201", "+15550101"),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: vec![
                branch("carrier-1", "sip:+15550100@first.carrier.test:5060", None),
                branch(
                    "carrier-1",
                    "sip:+15550100@first.carrier.test:5060",
                    Some(LegOutcome::Answered),
                ),
                Heard::Ended {
                    reason: "bye".to_owned(),
                    code: None,
                    initiator: Some(crate::actor::HangupParty::Callee),
                },
            ],
            report: None,
        }],
    );
    let (record, _) = harness.run(from_extension()).await;
    let placements = harness.placer.placements();
    let [placement] = placements.as_slice() else {
        panic!("expected one placement, got {placements:?}");
    };
    assert_eq!(
        placement.target,
        Target::Uri("sip:+15550101@sip.pstnhub.microsoft.com;user=phone".to_owned())
    );
    assert_eq!(
        placement.next_hop.as_deref(),
        Some("sip:sip.pstnhub.microsoft.com:5061;transport=tls")
    );
    assert_eq!(
        placement.contact_host.as_deref(),
        Some("office.sbc.example.test")
    );
    assert_eq!(placement.profile, TEAMS_ANCHOR_PROFILE);
    assert!(placement.early_offer);
    // Shown the number they are about to be put through to, at the name Microsoft knows.
    assert_eq!(
        placement.from.as_deref(),
        Some("sip:+15550100@office.sbc.example.test")
    );
    assert_eq!(
        placement.p_asserted_identity.as_deref(),
        Some("sip:+15550100@office.sbc.example.test")
    );
    assert_eq!(
        harness.placer.verbs(),
        vec![Verb::DialOut {
            uris: vec!["sip:+15550100@first.carrier.test:5060".to_owned()],
            caller: CallerOrigin::Elsewhere,
            when_answered: WhenAnswered::BridgeOntoTheCallersAnchor,
        }],
        "the number is dialled onto the answered Teams user, who takes no source hint"
    );
    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        }
    );
}

/// The placement of the call `201` is put through to a number with, when its phones are registered as
/// `registered` says, and the verbs the control plane was then given. The phone answers at once and the number
/// is dialled onto it.
async fn an_extension_called_when_registered_as(
    registered: Vec<crate::control::RingTarget>,
) -> (Placement, Vec<Verb>) {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).registered_as(registered),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: vec![Heard::Ended {
                reason: "bye".to_owned(),
                code: None,
                initiator: Some(crate::actor::HangupParty::Callee),
            }],
            report: None,
        }],
    );
    let _ = harness.run(from_extension()).await;
    let mut placements = harness.placer.placements();
    assert_eq!(placements.len(), 1, "{placements:?}");
    (placements.remove(0), harness.placer.verbs())
}

fn a_phone_on_another_node() -> crate::control::RingTarget {
    crate::control::RingTarget::Node(crate::control::NodeLeg::new(
        "sip:201@office.test:5061",
        "node-b",
        "198.51.100.2".parse().expect("address"),
        "198.51.100.1".parse().expect("address"),
        "v1;signed".to_owned(),
    ))
}

/// **A call placed to an extension registered only on another node goes through that node.** siphon-sip
/// resolves `originate {aor}` against its own registrar, so the address of a phone held elsewhere would be
/// refused `not_found`; the leg carries the signed hop to the other node's siphon-sip as a ring does, and the
/// number is then dialled onto it as onto a node's leg. The positive controls are the same call to a phone
/// registered here, which is unchanged (an address-of-record, no hop, the desk phone's media), and to one
/// registered here and elsewhere, which stays local.
#[tokio::test]
async fn a_call_placed_to_an_extension_registered_only_on_another_node_goes_through_that_node() {
    let (remote, verbs) =
        an_extension_called_when_registered_as(vec![a_phone_on_another_node()]).await;
    assert_eq!(
        remote.target,
        Target::Uri("sip:201@office.test:5061;x-siphon-node=node-b".to_owned())
    );
    assert_eq!(
        remote.next_hop.as_deref(),
        Some("sip:198.51.100.2:5060;transport=tcp")
    );
    assert_eq!(
        remote.headers,
        vec![("X-Siphon-Cluster".to_owned(), "v1;signed".to_owned())]
    );
    assert_eq!(remote.contact_host.as_deref(), Some("198.51.100.1"));
    assert_eq!(
        remote.profile, ANCHOR_PROFILE,
        "a node's engine is a known peer: plain RTP"
    );
    assert!(
        remote.early_offer,
        "the other node anchors an offer, as it does for a ring"
    );
    assert_eq!(
        remote.from.as_deref(),
        Some("sip:+15550100@office.test"),
        "the phone on the other node is shown the number it is about to be put through to"
    );
    assert!(
        matches!(
            verbs.as_slice(),
            [Verb::DialOut {
                caller: CallerOrigin::ClusterNode,
                ..
            }]
        ),
        "the number is dialled onto a leg that faces another node's engine: {verbs:?}"
    );

    // The control: registered here, the call is what it always was.
    let (local, verbs) =
        an_extension_called_when_registered_as(vec![crate::control::RingTarget::Aor(
            "sip:201@office.test:5061".to_owned(),
        )])
        .await;
    assert_eq!(
        local.target,
        Target::Aor("sip:201@office.test:5061".to_owned())
    );
    assert_eq!(local.profile, PHONE_ANCHOR_PROFILE);
    assert!(local.next_hop.is_none() && local.headers.is_empty() && local.contact_host.is_none());
    assert!(
        local.early_offer,
        "a phone here is offered early too: an app phone refuses an INVITE without SDP"
    );
    assert!(
        matches!(
            verbs.as_slice(),
            [Verb::DialOut {
                caller: CallerOrigin::RegisteredPhone,
                ..
            }]
        ),
        "{verbs:?}"
    );

    // And a phone registered here and elsewhere is reached here, as a ring reaches it first.
    let (both, _) = an_extension_called_when_registered_as(vec![
        a_phone_on_another_node(),
        crate::control::RingTarget::Aor("sip:201@office.test:5061".to_owned()),
    ])
    .await;
    assert_eq!(
        both.target,
        Target::Aor("sip:201@office.test:5061".to_owned())
    );
    assert!(both.next_hop.is_none() && both.headers.is_empty());
}

#[test]
fn an_early_offer_placement_asks_the_engine_to_offer_and_every_other_goes_out_offerless() {
    let placement = |early_offer: bool| Placement {
        credentials: None,
        channel: "pbx-originate-1".to_owned(),
        target: Target::Uri("sip:+15550101@sip.pstnhub.microsoft.com;user=phone".to_owned()),
        profile: TEAMS_ANCHOR_PROFILE,
        ws_uri: None,
        bot: None,
        from: None,
        from_display: None,
        p_asserted_identity: None,
        next_hop: None,
        headers: Vec::new(),
        timeout_secs: 30,
        contact_host: None,
        whatsapp: false,
        early_offer,
    };
    let offer_of = |placement: &Placement| match originate_media(placement) {
        Ok(OriginateMedia::Anchor { offer, .. }) => offer,
        other => panic!("expected an anchor, got {other:?}"),
    };
    assert_eq!(
        offer_of(&placement(true)),
        Some(siphon_control_client::DialOffer::Early)
    );
    assert_eq!(offer_of(&placement(false)), None);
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
                Heard::Ended {
                    reason: "bye".to_owned(),
                    code: None,
                    initiator: Some(crate::actor::HangupParty::Callee),
                },
            ],
            report: None,
        }],
    );
    let (record, origination) = harness.run(from_extension()).await;
    assert!(
        record.details.answered_at.is_some(),
        "the number answered, which the call's branch said"
    );
    assert_eq!(
        record.details.ended_by,
        Some(siphon_pbx_core::calls::EndedBy::BridgedParty),
        "siphon-sip named the callee as the BYE's sender"
    );
    assert_eq!(record.details.hangup_reason.as_deref(), Some("bye"));
    assert_eq!(record.details.hangup_sip_code, None);
    let placements = harness.placer.placements();
    assert_eq!(placements.len(), 1);
    assert_eq!(
        placements[0].target,
        Target::Aor("sip:201@office.test:5061".to_owned()),
        "the phone is rung at the address-of-record it registered under"
    );
    assert_eq!(placements[0].profile, PHONE_ANCHOR_PROFILE);
    assert_eq!(placements[0].ws_uri, None);
    assert!(
        placements[0].early_offer,
        "a phone on this node is offered early, as one through another node is"
    );
    assert_eq!(placements[0].contact_host, None);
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
                plays_finish: false,
                attached: Arc::default(),
                voice_sessions: Arc::default(),
                attached_briefs: Arc::default(),
                presented: Arc::default(),
                verbs: Arc::clone(&hand_back_verbs),
                events: sender.clone(),
                on_hangup: vec![ended("bye", None)],
                on_dial_out: Vec::new(),
                on_dial: Vec::new(),
                on_refer: Arc::default(),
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
                plays_finish: false,
                attached: Arc::default(),
                voice_sessions: Arc::default(),
                attached_briefs: Arc::default(),
                presented: Arc::default(),
                verbs: Arc::default(),
                events: sender,
                on_hangup: Vec::new(),
                on_dial_out: Vec::new(),
                on_dial: Vec::new(),
                on_refer: Arc::default(),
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
                plays_finish: false,
                attached: Arc::default(),
                voice_sessions: Arc::default(),
                attached_briefs: Arc::default(),
                presented: Arc::default(),
                verbs: Arc::clone(&verbs),
                events: sender,
                on_hangup: Vec::new(),
                on_dial_out: Vec::new(),
                on_dial: Vec::new(),
                on_refer: Arc::default(),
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
                "StasisEnd",
                serde_json::json!({"reason": "bye", "initiator": "callee"})
            ),
            channel
        ),
        Some(Heard::Ended {
            reason: "bye".to_owned(),
            code: None,
            initiator: Some(crate::actor::HangupParty::Callee),
        }),
        "the party whose BYE ended a placed call reaches its driver"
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
        linked_call_id: Some("00000000-0000-4000-8000-0000000000a1".to_owned()),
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
    // The callback is linked to the root the bot's call named, by id and not by the text above.
    assert_eq!(
        record.details.linked_call_id.as_deref(),
        Some("00000000-0000-4000-8000-0000000000a1")
    );
    assert_eq!(
        record.details.direction,
        Some(siphon_pbx_core::calls::CallDirection::Outbound)
    );
    assert!(
        notes(record)
            .iter()
            .any(|note| note.contains("the voice bot on call asking-call@example.invalid asked")),
        "{:?}",
        notes(record)
    );
}

// ── what a bot on a call placed through the API may do to it ────────────────────────────────────────────────

use siphon_pbx_core::transfer_destinations::{
    ForATransfer, TransferDestination, TransferMode, TransferTarget,
};
use siphon_pbx_core::voice_sessions::{
    OriginateAnswer, OriginateRefusal, OriginateReply, OriginateRequest, TransferAnswer,
    TransferAsked, TransferReply, TransferRequest,
};
use siphon_pbx_flow::executor::TransferVerdict;
use siphon_pbx_flow::ids::{ExtensionId, TransferDestinationName};

fn destination(name: &str, target: TransferTarget, modes: &[TransferMode]) -> TransferDestination {
    TransferDestination {
        name: TransferDestinationName::new(name),
        description: "for the test".to_owned(),
        target,
        modes: modes.to_vec(),
        caller_id: None,
        breakout_key: None,
    }
}

/// What the organisation lets a bot do: its own people and a number, nothing else.
fn settings(any_number: bool) -> ForATransfer {
    ForATransfer {
        destinations: vec![
            destination(
                "support",
                TransferTarget::Extension(ExtensionId::from("201")),
                &[TransferMode::Cold, TransferMode::Refer],
            ),
            destination(
                "sales",
                TransferTarget::Number("+15550199".to_owned()),
                &[TransferMode::Cold],
            ),
        ],
        any_number,
        hold: siphon_pbx_flow::hold::HoldAudio::Silence,
    }
}

/// A bot of the organisation, on the call placed under `token`.
struct Bot<'a> {
    harness: &'a Harness,
    token: SessionToken,
}

impl Bot<'_> {
    fn owner() -> SessionOwner {
        SessionOwner {
            tenant: tenant(),
            bot: siphon_pbx_core::VoiceBotId::new(BOT),
        }
    }

    /// Ask to transfer the call, and wait for the answer.
    async fn transfers(&self, to: TransferAsked, mode: TransferMode) -> TransferAnswer {
        let (reply, answer) = TransferReply::new();
        self.harness
            .voice_sessions
            .report(
                &self.token,
                &Self::owner(),
                VoiceReport::Transfer(TransferRequest {
                    to,
                    mode,
                    summary: "wants the support desk".to_owned(),
                    connect: None,
                    reply,
                }),
            )
            .expect("delivered");
        answer.await.expect("answered")
    }

    /// Ask for a call back, and wait for the answer.
    async fn asks_for_a_call(&self, to: TransferAsked) -> OriginateAnswer {
        let (reply, answer) = OriginateReply::new();
        self.harness
            .voice_sessions
            .report(
                &self.token,
                &Self::owner(),
                VoiceReport::Originate(OriginateRequest {
                    to,
                    instructions: "Call them back.".to_owned(),
                    reply,
                }),
            )
            .expect("delivered");
        answer.await.expect("answered")
    }

    fn finishes(&self) {
        self.harness
            .voice_sessions
            .report(&self.token, &Self::owner(), VoiceReport::Finished)
            .expect("delivered");
    }
}

fn named(name: &str) -> TransferAsked {
    TransferAsked::Destination(TransferDestinationName::new(name))
}

/// A call answered at once, whose far end says `on_hangup` when it is hung up and `on_dial_out` once a number is
/// dialled onto it.
fn answered_at_once(on_hangup: Vec<Heard>, on_dial_out: Vec<Heard>) -> Vec<Script> {
    vec![Script::Placed {
        first: vec![answered()],
        on_hangup,
        on_dial_out,
        report: None,
    }]
}

impl Harness {
    /// Drive a call placed to the bot while `bot` asks for what it will, and answer its record.
    async fn serves<'a, Output, Conversation>(
        &'a self,
        conversation: impl FnOnce(Bot<'a>) -> Conversation,
    ) -> (CallRecord, Origination, Output)
    where
        Conversation: Future<Output = Output>,
    {
        let limits = Limits::new(5, 100, Duration::from_secs(60));
        let permit = limits.admit(&tenant(), Instant::now()).expect("admitted");
        let bot = async {
            // Until the call is placed and its bot's session has a name.
            let placement = loop {
                if let Some(placement) = self.placer.placements().pop() {
                    break placement;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            };
            let token = session_of(&placement).expect("a session");
            conversation(Bot {
                harness: self,
                token,
            })
            .await
        };
        let ((), output) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(drive(to_the_bot(), &self.context, permit), bot)
        })
        .await
        .expect("the call is driven to its end rather than left hanging");
        assert_eq!(limits.up(&tenant()), 0, "the permit was given back");
        assert_eq!(
            self.voice_sessions.live(),
            0,
            "the bot's session was closed"
        );
        assert_eq!(self.reattachments.live(), 0, "the channel was let go of");
        assert_eq!(
            self.trunk_slots.held_total(),
            0,
            "every trunk slot the call took was given back"
        );
        let (record, origination) = self
            .history
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .remove(0);
        (record, origination, output)
    }

    /// What the organisation's audit log was told of the bot's transfers, once the writes that are made on a
    /// task of their own have landed.
    async fn audited_transfers(&self) -> Vec<AuditedTransfer> {
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.history
            .transfers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn audited_originates(&self) -> Vec<AuditedOriginate> {
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.history
            .originates
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The steps of a call's trace that are a bot's transfer, as (destination, mode, verdict).
fn transfers_on_the_path(record: &CallRecord) -> Vec<(String, String, TransferVerdict)> {
    record
        .trace
        .iter()
        .filter_map(|entry| match &entry.step {
            Step::Transfer {
                to, mode, verdict, ..
            } => Some((to.clone(), mode.clone(), *verdict)),
            _ => None,
        })
        .collect()
}

/// **Cold, to an extension, by name.** The phone is rung beside the bot, joined when it answers, and the call
/// goes on as a transferred one. The refusal beside it is the control: a name the organisation does not list is
/// turned away on the same call, the bot keeps the caller, and nothing rings.
#[tokio::test]
async fn a_bot_on_a_placed_call_transfers_it_cold_to_an_extension_by_name() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK])))
            .with_settings(TENANT, settings(false))
            .with_settings(
                OTHER_TENANT,
                ForATransfer {
                    destinations: vec![destination(
                        "billing",
                        TransferTarget::Extension(ExtensionId::from("301")),
                        &[TransferMode::Cold],
                    )],
                    ..settings(true)
                },
            ),
        answered_at_once(vec![ended("bye", None)], Vec::new()),
    );
    harness
        .placer
        .when_phones_ring(vec![answered(), ended("bye", None)]);
    let (record, origination, (turned_away, put_through, rung_before_the_second)) = harness
        .serves(|bot| async move {
            // Another organisation's destination, and the bot cannot name it.
            let turned_away = bot.transfers(named("billing"), TransferMode::Cold).await;
            let rung_before = bot.harness.placer.verbs();
            let put_through = bot.transfers(named("support"), TransferMode::Cold).await;
            (turned_away, put_through, rung_before)
        })
        .await;
    assert!(
        matches!(
            &turned_away,
            TransferAnswer::Refused {
                code: "unknown_destination",
                ..
            }
        ),
        "{turned_away:?}"
    );
    assert!(
        rung_before_the_second.is_empty(),
        "a refused transfer rings nobody and leaves the call with the bot: {rung_before_the_second:?}"
    );
    assert_eq!(
        put_through,
        TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            reason: None
        }
    );
    assert_eq!(
        harness.placer.verbs(),
        vec![Verb::Dial(vec!["sip:201@office.test:5061".to_owned()])],
        "the extension's registered address, rung on the call the bot holds"
    );
    // The phone is shown who it is being handed: the party this PBX called, at the organisation's own domain,
    // as a phone rung for a caller that rang in is shown that caller. Shown nothing, siphon-sip writes its own
    // address in From and the phone keeps a number it cannot call back.
    assert_eq!(
        harness.placer.presented(),
        vec![PresentedCaller::at(
            &record.dialled_number,
            "",
            "office.test"
        )],
        "the called party, presented to the phone the call is transferred to"
    );
    assert!(
        harness.placer.presented()[0].is_some(),
        "the presentation names someone"
    );
    // The call's record: how it ended, and the transfer on its path.
    assert_eq!(
        record.outcome,
        Outcome::Transferred {
            to: "support".to_owned(),
            mode: "cold".to_owned()
        }
    );
    assert_eq!(
        transfers_on_the_path(&record),
        vec![
            (
                "billing".to_owned(),
                "cold".to_owned(),
                TransferVerdict::Refused
            ),
            (
                "support".to_owned(),
                "cold".to_owned(),
                TransferVerdict::Completed
            ),
        ],
        "the refusal and the transfer, as a bot in a flow's are"
    );
    assert_eq!(record.final_code, Some(200));
    assert_eq!(origination.token_name, "Backend");
    // And the organisation's audit log: the refusal and the transfer, in the order they were asked, on the
    // call's own Call-ID and in the organisation the call belongs to.
    let audited = harness.audited_transfers().await;
    assert_eq!(
        audited
            .iter()
            .map(|(tenant, call, to, mode, verdict, _)| (
                tenant.as_str(),
                call.as_str(),
                to.as_str(),
                mode.as_str(),
                verdict.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                TENANT,
                record.sip_call_id.as_str(),
                "billing",
                "cold",
                "refused"
            ),
            (
                TENANT,
                record.sip_call_id.as_str(),
                "support",
                "cold",
                "completed"
            ),
        ]
    );
}

/// **Cold, to a number.** Through the organisation's outbound flow, as a phone's call out would go, and counted
/// against the organisation's cap as a call this PBX places. A number the bot names itself is the refusal beside
/// it: the organisation does not allow it, and the listed one on the same call goes out.
#[tokio::test]
async fn a_bot_on_a_placed_call_transfers_it_cold_to_a_number_through_the_outbound_flow() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_settings(TENANT, settings(false)),
        answered_at_once(
            vec![ended("bye", None)],
            vec![answered(), ended("bye", None)],
        ),
    );
    let (record, _, (named_by_the_bot, listed)) = harness
        .serves(|bot| async move {
            let named_by_the_bot = bot
                .transfers(
                    TransferAsked::Number("+15550142".to_owned()),
                    TransferMode::Cold,
                )
                .await;
            let listed = bot.transfers(named("sales"), TransferMode::Cold).await;
            (named_by_the_bot, listed)
        })
        .await;
    assert!(
        matches!(
            &named_by_the_bot,
            TransferAnswer::Refused {
                code: "any_number_not_allowed",
                ..
            }
        ),
        "{named_by_the_bot:?}"
    );
    assert_eq!(
        listed,
        TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            reason: None
        }
    );
    assert_eq!(
        harness.placer.verbs(),
        vec![Verb::DialOut {
            uris: vec!["sip:+15550199@first.carrier.test:5060".to_owned()],
            caller: CallerOrigin::Elsewhere,
            when_answered: WhenAnswered::BridgeWithoutARingback,
        }],
        "the listed number through the flow's trunk, bridged onto the call the bot holds"
    );
    assert_eq!(
        record.outcome,
        Outcome::Transferred {
            to: "sales".to_owned(),
            mode: "cold".to_owned()
        }
    );
    let audited = harness.audited_transfers().await;
    assert_eq!(
        audited
            .iter()
            .map(|row| (row.2.as_str(), row.4.as_str()))
            .collect::<Vec<_>>(),
        vec![("+15550142", "refused"), ("sales", "completed")]
    );
}

/// **A destination that does not answer leaves the caller with the bot**, which then ends the call as it would
/// have: the transfer is on the path and in the audit log as it went.
#[tokio::test]
async fn a_cold_transfer_nobody_answers_leaves_the_caller_with_the_bot_of_a_placed_call() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_settings(TENANT, settings(false)),
        answered_at_once(vec![ended("bye", None)], Vec::new()),
    );
    harness
        .placer
        .when_phones_ring(vec![Heard::Input(CallInput::RingNoAnswer)]);
    let (record, _, answer) = harness
        .serves(|bot| async move {
            let answer = bot.transfers(named("support"), TransferMode::Cold).await;
            bot.finishes();
            answer
        })
        .await;
    assert!(
        matches!(
            &answer,
            TransferAnswer::Settled {
                verdict: TransferVerdict::NoAnswer,
                ..
            }
        ),
        "{answer:?}"
    );
    assert_eq!(
        harness.placer.verbs(),
        vec![
            Verb::Dial(vec!["sip:201@office.test:5061".to_owned()]),
            Verb::Hangup
        ],
        "the bot still had the call, and its finish ended it"
    );
    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        },
        "an answered call that the bot ended"
    );
    assert_eq!(
        transfers_on_the_path(&record),
        vec![(
            "support".to_owned(),
            "cold".to_owned(),
            TransferVerdict::NoAnswer
        )]
    );
    let audited = harness.audited_transfers().await;
    assert_eq!(
        audited.iter().map(|row| row.4.as_str()).collect::<Vec<_>>(),
        vec!["no_answer"]
    );
}

/// **REFER, where the far end allows it**: the far end of the call places the call itself, and the call is then
/// ended here. Where it does not allow it, the verdict is a failure and the caller is still with the bot.
#[tokio::test]
async fn a_bot_on_a_placed_call_refers_it_where_the_far_end_allows_and_keeps_it_where_it_does_not()
{
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_settings(TENANT, settings(false)),
        answered_at_once(vec![ended("bye", None)], Vec::new()),
    );
    harness
        .placer
        .when_referred(vec![Heard::Input(CallInput::ReferSettled {
            verdict: TransferVerdict::Failed,
            reason: "the far end declined the REFER".to_owned(),
        })]);
    // The control, on the same call: the far end allows the second one.
    harness
        .placer
        .when_referred(vec![Heard::Input(CallInput::ReferCompleted)]);
    let (record, _, (declined, hold_on)) = harness
        .serves(|bot| async move {
            let declined = bot.transfers(named("support"), TransferMode::Refer).await;
            let hold_on = bot.transfers(named("support"), TransferMode::Refer).await;
            (declined, hold_on)
        })
        .await;
    assert!(
        matches!(
            &declined,
            TransferAnswer::Settled {
                verdict: TransferVerdict::Failed,
                ..
            }
        ),
        "{declined:?}"
    );
    assert_eq!(
        hold_on,
        TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            reason: None
        }
    );
    assert_eq!(
        harness.placer.verbs(),
        vec![
            Verb::Refer("sip:201@office.test".to_owned()),
            Verb::Refer("sip:201@office.test".to_owned()),
            Verb::Hangup
        ],
        "the extension at the organisation's domain, and the call ended once the far end placed it"
    );
    assert_eq!(
        record.outcome,
        Outcome::Transferred {
            to: "support".to_owned(),
            mode: "refer".to_owned()
        }
    );
}

/// A mode the destination does not list is refused on a placed call as it is on any other, and the same
/// destination in a mode it does list goes through.
#[tokio::test]
async fn a_bot_on_a_placed_call_cannot_use_a_mode_the_destination_does_not_list() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_settings(TENANT, settings(false)),
        answered_at_once(vec![ended("bye", None)], Vec::new()),
    );
    harness
        .placer
        .when_phones_ring(vec![answered(), ended("bye", None)]);
    let (_, _, (refused, allowed)) = harness
        .serves(|bot| async move {
            let refused = bot.transfers(named("sales"), TransferMode::Refer).await;
            let allowed = bot.transfers(named("support"), TransferMode::Cold).await;
            (refused, allowed)
        })
        .await;
    assert!(
        matches!(
            &refused,
            TransferAnswer::Refused {
                code: "mode_not_allowed",
                ..
            }
        ),
        "{refused:?}"
    );
    assert!(matches!(
        allowed,
        TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            ..
        }
    ));
}

/// **Another organisation's bot cannot reach this call**: its session does not open for it, so it cannot ask for
/// a transfer however its own organisation is set up. The call's own bot, under the same token, can.
#[tokio::test]
async fn another_organisations_bot_cannot_transfer_a_placed_call() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK])))
            .with_settings(TENANT, settings(false))
            .with_settings(OTHER_TENANT, settings(true)),
        answered_at_once(vec![ended("bye", None)], Vec::new()),
    );
    harness
        .placer
        .when_phones_ring(vec![answered(), ended("bye", None)]);
    let (_, _, (stranger, owner)) = harness
        .serves(|bot| async move {
            let (reply, _answer) = TransferReply::new();
            let stranger = bot.harness.voice_sessions.report(
                &bot.token,
                &SessionOwner {
                    tenant: TenantId::new(OTHER_TENANT),
                    bot: siphon_pbx_core::VoiceBotId::new(BOT),
                },
                VoiceReport::Transfer(TransferRequest {
                    to: named("support"),
                    mode: TransferMode::Cold,
                    summary: String::new(),
                    connect: None,
                    reply,
                }),
            );
            let owner = bot.transfers(named("support"), TransferMode::Cold).await;
            (stranger.is_err(), owner)
        })
        .await;
    assert!(
        stranger,
        "the other organisation's bot was refused the session"
    );
    assert!(matches!(
        owner,
        TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            ..
        }
    ));
    assert_eq!(
        harness.placer.verbs().len(),
        1,
        "one phone was rung, for the call's own organisation"
    );
}

/// **A call back from a placed call**, under the same limits and audit as one from a call in a flow: a listed
/// number is handed to the originator as a call to a bot of the same organisation naming the call that asked, and
/// one the organisation does not list is refused, with the call going on either way.
#[tokio::test]
async fn a_bot_on_a_placed_call_can_ask_for_a_call_back_under_the_organisations_limits_and_audit() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_settings(TENANT, settings(false)),
        answered_at_once(vec![ended("bye", None)], Vec::new()),
    );
    let (record, _, (unlisted, listed)) = harness
        .serves(|bot| async move {
            let unlisted = bot.asks_for_a_call(named("billing")).await;
            assert!(
                bot.harness.originator.placed().is_empty(),
                "a refused call back places nothing"
            );
            let listed = bot.asks_for_a_call(named("sales")).await;
            // The call it was asked from is untouched: still up until the bot ends it.
            assert!(bot.harness.placer.verbs().is_empty());
            bot.finishes();
            (unlisted, listed)
        })
        .await;
    assert!(
        matches!(
            &unlisted,
            OriginateAnswer::Refused {
                code: "unknown_destination",
                kind: OriginateRefusal::NotAllowed,
                ..
            }
        ),
        "{unlisted:?}"
    );
    let OriginateAnswer::Placed { call_id } = listed else {
        panic!("a listed number is placed: {listed:?}");
    };
    let placed = harness.originator.placed();
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].call_id, call_id);
    assert_eq!(placed[0].tenant, tenant());
    assert_eq!(placed[0].to, "+15550199");
    assert!(
        matches!(
            &placed[0].requested_by,
            siphon_pbx_core::originate::Requester::VoiceBot { sip_call_id, linked_call_id, .. }
                if *sip_call_id == record.sip_call_id
                    && linked_call_id.as_deref() == Some(CALL_ID)
        ),
        "the new call names the call that asked, by its id: {:?}",
        placed[0].requested_by
    );
    assert!(matches!(
        &placed[0].destination,
        Destination::VoiceBot { instructions, .. } if instructions == "Call them back."
    ));
    let audited = harness.audited_originates().await;
    assert_eq!(
        audited
            .iter()
            .map(|(tenant, call, to, refused)| (
                tenant.as_str(),
                call.as_str(),
                to.as_str(),
                refused.is_some()
            ))
            .collect::<Vec<_>>(),
        vec![
            (TENANT, record.sip_call_id.as_str(), "billing", true),
            (TENANT, record.sip_call_id.as_str(), "sales", false),
        ]
    );
}

/// **A call that is handed back after its connection dropped is the same call to a bot asking for a transfer**:
/// the phone is rung on the new handle, not on the one that went away.
#[tokio::test]
async fn a_transfer_asked_after_the_call_was_handed_back_is_placed_on_its_new_handle() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_settings(TENANT, settings(false)),
        vec![placed(vec![answered(), Heard::Lost])],
    );
    let reattachments = Arc::clone(&harness.reattachments);
    let new_verbs = Arc::new(Mutex::new(Vec::new()));
    let handle_verbs = Arc::clone(&new_verbs);
    let hand_back = async move {
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let (sender, events) = mpsc::channel(EVENT_DEPTH);
            let channel = format!("{CHANNEL_PREFIX}{CALL_ID}-1");
            let control = FakeControl {
                plays_finish: false,
                attached: Arc::default(),
                voice_sessions: Arc::default(),
                attached_briefs: Arc::default(),
                presented: Arc::default(),
                verbs: Arc::clone(&handle_verbs),
                events: sender,
                on_hangup: vec![ended("bye", None)],
                on_dial_out: Vec::new(),
                on_dial: vec![answered(), ended("bye", None)],
                on_refer: Arc::default(),
            };
            let placed = Placed {
                control: Box::new(control),
                events,
                sip_call_id: format!("{channel}@siphon"),
            };
            if reattachments.deliver(&channel, placed).is_ok() {
                return true;
            }
        }
        false
    };
    let (record, _, (handed_back, answer)) = harness
        .serves(|bot| async move {
            // Asked once the call is on its new handle.
            let handed_back = hand_back.await;
            let answer = bot.transfers(named("support"), TransferMode::Cold).await;
            (handed_back, answer)
        })
        .await;
    assert!(handed_back);
    assert!(matches!(
        answer,
        TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            ..
        }
    ));
    assert_eq!(
        *new_verbs.lock().unwrap_or_else(PoisonError::into_inner),
        vec![Verb::Dial(vec!["sip:201@office.test:5061".to_owned()])],
        "the phone was rung on the handle the call was handed back on"
    );
    assert!(
        harness.placer.verbs().is_empty(),
        "and nothing was sent on the handle that went away"
    );
    assert!(
        notes(&record)
            .iter()
            .any(|note| note.contains("handed back"))
    );
}

/// **Warm**: the same bot consults one person first, and the caller is joined only if they take the call. A
/// consult that is declined leaves the caller with the bot again, on the verb that gives the call back to it, and
/// the same destination consulted again and accepted is joined: the refusal and the success on one call.
#[tokio::test]
async fn a_bot_on_a_placed_call_consults_first_and_joins_the_caller_only_if_the_destination_accepts()
 {
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK])));
    let mut for_the_manager = settings(false);
    for_the_manager.destinations.push(destination(
        "manager",
        TransferTarget::Extension(ExtensionId::from("204")),
        &[TransferMode::Warm],
    ));
    resolver = resolver.with_settings(TENANT, for_the_manager);
    let mut scripts = answered_at_once(vec![ended("bye", None)], Vec::new());
    // Two consults, each answered by the extension it rings.
    scripts.push(placed(vec![answered()]));
    scripts.push(placed(vec![answered()]));
    let harness = harness(resolver, scripts);
    // The accepted consult's bridge forms, which is what the transfer settles on, and then the far end hangs up.
    harness.placer.when_phones_ring(vec![
        Heard::Input(CallInput::MediaSessionReplaced { anchored: true }),
        ended("bye", None),
    ]);
    let (record, _, (declined, accepted)) = harness
        .serves(|bot| async move {
            let verdict = |consult: usize, report: VoiceReport| {
                let harness = bot.harness;
                async move {
                    let token = loop {
                        // The call is placement 0; the consults are the ones after it.
                        if let Some(placement) = harness.placer.placements().get(consult)
                            && let Some(token) = session_of(placement)
                        {
                            break token;
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    };
                    // After the destination has answered the consult.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    harness
                        .voice_sessions
                        .report(&token, &Bot::owner(), report)
                        .expect("delivered");
                }
            };
            let (declined, ()) = tokio::join!(
                bot.transfers(named("manager"), TransferMode::Warm),
                verdict(
                    1,
                    VoiceReport::Decline {
                        reason: "in a meeting".to_owned()
                    }
                )
            );
            let (accepted, ()) = tokio::join!(
                bot.transfers(named("manager"), TransferMode::Warm),
                verdict(2, VoiceReport::Accept)
            );
            (declined, accepted)
        })
        .await;
    assert!(
        matches!(
            &declined,
            TransferAnswer::Settled {
                verdict: TransferVerdict::Declined,
                ..
            }
        ),
        "{declined:?}"
    );
    assert!(
        matches!(
            &accepted,
            TransferAnswer::Settled {
                verdict: TransferVerdict::Completed,
                ..
            }
        ),
        "{accepted:?}"
    );
    let verbs = harness.placer.verbs();
    assert!(
        verbs.contains(&Verb::Other("attach_bot")),
        "the declined consult gave the caller back to the bot: {verbs:?}"
    );
    assert!(
        verbs.contains(&Verb::Other("bridge")),
        "the accepted one joined the two: {verbs:?}"
    );
    assert_eq!(
        record.outcome,
        Outcome::Transferred {
            to: "manager".to_owned(),
            mode: "warm".to_owned()
        }
    );
    assert_eq!(
        harness
            .audited_transfers()
            .await
            .iter()
            .map(|row| (row.2.as_str(), row.3.as_str(), row.4.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("manager", "warm", "declined"),
            ("manager", "warm", "completed")
        ]
    );
}

// ── a call placed with a flow ───────────────────────────────────────────────────────────────────────

/// The flow a call placed with a flow runs: announce to whoever answered, record, then the voice bot, then hang up.
/// The bot's own maximum is `bot_secs`.
fn announce_record_bot(bot_secs: u16) -> Flow {
    use siphon_pbx_flow::ids::PromptId;
    use siphon_pbx_flow::model::{Announcement, RecordCall, VoiceBot};
    let wired = |from: &str, port_name: &str, to: &str| Edge {
        from: NodeId::from(from),
        port: PortId::from(port_name),
        to: NodeId::from(to),
    };
    Flow {
        name: "Announce, record and talk".to_owned(),
        nodes: vec![
            node("start", Block::Outbound),
            node(
                "notice",
                Block::Announcement(Announcement {
                    prompt: PromptId::from("calls-are-recorded"),
                }),
            ),
            node(
                "tape",
                Block::RecordCall(RecordCall {
                    announcement: None,
                    max_secs: 3_600,
                }),
            ),
            node(
                "bot",
                Block::VoiceBot(VoiceBot {
                    bot: Some(siphon_pbx_flow::ids::VoiceBotId::from(BOT)),
                    pool: None,
                    instructions: "Confirm the delivery window.".to_owned(),
                    max_secs: bot_secs,
                    destinations: None,
                }),
            ),
            node("done", Block::HangUp),
            node("gave-up", Block::HangUp),
        ],
        edges: vec![
            edge("start", "notice"),
            edge("notice", "tape"),
            edge("tape", "bot"),
            wired("tape", port::FAILED, "gave-up"),
            wired("bot", port::COMPLETED, "done"),
            wired("bot", port::UNAVAILABLE, "gave-up"),
        ],
    }
}

fn to_the_flow() -> Request {
    request(Destination::Flow {
        flow: FlowId::new(NAMED_FLOW),
    })
}

fn position_of(verbs: &[Verb], name: &'static str) -> Option<usize> {
    verbs.iter().position(|verb| *verb == Verb::Other(name))
}

fn left_by(record: &CallRecord, port_name: &str) -> Option<String> {
    record.trace.iter().find_map(|entry| match &entry.step {
        Step::Left { port, reason } if port.as_str() == port_name => Some(reason.clone()),
        _ => None,
    })
}

#[tokio::test]
async fn a_call_placed_with_a_flow_announces_records_and_then_hands_the_answered_call_to_the_bot() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK])))
            .with_the_flow_to_run(announce_record_bot(60)),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    harness.placer.plays_finish.store(true, Ordering::Relaxed);
    let request = to_the_flow();
    let (record, _) = harness.run(request.clone()).await;
    // The flow's actor runs the call after the far end answers, and it tells neither the start nor the end of a
    // call it was handed: the one that placed it did, once each.
    told_once_around(&harness, &request);

    // Placed anchored and plain, with no bot dialled on the answer: the flow decides what the answer leads to.
    let placement = harness.placer.placements().pop().expect("placed");
    assert_eq!(
        placement.profile,
        siphon_pbx_core::siphon_sip::ANCHOR_PROFILE
    );
    assert_eq!(placement.ws_uri, None);
    assert!(placement.bot.is_none());
    // The three steps in the order the owner asked for, each one a verb on the call, and the call answered once
    // (by the far end) and never again by the flow.
    let verbs = harness.placer.verbs();
    let played = position_of(&verbs, "play").expect("the announcement was played");
    let recorded = position_of(&verbs, "record_start").expect("the recording was started");
    let handed = position_of(&verbs, "attach_bot").expect("the bot was attached");
    assert!(played < recorded && recorded < handed, "{verbs:?}");
    for answer in ["answer_anchored", "answer_with_bot"] {
        assert_eq!(position_of(&verbs, answer), None, "{answer}: {verbs:?}");
    }
    // The flow's own bot port decided the end, and the record names the flow and version that ran.
    assert_eq!(
        left_by(&record, port::COMPLETED).as_deref(),
        Some("the conversation ended")
    );
    assert!(
        !matches!(record.outcome, Outcome::FlowError { .. }),
        "{:?}",
        record.outcome
    );
    assert_eq!(record.flow_id, Some(FlowId::new(NAMED_FLOW)));
    assert_eq!(record.flow_version, 7);
    assert_eq!(record.details.voice_bots.len(), 1);
}

/// What the flow's voice block told its bot while the call was up, for a call placed with `request`.
async fn the_flows_voice_brief_for(request: Request) -> serde_json::Value {
    the_voice_brief_of(announce_record_bot(60), request).await.0
}

/// What `flow`'s voice block told its bot for a call placed with `request`, and the verbs the call was given.
async fn the_voice_brief_of(flow: Flow, request: Request) -> (serde_json::Value, Vec<Verb>) {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_the_flow_to_run(flow),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    harness.placer.plays_finish.store(true, Ordering::Relaxed);
    let briefs = harness.placer.briefs_read_at_attach();
    harness.run(request).await;
    let brief = briefs
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .first()
        .cloned()
        .expect("the flow's voice block took the call");
    (
        serde_json::to_value(brief).expect("json"),
        harness.placer.verbs(),
    )
}

#[tokio::test]
async fn a_call_placed_with_a_flow_and_a_label_tells_the_flows_voice_block_bot_the_label() {
    let brief = the_flows_voice_brief_for(Request {
        external_ref: Some("order-1234".to_owned()),
        ..to_the_flow()
    })
    .await;
    assert_eq!(brief["external_ref"], "order-1234", "{brief}");
    assert_eq!(brief["instructions"], "Confirm the delivery window.");
    // The control: the same flow placed with no label says none, never null and never an empty string.
    let brief = the_flows_voice_brief_for(to_the_flow()).await;
    assert!(brief.get("external_ref").is_none(), "{brief}");
}

#[tokio::test]
async fn a_call_placed_onto_the_default_placed_flow_announces_records_and_briefs_the_bot_with_its_label()
 {
    let flow = siphon_pbx_core::default_placed_flow::build(
        &siphon_pbx_core::default_placed_flow::DefaultPlacedFlow {
            name: "Calls we place".to_owned(),
            voice_bot: Some(siphon_pbx_flow::ids::VoiceBotId::from(BOT)),
            pool: None,
            listen: None,
            announcement: Some(siphon_pbx_flow::ids::PromptId::from("calls-are-recorded")),
            max_secs: 60,
        },
    );
    let (brief, verbs) = the_voice_brief_of(
        flow.clone(),
        Request {
            external_ref: Some("order-1234".to_owned()),
            ..to_the_flow()
        },
    )
    .await;
    assert_eq!(brief["external_ref"], "order-1234", "{brief}");
    let played = position_of(&verbs, "play").expect("the announcement was played");
    let recorded = position_of(&verbs, "record_start").expect("the recording was started");
    let handed = position_of(&verbs, "attach_bot").expect("the bot was attached");
    assert!(played < recorded && recorded < handed, "{verbs:?}");
    // The control: with no label the brief says none.
    let (brief, _) = the_voice_brief_of(flow, to_the_flow()).await;
    assert!(brief.get("external_ref").is_none(), "{brief}");
}

#[tokio::test]
async fn a_call_placed_with_a_flow_takes_the_flows_own_port_when_its_bot_runs_out_of_time() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK])))
            .with_the_flow_to_run(announce_record_bot(1)),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            // The bot never reports: it is still talking when its one second is up.
            report: None,
        }],
    );
    harness.placer.plays_finish.store(true, Ordering::Relaxed);
    let (record, _) = harness.run(to_the_flow()).await;
    assert_eq!(
        left_by(&record, port::UNAVAILABLE).as_deref(),
        Some("the conversation reached its 1 s limit")
    );
    // The flow handled it (it hangs up on that port), so the bot's failure is not what the record ends on:
    // unlike a call placed to a bot with no flow around it, where it is.
    assert!(
        !matches!(record.outcome, Outcome::FlowError { .. }),
        "{:?}",
        record.outcome
    );
}

#[tokio::test]
async fn a_call_placed_with_a_flow_that_is_not_there_places_nothing_and_says_why() {
    // The flow is gone (or never was the organisation's): nothing rings.
    let missing = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![answered()])],
    );
    let (record, _) = missing.run(to_the_flow()).await;
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("not a published flow")),
        "{:?}",
        record.outcome
    );
    assert!(missing.placer.placements().is_empty(), "nothing rang");
    // An inbound flow is not one a placed call can run, whatever the API let through.
    let inbound = Flow {
        name: "A line".to_owned(),
        nodes: vec![
            node(
                "in",
                Block::Inbound(siphon_pbx_flow::model::Inbound::default()),
            ),
            node("bye", Block::HangUp),
        ],
        edges: vec![edge("in", "bye")],
    };
    let wrong = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))).with_the_flow_to_run(inbound),
        vec![placed(vec![answered()])],
    );
    let (record, _) = wrong.run(to_the_flow()).await;
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. } if message.contains("outbound block")),
        "{:?}",
        record.outcome
    );
    assert!(wrong.placer.placements().is_empty());
}

/// A leg to a carrier reaches the wire with its trunk's own digest account, and one to a phone or another node
/// without: the originate's options are what siphon-sip answers the carrier's challenge from.
#[test]
fn an_originate_to_a_carrier_carries_its_trunks_account_and_one_to_a_phone_carries_none() {
    let placement = |credentials: Option<siphon_pbx_core::trunks::DigestAccount>| Placement {
        credentials,
        channel: "pbx-originate-1".to_owned(),
        target: Target::Uri("sip:+15550100@carrier.test:5060".to_owned()),
        profile: "bot_turns",
        ws_uri: None,
        bot: None,
        from: None,
        from_display: None,
        p_asserted_identity: None,
        next_hop: Some("sip:carrier.test:5060;transport=udp".to_owned()),
        headers: Vec::new(),
        timeout_secs: 30,
        contact_host: None,
        whatsapp: false,
        early_offer: false,
    };
    let account = siphon_pbx_core::trunks::DigestAccount {
        username: "account".to_owned(),
        password: "do-not-print".to_owned(),
        realm: Some("carrier.example".to_owned()),
    };
    let carrier = super::originate_options(&placement(Some(account)));
    assert_eq!(
        carrier.credentials,
        Some(
            siphon_control_client::Credentials::new("account", "do-not-print")
                .realm("carrier.example")
        )
    );
    assert!(
        !format!("{carrier:?}").contains("do-not-print"),
        "the options are safe to log"
    );
    assert_eq!(super::originate_options(&placement(None)).credentials, None);
}

fn account(name: &str) -> siphon_pbx_core::trunks::DigestAccount {
    siphon_pbx_core::trunks::DigestAccount {
        username: format!("{name}-account"),
        password: format!("{name}-secret"),
        realm: None,
    }
}

/// A call placed to a bot, and one placed with a flow, leave through their trunk carrying that trunk's own
/// account, and the trunk that authenticates by address beside it carries none. Two trunks on one path, the
/// second the control.
#[tokio::test]
async fn a_placed_call_carries_its_trunks_own_account_through_a_bot_and_a_flow() {
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK])));
    resolver.accounts = vec![(FIRST_TRUNK, account("first"))];
    let bot_harness = harness(
        resolver,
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
    bot_harness.run(to_the_bot()).await;
    let placements = bot_harness.placer.placements();
    assert_eq!(placements.len(), 2);
    assert_eq!(placements[0].credentials, Some(account("first")));
    assert_eq!(placements[1].credentials, None, "an address trunk");

    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK])))
        .with_the_flow_to_run(announce_record_bot(60));
    resolver.accounts = vec![(FIRST_TRUNK, account("first"))];
    let flow_harness = harness(
        resolver,
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    flow_harness
        .placer
        .plays_finish
        .store(true, Ordering::Relaxed);
    flow_harness.run(to_the_flow()).await;
    let placement = flow_harness.placer.placements().pop().expect("placed");
    assert_eq!(placement.credentials, Some(account("first")));
}

/// A trunk whose password will not open is not placed on, and the call goes on to the next trunk: the same
/// path as a trunk that cannot be looked up. The control is the same pair of trunks both opening.
#[tokio::test]
async fn a_trunk_whose_password_will_not_open_is_not_placed_on_and_the_next_one_is() {
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK])));
    resolver.accounts = vec![
        (FIRST_TRUNK, account("first")),
        (SECOND_TRUNK, account("second")),
    ];
    resolver.unopenable = vec![FIRST_TRUNK];
    let harness = harness(
        resolver,
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
    );
    harness.run(to_the_bot()).await;
    let placements = harness.placer.placements();
    assert_eq!(placements.len(), 1, "{placements:?}");
    assert_eq!(placements[0].credentials, Some(account("second")));
}

/// With the only trunk unopenable nothing is placed, and the call ends instead of dialling without its
/// account.
#[tokio::test]
async fn a_call_whose_only_trunk_will_not_open_places_nothing() {
    let mut resolver = FakeResolver::new(Some(outbound(&[FIRST_TRUNK])));
    resolver.accounts = vec![(FIRST_TRUNK, account("first"))];
    resolver.unopenable = vec![FIRST_TRUNK];
    let harness = harness(resolver, Vec::new());
    harness.run(to_the_bot()).await;
    assert!(harness.placer.placements().is_empty());
}

/// **A bot's call to WhatsApp is barred per leg, carries the number's digest credentials and has the
/// engine make the offer**, and the same placement to a carrier does none of that.
#[test]
fn an_originate_to_whatsapp_is_barred_credentialed_and_offered_early_and_a_carrier_one_is_not() {
    use siphon_control_client::sip::OriginateMedia;
    use siphon_pbx_core::voice_bot_audio::AudioSettings;
    use siphon_pbx_core::voice_bot_media::BotMedia;
    let placement = |whatsapp: bool| Placement {
        credentials: whatsapp.then(|| siphon_pbx_core::trunks::DigestAccount {
            username: "+15550123".to_owned(),
            password: "pw-secret".to_owned(),
            realm: None,
        }),
        channel: "pbx-originate-1".to_owned(),
        target: Target::Uri("sip:+15550100@wa.meta.vc".to_owned()),
        profile: "bot_turns",
        ws_uri: Some("ws://127.0.0.1:9101/voice".to_owned()),
        bot: Some(crate::control::BotLeg {
            bot: BOT.to_owned(),
            media: BotMedia::BotTurns,
            audio: AudioSettings::default(),
            resumed: None,
            joined: None,
        }),
        from: Some("sip:+15550123@wa.meta.vc".to_owned()),
        from_display: None,
        p_asserted_identity: Some("sip:+15550123@wa.meta.vc".to_owned()),
        next_hop: None,
        headers: Vec::new(),
        timeout_secs: 30,
        contact_host: None,
        whatsapp,
        early_offer: false,
    };
    let to_meta = placement(true);
    let options = super::originate_options(&to_meta);
    assert_eq!(
        options.session_modification,
        Some(siphon_control_client::SessionModification::Barred)
    );
    assert!(options.credentials.is_some());
    assert_eq!(options.gateway_group.as_deref(), Some("whatsapp"));
    assert!(
        matches!(
            super::originate_media(&to_meta),
            Ok(OriginateMedia::Anchor {
                offer: Some(siphon_control_client::DialOffer::Early),
                ..
            })
        ),
        "the engine makes the offer Meta requires"
    );
    // The control: the same placement without the WhatsApp leg.
    let plain = placement(false);
    let options = super::originate_options(&plain);
    assert_eq!(options.session_modification, None);
    assert!(options.credentials.is_none());
    assert_eq!(options.gateway_group, None);
    assert!(matches!(
        super::originate_media(&plain),
        Ok(OriginateMedia::Anchor { offer: None, .. })
    ));
}

/// The live calls list entry for the placed call, once `ready` says it is in the state a test wants.
async fn listed_when(
    harness: &Harness,
    ready: impl Fn(&siphon_pbx_core::live_call_registry::LiveCall) -> bool,
) -> siphon_pbx_core::live_call_registry::LiveCall {
    for _ in 0..200 {
        if let Some(call) = harness
            .context
            .services
            .live_calls
            .list(&tenant())
            .into_iter()
            .find(|call| ready(call))
        {
            return call;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "the placed call was never listed as expected: {:?}",
        harness.context.services.live_calls.list(&tenant())
    );
}

#[tokio::test]
async fn a_call_placed_to_an_extension_is_listed_live_while_it_rings_and_once_the_number_answers() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            // The extension rings and nobody has answered yet: nothing is said until the test lets it be.
            first: Vec::new(),
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: None,
        }],
    );
    let ringing = async {
        let call = listed_when(&harness, |call| !call.ringing.is_empty()).await;
        assert_eq!(call.ringing, vec!["201".to_owned()]);
        assert_eq!(call.caller_extension.as_deref(), Some("201"));
        assert_eq!(call.dialled_number, "+15550100");
        assert_eq!(call.direction, "outbound");
        assert_eq!(call.answered_at, None);
        // The control: the same call is visible to the organisation's console, which ends it.
        harness
            .context
            .services
            .live_calls
            .end(&tenant(), &call.id, "Ada")
            .await
            .expect("the console ends the call");
        call.id
    };
    let ((record, _), listed_id) = tokio::join!(harness.run(from_extension()), ringing);
    // Listed under the Call-ID its record is filed under, so the live list and the call log name one call.
    assert_eq!(listed_id, record.sip_call_id);
    assert!(
        harness.placer.verbs().contains(&Verb::HangupWithReason(
            crate::actor::ENDED_FROM_THE_CONSOLE
        )),
        "{:?}",
        harness.placer.verbs()
    );
    assert!(
        notes(&record).contains(&"ended by Ada".to_owned()),
        "{:?}",
        notes(&record)
    );
    assert_eq!(record.details.ended_by, Some(EndedBy::Flow));
}

#[tokio::test]
async fn a_placed_call_whose_number_answered_is_listed_as_answered_and_ended_from_the_console() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: vec![branch(
                "carrier-1",
                "sip:+15550100@first.carrier.test:5060",
                Some(LegOutcome::Answered),
            )],
            report: None,
        }],
    );
    let answered_then_ended = async {
        let call = listed_when(&harness, |call| call.answered_at.is_some()).await;
        // Nobody of ours is ringing once the extension took it and the number answered.
        assert!(call.ringing.is_empty(), "{call:?}");
        harness
            .context
            .services
            .live_calls
            .end(&tenant(), &call.id, "Ada")
            .await
            .expect("the console ends the call");
        call.id
    };
    let ((record, _), listed_id) = tokio::join!(harness.run(from_extension()), answered_then_ended);
    assert_eq!(
        record.outcome,
        Outcome::DialledOut {
            number: "+15550100".to_owned()
        }
    );
    assert!(
        notes(&record).contains(&"ended by Ada".to_owned()),
        "{:?}",
        notes(&record)
    );
    // A request for a call that is gone is told so, not answered as done.
    assert_eq!(
        harness
            .context
            .services
            .live_calls
            .end(&tenant(), &listed_id, "Ada")
            .await,
        Err(siphon_pbx_core::live_call_registry::EndError::NotFound)
    );
}

// ── a trunk's call limits ────────────────────────────────────────────────────────────────────────────

fn out(trunk: &str) -> (String, siphon_pbx_core::trunk_slots::Direction) {
    (
        trunk.to_owned(),
        siphon_pbx_core::trunk_slots::Direction::Out,
    )
}

/// A bot's call over two trunks whose first fails 503 and whose second answers, under `slots`.
fn two_trunk_bot_call(slots: FakeTrunkSlots) -> Harness {
    harness_with_slots(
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
        slots,
    )
}

/// A bot's call over two trunks whose one placement is answered, under `slots`: for a call that tries one.
fn answered_bot_call(slots: FakeTrunkSlots) -> Harness {
    harness_with_slots(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
        slots,
    )
}

/// **A placed call skips a trunk at its limit** and is placed through the next, holding that trunk's slot until
/// it is over. The control is the same call with room on both: both are tried, one slot at a time.
#[tokio::test]
async fn a_placed_call_skips_a_trunk_at_its_limit_and_is_placed_through_the_next() {
    let full_first = answered_bot_call(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 0)
            .limited(SECOND_TRUNK, 1),
    );
    let (record, origination) = full_first.run(to_the_bot()).await;
    let placements = full_first.placer.placements();
    assert_eq!(placements.len(), 1, "only the trunk with room is tried");
    assert_eq!(
        placements[0].next_hop.as_deref(),
        Some("sip:second.carrier.test:5060;transport=udp")
    );
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert!(matches!(record.outcome, Outcome::DialledOut { .. }));
    assert_eq!(full_first.trunk_slots.taken(), vec![out(SECOND_TRUNK)]);

    let room_on_both = two_trunk_bot_call(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 1)
            .limited(SECOND_TRUNK, 1),
    );
    let (record, origination) = room_on_both.run(to_the_bot()).await;
    assert_eq!(room_on_both.placer.placements().len(), 2);
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert!(matches!(record.outcome, Outcome::DialledOut { .. }));
    assert_eq!(
        room_on_both.trunk_slots.taken(),
        vec![out(FIRST_TRUNK), out(SECOND_TRUNK)],
        "the first trunk's slot was taken for its attempt and given back before the second"
    );
}

/// A placed call whose every trunk is at its limit is placed through none, and is not recorded as dialled out.
#[tokio::test]
async fn a_placed_call_whose_every_trunk_is_at_its_limit_is_not_placed() {
    let harness = answered_bot_call(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 0)
            .limited(SECOND_TRUNK, 0),
    );
    let (record, _) = harness.run(to_the_bot()).await;
    assert!(harness.placer.placements().is_empty());
    assert!(
        !matches!(record.outcome, Outcome::DialledOut { .. }),
        "{:?}",
        record.outcome
    );
    assert!(harness.trunk_slots.taken().is_empty());
}

/// A placed call skips a trunk whose limits cannot be read, as one with no room: a limit is never exceeded on a
/// guess. The first hold, on the first trunk, fails.
#[tokio::test]
async fn a_placed_call_skips_a_trunk_whose_limits_cannot_be_read() {
    let harness = answered_bot_call(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 5)
            .limited(SECOND_TRUNK, 5)
            .failing(),
    );
    let (_, origination) = harness.run(to_the_bot()).await;
    assert_eq!(harness.placer.placements().len(), 1);
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert_eq!(harness.trunk_slots.taken(), vec![out(SECOND_TRUNK)]);
}

/// A call placed to run a flow is no way past a trunk's limit either: the full first trunk is skipped.
#[tokio::test]
async fn a_call_placed_to_run_a_flow_skips_a_trunk_at_its_limit() {
    let harness = harness_with_slots(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK])))
            .with_the_flow_to_run(announce_record_bot(60)),
        vec![Script::Placed {
            first: vec![answered()],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: Vec::new(),
            report: Some(VoiceReport::Finished),
        }],
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 0)
            .limited(SECOND_TRUNK, 1),
    );
    harness.placer.plays_finish.store(true, Ordering::Relaxed);
    let (_, origination) = harness.run(to_the_flow()).await;
    assert_eq!(harness.placer.placements().len(), 1);
    assert_eq!(origination.trunk.as_deref(), Some(SECOND_TRUNK));
    assert_eq!(harness.trunk_slots.taken(), vec![out(SECOND_TRUNK)]);
}

/// The extension's answer, then the number dialled onto it, answered on the first carrier.
fn click_to_dial(slots: FakeTrunkSlots) -> Harness {
    harness_with_slots(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK, SECOND_TRUNK]))),
        vec![Script::Placed {
            first: vec![
                branch(
                    "phone-1",
                    "sip:201@192.0.2.20:5061",
                    Some(LegOutcome::Answered),
                ),
                answered(),
            ],
            on_hangup: vec![ended("bye", None)],
            on_dial_out: vec![
                branch(
                    "carrier-1",
                    "sip:+15550100@first.carrier.test:5060",
                    Some(LegOutcome::Answered),
                ),
                ended("bye", None),
            ],
            report: None,
        }],
        slots,
    )
}

fn dialled_uris(harness: &Harness) -> Vec<String> {
    harness
        .placer
        .verbs()
        .into_iter()
        .find_map(|verb| match verb {
            Verb::DialOut { uris, .. } => Some(uris),
            _ => None,
        })
        .unwrap_or_default()
}

/// **The number a click-to-dial puts the extension through to goes out only through trunks with room**, holding
/// the answering trunk's slot until the call is over. The control is the same call with no trunk limited, which
/// dials both and holds nothing.
#[tokio::test]
async fn a_click_to_dial_dials_only_through_trunks_with_room() {
    let one_full = click_to_dial(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 1)
            .limited(SECOND_TRUNK, 0),
    );
    let (record, origination) = one_full.run(from_extension()).await;
    assert_eq!(
        dialled_uris(&one_full),
        vec!["sip:+15550100@first.carrier.test:5060".to_owned()]
    );
    assert!(matches!(record.outcome, Outcome::DialledOut { .. }));
    assert_eq!(origination.trunk.as_deref(), Some(FIRST_TRUNK));
    assert_eq!(one_full.trunk_slots.taken(), vec![out(FIRST_TRUNK)]);

    let unlimited = click_to_dial(FakeTrunkSlots::default());
    unlimited.run(from_extension()).await;
    assert_eq!(dialled_uris(&unlimited).len(), 2);
    assert!(unlimited.trunk_slots.taken().is_empty());
}

/// At the answer a click-to-dial gives back the slot of every trunk but the one that answered: the call goes on
/// through the first carrier, and the second must not stay counted for the rest of it.
#[tokio::test]
async fn a_click_to_dial_gives_back_the_trunks_that_did_not_answer() {
    let harness = click_to_dial(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 1)
            .limited(SECOND_TRUNK, 1),
    );
    let (_, origination) = harness.run(from_extension()).await;
    assert_eq!(dialled_uris(&harness).len(), 2);
    assert_eq!(
        harness.trunk_slots.taken(),
        vec![out(FIRST_TRUNK), out(SECOND_TRUNK)]
    );
    assert_eq!(origination.trunk.as_deref(), Some(FIRST_TRUNK));
    // Given back in the order the hold took them would mean both waited for the end of the call; the second
    // first means it went back at the answer, while the first still carried the call.
    assert_eq!(
        harness.trunk_slots.released_in_order(),
        vec![SECOND_TRUNK.to_owned(), FIRST_TRUNK.to_owned()]
    );
}

/// A click-to-dial whose every trunk is at its limit dials nothing and hangs the extension up, rather than
/// leaving it holding a line to nowhere.
#[tokio::test]
async fn a_click_to_dial_whose_every_trunk_is_at_its_limit_hangs_the_extension_up() {
    let harness = click_to_dial(
        FakeTrunkSlots::default()
            .limited(FIRST_TRUNK, 0)
            .limited(SECOND_TRUNK, 0),
    );
    let (record, _) = harness.run(from_extension()).await;
    assert!(dialled_uris(&harness).is_empty());
    assert!(
        harness.placer.verbs().contains(&Verb::Hangup),
        "{:?}",
        harness.placer.verbs()
    );
    assert!(!matches!(record.outcome, Outcome::DialledOut { .. }));
}

/// **A call placed to an extension registered only from a browser rings it with the browser's media.** The
/// desk-phone offer a placed leg carries is one a browser cannot answer, so the leg is offered what a browser
/// takes, in the profile whose `answer` half (the half that shapes an originated leg) faces one. The control
/// beside it: the same extension with a desk phone on another node is placed through that node, unchanged.
#[tokio::test]
async fn a_call_placed_to_an_extension_registered_only_from_a_browser_rings_it_with_the_browsers_media()
 {
    let (placement, _) =
        an_extension_called_when_registered_as(vec![crate::control::RingTarget::Browser(
            "sip:201@office.test".to_owned(),
        )])
        .await;
    assert_eq!(
        placement.target,
        Target::Aor("sip:201@office.test".to_owned())
    );
    assert_eq!(
        placement.profile,
        siphon_pbx_core::siphon_sip::BROWSER_ANCHOR_PROFILE
    );
    assert!(placement.early_offer && placement.next_hop.is_none());

    let (remote, _) = an_extension_called_when_registered_as(vec![
        crate::control::RingTarget::Browser("sip:201@office.test".to_owned()),
        a_phone_on_another_node(),
    ])
    .await;
    assert_eq!(
        remote.target,
        Target::Uri("sip:201@office.test:5061;x-siphon-node=node-b".to_owned())
    );
    assert_eq!(remote.profile, siphon_pbx_core::siphon_sip::ANCHOR_PROFILE);
}

/// **A joined pair the engine parts ends a placed call.** siphon-sip 1.32.0 joins a browser's leg into the other
/// leg's engine call, and when the engine cannot put one back on a media path of its own it parts the pair and
/// keeps both legs up, silent. The extension's leg is hung up and the call says why. The control is the same call
/// whose number answers and then hangs up, which is dialled out and not a flow error.
#[tokio::test]
async fn a_joined_pair_the_engine_parts_hangs_a_placed_call_up_and_says_why() {
    let script = |heard: Heard| Script::Placed {
        first: vec![answered()],
        on_hangup: vec![ended("bye", None)],
        on_dial_out: vec![heard],
        report: None,
    };
    let parted = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![script(Heard::Input(CallInput::BridgeParted {
            reason: "join_error".to_owned(),
            peer_sip_call_id: "number-leg".to_owned(),
        }))],
    );
    let (record, _) = parted.run(from_extension()).await;
    assert!(
        parted.placer.verbs().contains(&Verb::Hangup),
        "{:?}",
        parted.placer.verbs()
    );
    assert!(
        matches!(&record.outcome, Outcome::FlowError { message, .. }
            if message.contains("join_error")),
        "{:?}",
        record.outcome
    );

    let ordinary = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![script(Heard::Ended {
            reason: "bye".to_owned(),
            code: None,
            initiator: Some(crate::actor::HangupParty::Callee),
        })],
    );
    let (record, _) = ordinary.run(from_extension()).await;
    assert!(
        !matches!(&record.outcome, Outcome::FlowError { .. }),
        "{:?}",
        record.outcome
    );
}

/// What a placed call told the stream, in order, with every event's identity checked against the request: the id
/// the request gave the call, the organisation, and the label the caller gave it.
fn told_by(harness: &Harness, request: &Request) -> Vec<CallEventKind> {
    let told = harness.events.all();
    for pending in &told {
        assert_eq!(pending.tenant, request.tenant);
        assert_eq!(
            pending.event.call_id.as_deref(),
            Some(request.call_id.as_str())
        );
        assert_eq!(pending.event.external_ref, request.external_ref);
    }
    told.into_iter().map(|pending| pending.event.kind).collect()
}

#[tokio::test]
async fn a_call_placed_to_an_extension_tells_the_ring_each_answer_and_the_end_under_its_own_id() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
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
                Heard::Ended {
                    reason: "bye".to_owned(),
                    code: None,
                    initiator: Some(crate::actor::HangupParty::Callee),
                },
            ],
            report: None,
        }],
    );
    let mut request = from_extension();
    request.external_ref = Some("crm-7".to_owned());
    let (_, origination) = harness.run(request.clone()).await;
    assert_eq!(
        told_by(&harness, &request),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::CallRinging {
                extension: "201".to_owned()
            },
            CallEventKind::CallAnswered {
                extension: Some("201".to_owned())
            },
            CallEventKind::CallAnswered { extension: None },
            CallEventKind::CallEnded,
        ]
    );
    // The id on the events is the one the call's record was written under.
    assert_eq!(origination.id, request.call_id);
}

#[tokio::test]
async fn a_call_placed_to_an_extension_that_does_not_answer_tells_no_answer() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![
            branch("phone-1", "sip:201@192.0.2.20:5061", None),
            ended(RING_TIMEOUT, Some(487)),
        ])],
    );
    let request = from_extension();
    harness.run(request.clone()).await;
    // The control beside the answered call above: the same ring, and the answers are what is missing.
    assert_eq!(
        told_by(&harness, &request),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::CallRinging {
                extension: "201".to_owned()
            },
            CallEventKind::CallEnded,
        ]
    );
}

#[tokio::test]
async fn a_call_placed_to_a_bot_is_told_from_its_request_to_its_record_by_the_one_that_placed_it() {
    let harness = harness(
        FakeResolver::new(Some(outbound(&[FIRST_TRUNK]))),
        vec![placed(vec![answered(), ended("bye", None)])],
    );
    let request = to_the_bot();
    harness.run(request.clone()).await;
    told_once_around(&harness, &request);
}

/// The call began with `call.started` and ended with `call.ended`, and each was told once.
fn told_once_around(harness: &Harness, request: &Request) {
    let told = told_by(harness, request);
    assert_eq!(told.first(), Some(&CallEventKind::CallStarted), "{told:?}");
    assert_eq!(told.last(), Some(&CallEventKind::CallEnded), "{told:?}");
    for kind in [CallEventKind::CallStarted, CallEventKind::CallEnded] {
        assert_eq!(
            told.iter().filter(|told| **told == kind).count(),
            1,
            "{told:?}"
        );
    }
}
