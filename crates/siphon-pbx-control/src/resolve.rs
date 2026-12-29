//! Which flow a dialled number enters, with the directory that flow runs against.
//!
//! A resolver is a trait so a call's actor can be tested without a database. The live resolver reads
//! the number's live flow version and a fresh directory snapshot; both pieces are covered by the core
//! crate's Postgres tests. A dialled number no flow claims that is an extension of the organisation the
//! call was placed to is rung directly, through a flow synthesised here — an internal call needs no
//! flow, and running it through the one executor keeps flows-are-data (this one is generated, not
//! stored).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use jiff::Timestamp;
use siphon_pbx_core::access_rules::{AccessRules, Decision};
use siphon_pbx_core::call_context::{self, BotContext, ContextSources, TrunkContext};
use siphon_pbx_core::cluster_busy::{ClusterBusy, ClusterBusySlot};
use siphon_pbx_core::config::UnknownServedUser;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::geo::{Dimension, Geo, Placement, Verdict};
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::ims_lines::{self, ImsLine, ServedIdentity};
use siphon_pbx_core::invite_callers::{CheckFuture, InviteCallers, InviteCheck};
use siphon_pbx_core::trunk_hosts::TrunkHosts;
use siphon_pbx_core::voice_bot_media::BotMedia;
use siphon_pbx_core::voice_bots::VoiceRuntime;
use siphon_pbx_core::{
    FlowId, TenantId, TrunkId, VoiceBotId, directory, extensions, feature_codes, flows, numbers,
    organisation, registrations, teams, tenants, trunks, voice_bots, whatsapp,
};
use siphon_pbx_flow::directory::{Directory, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, NodeId, PortId};
use siphon_pbx_flow::model::{
    Announcement, Block, CallHandlingChange, Edge, Flow, Inbound, Node, PickUp, PickUpFrom,
    Position, Reject, RejectCause, RingExtension, SetCallHandling, SetOverride, Voicemail,
    VoicemailTarget, port,
};

mod web_calls;
pub use web_calls::{
    AdmittedWebCall, ReleaseFuture, ReleasedCountFuture, WebCallFuture, WebCallVerdict,
};

// `CallerOrigin` lives with the control plane, because that is where it is acted on.
use crate::control::{CallerOrigin, ImsLeg, RingTarget, TeamsCaller};
use crate::ims::{ImsSession, continue_leg};
use crate::incoming::{CallSource, IscRequest, SessionCase};

/// How long a directly-dialled extension rings before the call gives up.
const AUTO_RING_SECS: u16 = 30;

/// What a dialled number leads to.
#[derive(Debug, Clone)]
pub enum Resolution {
    /// The flow the number enters — a stored flow, or one synthesised to ring an extension — and the
    /// directory it runs against.
    Live {
        tenant: TenantId,
        /// The stored flow's id, or `None` for a synthesised internal-ring flow.
        flow_id: Option<FlowId>,
        /// The stored flow's version, or 0 for a synthesised one.
        version: i32,
        flow: Arc<Flow>,
        directory: Arc<StaticDirectory>,
        /// Whether the INVITE came from one of the organisation's own phones. Settled here because this
        /// is where the registrar is consulted, and read again when the flow places a call out: the
        /// caller's own leg is anchored under the dial's media profile, and a phone behind NAT needs a
        /// different gate there from a carrier. See [`crate::control::CallerOrigin`].
        caller: CallerOrigin,
        /// The extension of **this** organisation whose registered phone placed the call, which the call's
        /// record keeps so the member who holds it sees the call as theirs. `None` for a call from anywhere
        /// else, and for a phone of another organisation calling one of this one's numbers: that phone is
        /// still a registered phone to the media gate, but its extension number means nothing here, and
        /// recording it would hand the call to whoever holds the same number in this organisation.
        caller_extension: Option<ExtensionId>,
        /// The IMS session the call belongs to, when an S-CSCF handed it over on ISC for a served user
        /// one of this organisation's extensions is. Every leg the flow places for it goes back through
        /// the S-CSCF; see [`crate::ims`].
        ims: Option<ImsSession>,
        /// What the call came through Microsoft Teams as, when it did: the organisation's derived trunk,
        /// which every Contact the caller is shown has to name. See [`crate::control::TeamsCaller`].
        teams: Option<TeamsCaller>,
        /// The number the lookup matched, in E.164: a number a stored flow claims (named or inside a block), or
        /// one the organisation owns that the call reached its catch-all by. `None` when no number was matched:
        /// a call that reached a flow by its trunk alone, a call to an extension, a feature code, an outbound
        /// call, one from an S-CSCF or Teams, and a match with no E.164 form (a short number). What a voice
        /// bot's `called.routed`, a remote announcement's and the call's record all carry, so it is decided here
        /// once.
        routed: Option<String>,
    },
    /// No flow claims the number and it is not an extension to ring. How the call ends depends on
    /// who placed it.
    Unknown { peer: Peer },
    /// A call an S-CSCF handed over that this PBX has nothing to do with, sent back unchanged so the
    /// session goes on as if the PBX were not in its path: a served user nobody has bound under the
    /// `continue` setting, or an originating call to a number nothing here claims, for an organisation
    /// with no outbound flow to apply.
    ContinueSession { onward: ImsLeg },
    /// A call an S-CSCF handed over that cannot be sent back at all: it carries no Route below the one
    /// that brought it here, so there is no session to continue. Refused rather than guessed at; the
    /// S-CSCF's default handling decides what the caller gets.
    IscWithoutReturnRoute,
    /// The call is to or from an organisation the operator has disabled: one of its numbers, an extension of
    /// it, or one of its own phones or IMS lines calling anyone. Refused before anything runs, whatever it
    /// would otherwise have reached.
    OrganisationDisabled { tenant: TenantId },
    /// The call reached an organisation whose own access rules refuse the address it came from
    /// (`siphon_pbx_core::access_rules`). Refused before anything runs, and only ever for that organisation:
    /// the rules are read for the organisation the call resolved to and for no other, so one organisation's
    /// rules can never refuse a call to another. `address` is the source as siphon-sip's handover gave it.
    AccessRefused {
        tenant: TenantId,
        address: Option<std::net::IpAddr>,
    },
    /// The call's source is at a place the deployment's own country and network rules refuse
    /// (`siphon_pbx_core::geo`). The operator's rules, the same for every organisation, and checked before
    /// the organisation's own. `tenant` is the organisation the call would have reached, for the log only.
    GeoRefused {
        tenant: TenantId,
        address: Option<std::net::IpAddr>,
        placement: Placement,
        refused_by: Dimension,
    },
}

/// How a call handed over on ISC is treated, from the process configuration.
#[derive(Debug, Clone, Default)]
pub struct IscPolicy {
    /// The networks an S-CSCF sends from. A `P-Served-User` from anywhere else is ignored.
    pub trusted: Vec<trunks::SourceNetwork>,
    pub unknown_served_user: UnknownServedUser,
    /// The host this server is reached at (`isc.sip_address`): the leading Route entries naming it are
    /// this server's own, and everything after them is the way back into the IMS. See
    /// [`IscRequest::return_route`].
    pub own_host: String,
}

impl IscPolicy {
    /// Whether a call from `address` is one an S-CSCF handed over. A call whose source the handover did
    /// not give is not: the trust is in the address, and there is none to check.
    pub fn trusts(&self, address: Option<std::net::IpAddr>) -> bool {
        address.is_some_and(|address| self.trusted.iter().any(|network| network.contains(address)))
    }
}

/// The deployment as a Microsoft Teams Direct Routing SBC, as the call path needs it: off unless
/// [`Self::sbc_fqdn`] is set.
#[derive(Debug, Clone, Default)]
pub struct TeamsPolicy {
    /// The SBC's base FQDN, lower-case. `None` is a deployment that is not an SBC, where nothing is ever
    /// treated as a call from Teams and no extension can ring one.
    pub sbc_fqdn: Option<String>,
    /// The networks Microsoft's SIP proxies send from. The whole of the trust in a call from Teams: the
    /// derived-trunk host in its Request-URI is a header anybody can write.
    pub trusted: Vec<trunks::SourceNetwork>,
    /// Microsoft's SIP proxies, in the order a ring tries them.
    pub proxies: Vec<siphon_pbx_core::config::TeamsProxy>,
    /// Whether siphon-sip checks a proxy's certificate on the connection it opens to ring a Teams user:
    /// the deployment named the authority Microsoft's certificates chain to (see
    /// [`siphon_pbx_core::config::TeamsConfig::server_ca`]).
    pub verify_server: bool,
}

impl TeamsPolicy {
    /// From the process configuration.
    pub fn from_config(config: &siphon_pbx_core::config::TeamsConfig) -> Self {
        Self {
            sbc_fqdn: config.sbc_fqdn(),
            trusted: config.signalling_networks(),
            proxies: config.proxies(),
            verify_server: config.verifies_microsoft(),
        }
    }

    /// The organisation label a call from `address` to the Request-URI host `host` names, when this is a
    /// Teams SBC, the source is one of Microsoft's, and the host is `<label>.<base>`: one label, directly
    /// under the base. `None` for anything else, which is then routed as any other call is.
    fn label_of<'a>(
        &self,
        address: Option<std::net::IpAddr>,
        host: Option<&'a str>,
    ) -> Option<&'a str> {
        let base = self.sbc_fqdn.as_deref()?;
        let address = address?;
        if !self.trusted.iter().any(|network| network.contains(address)) {
            return None;
        }
        let host = host?;
        let label = host
            .strip_suffix(base)
            .filter(|_| host.len() > base.len())?
            .strip_suffix('.')?;
        (!label.is_empty() && !label.contains('.')).then_some(label)
    }

    /// `<label>.<base>`, the organisation's derived trunk, when this is a Teams SBC.
    fn derived_trunk(&self, label: &str) -> Option<String> {
        self.sbc_fqdn
            .as_deref()
            .map(|base| format!("{label}.{base}"))
    }
}

/// The deployment as a WhatsApp Business Calling endpoint, as the call path needs it: off unless Meta's
/// networks are named.
#[derive(Debug, Clone, Default)]
pub struct WhatsAppPolicy {
    /// The networks Meta's SIP edge sends from. The whole of the trust in a call from WhatsApp: the number in
    /// its Request-URI is a header anybody can write, and says only which organisation's number it is once
    /// the source is Meta's.
    pub trusted: Vec<trunks::SourceNetwork>,
    /// Meta's SIP host, without its port: the host of the Request-URI of a call placed to a WhatsApp user.
    /// Where the INVITE goes is the `whatsapp` gateway group's member, which is this host and port.
    pub proxy_host: Option<String>,
}

impl WhatsAppPolicy {
    /// From the process configuration.
    pub fn from_config(config: &siphon_pbx_core::config::WhatsAppConfig) -> Self {
        Self {
            trusted: config.signalling_networks(),
            proxy_host: config.proxy().map(|proxy| proxy.host),
        }
    }

    /// Whether the deployment takes WhatsApp calls at all, which is also whether it may place one.
    pub fn is_enabled(&self) -> bool {
        !self.trusted.is_empty()
    }

    /// Whether a call from `address` is one Meta delivered. A call whose source the handover did not give
    /// is not: the trust is in the address, and there is none to check.
    fn is_from_meta(&self, address: Option<std::net::IpAddr>) -> bool {
        address.is_some_and(|address| self.trusted.iter().any(|network| network.contains(address)))
    }
}

/// How a call to a WhatsApp user is placed from one business number: where it is addressed and what answers
/// Meta's challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhatsAppRoute {
    /// The host of the Request-URI and of the identities the leg presents.
    pub proxy_host: String,
    /// The business number's digest account, opened for this call. `Debug` never prints the password.
    pub credentials: siphon_pbx_core::trunks::DigestAccount,
}

/// Whether a call can be placed to a WhatsApp user from a business number, once it has been looked up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhatsAppReach {
    /// It can, this way.
    Ready(WhatsAppRoute),
    /// It cannot, for this reason: the deployment takes no WhatsApp calls, or the organisation has not bound
    /// the number, or the number holds no SIP password. The call takes the dial out's `no_route` port.
    Refused(&'static str),
}

/// A business number's way to WhatsApp, once it has been looked up.
pub type WhatsAppReachFuture<'a> =
    Pin<Box<dyn Future<Output = Result<WhatsAppReach, siphon_pbx_core::Error>> + Send + 'a>>;

/// How one extension is reached in Microsoft Teams, if it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamsReach {
    /// The extension has no Teams user: it rings its phone.
    NotBound,
    /// The extension rings this Teams user.
    Reach(TeamsDestination),
    /// The extension is bound to a Teams user and cannot ring them, for this reason: the deployment is not
    /// a Teams SBC, or the organisation has no Teams subdomain. It rings nobody rather than a phone nobody
    /// set up for it.
    Unreachable(&'static str),
}

/// Where a Teams user is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsDestination {
    /// The Teams user's number, E.164.
    pub number: String,
    /// `<label>.<base>`: the organisation's derived trunk, presented in every Contact toward Microsoft.
    pub contact_host: String,
    /// Microsoft's proxies, `(host, port)`, in the order a ring tries them. Never empty: an SBC with none
    /// configured reaches nobody, and says so as [`TeamsReach::Unreachable`].
    pub proxies: Vec<(String, u16)>,
    /// Whether siphon-sip verifies the proxy's certificate on the leg's connection.
    pub verify_server: bool,
}

/// An extension's Teams user as a leg to place, or why there is none: [`teams_leg`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TeamsLookup {
    /// The extension has no Teams user: it is reached at its phones.
    NotBound,
    /// The extension is reached through Microsoft, on this leg.
    Leg(crate::control::TeamsLeg),
    /// The extension is bound to a Teams user who cannot be reached, for this reason. Nobody is rung: not
    /// a phone nobody set up for it either.
    Unreachable(String),
}

/// The leg that reaches `extension`'s Teams user, showing them `shown_number` (named `shown_name`) as the
/// caller, withheld when `withheld` says so. The one way every verb that reaches an extension finds out it
/// is bound to Teams and builds the leg: a ring, a desk phone's transfer, a bot's consult, a call placed
/// through the API. Asked before the extension's registrar address is, because a Teams-bound extension has
/// no contact there.
pub async fn teams_leg(
    resolver: &dyn FlowResolver,
    tenant: &TenantId,
    extension: &str,
    shown_number: &str,
    shown_name: &str,
    withheld: bool,
) -> TeamsLookup {
    match resolver.teams_reach(tenant, extension).await {
        Ok(TeamsReach::NotBound) => TeamsLookup::NotBound,
        Ok(TeamsReach::Unreachable(why)) => TeamsLookup::Unreachable(why.to_owned()),
        Ok(TeamsReach::Reach(destination)) => {
            let presented = crate::control::PresentedCaller::at(
                shown_number,
                shown_name,
                &destination.contact_host,
            );
            match crate::control::TeamsLeg::new(
                &destination.number,
                &destination.proxies,
                &destination.contact_host,
                presented,
                destination.verify_server,
            ) {
                Some(leg) => TeamsLookup::Leg(leg.withholding_the_caller(withheld)),
                None => TeamsLookup::Unreachable("no Microsoft proxy is configured".to_owned()),
            }
        }
        Err(error) => {
            TeamsLookup::Unreachable(format!("its Teams user could not be read: {error}"))
        }
    }
}

/// An extension's way into Microsoft Teams, once it has been looked up.
pub type TeamsReachFuture<'a> =
    Pin<Box<dyn Future<Output = Result<TeamsReach, siphon_pbx_core::Error>> + Send + 'a>>;

/// Whether a call siphon-pbx cannot route came from somewhere it has a relationship with.
///
/// It decides what such a call is owed. Every routable call is unaffected: this is read only where the
/// alternative was already a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer {
    /// One of the system's registered phones, or a trunk an organisation configured. A phone's user
    /// hears nothing at all unless the call gets a final response, and a carrier delivering a number
    /// we do not host needs the `404` to stop offering it — silence makes it retry and then mark us
    /// down.
    ///
    /// **A source that cannot be settled counts as this**, and deliberately: when a trunk host named by
    /// DNS is not currently resolved, or nothing says where the call came from at all, a carrier cannot
    /// be ruled out, and the wrong guess in that direction costs inbound calling.
    Known,
    /// A source no organisation has any relationship with. Such a call is owed nothing, and answering
    /// it is worse than nothing: a `404` separates a number that does not exist from one that is
    /// filtered, which is the single bit an enumeration sweep is placing the call for.
    Stranger,
}

/// A lookup's answer, once it arrives.
pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Resolution, siphon_pbx_core::Error>> + Send + 'a>>;

/// Who a call's source turned out to be, once it has been looked up.
pub type PeerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Peer, siphon_pbx_core::Error>> + Send + 'a>>;

/// An organisation's SIP domain lookup, once it arrives.
pub type SipDomainFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, siphon_pbx_core::Error>> + Send + 'a>>;

/// An extension's registered address-of-record lookup, once it arrives.
pub type RegisteredAorFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, siphon_pbx_core::Error>> + Send + 'a>>;

/// What ringing an extension reaches, once it has been looked up.
pub type RegisteredTargetsFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<RingTarget>, siphon_pbx_core::Error>> + Send + 'a>>;

/// A hop's verdict, once it has been reached.
pub type HopFuture<'a> =
    Pin<Box<dyn Future<Output = Result<HopVerdict, siphon_pbx_core::Error>> + Send + 'a>>;

