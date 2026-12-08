//! The Arnacon [`Pusher`] this deployment runs: wake an app by carrying out the push plan its identity has on
//! the chain, and stop it ringing the same way.
//!
//! The plan is `arnacon_push`'s to interpret; this is the I/O around it, the way Arnacon's own server does it
//! (`NotificationApi.js`, `resolveNotificationPlanContext` and `sendNotification`):
//!
//! 1. **The wallet the push is for.** The identity's ENS name (`.global` appended when it has no suffix) is
//!    resolved on the ENS registry: its resolver's `addr`, when it has a resolver that names one, else the
//!    name's owner (the NameWrapper's `ownerOf` when the NameWrapper holds it). No wallet is no device.
//! 2. **The plan.** One `eth_call` of the notifier's `getApplicationTokenPlan(from, wallet, message, type)`,
//!    where `from` is the woken identity itself, as Arnacon's server passes it for a call from outside its
//!    network, and `wallet` is in its EIP-55 form, as ethers writes it. An empty plan is no device.
//! 3. **The run.** Each HTTP step over HTTPS, screened against the public internet (a plan is read from the
//!    chain, and nothing on the chain may send this process into its own network), within 10 seconds a step.
//!
//! `CLIENT_ETH_SIGN` steps are signed by a key made when the process starts and never kept: Arnacon's server
//! does the same, and nothing on the other side checks whose key it is.
//!
//! **Apple's push service speaks only HTTP/2**, and the one HTTP client in this tree speaks HTTP/1.1, so a
//! step addressed to it fails here, loudly, and its `fallbackUrl` is tried as for any failed step. A plan that
//! reaches an iPhone only that way cannot wake it from this deployment yet.
//!
//! A cancel carries the caller and session of the wake it stops, which siphon-sip's cancel does not repeat:
//! they are remembered here per call nonce from the wake, for as long as the wake can be answered. A cancel
//! whose wake this process did not see (another node, a restart) is still sent, without them.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use k256::ecdsa::SigningKey;
use ring::rand::{SecureRandom, SystemRandom};

use crate::arnacon_abi::{self, AbiType, AbiValue};
use crate::arnacon_chain::eth_call;
use crate::arnacon_config::ArnaconConfig;
use crate::arnacon_push::{
    self, Action, CancelPush, Execution, HttpCall, HttpResult, Local, MESSAGE, NOTIFICATION_CALL,
    NOTIFICATION_CANCEL, OfferPush, Outcome, PlanStep, TARGET_ADDRESS,
};
use crate::arnacon_signature::{Address, address_of, address_word, namehash, personal_sign};
use crate::arnacon_wrapper::{Cancel, Pending, Pushed, Pusher, Wake};
use crate::https::{self, Destinations, HttpError, Limits, Request};

/// A whole wake or cancel, wallet lookup and plan included, finishes within this or fails. siphon-sip waits
/// a little longer for the answer (`siphon_sip::app_clients::WAKE_TIMEOUT_MS`).
pub const PUSH_DEADLINE: Duration = Duration::from_secs(12);

/// One HTTP step may take this long, as in both reference executors.
const STEP_DEADLINE: Duration = Duration::from_secs(10);

/// The largest answer a push service's step is read up to.
const MAX_STEP_RESPONSE_BYTES: usize = 256 * 1024;

/// The largest notifier answer read: a plan is eight strings a step, and a body may carry the whole offer.
const MAX_PLAN_RESPONSE_BYTES: usize = 1024 * 1024;

/// The largest answer to one of the ENS lookups, each one ABI word.
const MAX_WORD_RESPONSE_BYTES: usize = 16 * 1024;

/// The chain the configured RPC endpoint serves, and so the one a `CHAIN_READ` step may read.
const POLYGON_CHAIN_ID: u64 = 137;

/// The most wakes remembered for their cancels.
pub const MAX_PENDING_WAKES: usize = 10_000;

/// How long past its expiry a wake is remembered for its cancel, and the longest any wake is remembered.
const WAKE_GRACE: Duration = Duration::from_secs(60);
const MAX_WAKE_MEMORY: Duration = Duration::from_secs(300);

