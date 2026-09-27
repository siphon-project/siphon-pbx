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
use siphon_pbx_core::db::Database;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::{
    FlowId, TenantId, TrunkId, directory, extensions, flows, organisation, registrations, tenants,
    trunks,
};
use siphon_pbx_flow::directory::{Directory, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, NodeId, PortId};
use siphon_pbx_flow::model::{
    Block, Edge, Flow, Inbound, Node, Position, RingExtension, Voicemail, VoicemailTarget, port,
};

// `CallerOrigin` lives with the control plane, because that is where it is acted on.
use crate::control::CallerOrigin;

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
    },
    /// No flow claims the number and it is not an extension to ring.
    Unknown,
}

/// A lookup's answer, once it arrives.
pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Resolution, siphon_pbx_core::Error>> + Send + 'a>>;

/// An organisation's SIP domain lookup, once it arrives.
pub type SipDomainFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, siphon_pbx_core::Error>> + Send + 'a>>;

/// An extension's registered address-of-record lookup, once it arrives.
pub type RegisteredAorFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, siphon_pbx_core::Error>> + Send + 'a>>;

/// Where a trunk's calls are sent, once it has been looked up.
pub type TrunkRouteFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<TrunkRoute>, siphon_pbx_core::Error>> + Send + 'a>>;

/// How to reach a trunk, and who the call says it is coming from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkRoute {
    /// The next hop the INVITE goes to: `sip:<host>:<port>;transport=<proto>`.
    pub next_hop: String,
    /// The user part the trunk authenticates as, when it has one.
    ///
    /// A carrier looks its account up by the `From` user, so a call that presents the extension —
    /// which is what the framework puts there when nobody says otherwise — matches no account and is
    /// challenged however correct the digest is. The identity the trunk registers with is the one the
    /// carrier knows; the number to show the called party rides `P-Asserted-Identity` beside it.
    pub identity: Option<String>,
    /// Which of the two the carrier recognises the call by, and so what goes in the `From` user: the
    /// number the flow presents, or [`Self::identity`]. The trunk's own setting, because it is a
    /// property of that carrier rather than a default anything could pick.
    pub carrier_identifies_us_by: trunks::Identification,
}

/// Finds the flow a dialled number enters, and how to reach an extension.
pub trait FlowResolver: Send + Sync + 'static {
    /// The flow `number` enters, with the directory as it stands at `now`. `domain` is the host part
    /// of the Request-URI (the organisation the call was placed to), used to ring an internal
    /// extension when no stored flow claims the number.
    fn resolve<'a>(
        &'a self,
        number: &'a str,
        domain: Option<&'a str>,
        source: Option<&'a str>,
        now: Timestamp,
    ) -> ResolveFuture<'a>;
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
    /// Where a call placed through this trunk is sent, and the identity it presents. The request
    /// URI keeps the dialled number's shape. `None` when the trunk no longer exists.
    fn trunk_route<'a>(&'a self, tenant: &'a TenantId, trunk: &'a str) -> TrunkRouteFuture<'a>;
}

/// Resolves against the database.
#[derive(Clone)]
pub struct DatabaseResolver {
    database: Database,
}

