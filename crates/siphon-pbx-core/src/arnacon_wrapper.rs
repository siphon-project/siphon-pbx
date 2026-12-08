//! siphon-pbx as the Arnacon wrapper siphon-sip's app listener asks: whose signature a request carries,
//! whether an identity may still call, and waking an app that is not connected.
//!
//! siphon-sip terminates the Arnacon app protocol (HTTPS `/notify` and a WebRTC data channel) and asks a
//! controller three things over HTTP, each a contract of siphon-sip's own (`src/app_client/auth.rs` and
//! `src/app_client/wake.rs` in siphon-sip):
//!
//! * **verify** (`POST <auth.url>` with a signature): whose signature `x_sign` over `x_data` is. The answer's
//!   identity must be the `from` the app claimed, byte for byte, or siphon-sip refuses it;
//! * **recheck** (`POST <auth.url>` with `recheck: true` and no signature): whether an identity verified
//!   earlier may still call, asked before each call an app places over a channel already up;
//! * **wake** and **cancel** (`POST <wake.url>`): push a call to an app that has no channel up, and stop the
//!   push when the call ends first.
//!
//! What each answers is decided here, against the deployment's Arnacon lines ([`crate::arnacon`]): an
//! identity may call only while it is bound to an extension of an enabled organisation.
//!
//! **Two of the three need the chain.** Recovering the signer of an EIP-191 signature and checking the wallet
//! owns the identity is a [`Verifier`], `arnacon_chain::ChainVerifier` on a deployment that is an Arnacon
//! endpoint; executing the identity's on-chain push plan is a [`Pusher`], `arnacon_notifier::ChainPusher`
//! there. Without one (a wrapper built in code, or a pusher whose key could not be made), verify answers
//! `verifier-unavailable` and wake answers `wake-unavailable`, each with an `error!`: siphon-sip refuses the
//! request (403) and fails the call (480 Wake Failed). That is failing closed, never a yes: no app is let in
//! on a signature nobody checked.
//!
//! A verify reads the identity's binding **before** its signature, so only an identity bound here costs a
//! chain lookup: the app listener is public, and any well-formed name would otherwise spend the RPC
//! provider's quota.

use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::arnacon::{self, Standing, check_identity};
use crate::db::Database;

/// What a [`Verifier`] or a [`Pusher`] answers with, boxed so either can be held as a trait object.
pub type Pending<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A request's signature, as siphon-sip sends it to be verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed {
    /// The app listener's name in siphon-sip's configuration.
    pub listener: String,
    /// The identity the app claims.
    pub from: String,
    /// What it dialled.
    pub to: String,
    pub x_sign: String,
    pub x_data: String,
    /// When siphon-sip took the request, in milliseconds since the epoch.
    pub received_at: u64,
    /// The app's `serviceProvider`, when it sent one.
    pub service_provider: Option<String>,
}

/// Why a signature was not verified.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyFailure {
    /// The signature is not a valid one, or not the owner's: siphon-sip is told `status` (one of
    /// [`status`]), and `reason` is for the log.
    #[error("refused ({status}): {reason}")]
    Refused {
        status: &'static str,
        reason: String,
    },
    /// What it is checked against (the chain) could not be asked. siphon-sip answers the app 503, which it
    /// may retry, rather than let it through.
    #[error("unavailable: {0}")]
    Unavailable(String),
}

/// Whose signature a request carries: recovers the signer and checks it owns an identity
/// (`arnacon_chain::ChainVerifier`).
pub trait Verifier: Send + Sync + Debug {
    /// The identity whose owner signed `signed.x_data`, in the form it is stored in
    /// ([`check_identity`]).
    fn signer<'a>(&'a self, signed: &'a Signed) -> Pending<'a, Result<String, VerifyFailure>>;
}