/// What a call carrying another node's hop header is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HopVerdict {
    /// A live member asked this node to ring the phones registered here at `aor`.
    Ring {
        aor: String,
        /// Whether every live contact registered here under `aor` is a browser's, read here as a ring this
        /// node starts reads it ([`siphon_pbx_core::registrations::NodeBinding::browser_only`]): the hop
        /// names an address-of-record and nothing about what is registered under it.
        browser_only: bool,
        /// The organisation whose SIP domain the address-of-record is in, read here: the hop header does not
        /// carry it, and a header with another field would be refused by a node of an older release during a
        /// rolling upgrade. `None` when no organisation has that domain; the phone is rung all the same, and
        /// its leg is not claimed.
        tenant: Option<TenantId>,
        from: siphon_pbx_core::instances::NodeId,
        /// This node's cluster address, which every Contact the calling node is shown names. `None` when
        /// this node has none configured, and then siphon-sip's advertised address is shown.
        contact_host: Option<String>,
    },
    /// A live member asked this node to place a call out through a trunk this node owns now.
    CallOut(Box<HopCallOut>),
    /// Not a node's, for this reason. Static text, naming no part of what the sender wrote.
    Refused { reason: &'static str },
    /// A node's, signed and fresh, asking for something this node cannot do for it: a call out through a
    /// trunk it does not own (ownership moved since the calling node looked), or one the organisation the
    /// hop names does not have. Answered, unlike [`Self::Refused`], so the calling node's hunt moves on to
    /// its next trunk at once rather than waiting out the INVITE; counted with the refusals.
    Declined { reason: &'static str },
}

/// A call out another node asked this one to place, through a trunk this node owns now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HopCallOut {
    /// The organisation the trunk is one of, which the signed hop named and the trunk was found in.
    pub tenant: TenantId,
    /// The trunk, which this node reaches directly ([`LeavesFrom::Here`]).
    pub route: TrunkRoute,
    /// The number, the presented caller and the privacy, as the calling node's flow decided them.
    pub call: siphon_pbx_core::cluster_hop::TrunkCall,
    pub from: siphon_pbx_core::instances::NodeId,
    /// As for [`HopVerdict::Ring`].
    pub contact_host: Option<String>,
}

/// How this node takes part in a cluster of siphon-pbx nodes on one database: who it is, where the others
/// reach it, which networks they send from, and the key their hops are signed under.
pub struct ClusterPolicy {
    node: siphon_pbx_core::instances::NodeId,
    address: Option<std::net::IpAddr>,
    networks: Vec<trunks::SourceNetwork>,
    key: Option<siphon_pbx_core::cluster_hop::SharedHopKey>,
    /// The nonces of the hops accepted within the skew window, with when each was signed, so a captured
    /// header cannot be replayed inside it. Held under a std mutex that is never held across an await.
    seen: std::sync::Mutex<std::collections::HashMap<String, i64>>,
}

impl std::fmt::Debug for ClusterPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClusterPolicy")
            .field("node", &self.node)
            .field("address", &self.address)
            .field("networks", &self.networks)
            .field("key", &self.key.is_some())
            .finish_non_exhaustive()
    }
}

impl ClusterPolicy {
    /// This node, `node`, reached at `address` by the others, which send from `networks` and sign under
    /// `key` (derived from the master key; `None` without one, and then no hop is sent or accepted).
    pub fn new(
        node: siphon_pbx_core::instances::NodeId,
        address: Option<std::net::IpAddr>,
        networks: Vec<trunks::SourceNetwork>,
        key: Option<siphon_pbx_core::cluster_hop::HopKey>,
    ) -> Self {
        Self {
            node,
            address,
            networks,
            key: key.map(Arc::new),
            seen: std::sync::Mutex::default(),
        }
    }

    /// Where a call out through `trunk` of `tenant` leaves from, given what the database says about its
    /// owner, signed at `now` when it goes to the owner. Split out of [`DatabaseResolver::trunk_route`] so
    /// the decision and the signing are tested without a database.
    fn leaves_from(
        &self,
        tenant: &TenantId,
        trunk: &str,
        from: siphon_pbx_core::trunk_ownership::CallOutFrom,
        now: Timestamp,
    ) -> LeavesFrom {
        use siphon_pbx_core::trunk_ownership::CallOutFrom;
        let (node, peer) = match from {
            CallOutFrom::Here => return LeavesFrom::Here,
            CallOutFrom::Nowhere { reason } => return LeavesFrom::Nowhere { reason },
            CallOutFrom::Owner {
                node,
                cluster_address,
            } => (node, cluster_address),
        };
        let (key, own, peer) = match (&self.key, self.address, peer.parse::<std::net::IpAddr>()) {
            (Some(key), Some(own), Ok(peer)) => (key, own, peer),
            (None, _, _) => {
                return LeavesFrom::Nowhere {
                    reason: "the trunk's calls leave from the node that owns it, and this node has no \
                             master key to sign the hop with",
                };
            }
            (_, None, _) => {
                return LeavesFrom::Nowhere {
                    reason: "the trunk's calls leave from the node that owns it, and this node has no \
                             cluster address (SIPHON_PBX_CLUSTER_ADDRESS)",
                };
            }
            (_, _, Err(_)) => {
                return LeavesFrom::Nowhere {
                    reason: "the node that owns the trunk records a cluster address that is not an \
                             address",
                };
            }
        };
        match siphon_pbx_core::cluster_hop::TrunkHopSigner::new(
            Arc::clone(key),
            &self.node,
            tenant.as_str(),
            trunk,
            now.as_second(),
        ) {
            Ok(signer) => LeavesFrom::Owner(OwnerHop {
                node,
                next_hop: crate::control::cluster_next_hop(peer),
                contact_host: own.to_string(),
                signer,
            }),
            Err(error) => {
                tracing::error!(%error, trunk, "a hop to the node that owns a trunk could not be signed");
                LeavesFrom::Nowhere {
                    reason: "the hop to the node that owns the trunk could not be signed",
                }
            }
        }
    }

    /// A single node: no address, no networks, no key. Every binding on another node is unreachable from
    /// it, and every hop header is refused.
    pub fn alone(node: siphon_pbx_core::instances::NodeId) -> Self {
        Self::new(node, None, Vec::new(), None)
    }

    /// The hop's verdict as far as this node alone can tell, without the membership check, which needs the
    /// database: the source, the signature, the age and the nonce, in that order. Split out so each is
    /// tested without a database.
    fn check_hop(
        &self,
        header: &str,
        address: Option<std::net::IpAddr>,
        now: Timestamp,
    ) -> Result<siphon_pbx_core::cluster_hop::Hop, &'static str> {
        if !address.is_some_and(|address| {
            self.networks
                .iter()
                .any(|network| network.contains(address))
        }) {
            return Err("the call carries a hop header and does not come from the cluster network");
        }
        let Some(key) = &self.key else {
            return Err(
                "the call carries a hop header and this node has no master key to check it with",
            );
        };
        let hop = siphon_pbx_core::cluster_hop::verify(key, header, now.as_second()).map_err(
            |refusal| match refusal {
                siphon_pbx_core::cluster_hop::HopRefusal::Malformed => {
                    "the hop header is not in a format this release reads"
                }
                siphon_pbx_core::cluster_hop::HopRefusal::BadMac => {
                    "the hop header's signature does not verify under this deployment's key"
                }
                siphon_pbx_core::cluster_hop::HopRefusal::UnknownKind => {
                    "the hop asks for a kind of hop this release does not act on"
                }
                siphon_pbx_core::cluster_hop::HopRefusal::Stale { .. } => {
                    "the hop was signed too long ago, or too far ahead of this node's clock"
                }
            },
        )?;
        // A node does not hop to itself: whatever sent it, acting on it could only loop.
        if hop.from == self.node {
            return Err("the hop names this node as its sender");
        }
        let mut seen = self
            .seen
            .lock()
            .map_err(|_| "the record of accepted hops is unusable")?;
        let window = siphon_pbx_core::cluster_hop::MAX_SKEW_SECS;
        seen.retain(|_, signed| now.as_second().saturating_sub(*signed) <= 2 * window);
        if seen.insert(hop.nonce.clone(), hop.issued_at).is_some() {
            return Err("the hop was already acted on: a header is good for one call");
        }
        Ok(hop)
    }

    /// A target for the phone at `aor` registered on `node`, reached at `peer`, with its hop signed at `now`.
    /// `None`, said why, when this node cannot reach another: no cluster address of its own or the other
    /// node's, or no key to sign with.
    fn node_target(
        &self,
        aor: &str,
        node: &str,
        peer: Option<&str>,
        now: Timestamp,
    ) -> Option<RingTarget> {
        let reason = match (
            &self.key,
            self.address,
            peer.and_then(|peer| peer.parse().ok()),
        ) {
            (Some(key), Some(own), Some(peer)) => {
                let from = &self.node;
                match siphon_pbx_core::cluster_hop::mint_extension(key, from, aor, now.as_second())
                {
                    Ok(hop) => {
                        return Some(RingTarget::Node(crate::control::NodeLeg::new(
                            aor, node, peer, own, hop,
                        )));
                    }
                    Err(error) => {
                        tracing::error!(%error, aor, node, "a hop to another node could not be signed");
                        return None;
                    }
                }
            }
            (None, _, _) => "this node has no master key to sign a hop with",
            (_, None, _) => "this node has no cluster address (SIPHON_PBX_CLUSTER_ADDRESS)",
            (_, _, None) => "the node holding it records no cluster address",
        };
        tracing::warn!(
            aor,
            node,
            reason,
            "a phone registered on another node cannot be rung from this one"
        );
        None
    }
}

/// Where one of an organisation's voice bots is, once it has been looked up./// Where one of an organisation's voice bots is, once it has been looked up.
pub type VoiceBotFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ReachedBot>, siphon_pbx_core::Error>> + Send + 'a>>;

/// Where a voice bot is, and how much of the call its brief is to carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachedBot {
    pub endpoint: voice_bots::Endpoint,
    pub context: BotContext,
    /// The bot's own media setting, which picks the profile the hand-over names.
    pub media: BotMedia,
    /// The audio settings the bot changes from that preset, sent beside the profile as `media_flags`.
    pub audio: siphon_pbx_core::voice_bot_audio::AudioSettings,
}

/// What the organisation's own settings, and the trunk a call came over, add to a voice bot's context.
pub type ContextSourcesFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ContextSources, siphon_pbx_core::Error>> + Send + 'a>>;

/// The trunk of the call's own organisation a call came over, once it has been looked up.
pub type InboundTrunkFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<TrunkContext>, siphon_pbx_core::Error>> + Send + 'a>>;

/// An extension's IMS line, once it has been looked up.
pub type ImsLineFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<ImsLine>, siphon_pbx_core::Error>> + Send + 'a>>;

/// Where a trunk's calls are sent, once it has been looked up.
pub type TrunkRouteFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<TrunkRoute>, siphon_pbx_core::Error>> + Send + 'a>>;

/// An organisation's published outbound flow, once it has been looked up.
/// What a call of an organisation may be transferred to by its voice bot: the organisation's destinations
/// with their targets, whether any number is allowed, and what a caller hears while the bot consults.
pub type TransferSettingsFuture<'a> = Pin<
    Box<
        dyn Future<
                Output = Result<
                    siphon_pbx_core::transfer_destinations::ForATransfer,
                    siphon_pbx_core::Error,
                >,
            > + Send
            + 'a,
    >,
>;

pub type OutboundFlowFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<OutboundFlow>, siphon_pbx_core::Error>> + Send + 'a>>;

/// The flow an organisation's own phones' outgoing calls take, as published.
///
/// Read whole rather than as a routing answer, because the thing that routes it is the one executor
/// every other call goes through: see [`crate::transfer_route`] for what reads this and why a transfer
/// out may not decide anything for itself.
#[derive(Debug, Clone)]
pub struct OutboundFlow {
    pub flow_id: FlowId,
    pub version: i32,
    pub flow: Arc<Flow>,
    pub directory: Arc<StaticDirectory>,
}

/// What a go-to-flow block asks for: the live version of one flow of the organisation.
pub type LiveFlowFuture<'a> = Pin<
    Box<dyn Future<Output = Result<Option<LiveFlowVersion>, siphon_pbx_core::Error>> + Send + 'a>,
>;

/// A flow of the organisation as it is live, which a call is handed to.
///
/// The document and the version it is: the call is pinned to this version from the hand-over on, and the
/// call's record names it, so a flow published a moment later does not change what an answered call does.
#[derive(Debug, Clone)]
pub struct LiveFlowVersion {
    pub version: i32,
    pub flow: Arc<Flow>,
}

/// How to reach a trunk, and who the call says it is coming from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkRoute {
    /// The trunk's own address, `sip:<host>:<port>;transport=<proto>`: the domain a call's Request-URI and
    /// the identities name. Where the INVITE goes is this too, unless [`Self::proxy_hop`] is set.
    pub next_hop: String,
    /// Where the INVITE goes instead of [`Self::next_hop`] when the trunk has an outbound proxy, as the
    /// control plane's `next_hop` (`sip:<host>:<port>;transport=<proto>`, the port written out). The Request-URI
    /// stays on the trunk's domain.
    pub proxy_hop: Option<String>,
    /// The user part the trunk authenticates as, when it has one.
    ///
    /// A carrier looks its account up by the `From` user, so a call that presents the extension —
    /// which is what the framework puts there when nobody says otherwise — matches no account and is
    /// challenged however correct the digest is. The identity the trunk registers with is the one the
    /// carrier knows: its registration number when it has one, else its username. The number to show
    /// the called party rides `P-Asserted-Identity` beside it.
    pub identity: Option<String>,
    /// Which of the two the carrier recognises the call by, and so what goes in the `From` user: the
    /// number the flow presents, or [`Self::identity`]. The trunk's own setting, because it is a
    /// property of that carrier rather than a default anything could pick.
    pub carrier_identifies_us_by: trunks::Identification,
    /// Which headers a call diverted out through this trunk carries to say that it was diverted. Also
    /// the trunk's own setting: a carrier that refuses one of the two is a carrier-shaped problem, not
    /// something a release should have to change.
    pub diversion_headers: trunks::DiversionHeaders,
    /// What this carrier takes for its media, with the trunk's setting already resolved against its
    /// signalling transport. Resolved in core so the rule lives in one place rather than being
    /// re-derived wherever a profile is chosen.
    pub carrier_media: trunks::CarrierMedia,
    /// Which node the call leaves from: this one, the node that owns the trunk, or none that the carrier
    /// would accept it from.
    pub leaves_from: LeavesFrom,
    /// The number a call out through this trunk shows when the flow's caller-ID policy is "the trunk's own
    /// number", one of the trunk's own numbers; none leaves the number to the carrier.
    pub presented_number: Option<String>,
    /// The digest account of this trunk, opened for the leg being built, when the trunk authenticates by
    /// digest and this node puts the leg on the carrier ([`LeavesFrom::Here`]). Carried on the leg so the
    /// carrier's challenge is answered with this trunk's own account and not another's that shares the host.
    /// None for a trunk that authenticates by address. Its `Debug` never shows the password.
    pub credentials: Option<trunks::DigestAccount>,
}

/// Which node a call out through a trunk leaves from.
///
/// Anything but [`Self::Here`] only for a trunk set to send its calls out from the node that registers it
/// (`outbound_via_owner`), for a carrier that accepts a call only from the address that registered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeavesFrom {
    /// This node sends the INVITE to the carrier itself.
    Here,
    /// The node that owns the trunk sends it: this node sends the leg there with a signed hop.
    Owner(OwnerHop),
    /// No node the carrier would accept it from can be reached, for this reason: the leg is skipped and the
    /// call out hunts on.
    Nowhere { reason: &'static str },
}

/// The way to the node that owns a trunk, for a call out through that trunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerHop {
    /// The node that owns the trunk.
    pub node: String,
    /// `sip:<its cluster address>:5060;transport=tcp`.
    pub next_hop: String,
    /// This node's cluster address, presented as its Contact host on the leg.
    pub contact_host: String,
    /// What signs the hop once the number and the caller are known.
    pub signer: siphon_pbx_core::cluster_hop::TrunkHopSigner,
}

/// Where a go-to-flow block's flow is read from.
///
/// Its own trait, which [`FlowResolver`] extends, because the one thing that needs it without the rest is
/// the routing of a call out through the organisation's outbound flow ([`crate::transfer_route`]), which
/// follows a hand-over exactly as a live call does and has no use for the other thirty questions.
pub trait LiveFlows: Send + Sync + 'static {
    /// The live version of one flow of `tenant`, for a go-to-flow block to hand the call to. `None` when the
    /// organisation has no such flow or it has no live version, which the block takes its `unavailable` port
    /// for.
    ///
    /// **Keyed on the call's own organisation**, which the resolution settled: a flow id of another
    /// organisation is a flow that does not exist here, so one organisation's flow can never be entered by
    /// another's call. Unlike [`FlowResolver::outbound_flow`] it carries no directory: the call keeps the one
    /// it started with, which is what makes a hand-over one flow's worth of references for the whole call.
    fn live_flow<'a>(&'a self, tenant: &'a TenantId, flow: &'a FlowId) -> LiveFlowFuture<'a>;
}

