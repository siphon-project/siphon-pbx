//! A voice bot's session request that reaches the wrong node, handed once to the node that holds it.
//!
//! Voice sessions live in the process whose call they serve ([`crate::voice_sessions`]). Where several
//! nodes share one database behind one name, with nothing in front of them choosing a node by call, a bot
//! fetching its brief or posting its report reaches whichever node the name resolved to. So a node that
//! other nodes can reach names itself in every token it mints (`<hex>.<node id>`), and a node that does not
//! hold a session asks the token where it is and passes the request on, once, to that node's cluster
//! address.
//!
//! **What a forward is trusted with, and why it carries no signature.** The forwarded request is the bot's
//! own: the same path, the same body and the same `Authorization`. The node that holds the session
//! authenticates it exactly as it authenticates a request that reached it directly — the token names the
//! session, and *that session's bot's* secret (or the deployment's runtime token, for a bot it runs) must be
//! presented. So a forward confers nothing a direct request would not: a stranger who can send to the
//! cluster address can send the same bytes to the public name and gets the same answer. The one header a
//! forward adds, [`FORWARDED_HEADER`], can only ever make a node *refuse* to forward again; forging it gets
//! the forger's own request refused and nothing else. A signature under a key derived like the SIP hop's
//! would therefore protect a property nothing depends on, and it would be a second thing to keep in step
//! across a rolling upgrade. What does need protecting is the other direction — a forward carries the bot's
//! credential — so a node sends one only to an address that is both a live member's registered cluster
//! address and inside the cluster network the operator declared, which is the network the nodes' signed SIP
//! hops already cross ([`Forwarding::target`]).
//!
//! **Once.** A forwarded request that misses on the node it was sent to is answered `404` there, and never
//! forwarded again: two nodes that disagree about where a session is (a stale membership read, a node that
//! restarted and lost its sessions) would otherwise pass one request between them until something timed out.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use crate::instances::{Instance, NodeId};
use crate::trunks::SourceNetwork;
use crate::voice_sessions::SessionToken;

/// The header a forwarded request carries, naming the node that forwarded it. A request that arrives
/// carrying it is never forwarded again.
pub const FORWARDED_HEADER: &str = "x-siphon-pbx-forwarded";

/// What this node needs to hand a request to the node holding its session: who it is, which port every
/// node's HTTP listens on, and which networks the nodes reach each other on.
///
/// Present only on a node with a cluster address. A node without one forwards nothing and mints tokens
/// naming no node, so a single-node deployment behaves exactly as it did before nodes existed.
#[derive(Debug, Clone)]
pub struct Forwarding {
    node: NodeId,
    port: u16,
    networks: Arc<[SourceNetwork]>,
}

/// Why a request was not forwarded. Logged by the route, never told to the bot: every one of these is
/// answered the way an unknown token is.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotForwarded {
    #[error("the token names no node, so its session can only be on the node it reached")]
    NamesNoNode,
    #[error("the token names this node, which holds no such session")]
    NamesThisNode,
    #[error("the request was already forwarded once, by {by}")]
    AlreadyForwarded { by: String },
    #[error("the token names node {node}, which is not a live member")]
    NotALiveMember { node: NodeId },
    #[error("node {node} is a member but registered no cluster address")]
    NoClusterAddress { node: NodeId },
    #[error("node {node}'s cluster address {address} is not an address")]
    UnreadableAddress { node: NodeId, address: String },
    #[error(
        "node {node}'s cluster address {address} is outside the cluster network, so the bot's credential is not sent there"
    )]
    OutsideTheClusterNetwork { node: NodeId, address: IpAddr },
}

impl Forwarding {
    /// Forwarding for `node`, whose HTTP (and every other node's) listens on `port`, reaching the others on
    /// `networks`.
    pub fn new(node: NodeId, port: u16, networks: impl Into<Arc<[SourceNetwork]>>) -> Self {
        Self {
            node,
            port,
            networks: networks.into(),
        }
    }

    /// This node, as it names itself in [`FORWARDED_HEADER`].
    pub fn node(&self) -> &NodeId {
        &self.node
    }