/// siphon-sip's wake: ring an app identity that has no channel up, with siphon-sip's own data-only offer.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Wake {
    pub listener: String,
    /// Who is called.
    pub identity: String,
    /// Who calls.
    pub caller: String,
    pub caller_display: Option<String>,
    /// 128 random bits, hex: the app names it in its answer.
    pub call_nonce: String,
    /// The pair's session id, as the app keys a call.
    pub session_id: String,
    /// siphon-sip's data-only offer (RFC 8841) for the app to answer.
    pub sdp: String,
    /// The offer's ICE candidates, as the app adds them: `{candidate, sdpMid, sdpMLineIndex}`.
    pub candidates: Vec<serde_json::Value>,
    /// When it was sent, and when no answer is taken any more, in milliseconds since the epoch.
    pub sent_at: u64,
    pub expires_at: u64,
}

/// siphon-sip's cancel: a woken call ended before the app answered, so its devices stop ringing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Cancel {
    pub listener: String,
    pub identity: String,
    pub call_nonce: String,
    /// `caller-cancelled`, `answered-elsewhere` or `declined`.
    pub reason: String,
}

/// One request to the wake URL.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WakeRequest {
    Wake(Wake),
    Cancel(Cancel),
}

/// What came of a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pushed {
    /// Sent to `devices` devices.
    Devices(u64),
    /// The identity has no device to push to.
    NoDevice,
}

/// Pushes a call to an app's devices, and stops it (`arnacon_notifier::ChainPusher`).
pub trait Pusher: Send + Sync + Debug {
    fn wake<'a>(&'a self, wake: &'a Wake) -> Pending<'a, Result<Pushed, String>>;
    fn cancel<'a>(&'a self, cancel: &'a Cancel) -> Pending<'a, Result<(), String>>;
}

/// The chain-backed half of the wrapper, as this deployment has it.
#[derive(Debug, Clone, Default)]
pub struct Wrapper {
    pub verifier: Option<std::sync::Arc<dyn Verifier>>,
    pub pusher: Option<std::sync::Arc<dyn Pusher>>,
}

impl Wrapper {
    /// The wrapper a deployment runs: the chain verifier and the chain pusher wherever Arnacon is enabled
    /// (whose RPC URL the configuration already required).
    pub fn for_config(config: &crate::arnacon_config::ArnaconConfig) -> Self {
        Self {
            verifier: crate::arnacon_chain::ChainVerifier::for_config(config)
                .map(|verifier| std::sync::Arc::new(verifier) as std::sync::Arc<dyn Verifier>),
            pusher: crate::arnacon_notifier::ChainPusher::for_config(config)
                .map(|pusher| std::sync::Arc::new(pusher) as std::sync::Arc<dyn Pusher>),
        }
    }
}

/// One request to the auth URL, as siphon-sip sends either kind: a verify carries a signature, a recheck
/// carries `recheck: true` and an identity. Read leniently, so a field siphon-sip adds later is no 400.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AuthRequest {
    pub listener: String,
    #[serde(default)]
    pub recheck: bool,
    pub identity: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub x_sign: Option<String>,
    pub x_data: Option<String>,
    pub received_at: u64,
    pub service_provider: Option<String>,
}

/// siphon-sip's answer shape for either kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AuthAnswer {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
    /// On a refused recheck: whether siphon-sip also ends the app's channel.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub close: bool,
}

impl AuthAnswer {
    fn allowed(identity: Option<String>) -> Self {
        Self {
            ok: true,
            identity,
            status: None,
            close: false,
        }
    }

    fn refused(status: &'static str, close: bool) -> Self {
        Self {
            ok: false,
            identity: None,
            status: Some(status),
            close,
        }
    }
}

/// siphon-sip's answer shape for a wake or a cancel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WakeAnswer {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pushed: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<&'static str>,
}

/// What the route answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply<T> {
    /// 200 with this body.
    Answer(T),
    /// The body could not be read as the request it claims to be: 400.
    Unreadable(&'static str),
    /// What the answer rests on could not be read: 503. siphon-sip refuses the request (a verify), or
    /// refuses the call and keeps the channel (a recheck), and nothing is let through.
    Unavailable,
    /// A push could not be stopped: 502. siphon-sip does not retry a cancel, and a device that missed it finds
    /// the call gone when its answer arrives.
    Failed,
}

