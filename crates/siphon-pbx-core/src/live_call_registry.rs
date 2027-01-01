//! The calls this node is carrying right now, as each call's own actor says they are.
//!
//! **A call's state is its actor's alone.** The actor publishes a snapshot of what an administrator would
//! ask about it (who called, what flow, which block, who is ringing or connected) into a `watch` channel it
//! alone writes, and the registry keeps only the receiving half. The registry's own lock guards the index of
//! those receivers, held for one map operation at a time and never across an `.await`; no lock is ever
//! taken over a call's state, and a reader sees the last snapshot the actor published.
//!
//! **A call is registered for exactly as long as its actor holds the [`LiveCallGuard`].** Dropping the guard
//! removes the entry, so every way out of the actor, returns and panics included, leaves the registry as it
//! found it. The registry draining to nothing once the calls are over is the property the leak test holds.
//!
//! **Acting on a call goes through its actor.** The registry holds the sending half of a small mailbox the
//! actor reads, which carries a [`LiveRequest`]: [`LiveCallRegistry::end`] sends an [`EndRequest`] and waits
//! for the actor's answer, so a success means the actor carried the hang-up out and not merely that a command
//! was queued, and [`LiveCallRegistry::translate`] does the same for switching a call's translation on or
//! off. A call already over by then answers [`EndError::Gone`] (or [`TranslationError::Gone`]) rather than
//! success.
//!
//! The registry is per node. Calls of one organisation may be on several nodes; reaching the others is
//! `siphon_pbx_api`'s cluster routes, which ask each node's registry.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

use siphon_pbx_flow::ids::LanguageTag;

use crate::TenantId;
use crate::instances::NodeId;
use crate::transfer_relay::{RelayError, TransferAnswer, TransferAsk};

/// How many requests (to end a call, to switch its translation) may wait for a call's actor. A second request for a call already being ended is
/// answered at once, so a handful is more than any real use.
pub const END_MAILBOX_DEPTH: usize = 4;

/// How long [`LiveCallRegistry::end`] waits for the actor to carry the hang-up out: one control-plane verb
/// and a reply, with room for a slow siphon-sip.
pub const END_ANSWER_DEADLINE: Duration = Duration::from_secs(10);

/// How long [`LiveCallRegistry::translate`] waits for the actor: a lookup, a session written, and one
/// control-plane verb that the media engine has to accept, with room for a slow siphon-sip.
pub const TRANSLATION_ANSWER_DEADLINE: Duration = Duration::from_secs(15);

/// How long [`LiveCallRegistry::transfer_from_leg`] waits for a transfer another node asked about to come to
/// an end: the judgement, the target's ring (the control plane's replacement is given 45 seconds) and a reply.
pub const TRANSFER_ANSWER_DEADLINE: Duration = Duration::from_secs(55);

/// How many legs of one call the registry remembers by their Call-ID, for the transfers other nodes ask
/// about. A queue call that rings agents for hours places many; the newest are the ones that can still be
/// on the phone.
const LEGS_REMEMBERED: usize = 256;

/// What an administrator may ask about a call that is up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveCall {
    /// The call's SIP Call-ID, which names it to every route and to the call log once it is over.
    pub id: String,
    /// The organisation the call belongs to. What every read is filtered by.
    pub tenant: TenantId,
    /// The node carrying the call, which is where an end request has to go.
    pub node: String,
    pub caller_number: String,
    pub caller_name: String,
    pub dialled_number: String,
    /// The organisation's own extension that placed the call, when one of its registered phones did.
    pub caller_extension: Option<String>,
    /// `inbound` or `outbound`, as the flow the call runs says.
    pub direction: String,
    /// The stored flow the call runs, or `None` for one an auto-generated flow handles.
    pub flow_id: Option<String>,
    pub flow_name: String,
    pub flow_version: i32,
    /// The block the call is in: its label in the editor when it has one, otherwise the kind of block.
    pub block: Option<String>,
    /// The extensions ringing now, in the order they were dialled.
    pub ringing: Vec<String>,
    /// The extension the caller is connected to, once one answered.
    pub connected_to: Option<String>,
    pub started_at: jiff::Timestamp,
    pub answered_at: Option<jiff::Timestamp>,
    /// Whether the call's two parties are being translated. A node that predates the field says nothing,
    /// which reads as off.
    #[serde(default)]
    pub translation: TranslationState,
    /// The voice bot holding the call's audio now, by its id, when one does: which bot of a pool took the
    /// call. A node that predates the field says nothing, which reads as none.
    #[serde(default)]
    pub bot: Option<String>,
    /// The id the call's record is written under, when the call was given one as it began: what
    /// `GET /calls/history` answers as `call_id` while the call is up, and what the record is found by after.
    /// A node that predates the field says nothing, which reads as none.
    #[serde(default)]
    pub call_id: Option<String>,
    /// What has happened to the call so far, as the steps it went through, oldest first: the call's history
    /// read from its trace ([`siphon_pbx_flow::path`]). A node that predates the field says none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<siphon_pbx_flow::path::CallStep>,
}