    /// The node a request for `token` that missed here should be sent to, before membership is read.
    ///
    /// Asked only after this node has found no session for the token. `forwarded_by` is the value of
    /// [`FORWARDED_HEADER`] on the request, when it carries one: such a request has been forwarded once
    /// already and is never forwarded again, whatever its token says.
    pub fn candidate(
        &self,
        token: &SessionToken,
        forwarded_by: Option<&str>,
    ) -> Result<NodeId, NotForwarded> {
        if let Some(by) = forwarded_by {
            return Err(NotForwarded::AlreadyForwarded {
                by: by.chars().take(crate::instances::NODE_ID_MAX).collect(),
            });
        }
        let node = token.node().ok_or(NotForwarded::NamesNoNode)?;
        if node == self.node {
            return Err(NotForwarded::NamesThisNode);
        }
        Ok(node)
    }

    /// Where `node` is reached, from the live membership `members`: its registered cluster address, on the
    /// port every node's HTTP listens on, provided that address is inside the cluster network.
    ///
    /// A node that is not live is not sent anything (its sessions died with it, or it is about to answer
    /// `404`), and a member's address outside the declared network is refused rather than trusted, because
    /// the request carries the bot's credential over plain HTTP.
    pub fn target(&self, node: &NodeId, members: &[Instance]) -> Result<SocketAddr, NotForwarded> {
        // Two rows share a node id only while it restarts in place; either names where it is reached.
        let mut rows = members
            .iter()
            .filter(|member| member.node_id == node.as_str())
            .peekable();
        if rows.peek().is_none() {
            return Err(NotForwarded::NotALiveMember { node: node.clone() });
        }
        let written = rows
            .find_map(|member| member.cluster_address.as_deref())
            .ok_or_else(|| NotForwarded::NoClusterAddress { node: node.clone() })?;
        let address: IpAddr = written
            .parse()
            .map_err(|_| NotForwarded::UnreadableAddress {
                node: node.clone(),
                address: written.to_owned(),
            })?;
        if !self
            .networks
            .iter()
            .any(|network| network.contains(address))
        {
            return Err(NotForwarded::OutsideTheClusterNetwork {
                node: node.clone(),
                address,
            });
        }
        Ok(SocketAddr::new(address, self.port))
    }
}

