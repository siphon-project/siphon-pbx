//! A transfer a phone asks for on one node, for a call another node owns.
//!
//! A call that rings a phone registered on another node reaches it through a signed hop
//! ([`crate::cluster_hop`]): the owning node's siphon-sip sends a leg to the phone's node, whose controller
//! rings the phone from its own registrar and holds **no flow and no directory** for the call. When that
//! phone transfers the call, its REFER lands on the phone's node, and the node that owns the call is the only
//! one that can judge it (who is asking, whether the target is an extension or a number the outbound flow
//! routes) and carry it out (its own party is the one that stays).
//!
//! So the phone's node asks the owner, over the signed node-to-node request ([`crate::cluster_request`]),
//! and the owner answers once the transfer has come to an end:
//!
//! - [`TransferAsk`] names the leg the REFER arrived on by **the Call-ID the owner's own leg to this node
//!   carries**, which both nodes know (it is the hop's INVITE) and which only the owner can match to a call.
//!   Nothing else of the phone's claim is believed: the owner finds the call that holds that leg, reads which
//!   extension it rang there, and judges the request exactly as it judges a phone of its own.
//! - [`TransferAnswer`] is what came of it: carried out, or declined with the status and phrase the owner
//!   chose.
//!
//! The control crate holds the call actors and the API crate holds the wire, and neither can reach the
//! other, so each side is a trait here and the process puts the implementation in a slot, the way the
//! cluster-wide busy view is wired ([`crate::cluster_busy::ClusterBusySlot`]).

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};

use crate::instances::NodeId;

/// What the phone's node asks the owner of the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransferAsk {
    /// The Call-ID of the leg the owner sent to the asking node: the hop's own, which the owner's call holds
    /// as the leg it rang at an extension.
    pub leg: String,
    /// The `Refer-To` URI the phone named.
    pub refer_to: String,
    /// Whether the `Refer-To` carried a `Replaces` triple, which makes it an attended transfer.
    #[serde(default)]
    pub attended: bool,
    /// The From-tag of the phone's dialog, for the owner's log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_tag: Option<String>,
}

/// How the owner's attempt at the transfer ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum TransferAnswer {
    /// The target answered and took the call's other party. The phone's leg is released by the owner when
    /// that happens.
    Carried,
    /// The owner judged or tried it and it did not happen: the status and phrase the phone is to be told.
    Declined { code: u16, reason: String },
}

/// Why the owner could not be asked, or did not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RelayError {
    /// The node asked holds no call with that leg: the call is over, or it is not that node's.
    #[error("the node asked holds no call with that leg")]
    NoSuchCall,
    /// The owner could not be reached, or did not answer in time.
    #[error("the owner of the call could not be asked: {0}")]
    Unreachable(String),
}

/// An answer, once it arrives.
pub type RelayFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RelayError>> + Send + 'a>>;

/// Asks the node that owns a call to judge and carry out a transfer.
pub trait TransferRelay: Send + Sync + 'static {
    /// Ask `owner` about the transfer `ask` names, and wait until it has come to an end.
    fn relay<'a>(&'a self, owner: &'a NodeId, ask: TransferAsk) -> RelayFuture<'a, TransferAnswer>;
}

/// Where the process's [`TransferRelay`] is put once it can be built, because the one that reaches the other
/// nodes needs the HTTP API's state, which does not exist yet when the call actors' services are made. Until
/// one is set every ask fails as unreachable, which is what a node with no cluster address would say anyway.
#[derive(Default)]
pub struct TransferRelaySlot {
    inner: OnceLock<Arc<dyn TransferRelay>>,
}

impl TransferRelaySlot {
    /// Set the relay. The first one stays.
    pub fn set(&self, relay: Arc<dyn TransferRelay>) {
        let _ = self.inner.set(relay);
    }
}

impl TransferRelay for TransferRelaySlot {
    fn relay<'a>(&'a self, owner: &'a NodeId, ask: TransferAsk) -> RelayFuture<'a, TransferAnswer> {
        match self.inner.get() {
            Some(relay) => relay.relay(owner, ask),
            None => Box::pin(async {
                Err(RelayError::Unreachable(
                    "this node has no way to reach another node yet".to_owned(),
                ))
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_ask_is_written_in_the_documented_shape() {
        let ask = TransferAsk {
            leg: "leg-1@192.0.2.10".to_owned(),
            refer_to: "sip:203@office.test".to_owned(),
            attended: false,
            from_tag: Some("tag-1".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&ask).expect("an ask serialises"),
            json!({
                "leg": "leg-1@192.0.2.10",
                "refer_to": "sip:203@office.test",
                "attended": false,
                "from_tag": "tag-1",
            })
        );
        let without_tag: TransferAsk = serde_json::from_value(json!({
            "leg": "leg-1@192.0.2.10",
            "refer_to": "sip:203@office.test",
        }))
        .expect("an ask with only what it needs reads");
        assert!(!without_tag.attended);
        assert_eq!(without_tag.from_tag, None);
    }

    #[test]
    fn an_answer_is_written_in_the_documented_shape() {
        assert_eq!(
            serde_json::to_value(TransferAnswer::Carried).expect("an answer serialises"),
            json!({"result": "carried"})
        );
        assert_eq!(
            serde_json::to_value(TransferAnswer::Declined {
                code: 603,
                reason: "Transfer Not Available".to_owned()
            })
            .expect("an answer serialises"),
            json!({"result": "declined", "code": 603, "reason": "Transfer Not Available"})
        );
        let read: TransferAnswer =
            serde_json::from_value(json!({"result": "declined", "code": 480, "reason": "Gone"}))
                .expect("a declined answer reads");
        assert_eq!(
            read,
            TransferAnswer::Declined {
                code: 480,
                reason: "Gone".to_owned()
            }
        );
    }

    #[tokio::test]
    async fn an_unset_slot_cannot_reach_anyone_and_a_set_one_is_asked() {
        struct Answers;
        impl TransferRelay for Answers {
            fn relay<'a>(
                &'a self,
                _owner: &'a NodeId,
                _ask: TransferAsk,
            ) -> RelayFuture<'a, TransferAnswer> {
                Box::pin(async { Ok(TransferAnswer::Carried) })
            }
        }
        let owner = NodeId::parse("pbx-a").expect("a node id");
        let ask = || TransferAsk {
            leg: "leg".to_owned(),
            refer_to: "sip:203@office.test".to_owned(),
            attended: false,
            from_tag: None,
        };
        let slot = TransferRelaySlot::default();
        assert!(matches!(
            slot.relay(&owner, ask()).await,
            Err(RelayError::Unreachable(_))
        ));
        slot.set(Arc::new(Answers));
        assert_eq!(slot.relay(&owner, ask()).await, Ok(TransferAnswer::Carried));
    }
}