/// What a cancel needs from the wake it stops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WokenCall {
    pub identity: String,
    /// The caller as the Python reference's cancel names it (`identity_label`).
    pub caller_label: String,
    pub session_id: String,
    pub wallet: Address,
}

/// The wakes sent, by call nonce, until their cancel or their expiry.
#[derive(Debug, Default)]
pub struct PendingWakes {
    entries: Mutex<HashMap<String, (Instant, WokenCall)>>,
}

impl PendingWakes {
    /// Remember `call` under `nonce` until `until`. What has expired is dropped first; when the store is still
    /// full the wake is not remembered, and its cancel goes without the caller and session.
    pub fn remember(&self, nonce: &str, call: WokenCall, until: Instant, now: Instant) {
        let mut entries = self.lock();
        entries.retain(|_, (expires, _)| *expires > now);
        if entries.len() < MAX_PENDING_WAKES || entries.contains_key(nonce) {
            entries.insert(nonce.to_owned(), (until, call));
        }
    }

    /// The wake `nonce` names, taken out, when it is for `identity` and has not expired.
    pub fn take(&self, nonce: &str, identity: &str, now: Instant) -> Option<WokenCall> {
        let mut entries = self.lock();
        let (expires, call) = entries.get(nonce)?;
        if *expires <= now || call.identity != identity {
            return None;
        }
        entries.remove(nonce).map(|(_, call)| call)
    }

    /// Forget the wake `nonce` names: its push failed, so there is nothing to cancel.
    pub fn forget(&self, nonce: &str) {
        self.lock().remove(nonce);
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, WokenCall)>> {
        // A panic while holding the lock leaves a map that is still a valid map; keep serving it.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The pusher: the chain for the wallet and the plan, then the plan's own requests.
pub struct ChainPusher {
    rpc_url: String,
    notifier: Address,
    ens_registry: Address,
    name_wrapper: Address,
    key: SigningKey,
    destinations: Destinations,
    wakes: PendingWakes,
}

/// The RPC URL (a provider's key is often in its path) and the key are left out.
impl fmt::Debug for ChainPusher {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChainPusher")
            .field("notifier", &self.notifier.to_hex())
            .field("ens_registry", &self.ens_registry.to_hex())
            .field("name_wrapper", &self.name_wrapper.to_hex())
            .field("signer", &self.signer().to_hex())
            .field("pending_wakes", &self.wakes.len())
            .finish_non_exhaustive()
    }
}

/// The contracts a [`ChainPusher`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Contracts {
    pub notifier: Address,
    pub ens_registry: Address,
    pub name_wrapper: Address,
}

impl ChainPusher {
    /// The pusher for a deployment's Arnacon settings; `None` when Arnacon is off, the settings lack what a
    /// pusher needs (refused at load), or the system gave no randomness for its key (logged).
    pub fn for_config(config: &ArnaconConfig) -> Option<Self> {
        if !config.is_enabled() {
            return None;
        }
        let contracts = Contracts {
            notifier: config.notifier()?,
            ens_registry: config.ens_registry()?,
            name_wrapper: config.name_wrapper()?,
        };
        match Self::new(
            config.rpc_url()?.to_owned(),
            contracts,
            Destinations::public(),
        ) {
            Ok(pusher) => Some(pusher),
            Err(error) => {
                tracing::error!(%error, "no Arnacon pusher: its signing key could not be made, so every wake answers wake-unavailable");
                None
            }
        }
    }

    /// A pusher reaching push services through `destinations`, with a fresh key.
    pub fn new(
        rpc_url: String,
        contracts: Contracts,
        destinations: Destinations,
    ) -> Result<Self, String> {
        Ok(Self {
            rpc_url,
            notifier: contracts.notifier,
            ens_registry: contracts.ens_registry,
            name_wrapper: contracts.name_wrapper,
            key: ephemeral_key()?,
            destinations,
            wakes: PendingWakes::default(),
        })
    }

    /// The address of the key `CLIENT_ETH_SIGN` steps are signed with.
    pub fn signer(&self) -> Address {
        address_of(self.key.verifying_key())
    }

    /// The wakes remembered for their cancels, for a test to see them drain.
    pub fn pending_wakes(&self) -> &PendingWakes {
        &self.wakes
    }