/// Where a call's translation stands, as an administrator is told.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranslationState {
    /// The two parties hear each other directly.
    #[default]
    Off,
    /// A split is on the call: each party speaks to and hears only the translator.
    On,
    /// Switched off and taken off the audio, and the media engine has not yet said the split is over.
    Ending,
}

impl LiveCall {
    /// The call without its steps: what the list another node is sent carries, so that a list of every call does
    /// not grow with every call's history.
    pub fn without_steps(self) -> Self {
        Self {
            steps: Vec::new(),
            ..self
        }
    }

    /// Whether one of these extensions is the call's caller, is ringing, or is connected: what makes a call
    /// a member's, who holds those extensions and no others.
    pub fn involves(&self, extensions: &[String]) -> bool {
        self.caller_extension
            .iter()
            .chain(self.ringing.iter())
            .chain(self.connected_to.iter())
            .any(|number| extensions.contains(number))
    }
}

/// What may be asked of a call's actor from outside it.
#[derive(Debug)]
pub enum LiveRequest {
    /// End the call.
    End(EndRequest),
    /// Switch the call's translation on or off.
    Translation(TranslationRequest),
    /// Judge and carry out a transfer a phone on another node asked for, on a leg this call sent there.
    Transfer(TransferRequest),
}

/// A transfer the node a leg of this call was sent to asks about, as the call's actor receives it.
#[derive(Debug)]
pub struct TransferRequest {
    /// What the other node asked.
    pub ask: TransferAsk,
    /// The node that asked, for the log.
    pub from: NodeId,
    /// Where the actor says how it came out: at once for a refusal, once the target has answered or failed
    /// for a transfer it placed. Dropped unanswered when the call ends first.
    pub reply: oneshot::Sender<TransferAnswer>,
}

/// An administrator's request that a call be ended, as the call's actor receives it.
#[derive(Debug)]
pub struct EndRequest {
    /// Who asked, for the call's record: the path it took ends with "ended by" this.
    pub by: String,
    /// Where the actor says how it went, once it has carried the hang-up out.
    pub reply: oneshot::Sender<EndReply>,
}

/// How an actor's attempt to end its call went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndReply {
    /// Every leg was ended: a BYE to an answered call's legs, a final response to an unanswered one.
    Ended,
    /// siphon-sip no longer had the call: the caller or the callee hung up first.
    AlreadyGone,
    /// siphon-sip refused or could not carry it out.
    Failed(String),
}

/// Why a call could not be ended through the registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EndError {
    /// This node carries no such call for the organisation.
    #[error("no such live call")]
    NotFound,
    /// The call was here and was over before its actor could carry the hang-up out.
    #[error("the call is already over")]
    Gone,
    /// The actor tried and siphon-sip would not.
    #[error("the call could not be ended: {0}")]
    Failed(String),
    /// The actor did not answer in time.
    #[error("the call did not answer the request to end it in time")]
    TimedOut,
}

/// A request to switch a call's translation on or off, as the call's actor receives it.
#[derive(Debug)]
pub struct TranslationRequest {
    /// `true` to start translating the call, `false` to stop.
    pub on: bool,
    /// What each party speaks, where the request says. What it leaves out is the language of the user holding
    /// the party's extension; for a party with no such user (a carrier's call) nothing else says, and the
    /// request is refused.
    pub languages: TranslationLanguages,
    /// Who asked, for the log.
    pub by: String,
    /// Where the actor says how it went, once the media engine has accepted or refused.
    pub reply: oneshot::Sender<TranslationReply>,
}