/// Finds the flow a dialled number enters, and how to reach an extension.
pub trait FlowResolver: LiveFlows {
    /// The flow `number` enters, with the directory as it stands at `now`. `domain` is the host part
    /// of the Request-URI (the organisation the call was placed to), used to ring an internal
    /// extension when no stored flow claims the number.
    ///
    /// `isc` is what the INVITE says about being handed over by an S-CSCF. It counts only when the call
    /// came from one of the configured S-CSCF sources; then the served user, not the source, says which
    /// organisation the call is for.
    ///
    /// `asserted_caller` is the caller's number as the INVITE asserts it (`P-Asserted-Identity`, else
    /// `From`). It counts only for a call from Microsoft Teams — one of Microsoft's sources, to a
    /// Request-URI host that is an organisation's derived trunk — where it says which of that
    /// organisation's Teams users is calling. Anywhere else it is a header the sender wrote and is ignored.
    #[allow(clippy::too_many_arguments)]
    fn resolve<'a>(
        &'a self,
        number: &'a str,
        domain: Option<&'a str>,
        source: CallSource<'a>,
        isc: Option<&'a IscRequest>,
        asserted_caller: Option<&'a str>,
        now: Timestamp,
    ) -> ResolveFuture<'a>;
    /// What a call presenting the web-call token `token` is: spent into a flow, or refused. `domain` is the
    /// Request-URI's host (which organisation the browser says it is calling), `dialled` its user part, and
    /// `node`, `instance` (the spending process) and `sip_call_id` are written on the token when it is spent.
    ///
    /// The organisation-disabled, geo and access-rule checks apply as they do to a number's call, **before**
    /// the token is spent, and for the organisation the token was issued to. A refused call spends nothing.
    #[allow(clippy::too_many_arguments)]
    fn web_call<'a>(
        &'a self,
        token: &'a str,
        domain: Option<&'a str>,
        dialled: &'a str,
        source: CallSource<'a>,
        node: &'a siphon_pbx_core::instances::NodeId,
        instance: Option<&'a str>,
        sip_call_id: &'a str,
        now: Timestamp,
    ) -> WebCallFuture<'a>;
    /// Release the web call `id` once its actor has ended, so the organisation's concurrency count falls.
    fn release_web_call<'a>(&'a self, id: &'a str, now: Timestamp) -> ReleaseFuture<'a>;
    /// Release, as lost, the web-call token spent for the call `sip_call_id` on `node`, for a call siphon-sip
    /// handed back after a restart and this process refused. How many tokens that freed: 0 for a call that
    /// presented none.
    fn release_refused_reattach<'a>(
        &'a self,
        node: &'a siphon_pbx_core::instances::NodeId,
        sip_call_id: &'a str,
        now: Timestamp,
    ) -> ReleasedCountFuture<'a>;
    /// How one of the organisation's extensions is reached in Microsoft Teams, if it is: what ringing an
    /// extension bound to a Teams user rings.
    fn teams_reach<'a>(&'a self, tenant: &'a TenantId, extension: &'a str) -> TeamsReachFuture<'a>;
    /// The domain of this deployment's Arnacon app listener, under which an app is rung as
    /// `sip:<identity>@<domain>`. `None` where no listener runs, and then no app is rung.
    fn app_domain(&self) -> Option<&str>;
    /// The IMS line of one of the organisation's extensions, if it has one: what ringing that extension
    /// reaches on a call an S-CSCF handed over.
    fn ims_line<'a>(&'a self, tenant: &'a TenantId, extension: &'a str) -> ImsLineFuture<'a>;
    /// Whether a call's source is a peer the system has a relationship with, for a call that cannot
    /// be routed at all and so never reaches [`Self::resolve`] — one that dials no number. A
    /// resolution carries the same answer in [`Resolution::Unknown`], settled there without a second
    /// lookup, so this is not the path a swept number takes. `now` is the call's own instant, because
    /// part of the answer is how current what is known about the trunks' hosts is.
    fn peer<'a>(&'a self, source: CallSource<'a>, now: Timestamp) -> PeerFuture<'a>;
    /// The organisation's SIP domain, for building an extension's address-of-record
    /// `sip:<number>@<domain>` to dial. `None` when it has no SIP domain, so extensions cannot be
    /// dialled.
    fn sip_domain<'a>(&'a self, tenant: &'a TenantId) -> SipDomainFuture<'a>;
    /// The exact address-of-record a live binding of `number` is registered under, to dial the phone as
    /// the registrar keyed it (its transport port included). `None` when the extension has no live
    /// binding, so the caller dials the built `sip:<number>@<domain>` instead.
    fn registered_aor<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
    ) -> RegisteredAorFuture<'a>;
    /// What ringing extension `number` reaches now: a [`RingTarget::Aor`] for each address-of-record its
    /// phones are registered under on this node, and a [`RingTarget::Node`] for each one registered on
    /// another live node that this node can reach, its hop signed at `now`. Empty when no live binding can be
    /// rung, so the caller dials the built `sip:<number>@<domain>` instead, which a dial reports unreachable.
    ///
    /// **The one answer to "where is this phone" once there is more than one node.** A registrar is a node's
    /// own, so an AoR registered on another node dialled as `{aor}` here reaches nobody: siphon-sip resolves
    /// it against this node's registrar alone.
    fn registered_targets<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
        now: Timestamp,
    ) -> RegisteredTargetsFuture<'a>;
    /// Whether a call carrying another node's hop header (`siphon_pbx_core::cluster_hop`) is one to act on,
    /// and if so which phone it rings. Asked **before** anything else is looked up for such a call, and
    /// answered from three facts, every one of which is required: the call came from inside the configured
    /// cluster network, the header's signature verifies under this deployment's hop key and is fresh and
    /// unseen, and the node it names is a live member. Anything else is [`HopVerdict::Refused`], which the
    /// call is dropped for and counted.
    fn classify_hop<'a>(
        &'a self,
        header: &'a str,
        source: CallSource<'a>,
        now: Timestamp,
    ) -> HopFuture<'a>;
    /// Where a call placed through this trunk is sent, and the identity it presents. The request
    /// URI keeps the dialled number's shape. `None` when the trunk no longer exists.
    ///
    /// `now` signs the hop when the trunk's calls leave from another node that owns it
    /// ([`LeavesFrom::Owner`]).
    fn trunk_route<'a>(
        &'a self,
        tenant: &'a TenantId,
        trunk: &'a str,
        now: Timestamp,
    ) -> TrunkRouteFuture<'a>;
    /// How a call is placed to a WhatsApp user from `business_number` of `tenant`: the host it is addressed
    /// to and the credentials Meta's challenge is answered with, opened from the sealed column for this call.
    /// [`WhatsAppReach::Refused`] says why it cannot be: the deployment takes no WhatsApp calls, the number
    /// is not the organisation's to call from, or it holds no password.
    fn whatsapp_route<'a>(
        &'a self,
        tenant: &'a TenantId,
        business_number: &'a str,
    ) -> WhatsAppReachFuture<'a>;
    /// The organisation's published outbound flow, for routing a call out that no INVITE of its own
    /// arrived for: a transfer to a number outside the organisation.
    ///
    /// `None` when the organisation has named no outbound flow, or has named one that was never
    /// published. Both mean the same thing to a transfer — this organisation places no calls out — and
    /// both are logged by the caller rather than being told apart here, because the difference is a
    /// configuration fault an administrator sees in the console either way.
    ///
    /// **Not folded into [`Self::resolve`], although that is where an ordinary call out finds the same
    /// flow.** `resolve` answers "what does this *call* enter", and settles who is calling from the
    /// registrar as part of it; a transfer has no INVITE of its own and its authorisation was settled
    /// before this is asked ([`crate::transfer::verdict`]). Reaching for `resolve` here would ask the
    /// registrar a second question about a party it has already answered for, and would make the
    /// transfer's routing depend on a source address that belongs to the referrer rather than to the
    /// party being transferred.
    ///
    /// `now` is the call's own instant, for the directory snapshot the flow runs against — the same
    /// reason [`Self::resolve`] takes one, and what keeps a schedule in an outbound flow reading the
    /// clock the call carries rather than one this layer reads for itself.
    ///
    /// **`extension` is the extension whose call this is, when one is placing its own**, and its own outbound
    /// flow is read in place of the organisation's when it names one (how an extension is kept from calling
    /// abroad). A flow-initiated transfer, a voice bot's transfer and anything else with no extension placing
    /// it passes `None` and gets the organisation's flow.
    fn outbound_flow<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: Option<&'a ExtensionId>,
        now: Timestamp,
    ) -> OutboundFlowFuture<'a>;
    /// The live version of one named flow of `tenant`, with the directory as it stands at `now`: what a call
    /// this PBX placed runs once its number answers. `None` when the organisation has no such flow or it has no
    /// live version, which ends the call with that reason rather than leaving it up with nothing to run.
    ///
    /// Keyed on the organisation, so another's flow is a flow that does not exist here. The version read is
    /// the one the call is pinned to from then on, and the call's record names it.
    fn flow_to_run<'a>(
        &'a self,
        tenant: &'a TenantId,
        flow: &'a FlowId,
        now: Timestamp,
    ) -> OutboundFlowFuture<'a>;
    /// Where one named bot of the organisation is, for a voice block to hand the caller's audio to.
    ///
    /// **Which bot is settled before this is asked**, by `siphon_pbx_flow::directory::choose_voice_bot`,
    /// which the validator asks too — so this is a lookup by id and never a choice. `None` here is a bot
    /// deleted between the call starting and reaching its voice block, which takes the block's unavailable
    /// port; an organisation with no bot at all never gets this far.
    ///
    /// The address only — never the bot's secret, and never the provider keys a bot this deployment runs
    /// will be given. Both are read on the route a bot reads its brief on, which is the one place a
    /// credential is being checked; nothing on the path that answers a call needs either, so nothing on
    /// that path opens them.
    ///
    /// A bot this deployment runs answers the deployment's own runtime address here, so the caller cannot
    /// tell the two kinds apart and there is no second way to attach a bot to a call.
    fn voice_bot<'a>(&'a self, tenant: &'a TenantId, bot: &'a str) -> VoiceBotFuture<'a>;
    /// The organisation's half of what a voice bot set to tell it whose call it is will be told: its own
    /// settings, the dialling plan a delivered number is read against, and, where `trunk_source` is given,
    /// the one trunk of **this** organisation a call from there came over.
    ///
    /// Asked only once a voice block has settled on a bot whose setting is not `none`, so a bot told nothing
    /// costs the call nothing. Keyed on the call's own organisation, which the resolution settled, and never
    /// on the bot: the operator's bot serves every organisation and is told the calling one's.
    fn context_sources<'a>(
        &'a self,
        tenant: &'a TenantId,
        trunk_source: Option<std::net::IpAddr>,
        now: Timestamp,
    ) -> ContextSourcesFuture<'a>;
    /// The one trunk of `tenant` a call from `source` came over, or `None` when no single trunk of the
    /// organisation owns that address. The resolution a voice bot's call context reads the trunk with
    /// ([`FlowResolver::context_sources`] calls it), asked on its own so a call's record can name the trunk it
    /// came in on without reading the rest of the organisation's brief.
    fn inbound_trunk<'a>(
        &'a self,
        tenant: &'a TenantId,
        source: std::net::IpAddr,
        now: Timestamp,
    ) -> InboundTrunkFuture<'a>;
    /// What a voice bot on a call of `tenant` may transfer the caller to: the organisation's own
    /// destinations, targets and all, whether any number is allowed (off where the operator forbids it), and
    /// the hold prompt a warm transfer plays to the caller.
    ///
    /// Asked only when a bot asks for a transfer, and for the call's own organisation, which the
    /// resolution settled: one organisation's list is never read for another's call.
    fn transfer_settings<'a>(&'a self, tenant: &'a TenantId) -> TransferSettingsFuture<'a>;
}

/// Resolves against the database.
#[derive(Clone)]
pub struct DatabaseResolver {
    database: Database,
    /// The addresses every trunk host named by DNS was last resolved to, kept current by a task of its
    /// own. Read from memory here: the calls that ask who their source is are the enumeration sweep, so
    /// a lookup on this path would be a denial of service we inflict on ourselves.
    trunk_hosts: Arc<TrunkHosts>,
    /// The deployment's own voice runtime, where every bot it runs is reached. `None` where the voice
    /// overlay is not deployed, and then a bot of that kind cannot be reached at all — which is a refusal
    /// naming what is missing rather than a bot that looks configured.
    voice_runtime: Option<Arc<VoiceRuntime>>,
    /// Who may hand calls over on ISC, and what an unknown served user's call becomes.
    isc: IscPolicy,
    /// The deployment as a Microsoft Teams SBC; off by default.
    teams: TeamsPolicy,
    /// The domain of the deployment's Arnacon app listener; none by default, and then no app is rung.
    app_domain: Option<String>,
    /// The deployment as a WhatsApp Business Calling endpoint; off by default.
    whatsapp: WhatsAppPolicy,
    /// This node among the others on its database; a single node by default.
    cluster: Arc<ClusterPolicy>,
    /// Each organisation's own access rules, as this process keeps them. Shared with the API in a running
    /// process, so a change saved through this node's console counts for calls at once rather than when
    /// the copy runs out.
    access_rules: Arc<AccessRules>,
    /// The deployment's own country and network rules, shared with the API like `access_rules`. None by
    /// default, so every source passes.
    geo: Arc<Geo>,
    /// Which extensions are on a call anywhere in the cluster, read into every directory this resolver
    /// loads so the Extension status block answers as the queues and the voice bot's destination state do.
    /// Nobody is busy until [`Self::with_cluster_busy`] says otherwise, which is right for one node.
    busy: Arc<dyn ClusterBusy>,
    /// The key a digest trunk's password is sealed under, opened per call for the legs that go to that trunk's
    /// carrier ([`TrunkRoute::credentials`]). None without one, and then no call out through a digest trunk
    /// is placed: a leg without its trunk's own account would be answered with another's. It also opens a
    /// WhatsApp number's SIP password, and without one no call is placed to WhatsApp.
    master_key: Option<Arc<siphon_pbx_core::seal::MasterKey>>,
}

impl DatabaseResolver {
    pub fn new(
        database: Database,
        trunk_hosts: Arc<TrunkHosts>,
        voice_runtime: Option<Arc<VoiceRuntime>>,
        isc: IscPolicy,
    ) -> Self {
        Self {
            database,
            trunk_hosts,
            voice_runtime,
            isc,
            teams: TeamsPolicy::default(),
            app_domain: None,
            whatsapp: WhatsAppPolicy::default(),
            cluster: Arc::new(ClusterPolicy::alone(
                siphon_pbx_core::instances::NodeId::default(),
            )),
            access_rules: Arc::default(),
            geo: Arc::default(),
            busy: Arc::new(ClusterBusySlot::default()),
            master_key: None,
        }
    }

    /// The same resolver opening a digest trunk's password under `key` when it builds a leg to that trunk.
    pub fn with_master_key(mut self, key: Option<Arc<siphon_pbx_core::seal::MasterKey>>) -> Self {
        self.master_key = key;
        self
    }

    /// The trunk's own digest account for a leg this node puts on its carrier.
    ///
    /// Opened here, per call, and only into the leg being built: nothing keeps the password. `None` for a
    /// trunk that authenticates by address. A digest trunk whose password will not open is an error, so the
    /// call takes the path of a trunk that cannot be looked up rather than dialling without its account.
    async fn leg_credentials(
        &self,
        tenant: &TenantId,
        trunk: &TrunkId,
    ) -> Result<Option<trunks::DigestAccount>, siphon_pbx_core::Error> {
        trunks::digest_account(&self.database, tenant, trunk, self.master_key.as_deref()).await
    }

    /// The same resolver reading which extensions are on a call from `busy`, the cluster-wide answer, so an
    /// extension on a call another node carries reads busy in the directory a flow runs against.
    pub fn with_cluster_busy(mut self, busy: Arc<dyn ClusterBusy>) -> Self {
        self.busy = busy;
        self
    }

    /// The directory a flow runs against, with the cluster's word on which extensions are on a call.
    async fn load_directory(
        &self,
        tenant: &TenantId,
        now: Timestamp,
    ) -> Result<StaticDirectory, siphon_pbx_core::Error> {
        directory::load_with_cluster_busy(&self.database, tenant, now, self.busy.as_ref()).await
    }

    /// The same resolver reading organisations' access rules through `access_rules`, the copy the API
    /// forgets an organisation's entry in when its rules change.
    pub fn with_access_rules(mut self, access_rules: Arc<AccessRules>) -> Self {
        self.access_rules = access_rules;
        self
    }

    /// The same resolver deciding the deployment's country and network rules through `geo`, the copy the
    /// API forgets when the operator changes them.
    pub fn with_geo(mut self, geo: Arc<Geo>) -> Self {
        self.geo = geo;
        self
    }

    /// The same resolver as one node of several on one database.
    pub fn with_cluster(mut self, cluster: ClusterPolicy) -> Self {
        self.cluster = Arc::new(cluster);
        self
    }

    /// The same resolver on a deployment that is a Microsoft Teams Direct Routing SBC.
    pub fn with_teams(mut self, teams: TeamsPolicy) -> Self {
        self.teams = teams;
        self
    }

    /// The same resolver on a deployment whose siphon-sip runs an Arnacon app listener for `domain`, so an
    /// extension bound to an Arnacon identity rings its app beside its phones.
    pub fn with_arnacon(mut self, domain: Option<String>) -> Self {
        self.app_domain = domain;
        self
    }

    /// The same resolver on a deployment that takes WhatsApp Business Calling calls.
    pub fn with_whatsapp(mut self, whatsapp: WhatsAppPolicy) -> Self {
        self.whatsapp = whatsapp;
        self
    }