/// The status siphon-sip is told for each refusal, and the app with it.
pub mod status {
    /// No extension is bound to the identity.
    pub const NOT_BOUND: &str = "not-bound";
    /// Its organisation is disabled.
    pub const ORGANISATION_DISABLED: &str = "organisation-disabled";
    /// No verifier is configured, so no signature can be checked.
    pub const VERIFIER_UNAVAILABLE: &str = "verifier-unavailable";
    /// The identity claimed is not in the form it is stored in: siphon-sip keys its sessions by the claim,
    /// and a binding taken away ends the sessions of the stored form, so the two must be the same string.
    pub const IDENTITY_NOT_CANONICAL: &str = "identity-not-canonical";
    /// The signature is someone else's.
    pub const IDENTITY_MISMATCH: &str = "identity-mismatch";
    /// The signature could not be read, or no key recovers from it.
    pub const SIGNATURE_REFUSED: &str = "signature-refused";
    /// The signature is valid, but its signer does not own the identity on the chain.
    pub const NOT_OWNER: &str = "not-owner";
    /// The identity is a DID, whose owner is kept by an off-chain mapping service this deployment cannot ask.
    pub const DID_UNSUPPORTED: &str = "did-unsupported";
    /// The identity has no device to push to (siphon-sip's own word for it: 480 App Not Reached).
    pub const NO_DEVICE: &str = "no-device";
    /// No pusher is configured, so no app can be woken.
    pub const WAKE_UNAVAILABLE: &str = "wake-unavailable";
    /// The push failed.
    pub const WAKE_FAILED: &str = "wake-failed";
}

/// Answer one request to the auth URL.
pub async fn authenticate(
    database: &Database,
    wrapper: &Wrapper,
    request: AuthRequest,
) -> Reply<AuthAnswer> {
    if request.recheck {
        let Some(identity) = request.identity else {
            return Reply::Unreadable("a recheck names an identity");
        };
        return recheck(database, &request.listener, &identity).await;
    }
    let (Some(from), Some(to), Some(x_sign), Some(x_data)) =
        (request.from, request.to, request.x_sign, request.x_data)
    else {
        return Reply::Unreadable("a verify carries from, to, x_sign and x_data");
    };
    let signed = Signed {
        listener: request.listener,
        from,
        to,
        x_sign,
        x_data,
        received_at: request.received_at,
        service_provider: request.service_provider,
    };
    verify(database, wrapper, &signed).await
}

async fn recheck(database: &Database, listener: &str, identity: &str) -> Reply<AuthAnswer> {
    match arnacon::standing(database, identity).await {
        Ok(Standing::Bound(_)) => Reply::Answer(AuthAnswer::allowed(None)),
        Ok(Standing::OrganisationDisabled(binding)) => {
            tracing::info!(%listener, %identity, organisation = %binding.tenant, "an Arnacon app may not call: its organisation is disabled");
            Reply::Answer(AuthAnswer::refused(status::ORGANISATION_DISABLED, true))
        }
        Ok(Standing::Unbound) => {
            tracing::info!(%listener, %identity, "an Arnacon app may not call: its identity is bound to no extension");
            Reply::Answer(AuthAnswer::refused(status::NOT_BOUND, true))
        }
        Err(error) => {
            tracing::error!(%error, %listener, %identity, "could not recheck an Arnacon identity; siphon-sip refuses the call and keeps the channel");
            Reply::Unavailable
        }
    }
}

