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
//! X-Siphon-Cluster: v1;from=<node id>;kind=trunk;org=<organisation>;trunk=<trunk>;num=<number>;as=<number>;priv=<0|1>;ts=<unix seconds>;n=<nonce>;mac=<hex>
//! ```
//!
//! - `mac` is HMAC-SHA256 over every byte before `;mac=`, under a key derived with HKDF-SHA256 from the
//!   master key with [`LABEL`] as its `info`. A key derived for this one purpose, so nothing else signed or
//!   sealed under the master key can stand in for a hop and a hop's MAC says nothing about the master key.
//! - `ts` bounds how long a captured header is any use: [`MAX_SKEW_SECS`] either way, which also absorbs
//!   the clock difference between two nodes. `n` is random per hop, so a receiving node can refuse a header
//!   it has already accepted within that window.
//! - `aor` is percent-encoded, because an address-of-record may carry `;` and `=` of its own. So is every
//!   value of a trunk hop.
//! - `kind` names what the hop asks for. `ext` rings a phone registered on the receiving node. `trunk`
//!   places a call out through a trunk the receiving node registers, for a carrier that accepts a call only
//!   from the address that registered: `org` and `trunk` name the trunk, `num` the number as the carrier is
//!   to be sent it, `as` the number the caller is presented as (empty when the flow presents none of ours,
//!   and the trunk's own account goes out instead), and `priv` whether the caller withheld it. All of it is
//!   the calling node's flow's decision, and all of it is signed, so the receiving node places exactly the
//!   leg the calling node built and nothing a sender on the path could rewrite. Every other kind is refused
//!   exactly as a malformed header is, so a header this release does not understand can never be half-acted
//!   on.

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

/// Ring a phone registered on the receiving node.
const KIND_EXTENSION: &str = "ext";

/// Place a call out through a trunk the receiving node registers.
const KIND_TRUNK: &str = "trunk";

/// Random bytes in a hop's nonce.
const NONCE_BYTES: usize = 16;

/// The key hops are signed under. Its `Debug` shows nothing of it.
pub struct HopKey(hmac::Key);

/// Shared, because a node keeps its hop key for its whole life and hands it to every trunk route that may
/// need a hop signed.
pub type SharedHopKey = std::sync::Arc<HopKey>;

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
pub(crate) fn hkdf_sha256(salt: &[u8], input: &[u8], info: &[u8], okm: &mut [u8]) {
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
    /// Place this call out through a trunk the receiving node registers.
    Trunk(TrunkCall),
}

/// A call out through another node's trunk, as the calling node's flow decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkCall {
    /// The organisation the trunk is one of, by id.
    pub organisation: String,
    /// The trunk, by id.
    pub trunk: String,
    /// The number, in the form the carrier is to be sent it.
    pub number: String,
    /// The number the caller is presented as; `None` when the flow presents none of ours.
    pub presented: Option<String>,
    /// Whether the caller withheld their identity.
    pub withheld: bool,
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

fn mint_trunk_with_nonce(
    key: &HopKey,
    from: &NodeId,
    call: &TrunkCall,
    now: i64,
    nonce: &str,
) -> String {
    let body = format!(
        "{VERSION};from={from};kind={KIND_TRUNK};org={};trunk={};num={};as={};priv={};ts={now};n={nonce}",
        percent_encode(&call.organisation),
        percent_encode(&call.trunk),
        percent_encode(&call.number),
        percent_encode(call.presented.as_deref().unwrap_or_default()),
        u8::from(call.withheld),
    );
    let mac = key.sign(body.as_bytes());
    format!("{body};mac={mac}")
}

/// What signs a call out through one trunk another node owns, once the number and the caller are known.
///
/// Drawn when the trunk's route is looked up, which is where this node learns the trunk is owned elsewhere;
/// signed when the leg is built, which is where the flow's number and caller-ID policy are applied. The
/// nonce and the time are drawn at the first and the signature made at the second, so building a leg stays
/// a pure function of the route and no nonce is ever chosen by a caller of this module.
#[derive(Clone)]
pub struct TrunkHopSigner {
    key: SharedHopKey,
    from: NodeId,
    organisation: String,
    trunk: String,
    issued_at: i64,
    nonce: String,
}

