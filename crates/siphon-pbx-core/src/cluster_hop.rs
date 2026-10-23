//! The signed SIP hop between two siphon-pbx nodes on one database.
//!
//! Every node has a siphon-sip of its own, and so a registrar of its own: a phone registered on node B can
//! be rung only by node B's siphon-sip, because only it holds the connection the phone registered over.
//! So node A rings such a phone by sending its INVITE to node B's siphon-sip, carrying a header that says
//! which phone it is for, and node B's controller rings that phone from its own registrar.
//!
//! **The header is the whole of the trust, and it is signed.** An INVITE that reaches node B from its
//! cluster network is not thereby from a node: the address is a necessary condition, never a sufficient
//! one. What makes it a node's is a MAC under a key only the nodes hold, derived from the master key every
//! node of one deployment already shares (the trunk passwords are sealed under it), so there is no second
//! secret to distribute and keep in step. The header is:
//!
//! ```text
//! X-Siphon-Cluster: v1;from=<node id>;kind=ext;aor=<address-of-record>;ts=<unix seconds>;n=<nonce>;mac=<hex>
//! ```
//!
//! - `mac` is HMAC-SHA256 over every byte before `;mac=`, under a key derived with HKDF-SHA256 from the
//!   master key with [`LABEL`] as its `info`. A key derived for this one purpose, so nothing else signed or
//!   sealed under the master key can stand in for a hop and a hop's MAC says nothing about the master key.
//! - `ts` bounds how long a captured header is any use: [`MAX_SKEW_SECS`] either way, which also absorbs
//!   the clock difference between two nodes. `n` is random per hop, so a receiving node can refuse a header
//!   it has already accepted within that window.
//! - `aor` is percent-encoded, because an address-of-record may carry `;` and `=` of its own.
//! - `kind` names what the hop asks for. `ext` rings a phone registered on the receiving node. A later
//!   release adds a kind for a call out through a trunk that another node registers; this one refuses every
//!   kind but `ext` exactly as it refuses a malformed header, so a header it does not understand can never
//!   be half-acted on.

use ring::{hkdf, hmac};

use crate::error::Result;
use crate::instances::NodeId;
use crate::password::{fill_random, from_hex, to_hex};
use crate::seal::MasterKey;

/// The header a hop rides in.
pub const HEADER: &str = "X-Siphon-Cluster";

/// The HKDF `info` the hop key is derived with: the one place this purpose is named.
pub const LABEL: &[u8] = b"siphon-pbx cluster hop";

/// How far a hop's timestamp may be from the receiving node's clock, either way, in seconds.
pub const MAX_SKEW_SECS: i64 = 60;

/// The only format this release writes and reads.
const VERSION: &str = "v1";

/// The one kind this release acts on: ring a phone registered on the receiving node.
const KIND_EXTENSION: &str = "ext";

/// Random bytes in a hop's nonce.
const NONCE_BYTES: usize = 16;

/// The key hops are signed under. Its `Debug` shows nothing of it.
pub struct HopKey(hmac::Key);

impl std::fmt::Debug for HopKey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("HopKey").finish_non_exhaustive()
    }
}

impl HopKey {
    /// The hop key of the deployment whose master key is `master`: HKDF-SHA256 with no salt, the master
    /// key as the input keying material, and [`LABEL`] as the `info`.
    pub fn derive(master: &MasterKey) -> Self {
        let mut okm = [0u8; 32];
        hkdf_sha256(&[], master.bytes(), LABEL, &mut okm);
        Self(hmac::Key::new(hmac::HMAC_SHA256, &okm))
    }

    fn sign(&self, message: &[u8]) -> String {
        to_hex(hmac::sign(&self.0, message).as_ref())
    }
}

/// HKDF-SHA256 (RFC 5869) into `okm`, which is at most 255 × 32 bytes. Split out so it is held to the
/// RFC's own vectors rather than to a round trip.
fn hkdf_sha256(salt: &[u8], input: &[u8], info: &[u8], okm: &mut [u8]) {
    struct Length(usize);
    impl hkdf::KeyType for Length {
        fn len(&self) -> usize {
            self.0
        }
    }
    let infos = [info];
    // `expand` refuses only a length beyond 255 blocks and `fill` only a buffer of another length than
    // the one asked for; neither can happen for the fixed sizes this is called with, and a failure is
    // left as zeros, which no peer's MAC will ever match, rather than a panic on a call's path.
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(input);
    if let Ok(expanded) = prk.expand(&infos, Length(okm.len())) {
        let _ = expanded.fill(okm);
    }
}

