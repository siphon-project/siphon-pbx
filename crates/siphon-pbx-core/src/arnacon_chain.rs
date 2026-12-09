//! The Arnacon [`Verifier`] this deployment runs: whose wallet signed a request, checked against who owns the
//! identity on Polygon.
//!
//! The arithmetic is `arnacon_signature`; this is the I/O around it. The owner of a name is one JSON-RPC
//! `eth_call` of the NameWrapper's `ownerOf(uint256(namehash(name)))` to the configured endpoint, over the
//! one outbound HTTP client this tree has (`https`). Its answer is kept for [`OWNER_TTL`], because siphon-sip
//! verifies every follow-up of a call (each ICE batch, the cancel) and a burst of them must not become a
//! burst of RPC calls. Only owners are kept: a lookup that failed is asked again next time, and a refused
//! signature costs no lookup at all once its identity's owner is known.
//!
//! A DID (an identity of digits) is refused with `did-unsupported`: Arnacon keeps the owner of a DID in an
//! off-chain mapping service of its own, which this deployment has no credential for.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::arnacon_config::ArnaconConfig;
use crate::arnacon_signature::{Address, address_word, hex, owner_of_call, signer_of, unhex};
use crate::arnacon_wrapper::{Pending, Signed, Verifier, VerifyFailure, status};
use crate::https::{self, HttpError, Limits, Request};

/// How long the owner of a name is believed without asking the chain again. A wallet that sells a name keeps
/// signing for it at most this long.
pub const OWNER_TTL: Duration = Duration::from_secs(60);

/// The most owners kept. A verify reaches the chain only for an identity bound here, so the bound
/// identities are what fills it; beyond this, an owner is still looked up, just not kept.
pub const MAX_OWNERS: usize = 10_000;

/// One `eth_call` may take this long, connection and answer included.
const RPC_DEADLINE: Duration = Duration::from_secs(5);

/// The largest JSON-RPC answer read: one ABI word is 66 hex characters in a small envelope.
const MAX_RPC_RESPONSE_BYTES: usize = 16 * 1024;

/// The owners of names, as last read from the chain, with when each was read.
#[derive(Debug)]
pub struct Owners {
    entries: Mutex<HashMap<String, (Instant, Address)>>,
    ttl: Duration,
    capacity: usize,
}

impl Owners {
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            ttl,
            capacity,
        }
    }

    /// The owner of `identity` read within the TTL before `now`, if there is one.
    pub fn fresh_at(&self, identity: &str, now: Instant) -> Option<Address> {
        let entries = self.lock();
        let (read_at, owner) = entries.get(identity)?;
        (now.saturating_duration_since(*read_at) < self.ttl).then_some(*owner)
    }

    /// Keep `owner` as `identity`'s, read at `now`. What has gone stale is dropped first, so the store holds
    /// only what is fresh; when it is still full, the owner is not kept.
    pub fn keep_at(&self, identity: &str, owner: Address, now: Instant) {
        let mut entries = self.lock();
        let ttl = self.ttl;
        entries.retain(|_, (read_at, _)| now.saturating_duration_since(*read_at) < ttl);
        if entries.len() < self.capacity || entries.contains_key(identity) {
            entries.insert(identity.to_owned(), (now, owner));
        }
    }

    /// How many owners are kept.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, (Instant, Address)>> {
        // A panic while holding the lock leaves a map that is still a valid map; keep serving it.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The verifier: recover the signer, then compare it with the identity's owner on the chain.
pub struct ChainVerifier {
    rpc_url: String,
    name_wrapper: Address,
    owners: Owners,
}

/// The RPC URL is left out: a provider's key is often in its path.
impl fmt::Debug for ChainVerifier {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChainVerifier")
            .field("name_wrapper", &self.name_wrapper.to_hex())
            .field("owners", &self.owners.len())
            .finish_non_exhaustive()
    }
}

impl ChainVerifier {
    /// The verifier for a deployment's Arnacon settings; `None` when Arnacon is off, or the settings lack
    /// what a verifier needs (refused at load, so only reached by a configuration built in code).
    pub fn for_config(config: &ArnaconConfig) -> Option<Self> {
        if !config.is_enabled() {
            return None;
        }
        Some(Self::new(
            config.rpc_url()?.to_owned(),
            config.name_wrapper()?,
        ))
    }

    pub fn new(rpc_url: String, name_wrapper: Address) -> Self {
        Self {
            rpc_url,
            name_wrapper,
            owners: Owners::new(OWNER_TTL, MAX_OWNERS),
        }
    }

    /// The owners it keeps, for a test to see it drain.
    pub fn owners(&self) -> &Owners {
        &self.owners
    }

