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
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::ids::{ExtensionId, NodeId, PortId};
use siphon_pbx_flow::model::{Block, Edge, Flow, Inbound, Node, Position, RingExtension, port};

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
    Pin<Box<dyn Future<Output = Result<Option<String>, siphon_pbx_core::Error>> + Send + 'a>>;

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
    /// Where a call placed through this trunk is sent: `sip:<host>:<port>;transport=<proto>`, the
    /// next hop the INVITE goes to while the request URI keeps the dialled number's shape. `None`
    /// when the trunk no longer exists.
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
            if let Some(live) = flows::live_for_number(&self.database, number).await? {
                let directory = directory::load(&self.database, &live.tenant, now).await?;
                return Ok(Resolution::Live {
                    tenant: live.tenant,
                    flow_id: Some(live.flow_id),
                    version: live.version,
                    flow: Arc::new(live.document),
                    directory: Arc::new(directory),
                });
            }
            // No stored flow claims the number. If it is an extension of the organisation the call was
            // placed to, ring it directly — an internal call needs no flow.
            if let Some(domain) = domain.and_then(|host| Hostname::parse(host).ok())
                && let Some(tenant) = tenants::with_sip_domain(&self.database, &domain).await?
                && extensions::exists(&self.database, &tenant, number).await?
            {
                let directory = directory::load(&self.database, &tenant, now).await?;
                return Ok(Resolution::Live {
                    tenant,
                    flow_id: None,
                    version: 0,
                    flow: Arc::new(auto_ring_flow(number)),
                    directory: Arc::new(directory),
                });
            }
            // Nothing here answers on that number. It may still be a call one of our own phones is
            // placing to the outside, which is a call we pay for, so it is placed only for a caller
            // we can tie to a live registration: the connection the INVITE arrived on must be the one
            // a phone registered under. A spoofed From or R-URI gets nowhere, because neither is what
            // is matched.
            let Some(source) = source else {
                return Ok(Resolution::Unknown);
            };
            let Some((tenant, extension)) =
                registrations::extension_by_source(&self.database, source).await?
            else {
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
                Ok(trunk) => Ok(Some(format!(
                    "sip:{}:{};transport={}",
                    trunk.host,
                    trunk.port,
                    trunk.transport.as_str()
                ))),
                // A trunk deleted while a flow still names it is a route that no longer exists, not
                // an error to end the call on: the flow takes its no-route port and says so.
                Err(siphon_pbx_core::Error::NotFound(_)) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }
}

/// The flow an internal call to `number` runs: ring the extension, and hang up if it is not answered.
/// An answered ring ends the flow on its own.
pub fn auto_ring_flow(number: &str) -> Flow {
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
    Flow {
        name: format!("Extension {number}"),
        nodes: vec![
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
            node("done", Block::HangUp),
        ],
        edges: vec![
            edge("inbound", port::NEXT, "ring"),
            edge("ring", port::NO_ANSWER, "done"),
            edge("ring", port::BUSY, "done"),
            edge("ring", port::UNAVAILABLE, "done"),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_auto_ring_flow_rings_the_dialled_extension() {
        let flow = auto_ring_flow("202");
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
}