impl DatabaseResolver {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl FlowResolver for DatabaseResolver {
    fn resolve<'a>(
        &'a self,
        number: &'a str,
        domain: Option<&'a str>,
        source: Option<&'a str>,
        now: Timestamp,
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            // Who is calling is settled first, because two branches below need it: it decides which
            // organisation an internal number is looked up in, and it is the gate on a call going out at
            // all, which is the one branch that spends money. The only thing that says who is calling is
            // the connection the INVITE arrived on. A phone that dials `sip:202@<the server's address>`
            // instead of the organisation's SIP domain is still calling 202, and a Request-URI host is
            // the sender's to write anyway.
            let caller = match source {
                Some(source) => registrations::extension_by_source(&self.database, source).await?,
                None => None,
            };
            // A stored flow claims the number, and anyone may have dialled it — one of our phones on an
            // internal number, or a carrier delivering a call to a DID. Which it was still matters: the
            // flow may place a call out, and the caller's leg is anchored under that dial's profile.
            let origin = match caller {
                Some(_) => CallerOrigin::RegisteredPhone,
                None => CallerOrigin::Elsewhere,
            };
            if let Some(live) = flows::live_for_number(&self.database, number).await? {
                let directory = directory::load(&self.database, &live.tenant, now).await?;
                return Ok(Resolution::Live {
                    tenant: live.tenant,
                    flow_id: Some(live.flow_id),
                    version: live.version,
                    flow: Arc::new(live.document),
                    directory: Arc::new(directory),
                    caller: origin,
                });
            }
            // No stored flow claims the number.
            if let Some((tenant, _)) = &caller
                && extensions::exists(&self.database, tenant, number).await?
            {
                let directory = directory::load(&self.database, tenant, now).await?;
                let flow = auto_ring_flow(number, &directory);
                return Ok(Resolution::Live {
                    tenant: tenant.clone(),
                    flow_id: None,
                    version: 0,
                    flow: Arc::new(flow),
                    directory: Arc::new(directory),
                    caller: CallerOrigin::RegisteredPhone,
                });
            }
            // A call from somewhere that is not one of our phones can still reach an extension of the
            // organisation it was addressed to, which is how a trunk delivers one.
            if let Some(domain) = domain.and_then(|host| Hostname::parse(host).ok())
                && let Some(tenant) = tenants::with_sip_domain(&self.database, &domain).await?
                && extensions::exists(&self.database, &tenant, number).await?
            {
                let directory = directory::load(&self.database, &tenant, now).await?;
                let flow = auto_ring_flow(number, &directory);
                return Ok(Resolution::Live {
                    tenant,
                    flow_id: None,
                    version: 0,
                    flow: Arc::new(flow),
                    directory: Arc::new(directory),
                    // This branch is reached only because the caller is not one of our phones.
                    caller: CallerOrigin::Elsewhere,
                });
            }
            // Nothing here answers on that number, so it is a call going out, which we pay for. It is
            // placed only for a caller tied to a live registration; an unidentified caller reaches
            // nothing, whatever it wrote in its From or Request-URI.
            let Some((tenant, extension)) = caller else {
                return Ok(Resolution::Unknown);
            };
            let Some(flow_id) = organisation::outbound_flow(&self.database, &tenant).await? else {
                tracing::info!(
                    organisation = %tenant,
                    extension = extension.as_str(),
                    "an extension dialled out, but the organisation has no outbound flow"
                );
                return Ok(Resolution::Unknown);
            };
            let Some(live) = flows::live_by_id(&self.database, &tenant, &flow_id).await? else {
                tracing::warn!(
                    organisation = %tenant,
                    flow = flow_id.as_str(),
                    "the organisation's outbound flow has never been published"
                );
                return Ok(Resolution::Unknown);
            };
            let directory = directory::load(&self.database, &tenant, now).await?;
            Ok(Resolution::Live {
                tenant,
                flow_id: Some(flow_id),
                version: live.version,
                flow: Arc::new(live.document),
                directory: Arc::new(directory),
                // A call out is placed only for a caller tied to a live registration, which is the
                // guard a few lines above: so this flow's caller is one of our own phones.
                caller: CallerOrigin::RegisteredPhone,
            })
        })
    }

    fn sip_domain<'a>(&'a self, tenant: &'a TenantId) -> SipDomainFuture<'a> {
        Box::pin(async move { tenants::sip_domain(&self.database, tenant).await })
    }

    fn registered_aor<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
    ) -> RegisteredAorFuture<'a> {
        Box::pin(async move { registrations::dial_aor(&self.database, tenant, number).await })
    }

    fn trunk_route<'a>(&'a self, tenant: &'a TenantId, trunk: &'a str) -> TrunkRouteFuture<'a> {
        Box::pin(async move {
            match trunks::get(&self.database, tenant, &TrunkId::new(trunk)).await {
                Ok(trunk) => Ok(Some(TrunkRoute {
                    next_hop: format!(
                        "sip:{}:{};transport={}",
                        trunk.host,
                        trunk.port,
                        trunk.transport.as_str()
                    ),
                    identity: trunk.username,
                    carrier_identifies_us_by: trunk.carrier_identifies_us_by,
                })),
                // A trunk deleted while a flow still names it is a route that no longer exists, not
                // an error to end the call on: the flow takes its no-route port and says so.
                Err(siphon_pbx_core::Error::NotFound(_)) => Ok(None),
                Err(error) => Err(error),
            }
        })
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
    Flow {
        name: format!("Extension {number}"),
        nodes,
        edges: vec![
            edge("inbound", port::NEXT, "ring"),
            edge("ring", port::NO_ANSWER, unanswered),
            edge("ring", port::BUSY, unanswered),
            edge("ring", port::UNAVAILABLE, unanswered),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for port in [port::NO_ANSWER, port::BUSY, port::UNAVAILABLE] {
            assert_eq!(
                flow.next(&NodeId::from("ring"), &PortId::from(port)),
                Some(&NodeId::from("done")),
                "{port}"
            );
        }
    }
}