/// The languages a request to start translating names, each optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranslationLanguages {
    /// What the caller speaks, instead of what the user holding the caller's extension has said.
    #[serde(default, rename = "caller_language")]
    pub caller: Option<LanguageTag>,
    /// What the callee speaks, instead of what the user holding the answering extension has said.
    #[serde(default, rename = "callee_language")]
    pub callee: Option<LanguageTag>,
}

/// How an actor's attempt to switch its call's translation went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranslationReply {
    /// Done: the engine accepted the split, or the split is down and the call is direct again.
    Switched,
    /// The call is not in a state the request applies to, or what it needs is missing, or the engine said no.
    /// The call is as it was.
    Refused(TranslationRefusal),
    /// siphon-sip no longer had the call.
    AlreadyGone,
}

/// The side of a call a request names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Caller,
    Callee,
}

/// Why a call's translation was not switched, each of them leaving the call as it was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranslationRefusal {
    /// The call has not been answered and joined to a second party.
    #[error("the call is not connected to a second party yet")]
    NotConnected,
    #[error("the call is already being translated")]
    AlreadyOn,
    #[error("the call is not being translated")]
    AlreadyOff,
    /// The organisation has no translator, and the deployment provides none.
    #[error("the organisation has no translator")]
    NoTranslator,
    /// A translator needs to be told what each party speaks, and no user holding the party's extension has
    /// said.
    #[error(
        "the {side:?} has no spoken language on record, so the translator cannot be told what they speak"
    )]
    LanguageUnknown { side: Side },
    /// The operator's cap on translated calls is reached, the organisation's or the deployment's. The call is
    /// as it was.
    #[error("{0}")]
    LimitReached(crate::translation_limits::Reached),
    /// The media engine refused the split, in its own words (which carry its refusal token).
    #[error("the media engine refused to split the call: {reason}")]
    Engine { reason: String },
    /// Something this side could not do (the session could not be written, the split could not be stopped).
    #[error("the translation could not be switched: {reason}")]
    Failed { reason: String },
}

/// Why a call's translation could not be switched through the registry.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TranslationError {
    /// This node carries no such call for the organisation.
    #[error("no such live call")]
    NotFound,
    /// The call was here and was over before its actor could answer.
    #[error("the call is already over")]
    Gone,
    #[error(transparent)]
    Refused(#[from] TranslationRefusal),
    /// The actor did not answer in time.
    #[error("the call did not answer the request in time")]
    TimedOut,
}

struct Entry {
    tenant: TenantId,
    snapshot: watch::Receiver<LiveCall>,
    requests: mpsc::Sender<LiveRequest>,
    /// The Call-IDs of the legs this call sent out, newest last, which is how a request about a leg finds
    /// the call that owns it.
    legs: Vec<String>,
}

/// The calls on this node. Cheap to share: one per process, handed to every call's actor and to the API.
pub struct LiveCallRegistry {
    node: NodeId,
    /// This process's row in `instances`, when it has one: what a spent web-call token records as its owner.
    instance: Option<String>,
    index: Mutex<HashMap<String, Entry>>,
}

impl std::fmt::Debug for LiveCallRegistry {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveCallRegistry")
            .field("calls", &self.len())
            .finish()
    }
}

impl LiveCallRegistry {
    /// An empty registry for the calls `node` carries.
    pub fn new(node: NodeId) -> Self {
        Self {
            node,
            instance: None,
            index: Mutex::new(HashMap::new()),
        }
    }

    /// An empty registry for the calls of process `instance` (its id in the registry of running processes),
    /// running as `node`.
    pub fn for_instance(node: NodeId, instance: String) -> Self {
        Self {
            instance: Some(instance),
            ..Self::new(node)
        }
    }

    /// This process's instance id, when it has one.
    pub fn instance(&self) -> Option<&str> {
        self.instance.as_deref()
    }