async fn verify(database: &Database, wrapper: &Wrapper, signed: &Signed) -> Reply<AuthAnswer> {
    if check_identity(&signed.from).ok().as_deref() != Some(signed.from.as_str()) {
        tracing::info!(listener = %signed.listener, from = %signed.from, "an Arnacon request claims an identity not in its stored form");
        return Reply::Answer(AuthAnswer::refused(status::IDENTITY_NOT_CANONICAL, false));
    }
    // The binding first: only an identity bound here is worth a chain lookup.
    match arnacon::standing(database, &signed.from).await {
        Ok(Standing::Bound(_)) => {}
        Ok(Standing::OrganisationDisabled(_)) => {
            return Reply::Answer(AuthAnswer::refused(status::ORGANISATION_DISABLED, false));
        }
        Ok(Standing::Unbound) => {
            return Reply::Answer(AuthAnswer::refused(status::NOT_BOUND, false));
        }
        Err(error) => {
            tracing::error!(%error, listener = %signed.listener, from = %signed.from, "could not read an Arnacon identity's binding; siphon-sip refuses the request");
            return Reply::Unavailable;
        }
    }
    let Some(verifier) = wrapper.verifier.as_ref() else {
        tracing::error!(
            listener = %signed.listener,
            from = %signed.from,
            "an Arnacon app was refused: this deployment verifies no Arnacon signature, so no app request is let in"
        );
        return Reply::Answer(AuthAnswer::refused(status::VERIFIER_UNAVAILABLE, false));
    };
    let signer = match verifier.signer(signed).await {
        Ok(signer) => signer,
        Err(VerifyFailure::Refused { status, reason }) => {
            tracing::info!(listener = %signed.listener, from = %signed.from, %status, %reason, "an Arnacon signature was refused");
            return Reply::Answer(AuthAnswer::refused(status, false));
        }
        Err(VerifyFailure::Unavailable(reason)) => {
            tracing::error!(listener = %signed.listener, from = %signed.from, %reason, "could not verify an Arnacon signature; siphon-sip refuses the request");
            return Reply::Unavailable;
        }
    };
    if signer != signed.from {
        tracing::warn!(listener = %signed.listener, from = %signed.from, %signer, "an Arnacon request is signed by another identity than the one it claims");
        return Reply::Answer(AuthAnswer::refused(status::IDENTITY_MISMATCH, false));
    }
    Reply::Answer(AuthAnswer::allowed(Some(signer)))
}

/// Answer one request to the wake URL.
pub async fn wake(
    database: &Database,
    wrapper: &Wrapper,
    request: WakeRequest,
) -> Reply<WakeAnswer> {
    match request {
        WakeRequest::Wake(wake) => wake_one(database, wrapper, &wake).await,
        WakeRequest::Cancel(cancel) => cancel_one(wrapper, &cancel).await,
    }
}

fn no_device() -> WakeAnswer {
    WakeAnswer {
        ok: false,
        pushed: None,
        status: Some(status::NO_DEVICE),
    }
}

async fn wake_one(database: &Database, wrapper: &Wrapper, wake: &Wake) -> Reply<WakeAnswer> {
    match arnacon::standing(database, &wake.identity).await {
        Ok(Standing::Bound(_)) => {}
        // An identity nobody here may ring has no device here: the same 480 a device-less one gets.
        Ok(Standing::Unbound | Standing::OrganisationDisabled(_)) => {
            tracing::info!(listener = %wake.listener, identity = %wake.identity, "an Arnacon wake for an identity no enabled extension holds");
            return Reply::Answer(no_device());
        }
        Err(error) => {
            tracing::error!(%error, listener = %wake.listener, identity = %wake.identity, "could not read an Arnacon identity's binding for a wake; siphon-sip fails the call");
            return Reply::Unavailable;
        }
    }
    let Some(pusher) = wrapper.pusher.as_ref() else {
        tracing::error!(
            listener = %wake.listener,
            identity = %wake.identity,
            "an Arnacon app could not be rung: this deployment pushes to no Arnacon device yet, so siphon-sip fails the call (480)"
        );
        return Reply::Answer(WakeAnswer {
            ok: false,
            pushed: None,
            status: Some(status::WAKE_UNAVAILABLE),
        });
    };
    match pusher.wake(wake).await {
        Ok(Pushed::Devices(devices)) => Reply::Answer(WakeAnswer {
            ok: true,
            pushed: Some(devices),
            status: None,
        }),
        Ok(Pushed::NoDevice) => Reply::Answer(no_device()),
        Err(reason) => {
            tracing::error!(listener = %wake.listener, identity = %wake.identity, %reason, "an Arnacon wake push failed; siphon-sip fails the call");
            Reply::Answer(WakeAnswer {
                ok: false,
                pushed: None,
                status: Some(status::WAKE_FAILED),
            })
        }
    }
}