/// What a verified hop asks the receiving node to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HopKind {
    /// Ring every phone registered here at this address-of-record.
    Extension { aor: String },
}

/// A hop whose MAC, format and age have been checked. Whether `from` is a live member, and whether the
/// nonce is new, are the receiving node's to check against what it alone knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hop {
    pub from: NodeId,
    pub kind: HopKind,
    pub issued_at: i64,
    pub nonce: String,
}

/// Why a hop header was refused. Static text, carrying nothing of what the sender wrote beyond what the log
/// line around it chooses to show.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HopRefusal {
    #[error("the hop header is not in a format this release reads")]
    Malformed,
    #[error("the hop header's MAC does not verify under this deployment's hop key")]
    BadMac,
    #[error("the hop asks for a kind of hop this release does not act on")]
    UnknownKind,
    #[error(
        "the hop was signed {skew} seconds away from this node's clock, beyond the {MAX_SKEW_SECS} allowed"
    )]
    Stale { skew: i64 },
}

/// A hop from `from` asking the receiving node to ring `aor`, signed at `now` (unix seconds).
pub fn mint_extension(key: &HopKey, from: &NodeId, aor: &str, now: i64) -> Result<String> {
    let mut nonce = [0u8; NONCE_BYTES];
    fill_random(&mut nonce)?;
    Ok(mint_with_nonce(key, from, aor, now, &to_hex(&nonce)))
}

fn mint_with_nonce(key: &HopKey, from: &NodeId, aor: &str, now: i64, nonce: &str) -> String {
    let body = format!(
        "{VERSION};from={from};kind={KIND_EXTENSION};aor={};ts={now};n={nonce}",
        percent_encode(aor)
    );
    let mac = key.sign(body.as_bytes());
    format!("{body};mac={mac}")
}

/// Check a hop header against `key` at `now` (unix seconds).
///
/// The MAC is checked first and in constant time, over the exact bytes it was computed over, so nothing in
/// a header is interpreted until it is known to be a node's. Every field is then required, once, in the
/// order this release writes them: a header that reorders, repeats or adds one is refused rather than read
/// leniently, because leniency in what a signature covers is how a signature stops meaning anything.
pub fn verify(key: &HopKey, header: &str, now: i64) -> std::result::Result<Hop, HopRefusal> {
    let header = header.trim();
    let Some((body, mac)) = header.rsplit_once(";mac=") else {
        return Err(HopRefusal::Malformed);
    };
    let Some(mac) = from_hex(mac) else {
        return Err(HopRefusal::Malformed);
    };
    hmac::verify(&key.0, body.as_bytes(), &mac).map_err(|_| HopRefusal::BadMac)?;
    let mut fields = body.split(';');
    if fields.next() != Some(VERSION) {
        return Err(HopRefusal::Malformed);
    }
    let mut field = |name: &str| -> std::result::Result<&str, HopRefusal> {
        fields
            .next()
            .and_then(|field| field.strip_prefix(name))
            .and_then(|field| field.strip_prefix('='))
            .ok_or(HopRefusal::Malformed)
    };
    let from = NodeId::parse(field("from")?).map_err(|_| HopRefusal::Malformed)?;
    let kind = field("kind")?;
    if kind != KIND_EXTENSION {
        return Err(HopRefusal::UnknownKind);
    }
    let aor = percent_decode(field("aor")?).ok_or(HopRefusal::Malformed)?;
    if aor.is_empty() {
        return Err(HopRefusal::Malformed);
    }
    let issued_at: i64 = field("ts")?.parse().map_err(|_| HopRefusal::Malformed)?;
    let nonce = field("n")?.to_owned();
    if nonce.is_empty() || fields.next().is_some() {
        return Err(HopRefusal::Malformed);
    }
    let skew = now.saturating_sub(issued_at);
    if skew.abs() > MAX_SKEW_SECS {
        return Err(HopRefusal::Stale { skew });
    }
    Ok(Hop {
        from,
        kind: HopKind::Extension { aor },
        issued_at,
        nonce,
    })
}

