//! COSE keys as WebAuthn carries a credential's public key (RFC 9052 section 7), and checking the
//! signatures made with them.
//!
//! Three algorithms are accepted: ES256 (ECDSA on P-256 with SHA-256, RFC 9053 section 2.1), EdDSA with
//! Ed25519 (RFC 9053 section 2.2) and RS256 (RSASSA-PKCS1-v1_5 with SHA-256, RFC 8812 section 2) with a
//! modulus of at least 2048 bits. A key has exactly the parameters its type requires and its `alg`
//! (WebAuthn section 6.5.1 forbids the optional ones), so a key carrying a private part is refused too.
//! The signatures are checked by `ring`.

use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ED25519, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents,
    UnparsedPublicKey,
};

use crate::cbor::{self, CborError, Value};

/// The COSE key common parameter `kty` (RFC 9052 section 7.1).
const KEY_TYPE: i128 = 1;
/// The COSE key common parameter `alg` (RFC 9052 section 7.1).
const ALGORITHM: i128 = 3;
/// `kty` values (RFC 9053 table 17, RFC 8230 table 3).
const OCTET_KEY_PAIR: i128 = 1;
const DOUBLE_COORDINATE_CURVE: i128 = 2;
const RSA: i128 = 3;
/// Curve parameters (RFC 9053 tables 19 and 20): `crv`, `x`, and for EC2 `y`.
const CURVE: i128 = -1;
const X: i128 = -2;
const Y: i128 = -3;
/// `crv` values (RFC 9053 table 18).
const P256: i128 = 1;
const CURVE_ED25519: i128 = 6;
/// RSA key parameters (RFC 8230 section 4): the modulus `n` and the public exponent `e`.
const MODULUS: i128 = -1;
const EXPONENT: i128 = -2;
/// The bytes of a P-256 coordinate and of an Ed25519 public key.
const COORDINATE_BYTES: usize = 32;
/// The modulus sizes `ring` verifies RS256 signatures for.
const MIN_RSA_BITS: usize = 2048;
const MAX_RSA_BITS: usize = 8192;

/// A signature algorithm a passkey may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// ECDSA on P-256 with SHA-256, COSE -7.
    Es256,
    /// EdDSA on Ed25519, COSE -8.
    Ed25519,
    /// RSASSA-PKCS1-v1_5 with SHA-256, COSE -257.
    Rs256,
}

impl Algorithm {
    /// Every accepted algorithm, in the order a browser is told to prefer them.
    pub const ALL: [Algorithm; 3] = [Algorithm::Es256, Algorithm::Ed25519, Algorithm::Rs256];

    /// The COSE algorithm identifier (IANA "COSE Algorithms").
    pub fn identifier(self) -> i32 {
        match self {
            Self::Es256 => -7,
            Self::Ed25519 => -8,
            Self::Rs256 => -257,
        }
    }

    /// The algorithm with a COSE identifier, if it is an accepted one.
    pub fn from_identifier(identifier: i128) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|algorithm| i128::from(algorithm.identifier()) == identifier)
    }
}

/// A credential's public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PublicKey {
    /// The uncompressed P-256 point: `04`, then x and y.
    Es256 {
        point: Vec<u8>,
    },
    Ed25519 {
        key: Vec<u8>,
    },
    /// The modulus without leading zero bytes, and the exponent.
    Rs256 {
        modulus: Vec<u8>,
        exponent: Vec<u8>,
    },
}

/// Why a credential public key is not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoseError {
    #[error(transparent)]
    Cbor(#[from] CborError),
    #[error("the credential public key is not a COSE key WebAuthn allows: {0}")]
    Malformed(&'static str),
    #[error(
        "the credential public key uses COSE algorithm {0}; only ES256 (-7), EdDSA (-8) and RS256 (-257) are accepted"
    )]
    UnsupportedAlgorithm(i128),
    #[error("the credential's RSA modulus has {0} bits; 2048 to 8192 are accepted")]
    RsaKeySize(usize),
}