    async fn verify(&self, signed: &Signed) -> Result<String, VerifyFailure> {
        let identity = signed.from.as_str();
        if !identity.is_empty() && identity.bytes().all(|byte| byte.is_ascii_digit()) {
            tracing::warn!(listener = %signed.listener, %identity, "an Arnacon app signed in with a DID, whose owner is kept off the chain by Arnacon's own mapping service; it is refused");
            return Err(VerifyFailure::Refused {
                status: status::DID_UNSUPPORTED,
                reason: "the owner of a DID is not on the chain".to_owned(),
            });
        }
        let signer =
            signer_of(&signed.x_sign, &signed.x_data).map_err(|error| VerifyFailure::Refused {
                status: status::SIGNATURE_REFUSED,
                reason: error.to_string(),
            })?;
        let owner = self.owner_of(identity).await?;
        if owner == Address::ZERO || owner != signer {
            return Err(VerifyFailure::Refused {
                status: status::NOT_OWNER,
                reason: format!(
                    "signed by {}, but {identity} is owned by {}",
                    signer.to_hex(),
                    owner.to_hex()
                ),
            });
        }
        Ok(identity.to_owned())
    }

    async fn owner_of(&self, identity: &str) -> Result<Address, VerifyFailure> {
        if let Some(owner) = self.owners.fresh_at(identity, Instant::now()) {
            return Ok(owner);
        }
        let owner = self.ask_chain(identity).await?;
        self.owners.keep_at(identity, owner, Instant::now());
        Ok(owner)
    }

    async fn ask_chain(&self, identity: &str) -> Result<Address, VerifyFailure> {
        let answer = eth_call(
            &self.rpc_url,
            self.name_wrapper,
            &owner_of_call(identity),
            MAX_RPC_RESPONSE_BYTES,
        )
        .await
        .map_err(VerifyFailure::Unavailable)?;
        address_word(&answer)
            .ok_or_else(|| "the NameWrapper answered something that is not an address".to_owned())
            .map_err(VerifyFailure::Unavailable)
    }
}

impl Verifier for ChainVerifier {
    fn signer<'a>(&'a self, signed: &'a Signed) -> Pending<'a, Result<String, VerifyFailure>> {
        Box::pin(self.verify(signed))
    }
}

/// An HTTP failure in words that never carry the RPC URL: only a URL that cannot be sent to names it, and
/// that one is replaced.
fn described(error: &HttpError) -> String {
    match error {
        HttpError::Url(_) => "the Polygon RPC URL is not one a request can be sent to".to_owned(),
        other => other.to_string(),
    }
}

/// One `eth_call` of `data` on `contract` at the latest block, through the JSON-RPC endpoint at `rpc_url`:
/// the bytes it returned, or why there are none (the endpoint unreachable, a non-2xx, a JSON-RPC error, an
/// answer that is not hex), in words that never carry the URL.
pub async fn eth_call(
    rpc_url: &str,
    contract: Address,
    data: &[u8],
    max_response_bytes: usize,
) -> Result<Vec<u8>, String> {
    let request = Request::post(rpc_url, "application/json", eth_call_body(contract, data))
        .map_err(|error| described(&error))?;
    let response = https::send(
        request,
        Limits {
            deadline: RPC_DEADLINE,
            max_response_bytes,
        },
    )
    .await
    .map_err(|error| described(&error))?;
    if !response.is_success() {
        return Err(format!(
            "the Polygon RPC endpoint answered {}",
            response.status
        ));
    }
    result_of(&response.body)
}

/// The JSON-RPC request: `eth_call` of `data` on `contract`, from the zero address, at the latest block.
pub fn eth_call_body(contract: Address, data: &[u8]) -> Vec<u8> {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "eth_call",
        "params": [
            { "from": Address::ZERO.to_hex(), "to": contract.to_hex(), "data": format!("0x{}", hex(data)) },
            "latest",
        ],
    })
    .to_string()
    .into_bytes()
}

#[derive(Deserialize)]
struct RpcAnswer {
    result: Option<String>,
    error: Option<RpcError>,
}

#[derive(Deserialize)]
struct RpcError {
    code: Option<i64>,
    message: Option<String>,
}

/// The bytes a JSON-RPC answer returned, or why there are none: an error object, or a result that is not
/// hex. Either is the chain not answering the question.
pub fn result_of(body: &[u8]) -> Result<Vec<u8>, String> {
    let answer: RpcAnswer = serde_json::from_slice(body)
        .map_err(|_| "the Polygon RPC endpoint's answer is not JSON-RPC".to_owned())?;
    if let Some(error) = answer.error {
        return Err(format!(
            "the Polygon RPC endpoint refused the call ({}): {}",
            error.code.unwrap_or_default(),
            error.message.unwrap_or_default()
        ));
    }
    let result = answer
        .result
        .ok_or_else(|| "the Polygon RPC endpoint answered no result".to_owned())?;
    unhex(result.strip_prefix("0x").unwrap_or(&result))
        .ok_or_else(|| "the Polygon RPC endpoint answered a result that is not hex".to_owned())
}