impl std::fmt::Debug for TrunkHopSigner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TrunkHopSigner")
            .field("from", &self.from)
            .field("organisation", &self.organisation)
            .field("trunk", &self.trunk)
            .field("issued_at", &self.issued_at)
            .finish_non_exhaustive()
    }
}

/// Two signers are the same when they would sign the same hop; the key is the deployment's either way.
impl PartialEq for TrunkHopSigner {
    fn eq(&self, other: &Self) -> bool {
        self.from == other.from
            && self.organisation == other.organisation
            && self.trunk == other.trunk
            && self.issued_at == other.issued_at
            && self.nonce == other.nonce
    }
}

impl Eq for TrunkHopSigner {}

impl TrunkHopSigner {
    /// A signer for a call out from `from` through `trunk` of `organisation`, issued at `now` (unix seconds)
    /// with a nonce of its own.
    pub fn new(
        key: SharedHopKey,
        from: &NodeId,
        organisation: &str,
        trunk: &str,
        now: i64,
    ) -> Result<Self> {
        let mut nonce = [0u8; NONCE_BYTES];
        fill_random(&mut nonce)?;
        Ok(Self {
            key,
            from: from.clone(),
            organisation: organisation.to_owned(),
            trunk: trunk.to_owned(),
            issued_at: now,
            nonce: to_hex(&nonce),
        })
    }

    /// The hop header for sending `number` out, presenting `presented`, withheld or not.
    pub fn sign(&self, number: &str, presented: Option<&str>, withheld: bool) -> String {
        mint_trunk_with_nonce(
            &self.key,
            &self.from,
            &TrunkCall {
                organisation: self.organisation.clone(),
                trunk: self.trunk.clone(),
                number: number.to_owned(),
                presented: presented.map(str::to_owned),
                withheld,
            },
            self.issued_at,
            &self.nonce,
        )
    }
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
    let kind = match field("kind")? {
        KIND_EXTENSION => {
            let aor = required(field("aor")?)?;
            HopKind::Extension { aor }
        }
        KIND_TRUNK => {
            let organisation = required(field("org")?)?;
            let trunk = required(field("trunk")?)?;
            let number = required(field("num")?)?;
            let presented = percent_decode(field("as")?).ok_or(HopRefusal::Malformed)?;
            let withheld = match field("priv")? {
                "0" => false,
                "1" => true,
                _ => return Err(HopRefusal::Malformed),
            };
            HopKind::Trunk(TrunkCall {
                organisation,
                trunk,
                number,
                presented: (!presented.is_empty()).then_some(presented),
                withheld,
            })
        }
        _ => return Err(HopRefusal::UnknownKind),
    };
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
        kind,
        issued_at,
        nonce,
    })
}