impl PublicKey {
    /// The key a COSE_Key encodes.
    pub fn from_cose(bytes: &[u8]) -> Result<Self, CoseError> {
        let key = cbor::decode(bytes)?;
        let Value::Map(pairs) = &key else {
            return Err(CoseError::Malformed("not a map"));
        };
        let identifier = key
            .get_integer_key(ALGORITHM)
            .and_then(Value::integer)
            .ok_or(CoseError::Malformed("no algorithm"))?;
        let algorithm = Algorithm::from_identifier(identifier)
            .ok_or(CoseError::UnsupportedAlgorithm(identifier))?;
        let key_type = key.get_integer_key(KEY_TYPE).and_then(Value::integer);
        let allowed: &[i128] = match algorithm {
            Algorithm::Es256 => &[KEY_TYPE, ALGORITHM, CURVE, X, Y],
            Algorithm::Ed25519 => &[KEY_TYPE, ALGORITHM, CURVE, X],
            Algorithm::Rs256 => &[KEY_TYPE, ALGORITHM, MODULUS, EXPONENT],
        };
        if pairs.iter().any(|(label, _)| {
            label
                .integer()
                .is_none_or(|label| !allowed.contains(&label))
        }) {
            return Err(CoseError::Malformed(
                "a key parameter WebAuthn does not allow",
            ));
        }
        let bytes_of = |label| key.get_integer_key(label).and_then(Value::bytes);
        match algorithm {
            Algorithm::Es256 => {
                if key_type != Some(DOUBLE_COORDINATE_CURVE) {
                    return Err(CoseError::Malformed("an ES256 key is not an EC2 key"));
                }
                if key.get_integer_key(CURVE).and_then(Value::integer) != Some(P256) {
                    return Err(CoseError::Malformed("an ES256 key is not on P-256"));
                }
                // A compressed point gives y as a sign bit rather than bytes; WebAuthn keys carry both.
                match (bytes_of(X), bytes_of(Y)) {
                    (Some(x), Some(y))
                        if x.len() == COORDINATE_BYTES && y.len() == COORDINATE_BYTES =>
                    {
                        let mut point = Vec::with_capacity(1 + 2 * COORDINATE_BYTES);
                        point.push(0x04);
                        point.extend_from_slice(x);
                        point.extend_from_slice(y);
                        Ok(Self::Es256 { point })
                    }
                    _ => Err(CoseError::Malformed(
                        "an ES256 key's coordinates are not 32 bytes each",
                    )),
                }
            }
            Algorithm::Ed25519 => {
                if key_type != Some(OCTET_KEY_PAIR) {
                    return Err(CoseError::Malformed("an EdDSA key is not an OKP key"));
                }
                if key.get_integer_key(CURVE).and_then(Value::integer) != Some(CURVE_ED25519) {
                    return Err(CoseError::Malformed("an EdDSA key is not on Ed25519"));
                }
                match bytes_of(X) {
                    Some(x) if x.len() == COORDINATE_BYTES => Ok(Self::Ed25519 { key: x.to_vec() }),
                    _ => Err(CoseError::Malformed("an Ed25519 key is not 32 bytes")),
                }
            }
            Algorithm::Rs256 => {
                if key_type != Some(RSA) {
                    return Err(CoseError::Malformed("an RS256 key is not an RSA key"));
                }
                let (Some(modulus), Some(exponent)) = (bytes_of(MODULUS), bytes_of(EXPONENT))
                else {
                    return Err(CoseError::Malformed(
                        "an RSA key has no modulus or exponent",
                    ));
                };
                let significant = modulus
                    .iter()
                    .position(|byte| *byte != 0)
                    .map_or(&[][..], |first| &modulus[first..]);
                let bits = significant.first().map_or(0, |top| {
                    8 * significant.len() - top.leading_zeros() as usize
                });
                if !(MIN_RSA_BITS..=MAX_RSA_BITS).contains(&bits) {
                    return Err(CoseError::RsaKeySize(bits));
                }
                if exponent.is_empty() {
                    return Err(CoseError::Malformed(
                        "an RSA key has no modulus or exponent",
                    ));
                }
                Ok(Self::Rs256 {
                    modulus: significant.to_vec(),
                    exponent: exponent.to_vec(),
                })
            }
        }
    }

    /// The algorithm the key signs with.
    pub fn algorithm(&self) -> Algorithm {
        match self {
            Self::Es256 { .. } => Algorithm::Es256,
            Self::Ed25519 { .. } => Algorithm::Ed25519,
            Self::Rs256 { .. } => Algorithm::Rs256,
        }
    }

    /// Whether `signature` is this key's signature over `message`: ASN.1 DER for ES256, as WebAuthn sends
    /// it, 64 bytes for Ed25519, and the modulus's length for RS256.
    pub fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::Es256 { point } => UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
                .verify(message, signature)
                .is_ok(),
            Self::Ed25519 { key } => UnparsedPublicKey::new(&ED25519, key)
                .verify(message, signature)
                .is_ok(),
            Self::Rs256 { modulus, exponent } => RsaPublicKeyComponents {
                n: modulus,
                e: exponent,
            }
            .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
            .is_ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::from_hex;

    fn key(hex: &str) -> Result<PublicKey, CoseError> {
        PublicKey::from_cose(&from_hex(hex).expect("hex"))
    }