    /// How this node reaches `trunk` of `tenant` itself, whoever owns it. `None` when the organisation has
    /// no such trunk.
    async fn direct_route(
        &self,
        tenant: &TenantId,
        trunk: &TrunkId,
    ) -> Result<Option<TrunkRoute>, siphon_pbx_core::Error> {
        match trunks::get(&self.database, tenant, trunk).await {
            Ok(trunk) => Ok(Some(TrunkRoute {
                next_hop: trunk_next_hop(trunk.host.as_str(), trunk.port, trunk.transport),
                proxy_hop: trunk.proxy.as_deref().map(|proxy| {
                    siphon_pbx_core::outbound_proxy::next_hop(proxy, trunk.transport.as_str())
                }),
                // The account the carrier knows is the one the trunk registers as.
                identity: trunk.registration_user.or(trunk.username),
                carrier_identifies_us_by: trunk.carrier_identifies_us_by,
                carrier_media: trunk.media.toward_the_carrier(trunk.transport),
                diversion_headers: trunk.diversion_headers,
                leaves_from: LeavesFrom::Here,
                presented_number: trunk.presented_number,
                // Opened by the caller that knows this node puts the leg on the carrier.
                credentials: None,
            })),
            // A trunk deleted while a flow still names it is a route that no longer exists, not
            // an error to end the call on: the flow takes its no-route port and says so.
            Err(siphon_pbx_core::Error::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The organisation whose SIP domain `aor` is in, for claiming the leg a ring hop makes. `None` for an
    /// address no organisation has the domain of.
    async fn tenant_of_address(&self, aor: &str) -> siphon_pbx_core::Result<Option<TenantId>> {
        let Some((_, domain)) = siphon_pbx_core::registrations::parse_aor(aor) else {
            return Ok(None);
        };
        tenants::with_sip_domain(&self.database, &domain).await
    }

    /// What a verified trunk hop from `from` asks of this node: the call out it names, when this node owns
    /// that trunk now and the trunk is one of the organisation the hop names.
    async fn classify_trunk_hop(
        &self,
        call: siphon_pbx_core::cluster_hop::TrunkCall,
        from: siphon_pbx_core::instances::NodeId,
    ) -> Result<HopVerdict, siphon_pbx_core::Error> {
        let not_theirs = HopVerdict::Declined {
            reason: "the hop names a trunk the organisation it names does not have",
        };
        let tenant = TenantId::new(call.organisation.as_str());
        let trunk = TrunkId::new(call.trunk.as_str());
        match siphon_pbx_core::trunk_ownership::owns(
            &self.database,
            &tenant,
            &trunk,
            &self.cluster.node,
        )
        .await?
        {
            None => return Ok(not_theirs),
            Some(false) => {
                return Ok(HopVerdict::Declined {
                    reason: "the hop names a trunk this node does not own",
                });
            }
            Some(true) => {}
        }
        let Some(mut route) = self.direct_route(&tenant, &trunk).await? else {
            return Ok(not_theirs);
        };
        // This node owns the trunk, so it puts the leg on the carrier and answers that carrier's challenge.
        route.credentials = self.leg_credentials(&tenant, &trunk).await?;
        Ok(HopVerdict::CallOut(Box::new(HopCallOut {
            tenant,
            route,
            call,
            from,
            contact_host: self.cluster.address.map(|address| address.to_string()),
        })))
    }

    /// A call from Microsoft Teams for the organisation whose derived-trunk label is `label`, placed by
    /// the Teams user whose number is `asserted_caller`.
    ///
    /// **Read the way a registered desk phone's call is**, in the same order — a feature code, a number a
    /// flow claims, an extension of the organisation, the organisation's outbound flow — because a Teams
    /// user bound to an extension *is* that extension placing a call. The caller's origin is `Elsewhere`:
    /// Microsoft's media processors send from the address they signal, so no NAT hint is wanted.
    ///
    /// **Refused 404 and never routed out when either half is unknown.** A label no organisation holds, or a
    /// number the organisation has bound to no extension, is a Teams user this PBX does not serve, and the
    /// last branch here is a call out, which is the one thing this PBX pays for: it is reached only once the
    /// caller is a bound extension, exactly as a desk phone's call out is reached only from a live
    /// registration. Microsoft is a known peer, so it is owed the final response rather than silence.
    async fn resolve_teams(
        &self,
        number: &str,
        label: &str,
        asserted_caller: Option<&str>,
        now: Timestamp,
    ) -> Result<Resolution, siphon_pbx_core::Error> {
        let Some(tenant) = tenants::tenant_for_teams_label(&self.database, label).await? else {
            tracing::warn!(
                label,
                number,
                "a call from Microsoft Teams names a derived trunk no organisation has; refusing it 404"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let line = match asserted_caller {
            Some(caller) => teams::by_number(&self.database, &tenant, caller).await?,
            None => None,
        };
        let Some(line) = line else {
            tracing::warn!(
                organisation = %tenant,
                caller = asserted_caller,
                number,
                "a call from Microsoft Teams comes from a number the organisation has bound to no \
                 extension; refusing it 404 rather than placing anything for it"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let Some(contact_host) = self.teams.derived_trunk(label) else {
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let teams_caller = TeamsCaller { contact_host };
        let extension = line.extension;
        let directory = self.load_directory(&tenant, now).await?;
        let live = |flow_id, version, flow: Flow, directory, tenant: TenantId, caller_extension| {
            Resolution::Live {
                tenant,
                flow_id,
                version,
                flow: Arc::new(flow),
                directory: Arc::new(directory),
                caller: CallerOrigin::Elsewhere,
                caller_extension,
                ims: None,
                teams: Some(teams_caller.clone()),
                routed: None,
            }
        };
        // A pickup code found here still meets the Pick up block's own gate, which refuses a Teams caller
        // with that reason logged: see `crate::pickup`.
        if let Some(dialled) =
            feature_codes::lookup_dialled(&self.database, &tenant, number).await?
        {
            tracing::info!(
                organisation = %tenant,
                extension = extension.as_str(),
                code = dialled.code.code.as_str(),
                "a Teams user dialled one of the organisation's feature codes"
            );
            return Ok(live(
                None,
                0,
                feature_code_flow(&dialled),
                directory,
                tenant,
                Some(extension),
            ));
        }
        if let Some((flow_id, published)) = self.emergency_call_out(&tenant, number).await? {
            return Ok(live(
                Some(flow_id),
                published.version,
                published.document,
                directory,
                tenant,
                Some(extension),
            ));
        }
        if let Some(claimed) = flows::live_for_number(&self.database, number).await? {
            let (directory, caller_extension) = if claimed.tenant == tenant {
                (directory, Some(extension))
            } else {
                (self.load_directory(&claimed.tenant, now).await?, None)
            };
            return Ok(live(
                Some(claimed.flow_id),
                claimed.version,
                claimed.document,
                directory,
                claimed.tenant,
                caller_extension,
            ));
        }
        if extensions::exists(&self.database, &tenant, number).await? {
            let flow = auto_ring_flow(number, &directory);
            return Ok(live(None, 0, flow, directory, tenant, Some(extension)));
        }
        // A Teams user is bound to an extension and is that extension's caller, so a call out runs the
        // extension's own outbound flow when it names one, as its desk phone's call would.
        let Some(flow_id) =
            organisation::outbound_flow_for(&self.database, &tenant, &extension).await?
        else {
            tracing::info!(
                organisation = %tenant,
                extension = extension.as_str(),
                "a Teams user dialled out, but neither their extension nor the organisation has an \
                 outbound flow"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let Some(published) = flows::live_by_id(&self.database, &tenant, &flow_id).await? else {
            tracing::warn!(
                organisation = %tenant,
                flow = flow_id.as_str(),
                "the organisation's outbound flow has never been published"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        Ok(live(
            Some(flow_id),
            published.version,
            published.document,
            directory,
            tenant,
            Some(extension),
        ))
    }

    /// A call from WhatsApp: from one of Meta's networks, to a business number.
    ///
    /// **Both halves are required**, as for Teams: the source alone does not say which organisation, and the
    /// Request-URI number alone is the sender's to write, so from anywhere else it counts for nothing
    /// ([`FlowResolver::resolve`] never gets here for such a call) and the call is routed as any other is.
    ///
    /// **The number names the organisation, and only a number an organisation has bound does**
    /// (`whatsapp::by_number`). It is then read as a call in to that number is everywhere else: the flow that
    /// claims it, else the organisation's catch-all, because a business number with no flow behind it is
    /// answered like a carrier's DID with none. A number nobody bound, a number that is none, and a bound
    /// number nothing answers on are refused 404 and never routed on: Meta is a known peer, so it is owed the
    /// final response rather than silence, and this branch never places a call out (a WhatsApp caller is no
    /// registered phone, so nothing here reaches an outbound flow).
    async fn resolve_whatsapp(
        &self,
        number: &str,
        now: Timestamp,
    ) -> Result<Resolution, siphon_pbx_core::Error> {
        let Some(dialled) = whatsapp::delivered_number(number) else {
            tracing::warn!(
                number,
                "a call from WhatsApp names a number that is no business number; refusing it 404"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let Some(tenant) = whatsapp::by_number(&self.database, &dialled).await? else {
            tracing::warn!(
                number = dialled,
                "a call from WhatsApp names a number no organisation takes WhatsApp calls on; refusing \
                 it 404"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let live = match flows::live_for_number(&self.database, &dialled).await? {
            Some(claimed) if claimed.tenant == tenant => Some(claimed),
            Some(claimed) => {
                // Numbers are unique across the deployment and a flow may claim only its own
                // organisation's, so a claim by another is a corrupt state. Refused rather than run: the
                // call is this organisation's by its binding, and the other's flow must not take it.
                tracing::error!(
                    number = dialled,
                    organisation = %tenant,
                    claimed_by = %claimed.tenant,
                    "a flow of another organisation claims a number an organisation takes WhatsApp calls \
                     on; refusing the call 404"
                );
                return Ok(Resolution::Unknown { peer: Peer::Known });
            }
            None => flows::live_catch_all(&self.database, &tenant).await?,
        };
        let Some(live) = live else {
            tracing::info!(
                organisation = %tenant,
                number = dialled,
                "a call from WhatsApp reached a number no flow of the organisation answers on and the \
                 organisation has no catch-all; refusing it 404"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let directory = self.load_directory(&live.tenant, now).await?;
        tracing::info!(
            organisation = %live.tenant,
            number = dialled,
            "a call from WhatsApp resolved to the organisation's flow"
        );
        Ok(Resolution::Live {
            tenant: live.tenant,
            flow_id: Some(live.flow_id),
            version: live.version,
            flow: Arc::new(live.document),
            directory: Arc::new(directory),
            caller: CallerOrigin::WhatsApp,
            caller_extension: None,
            ims: None,
            teams: None,
            routed: matched_number(&dialled),
        })
    }

    /// A call an S-CSCF handed over: the served user says which organisation and extension it is for,
    /// and the session case which side of the call that extension is on.
    ///
    /// **Terminating:** the extension is being called. The flow is the one the organisation published for
    /// the user's own number (their MSISDN is their DDI), and without one the extension is rung — which,
    /// on its IMS line, rings every device the S-CSCF holds a registration for.
    ///
    /// **Originating:** the extension is calling. The dialled number is read the way a registered desk
    /// phone's is — a feature code, a number a flow claims, a colleague's extension — and anything else
    /// goes out through the organisation's outbound flow, whose caller-ID policy is then what the call
    /// presents. An organisation with no outbound flow has no policy to apply, so the session goes on
    /// unchanged rather than leaving a mobile unable to call out at all.
    async fn resolve_isc(
        &self,
        number: &str,
        request: &IscRequest,
        now: Timestamp,
    ) -> Result<Resolution, siphon_pbx_core::Error> {
        let return_route = request.return_route(&self.isc.own_host);
        if return_route.is_empty() {
            tracing::error!(
                served_user = request.served_user,
                route = ?request.route,
                own_host = self.isc.own_host,
                "an S-CSCF handed a call over with no Route below this server's own, so it cannot be \
                 sent back; refusing it"
            );
            return Ok(Resolution::IscWithoutReturnRoute);
        }
        let line = match ServedIdentity::parse(&request.served_user) {
            Some(identity) => ims_lines::served(&self.database, &identity).await?,
            None => None,
        };
        let Some(line) = line else {
            tracing::info!(
                served_user = request.served_user,
                policy = ?self.isc.unknown_served_user,
                "an S-CSCF handed over a call for a served user no organisation has an IMS line for"
            );
            return Ok(match self.isc.unknown_served_user {
                UnknownServedUser::Reject => Resolution::Unknown { peer: Peer::Known },
                UnknownServedUser::Continue => Resolution::ContinueSession {
                    onward: continue_leg(request, return_route),
                },
            });
        };
        // A disabled organisation's line takes no call either way, terminating or originating, whatever the
        // call would have reached.
        if tenants::is_disabled(&self.database, &line.tenant).await? {
            return Ok(Resolution::OrganisationDisabled {
                tenant: line.tenant,
            });
        }
        let ims_domain = tenants::ims_domain(&self.database, &line.tenant).await?;
        let session = ImsSession::new(
            request,
            return_route.clone(),
            line.extension.clone(),
            line.impu.clone(),
            ims_domain,
        );
        let tenant = line.tenant;
        // **A request to the organisation's conference factory is not a number dialled** (TS 24.605
        // §5.3.1.2). The handset's INVITE to it opens the conference, and the REFERs that follow name the
        // focus the core answered with, so the Request-URI has to reach the core exactly as it came: no flow
        // runs, nothing is rewritten into `sip:<number>@<IMS domain>;user=phone`, and the legs keep the
        // route set and return path of any session the PBX hands back. Settled before every lookup below,
        // so that no flow, feature code or extension of the same spelling can claim it. Only an originating
        // session: a terminating one is a call to the user, and the factory is where the user calls.
        if matches!(request.session_case, SessionCase::Originating)
            && let Some(factory) = tenants::conference_factory_uri(&self.database, &tenant).await?
            && ims_lines::is_conference_factory(&factory, &request.request_uri)
        {
            tracing::info!(
                organisation = %tenant,
                extension = line.extension.as_str(),
                "an IMS line called the conference factory; the session goes on unchanged"
            );
            return Ok(Resolution::ContinueSession {
                onward: continue_leg(request, return_route),
            });
        }
        let directory = self.load_directory(&tenant, now).await?;
        match request.session_case {
            SessionCase::Terminating => {
                // Another of the organisation's own IMS lines calling is recorded as that extension's
                // call; anybody else is a caller from outside.
                let caller_extension = match request
                    .asserted_identity
                    .as_deref()
                    .and_then(ServedIdentity::parse)
                {
                    Some(identity) => ims_lines::served(&self.database, &identity)
                        .await?
                        .filter(|caller| caller.tenant == tenant)
                        .map(|caller| caller.extension),
                    None => None,
                };
                let claimed = match &line.msisdn {
                    Some(msisdn) => flows::live_for_number(&self.database, msisdn)
                        .await?
                        // A DID leads to one flow on the whole system, so this can only fail to match
                        // through a misconfiguration; another organisation's flow is never the answer.
                        .filter(|live| live.tenant == tenant),
                    None => None,
                };
                let (flow_id, version, flow) = match claimed {
                    Some(live) => (Some(live.flow_id), live.version, live.document),
                    None => (None, 0, auto_ring_flow(line.extension.as_str(), &directory)),
                };
                Ok(Resolution::Live {
                    tenant,
                    flow_id,
                    version,
                    flow: Arc::new(flow),
                    directory: Arc::new(directory),
                    caller: CallerOrigin::Elsewhere,
                    caller_extension,
                    ims: Some(session),
                    teams: None,
                    routed: None,
                })
            }
            SessionCase::Originating => {
                let extension = line.extension;
                let live = |flow_id, version, flow: Flow, directory| Resolution::Live {
                    tenant: tenant.clone(),
                    flow_id,
                    version,
                    flow: Arc::new(flow),
                    directory: Arc::new(directory),
                    // An IMS endpoint signals an address its media really comes from: its access network
                    // and the P-CSCF see to that, so it is not one of our own phones behind NAT.
                    caller: CallerOrigin::Elsewhere,
                    caller_extension: Some(extension.clone()),
                    ims: Some(session.clone()),
                    teams: None,
                    routed: None,
                };
                // The same lookup a registered phone's dial gets. A pickup code found here still meets the
                // Pick up block's own gate, which admits only the system's registered phones, so an IMS
                // line dialling one is refused there with that reason logged.
                if let Some(dialled) =
                    feature_codes::lookup_dialled(&self.database, &tenant, number).await?
                {
                    return Ok(live(None, 0, feature_code_flow(&dialled), directory));
                }
                if let Some((flow_id, published)) = self.emergency_call_out(&tenant, number).await?
                {
                    return Ok(live(
                        Some(flow_id),
                        published.version,
                        published.document,
                        directory,
                    ));
                }
                if let Some(claimed) = flows::live_for_number(&self.database, number).await? {
                    let directory = if claimed.tenant == tenant {
                        directory
                    } else {
                        self.load_directory(&claimed.tenant, now).await?
                    };
                    let caller_extension = (claimed.tenant == tenant).then(|| extension.clone());
                    return Ok(Resolution::Live {
                        tenant: claimed.tenant,
                        flow_id: Some(claimed.flow_id),
                        version: claimed.version,
                        flow: Arc::new(claimed.document),
                        directory: Arc::new(directory),
                        caller: CallerOrigin::Elsewhere,
                        caller_extension,
                        ims: Some(session.clone()),
                        teams: None,
                        routed: None,
                    });
                }
                if extensions::exists(&self.database, &tenant, number).await? {
                    let flow = auto_ring_flow(number, &directory);
                    return Ok(live(None, 0, flow, directory));
                }
                // A colleague dialled by their own number rather than their extension, which is how a
                // mobile dials anyone in its contacts. Rung as the short dial would be, so the
                // colleague sees who is calling; sent out, the outbound flow's caller-ID policy would
                // show them the company number. Only a line of this organisation: anyone else's number
                // is an outside number, whoever hosts it.
                if let Some(msisdn) = dialled_e164(directory.number_plan(), number) {
                    let colleague = ims_lines::served(
                        &self.database,
                        &ServedIdentity {
                            impu: None,
                            msisdn: Some(msisdn),
                        },
                    )
                    .await?
                    .filter(|colleague| colleague.tenant == tenant);
                    if let Some(colleague) = colleague {
                        let flow = auto_ring_flow(colleague.extension.as_str(), &directory);
                        return Ok(live(None, 0, flow, directory));
                    }
                }
                // The line's extension is the caller: its own outbound flow when it names one.
                let outbound =
                    match organisation::outbound_flow_for(&self.database, &tenant, &extension)
                        .await?
                    {
                        Some(flow_id) => flows::live_by_id(&self.database, &tenant, &flow_id)
                            .await?
                            .map(|published| (flow_id, published)),
                        None => None,
                    };
                match outbound {
                    Some((flow_id, published)) => Ok(live(
                        Some(flow_id),
                        published.version,
                        published.document,
                        directory,
                    )),
                    None => {
                        tracing::info!(
                            organisation = %tenant,
                            extension = extension.as_str(),
                            "an IMS line dialled a number nothing here claims and the organisation has \
                             no outbound flow; the session goes on unchanged"
                        );
                        Ok(Resolution::ContinueSession {
                            onward: continue_leg(request, return_route),
                        })
                    }
                }
            }
        }
    }

    /// The calling organisation's published outbound flow, when `number` is one of its plan's emergency
    /// numbers: where a call of one of its own callers to the emergency services goes, **before** any flow
    /// claim and before its own extensions are looked at.
    ///
    /// Why first: a number a flow claims is matched for every organisation's phones (a number leads to one
    /// flow on the whole system), so a claim on 112 anywhere, including one published before publishing
    /// refused it, would otherwise take this organisation's emergency calls; and an extension numbered like
    /// one would ring a desk. Sent out, the call reaches the outbound flow, whose Destination block reads
    /// the same plan and takes its `emergency` port.
    ///
    /// `None`, and the call routes exactly as it did before this existed, when the organisation has no
    /// plan (one created before plans were required: nothing says which numbers are emergency numbers), when
    /// the number is not one of the plan's, or when it has no published outbound flow (nothing here can
    /// place the call at all, so a claim or an extension is no worse than the refusal the caller would
    /// otherwise get; it is logged as a warning, because an organisation in that state cannot reach the
    /// emergency services from its phones).
    async fn emergency_call_out(
        &self,
        tenant: &TenantId,
        number: &str,
    ) -> Result<Option<(FlowId, flows::LiveFlow)>, siphon_pbx_core::Error> {
        let Some(plan) = organisation::dialling_plan(&self.database, tenant).await? else {
            return Ok(None);
        };
        if !dials_an_emergency_number(&plan, number) {
            return Ok(None);
        }
        // **Always the organisation's flow, never an extension's own**: an extension's flow is there to
        // restrict it, and a restriction must never be able to stand between a caller and the emergency
        // services. The organisation's flow is the one whose `emergency` port is vetted at publish.
        let Some(flow_id) = organisation::outbound_flow(&self.database, tenant).await? else {
            tracing::warn!(
                organisation = %tenant,
                number,
                "one of the organisation's callers dialled an emergency number, and it has no outbound \
                 flow to place the call through"
            );
            return Ok(None);
        };
        let Some(published) = flows::live_by_id(&self.database, tenant, &flow_id).await? else {
            tracing::warn!(
                organisation = %tenant,
                number,
                flow = flow_id.as_str(),
                "one of the organisation's callers dialled an emergency number, and its outbound flow has \
                 never been published"
            );
            return Ok(None);
        };
        tracing::info!(
            organisation = %tenant,
            number,
            "an emergency number dialled by one of the organisation's own callers goes out through its \
             outbound flow, whatever else claims it"
        );
        Ok(Some((flow_id, published)))
    }

    /// Who a source is, for a call nothing can route, once the registrar has already said no binding
    /// of its own owns it, and the organisation whose own numbers such a call may be one of. Split out so
    /// the resolver does not ask the registrar the same question twice: a swept number reaches here
    /// having already been looked up.
    ///
    /// The organisations are `None` unless the call arrived over a trunk configured at that address; then
    /// they are every organisation with a trunk there ([`trunks::organisations_at`]), one for a carrier
    /// only one organisation uses, several for a carrier they share. They are asked for only once the
    /// source is known to be a configured peer, so the sweep — which is a stranger — never pays for the
    /// second lookup.
    async fn unregistered_peer(
        &self,
        source: CallSource<'_>,
        now: Timestamp,
    ) -> Result<(Peer, Option<trunks::OrganisationsAt>), siphon_pbx_core::Error> {
        let Some(address) = source.address else {
            // The handover said nothing about where the call came from, so there is nothing to tell a
            // carrier from a stranger by. Answering costs one response; silencing a carrier costs it
            // retrying and then marking us down, so what cannot be told apart is answered.
            return Ok((Peer::Known, None));
        };
        Ok(
            match trunks::peer_at(&self.database, &self.trunk_hosts, address, now).await? {
                trunks::PeerAt::Trunk { .. } => (
                    Peer::Known,
                    Some(
                        trunks::organisations_at(&self.database, &self.trunk_hosts, address, now)
                            .await?,
                    ),
                ),
                trunks::PeerAt::Stranger => (Peer::Stranger, None),
                trunks::PeerAt::Unsettled(why) => {
                    // Fail open: a carrier whose name is not currently resolved must not be silenced. At
                    // debug because this is the swept path — the task that resolves the hosts warns about
                    // the same fact once a sweep, which is where an operator will read it.
                    tracing::debug!(
                        %address,
                        %why,
                        "a call from a source nothing else recognises is refused rather than dropped"
                    );
                    (Peer::Known, None)
                }
            },
        )
    }

    /// Which of the organisations' phones is calling, if one is: the extension that registered the
    /// connection the INVITE arrived on, or else the one the INVITE proved it is with a digest.
    ///
    /// **The digest is the second way, for a phone on another connection.** A phone that opened a new
    /// connection for its call (a softphone that resolved the SIP domain again and reached the other node,
    /// or one whose connection dropped) matches no binding, and siphon-sip's script challenges exactly that
    /// INVITE and hands the call over with the identity it proved. The organisation is the realm's and the
    /// extension must be one of it that may register ([`registrations::extension_by_digest`]).
    async fn caller_of(
        &self,
        source: CallSource<'_>,
    ) -> Result<Option<(TenantId, ExtensionId)>, siphon_pbx_core::Error> {
        if let Some(binding) = source.binding
            && let Some(caller) =
                registrations::extension_by_source(&self.database, binding).await?
        {
            return Ok(Some(caller));
        }
        match source.authenticated {
            Some(digest) => {
                registrations::extension_by_digest(&self.database, digest.user, digest.realm).await
            }
            None => Ok(None),
        }
    }

    /// What a dialled number leads to, before [`FlowResolver::resolve`] refuses a disabled organisation's.
    async fn resolve_any(
        &self,
        number: &str,
        domain: Option<&str>,
        source: CallSource<'_>,
        isc: Option<&IscRequest>,
        asserted_caller: Option<&str>,
        now: Timestamp,
    ) -> Result<Resolution, siphon_pbx_core::Error> {
        // ── A call from Microsoft Teams: one of Microsoft's sources, to an organisation's derived
        // trunk. **Both halves are required.** The source alone does not say which organisation; the
        // Request-URI host alone is the sender's to write, so from anywhere else it counts for nothing
        // and the call is routed below exactly as it would be without it — which drops a stranger.
        if let Some(label) = self.teams.label_of(source.address, domain) {
            return self
                .resolve_teams(number, label, asserted_caller, now)
                .await;
        }
        // ── A call from WhatsApp: from one of Meta's networks, to a business number. Before the trunk path
        // and everything that reads who is registered: Meta's networks are trusted for this and for nothing
        // else, and a call from them is never one of an organisation's phones or carriers.
        //
        // **Unless the connection is one of the organisation's own phones'.** The networks are a source test,
        // and a registration is the one thing on this path that has checked a credential: a phone that
        // registered over a connection from inside them (a deployment whose proxy and phones share an address
        // with the configured networks, or an operator who named a range that holds a phone) places its calls
        // as the organisation's phone, and Meta registers nothing. Asked only for a source inside the
        // networks, so an ordinary call costs no lookup for it.
        if self.whatsapp.is_from_meta(source.address) && self.caller_of(source).await?.is_none() {
            return self.resolve_whatsapp(number, now).await;
        }
        // ── A call an S-CSCF handed over on ISC, settled before anything reads the source.
        //
        // **Only from a configured S-CSCF**, and that is the whole of the trust: `P-Served-User` is
        // a header anybody can write, and believed from anywhere else it would let a stranger name
        // any organisation's user and have that user's flow — and their outbound calling — run for
        // them. From any other source the header is ignored and the call is routed exactly as it
        // would be without it.
        if let Some(request) = isc
            && self.isc.trusts(source.address)
        {
            return self.resolve_isc(number, request, now).await;
        }
        // Who is calling is settled first, because two branches below need it: it decides which
        // organisation an internal number is looked up in, and it is the gate on a call going out at
        // all, which is the one branch that spends money. The only thing that says who is calling is
        // the connection the INVITE arrived on, or the digest it answered when it came on another one
        // ([`DatabaseResolver::caller_of`]). A phone that dials `sip:202@<the server's address>` instead of
        // the organisation's SIP domain is still calling 202, and a Request-URI host is the sender's to
        // write anyway.
        let caller = self.caller_of(source).await?;
        // **Over WebSocket, only a registered browser or a web-call token reaches a flow.** WebSocket is how a
        // browser calls, and a page on the internet can open one to this PBX and dial any number a flow claims;
        // a carrier delivering a DID does not come that way. A WebSocket source that is no registration's is
        // therefore a stranger for everything below, and is dropped like any other: its call neither says
        // whether the number exists nor reaches the flow behind it. A browser with a token never gets here
        // (`web_call` settles it first), a registered browser has a `caller`, and carriers over UDP, TCP and
        // TLS are not judged by this.
        if caller.is_none() && source.binding.is_some_and(registrations::is_browser_source) {
            return Ok(Resolution::Unknown {
                peer: Peer::Stranger,
            });
        }
        // A phone of a disabled organisation places no call at all: not out, not internal, not to another
        // organisation's number, not a feature code. Checked here, before any of those branches, because
        // the gate in `resolve` only sees the organisation the call reached, which for a call to another
        // organisation's number is not the caller's.
        if let Some((tenant, _)) = &caller
            && tenants::is_disabled(&self.database, tenant).await?
        {
            return Ok(Resolution::OrganisationDisabled {
                tenant: tenant.clone(),
            });
        }
        // A stored flow claims the number, and anyone may have dialled it — one of our phones on an
        // internal number, or a carrier delivering a call to a DID. Which it was still matters: the
        // flow may place a call out, and the caller's leg is anchored under that dial's profile.
        let origin = match (caller.as_ref(), source.binding) {
            (Some(_), Some(binding)) if registrations::is_browser_source(binding) => {
                CallerOrigin::RegisteredBrowser
            }
            (Some(_), _) => CallerOrigin::RegisteredPhone,
            (None, _) => CallerOrigin::Elsewhere,
        };
        // ── A feature code comes first, and only ever for one of the organisation's own phones.
        //
        // **Why first.** It cannot collide with anything below it, so the order is not what makes
        // this safe — a code must begin with `*` or `#` (`feature_codes::check_code`), and every
        // other claim in this function is digits: a flow's number goes through the validator's
        // `is_dialable` (an optional `+` then digits), an extension is 2 to 6 digits and a block of
        // numbers 7 to 15. `a_feature_code_can_never_be_a_number` holds those apart across the
        // crate boundary. It is first because it is the cheapest: `lookup` returns without a query
        // for anything not shaped like a code, which is every ordinary call.
        //
        // **Why only a registered phone, and keyed on that phone's own organisation.** This is the
        // whole of the feature's security. A feature code changes the organisation's configuration,
        // so the one thing it must not be is reachable by a stranger — and the Request-URI's host,
        // which is the other way to guess at an organisation here, is spoofable: anybody on the
        // internet can send `INVITE sip:*72@pbx.example.com`. The registrar is the only thing on
        // this path that has checked a credential, so a code is read against the organisation whose
        // registration the call came from and against no other. A call from a carrier, from an
        // unregistered source, or from a phone of a *different* organisation finds no code here and
        // falls through to the number lookup, where `*72` matches nothing and the call is refused
        // exactly as it is today.
        if let Some((tenant, extension)) = &caller
            && let Some(dialled) =
                feature_codes::lookup_dialled(&self.database, tenant, number).await?
        {
            let directory = self.load_directory(tenant, now).await?;
            let flow = feature_code_flow(&dialled);
            tracing::info!(
                organisation = %tenant,
                extension = extension.as_str(),
                code = dialled.code.code.as_str(),
                // What was dialled after the code, for an action that takes a target. Logged
                // because `*8` and `*8201` are one row and two very different calls.
                argument = dialled.argument.as_deref(),
                "a registered phone dialled one of the organisation's feature codes"
            );
            return Ok(Resolution::Live {
                tenant: tenant.clone(),
                flow_id: None,
                version: 0,
                flow: Arc::new(flow),
                directory: Arc::new(directory),
                caller: origin,
                caller_extension: Some(extension.clone()),
                ims: None,
                teams: None,
                routed: None,
            });
        }
        // An emergency number of the calling phone's own organisation, before any claim: see
        // `emergency_call_out`. Only for a registered phone, since only its organisation's plan says what
        // the number means; a carrier delivering 112 to us is a call coming in, not one going out.
        if let Some((tenant, extension)) = &caller
            && let Some((flow_id, published)) = self.emergency_call_out(tenant, number).await?
        {
            let directory = self.load_directory(tenant, now).await?;
            return Ok(Resolution::Live {
                tenant: tenant.clone(),
                flow_id: Some(flow_id),
                version: published.version,
                flow: Arc::new(published.document),
                directory: Arc::new(directory),
                caller: origin,
                caller_extension: Some(extension.clone()),
                ims: None,
                teams: None,
                routed: None,
            });
        }
        if let Some(live) = flows::live_for_number(&self.database, number).await? {
            let directory = self.load_directory(&live.tenant, now).await?;
            let caller_extension = own_extension(caller.as_ref(), &live.tenant);
            return Ok(Resolution::Live {
                tenant: live.tenant,
                flow_id: Some(live.flow_id),
                version: live.version,
                flow: Arc::new(live.document),
                directory: Arc::new(directory),
                caller: origin,
                caller_extension,
                ims: None,
                teams: None,
                // A flow claims the number, named or inside a block, so the dialled number is the claimed one
                // under either spelling.
                routed: matched_number(number),
            });
        }
        // No stored flow claims the number.
        if let Some((tenant, extension)) = &caller
            && extensions::exists(&self.database, tenant, number).await?
        {
            let directory = self.load_directory(tenant, now).await?;
            let flow = auto_ring_flow(number, &directory);
            return Ok(Resolution::Live {
                tenant: tenant.clone(),
                flow_id: None,
                version: 0,
                flow: Arc::new(flow),
                directory: Arc::new(directory),
                caller: origin,
                caller_extension: Some(extension.clone()),
                ims: None,
                teams: None,
                routed: None,
            });
        }
        // An extension is rung directly by two kinds of caller only: one of the organisation's own
        // registered phones (the branch above) and a call arriving from the address of a trunk
        // configured for **that** organisation, which is how a carrier delivers an extension.
        //
        // **Why.** siphon-pbx never digest-challenges an INVITE: the only thing that identifies the
        // caller is the source of the connection. The Request-URI host is the sender's to write and so
        // is the From, so "addressed to the organisation's domain" proves nothing, and ringing on it
        // let anybody on the internet make a desk phone ring. Anything else, a stranger, a carrier of
        // another organisation, a phone of another organisation, falls through to exactly what an
        // unidentified caller gets: `Unknown` (a stranger dropped, a known peer refused).
        //
        // **A carrier several organisations share does not ring either**: the address names more than one
        // organisation, so it cannot show the call is this one's, and a desk phone is rung only for the one
        // organisation at the address.
        //
        // **Unsettled trunk hosts do not ring.** `owner_at` marks the owner unsettled while a DNS-named
        // trunk host is unresolved, because the address cannot be shown to be this organisation's alone.
        // Only a settled owner rings (the catch-all below, which serves only the organisation's own
        // numbers, takes an unsettled one; a desk phone is not safe to ring on that evidence). That is
        // refused rather than rung, and `unregistered_peer` below turns the same `Unsettled` into
        // `Peer::Known`, so the caller is *answered* (a carrier whose name is momentarily unresolved
        // is told no, not silenced) while the desk phone stays quiet. The fail-open there decides only
        // between a response and silence; it never grants a ring.
        if let Some(domain) = domain.and_then(|host| Hostname::parse(host).ok())
            && let Some(tenant) = tenants::with_sip_domain(&self.database, &domain).await?
            && extensions::exists(&self.database, &tenant, number).await?
            && caller.is_none()
            && self
                .unregistered_peer(source, now)
                .await?
                .1
                .is_some_and(|at| {
                    at.settledness == trunks::Settledness::Settled
                        && at.organisations.len() == 1
                        && at.organisations.contains(&tenant)
                })
        {
            let directory = self.load_directory(&tenant, now).await?;
            let flow = auto_ring_flow(number, &directory);
            return Ok(Resolution::Live {
                tenant,
                flow_id: None,
                version: 0,
                flow: Arc::new(flow),
                directory: Arc::new(directory),
                // Reached only for a call from this organisation's own trunk, so the caller is
                // not one of its phones.
                caller: CallerOrigin::Elsewhere,
                caller_extension: None,
                ims: None,
                teams: None,
                routed: None,
            });
        }
        // **A registering trunk's own identity names its one number.** A carrier delivering to the contact a
        // trunk registered often writes the registration's identity as the Request-URI user, which no flow
        // claims. Where that is exactly what it is and the trunk holds exactly one number, the call is to
        // that number: a flow that claims it runs, else the catch-all below, and `routed` names it. Only for
        // a call no registration owns (a carrier's), and only after nothing claimed the user as written.
        // See `trunks::sole_number_of_registration_identity` for every case that is left as it was.
        let identity_number = match (caller.as_ref(), source.address) {
            (None, Some(address)) => {
                trunks::sole_number_of_registration_identity(
                    &self.database,
                    &self.trunk_hosts,
                    address,
                    now,
                    number,
                )
                .await?
            }
            _ => None,
        };
        if let Some(stood_for) = identity_number.as_deref()
            && let Some(live) = flows::live_for_number(&self.database, stood_for).await?
        {
            let directory = self.load_directory(&live.tenant, now).await?;
            return Ok(Resolution::Live {
                tenant: live.tenant,
                flow_id: Some(live.flow_id),
                version: live.version,
                flow: Arc::new(live.document),
                directory: Arc::new(directory),
                caller: origin,
                caller_extension: None,
                ims: None,
                teams: None,
                routed: matched_number(stood_for),
            });
        }
        // Nothing here answers on that number, so it is a call going out, which we pay for. It is
        // placed only for a caller tied to a live registration; an unidentified caller reaches
        // nothing, whatever it wrote in its From or Request-URI.
        let Some((tenant, extension)) = caller else {
            // No registration owns the source and nothing here answers on the number, so the only
            // relationship left that could make this call worth a response is a trunk configured
            // at its address. This is the path a swept number takes, and the only extra lookup it
            // costs — the registrar has already answered above.
            let (peer, at) = self.unregistered_peer(source, now).await?;
            // A number of the organisation's own that none of its flows claims: the last and least
            // specific claim, and the one that stops a carrier being told `404` for a number the
            // organisation really has. Reached only for a call that came in over that one
            // organisation's trunk, so a stranger's call ends exactly as it did before — the drop
            // above still wins, because a stranger never has an organisation here.
            //
            // **Otherwise the dialled number decides.** When the address is not one settled
            // organisation's alone — a carrier several organisations buy from, or one organisation while
            // a trunk host elsewhere is unresolved and could be at this very address — the catch-all is
            // taken only by the organisation that owns the dialled number, and only if it has a trunk at
            // this address. Numbers are unique system-wide, so such a call is that organisation's
            // whichever trunk carried it, and another organisation's number can never leak into its
            // catch-all.
            let owner = match at {
                Some(at)
                    if at.settledness == trunks::Settledness::Settled
                        && at.organisations.len() == 1 =>
                {
                    at.organisations.into_iter().next()
                }
                Some(at) if !at.organisations.is_empty() => {
                    let connection = self.database.get().await?;
                    numbers::owner(&*connection, identity_number.as_deref().unwrap_or(number))
                        .await?
                        .filter(|owner| at.organisations.contains(owner))
                }
                _ => None,
            };
            if let Some(owner) = owner
                && let Some(live) = flows::live_catch_all(&self.database, &owner).await?
            {
                let directory = self.load_directory(&live.tenant, now).await?;
                // Matched only when the number is one the organisation owns: a call that reached its
                // catch-all by the trunk alone matched no number.
                let dialled = identity_number.as_deref().unwrap_or(number);
                let routed =
                    if numbers::owns(&*self.database.get().await?, &live.tenant, dialled).await? {
                        matched_number(dialled)
                    } else {
                        None
                    };
                return Ok(Resolution::Live {
                    tenant: live.tenant,
                    flow_id: Some(live.flow_id),
                    version: live.version,
                    flow: Arc::new(live.document),
                    directory: Arc::new(directory),
                    // This branch is reached only because no registration owns the source.
                    caller: CallerOrigin::Elsewhere,
                    caller_extension: None,
                    ims: None,
                    teams: None,
                    routed,
                });
            }
            return Ok(Resolution::Unknown { peer });
        };
        // A number shaped like one of the organisation's own extensions, which nothing above claimed, is
        // a wrong extension and not a call out: it must never reach a trunk.
        if self.is_a_wrong_extension(&tenant, number).await? {
            tracing::info!(
                organisation = %tenant,
                extension = extension.as_str(),
                dialled = number,
                "an extension dialled a short number that is nobody's extension; refusing it rather than \
                 sending it out"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        }
        // The extension's own outbound flow when it names one, else the organisation's.
        let Some(flow_id) =
            organisation::outbound_flow_for(&self.database, &tenant, &extension).await?
        else {
            tracing::info!(
                organisation = %tenant,
                extension = extension.as_str(),
                "an extension dialled out, but neither it nor the organisation has an outbound flow"
            );
            // One of our own phones: its user hears nothing unless the call is answered.
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let Some(live) = flows::live_by_id(&self.database, &tenant, &flow_id).await? else {
            tracing::warn!(
                organisation = %tenant,
                extension = extension.as_str(),
                flow = flow_id.as_str(),
                "the outbound flow this extension's calls run has never been published"
            );
            return Ok(Resolution::Unknown { peer: Peer::Known });
        };
        let directory = self.load_directory(&tenant, now).await?;
        Ok(Resolution::Live {
            tenant,
            flow_id: Some(flow_id),
            version: live.version,
            flow: Arc::new(live.document),
            directory: Arc::new(directory),
            // A call out is placed only for a caller tied to a live registration, which is the
            // guard a few lines above: so this flow's caller is one of our own registered clients, a
            // desk phone or a browser, and the organisation whose outbound flow it is is its own.
            caller: origin,
            caller_extension: Some(extension),
            ims: None,
            teams: None,
            routed: None,
        })
    }
}

/// A number the lookup matched, in E.164, or `None` where it has no E.164 form (a short number, an extension).
///
/// Read with the one function a delivered number is read with everywhere (`delivered_e164`), and with no
/// dialling plan: a number matched here was matched as the digits it was delivered in, either spelling, so
/// only the leading `+` is ever added.
fn matched_number(number: &str) -> Option<String> {
    siphon_pbx_flow::numbers::delivered_e164(None, number)
}

impl DatabaseResolver {
    /// The refusal a call that reached `tenant` is met with, or `None` when it may go on: the deployment's
    /// country and network rules first, then whether the organisation is disabled, then its own address
    /// rules, in that order.
    ///
    /// **The one gate on the organisation a call reaches.** Every way a call can land in a flow (a number, a
    /// block, a catch-all, an extension rung directly, a feature code, the outbound flow, an IMS line's
    /// session, a web-call token) comes through here naming its organisation, so checking that one field
    /// here refuses all of them, including any branch added later. Only that organisation's rules are read:
    /// a call that lands in organisation B is never read against organisation A's. Every source is judged, a
    /// carrier's, Microsoft's, an S-CSCF's and a browser's included, because the rule is the organisation's
    /// own choice about its own calls. The deployment's rules come first because they are the operator's
    /// and the same everywhere; a call that reached nothing is not judged by them, because it is refused or
    /// dropped anyway, and answering a stranger's probe 403 would undo the silence it is met with.
    async fn gate(
        &self,
        tenant: &TenantId,
        source: CallSource<'_>,
    ) -> Result<Option<Resolution>, siphon_pbx_core::Error> {
        let geo = self.geo.decide(&self.database, source.address).await?;
        if let Verdict::Refused(refused_by) = geo.verdict {
            return Ok(Some(Resolution::GeoRefused {
                tenant: tenant.clone(),
                address: source.address,
                placement: geo.placement,
                refused_by,
            }));
        }
        if tenants::is_disabled(&self.database, tenant).await? {
            return Ok(Some(Resolution::OrganisationDisabled {
                tenant: tenant.clone(),
            }));
        }
        Ok(
            match self
                .access_rules
                .decide_source(&self.database, tenant, source.address)
                .await?
            {
                Decision::Allowed => None,
                Decision::Refused => Some(Resolution::AccessRefused {
                    tenant: tenant.clone(),
                    address: source.address,
                }),
            },
        )
    }

    /// Whether `number`, dialled by one of the organisation's own phones, is shaped like one of its
    /// extensions. Asked only after every claim on the number has been tried, so a `true` means nobody
    /// owns it.
    ///
    /// The one place that decides which unclaimed numbers a phone may not send out as a call. An
    /// organisation with no dialling plan has no extension length to read the number against and is
    /// asked nothing. An organisation with a trunk set to carry extensions is asked nothing either: the
    /// number is for the other phone system behind it, so it falls through to the outbound flow, which
    /// decides and never places it over a trunk that does not carry extensions.
    async fn is_a_wrong_extension(
        &self,
        tenant: &TenantId,
        number: &str,
    ) -> Result<bool, siphon_pbx_core::Error> {
        let Some(plan) = organisation::dialling_plan(&self.database, tenant).await? else {
            return Ok(false);
        };
        if trunks::any_carries_extensions(&self.database, tenant).await? {
            return Ok(false);
        }
        Ok(siphon_pbx_flow::numbers::read(&plan, number).destination
            == siphon_pbx_flow::numbers::Destination::Internal)
    }
}

impl LiveFlows for DatabaseResolver {
    fn live_flow<'a>(&'a self, tenant: &'a TenantId, flow: &'a FlowId) -> LiveFlowFuture<'a> {
        Box::pin(async move {
            Ok(flows::live_by_id(&self.database, tenant, flow)
                .await?
                .map(|live| LiveFlowVersion {
                    version: live.version,
                    flow: Arc::new(live.document),
                }))
        })
    }
}

impl DatabaseResolver {
    /// Whether a call from `address` comes from a source this deployment trusts for what it is: an S-CSCF,
    /// Microsoft's Teams edge, Meta's, or another node of the cluster. Such a call is routed by that trust and
    /// is never asked for a phone's credential, whatever its From names (a hop carries the caller's own
    /// address-of-record in it).
    fn is_trusted_peer(&self, address: Option<std::net::IpAddr>) -> bool {
        let Some(address) = address else {
            return false;
        };
        self.isc.trusts(Some(address))
            || self.whatsapp.is_from_meta(Some(address))
            || self
                .teams
                .trusted
                .iter()
                .any(|network| network.contains(address))
            || self
                .cluster
                .networks
                .iter()
                .any(|network| network.contains(address))
    }

    /// The answer of [`InviteCallers::check`], see there.
    async fn invite_check(
        &self,
        binding: Option<&str>,
        address: Option<std::net::IpAddr>,
        from_host: &str,
        now: Timestamp,
    ) -> Result<InviteCheck, siphon_pbx_core::Error> {
        // Already a phone's own connection: the call is that phone's, and nothing is asked.
        if let Some(binding) = binding
            && registrations::extension_by_source(&self.database, binding)
                .await?
                .is_some()
        {
            return Ok(InviteCheck::Pass);
        }
        if self.is_trusted_peer(address) {
            return Ok(InviteCheck::Pass);
        }
        // A carrier may well write our domain in its From. While a trunk's host name is not resolved yet any
        // source may be that carrier, and is treated as one, as the call path does: challenging a carrier
        // would fail every call it delivers, and the phone's call is then answered as it was before.
        if let Some(address) = address
            && !matches!(
                trunks::peer_at(&self.database, &self.trunk_hosts, address, now).await?,
                trunks::PeerAt::Stranger
            )
        {
            return Ok(InviteCheck::Pass);
        }
        let Ok(host) = Hostname::parse(from_host) else {
            return Ok(InviteCheck::Pass);
        };
        Ok(
            match tenants::with_sip_domain(&self.database, &host).await? {
                Some(_) => InviteCheck::Challenge {
                    realm: host.as_str().to_owned(),
                },
                None => InviteCheck::Pass,
            },
        )
    }
}

impl InviteCallers for DatabaseResolver {
    fn check<'a>(
        &'a self,
        binding: Option<&'a str>,
        address: Option<std::net::IpAddr>,
        from_host: &'a str,
        now: Timestamp,
    ) -> CheckFuture<'a> {
        Box::pin(self.invite_check(binding, address, from_host, now))
    }
}

impl FlowResolver for DatabaseResolver {
    fn resolve<'a>(
        &'a self,
        number: &'a str,
        domain: Option<&'a str>,
        source: CallSource<'a>,
        isc: Option<&'a IscRequest>,
        asserted_caller: Option<&'a str>,
        now: Timestamp,
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            let resolution = self
                .resolve_any(number, domain, source, isc, asserted_caller, now)
                .await?;
            // **The one gate on the organisation a call reaches.** Every way a call can land in a flow (a
            // number a flow claims, a block, a catch-all, an extension rung directly, a feature code, the
            // outbound flow, an IMS line's session) comes out of `resolve_any` as `Live` naming its
            // organisation, so checking that one field here refuses all of them, including any branch added
            // later. The caller's own organisation is checked inside, where the registrar is asked.
            //
            // **The organisation's own access rules are checked here too, and for the same reason.** Only once
            // the call has resolved to its organisation, and only that organisation's rules: a call that lands
            // in organisation B is never read against organisation A's, so no organisation can refuse calls to
            // another. Every source is judged, a carrier's, Microsoft's and an S-CSCF's included, because the
            // rule is the organisation's own choice about its own calls. With PROXY protocol on the TLS hop the
            // source is the phone's own address, not the proxy's (`listen.tls[].proxy_protocol` in
            // `siphon_pbx_core::siphon_sip`).
            //
            // **The deployment's own country and network rules come first**, for every call that reached an
            // organisation, whoever's it is: they are the operator's and the same everywhere. A call that
            // reached nothing is not judged by them, because it is refused or dropped anyway, and answering a
            // stranger's probe 403 would undo the silence a call that reaches nothing is met with.
            let Resolution::Live { tenant, .. } = &resolution else {
                return Ok(resolution);
            };
            Ok(self.gate(tenant, source).await?.unwrap_or(resolution))
        })
    }

    fn web_call<'a>(
        &'a self,
        token: &'a str,
        domain: Option<&'a str>,
        dialled: &'a str,
        source: CallSource<'a>,
        node: &'a siphon_pbx_core::instances::NodeId,
        instance: Option<&'a str>,
        sip_call_id: &'a str,
        now: Timestamp,
    ) -> WebCallFuture<'a> {
        Box::pin(self.web_call_verdict(
            token,
            domain,
            dialled,
            source,
            node,
            instance,
            sip_call_id,
            now,
        ))
    }

    fn release_web_call<'a>(&'a self, id: &'a str, now: Timestamp) -> ReleaseFuture<'a> {
        Box::pin(self.release_web_call_row(id, now))
    }

    fn release_refused_reattach<'a>(
        &'a self,
        node: &'a siphon_pbx_core::instances::NodeId,
        sip_call_id: &'a str,
        now: Timestamp,
    ) -> ReleasedCountFuture<'a> {
        Box::pin(self.release_refused_reattach_row(node, sip_call_id, now))
    }

    fn peer<'a>(&'a self, source: CallSource<'a>, now: Timestamp) -> PeerFuture<'a> {
        Box::pin(async move {
            if self.caller_of(source).await?.is_some() {
                return Ok(Peer::Known);
            }
            // Meta is a peer this deployment was told to expect, so a call of its that reaches no flow is
            // owed the final response and not silence.
            if self.whatsapp.is_from_meta(source.address) {
                return Ok(Peer::Known);
            }
            // A call that dials no number cannot reach a flow at all, so which organisation its source
            // belongs to decides nothing here.
            Ok(self.unregistered_peer(source, now).await?.0)
        })
    }

    fn sip_domain<'a>(&'a self, tenant: &'a TenantId) -> SipDomainFuture<'a> {
        Box::pin(async move { tenants::sip_domain(&self.database, tenant).await })
    }

    fn ims_line<'a>(&'a self, tenant: &'a TenantId, extension: &'a str) -> ImsLineFuture<'a> {
        Box::pin(async move { ims_lines::for_extension(&self.database, tenant, extension).await })
    }

    fn app_domain(&self) -> Option<&str> {
        self.app_domain.as_deref()
    }

    fn teams_reach<'a>(&'a self, tenant: &'a TenantId, extension: &'a str) -> TeamsReachFuture<'a> {
        Box::pin(async move {
            let Some(line) = teams::for_extension(&self.database, tenant, extension).await? else {
                return Ok(TeamsReach::NotBound);
            };
            if self.teams.sbc_fqdn.is_none() {
                return Ok(TeamsReach::Unreachable(
                    "the extension is bound to a Teams user and this deployment is not a Microsoft Teams SBC",
                ));
            }
            let Some(label) = tenants::teams_label(&self.database, tenant).await? else {
                return Ok(TeamsReach::Unreachable(
                    "the extension is bound to a Teams user and the operator has given the organisation no \
                     Teams subdomain",
                ));
            };
            let Some(contact_host) = self.teams.derived_trunk(&label) else {
                return Ok(TeamsReach::Unreachable(
                    "this deployment is not a Microsoft Teams SBC",
                ));
            };
            // Every configured proxy, in order: a ring of this user alone hunts down them, and a parallel
            // ring takes the first. See `crate::control::TeamsLeg`.
            if self.teams.proxies.is_empty() {
                return Ok(TeamsReach::Unreachable(
                    "no Microsoft Teams proxy is configured",
                ));
            }
            Ok(TeamsReach::Reach(TeamsDestination {
                number: line.number,
                contact_host,
                proxies: self
                    .teams
                    .proxies
                    .iter()
                    .map(|proxy| (proxy.host.clone(), proxy.port))
                    .collect(),
                verify_server: self.teams.verify_server,
            }))
        })
    }

    fn registered_aor<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
    ) -> RegisteredAorFuture<'a> {
        Box::pin(async move { registrations::dial_aor(&self.database, tenant, number).await })
    }

    fn registered_targets<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
        now: Timestamp,
    ) -> RegisteredTargetsFuture<'a> {
        Box::pin(async move {
            let bindings = registrations::bindings_by_node(&self.database, tenant, number).await?;
            Ok(bindings
                .into_iter()
                .filter_map(|binding| {
                    if binding.node == self.cluster.node.as_str() {
                        // Every contact a browser's: the ring offers it what a browser takes. Any other
                        // mix is rung as a phone, and `RingTarget::Browser` says why.
                        Some(RingTarget::registered_here(
                            binding.aor,
                            binding.browser_only,
                        ))
                    } else {
                        self.cluster.node_target(
                            &binding.aor,
                            &binding.node,
                            binding.cluster_address.as_deref(),
                            now,
                        )
                    }
                })
                .collect())
        })
    }

    fn classify_hop<'a>(
        &'a self,
        header: &'a str,
        source: CallSource<'a>,
        now: Timestamp,
    ) -> HopFuture<'a> {
        Box::pin(async move {
            let hop = match self.cluster.check_hop(header, source.address, now) {
                Ok(hop) => hop,
                Err(reason) => return Ok(HopVerdict::Refused { reason }),
            };
            if !siphon_pbx_core::instances::is_live_member(&self.database, &hop.from).await? {
                return Ok(HopVerdict::Refused {
                    reason: "the hop names a node that is not a live member",
                });
            }
            match hop.kind {
                siphon_pbx_core::cluster_hop::HopKind::Extension { aor } => Ok(HopVerdict::Ring {
                    tenant: self.tenant_of_address(&aor).await?,
                    browser_only: registrations::browser_only_here(
                        &self.database,
                        self.cluster.node.as_str(),
                        &aor,
                    )
                    .await?,
                    aor,
                    from: hop.from,
                    contact_host: self.cluster.address.map(|address| address.to_string()),
                }),
                siphon_pbx_core::cluster_hop::HopKind::Trunk(call) => {
                    self.classify_trunk_hop(call, hop.from).await
                }
            }
        })
    }

    fn voice_bot<'a>(&'a self, tenant: &'a TenantId, bot: &'a str) -> VoiceBotFuture<'a> {
        Box::pin(async move {
            let Some(reached) =
                voice_bots::reach(&self.database, tenant, &VoiceBotId::new(bot)).await?
            else {
                return Ok(None);
            };
            let endpoint = match reached.reach {
                voice_bots::Reach::At(endpoint) => endpoint,
                // An error rather than `None`, because the two mean different things to whoever reads the
                // log: `None` is a bot somebody deleted mid-call, this is a bot that cannot run here at
                // all. Both take the block's unavailable port; only one of them names what to fix.
                voice_bots::Reach::HostedRuntime => match &self.voice_runtime {
                    Some(runtime) => runtime.endpoint().clone(),
                    None => return Err(siphon_pbx_core::Error::Conflict(
                        "that voice bot is one this PBX runs, and this deployment runs none: the voice runtime is not configured".to_owned(),
                    )),
                },
            };
            Ok(Some(ReachedBot {
                endpoint,
                context: reached.context,
                media: reached.media,
                audio: reached.audio,
            }))
        })
    }

    fn context_sources<'a>(
        &'a self,
        tenant: &'a TenantId,
        trunk_source: Option<std::net::IpAddr>,
        now: Timestamp,
    ) -> ContextSourcesFuture<'a> {
        Box::pin(async move {
            // The organisation's own half and its transfer destinations, both read for the call's own
            // organisation: this is the only read a brief makes, so another organisation's list cannot reach it.
            let (organisation, dialling_plan, transfer) = {
                let connection = self.database.get().await?;
                let (organisation, dialling_plan) =
                    call_context::organisation(&*connection, tenant).await?;
                let transfer =
                    siphon_pbx_core::transfer_destinations::for_brief(&*connection, tenant).await?;
                (organisation, dialling_plan, transfer)
            };
            let trunk = match trunk_source {
                Some(address) => self.inbound_trunk(tenant, address, now).await?,
                None => None,
            };
            Ok(ContextSources {
                organisation,
                dialling_plan,
                trunk,
                transfer,
            })
        })
    }

    fn inbound_trunk<'a>(
        &'a self,
        tenant: &'a TenantId,
        source: std::net::IpAddr,
        now: Timestamp,
    ) -> InboundTrunkFuture<'a> {
        Box::pin(async move {
            Ok(
                trunks::of_organisation_at(&self.database, &self.trunk_hosts, tenant, source, now)
                    .await?
                    .map(|(id, name)| TrunkContext { id, name }),
            )
        })
    }

    fn transfer_settings<'a>(&'a self, tenant: &'a TenantId) -> TransferSettingsFuture<'a> {
        Box::pin(async move {
            siphon_pbx_core::transfer_destinations::for_a_transfer(&self.database, tenant).await
        })
    }

    fn outbound_flow<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: Option<&'a ExtensionId>,
        now: Timestamp,
    ) -> OutboundFlowFuture<'a> {
        Box::pin(async move {
            // A transfer out of a call already up when the organisation was disabled: the call itself goes on,
            // but nothing new leaves through its trunks, which is what placing this leg would be.
            if tenants::is_disabled(&self.database, tenant).await? {
                tracing::info!(organisation = %tenant, "a transfer out of a disabled organisation's call is refused");
                return Ok(None);
            }
            let flow_id = match extension {
                Some(extension) => {
                    organisation::outbound_flow_for(&self.database, tenant, extension).await?
                }
                None => organisation::outbound_flow(&self.database, tenant).await?,
            };
            let Some(flow_id) = flow_id else {
                return Ok(None);
            };
            let Some(live) = flows::live_by_id(&self.database, tenant, &flow_id).await? else {
                return Ok(None);
            };
            let directory = self.load_directory(tenant, now).await?;
            Ok(Some(OutboundFlow {
                flow_id,
                version: live.version,
                flow: Arc::new(live.document),
                directory: Arc::new(directory),
            }))
        })
    }

    fn flow_to_run<'a>(
        &'a self,
        tenant: &'a TenantId,
        flow: &'a FlowId,
        now: Timestamp,
    ) -> OutboundFlowFuture<'a> {
        Box::pin(async move {
            // A disabled organisation places nothing new, the same refusal a transfer out of its call gets.
            if tenants::is_disabled(&self.database, tenant).await? {
                return Ok(None);
            }
            let Some(live) = flows::live_by_id(&self.database, tenant, flow).await? else {
                return Ok(None);
            };
            let directory = directory::load(&self.database, tenant, now).await?;
            Ok(Some(OutboundFlow {
                flow_id: flow.clone(),
                version: live.version,
                flow: Arc::new(live.document),
                directory: Arc::new(directory),
            }))
        })
    }

    fn whatsapp_route<'a>(
        &'a self,
        tenant: &'a TenantId,
        business_number: &'a str,
    ) -> WhatsAppReachFuture<'a> {
        Box::pin(async move {
            use siphon_pbx_core::whatsapp::OutboundAccount;
            if !self.whatsapp.is_enabled() {
                return Ok(WhatsAppReach::Refused(
                    "this deployment does not take WhatsApp calls",
                ));
            }
            let Some(proxy_host) = self.whatsapp.proxy_host.clone() else {
                return Ok(WhatsAppReach::Refused(
                    "this deployment names no WhatsApp proxy host to address a call to",
                ));
            };
            let Some(key) = self.master_key.as_deref() else {
                return Ok(WhatsAppReach::Refused(
                    "this node has no master key, so no WhatsApp number's SIP password can be opened",
                ));
            };
            Ok(
                match whatsapp::outbound_account(&self.database, key, tenant, business_number)
                    .await?
                {
                    OutboundAccount::NotBound => WhatsAppReach::Refused(
                        "the business number is not bound to WhatsApp for this organisation",
                    ),
                    OutboundAccount::NoPassword => WhatsAppReach::Refused(
                        "the business number holds no SIP password, so it cannot place a call",
                    ),
                    OutboundAccount::Ready(credentials) => WhatsAppReach::Ready(WhatsAppRoute {
                        proxy_host,
                        credentials,
                    }),
                },
            )
        })
    }

    fn trunk_route<'a>(
        &'a self,
        tenant: &'a TenantId,
        trunk: &'a str,
        now: Timestamp,
    ) -> TrunkRouteFuture<'a> {
        Box::pin(async move {
            let id = TrunkId::new(trunk);
            let Some(mut route) = self.direct_route(tenant, &id).await? else {
                return Ok(None);
            };
            // Read after the trunk itself: a trunk deleted in between is gone either way.
            let Some(from) = siphon_pbx_core::trunk_ownership::call_out_from(
                &self.database,
                tenant,
                &id,
                &self.cluster.node,
            )
            .await?
            else {
                return Ok(None);
            };
            route.leaves_from = self.cluster.leaves_from(tenant, trunk, from, now);
            // Only a leg this node puts on the carrier answers its challenge; the hop to the owner carries
            // no password, the owner opens the account itself.
            if route.leaves_from == LeavesFrom::Here {
                route.credentials = self.leg_credentials(tenant, &id).await?;
            }
            Ok(Some(route))
        })
    }
}

