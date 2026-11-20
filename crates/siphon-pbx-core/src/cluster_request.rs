//! A signed HTTP request from one siphon-pbx node to another's cluster address.
//!
//! The nodes already reach each other's HTTP on the cluster network ([`crate::session_forwarding`]), but that
//! hand-over carries a bot's own credential and so needs no signature of its own. A request that asks another
//! node about, or to end, an organisation's live call carries no credential of the receiving node's to
//! check, so what makes it a node's is a MAC under a key only the nodes hold: derived from the deployment's
//! master key like the SIP hop's ([`crate::cluster_hop`]), with its own HKDF `info` so a MAC made for one
//! purpose can never stand in for the other.
//!
//! ```text
//! X-Siphon-Cluster-Request: v1;from=<node id>;ts=<unix seconds>;n=<nonce>;mac=<hex>
//! ```
//!
//! `mac` is HMAC-SHA256 over the header's own fields, the method, the request target (path and query) and
//! the SHA-256 of the body, so a captured header cannot be put on another request. `ts` bounds how long a
//! captured one is any use ([`MAX_SKEW_SECS`] either way).

use ring::{digest, hmac};

use crate::cluster_hop::hkdf_sha256;
use crate::error::Result;
use crate::instances::NodeId;
use crate::password::{fill_random, from_hex, to_hex};
use crate::seal::MasterKey;

/// The header a signed request rides in.
pub const HEADER: &str = "X-Siphon-Cluster-Request";

/// The HKDF `info` the key is derived with.
pub const LABEL: &[u8] = b"siphon-pbx cluster request";

/// How far a request's timestamp may be from the receiving node's clock, either way, in seconds.
pub const MAX_SKEW_SECS: i64 = 60;

const VERSION: &str = "v1";
const NONCE_BYTES: usize = 16;

/// Why a request was not accepted as a node's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("the header is not one this release understands")]
    Malformed,
    #[error("the signature does not match")]
    BadMac,
    #[error("the request is {skew} seconds from this node's clock")]
    Stale { skew: i64 },
}

/// The key requests are signed under. Its `Debug` shows nothing of it.
pub struct RequestKey(hmac::Key);

impl std::fmt::Debug for RequestKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("RequestKey").finish_non_exhaustive()
    }
}

/// What is signed: the header's own fields, then the request's method, target and body digest.
fn message(fields: &str, method: &str, target: &str, body: &[u8]) -> String {
    format!(
        "{fields}\n{method}\n{target}\n{}",
        to_hex(digest::digest(&digest::SHA256, body).as_ref())
    )
}

impl RequestKey {
    /// The key of the deployment whose master key is `master`.
    pub fn derive(master: &MasterKey) -> Self {
        let mut okm = [0u8; 32];
        hkdf_sha256(&[], master.bytes(), LABEL, &mut okm);
        Self(hmac::Key::new(hmac::HMAC_SHA256, &okm))
    }

    fn mac(&self, fields: &str, method: &str, target: &str, body: &[u8]) -> String {
        to_hex(hmac::sign(&self.0, message(fields, method, target, body).as_bytes()).as_ref())
    }

    /// The header for a request from `from`, signed at `now` (unix seconds).
    pub fn sign(
        &self,
        from: &NodeId,
        method: &str,
        target: &str,
        body: &[u8],
        now: i64,
    ) -> Result<String> {
        let mut nonce = [0u8; NONCE_BYTES];
        fill_random(&mut nonce)?;
        Ok(self.sign_with_nonce(from, method, target, body, now, &to_hex(&nonce)))
    }

    fn sign_with_nonce(
        &self,
        from: &NodeId,
        method: &str,
        target: &str,
        body: &[u8],
        now: i64,
        nonce: &str,
    ) -> String {
        let fields = format!("{VERSION};from={from};ts={now};n={nonce}");
        let mac = self.mac(&fields, method, target, body);
        format!("{fields};mac={mac}")
    }