    /// The x and y of the P-256 example key of W3C Web Authentication Level 3, section 6.5.1.1.
    const EXAMPLE_X: &str = "65eda5a12577c2bae829437fe338701a10aaa375e1bb5b5de108de439c08551d";
    const EXAMPLE_Y: &str = "1e52ed75701163f7f9e40ddf9f341b3dc9ba860af7e0ca7ca7e9eecd0084d19c";

    #[test]
    fn the_es256_example_key_of_the_webauthn_specification_is_read() {
        // Section 6.5.1.1 gives the key in the CTAP2 canonical CBOR encoding form as
        // A5 01 02 03 26 20 01 21 58 20 <x> 22 58 20 <y>.
        let parsed =
            key(&format!("a50102032620012158 20{EXAMPLE_X}225820{EXAMPLE_Y}").replace(' ', ""))
                .expect("the example key");
        let mut point = vec![0x04];
        point.extend(from_hex(EXAMPLE_X).expect("hex"));
        point.extend(from_hex(EXAMPLE_Y).expect("hex"));
        assert_eq!(parsed, PublicKey::Es256 { point });
        assert_eq!(parsed.algorithm(), Algorithm::Es256);
    }

    #[test]
    fn algorithms_have_their_cose_identifiers() {
        assert_eq!(Algorithm::ALL.map(Algorithm::identifier), [-7, -8, -257]);
        assert_eq!(Algorithm::from_identifier(-257), Some(Algorithm::Rs256));
        for other in [-35, -36, -37, -53, 0, 7] {
            assert_eq!(Algorithm::from_identifier(other), None, "{other}");
        }
    }

    #[test]
    fn a_key_webauthn_does_not_allow_is_refused() {
        let x = EXAMPLE_X;
        let y = EXAMPLE_Y;
        let ed25519 = "a401010327200621 5820".replace(' ', "");
        let rsa = |modulus: &str| format!("a401030339010020590100{modulus}2143010001");
        for (hex, error) in [
            ("a0".to_owned(), CoseError::Malformed("no algorithm")),
            ("80".to_owned(), CoseError::Malformed("not a map")),
            (
                format!("a4010220012158 20{x}225820{y}").replace(' ', ""),
                CoseError::Malformed("no algorithm"),
            ),
            // ES384 (-35) on P-384, as in section 16.8's credential.
            (
                format!("a5010203382220022158 20{x}225820{y}").replace(' ', ""),
                CoseError::UnsupportedAlgorithm(-35),
            ),
            (
                format!("a50102032620022158 20{x}225820{y}").replace(' ', ""),
                CoseError::Malformed("an ES256 key is not on P-256"),
            ),
            (
                format!("a50101032620012158 20{x}225820{y}").replace(' ', ""),
                CoseError::Malformed("an ES256 key is not an EC2 key"),
            ),
            (
                format!("a50102032620012158 20{x}22f5").replace(' ', ""),
                CoseError::Malformed("an ES256 key's coordinates are not 32 bytes each"),
            ),
            (
                format!("a5010203262001215 81f{}225820{y}", &x[2..]).replace(' ', ""),
                CoseError::Malformed("an ES256 key's coordinates are not 32 bytes each"),
            ),
            (
                format!("a60102032620012158 20{x}225820{y}235820{x}").replace(' ', ""),
                CoseError::Malformed("a key parameter WebAuthn does not allow"),
            ),
            (
                format!("{ed25519}{x}").replace("2006", "2007"),
                CoseError::Malformed("an EdDSA key is not on Ed25519"),
            ),
            (
                format!("{ed25519}{}", &x[2..]).replace("5820", "581f"),
                CoseError::Malformed("an Ed25519 key is not 32 bytes"),
            ),
            // A 2047-bit modulus: 256 bytes whose top bit is clear.
            (
                rsa(&format!("7f{}", "ff".repeat(255))),
                CoseError::RsaKeySize(2047),
            ),
            (
                "a30103033901002143010001".to_owned(),
                CoseError::Malformed("an RSA key has no modulus or exponent"),
            ),
        ] {
            assert_eq!(key(&hex), Err(error), "{hex}");
        }
        assert!(matches!(
            key("a1"),
            Err(CoseError::Cbor(CborError::Truncated))
        ));
    }

    #[test]
    fn an_rsa_modulus_is_measured_without_its_leading_zeros() {
        let modulus = format!("00{}", "ff".repeat(256));
        let parsed =
            key(&format!("a401030339010020590101{modulus}2143010001")).expect("a 2048-bit key");
        assert_eq!(
            parsed,
            PublicKey::Rs256 {
                modulus: vec![0xff; 256],
                exponent: vec![0x01, 0x00, 0x01],
            }
        );
    }
}