    /// The node whose calls these are: what every snapshot published here names.
    pub fn node(&self) -> &NodeId {
        &self.node
    }

    /// Register a call with the snapshot it starts with. The guard publishes later snapshots and removes
    /// the call when dropped; the receiver is the actor's mailbox of requests.
    pub fn register(
        self: &Arc<Self>,
        first: LiveCall,
    ) -> (LiveCallGuard, mpsc::Receiver<LiveRequest>) {
        let (publisher, snapshot) = watch::channel(first.clone());
        let (sender, requests) = mpsc::channel(END_MAILBOX_DEPTH);
        self.lock().insert(
            first.id.clone(),
            Entry {
                tenant: first.tenant,
                snapshot,
                requests: sender.clone(),
                legs: Vec::new(),
            },
        );
        (
            LiveCallGuard {
                registry: Arc::clone(self),
                id: first.id,
                publisher,
                requests: sender,
            },
            requests,
        )
    }

    /// The calls of `tenant` on this node, oldest first.
    pub fn list(&self, tenant: &TenantId) -> Vec<LiveCall> {
        let mut calls: Vec<LiveCall> = self
            .lock()
            .values()
            .filter(|entry| &entry.tenant == tenant)
            .map(|entry| entry.snapshot.borrow().clone())
            .collect();
        calls.sort_by(|first, second| {
            first
                .started_at
                .cmp(&second.started_at)
                .then_with(|| first.id.cmp(&second.id))
        });
        calls
    }

    /// How many calls are registered, of every organisation.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// Whether a call with this Call-ID is registered, of any organisation.
    pub fn contains(&self, id: &str) -> bool {
        self.lock().contains_key(id)
    }

    /// Whether no call is registered.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ask the actor of `tenant`'s call `id` to end it, `by` being who asked, and wait for it to say it did.
    ///
    /// A call of another organisation is [`EndError::NotFound`], exactly as one that does not exist is, so
    /// the answer does not say that the Call-ID is somebody else's.
    pub async fn end(&self, tenant: &TenantId, id: &str, by: &str) -> Result<(), EndError> {
        let sender = self.mailbox(tenant, id).ok_or(EndError::NotFound)?;
        let (reply, answer) = oneshot::channel();
        let request = LiveRequest::End(EndRequest {
            by: by.to_owned(),
            reply,
        });
        tokio::time::timeout(END_ANSWER_DEADLINE, async {
            // A closed mailbox or a dropped reply is the actor having finished the call while this waited.
            sender.send(request).await.map_err(|_| EndError::Gone)?;
            match answer.await {
                Ok(EndReply::Ended) => Ok(()),
                Ok(EndReply::AlreadyGone) | Err(_) => Err(EndError::Gone),
                Ok(EndReply::Failed(reason)) => Err(EndError::Failed(reason)),
            }
        })
        .await
        .unwrap_or(Err(EndError::TimedOut))
    }

    /// Ask the actor of `tenant`'s call `id` to switch its translation on or off, `by` being who asked, and
    /// wait for it to say the engine accepted or refused. Another organisation's call is
    /// [`TranslationError::NotFound`], as it is for [`Self::end`].
    pub async fn translate(
        &self,
        tenant: &TenantId,
        id: &str,
        on: bool,
        languages: TranslationLanguages,
        by: &str,
    ) -> Result<(), TranslationError> {
        let sender = self.mailbox(tenant, id).ok_or(TranslationError::NotFound)?;
        let (reply, answer) = oneshot::channel();
        let request = LiveRequest::Translation(TranslationRequest {
            on,
            languages,
            by: by.to_owned(),
            reply,
        });
        tokio::time::timeout(TRANSLATION_ANSWER_DEADLINE, async {
            sender
                .send(request)
                .await
                .map_err(|_| TranslationError::Gone)?;
            match answer.await {
                Ok(TranslationReply::Switched) => Ok(()),
                Ok(TranslationReply::Refused(refusal)) => Err(TranslationError::Refused(refusal)),
                Ok(TranslationReply::AlreadyGone) | Err(_) => Err(TranslationError::Gone),
            }
        })
        .await
        .unwrap_or(Err(TranslationError::TimedOut))
    }