/// A percent-encoded field that must name something.
fn required(text: &str) -> std::result::Result<String, HopRefusal> {
    match percent_decode(text) {
        Some(decoded) if !decoded.is_empty() => Ok(decoded),
        _ => Err(HopRefusal::Malformed),
    }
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
        // Signed correctly, so the refusal is the kind's and not the MAC's.
        let key = key_for_tests(5);
        let body = "v1;from=node-a;kind=conference;room=1;ts=100;n=x";
        let header = format!("{body};mac={}", key.sign(body.as_bytes()));
        assert_eq!(verify(&key, &header, 100), Err(HopRefusal::UnknownKind));
    }

    fn trunk_call() -> TrunkCall {
        TrunkCall {
            organisation: "00000000-0000-0000-0000-00000000000a".to_owned(),
            trunk: "00000000-0000-0000-0000-00000000000b".to_owned(),
            number: "+15550100".to_owned(),
            presented: Some("+15550123".to_owned()),
            withheld: false,
        }
    }

    #[test]
    fn a_trunk_hop_is_written_in_the_documented_shape() {
        let key = key_for_tests(7);
        let header =
            mint_trunk_with_nonce(&key, &node("node-b"), &trunk_call(), 1_700_000_000, "ab12");
        let (body, mac) = header.rsplit_once(";mac=").expect("a mac");
        assert_eq!(
            body,
            "v1;from=node-b;kind=trunk;org=00000000-0000-0000-0000-00000000000a;\
             trunk=00000000-0000-0000-0000-00000000000b;num=+15550100;as=+15550123;priv=0;\
             ts=1700000000;n=ab12"
        );
        assert_eq!(mac, key.sign(body.as_bytes()));
    }

    #[test]
    fn a_trunk_hop_signed_by_a_node_verifies_and_names_the_call_it_asks_for() {
        let key = std::sync::Arc::new(key_for_tests(7));
        let signer = TrunkHopSigner::new(
            std::sync::Arc::clone(&key),
            &node("node-b"),
            &trunk_call().organisation,
            &trunk_call().trunk,
            1_700_000_000,
        )
        .expect("a signer");
        for (presented, withheld) in [(Some("+15550123"), false), (None, false), (None, true)] {
            let header = signer.sign("+15550100", presented, withheld);
            let hop = verify(&key, &header, 1_700_000_010).expect("verifies");
            assert_eq!(hop.from, node("node-b"));
            assert_eq!(
                hop.kind,
                HopKind::Trunk(TrunkCall {
                    presented: presented.map(str::to_owned),
                    withheld,
                    ..trunk_call()
                })
            );
        }
    }

    #[test]
    fn a_trunk_hop_altered_after_it_was_signed_is_refused() {
        let key = key_for_tests(3);
        let header = mint_trunk_with_nonce(&key, &node("node-b"), &trunk_call(), 100, "n");
        assert!(verify(&key, &header, 100).is_ok());
        for (from, to) in [
            ("num=+15550100", "num=+15550199"),
            ("as=+15550123", "as=+15550124"),
            ("priv=0", "priv=1"),
            ("0000000000b", "0000000000c"),
            ("0000000000a", "0000000000c"),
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
    fn a_signed_trunk_hop_missing_or_misordering_a_field_is_refused() {
        let key = key_for_tests(6);
        for body in [
            "v1;from=node-b;kind=trunk;org=a;trunk=b;num=1;as=;priv=0;ts=100;n=x;extra=1",
            "v1;from=node-b;kind=trunk;trunk=b;org=a;num=1;as=;priv=0;ts=100;n=x",
            "v1;from=node-b;kind=trunk;org=;trunk=b;num=1;as=;priv=0;ts=100;n=x",
            "v1;from=node-b;kind=trunk;org=a;trunk=;num=1;as=;priv=0;ts=100;n=x",
            "v1;from=node-b;kind=trunk;org=a;trunk=b;num=;as=;priv=0;ts=100;n=x",
            "v1;from=node-b;kind=trunk;org=a;trunk=b;num=1;as=;priv=yes;ts=100;n=x",
            "v1;from=node-b;kind=trunk;org=a;trunk=b;num=1;priv=0;ts=100;n=x",
            "v1;from=node-b;kind=trunk;aor=sip:202@office.test;ts=100;n=x",
        ] {
            let header = format!("{body};mac={}", key.sign(body.as_bytes()));
            assert_eq!(
                verify(&key, &header, 100),
                Err(HopRefusal::Malformed),
                "{body}"
            );
        }
        // The positive control: the same shape with every field present and in order.
        let body = "v1;from=node-b;kind=trunk;org=a;trunk=b;num=1;as=;priv=0;ts=100;n=x";
        let header = format!("{body};mac={}", key.sign(body.as_bytes()));
        assert!(verify(&key, &header, 100).is_ok());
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