/// The extension that placed a call, when the registered phone it came from is one of `tenant`'s own.
///
/// A phone of another organisation can dial a number this one's flow claims. It is a registered phone all
/// the same, but its extension is a number in *its* organisation, and recording it here would make the call
/// look placed by whoever holds that number in this one.
/// Whether `number`, as dialled, is one of `plan`'s emergency numbers. Compared on digits: a leading `+`
/// is ignored, so `+112` counts as `112` does, because the claim lookup matches a `+` spelling to a
/// bare claim and the safer reading is the one that sends the call out.
/// The next hop for a call out over a trunk. A trunk with no port gets none in the URI, so siphon-sip
/// finds it by DNS SRV (RFC 3263 section 4.2); one with a port is dialled there, A/AAAA only.
fn trunk_next_hop(host: &str, port: Option<u16>, transport: trunks::Transport) -> String {
    format!(
        "sip:{};transport={}",
        trunks::sip_authority(host, port),
        transport.as_str()
    )
}

pub(crate) fn dials_an_emergency_number(
    plan: &siphon_pbx_flow::numbers::NumberPlan,
    number: &str,
) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    plan.emergency_numbers
        .iter()
        .any(|emergency| emergency == digits)
}

fn own_extension(
    caller: Option<&(TenantId, ExtensionId)>,
    tenant: &TenantId,
) -> Option<ExtensionId> {
    caller
        .filter(|(organisation, _)| organisation == tenant)
        .map(|(_, extension)| extension.clone())
}