/// Every byte outside a small safe set written as `%XX`, so an address-of-record's own `;` and `=` cannot be
/// read as the header's.
fn percent_encode(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b":@.+-_~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut input = text.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let high = char::from(input.next()?).to_digit(16)?;
            let low = char::from(input.next()?).to_digit(16)?;
            bytes.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_for_tests(byte: u8) -> HopKey {
        HopKey::derive(&MasterKey::new([byte; crate::seal::KEY_LEN]))
    }

    fn node(text: &str) -> NodeId {
        NodeId::parse(text).expect("a node id")
    }

    #[test]
    fn hkdf_matches_rfc_5869_test_case_1() {
        // RFC 5869 Appendix A.1, the SHA-256 basic case: a known answer, not a round trip.
        let input = [0x0bu8; 22];
        let salt = from_hex("000102030405060708090a0b0c").expect("hex");
        let info = from_hex("f0f1f2f3f4f5f6f7f8f9").expect("hex");
        let mut okm = [0u8; 42];
        hkdf_sha256(&salt, &input, &info, &mut okm);
        assert_eq!(
            to_hex(&okm),
            "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"
        );
    }

    #[test]
    fn hkdf_matches_rfc_5869_test_case_3_with_no_salt_and_no_info() {
        // RFC 5869 Appendix A.3: zero-length salt, which is how the hop key is derived.
        let input = [0x0bu8; 22];
        let mut okm = [0u8; 42];
        hkdf_sha256(&[], &input, &[], &mut okm);
        assert_eq!(
            to_hex(&okm),
            "8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"
        );
    }

    #[test]
    fn the_mac_is_hmac_sha256_as_rfc_4231_test_case_2_defines_it() {
        let key = HopKey(hmac::Key::new(hmac::HMAC_SHA256, b"Jefe"));
        assert_eq!(
            key.sign(b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn a_hop_header_is_written_in_the_documented_shape() {
        let key = key_for_tests(7);
        let header = mint_with_nonce(
            &key,
            &node("node-a"),
            "sip:202@office.test",
            1_700_000_000,
            "ab12",
        );
        let (body, mac) = header.rsplit_once(";mac=").expect("a mac");
        assert_eq!(
            body,
            "v1;from=node-a;kind=ext;aor=sip:202@office.test;ts=1700000000;n=ab12"
        );
        assert_eq!(mac.len(), 64);
        assert_eq!(mac, key.sign(body.as_bytes()));
    }

    #[test]
    fn a_hop_signed_by_a_node_verifies_and_names_what_it_asks_for() {
        let key = key_for_tests(7);
        let aor = "sip:202@office.test:5061;transport=tls";
        let header = mint_extension(&key, &node("node-a"), aor, 1_700_000_000).expect("minted");
        let hop = verify(&key, &header, 1_700_000_030).expect("verifies");
        assert_eq!(hop.from, node("node-a"));
        assert_eq!(
            hop.kind,
            HopKind::Extension {
                aor: aor.to_owned()
            }
        );
        assert_eq!(hop.issued_at, 1_700_000_000);
        assert_eq!(hop.nonce.len(), 2 * NONCE_BYTES);
        // The aor's own `;` and `=` were encoded, so they cannot be read as fields of the header.
        assert!(!header.contains("transport=tls"), "{header}");
    }

    #[test]
    fn a_hop_signed_under_another_deployments_key_is_refused() {
        let header = mint_with_nonce(
            &key_for_tests(1),
            &node("node-a"),
            "sip:202@office.test",
            100,
            "n",
        );
        assert_eq!(
            verify(&key_for_tests(2), &header, 100),
            Err(HopRefusal::BadMac)
        );
        // The positive control: the same header under the key it was signed with.
        assert!(verify(&key_for_tests(1), &header, 100).is_ok());
    }

    #[test]
    fn a_hop_altered_after_it_was_signed_is_refused() {
        let key = key_for_tests(3);
        let header = mint_with_nonce(&key, &node("node-a"), "sip:202@office.test", 100, "n");
        assert!(verify(&key, &header, 100).is_ok());
        for (from, to) in [
            ("aor=sip:202", "aor=sip:203"),
            ("from=node-a", "from=node-b"),
            ("ts=100", "ts=101"),
            (";n=n", ";n=m"),
        ] {
            let altered = header.replacen(from, to, 1);
            assert_ne!(altered, header);
            assert_eq!(
                verify(&key, &altered, 100),
                Err(HopRefusal::BadMac),
                "{from}"
            );
        }
    }

    #[test]
    fn a_hop_signed_too_long_ago_or_too_far_ahead_is_refused() {
        let key = key_for_tests(4);
        let header = mint_with_nonce(&key, &node("node-a"), "sip:202@office.test", 1_000, "n");
        assert!(verify(&key, &header, 1_000 + MAX_SKEW_SECS).is_ok());
        assert!(verify(&key, &header, 1_000 - MAX_SKEW_SECS).is_ok());
        assert_eq!(
            verify(&key, &header, 1_000 + MAX_SKEW_SECS + 1),
            Err(HopRefusal::Stale {
                skew: MAX_SKEW_SECS + 1
            })
        );
        assert_eq!(
            verify(&key, &header, 1_000 - MAX_SKEW_SECS - 1),
            Err(HopRefusal::Stale {
                skew: -MAX_SKEW_SECS - 1
            })
        );
    }

    #[test]
    fn a_signed_hop_of_a_kind_this_release_does_not_act_on_is_refused() {
        // Signed correctly, so the refusal is the kind's and not the MAC's: a trunk hop is a later release's.
        let key = key_for_tests(5);
        let body =
            "v1;from=node-a;kind=trunk;trunk=00000000-0000-0000-0000-000000000001;ts=100;n=x";
        let header = format!("{body};mac={}", key.sign(body.as_bytes()));
        assert_eq!(verify(&key, &header, 100), Err(HopRefusal::UnknownKind));
    }

    #[test]
    fn a_signed_header_that_reorders_repeats_or_adds_a_field_is_refused() {
        let key = key_for_tests(6);
        for body in [
            "v2;from=node-a;kind=ext;aor=sip:202@office.test;ts=100;n=x",
            "v1;kind=ext;from=node-a;aor=sip:202@office.test;ts=100;n=x",
            "v1;from=node-a;kind=ext;aor=sip:202@office.test;ts=100;n=x;extra=1",
            "v1;from=node a;kind=ext;aor=sip:202@office.test;ts=100;n=x",
            "v1;from=node-a;kind=ext;aor=;ts=100;n=x",
            "v1;from=node-a;kind=ext;aor=sip:202@office.test;ts=soon;n=x",
            "v1;from=node-a;kind=ext;aor=sip:202@office.test;ts=100;n=",
        ] {
            let header = format!("{body};mac={}", key.sign(body.as_bytes()));
            assert_eq!(
                verify(&key, &header, 100),
                Err(HopRefusal::Malformed),
                "{body}"
            );
        }
        for garbage in ["", "v1", "v1;mac=zz", "nonsense;mac="] {
            assert!(verify(&key, garbage, 100).is_err(), "{garbage:?}");
        }
    }

    #[test]
    fn the_hop_key_is_derived_for_this_purpose_alone() {
        // Two deployments with different master keys never share a hop key, and one master key always gives
        // the same hop key, so every node of one deployment verifies every other's hops.
        let body = b"v1;from=node-a;kind=ext;aor=x;ts=1;n=1";
        assert_eq!(key_for_tests(9).sign(body), key_for_tests(9).sign(body));
        assert_ne!(key_for_tests(9).sign(body), key_for_tests(8).sign(body));
        // And the derived key is not the master key used as an HMAC key directly.
        let raw = HopKey(hmac::Key::new(
            hmac::HMAC_SHA256,
            &[9u8; crate::seal::KEY_LEN],
        ));
        assert_ne!(key_for_tests(9).sign(body), raw.sign(body));
    }

    #[test]
    fn percent_encoding_round_trips_every_byte() {
        let text = "sip:a;b=c%d e@host:5061;transport=tls";
        assert_eq!(percent_decode(&percent_encode(text)).as_deref(), Some(text));
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%4"), None);
    }
}
