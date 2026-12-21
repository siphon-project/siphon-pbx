//! What two nodes say to each other about a queue one of them owns.
//!
//! A queue has one owning node ([`crate::queue_leases`]) and the owner runs its engine. A caller who reached
//! another node keeps their call, their hold music and the dialling of any agent's phone there; that node
//! drives the owner's engine over the signed node-to-node request ([`crate::cluster_request`]) and the owner
//! drives the caller the same way:
//!
//! - **to the owner** ([`OwnerRequest`]): the caller joins, an offer was answered or failed, an agent's call
//!   ended, the caller left;
//! - **to the caller's node** ([`CallerPush`]): play the hold music, announce, ring these agents, stop
//!   ringing, leave by the failover route ([`WireInput`]).
//!
//! **Every message carries the epoch of the owner's term**, so a message from or to an owner that has since
//! been replaced is refused ([`HopError::NotOwner`]) instead of acted on, and the sender re-binds.
//!
//! The control crate holds the engine and the callers and the API crate holds the wire, and neither can reach
//! the other, so each side is a trait here and the process puts the implementations in a slot, the way the
//! cluster-wide busy view is wired ([`crate::cluster_busy::ClusterBusySlot`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::{ExtensionId, PromptId, QueueId, VoiceBotId};
use siphon_pbx_flow::queue::{FailoverReason, QueueAgent};

use crate::TenantId;
use crate::instances::NodeId;

/// A message and whom it concerns: the organisation and the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub tenant: TenantId,
    pub queue: QueueId,
    pub body: T,
}

/// A place in an owner's engine: which term of the owner, and which call there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub epoch: u64,
    pub call: u64,
}

/// What a node asks of the owner of a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case", deny_unknown_fields)]
pub enum OwnerRequest {
    /// A caller on the sending node joins the line. `origin_call` is how the sending node knows them, and what
    /// the owner's pushes name them by.
    Join {
        origin_call: u64,
        /// The place the caller already holds in this queue, for a bot agent's caller transferred back into
        /// it: honoured only if it is a place of the owner's current term.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rejoin_of: Option<Place>,
        /// How long the caller had already waited, for one taken over from an owner that is gone: they keep
        /// their place in the line and what is left of their maximum wait.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waited_ms: Option<u64>,
    },
    /// The caller is out of the line.
    Left { place: Place },
    /// One of the offered agents answered.
    OfferAnswered {
        place: Place,
        generation: u64,
        agent: QueueAgent,
    },
    /// Nobody took the offer.
    OfferFailed { place: Place, generation: u64 },
    /// An agent's queue call ended, so their wrap-up starts.
    AgentCallEnded { place: Place, agent: QueueAgent },
}

/// Where the owner put a caller who joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinGranted {
    pub place: Place,
}

/// What the owner asks a caller's node to do for that caller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "input", rename_all = "snake_case", deny_unknown_fields)]
pub enum WireInput {
    HoldMusic {
        prompt: PromptId,
    },
    Announce {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        position: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt: Option<PromptId>,
    },
    Offer {
        generation: u64,
        agents: Vec<ExtensionId>,
        bots: Vec<(VoiceBotId, Option<u32>)>,
        ring_ms: u64,
    },
    CancelOffer {
        generation: u64,
    },
    Failover {
        reason: FailoverReason,
    },
}

/// One thing the owner asks of a caller's node: `origin_call` is the caller as that node knows them, and
/// `epoch` the owner's term the push is from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerPush {
    pub origin_call: u64,
    pub epoch: u64,
    pub input: WireInput,
}

/// Why a message between nodes did not do what it asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HopError {
    /// The receiver is not the owner this message is for, in that term, or does not hold the caller it is
    /// about. The sender asks again where the queue is owned now.
    #[error("the node is not the owner this message is for")]
    NotOwner,
    /// The other node could not be reached, or answered something that is not an answer.
    #[error("the node could not be reached: {0}")]
    Unreachable(String),
}

/// An answer, once it arrives.
pub type HopFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, HopError>> + Send + 'a>>;

/// Sends messages to other nodes: the API implements it over the signed cluster request.
pub trait QueueTransport: Send + Sync + 'static {
    /// Ask the owner, which is `node`, something about `queue`. `Some` for a join, which is answered with the
    /// caller's place, and `None` for everything else.
    fn ask_owner<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>>;

    /// Tell the node a caller is on what the owner asks for them.
    fn push_to_caller<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()>;
}