    async fn wake_push(&self, wake: &Wake) -> Result<Pushed, String> {
        let Some(wallet) = self.target_wallet(&wake.identity).await? else {
            return Ok(Pushed::NoDevice);
        };
        let handle = arnacon_push::caller_handle(&wake.caller);
        let label = (!handle.is_empty()).then(|| handle.clone());
        let display = wake
            .caller_display
            .as_deref()
            .map(str::trim)
            .filter(|display| !display.is_empty())
            .map(str::to_owned);
        let message = arnacon_push::message_of(&OfferPush {
            kind: "offer",
            from: handle,
            to: &wake.identity,
            session_id: &wake.session_id,
            sdp: &wake.sdp,
            candidates: &wake.candidates,
            is_call: true,
            call_nonce: &wake.call_nonce,
            caller_name: display.or_else(|| label.clone()),
            label,
            multiring: false,
        });
        let now = Instant::now();
        let answerable = Duration::from_millis(wake.expires_at.saturating_sub(wake.sent_at));
        self.wakes.remember(
            &wake.call_nonce,
            WokenCall {
                identity: wake.identity.clone(),
                caller_label: arnacon_push::identity_label(&wake.caller),
                session_id: wake.session_id.clone(),
                wallet,
            },
            now + (answerable + WAKE_GRACE).min(MAX_WAKE_MEMORY),
            now,
        );
        let outcome = self
            .push(&wake.identity, wallet, &message, NOTIFICATION_CALL)
            .await;
        match outcome {
            Ok(Some(Outcome::Delivered { .. })) => Ok(Pushed::Devices(1)),
            Ok(None) => {
                self.wakes.forget(&wake.call_nonce);
                Ok(Pushed::NoDevice)
            }
            Ok(Some(Outcome::Failed { error, .. })) => {
                self.wakes.forget(&wake.call_nonce);
                Err(error)
            }
            Err(error) => {
                self.wakes.forget(&wake.call_nonce);
                Err(error)
            }
        }
    }

    async fn cancel_push(&self, cancel: &Cancel) -> Result<(), String> {
        let woken = self
            .wakes
            .take(&cancel.call_nonce, &cancel.identity, Instant::now());
        let wallet = match &woken {
            Some(woken) => woken.wallet,
            None => match self.target_wallet(&cancel.identity).await? {
                Some(wallet) => wallet,
                // No wallet, so no device was woken here to stop.
                None => return Ok(()),
            },
        };
        let message = arnacon_push::message_of(&CancelPush {
            kind: "cancel",
            from: woken.as_ref().map(|woken| woken.caller_label.clone()),
            to: &cancel.identity,
            session_id: woken.as_ref().map(|woken| woken.session_id.as_str()),
            call_nonce: &cancel.call_nonce,
            is_call: false,
            reason: &cancel.reason,
        });
        match self
            .push(&cancel.identity, wallet, &message, NOTIFICATION_CANCEL)
            .await?
        {
            Some(Outcome::Delivered { .. }) | None => Ok(()),
            Some(Outcome::Failed { error, .. }) => Err(error),
        }
    }

    /// Fetch the plan for `message` to `identity`'s `wallet` and run it; `None` when the notifier has no plan
    /// for it (no device).
    async fn push(
        &self,
        identity: &str,
        wallet: Address,
        message: &str,
        notification_type: u8,
    ) -> Result<Option<Outcome>, String> {
        let wallet_text = arnacon_abi::checksummed(&wallet);
        let call = arnacon_push::plan_call(identity, &wallet_text, message, notification_type);
        let answer = eth_call(&self.rpc_url, self.notifier, &call, MAX_PLAN_RESPONSE_BYTES)
            .await
            .map_err(|error| format!("the notifier could not be asked for a plan: {error}"))?;
        let steps = arnacon_push::plan_from_answer(&answer).map_err(|error| error.to_string())?;
        if steps.is_empty() {
            tracing::info!(%identity, wallet = %wallet_text, notification_type, "the Arnacon notifier has no push plan for this wallet");
            return Ok(None);
        }
        let placeholders = vec![
            (MESSAGE.to_owned(), message.to_owned()),
            (TARGET_ADDRESS.to_owned(), wallet_text),
        ];
        Ok(Some(self.run(steps, placeholders).await))
    }