/// The flow a dialled feature code runs.
///
/// **A flow, rather than a path of its own, and that is the point.** `docs/architecture.md` says every
/// feature code is a flow so that there is one engine and no second, hidden dialplan, and this is how
/// that is kept true: the code is looked up, a flow is built from the ordinary blocks, and the same
/// executor runs it as runs everything else. A directly-dialled extension is handled the same way (see
/// [`auto_ring_flow`]), so this is the established shape rather than a new one. The simulator, the
/// validator and the live executor therefore all understand a feature code without knowing it is one.
///
/// The shape is `inbound`, then set the override, then say so, then hang up:
///
///   * both of the Set override block's ports are wired, so neither outcome leaves the call with
///     nothing driving it;
///   * the confirmation is on the `next` port only. Nothing is played on `failed`, deliberately: the
///     one thing worse than silence is hearing "the office is now closed" when the switch did not move.
///     The call's trace carries the reason either way, which is where an operator looks.
///
/// **It enters through an `Outbound` block, and that is not a detail.** The first version of this
/// claimed the code on an `Inbound` block the way [`auto_ring_flow`] claims an extension, and the
/// validator refused the result: `is_dialable` admits only digits with an optional `+`, so `*72` is not
/// a number a flow may claim. Which is exactly right, and is the same rule that keeps the namespaces
/// apart read from the other side — so the fix is not to loosen it but to stop calling the code a
/// number. `Outbound` is what it actually is: "a call one of the organisation's own phones places",
/// which is the only way a feature code is ever reached. A caught mistake rather than a design, and
/// worth recording because the refusal was the validator being right.
///
/// Nothing is lost by not claiming the code. The call's record carries the dialled string from the
/// handover rather than from the flow, so it still says `*72` — and with the calling extension the
/// resolution carries, that is the whole answer to "who put us in night mode at 18:03" without a second
/// log to keep.
/// `dialled` carries the digits typed after the code, for an action whose target they are: `*8201`
/// becomes a pickup aimed at 201 where `*8` becomes one aimed at whoever is ringing. So one stored row
/// serves every extension of the organisation, and the dialled string is what says which one.
fn feature_code_flow(dialled: &feature_codes::Dialled) -> Flow {
    let code = &dialled.code;
    let node = |id: &str, block: Block| Node {
        id: NodeId::from(id),
        position: Position::default(),
        label: None,
        block,
    };
    let edge = |from: &str, name: &str, to: &str| Edge {
        from: NodeId::from(from),
        port: PortId::from(name),
        to: NodeId::from(to),
    };
    // The stored state *is* the block's state: both name `siphon_pbx_flow::model::ToggleSetting`, so
    // there is nothing to translate and nothing that can drift between how a code is stored and what
    // the block it runs does.
    //
    // The ports wired below come with the block, because the two actions have different ones: setting a
    // switch carries on through `next`, while a pickup that worked has no port at all — the two people
    // are talking and the flow is over — so its two are the two ways it did not happen.
    let (action, carries_on, endings) = match &code.action {
        feature_codes::FeatureAction::SetToggle { toggle, state } => (
            Block::SetOverride(SetOverride {
                toggle: toggle.clone(),
                state: *state,
            }),
            Some(port::NEXT),
            vec![port::FAILED],
        ),
        // The three that change the dialling phone's own extension share one block and the shape of the
        // toggle's: carry on through `next` to the confirmation, and say nothing on `failed`. The block
        // acts on the extension the call came from and names none, so the code cannot be aimed at a
        // colleague's; and a call with no such extension (a carrier's, which is never offered a code in
        // the first place) leaves by `failed`.
        //
        // **A forward with nothing dialled after it is built with an empty target, not refused here.**
        // The write refuses it as not somewhere to forward to, so it takes `failed` and is logged with
        // its context like any other refusal, rather than a second place deciding what a bare `*72`
        // means.
        feature_codes::FeatureAction::SetDoNotDisturb { state } => (
            Block::SetCallHandling(SetCallHandling {
                change: CallHandlingChange::DoNotDisturb { state: *state },
            }),
            Some(port::NEXT),
            vec![port::FAILED],
        ),
        feature_codes::FeatureAction::Forward { when } => (
            Block::SetCallHandling(SetCallHandling {
                change: CallHandlingChange::Forward {
                    when: *when,
                    target: dialled.argument.clone().unwrap_or_default(),
                },
            }),
            Some(port::NEXT),
            vec![port::FAILED],
        ),
        feature_codes::FeatureAction::CancelForward { when } => (
            Block::SetCallHandling(SetCallHandling {
                change: CallHandlingChange::CancelForward { when: *when },
            }),
            Some(port::NEXT),
            vec![port::FAILED],
        ),
        feature_codes::FeatureAction::PickUp => (
            Block::PickUp(PickUp {
                from: match &dialled.argument {
                    Some(extension) => PickUpFrom::Extension {
                        extension: ExtensionId::from(extension.clone()),
                    },
                    None => PickUpFrom::AnyExtension,
                },
            }),
            // Nothing to carry on to: a pickup that worked leaves two people talking, which is the end
            // of the flow. Both of its ports are endings, and both hang up — on a desk phone that is
            // the call ending the instant it was dialled, the universal convention for "there was
            // nothing there". Deliberately not announced: a prompt is refused on a pickup code at the
            // API and in the database, because the one outcome worth announcing is the one where the
            // caller is already talking to somebody.
            None,
            vec![port::NOTHING_RINGING, port::FAILED],
        ),
    };
    let mut nodes = vec![
        node("dialled", Block::Outbound),
        node("action", action),
        node("done", Block::HangUp),
    ];
    let mut edges = vec![edge("dialled", port::NEXT, "action")];
    match (carries_on, &code.confirmation) {
        (Some(onward), Some(prompt)) => {
            nodes.push(node(
                "confirmation",
                Block::Announcement(Announcement {
                    prompt: prompt.clone(),
                }),
            ));
            edges.push(edge("action", onward, "confirmation"));
            edges.push(edge("confirmation", port::NEXT, "done"));
        }
        (Some(onward), None) => edges.push(edge("action", onward, "done")),
        // An action with nothing to carry on to, and a confirmation it cannot have.
        (None, _) => {}
    }
    for ending in endings {
        edges.push(edge("action", ending, "done"));
    }
    Flow {
        name: format!("Feature code {}", code.code),
        nodes,
        edges,
    }
}