/// Receives messages from other nodes: the queue host implements it, and the API's routes call it once the
/// signature has said which node sent the message.
pub trait QueueEndpoint: Send + Sync + 'static {
    /// A node asks this one, as the owner of `queue`, something about it.
    fn owner_request<'a>(
        &'a self,
        from: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>>;

    /// The owner of `queue`, which is `from`, asks this node to do something for one of its callers.
    fn caller_push<'a>(
        &'a self,
        from: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()>;
}

/// Where the process's [`QueueTransport`] is put once it can be built, because the one that reaches the other
/// nodes needs the HTTP API's state, which does not exist yet when the queues are made. Until one is set
/// nothing is reachable, which is what a node with no cluster address would say.
#[derive(Default)]
pub struct QueueTransportSlot {
    inner: OnceLock<Arc<dyn QueueTransport>>,
}

impl QueueTransportSlot {
    /// Set the transport. The first one stays.
    pub fn set(&self, transport: Arc<dyn QueueTransport>) {
        let _ = self.inner.set(transport);
    }
}

const NO_TRANSPORT: &str = "this node has no way to reach the others yet";

impl QueueTransport for QueueTransportSlot {
    fn ask_owner<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>> {
        match self.inner.get() {
            Some(transport) => transport.ask_owner(node, tenant, queue, request),
            None => Box::pin(async { Err(HopError::Unreachable(NO_TRANSPORT.to_owned())) }),
        }
    }

    fn push_to_caller<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()> {
        match self.inner.get() {
            Some(transport) => transport.push_to_caller(node, tenant, queue, push),
            None => Box::pin(async { Err(HopError::Unreachable(NO_TRANSPORT.to_owned())) }),
        }
    }
}

/// Where the process's [`QueueEndpoint`] is put once the queue host exists, because the HTTP API's state is
/// built before it. Until one is set every message is refused as not being for this node.
#[derive(Default)]
pub struct QueueEndpointSlot {
    inner: OnceLock<Arc<dyn QueueEndpoint>>,
}

impl QueueEndpointSlot {
    /// Set the endpoint. The first one stays.
    pub fn set(&self, endpoint: Arc<dyn QueueEndpoint>) {
        let _ = self.inner.set(endpoint);
    }
}

impl QueueEndpoint for QueueEndpointSlot {
    fn owner_request<'a>(
        &'a self,
        from: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>> {
        match self.inner.get() {
            Some(endpoint) => endpoint.owner_request(from, tenant, queue, request),
            None => Box::pin(async { Err(HopError::NotOwner) }),
        }
    }