async fn cancel_one(wrapper: &Wrapper, cancel: &Cancel) -> Reply<WakeAnswer> {
    let done = WakeAnswer {
        ok: true,
        pushed: None,
        status: None,
    };
    // Sent whatever the identity's binding is now: a line taken away while its devices rang must still
    // stop them.
    let Some(pusher) = wrapper.pusher.as_ref() else {
        // Nothing can have been pushed without a pusher, so there is nothing to stop.
        tracing::debug!(listener = %cancel.listener, identity = %cancel.identity, "an Arnacon cancel with no pusher: nothing was pushed");
        return Reply::Answer(done);
    };
    match pusher.cancel(cancel).await {
        Ok(()) => Reply::Answer(done),
        Err(reason) => {
            tracing::warn!(listener = %cancel.listener, identity = %cancel.identity, %reason, "an Arnacon cancel push failed; the devices find the call gone when they answer");
            Reply::Failed
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answers_are_the_shapes_siphon_sip_reads() {
        // siphon-sip's AuthAnswer and WakeAnswer default every field, so an absent field is fine and a
        // present one must have its exact name.
        assert_eq!(
            serde_json::to_value(AuthAnswer::allowed(Some("alice.example.global".to_owned())))
                .expect("json"),
            serde_json::json!({"ok": true, "identity": "alice.example.global"})
        );
        assert_eq!(
            serde_json::to_value(AuthAnswer::allowed(None)).expect("json"),
            serde_json::json!({"ok": true})
        );
        assert_eq!(
            serde_json::to_value(AuthAnswer::refused(status::NOT_BOUND, true)).expect("json"),
            serde_json::json!({"ok": false, "status": "not-bound", "close": true})
        );
        assert_eq!(
            serde_json::to_value(AuthAnswer::refused(status::SIGNATURE_REFUSED, false))
                .expect("json"),
            serde_json::json!({"ok": false, "status": "signature-refused"})
        );
        assert_eq!(
            serde_json::to_value(no_device()).expect("json"),
            serde_json::json!({"ok": false, "status": "no-device"})
        );
    }

    #[test]
    fn siphon_sips_own_requests_read_as_what_they_are() {
        // The bodies siphon-sip's own tests send (`src/app_client/*_tests.rs` on the P34 branch).
        let recheck: AuthRequest = serde_json::from_value(serde_json::json!({
            "listener": "apps", "identity": "h:aaaa", "recheck": true, "received_at": 1_764_600_000_100_u64
        }))
        .expect("a recheck");
        assert!(recheck.recheck);
        assert_eq!(recheck.identity.as_deref(), Some("h:aaaa"));
        let verify: AuthRequest = serde_json::from_value(serde_json::json!({
            "listener": "apps", "from": "alice.example.global", "to": "bob.example.global",
            "x_sign": "0xabc", "x_data": "uuid:1764600000000", "received_at": 1_764_600_000_100_u64,
            "service_provider": "example"
        }))
        .expect("a verify");
        assert!(!verify.recheck);
        assert_eq!(verify.service_provider.as_deref(), Some("example"));

        let wake: WakeRequest = serde_json::from_value(serde_json::json!({
            "type": "wake", "listener": "apps", "identity": "alice.example.global",
            "caller": "15550100", "caller_display": null, "call_nonce": "00ff",
            "session_id": "15550100|alice.example.global", "sdp": "v=0\r\n",
            "candidates": [{"candidate": "candidate:1 1 udp 1 192.0.2.1 9 typ host", "sdpMid": "0", "sdpMLineIndex": 0}],
            "sent_at": 1, "expires_at": 2
        }))
        .expect("a wake");
        assert!(
            matches!(wake, WakeRequest::Wake(Wake { ref caller_display, .. }) if caller_display.is_none())
        );
        let cancel: WakeRequest = serde_json::from_value(serde_json::json!({
            "type": "cancel", "listener": "apps", "identity": "alice.example.global",
            "call_nonce": "00ff", "reason": "answered-elsewhere"
        }))
        .expect("a cancel");
        assert!(
            matches!(cancel, WakeRequest::Cancel(Cancel { ref reason, .. }) if reason == "answered-elsewhere")
        );
        // The control: a type siphon-sip does not send is no request at all.
        assert!(
            serde_json::from_value::<WakeRequest>(
                serde_json::json!({"type": "ring", "listener": "apps"})
            )
            .is_err()
        );
    }
}