/// The extra address this node's HTTP must listen on so other nodes can forward to it: `cluster_address`
/// on the HTTP port, when the main listener does not already cover it.
///
/// The same rule the SIP side follows (`cluster_listen` in the binary): a wildcard bind of the same family,
/// or a bind of the cluster address itself, already listens there, and binding it twice would fail. `None`
/// for a node with no cluster address. What that listener serves is the voice session routes and nothing
/// else; see `siphon_pbx_api::cluster_router`.
pub fn cluster_http_listen(
    listen: SocketAddr,
    cluster_address: Option<IpAddr>,
) -> Option<SocketAddr> {
    let cluster_address = cluster_address?;
    let bound = listen.ip();
    let covered = bound == cluster_address
        || (bound.is_unspecified() && bound.is_ipv4() == cluster_address.is_ipv4());
    (!covered).then(|| SocketAddr::new(cluster_address, listen.port()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(text: &str) -> NodeId {
        NodeId::parse(text).expect("a node id")
    }

    fn networks() -> Vec<SourceNetwork> {
        vec![SourceNetwork::parse_deployment_network("198.51.100.0/24").expect("a network")]
    }

    fn forwarding() -> Forwarding {
        Forwarding::new(node("node-a"), 8080, networks())
    }

    fn member(node_id: &str, cluster_address: Option<&str>) -> Instance {
        Instance {
            id: format!("00000000-0000-0000-0000-0000000000{}", node_id.len()),
            node_id: node_id.to_owned(),
            release: "test".to_owned(),
            schema_version: 1,
            started_at: jiff::Timestamp::UNIX_EPOCH,
            last_seen: jiff::Timestamp::UNIX_EPOCH,
            leader: false,
            registers_trunks: true,
            cluster_address: cluster_address.map(str::to_owned),
        }
    }

    #[test]
    fn a_token_naming_another_node_is_a_candidate_for_forwarding() {
        assert_eq!(
            forwarding().candidate(&SessionToken::new("00ff.node-b"), None),
            Ok(node("node-b"))
        );
    }

    #[test]
    fn a_token_naming_no_node_or_this_node_is_never_forwarded() {
        assert_eq!(
            forwarding().candidate(&SessionToken::new("0123456789abcdef"), None),
            Err(NotForwarded::NamesNoNode)
        );
        assert_eq!(
            forwarding().candidate(&SessionToken::new("00ff.node-a"), None),
            Err(NotForwarded::NamesThisNode)
        );
    }

    #[test]
    fn a_request_already_forwarded_is_never_forwarded_again() {
        // The loop guard, beside its positive control: the same token without the header is a candidate.
        let token = SessionToken::new("00ff.node-b");
        assert!(forwarding().candidate(&token, None).is_ok());
        assert_eq!(
            forwarding().candidate(&token, Some("node-b")),
            Err(NotForwarded::AlreadyForwarded {
                by: "node-b".to_owned()
            })
        );
        // Even an empty value counts: the header's presence is what says the request has been forwarded.
        assert!(matches!(
            forwarding().candidate(&token, Some("")),
            Err(NotForwarded::AlreadyForwarded { .. })
        ));
    }

    #[test]
    fn a_live_member_is_reached_at_its_cluster_address_on_the_http_port() {
        let members = [
            member("node-a", Some("198.51.100.1")),
            member("node-b", Some("198.51.100.2")),
        ];
        assert_eq!(
            forwarding().target(&node("node-b"), &members),
            Ok("198.51.100.2:8080".parse().expect("an address"))
        );
    }

    #[test]
    fn a_node_that_is_not_a_live_member_is_sent_nothing() {
        // node-b's row lapsed out of membership: `instances::live` no longer lists it.
        let members = [member("node-a", Some("198.51.100.1"))];
        assert_eq!(
            forwarding().target(&node("node-b"), &members),
            Err(NotForwarded::NotALiveMember {
                node: node("node-b")
            })
        );
    }

    #[test]
    fn a_member_without_a_usable_cluster_address_inside_the_network_is_sent_nothing() {
        for (address, refusal) in [
            (
                None,
                NotForwarded::NoClusterAddress {
                    node: node("node-b"),
                },
            ),
            (
                Some("not an address"),
                NotForwarded::UnreadableAddress {
                    node: node("node-b"),
                    address: "not an address".to_owned(),
                },
            ),
            (
                Some("203.0.113.9"),
                NotForwarded::OutsideTheClusterNetwork {
                    node: node("node-b"),
                    address: "203.0.113.9".parse().expect("an address"),
                },
            ),
        ] {
            assert_eq!(
                forwarding().target(&node("node-b"), &[member("node-b", address)]),
                Err(refusal),
                "{address:?}"
            );
        }
    }

    #[test]
    fn the_http_listens_on_the_cluster_address_unless_it_already_binds_it() {
        let cluster: IpAddr = "198.51.100.7".parse().expect("an address");
        let at = |listen: &str| listen.parse::<SocketAddr>().expect("an address");
        assert_eq!(
            cluster_http_listen(at("127.0.0.1:8080"), Some(cluster)),
            Some(at("198.51.100.7:8080"))
        );
        assert_eq!(cluster_http_listen(at("0.0.0.0:8080"), Some(cluster)), None);
        assert_eq!(
            cluster_http_listen(at("198.51.100.7:8080"), Some(cluster)),
            None
        );
        // A wildcard of the other family does not cover it.
        assert_eq!(
            cluster_http_listen(at("[::]:8080"), Some(cluster)),
            Some(at("198.51.100.7:8080"))
        );
        // No cluster address, no second listener.
        assert_eq!(cluster_http_listen(at("127.0.0.1:8080"), None), None);
    }
}
