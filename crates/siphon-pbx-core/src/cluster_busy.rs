//! Whether an extension is busy anywhere in the cluster, and until when.
//!
//! One node knows only its own calls ([`crate::live_call_registry`]), so a question like "is 201 free?"
//! asked of one node's memory is wrong on a cluster: 201 may be on a call another node carries. This is the
//! shared answer, for anything that has to decide whether to ring an extension: the queue engines use it
//! before offering an agent, and a flow block that reads an extension's availability can use it the same
//! way.
//!
//! **Busy** is an extension that is the caller or the connected party of a live call on any node, or that
//! holds an unexpired claim ([`crate::offer_claims`]): ringing for a queue caller now, or wrapping up after
//! a queue call. The first has no known end; the second says when it ends.
//!
//! **A node that cannot be asked is reported, and the answer is "not busy" for what it might carry.** That
//! is deliberate and is the caller's to act on: the report names the unreachable nodes, and a caller that
//! must not ring twice has the offer claim as its guard, because every node shares the database.
//!
//! The call lists come from the HTTP API's cluster fan-out, which this crate cannot reach, so the answer is
//! behind the [`ClusterBusy`] trait and the process that has both wires one in.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use crate::TenantId;
use crate::live_call_registry::LiveCall;
use crate::offer_claims::{ClaimKind, Hold};

/// Why an extension is busy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Busy {
    /// On a live call, which ends when it ends: the call's id and the node carrying it, so a call that is
    /// wrongly still listed can be found.
    OnCall { call: String, node: String },
    /// Being offered a queue caller, claimed until this instant.
    Offered(jiff::Timestamp),
    /// Wrapping up after a queue call until this instant.
    WrapUp(jiff::Timestamp),
}

impl Busy {
    /// On the live call `call`, which `node` carries.
    pub fn on_call(call: impl Into<String>, node: impl Into<String>) -> Self {
        Self::OnCall {
            call: call.into(),
            node: node.into(),
        }
    }
}

/// The busy extensions among those asked about, and the nodes that could not be asked.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ClusterBusyReport {
    /// Only the extensions that are busy.
    pub busy: BTreeMap<String, Busy>,
    /// Nodes that did not answer, so what they carry is not in `busy`.
    pub unreachable: Vec<String>,
}

/// An answer, once it arrives.
pub type BusyFuture<'a> = Pin<Box<dyn Future<Output = ClusterBusyReport> + Send + 'a>>;

/// Answers [`ClusterBusyReport`]s.
pub trait ClusterBusy: Send + Sync + 'static {
    /// Which of `extensions` are busy anywhere in the cluster, for `tenant`.
    fn busy<'a>(&'a self, tenant: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a>;
}

/// What `calls` and `holds` say about `extensions`. A live call wins over a hold, as it has no end to name.
pub fn busy_extensions(
    calls: &[LiveCall],
    holds: &[Hold],
    extensions: &[String],
) -> BTreeMap<String, Busy> {
    let mut busy = BTreeMap::new();
    for hold in holds {
        if extensions.contains(&hold.extension) {
            let reason = match hold.kind {
                ClaimKind::Offered => Busy::Offered(hold.until),
                ClaimKind::WrapUp => Busy::WrapUp(hold.until),
            };
            let _ = busy.insert(hold.extension.clone(), reason);
        }
    }
    for call in calls {
        for extension in call.caller_extension.iter().chain(call.connected_to.iter()) {
            if extensions.contains(extension) {
                let _ = busy.insert(extension.clone(), Busy::on_call(&call.id, &call.node));
            }
        }
    }
    busy
}

/// Where the process's [`ClusterBusy`] is put once it can be built, because the one that reaches the other
/// nodes needs the HTTP API's state, which does not exist yet when the queues are made. Until one is set it
/// answers that nobody is busy, which is what a node that is not clustered would answer anyway.
#[derive(Default)]
pub struct ClusterBusySlot {
    inner: OnceLock<Arc<dyn ClusterBusy>>,
}