    /// Ask the actor of the call that sent the leg `ask.leg` to judge and carry out the transfer `ask` names,
    /// `from` being the node that asked, and wait until it has come to an end.
    ///
    /// **The leg is the only claim that is believed.** The call is the one that holds a leg with that Call-ID,
    /// and it reads for itself which extension it rang there; a Call-ID no call here sent is
    /// [`RelayError::NoSuchCall`], as one that is over is.
    pub async fn transfer_from_leg(
        &self,
        ask: TransferAsk,
        from: &NodeId,
    ) -> Result<TransferAnswer, RelayError> {
        let sender = self
            .lock()
            .values()
            .find(|entry| entry.legs.contains(&ask.leg))
            .map(|entry| entry.requests.clone())
            .ok_or(RelayError::NoSuchCall)?;
        let (reply, answer) = oneshot::channel();
        let request = LiveRequest::Transfer(TransferRequest {
            ask,
            from: from.clone(),
            reply,
        });
        tokio::time::timeout(TRANSFER_ANSWER_DEADLINE, async {
            // A closed mailbox or a dropped reply is the call having ended while this waited.
            sender
                .send(request)
                .await
                .map_err(|_| RelayError::NoSuchCall)?;
            answer.await.map_err(|_| RelayError::NoSuchCall)
        })
        .await
        .unwrap_or_else(|_| {
            Err(RelayError::Unreachable(
                "the call did not answer in time".to_owned(),
            ))
        })
    }