    fn caller_push<'a>(
        &'a self,
        from: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()> {
        match self.inner.get() {
            Some(endpoint) => endpoint.caller_push(from, tenant, queue, push),
            None => Box::pin(async { Err(HopError::NotOwner) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const TENANT: &str = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

    fn tenant() -> TenantId {
        TenantId::new(TENANT)
    }

    #[test]
    fn a_join_is_written_in_the_documented_shape() {
        // A fixed document, not a round trip: this is what the other node reads.
        let wire = serde_json::to_value(Envelope {
            tenant: tenant(),
            queue: QueueId::from("sales"),
            body: OwnerRequest::Join {
                origin_call: 7,
                rejoin_of: Some(Place { epoch: 3, call: 9 }),
                waited_ms: Some(1500),
            },
        })
        .expect("json");
        assert_eq!(
            wire,
            json!({
                "tenant": TENANT,
                "queue": "sales",
                "body": {
                    "request": "join",
                    "origin_call": 7,
                    "rejoin_of": {"epoch": 3, "call": 9},
                    "waited_ms": 1500
                }
            })
        );
        // The optional fields are left out when they say nothing.
        let plain = serde_json::to_value(OwnerRequest::Join {
            origin_call: 7,
            rejoin_of: None,
            waited_ms: None,
        })
        .expect("json");
        assert_eq!(plain, json!({"request": "join", "origin_call": 7}));
    }

    #[test]
    fn reports_to_the_owner_name_the_term_and_the_call_they_are_about() {
        let place = Place { epoch: 2, call: 5 };
        let answered = serde_json::to_value(OwnerRequest::OfferAnswered {
            place,
            generation: 4,
            agent: QueueAgent::Extension(ExtensionId::from("201")),
        })
        .expect("json");
        assert_eq!(
            answered,
            json!({
                "request": "offer_answered",
                "place": {"epoch": 2, "call": 5},
                "generation": 4,
                "agent": {"extension": "201"}
            })
        );
        let ended = serde_json::to_value(OwnerRequest::AgentCallEnded {
            place,
            agent: QueueAgent::Bot(VoiceBotId::from("concierge")),
        })
        .expect("json");
        assert_eq!(
            ended,
            json!({
                "request": "agent_call_ended",
                "place": {"epoch": 2, "call": 5},
                "agent": {"bot": "concierge"}
            })
        );
    }

    #[test]
    fn what_the_owner_asks_of_a_caller_is_read_from_the_documented_shape() {
        let offer: CallerPush = serde_json::from_value(json!({
            "origin_call": 7,
            "epoch": 2,
            "input": {
                "input": "offer",
                "generation": 8589934593u64,
                "agents": ["201", "202"],
                "bots": [["concierge", 2], ["overflow", null]],
                "ring_ms": 20000
            }
        }))
        .expect("an offer");
        assert_eq!(
            offer.input,
            WireInput::Offer {
                generation: 8_589_934_593,
                agents: vec![ExtensionId::from("201"), ExtensionId::from("202")],
                bots: vec![
                    (VoiceBotId::from("concierge"), Some(2)),
                    (VoiceBotId::from("overflow"), None)
                ],
                ring_ms: 20_000,
            }
        );
        let failover: WireInput =
            serde_json::from_value(json!({"input": "failover", "reason": "max_wait"}))
                .expect("a failover");
        assert_eq!(
            failover,
            WireInput::Failover {
                reason: FailoverReason::MaxWait
            }
        );
        let announce: WireInput =
            serde_json::from_value(json!({"input": "announce", "position": 2}))
                .expect("an announcement");
        assert_eq!(
            announce,
            WireInput::Announce {
                position: Some(2),
                prompt: None
            }
        );
    }

    #[test]
    fn a_message_with_a_field_this_release_does_not_know_is_refused() {
        // The wire is versioned by what it carries: a field a newer node adds is not read leniently.
        assert!(
            serde_json::from_value::<OwnerRequest>(
                json!({"request": "join", "origin_call": 1, "priority": 9})
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<WireInput>(json!({"input": "teleport", "prompt": "a"}))
                .is_err(),
            "an input this release does not know is refused too"
        );
        assert!(
            serde_json::from_value::<WireInput>(
                json!({"input": "hold_music", "prompt": "a", "loop": true})
            )
            .is_err()
        );
        // The positive control: the same shapes without the extra are read.
        assert!(
            serde_json::from_value::<OwnerRequest>(json!({"request": "join", "origin_call": 1}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<WireInput>(json!({"input": "hold_music", "prompt": "a"}))
                .is_ok()
        );
        assert!(
            serde_json::from_value::<WireInput>(json!({"input": "cancel_offer", "generation": 3}))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn unset_slots_reach_nobody_and_refuse_everything_and_a_set_one_answers() {
        struct Everything;
        impl QueueTransport for Everything {
            fn ask_owner<'a>(
                &'a self,
                _: &'a NodeId,
                _: &'a TenantId,
                _: &'a QueueId,
                _: OwnerRequest,
            ) -> HopFuture<'a, Option<JoinGranted>> {
                Box::pin(async { Ok(None) })
            }
            fn push_to_caller<'a>(
                &'a self,
                _: &'a NodeId,
                _: &'a TenantId,
                _: &'a QueueId,
                _: CallerPush,
            ) -> HopFuture<'a, ()> {
                Box::pin(async { Ok(()) })
            }
        }
        let node = NodeId::parse("pbx-a").expect("node id");
        let queue = QueueId::from("sales");
        let request = OwnerRequest::Left {
            place: Place { epoch: 1, call: 1 },
        };
        let transport = QueueTransportSlot::default();
        assert!(matches!(
            transport
                .ask_owner(&node, &tenant(), &queue, request.clone())
                .await,
            Err(HopError::Unreachable(_))
        ));
        transport.set(Arc::new(Everything));
        assert_eq!(
            transport.ask_owner(&node, &tenant(), &queue, request).await,
            Ok(None)
        );
        let endpoint = QueueEndpointSlot::default();
        assert_eq!(
            endpoint
                .caller_push(
                    &node,
                    &tenant(),
                    &queue,
                    CallerPush {
                        origin_call: 1,
                        epoch: 1,
                        input: WireInput::CancelOffer { generation: 1 }
                    }
                )
                .await,
            Err(HopError::NotOwner)
        );
    }
}
