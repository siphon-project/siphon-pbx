//! Whether siphon-sip should ask an INVITE to prove which phone it is, before it hands the call over.
//!
//! A phone's call is tied to it by the connection it registered on (`registrations::extension_by_source`).
//! A phone that calls on another connection (a softphone that resolved the SIP domain again and reached the
//! other node, or one whose connection dropped) matches no binding and would be a stranger, dropped without
//! a response. siphon-sip's script therefore asks here, for an INVITE that matched no binding of its From's,
//! whether to challenge it with a digest, and under which realm; the identity it proves is handed over with
//! the call and names the caller (`siphon_pbx_control::resolve`).
//!
//! **Only an INVITE that names one of our organisations is challenged**, under that organisation's own SIP
//! domain, and never one from a source the PBX already trusts for what it is (a trunk, an S-CSCF, Microsoft,
//! Meta, another node of the cluster): those are routed as they always were. Anything else passes unchanged,
//! so a stranger naming none of our domains is still dropped without a word.
//!
//! The answer needs what only the call path knows (the trusted networks), which this crate cannot reach, so
//! it is behind the [`InviteCallers`] trait; the process wires the call resolver in through the slot.

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use crate::error::Result;

/// What to do with an INVITE before it is handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InviteCheck {
    /// Hand it over as it is.
    Pass,
    /// Challenge it with a digest under `realm`, an organisation's SIP domain, and hand it over with the
    /// identity it proves.
    Challenge { realm: String },
}

/// An answer, once it arrives.
pub type CheckFuture<'a> = Pin<Box<dyn Future<Output = Result<InviteCheck>> + Send + 'a>>;

/// Answers [`InviteCheck`]s.
pub trait InviteCallers: Send + Sync + 'static {
    /// What to do with an INVITE that arrived from `binding` (`sip:<ip>:<port>;transport=<proto>`, the shape
    /// the registrar records a binding's source in) at `address`, whose From names the host `from_host`, at
    /// `now`.
    fn check<'a>(
        &'a self,
        binding: Option<&'a str>,
        address: Option<IpAddr>,
        from_host: &'a str,
        now: jiff::Timestamp,
    ) -> CheckFuture<'a>;
}

/// Where the process puts its [`InviteCallers`] once the call resolver exists. Until one is set (a node
/// without telephony) every INVITE passes, which is what it did before this existed.
#[derive(Default)]
pub struct InviteCallersSlot {
    inner: OnceLock<Arc<dyn InviteCallers>>,
}

impl InviteCallersSlot {
    /// Set the answerer. The first one stays.
    pub fn set(&self, callers: Arc<dyn InviteCallers>) {
        let _ = self.inner.set(callers);
    }
}

impl InviteCallers for InviteCallersSlot {
    fn check<'a>(
        &'a self,
        binding: Option<&'a str>,
        address: Option<IpAddr>,
        from_host: &'a str,
        now: jiff::Timestamp,
    ) -> CheckFuture<'a> {
        match self.inner.get() {
            Some(callers) => callers.check(binding, address, from_host, now),
            None => Box::pin(async { Ok(InviteCheck::Pass) }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Always;
    impl InviteCallers for Always {
        fn check<'a>(
            &'a self,
            _: Option<&'a str>,
            _: Option<IpAddr>,
            from: &'a str,
            _: jiff::Timestamp,
        ) -> CheckFuture<'a> {
            Box::pin(async move {
                Ok(InviteCheck::Challenge {
                    realm: from.to_owned(),
                })
            })
        }
    }

    #[tokio::test]
    async fn an_unset_slot_passes_every_invite_and_a_set_one_answers() {
        let slot = InviteCallersSlot::default();
        assert_eq!(
            slot.check(None, None, "office.test", jiff::Timestamp::UNIX_EPOCH)
                .await
                .expect("answer"),
            InviteCheck::Pass
        );
        slot.set(Arc::new(Always));
        assert_eq!(
            slot.check(None, None, "office.test", jiff::Timestamp::UNIX_EPOCH)
                .await
                .expect("answer"),
            InviteCheck::Challenge {
                realm: "office.test".to_owned()
            }
        );
    }
}