    async fn run(&self, steps: Vec<PlanStep>, placeholders: Vec<(String, String)>) -> Outcome {
        let mut execution = Execution::new(steps, placeholders);
        let mut local = ProcessLocal {
            key: &self.key,
            random: SystemRandom::new(),
        };
        loop {
            match execution.advance(&mut local) {
                Action::Send(call) => {
                    let result = self.send(&call).await;
                    execution.http_answered(result);
                }
                Action::Read(read) => {
                    let result = if read.chain_id == POLYGON_CHAIN_ID {
                        eth_call(&self.rpc_url, read.to, &read.data, MAX_PLAN_RESPONSE_BYTES).await
                    } else {
                        Err(format!(
                            "chain {} is not the Polygon chain this deployment reads",
                            read.chain_id
                        ))
                    };
                    execution.chain_answered(result);
                }
                Action::Finished(outcome) => return outcome,
            }
        }
    }

    /// One HTTP step. A failure is an answer without a status, as both references record it.
    async fn send(&self, call: &HttpCall) -> HttpResult {
        let host = host_of(&call.url);
        if call.needs_http2 {
            tracing::error!(%host, "an Arnacon push step is addressed to Apple's push service, which speaks only HTTP/2; this deployment speaks HTTP/1.1, so the step fails and its fallback, if any, is tried");
            return HttpResult::unanswered(format!(
                "{host} speaks only HTTP/2, which this deployment does not"
            ));
        }
        let method = match call.method.as_str() {
            "GET" => "GET",
            "POST" => "POST",
            "PUT" => "PUT",
            "PATCH" => "PATCH",
            "DELETE" => "DELETE",
            "HEAD" => "HEAD",
            other => {
                return HttpResult::unanswered(format!(
                    "{other:?} is not a method a push step is sent with"
                ));
            }
        };
        let built = if method == "POST" {
            let content_type = if call.content_type.is_empty() {
                "application/json"
            } else {
                call.content_type.as_str()
            };
            Request::post(&call.url, content_type, call.body.clone().into_bytes())
        } else {
            Request::bodiless(method, &call.url)
        };
        let mut request = match built {
            Ok(request) => request,
            Err(error) => return HttpResult::unanswered(described(&error, &host)),
        };
        for (name, value) in &call.headers {
            // The POST's content type is the step's own, as both references set it.
            if method == "POST" && name.eq_ignore_ascii_case("content-type") {
                continue;
            }
            request = match request.secret_header_named(name, value) {
                Ok(request) => request,
                Err(error) => return HttpResult::unanswered(described(&error, &host)),
            };
        }
        let limits = Limits {
            deadline: STEP_DEADLINE,
            max_response_bytes: MAX_STEP_RESPONSE_BYTES,
        };
        match https::send(request.screened(&self.destinations), limits).await {
            Ok(response) => HttpResult::answered(
                response.status,
                String::from_utf8_lossy(&response.body).into_owned(),
            ),
            Err(error) => HttpResult::unanswered(described(&error, &host)),
        }
    }