/// The flow an internal call to `number` runs: ring the extension, and take a message when it does
/// not answer. An answered ring ends the flow on its own.
///
/// The mailbox is the extension's own, and the block is only drawn when it has one: an extension whose
/// mailbox an administrator took away hangs up instead, rather than ending the call as a flow error
/// over a mailbox nobody asked for.
pub fn auto_ring_flow(number: &str, directory: &dyn Directory) -> Flow {
    let mailbox = directory
        .extension_mailbox(&ExtensionId::from(number))
        .is_some();
    let node = |id: &str, block: Block| Node {
        id: NodeId::from(id),
        position: Position::default(),
        label: None,
        block,
    };
    let edge = |from: &str, name: &str, to: &str| Edge {
        from: NodeId::from(from),
        port: PortId::from(name),
        to: NodeId::from(to),
    };
    let mut nodes = vec![
        node(
            "inbound",
            Block::Inbound(Inbound {
                numbers: vec![number.to_owned()],
                ..Inbound::default()
            }),
        ),
        node(
            "ring",
            Block::RingExtension(RingExtension {
                extension: ExtensionId::from(number.to_owned()),
                timeout_secs: AUTO_RING_SECS,
            }),
        ),
    ];
    // A mailbox ends the call itself, so the flow has an ending either way and no block a call cannot
    // reach.
    let unanswered = if mailbox {
        nodes.push(node(
            "voicemail",
            Block::Voicemail(Voicemail {
                mailbox: VoicemailTarget::RINGING_EXTENSION,
            }),
        ));
        "voicemail"
    } else {
        nodes.push(node("done", Block::HangUp));
        "done"
    };
    // With no mailbox to take a message, a busy extension is answered busy (486), as the phone said. A
    // plain hang-up would reach the caller as 480, which the network's own busy services (forward on busy,
    // completion of calls to busy subscriber) do not act on. A phone that did not answer or cannot be
    // reached stays a hang-up: 480 is what those are.
    let busy = if mailbox {
        unanswered
    } else {
        nodes.push(node(
            "busy",
            Block::Reject(Reject {
                cause: RejectCause::Busy,
            }),
        ));
        "busy"
    };
    Flow {
        name: format!("Extension {number}"),
        nodes,
        edges: vec![
            edge("inbound", port::NEXT, "ring"),
            edge("ring", port::NO_ANSWER, unanswered),
            edge("ring", port::BUSY, busy),
            edge("ring", port::UNAVAILABLE, unanswered),
        ],
    }
}