    /// The node that sent a request, if `header` is a node's signature over exactly this request.
    pub fn verify(
        &self,
        header: &str,
        method: &str,
        target: &str,
        body: &[u8],
        now: i64,
    ) -> std::result::Result<NodeId, Refusal> {
        let (fields, mac) = header
            .trim()
            .rsplit_once(";mac=")
            .ok_or(Refusal::Malformed)?;
        let mac = from_hex(mac).ok_or(Refusal::Malformed)?;
        // `hmac::verify` compares in constant time.
        hmac::verify(
            &self.0,
            message(fields, method, target, body).as_bytes(),
            &mac,
        )
        .map_err(|_| Refusal::BadMac)?;
        let mut parts = fields.split(';');
        if parts.next() != Some(VERSION) {
            return Err(Refusal::Malformed);
        }
        let from = parts
            .next()
            .and_then(|part| part.strip_prefix("from="))
            .ok_or(Refusal::Malformed)?;
        let from = NodeId::parse(from).map_err(|_| Refusal::Malformed)?;
        let issued_at: i64 = parts
            .next()
            .and_then(|part| part.strip_prefix("ts="))
            .and_then(|part| part.parse().ok())
            .ok_or(Refusal::Malformed)?;
        let nonce = parts
            .next()
            .and_then(|part| part.strip_prefix("n="))
            .ok_or(Refusal::Malformed)?;
        if nonce.is_empty() || parts.next().is_some() {
            return Err(Refusal::Malformed);
        }
        let skew = now.saturating_sub(issued_at);
        if skew.abs() > MAX_SKEW_SECS {
            return Err(Refusal::Stale { skew });
        }
        Ok(from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> RequestKey {
        RequestKey::derive(&MasterKey::new([byte; crate::seal::KEY_LEN]))
    }

    fn node(text: &str) -> NodeId {
        NodeId::parse(text).expect("a node id")
    }

    const TARGET: &str = "/cluster/calls/live?tenant=a";

    #[test]
    fn a_request_a_node_signed_names_that_node() {
        let header = key(1)
            .sign(&node("pbx-a"), "GET", TARGET, b"", 1_000)
            .expect("signed");
        assert_eq!(
            key(1).verify(&header, "GET", TARGET, b"", 1_010),
            Ok(node("pbx-a"))
        );
    }

    #[test]
    fn the_same_header_is_refused_on_another_method_target_or_body() {
        let header = key(1)
            .sign(&node("pbx-a"), "POST", TARGET, b"{}", 1_000)
            .expect("signed");
        // The positive control: the request it was signed for is accepted.
        assert!(key(1).verify(&header, "POST", TARGET, b"{}", 1_000).is_ok());
        for (method, target, body) in [
            ("GET", TARGET, &b"{}"[..]),
            ("POST", "/cluster/calls/live?tenant=b", &b"{}"[..]),
            ("POST", TARGET, &b"{\"by\":\"x\"}"[..]),
        ] {
            assert_eq!(
                key(1).verify(&header, method, target, body, 1_000),
                Err(Refusal::BadMac),
                "{method} {target}"
            );
        }
    }

    #[test]
    fn a_key_from_another_deployment_is_refused() {
        let header = key(1)
            .sign(&node("pbx-a"), "GET", TARGET, b"", 1_000)
            .expect("signed");
        assert_eq!(
            key(2).verify(&header, "GET", TARGET, b"", 1_000),
            Err(Refusal::BadMac)
        );
    }

    #[test]
    fn a_hop_signed_under_the_sip_hop_key_is_not_a_request() {
        // The two keys share a master and differ only in their label, which is what keeps one purpose's
        // MAC from standing in for the other's.
        let master = MasterKey::new([7; crate::seal::KEY_LEN]);
        let hop = crate::cluster_hop::mint_extension(
            &crate::cluster_hop::HopKey::derive(&master),
            &node("pbx-a"),
            "sip:100@example.com",
            1_000,
        )
        .expect("a hop");
        assert!(
            RequestKey::derive(&master)
                .verify(&hop, "GET", TARGET, b"", 1_000)
                .is_err()
        );
    }

    #[test]
    fn a_stale_request_is_refused_and_one_inside_the_window_is_not() {
        let header = key(1)
            .sign(&node("pbx-a"), "GET", TARGET, b"", 1_000)
            .expect("signed");
        assert!(
            key(1)
                .verify(&header, "GET", TARGET, b"", 1_000 + MAX_SKEW_SECS)
                .is_ok()
        );
        assert_eq!(
            key(1).verify(&header, "GET", TARGET, b"", 1_000 + MAX_SKEW_SECS + 1),
            Err(Refusal::Stale {
                skew: MAX_SKEW_SECS + 1
            })
        );
    }

    #[test]
    fn a_malformed_header_is_refused() {
        for header in ["", "v1;from=pbx-a", "v1;from=pbx-a;ts=1;n=2;mac=zz"] {
            assert_eq!(
                key(1).verify(header, "GET", TARGET, b"", 1),
                Err(Refusal::Malformed),
                "{header:?}"
            );
        }
    }
}