impl ClusterBusySlot {
    /// Set the answerer. The first one stays.
    pub fn set(&self, busy: Arc<dyn ClusterBusy>) {
        let _ = self.inner.set(busy);
    }
}

impl ClusterBusy for ClusterBusySlot {
    fn busy<'a>(&'a self, tenant: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a> {
        match self.inner.get() {
            Some(busy) => busy.busy(tenant, extensions),
            None => Box::pin(async { ClusterBusyReport::default() }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(caller: Option<&str>, connected: Option<&str>, ringing: &[&str]) -> LiveCall {
        LiveCall {
            id: "call".to_owned(),
            tenant: TenantId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
            node: "node-b".to_owned(),
            caller_number: "100".to_owned(),
            caller_name: String::new(),
            dialled_number: "200".to_owned(),
            caller_extension: caller.map(str::to_owned),
            direction: "inbound".to_owned(),
            flow_id: None,
            flow_name: "flow".to_owned(),
            flow_version: 1,
            block: None,
            ringing: ringing.iter().map(|number| (*number).to_owned()).collect(),
            connected_to: connected.map(str::to_owned),
            started_at: jiff::Timestamp::UNIX_EPOCH,
            answered_at: None,
            translation: crate::live_call_registry::TranslationState::Off,
            bot: None,
            call_id: None,
            steps: Vec::new(),
        }
    }

    fn names(numbers: &[&str]) -> Vec<String> {
        numbers.iter().map(|number| (*number).to_owned()).collect()
    }

    #[test]
    fn the_caller_and_the_connected_party_of_a_live_call_are_busy_and_nobody_else() {
        let calls = [call(Some("201"), Some("202"), &["203"])];
        let busy = busy_extensions(&calls, &[], &names(&["201", "202", "203", "204"]));
        assert_eq!(busy.get("201"), Some(&Busy::on_call("call", "node-b")));
        assert_eq!(busy.get("202"), Some(&Busy::on_call("call", "node-b")));
        // Ringing is not busy: the extension may still take the call that is ringing it.
        assert_eq!(busy.get("203"), None);
        // The control: an extension on no call is not reported.
        assert_eq!(busy.get("204"), None);
    }

    #[test]
    fn a_hold_says_what_it_is_for_and_until_when_and_a_live_call_wins_over_it() {
        let until: jiff::Timestamp = "2026-12-14T10:00:00Z".parse().unwrap_or_default();
        let hold = |extension: &str, kind| Hold {
            extension: extension.to_owned(),
            kind,
            until,
        };
        let holds = [
            hold("201", ClaimKind::Offered),
            hold("202", ClaimKind::WrapUp),
            hold("203", ClaimKind::WrapUp),
        ];
        let calls = [call(None, Some("203"), &[])];
        let busy = busy_extensions(&calls, &holds, &names(&["201", "202", "203"]));
        assert_eq!(busy.get("201"), Some(&Busy::Offered(until)));
        assert_eq!(busy.get("202"), Some(&Busy::WrapUp(until)));
        assert_eq!(busy.get("203"), Some(&Busy::on_call("call", "node-b")));
    }

    #[test]
    fn only_the_extensions_asked_about_are_reported() {
        let calls = [call(Some("201"), None, &[])];
        assert!(busy_extensions(&calls, &[], &names(&["999"])).is_empty());
    }

    #[tokio::test]
    async fn an_unset_slot_says_nobody_is_busy_and_a_set_one_answers() {
        struct Everybody;
        impl ClusterBusy for Everybody {
            fn busy<'a>(&'a self, _: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a> {
                Box::pin(async move {
                    ClusterBusyReport {
                        busy: extensions
                            .iter()
                            .map(|extension| (extension.clone(), Busy::on_call("call", "node-b")))
                            .collect(),
                        unreachable: Vec::new(),
                    }
                })
            }
        }
        let tenant = TenantId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
        let slot = ClusterBusySlot::default();
        let asked = names(&["201"]);
        assert!(slot.busy(&tenant, &asked).await.busy.is_empty());
        slot.set(Arc::new(Everybody));
        assert_eq!(slot.busy(&tenant, &asked).await.busy.len(), 1);
    }
}