/// `number` in E.164, read the way the organisation dials when it has a dialling plan (a national or
/// international prefix in front of it), and as a global number only when it has none. `None` for
/// anything that is not a number: an IMS line is stored under its E.164 number, so nothing else can be
/// one.
fn dialled_e164(
    plan: Option<&siphon_pbx_flow::numbers::NumberPlan>,
    number: &str,
) -> Option<String> {
    match plan {
        Some(plan) => siphon_pbx_flow::numbers::read(plan, number).e164,
        None => ims_lines::e164(number),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trunk_with_no_port_is_dialled_without_one_so_srv_applies() {
        assert_eq!(
            trunk_next_hop("carrier.test", None, trunks::Transport::Udp),
            "sip:carrier.test;transport=udp"
        );
        assert_eq!(
            trunk_next_hop("[2001:db8::10]", None, trunks::Transport::Tls),
            "sip:[2001:db8::10];transport=tls"
        );
    }

    #[test]
    fn a_trunk_with_a_port_is_dialled_on_it() {
        assert_eq!(
            trunk_next_hop("carrier.test", Some(5080), trunks::Transport::Udp),
            "sip:carrier.test:5080;transport=udp"
        );
    }

    mod cluster {
        use super::*;
        use siphon_pbx_core::cluster_hop::{self, HopKey};
        use siphon_pbx_core::instances::NodeId;
        use siphon_pbx_core::seal::MasterKey;

        const NOW: i64 = 1_700_000_000;

        fn key() -> HopKey {
            HopKey::derive(&MasterKey::new([7; 32]))
        }

        fn node(text: &str) -> NodeId {
            NodeId::parse(text).expect("node id")
        }

        fn policy(own: &str) -> ClusterPolicy {
            ClusterPolicy::new(
                node(own),
                Some("198.51.100.2".parse().expect("address")),
                vec![
                    trunks::SourceNetwork::parse_deployment_network("198.51.100.0/24")
                        .expect("network"),
                ],
                Some(key()),
            )
        }

        fn tenant() -> TenantId {
            TenantId::new("00000000-0000-4000-8000-00000000000a")
        }

        fn owned_by(node: &str) -> siphon_pbx_core::trunk_ownership::CallOutFrom {
            siphon_pbx_core::trunk_ownership::CallOutFrom::Owner {
                node: node.to_owned(),
                cluster_address: "198.51.100.3".to_owned(),
            }
        }

        #[test]
        fn a_trunk_owned_elsewhere_leaves_from_its_owner_with_a_hop_that_owner_can_verify() {
            let leaves = policy("node-b").leaves_from(
                &tenant(),
                "trunk-1",
                owned_by("node-a"),
                Timestamp::from_second(NOW).expect("time"),
            );
            let LeavesFrom::Owner(owner) = leaves else {
                panic!("to the owner: {leaves:?}");
            };
            assert_eq!(owner.node, "node-a");
            assert_eq!(owner.next_hop, "sip:198.51.100.3:5060;transport=tcp");
            assert_eq!(owner.contact_host, "198.51.100.2");
            let hop = cluster_hop::verify(&key(), &owner.signer.sign("+15550100", None, true), NOW)
                .expect("verifies under the deployment's key");
            assert_eq!(hop.from, node("node-b"));
            assert_eq!(
                hop.kind,
                cluster_hop::HopKind::Trunk(cluster_hop::TrunkCall {
                    organisation: tenant().as_str().to_owned(),
                    trunk: "trunk-1".to_owned(),
                    number: "+15550100".to_owned(),
                    presented: None,
                    withheld: true,
                })
            );
        }

        #[test]
        fn a_trunk_left_here_or_owned_by_nobody_reachable_is_passed_through() {
            let now = Timestamp::from_second(NOW).expect("time");
            assert_eq!(
                policy("node-b").leaves_from(
                    &tenant(),
                    "trunk-1",
                    siphon_pbx_core::trunk_ownership::CallOutFrom::Here,
                    now
                ),
                LeavesFrom::Here
            );
            assert_eq!(
                policy("node-b").leaves_from(
                    &tenant(),
                    "trunk-1",
                    siphon_pbx_core::trunk_ownership::CallOutFrom::Nowhere { reason: "gone" },
                    now
                ),
                LeavesFrom::Nowhere { reason: "gone" }
            );
        }

        #[test]
        fn a_node_that_cannot_sign_or_be_reached_sends_nothing_to_a_trunks_owner() {
            let now = Timestamp::from_second(NOW).expect("time");
            let keyless = ClusterPolicy::new(
                node("node-b"),
                Some("198.51.100.2".parse().expect("address")),
                Vec::new(),
                None,
            );
            let addressless = ClusterPolicy::new(node("node-b"), None, Vec::new(), Some(key()));
            for unable in [keyless, addressless] {
                assert!(matches!(
                    unable.leaves_from(&tenant(), "trunk-1", owned_by("node-a"), now),
                    LeavesFrom::Nowhere { .. }
                ));
            }
            let unparsable = siphon_pbx_core::trunk_ownership::CallOutFrom::Owner {
                node: "node-a".to_owned(),
                cluster_address: "not an address".to_owned(),
            };
            assert!(matches!(
                policy("node-b").leaves_from(&tenant(), "trunk-1", unparsable, now),
                LeavesFrom::Nowhere { .. }
            ));
            // The positive control: the policy able to sign and be reached sends it to the owner.
            assert!(matches!(
                policy("node-b").leaves_from(&tenant(), "trunk-1", owned_by("node-a"), now),
                LeavesFrom::Owner(_)
            ));
        }

        fn now() -> Timestamp {
            Timestamp::from_second(NOW).expect("timestamp")
        }

        fn inside() -> Option<std::net::IpAddr> {
            Some("198.51.100.1".parse().expect("address"))
        }

        fn header_from(sender: &str) -> String {
            cluster_hop::mint_extension(&key(), &node(sender), "sip:202@office.test", NOW)
                .expect("minted")
        }

        #[test]
        fn a_hop_from_inside_the_cluster_network_signed_by_another_node_is_accepted() {
            let hop = policy("node-b")
                .check_hop(&header_from("node-a"), inside(), now())
                .expect("accepted");
            assert_eq!(hop.from, node("node-a"));
        }

        /// The address is half of the trust: the same validly signed header from outside the network is
        /// refused, beside the positive control from inside.
        #[test]
        fn a_validly_signed_hop_from_outside_the_cluster_network_is_refused() {
            let header = header_from("node-a");
            let outside = Some("203.0.113.9".parse().expect("address"));
            assert!(policy("node-b").check_hop(&header, outside, now()).is_err());
            assert!(policy("node-b").check_hop(&header, None, now()).is_err());
            assert!(policy("node-b").check_hop(&header, inside(), now()).is_ok());
        }

        #[test]
        fn a_hop_signed_under_another_key_or_too_old_is_refused() {
            let foreign = cluster_hop::mint_extension(
                &HopKey::derive(&MasterKey::new([8; 32])),
                &node("node-a"),
                "sip:202@office.test",
                NOW,
            )
            .expect("minted");
            assert!(
                policy("node-b")
                    .check_hop(&foreign, inside(), now())
                    .is_err()
            );
            let later =
                Timestamp::from_second(NOW + cluster_hop::MAX_SKEW_SECS + 1).expect("later");
            assert!(
                policy("node-b")
                    .check_hop(&header_from("node-a"), inside(), later)
                    .is_err()
            );
        }

        /// A header is good for one call: the second time it arrives it is refused, while a fresh one from
        /// the same node is still accepted.
        #[test]
        fn a_hop_header_is_good_for_one_call() {
            let policy = policy("node-b");
            let header = header_from("node-a");
            assert!(policy.check_hop(&header, inside(), now()).is_ok());
            assert_eq!(
                policy.check_hop(&header, inside(), now()).map(|_| ()),
                Err("the hop was already acted on: a header is good for one call")
            );
            assert!(
                policy
                    .check_hop(&header_from("node-a"), inside(), now())
                    .is_ok()
            );
        }

        /// A node does not act on a hop naming itself as the sender, which could only loop.
        #[test]
        fn a_hop_naming_this_node_as_its_sender_is_refused() {
            assert_eq!(
                policy("node-a")
                    .check_hop(&header_from("node-a"), inside(), now())
                    .map(|_| ()),
                Err("the hop names this node as its sender")
            );
            assert!(
                policy("node-b")
                    .check_hop(&header_from("node-a"), inside(), now())
                    .is_ok()
            );
        }

        #[test]
        fn a_node_with_no_master_key_accepts_no_hop_and_sends_none() {
            let keyless = ClusterPolicy::new(
                node("node-b"),
                Some("198.51.100.2".parse().expect("address")),
                vec![
                    trunks::SourceNetwork::parse_deployment_network("198.51.100.0/24")
                        .expect("network"),
                ],
                None,
            );
            assert!(
                keyless
                    .check_hop(&header_from("node-a"), inside(), now())
                    .is_err()
            );
            assert_eq!(
                keyless.node_target("sip:202@office.test", "node-a", Some("198.51.100.1"), now()),
                None
            );
        }

        /// A phone on another node is rung through that node's cluster address, with a hop that node will
        /// accept; without this node's own cluster address, or the other node's, it is not rung at all.
        #[test]
        fn a_phone_on_another_node_is_rung_through_its_cluster_address_with_a_hop_it_accepts() {
            let sender = policy("node-a");
            let Some(RingTarget::Node(leg)) =
                sender.node_target("sip:202@office.test", "node-b", Some("198.51.100.3"), now())
            else {
                panic!("a node target");
            };
            assert_eq!(leg.uri, "sip:202@office.test;x-siphon-node=node-b");
            assert_eq!(leg.next_hop, "sip:198.51.100.3:5060;transport=tcp");
            assert_eq!(leg.contact_host, "198.51.100.2");
            let accepted = policy("node-b")
                .check_hop(&leg.hop, inside(), now())
                .expect("the receiving node accepts it");
            assert_eq!(
                accepted.kind,
                cluster_hop::HopKind::Extension {
                    aor: "sip:202@office.test".to_owned()
                }
            );
            assert_eq!(
                sender.node_target("sip:202@office.test", "node-b", None, now()),
                None
            );
            let addressless = ClusterPolicy::new(node("node-a"), None, Vec::new(), Some(key()));
            assert_eq!(
                addressless.node_target(
                    "sip:202@office.test",
                    "node-b",
                    Some("198.51.100.3"),
                    now()
                ),
                None
            );
        }
    }

    fn plan() -> siphon_pbx_flow::numbers::NumberPlan {
        siphon_pbx_flow::numbers::NumberPlan {
            country_code: "44".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        }
    }

    #[test]
    fn an_emergency_number_is_one_of_the_plans_compared_on_digits() {
        let plan = plan();
        assert!(dials_an_emergency_number(&plan, "112"));
        assert!(dials_an_emergency_number(&plan, "+112"));
        // The control: numbers the plan does not name, including another country's emergency number.
        for number in ["911", "110", "1120", "0112", "", "+15550100"] {
            assert!(!dials_an_emergency_number(&plan, number), "{number}");
        }
    }

    #[test]
    fn a_colleagues_number_is_read_in_every_form_the_organisation_dials_it() {
        let plan = plan();
        for dialled in [
            "+442079460123",
            "02079460123",
            "00442079460123",
            "020 7946 0123",
        ] {
            assert_eq!(
                dialled_e164(Some(&plan), dialled).as_deref(),
                Some("+442079460123"),
                "{dialled}"
            );
        }
    }

    #[test]
    fn without_a_dialling_plan_only_a_global_number_is_one() {
        assert_eq!(
            dialled_e164(None, "+442079460123").as_deref(),
            Some("+442079460123")
        );
        // A national form means nothing without the country it is national to.
        assert_eq!(dialled_e164(None, "02079460123"), None);
    }

    #[test]
    fn an_extension_an_emergency_number_or_a_feature_code_is_no_colleagues_number() {
        let plan = plan();
        for dialled in ["202", "112", "*72", ""] {
            assert_eq!(dialled_e164(Some(&plan), dialled), None, "{dialled}");
            assert_eq!(dialled_e164(None, dialled), None, "{dialled}");
        }
    }

    fn directory_with(mailbox: bool) -> StaticDirectory {
        let directory = StaticDirectory::new().with_extension("202", true);
        if mailbox {
            directory
                .with_mailbox(
                    "vm-202",
                    siphon_pbx_flow::directory::MailboxSettings::default(),
                )
                .with_extension_mailbox("202", "vm-202")
        } else {
            directory
        }
    }

    /// **The flow a dialled pickup code runs, and the digits after the code are what pick the target.**
    ///
    /// The pair is the test: the same stored row, dialled bare and dialled with an extension after it,
    /// builds two different blocks. One stored code therefore serves every extension, and a resolver
    /// that ignored the argument would build the same flow for both — which would make `*8201` take
    /// whatever was ringing instead of 201's call.
    #[test]
    fn a_dialled_pickup_code_aims_at_the_extension_dialled_after_it() {
        let code = feature_codes::FeatureCode {
            code: "*8".to_owned(),
            name: "Pick up".to_owned(),
            action: feature_codes::FeatureAction::PickUp,
            confirmation: None,
            created_at: jiff::Timestamp::from_second(1_760_000_000).expect("a timestamp"),
        };
        let target = |argument: Option<&str>| {
            let dialled = feature_codes::Dialled {
                code: code.clone(),
                argument: argument.map(str::to_owned),
            };
            feature_code_flow(&dialled)
                .nodes
                .iter()
                .find_map(|node| match &node.block {
                    Block::PickUp(block) => Some(block.from.clone()),
                    _ => None,
                })
                .expect("a pick up block")
        };
        assert_eq!(target(None), PickUpFrom::AnyExtension);
        assert_eq!(
            target(Some("201")),
            PickUpFrom::Extension {
                extension: ExtensionId::from("201")
            }
        );
    }

    /// Both of a pickup's ports lead somewhere, and neither of them is a `next` the block does not have.
    ///
    /// A port left unwired is a caller with nothing driving them, and the two a pickup has are the two
    /// ways it does not happen — so a synthesised flow that wired a `next` instead would leave both of
    /// them dangling while reading as complete. Driven through the validator rather than by reading the
    /// edges, because the validator is what an author's own flow is held to.
    #[test]
    fn a_dialled_pickup_code_wires_both_of_the_ports_it_has() {
        let flow = feature_code_flow(&feature_codes::Dialled {
            code: feature_codes::FeatureCode {
                code: "*8".to_owned(),
                name: "Pick up".to_owned(),
                action: feature_codes::FeatureAction::PickUp,
                confirmation: None,
                created_at: jiff::Timestamp::from_second(1_760_000_000).expect("a timestamp"),
            },
            argument: None,
        });
        let validation = siphon_pbx_flow::validate::validate(&flow, &directory_with(false));
        assert_eq!(validation.issues, vec![]);
        for port in [port::NOTHING_RINGING, port::FAILED] {
            assert!(
                flow.next(
                    &NodeId::from("action"),
                    &siphon_pbx_flow::ids::PortId::from(port)
                )
                .is_some(),
                "{port} leads nowhere"
            );
        }
        // And nothing claims a `next`, which this block has not got: an edge on a port the block does
        // not draw is never taken, so it would read as wired and do nothing.
        assert!(
            flow.next(
                &NodeId::from("action"),
                &siphon_pbx_flow::ids::PortId::from(port::NEXT)
            )
            .is_none()
        );
    }

    fn call_handling_code(action: feature_codes::FeatureAction) -> feature_codes::FeatureCode {
        feature_codes::FeatureCode {
            code: "*72".to_owned(),
            name: "Call handling".to_owned(),
            action,
            confirmation: None,
            created_at: jiff::Timestamp::from_second(1_760_000_000).expect("a timestamp"),
        }
    }

    /// The three codes that change the dialling phone's own extension each become one Set call handling
    /// block with both of its ports wired, and the validator, which is what an author's flow is held
    /// to, finds nothing wrong. A forward takes its target from the digits after the code.
    #[test]
    fn the_codes_that_change_the_dialling_phone_run_a_set_call_handling_block() {
        use siphon_pbx_flow::model::{ForwardKind, ForwardScope, ToggleSetting};
        let cases = [
            (
                feature_codes::FeatureAction::SetDoNotDisturb {
                    state: ToggleSetting::Flip,
                },
                None,
                CallHandlingChange::DoNotDisturb {
                    state: ToggleSetting::Flip,
                },
            ),
            (
                feature_codes::FeatureAction::Forward {
                    when: ForwardKind::Busy,
                },
                Some("201"),
                CallHandlingChange::Forward {
                    when: ForwardKind::Busy,
                    target: "201".to_owned(),
                },
            ),
            (
                feature_codes::FeatureAction::CancelForward {
                    when: ForwardScope::All,
                },
                None,
                CallHandlingChange::CancelForward {
                    when: ForwardScope::All,
                },
            ),
        ];
        for (action, argument, expected) in cases {
            let flow = feature_code_flow(&feature_codes::Dialled {
                code: call_handling_code(action),
                argument: argument.map(str::to_owned),
            });
            let change = flow
                .nodes
                .iter()
                .find_map(|node| match &node.block {
                    Block::SetCallHandling(block) => Some(block.change.clone()),
                    _ => None,
                })
                .expect("a set call handling block");
            assert_eq!(change, expected);
            let validation = siphon_pbx_flow::validate::validate(&flow, &directory_with(false));
            assert_eq!(validation.issues, vec![], "{expected:?}");
            for name in [port::NEXT, port::FAILED] {
                assert!(
                    flow.next(&NodeId::from("action"), &PortId::from(name))
                        .is_some(),
                    "{name} leads nowhere for {expected:?}"
                );
            }
        }
    }

    /// A forward dialled with nothing after it has no target, and says so by carrying none: the write
    /// refuses it, so it ends on `failed` with the reason logged instead of this layer deciding a second
    /// time what a bare code means. Positive control: the same code with a number carries it.
    #[test]
    fn a_forward_code_dialled_with_no_number_carries_no_target() {
        use siphon_pbx_flow::model::ForwardKind;
        let target = |argument: Option<&str>| {
            feature_code_flow(&feature_codes::Dialled {
                code: call_handling_code(feature_codes::FeatureAction::Forward {
                    when: ForwardKind::Always,
                }),
                argument: argument.map(str::to_owned),
            })
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::SetCallHandling(block) => match &block.change {
                    CallHandlingChange::Forward { target, .. } => Some(target.clone()),
                    _ => None,
                },
                _ => None,
            })
            .expect("a forward")
        };
        assert_eq!(target(None), "");
        assert_eq!(target(Some("0612345678")), "0612345678");
    }

    /// The confirmation is played on `next` and never on `failed`, as for a toggle.
    #[test]
    fn a_call_handling_codes_confirmation_is_played_only_when_it_worked() {
        let mut code = call_handling_code(feature_codes::FeatureAction::SetDoNotDisturb {
            state: siphon_pbx_flow::model::ToggleSetting::On,
        });
        code.confirmation = Some(siphon_pbx_flow::ids::PromptId::from("done"));
        let flow = feature_code_flow(&feature_codes::Dialled {
            code,
            argument: None,
        });
        assert_eq!(
            flow.next(&NodeId::from("action"), &PortId::from(port::NEXT)),
            Some(&NodeId::from("confirmation"))
        );
        assert_eq!(
            flow.next(&NodeId::from("action"), &PortId::from(port::FAILED)),
            Some(&NodeId::from("done"))
        );
    }

    #[test]
    fn the_auto_ring_flow_rings_the_dialled_extension() {
        let flow = auto_ring_flow("202", &directory_with(true));
        assert_eq!(flow.name, "Extension 202");
        let inbound = flow
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::Inbound(inbound) => Some(inbound),
                _ => None,
            })
            .expect("an inbound block");
        assert_eq!(inbound.numbers, vec!["202".to_owned()]);
        let ring = flow
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::RingExtension(ring) => Some(ring),
                _ => None,
            })
            .expect("a ring block");
        assert_eq!(ring.extension.as_str(), "202");
    }

    #[test]
    fn an_internal_call_nobody_answers_reaches_the_extensions_own_mailbox() {
        let flow = auto_ring_flow("202", &directory_with(true));
        let validation = siphon_pbx_flow::validate::validate(&flow, &directory_with(true));
        assert_eq!(validation.issues, vec![]);
        for port in [port::NO_ANSWER, port::BUSY, port::UNAVAILABLE] {
            assert_eq!(
                flow.next(&NodeId::from("ring"), &PortId::from(port)),
                Some(&NodeId::from("voicemail")),
                "{port}"
            );
        }
        let voicemail = flow
            .node(&NodeId::from("voicemail"))
            .expect("a voicemail block");
        assert_eq!(
            voicemail.block,
            Block::Voicemail(Voicemail {
                mailbox: VoicemailTarget::RINGING_EXTENSION,
            })
        );
    }

    #[test]
    fn an_extension_whose_mailbox_was_taken_away_hangs_up_instead() {
        let flow = auto_ring_flow("202", &directory_with(false));
        assert!(flow.node(&NodeId::from("voicemail")).is_none());
        assert_eq!(
            siphon_pbx_flow::validate::validate(&flow, &directory_with(false)).issues,
            vec![]
        );
        // Not answered and not reachable end as they did; busy is answered busy, 486 and not 480.
        for port in [port::NO_ANSWER, port::UNAVAILABLE] {
            assert_eq!(
                flow.next(&NodeId::from("ring"), &PortId::from(port)),
                Some(&NodeId::from("done")),
                "{port}"
            );
        }
        assert_eq!(
            flow.next(&NodeId::from("ring"), &PortId::from(port::BUSY)),
            Some(&NodeId::from("busy"))
        );
        assert_eq!(
            flow.node(&NodeId::from("busy")).map(|node| &node.block),
            Some(&Block::Reject(Reject {
                cause: RejectCause::Busy
            }))
        );
    }
}