/// The owner in a JSON-RPC answer, or why there is none: an error object, or a result that is not one ABI
/// address word. Either is the chain not answering the question, never an owner.
pub fn owner_from_answer(body: &[u8]) -> Result<Address, String> {
    result_of(body).and_then(|result| {
        address_word(&result)
            .ok_or_else(|| "the NameWrapper answered something that is not an address".to_owned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_eth_call_asks_the_name_wrapper_who_owns_the_name() {
        let contract = Address([0xaa; 20]);
        let body: serde_json::Value =
            serde_json::from_slice(&eth_call_body(contract, &owner_of_call("foo.eth")))
                .expect("JSON");
        assert_eq!(body["method"], "eth_call");
        assert_eq!(body["params"][1], "latest");
        assert_eq!(body["params"][0]["to"], format!("0x{}", "aa".repeat(20)));
        // From the zero address, as ethers' provider.call for the notifier is made.
        assert_eq!(body["params"][0]["from"], format!("0x{}", "00".repeat(20)));
        // EIP-137's namehash of foo.eth after ownerOf's selector.
        assert_eq!(
            body["params"][0]["data"],
            "0x6352211ede9b09fd7c5f901e23a3f19fecc54828e9c848539801e86591bd9801b019f84f"
        );
    }

    #[test]
    fn an_answer_is_an_owner_only_when_it_is_one_address_word() {
        let word = format!("0x{}{}", "00".repeat(12), "ab".repeat(20));
        let answer = serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": word }).to_string();
        assert_eq!(
            owner_from_answer(answer.as_bytes()),
            Ok(Address([0xab; 20]))
        );
        for refused in [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32000, "message": "execution reverted" } }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1 }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": "0x" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "result": format!("0x{}", "ff".repeat(32)) }),
        ] {
            assert!(
                owner_from_answer(refused.to_string().as_bytes()).is_err(),
                "{refused}"
            );
        }
        assert!(owner_from_answer(b"not json").is_err());
    }

    #[test]
    fn an_owner_is_believed_for_the_ttl_and_no_longer() {
        let owners = Owners::new(Duration::from_secs(60), 8);
        let start = Instant::now();
        owners.keep_at("alice.example.global", Address([1; 20]), start);
        assert_eq!(
            owners.fresh_at("alice.example.global", start + Duration::from_secs(59)),
            Some(Address([1; 20]))
        );
        assert_eq!(
            owners.fresh_at("alice.example.global", start + Duration::from_secs(60)),
            None
        );
        assert_eq!(owners.fresh_at("bob.example.global", start), None);
    }

    /// The steady-state rule for a per-request store: after any number of lookups, what is kept drains to
    /// nothing once the TTL has passed, and never exceeds its capacity on the way.
    #[test]
    fn the_owner_store_drains_to_empty_and_never_outgrows_its_capacity() {
        let owners = Owners::new(Duration::from_secs(60), 100);
        let start = Instant::now();
        for round in 0..5u64 {
            let now = start + Duration::from_secs(round * 10);
            for identity in 0..250 {
                owners.keep_at(
                    &format!("user{identity}.example.global"),
                    Address([2; 20]),
                    now,
                );
                assert!(owners.len() <= 100);
            }
        }
        assert_eq!(owners.len(), 100);
        // A later write prunes everything stale before it is kept.
        owners.keep_at(
            "late.example.global",
            Address([3; 20]),
            start + Duration::from_secs(200),
        );
        assert_eq!(owners.len(), 1);
        owners.keep_at(
            "late.example.global",
            Address([3; 20]),
            start + Duration::from_secs(400),
        );
        assert_eq!(owners.len(), 1, "a refresh replaces, it does not add");
    }

    #[test]
    fn a_full_store_still_refreshes_what_it_holds() {
        let owners = Owners::new(Duration::from_secs(60), 1);
        let start = Instant::now();
        owners.keep_at("alice.example.global", Address([1; 20]), start);
        owners.keep_at("bob.example.global", Address([2; 20]), start);
        assert_eq!(owners.fresh_at("bob.example.global", start), None);
        owners.keep_at("alice.example.global", Address([4; 20]), start);
        assert_eq!(
            owners.fresh_at("alice.example.global", start),
            Some(Address([4; 20]))
        );
    }

    #[test]
    fn its_debug_leaves_the_rpc_url_out() {
        let verifier = ChainVerifier::new(
            "https://rpc.example.com/v1/secret-key".to_owned(),
            Address([0xcc; 20]),
        );
        assert!(!format!("{verifier:?}").contains("secret-key"));
        assert!(
            !described(&HttpError::Url(
                "https://rpc.example.com/v1/secret-key is not a URL".to_owned()
            ))
            .contains("secret-key")
        );
    }

    #[test]
    fn it_exists_only_where_arnacon_is_enabled_with_an_rpc_url() {
        assert!(ChainVerifier::for_config(&ArnaconConfig::default()).is_none());
        let enabled = ArnaconConfig {
            domain: Some("apps.example.com".to_owned()),
            rpc_url: Some("https://rpc.example.com".to_owned()),
            ..ArnaconConfig::default()
        };
        assert!(ChainVerifier::for_config(&enabled).is_some());
        let no_rpc = ArnaconConfig {
            rpc_url: None,
            ..enabled
        };
        assert!(ChainVerifier::for_config(&no_rpc).is_none());
    }
}