    /// The mailbox of `tenant`'s call `id`, when this node carries it for that organisation.
    fn mailbox(&self, tenant: &TenantId, id: &str) -> Option<mpsc::Sender<LiveRequest>> {
        let index = self.lock();
        match index.get(id) {
            Some(entry) if &entry.tenant == tenant => Some(entry.requests.clone()),
            _ => None,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A registered call, for as long as its actor holds it.
pub struct LiveCallGuard {
    registry: Arc<LiveCallRegistry>,
    id: String,
    publisher: watch::Sender<LiveCall>,
    requests: mpsc::Sender<LiveRequest>,
}

impl LiveCallGuard {
    /// Remember that the call sent a leg with this Call-ID, so a transfer asked about on that leg finds it.
    pub fn note_leg(&self, sip_call_id: &str) {
        let mut index = self.registry.lock();
        if let Some(entry) = index
            .get_mut(&self.id)
            .filter(|entry| entry.requests.same_channel(&self.requests))
            && !entry.legs.iter().any(|known| known == sip_call_id)
        {
            if entry.legs.len() >= LEGS_REMEMBERED {
                let _ = entry.legs.remove(0);
            }
            entry.legs.push(sip_call_id.to_owned());
        }
    }

    /// Publish what the call is now. Nothing is sent, and nobody woken, when it is what was published last.
    pub fn publish(&self, now: LiveCall) {
        self.publisher.send_if_modified(|current| {
            if *current == now {
                false
            } else {
                *current = now;
                true
            }
        });
    }
}

impl Drop for LiveCallGuard {
    fn drop(&mut self) {
        let mut index = self.registry.lock();
        // Only this call's own entry: a second call that came in under the same Call-ID has replaced it and
        // is not ours to remove.
        if index
            .get(&self.id)
            .is_some_and(|entry| entry.requests.same_channel(&self.requests))
        {
            index.remove(&self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tenant(name: &str) -> TenantId {
        TenantId::new(name)
    }

    fn call(id: &str, owner: &str) -> LiveCall {
        LiveCall {
            id: id.to_owned(),
            tenant: tenant(owner),
            node: "pbx-a".to_owned(),
            caller_number: "+15550100".to_owned(),
            caller_name: String::new(),
            dialled_number: "+15550101".to_owned(),
            caller_extension: None,
            direction: "inbound".to_owned(),
            flow_id: None,
            flow_name: "Main".to_owned(),
            flow_version: 1,
            block: Some("Greeting".to_owned()),
            ringing: Vec::new(),
            connected_to: None,
            started_at: jiff::Timestamp::UNIX_EPOCH,
            answered_at: None,
            translation: TranslationState::Off,
            bot: None,
            call_id: None,
            steps: Vec::new(),
        }
    }

    async fn next_end(requests: &mut mpsc::Receiver<LiveRequest>) -> EndRequest {
        match requests.recv().await.expect("a request") {
            LiveRequest::End(request) => request,
            other => panic!("expected a request to end the call, got {other:?}"),
        }
    }

    async fn next_translation(requests: &mut mpsc::Receiver<LiveRequest>) -> TranslationRequest {
        match requests.recv().await.expect("a request") {
            LiveRequest::Translation(request) => request,
            other => panic!("expected a translation request, got {other:?}"),
        }
    }

    #[test]
    fn a_call_is_listed_for_its_organisation_and_for_no_other() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, _requests) = registry.register(call("one", "org-a"));
        // The positive control beside the negative: its own organisation sees it.
        assert_eq!(registry.list(&tenant("org-a")).len(), 1);
        assert!(registry.list(&tenant("org-b")).is_empty());
    }

    #[test]
    fn the_registry_drains_when_the_guards_are_dropped() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let guards: Vec<_> = (0..50)
            .map(|index| registry.register(call(&format!("call-{index}"), "org-a")))
            .collect();
        assert_eq!(registry.len(), 50);
        drop(guards);
        assert!(registry.is_empty(), "every ended call leaves the registry");
    }

    #[test]
    fn a_registered_call_is_found_by_its_call_id_until_its_guard_drops() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (guard, _requests) = registry.register(call("one", "org-a"));
        assert!(registry.contains("one"));
        assert!(!registry.contains("two"));
        drop(guard);
        assert!(!registry.contains("one"));
    }

    #[test]
    fn a_later_snapshot_replaces_the_earlier_one() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (guard, _requests) = registry.register(call("one", "org-a"));
        let mut next = call("one", "org-a");
        next.ringing = vec!["100".to_owned()];
        next.block = Some("Ring".to_owned());
        guard.publish(next.clone());
        assert_eq!(registry.list(&tenant("org-a")), vec![next]);
    }

    #[test]
    fn a_dropped_guard_does_not_remove_a_call_that_replaced_it() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (first, _first_requests) = registry.register(call("same", "org-a"));
        let (_second, _second_requests) = registry.register(call("same", "org-a"));
        drop(first);
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn the_extensions_a_member_holds_pick_out_the_calls_that_involve_them() {
        let mut ringing = call("one", "org-a");
        ringing.ringing = vec!["101".to_owned(), "102".to_owned()];
        let mut connected = call("two", "org-a");
        connected.connected_to = Some("103".to_owned());
        let mut placed = call("three", "org-a");
        placed.caller_extension = Some("104".to_owned());
        let held = vec!["102".to_owned(), "103".to_owned(), "104".to_owned()];
        assert!(ringing.involves(&held));
        assert!(connected.involves(&held));
        assert!(placed.involves(&held));
        assert!(!call("four", "org-a").involves(&held));
        assert!(!ringing.involves(&["999".to_owned()]));
    }

    #[tokio::test]
    async fn ending_a_call_waits_for_the_actor_and_reports_what_it_said() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, mut requests) = registry.register(call("one", "org-a"));
        let actor = tokio::spawn(async move {
            let request = next_end(&mut requests).await;
            assert_eq!(request.by, "Alex");
            let _ = request.reply.send(EndReply::Ended);
        });
        assert_eq!(registry.end(&tenant("org-a"), "one", "Alex").await, Ok(()));
        actor.await.expect("the actor ran");
    }

    #[tokio::test]
    async fn a_call_of_another_organisation_cannot_be_ended() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, mut requests) = registry.register(call("one", "org-a"));
        assert_eq!(
            registry.end(&tenant("org-b"), "one", "Alex").await,
            Err(EndError::NotFound)
        );
        assert!(
            requests.try_recv().is_err(),
            "the actor was never asked on another organisation's say-so"
        );
        // And the control: its own organisation's request reaches it.
        let actor = tokio::spawn(async move {
            let request = next_end(&mut requests).await;
            let _ = request.reply.send(EndReply::Ended);
        });
        assert_eq!(registry.end(&tenant("org-a"), "one", "Alex").await, Ok(()));
        actor.await.expect("the actor ran");
    }

    #[tokio::test]
    async fn a_call_that_ended_while_the_request_waited_is_gone_not_ended() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (guard, requests) = registry.register(call("one", "org-a"));
        // The actor is finished with the call: its mailbox is gone, but the guard has not dropped yet.
        drop(requests);
        assert_eq!(
            registry.end(&tenant("org-a"), "one", "Alex").await,
            Err(EndError::Gone)
        );
        drop(guard);
        assert_eq!(
            registry.end(&tenant("org-a"), "one", "Alex").await,
            Err(EndError::NotFound)
        );
    }

    #[tokio::test]
    async fn a_refusal_from_the_actor_is_reported_and_not_swallowed() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, mut requests) = registry.register(call("one", "org-a"));
        let actor = tokio::spawn(async move {
            let request = next_end(&mut requests).await;
            let _ = request.reply.send(EndReply::Failed("busy".to_owned()));
        });
        assert_eq!(
            registry.end(&tenant("org-a"), "one", "Alex").await,
            Err(EndError::Failed("busy".to_owned()))
        );
        actor.await.expect("the actor ran");
    }

    #[tokio::test]
    async fn switching_translation_waits_for_the_actor_and_carries_which_way_and_who() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, mut requests) = registry.register(call("one", "org-a"));
        let actor = tokio::spawn(async move {
            let on = next_translation(&mut requests).await;
            assert!(on.on);
            assert_eq!(on.by, "Alex");
            let _ = on.reply.send(TranslationReply::Switched);
            let off = next_translation(&mut requests).await;
            assert!(!off.on);
            let _ = off.reply.send(TranslationReply::Switched);
        });
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Ok(())
        );
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    false,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Ok(())
        );
        actor.await.expect("the actor ran");
    }

    #[tokio::test]
    async fn translation_of_another_organisations_call_is_not_found_and_never_reaches_the_actor() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, mut requests) = registry.register(call("one", "org-a"));
        assert_eq!(
            registry
                .translate(
                    &tenant("org-b"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Err(TranslationError::NotFound)
        );
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "two",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Err(TranslationError::NotFound)
        );
        assert!(requests.try_recv().is_err());
        // The control: its own organisation's request reaches the actor.
        let actor = tokio::spawn(async move {
            let request = next_translation(&mut requests).await;
            let _ = request.reply.send(TranslationReply::Switched);
        });
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Ok(())
        );
        actor.await.expect("the actor ran");
    }

    #[tokio::test]
    async fn a_refusal_of_translation_is_reported_with_its_reason_and_a_gone_call_is_gone() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (guard, mut requests) = registry.register(call("one", "org-a"));
        let actor = tokio::spawn(async move {
            let request = next_translation(&mut requests).await;
            let _ = request
                .reply
                .send(TranslationReply::Refused(TranslationRefusal::NoTranslator));
            let request = next_translation(&mut requests).await;
            let _ = request.reply.send(TranslationReply::AlreadyGone);
            drop(requests);
        });
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Err(TranslationError::Refused(TranslationRefusal::NoTranslator))
        );
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Err(TranslationError::Gone)
        );
        actor.await.expect("the actor ran");
        // The actor has finished with the call, though its guard has not dropped yet.
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Err(TranslationError::Gone)
        );
        drop(guard);
    }

    #[tokio::test]
    async fn an_end_request_and_a_translation_request_share_one_mailbox_in_order() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (_guard, mut requests) = registry.register(call("one", "org-a"));
        let actor = tokio::spawn(async move {
            let on = next_translation(&mut requests).await;
            let _ = on.reply.send(TranslationReply::Switched);
            let end = next_end(&mut requests).await;
            let _ = end.reply.send(EndReply::Ended);
        });
        assert_eq!(
            registry
                .translate(
                    &tenant("org-a"),
                    "one",
                    true,
                    TranslationLanguages::default(),
                    "Alex"
                )
                .await,
            Ok(())
        );
        assert_eq!(registry.end(&tenant("org-a"), "one", "Alex").await, Ok(()));
        actor.await.expect("the actor ran");
    }

    fn ask_about(leg: &str) -> TransferAsk {
        TransferAsk {
            leg: leg.to_owned(),
            refer_to: "sip:203@office.test".to_owned(),
            attended: false,
            from_tag: None,
        }
    }

    fn the_other_node() -> NodeId {
        NodeId::parse("pbx-b").expect("a node id")
    }

    #[tokio::test]
    async fn a_transfer_asked_about_a_leg_reaches_the_call_that_sent_it_and_no_other() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (first, mut first_requests) = registry.register(call("one", "org-a"));
        let (second, mut second_requests) = registry.register(call("two", "org-a"));
        first.note_leg("hop-to-b-1");
        second.note_leg("hop-to-b-2");
        let actor = tokio::spawn(async move {
            match second_requests.recv().await.expect("a request") {
                LiveRequest::Transfer(request) => {
                    assert_eq!(request.ask.leg, "hop-to-b-2");
                    assert_eq!(request.from.as_str(), "pbx-b");
                    let _ = request.reply.send(TransferAnswer::Carried);
                }
                other => panic!("expected a transfer request, got {other:?}"),
            }
        });
        // The positive control: the leg the second call sent is answered by the second call.
        assert_eq!(
            registry
                .transfer_from_leg(ask_about("hop-to-b-2"), &the_other_node())
                .await,
            Ok(TransferAnswer::Carried)
        );
        actor.await.expect("the actor ran");
        // And the first call, which sent another leg, was never asked.
        assert!(first_requests.try_recv().is_err());
        // A Call-ID no call sent is nobody's.
        assert_eq!(
            registry
                .transfer_from_leg(ask_about("a-leg-nobody-sent"), &the_other_node())
                .await,
            Err(RelayError::NoSuchCall)
        );
    }

    #[tokio::test]
    async fn a_transfer_asked_about_a_call_that_ended_while_it_waited_is_no_such_call() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (guard, mut requests) = registry.register(call("one", "org-a"));
        guard.note_leg("hop-to-b");
        let actor = tokio::spawn(async move {
            // The call ends without answering: its reply is dropped.
            let _ = requests.recv().await;
        });
        assert_eq!(
            registry
                .transfer_from_leg(ask_about("hop-to-b"), &the_other_node())
                .await,
            Err(RelayError::NoSuchCall)
        );
        actor.await.expect("the actor ran");
    }

    #[tokio::test]
    async fn a_call_that_ended_takes_its_legs_with_it() {
        let registry = Arc::new(LiveCallRegistry::new(
            NodeId::parse("pbx-a").expect("a node id"),
        ));
        let (guard, _requests) = registry.register(call("one", "org-a"));
        guard.note_leg("hop-to-b");
        guard.note_leg("hop-to-b");
        assert!(registry.lock().values().all(|entry| entry.legs.len() == 1));
        drop(guard);
        assert!(registry.is_empty());
        assert_eq!(
            registry
                .transfer_from_leg(ask_about("hop-to-b"), &the_other_node())
                .await,
            Err(RelayError::NoSuchCall)
        );
    }

    #[test]
    fn a_refusal_survives_the_hop_between_nodes_as_it_was() {
        for refusal in [
            TranslationRefusal::NotConnected,
            TranslationRefusal::AlreadyOn,
            TranslationRefusal::LanguageUnknown { side: Side::Callee },
            TranslationRefusal::Engine {
                reason: "ws-split-seated".to_owned(),
            },
            TranslationRefusal::LimitReached(crate::translation_limits::Reached {
                scope: crate::translation_limits::Scope::Deployment,
                limit: 4,
            }),
        ] {
            let wire = serde_json::to_string(&refusal).expect("serialises");
            assert_eq!(
                serde_json::from_str::<TranslationRefusal>(&wire).expect("reads back"),
                refusal
            );
        }
    }

    #[test]
    fn a_snapshot_from_a_node_that_predates_translation_reads_as_off() {
        let mut value = serde_json::to_value(call("one", "org-a")).expect("serialises");
        value
            .as_object_mut()
            .expect("an object")
            .remove("translation");
        let read: LiveCall = serde_json::from_value(value).expect("an older node's snapshot");
        assert_eq!(read.translation, TranslationState::Off);
    }
}