    /// The wallet a push to `identity` is for, or `None` when the name has none.
    async fn target_wallet(&self, identity: &str) -> Result<Option<Address>, String> {
        if !identity.is_empty() && identity.bytes().all(|byte| byte.is_ascii_digit()) {
            tracing::warn!(%identity, "an Arnacon wake for a DID, whose wallet is kept off the chain by Arnacon's own mapping service; it has no device here");
            return Ok(None);
        }
        let name = if identity.ends_with(".global") {
            identity.to_owned()
        } else {
            format!("{identity}.global")
        };
        let node = namehash(&name);
        // The resolver's address first; a failure on that path falls back to the owner, as in the reference.
        match self.resolved_address(node).await {
            Ok(Some(address)) => return Ok(Some(address)),
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%identity, %error, "an ENS resolver lookup failed; the owner is asked instead");
            }
        }
        let owner = self
            .address_call(self.ens_registry, "owner", AbiType::FixedBytes(32), node)
            .await?;
        let owner = if owner == self.name_wrapper {
            self.address_call(self.name_wrapper, "ownerOf", AbiType::Uint(256), node)
                .await?
        } else {
            owner
        };
        Ok((owner != Address::ZERO).then_some(owner))
    }

    async fn resolved_address(&self, node: [u8; 32]) -> Result<Option<Address>, String> {
        let resolver = self
            .address_call(self.ens_registry, "resolver", AbiType::FixedBytes(32), node)
            .await?;
        if resolver == Address::ZERO {
            return Ok(None);
        }
        let address = self
            .address_call(resolver, "addr", AbiType::FixedBytes(32), node)
            .await?;
        Ok((address != Address::ZERO).then_some(address))
    }

    /// `function(node)` on `contract`, answered with one address.
    async fn address_call(
        &self,
        contract: Address,
        function: &str,
        kind: AbiType,
        node: [u8; 32],
    ) -> Result<Address, String> {
        let value = match kind {
            AbiType::Uint(_) => AbiValue::Uint(node),
            _ => AbiValue::FixedBytes(node.to_vec()),
        };
        let data = arnacon_abi::call_data(function, &[kind], &[value])
            .map_err(|error| error.to_string())?;
        let answer = eth_call(&self.rpc_url, contract, &data, MAX_WORD_RESPONSE_BYTES).await?;
        address_word(&answer)
            .ok_or_else(|| format!("{function} answered something that is not an address"))
    }
}

impl Pusher for ChainPusher {
    fn wake<'a>(&'a self, wake: &'a Wake) -> Pending<'a, Result<Pushed, String>> {
        Box::pin(async move {
            tokio::time::timeout(PUSH_DEADLINE, self.wake_push(wake))
                .await
                .unwrap_or_else(|_| {
                    self.wakes.forget(&wake.call_nonce);
                    Err(format!(
                        "the push did not finish within {} s",
                        PUSH_DEADLINE.as_secs()
                    ))
                })
        })
    }

    fn cancel<'a>(&'a self, cancel: &'a Cancel) -> Pending<'a, Result<(), String>> {
        Box::pin(async move {
            tokio::time::timeout(PUSH_DEADLINE, self.cancel_push(cancel))
                .await
                .unwrap_or_else(|_| {
                    Err(format!(
                        "the cancel push did not finish within {} s",
                        PUSH_DEADLINE.as_secs()
                    ))
                })
        })
    }
}

/// What a plan step has from this process: its key, the system's randomness and clock.
struct ProcessLocal<'a> {
    key: &'a SigningKey,
    random: SystemRandom,
}

impl Local for ProcessLocal<'_> {
    fn random_bytes(&mut self) -> Result<[u8; 16], String> {
        let mut bytes = [0u8; 16];
        self.random
            .fill(&mut bytes)
            .map_err(|_| "the system gave no randomness".to_owned())?;
        Ok(bytes)
    }

    fn unix_seconds(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs())
    }

    fn sign(&self, message: &str) -> String {
        personal_sign(self.key, message)
    }
}

/// A fresh secp256k1 key from the system's randomness. A draw that is not a valid scalar (about one in 2^128)
/// is drawn again.
fn ephemeral_key() -> Result<SigningKey, String> {
    let random = SystemRandom::new();
    for _ in 0..4 {
        let mut bytes = [0u8; 32];
        random
            .fill(&mut bytes)
            .map_err(|_| "the system gave no randomness".to_owned())?;
        if let Ok(key) = SigningKey::from_slice(&bytes) {
            return Ok(key);
        }
    }
    Err("no valid key was drawn".to_owned())
}

/// The host of a step's URL, for a message: a push service's URL may carry a key in its query.
fn host_of(url: &str) -> String {
    url.parse::<hyper::Uri>()
        .ok()
        .and_then(|uri| uri.host().map(str::to_owned))
        .unwrap_or_else(|| "a step URL that is not a URL".to_owned())
}

/// An HTTP failure in words that name the host and never the whole URL.
fn described(error: &HttpError, host: &str) -> String {
    match error {
        HttpError::Url(_) => format!("{host}: the URL is not one a request can be sent to"),
        HttpError::Unprotected(_) => {
            format!("{host}: a push step with headers must go over https")
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
