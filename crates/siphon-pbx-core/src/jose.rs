//! The part of JOSE an OpenID Connect sign-in needs: a compact JWS (RFC 7515 section 7.1) checked against
//! a JWK Set (RFC 7517), and nothing else.
//!
//! **An allow-list, not a negotiation.** The two algorithms are `RS256` (RSASSA-PKCS1-v1_5 with SHA-256,
//! the one every provider must support) and `ES256` (ECDSA on P-256 with SHA-256, signatures as the fixed
//! length `R || S` of RFC 7518 section 3.4, not ASN.1). A token naming any other algorithm, `none` and the
//! HMAC family included, is refused before a key is looked at, so a token cannot pick a weaker check or
//! turn a public key into an HMAC secret. A header carrying `crit` is refused, since nothing here
//! understands an extension it would have to honour. `jku`, `jwk`, `x5u` and `x5c` are never read: the keys
//! come from the provider's own `jwks_uri` and from nowhere a token points to.
//!
//! **Keys are matched, not trusted.** A JWK is kept only when its type, curve, size, `use` and `alg` say it
//! is an RS256 or ES256 signature key (an RSA modulus under 2048 bits is not one), and a key that says
//! otherwise is skipped rather than failing the whole set, since a provider's set may carry keys for other
//! things. The token's `kid` selects among them, and its `alg` must be the key's.
//!
//! The cryptography is `ring`'s, the one implementation this binary holds; this module is parsing and
//! matching around it.

use ring::signature::{
    ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, RsaPublicKeyComponents, UnparsedPublicKey,
};
use serde_json::Value;

use crate::base64url;

/// The longest compact JWS read: an ID token carrying a long list of groups is a few kilobytes.
pub const MAX_TOKEN_BYTES: usize = 64 * 1024;
/// How many keys of a set are read. A provider has a handful.
const MAX_KEYS: usize = 100;
/// The smallest RSA modulus accepted, in bytes (2048 bits).
const MIN_MODULUS_BYTES: usize = 256;
/// The length of a P-256 coordinate.
const COORDINATE_BYTES: usize = 32;

/// Why a token or a key set was not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JoseError {
    /// Not a compact JWS, or a part of it is not what its place needs.
    #[error("malformed: {0}")]
    Malformed(&'static str),
    /// The header names an algorithm this module does not check.
    #[error("the token is signed with {0:?}, and only RS256 and ES256 are accepted")]
    UnsupportedAlgorithm(String),
    /// The header has `crit`, extensions this module does not understand.
    #[error("the token's header carries critical extensions, which are not understood")]
    Critical,
}

/// The signature algorithms accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Algorithm {
    /// RSASSA-PKCS1-v1_5 using SHA-256.
    Rs256,
    /// ECDSA using P-256 and SHA-256.
    Es256,
}

impl Algorithm {
    /// The `alg` value, as JOSE names it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Es256 => "ES256",
        }
    }

    /// The algorithm an `alg` value names, when it is one of the two.
    fn parse(name: &str) -> Option<Self> {
        [Self::Rs256, Self::Es256]
            .into_iter()
            .find(|algorithm| algorithm.name() == name)
    }
}

/// The public part of a signature key.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PublicKey {
    Rsa {
        modulus: Vec<u8>,
        exponent: Vec<u8>,
    },
    /// The uncompressed point, `0x04 || x || y`.
    EllipticCurve {
        point: Vec<u8>,
    },
}

/// One key of a set that can verify an RS256 or ES256 signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jwk {
    key_id: Option<String>,
    key: PublicKey,
}

impl Jwk {
    /// The algorithm this key verifies.
    pub fn algorithm(&self) -> Algorithm {
        match self.key {
            PublicKey::Rsa { .. } => Algorithm::Rs256,
            PublicKey::EllipticCurve { .. } => Algorithm::Es256,
        }
    }

    /// The key's `kid`, when it has one.
    pub fn key_id(&self) -> Option<&str> {
        self.key_id.as_deref()
    }

    /// Whether `signature` is this key's signature over `message`.
    fn verifies(&self, message: &[u8], signature: &[u8]) -> bool {
        match &self.key {
            PublicKey::Rsa { modulus, exponent } => RsaPublicKeyComponents {
                n: modulus,
                e: exponent,
            }
            .verify(&RSA_PKCS1_2048_8192_SHA256, message, signature)
            .is_ok(),
            PublicKey::EllipticCurve { point } => {
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
                    .verify(message, signature)
                    .is_ok()
            }
        }
    }
}

/// A JWK Set: the keys of one provider that can verify what this module accepts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JwkSet {
    keys: Vec<Jwk>,
}

/// A member of a key object that must be a string, `None` when absent.
fn member<'a>(key: &'a Value, name: &str) -> Result<Option<&'a str>, JoseError> {
    match key.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(JoseError::Malformed("a key member is not a string")),
    }
}

/// An unpadded base64url member, which must be there.
fn bytes_member(key: &Value, name: &str) -> Option<Vec<u8>> {
    base64url::decode(key.get(name)?.as_str()?)
}

/// The key `key` describes, or `None` when it is not an RS256 or ES256 signature key.
fn read_key(key: &Value) -> Result<Option<Jwk>, JoseError> {
    if member(key, "use")?.is_some_and(|usage| usage != "sig") {
        return Ok(None);
    }
    let key_id = member(key, "kid")?.map(str::to_owned);
    let declared = member(key, "alg")?;
    let public = match member(key, "kty")? {
        Some("RSA") => {
            if declared.is_some_and(|name| name != Algorithm::Rs256.name()) {
                return Ok(None);
            }
            let (Some(modulus), Some(exponent)) = (bytes_member(key, "n"), bytes_member(key, "e"))
            else {
                return Ok(None);
            };
            let significant = modulus.iter().skip_while(|byte| **byte == 0).count();
            if significant < MIN_MODULUS_BYTES || exponent.is_empty() {
                return Ok(None);
            }
            PublicKey::Rsa { modulus, exponent }
        }
        Some("EC") => {
            if declared.is_some_and(|name| name != Algorithm::Es256.name())
                || member(key, "crv")? != Some("P-256")
            {
                return Ok(None);
            }
            let (Some(x), Some(y)) = (bytes_member(key, "x"), bytes_member(key, "y")) else {
                return Ok(None);
            };
            if x.len() != COORDINATE_BYTES || y.len() != COORDINATE_BYTES {
                return Ok(None);
            }
            let mut point = Vec::with_capacity(1 + 2 * COORDINATE_BYTES);
            point.push(0x04);
            point.extend_from_slice(&x);
            point.extend_from_slice(&y);
            PublicKey::EllipticCurve { point }
        }
        _ => return Ok(None),
    };
    Ok(Some(Jwk {
        key_id,
        key: public,
    }))
}

impl JwkSet {
    /// The usable keys of the JWK Set in `json`. An object with no `keys` array is an error; a key in it
    /// that is not one of the two kinds is skipped.
    pub fn parse(json: &[u8]) -> Result<Self, JoseError> {
        let document: Value = serde_json::from_slice(json)
            .map_err(|_| JoseError::Malformed("the key set is not JSON"))?;
        let entries = document
            .get("keys")
            .and_then(Value::as_array)
            .ok_or(JoseError::Malformed("the key set has no keys array"))?;
        let mut keys = Vec::new();
        for entry in entries.iter().take(MAX_KEYS) {
            if let Some(key) = read_key(entry)? {
                keys.push(key);
            }
        }
        Ok(Self { keys })
    }

    /// How many usable keys there are.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// Whether the set has no usable key.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// The keys that could have signed a token with `key_id` and `algorithm`: those of the algorithm, and,
    /// when the token names a `kid`, only those with that `kid`.
    pub fn candidates<'a>(
        &'a self,
        key_id: Option<&'a str>,
        algorithm: Algorithm,
    ) -> impl Iterator<Item = &'a Jwk> {
        self.keys.iter().filter(move |key| {
            key.algorithm() == algorithm && key_id.is_none_or(|wanted| key.key_id() == Some(wanted))
        })
    }

    /// Whether any key carries the `kid`, of whatever algorithm.
    pub fn has_key_id(&self, key_id: &str) -> bool {
        self.keys.iter().any(|key| key.key_id() == Some(key_id))
    }
}

/// A compact JWS, split and decoded, not yet verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Jws {
    algorithm: Algorithm,
    key_id: Option<String>,
    /// `header.payload` as sent: what the signature covers.
    signing_input: String,
    payload: Vec<u8>,
    signature: Vec<u8>,
}

impl Jws {
    /// Read `token` as a compact JWS: three base64url parts, a JSON object header whose `alg` is one of the
    /// two accepted and which has no `crit`.
    pub fn parse(token: &str) -> Result<Self, JoseError> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(JoseError::Malformed("the token is too long"));
        }
        let mut parts = token.split('.');
        let (Some(header), Some(payload), Some(signature), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(JoseError::Malformed("a compact JWS has three parts"));
        };
        if header.is_empty() || payload.is_empty() || signature.is_empty() {
            return Err(JoseError::Malformed("a part of the token is empty"));
        }
        let header_bytes =
            base64url::decode(header).ok_or(JoseError::Malformed("the header is not base64url"))?;
        let header: Value = serde_json::from_slice(&header_bytes)
            .map_err(|_| JoseError::Malformed("the header is not JSON"))?;
        if !header.is_object() {
            return Err(JoseError::Malformed("the header is not a JSON object"));
        }
        if header.get("crit").is_some() {
            return Err(JoseError::Critical);
        }
        let name = header
            .get("alg")
            .and_then(Value::as_str)
            .ok_or(JoseError::Malformed("the header names no algorithm"))?;
        let algorithm = Algorithm::parse(name)
            .ok_or_else(|| JoseError::UnsupportedAlgorithm(name.to_owned()))?;
        let key_id = match header.get("kid") {
            None | Some(Value::Null) => None,
            Some(Value::String(key_id)) => Some(key_id.clone()),
            Some(_) => return Err(JoseError::Malformed("the key id is not a string")),
        };
        let signing_length = token.len() - signature.len() - 1;
        Ok(Self {
            algorithm,
            key_id,
            signing_input: token[..signing_length].to_owned(),
            payload: base64url::decode(payload)
                .ok_or(JoseError::Malformed("the payload is not base64url"))?,
            signature: base64url::decode(signature)
                .ok_or(JoseError::Malformed("the signature is not base64url"))?,
        })
    }

    /// The algorithm the header names.
    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// The `kid` the header names.
    pub fn key_id(&self) -> Option<&str> {
        self.key_id.as_deref()
    }

    /// The payload, before it is verified: read it only once [`Jws::verified_by`] has said yes.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Whether `key` made this token's signature, and the key is of the algorithm the header names.
    pub fn verified_by(&self, key: &Jwk) -> bool {
        key.algorithm() == self.algorithm
            && key.verifies(self.signing_input.as_bytes(), &self.signature)
    }

    /// Whether one of `keys`' candidates for this token made its signature.
    pub fn verified_by_any(&self, keys: &JwkSet) -> bool {
        keys.candidates(self.key_id(), self.algorithm)
            .any(|key| self.verified_by(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 7515 appendix A.2.1: the RS256 example, whose key is in the RFC's JWK form.
    const RS256_JWS: &str = "eyJhbGciOiJSUzI1NiJ9\
        .eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ\
        .cC4hiUPoj9Eetdgtv3hF80EGrhuB__dzERat0XF9g2VtQgr9PJbu3XOiZj5RZmh7AAuHIm4Bh-0Qc_lF5YKt_O8W2Fp5jujGbds9uJdbF9CUAr7t1dnZcAcQjbKBYNX4BAynRFdiuB--f_nZLgrnbyTyWzO75vRK5h6xBArLIARNPvkSjtQBMHlb1L07Qe7K0GarZRmB_eSN9383LcOLn6_dO--xi12jzDwusC-eOkHWEsqtFZESc6BfI7noOPqvhJ1phCnvWh6IeYI2w9QOYEUipUTI8np6LbgGY9Fs98rqVt5AXLIhWkWywlVmtVrBp0igcN_IoypGlUPQGe77Rw";

    const RS256_KEY_SET: &str = r#"{"keys":[{"kty":"RSA",
        "n":"ofgWCuLjybRlzo0tZWJjNiuSfb4p4fAkd_wWJcyQoTbji9k0l8W26mPddxHmfHQp-Vaw-4qPCJrcS2mJPMEzP1Pt0Bm4d4QlL-yRT-SFd2lZS-pCgNMsD1W_YpRPEwOWvG6b32690r2jZ47soMZo9wGzjb_7OMg0LOL-bSf63kpaSHSXndS5z5rexMdbBYUsLA9e-KXBdQOS-UTo7WTBEMa2R2CapHg665xsmtdVMTBQY4uDZlxvb3qCo5ZwKh9kG4LT6_I5IhlJH7aGhyxXFvUK-DWNmoudF8NAco9_h9iaGNj8q2ethFkMLs91kzk2PAcDTW9gb54h4FRWyuXpoQ",
        "e":"AQAB"}]}"#;

    /// RFC 7515 appendix A.3.1: the ES256 example.
    const ES256_JWS: &str = "eyJhbGciOiJFUzI1NiJ9\
        .eyJpc3MiOiJqb2UiLA0KICJleHAiOjEzMDA4MTkzODAsDQogImh0dHA6Ly9leGFtcGxlLmNvbS9pc19yb290Ijp0cnVlfQ\
        .DtEhU3ljbEg8L38VWAfUAqOyKAM6-Xx-F4GawxaepmXFCgfTjDxw5djxLa8ISlSApmWQxfKTUJqPP3-Kg6NU1Q";

    const ES256_KEY_SET: &str = r#"{"keys":[{"kty":"EC","crv":"P-256",
        "x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
        "y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}"#;

    /// `token` with the bit `bit` of the byte at `index` of its decoded signature flipped.
    fn with_flipped_signature_bit(token: &str, index: usize, bit: u8) -> String {
        let (signed, signature) = token.rsplit_once('.').expect("three parts");
        let mut bytes = base64url::decode(signature).expect("a signature");
        bytes[index] ^= 1 << bit;
        format!("{signed}.{}", base64url::encode(&bytes))
    }

    #[test]
    fn the_rfc_7515_rs256_example_verifies_with_the_rfcs_key() {
        let keys = JwkSet::parse(RS256_KEY_SET.as_bytes()).expect("the RFC's key");
        assert_eq!(keys.len(), 1);
        let jws = Jws::parse(RS256_JWS).expect("the RFC's JWS");
        assert_eq!(jws.algorithm(), Algorithm::Rs256);
        assert!(jws.verified_by_any(&keys));
        let payload = String::from_utf8(jws.payload().to_vec()).expect("text");
        assert!(payload.contains("\"iss\":\"joe\""), "{payload}");
    }

    #[test]
    fn a_flipped_bit_in_the_rs256_signature_or_the_signed_part_fails() {
        let keys = JwkSet::parse(RS256_KEY_SET.as_bytes()).expect("key");
        for (index, bit) in [(0, 0), (100, 3), (255, 7)] {
            let tampered = with_flipped_signature_bit(RS256_JWS, index, bit);
            let jws = Jws::parse(&tampered).expect("still well formed");
            assert!(
                !jws.verified_by_any(&keys),
                "signature byte {index} bit {bit}"
            );
        }
        // A different payload under the same signature: "joe" becomes "jod".
        let (header, rest) = RS256_JWS.split_once('.').expect("parts");
        let (payload, signature) = rest.split_once('.').expect("parts");
        let mut bytes = base64url::decode(payload).expect("payload");
        bytes[9] ^= 1;
        let altered = format!("{header}.{}.{signature}", base64url::encode(&bytes));
        assert!(
            !Jws::parse(&altered)
                .expect("well formed")
                .verified_by_any(&keys)
        );
    }

    #[test]
    fn the_rfc_7515_es256_example_verifies_with_the_rfcs_key() {
        let keys = JwkSet::parse(ES256_KEY_SET.as_bytes()).expect("the RFC's key");
        let jws = Jws::parse(ES256_JWS).expect("the RFC's JWS");
        assert_eq!(jws.algorithm(), Algorithm::Es256);
        assert!(jws.verified_by_any(&keys));
    }

    #[test]
    fn a_flipped_bit_in_the_es256_signature_fails() {
        let keys = JwkSet::parse(ES256_KEY_SET.as_bytes()).expect("key");
        for (index, bit) in [(0, 0), (31, 5), (32, 1), (63, 7)] {
            let tampered = with_flipped_signature_bit(ES256_JWS, index, bit);
            let jws = Jws::parse(&tampered).expect("well formed");
            assert!(
                !jws.verified_by_any(&keys),
                "signature byte {index} bit {bit}"
            );
        }
    }

    #[test]
    fn a_key_of_the_other_algorithm_does_not_verify() {
        // The positive controls are the two tests above; here each token meets the other's key.
        let rsa = JwkSet::parse(RS256_KEY_SET.as_bytes()).expect("key");
        let ec = JwkSet::parse(ES256_KEY_SET.as_bytes()).expect("key");
        assert!(!Jws::parse(RS256_JWS).expect("jws").verified_by_any(&ec));
        assert!(!Jws::parse(ES256_JWS).expect("jws").verified_by_any(&rsa));
        let key = rsa
            .candidates(None, Algorithm::Rs256)
            .next()
            .expect("a key");
        assert!(!Jws::parse(ES256_JWS).expect("jws").verified_by(key));
    }

    #[test]
    fn the_rfc_7517_example_set_keeps_the_rs256_key_and_skips_the_encryption_key() {
        // Appendix A.1: an EC key for encryption (`use: enc`, so not ours) and an RSA key with `alg` RS256.
        let set = r#"{"keys":[
            {"kty":"EC","crv":"P-256",
             "x":"MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4",
             "y":"4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM","use":"enc","kid":"1"},
            {"kty":"RSA",
             "n":"0vx7agoebGcQSuuPiLJXZptN9nndrQmbXEps2aiAFbWhM78LhWx4cbbfAAtVT86zwu1RK7aPFFxuhDR1L6tSoc_BJECPebWKRXjBZCiFV4n3oknjhMstn64tZ_2W-5JsGY4Hc5n9yBXArwl93lqt7_RN5w6Cf0h4QyQ5v-65YGjQR0_FDW2QvzqY368QQMicAtaSqzs8KJZgnYb9c7d0zgdAZHzu6qMQvRL5hajrn1n91CbOpbISD08qNLyrdkt-bFTWhAI4vMQFh6WeZu0fM4lFd2NcRwr3XPksINHaQ-G_xBniIqbw0Ls1jF44-csFCur-kEgU8awapJzKnqDKgw",
             "e":"AQAB","alg":"RS256","kid":"2011-04-29"}]}"#;
        let keys = JwkSet::parse(set.as_bytes()).expect("the RFC's set");
        assert_eq!(keys.len(), 1);
        assert!(keys.has_key_id("2011-04-29"));
        assert!(!keys.has_key_id("1"));
        // The same EC key without `use` is a signature key.
        let without_use = r#"{"keys":[{"kty":"EC","crv":"P-256",
            "x":"MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4",
            "y":"4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM","kid":"1"}]}"#;
        assert_eq!(JwkSet::parse(without_use.as_bytes()).expect("set").len(), 1);
    }

    #[test]
    fn keys_that_are_not_rs256_or_es256_signature_keys_are_skipped_not_fatal() {
        let set = r#"{"keys":[
            {"kty":"RSA","n":"AQAB","e":"AQAB"},
            {"kty":"EC","crv":"P-384","x":"AA","y":"AA"},
            {"kty":"EC","crv":"P-256","x":"AA","y":"AA"},
            {"kty":"oct","k":"AAAA"},
            {"kty":"OKP","crv":"Ed25519","x":"AAAA"},
            {"kty":"EC","crv":"P-256","alg":"ES384",
             "x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
             "y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}"#;
        let keys = JwkSet::parse(set.as_bytes()).expect("a set");
        assert!(keys.is_empty());
        assert!(JwkSet::parse(b"{}").is_err());
        assert!(JwkSet::parse(b"[]").is_err());
        assert!(JwkSet::parse(b"not json").is_err());
    }

    #[test]
    fn the_kid_selects_the_key_and_a_token_without_one_tries_every_key_of_its_algorithm() {
        let set = r#"{"keys":[
              {"kty":"EC","crv":"P-256","kid":"other","x":"MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4","y":"4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM"},
              {"kty":"EC","crv":"P-256","kid":"wanted","x":"f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU","y":"x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0"}]}"#;
        let keys = JwkSet::parse(set.as_bytes()).expect("set");
        assert_eq!(keys.candidates(None, Algorithm::Es256).count(), 2);
        assert_eq!(keys.candidates(Some("wanted"), Algorithm::Es256).count(), 1);
        assert_eq!(keys.candidates(Some("absent"), Algorithm::Es256).count(), 0);
        assert_eq!(keys.candidates(None, Algorithm::Rs256).count(), 0);
        // The RFC's token has no kid, so it is tried against both and verifies under the second.
        assert!(Jws::parse(ES256_JWS).expect("jws").verified_by_any(&keys));
    }

    fn token_with_header(header: &str) -> String {
        let signature = ES256_JWS.rsplit_once('.').expect("parts").1;
        format!(
            "{}.eyJpc3MiOiJqb2UifQ.{signature}",
            base64url::encode(header.as_bytes())
        )
    }

    #[test]
    fn a_header_naming_anything_but_rs256_or_es256_is_refused_before_a_key_is_looked_at() {
        for algorithm in [
            "none", "HS256", "HS512", "RS384", "RS512", "ES384", "PS256", "EdDSA", "rs256", "",
        ] {
            assert_eq!(
                Jws::parse(&token_with_header(&format!("{{\"alg\":\"{algorithm}\"}}"))),
                Err(JoseError::UnsupportedAlgorithm(algorithm.to_owned())),
                "{algorithm:?}"
            );
        }
        // The positive control: the same shape with an accepted algorithm is read.
        assert!(Jws::parse(&token_with_header(r#"{"alg":"ES256"}"#)).is_ok());
        assert!(Jws::parse(&token_with_header(r#"{"alg":"RS256","kid":"a"}"#)).is_ok());
    }

    #[test]
    fn critical_extensions_and_odd_headers_are_refused() {
        assert_eq!(
            Jws::parse(&token_with_header(
                r#"{"alg":"ES256","crit":["exp"],"exp":1}"#
            )),
            Err(JoseError::Critical)
        );
        for header in [
            r#"{"kid":"a"}"#,
            r#"{"alg":5}"#,
            r#"{"alg":"ES256","kid":5}"#,
            r#"["ES256"]"#,
            "not json",
        ] {
            assert!(
                matches!(
                    Jws::parse(&token_with_header(header)),
                    Err(JoseError::Malformed(_))
                ),
                "{header}"
            );
        }
    }

    #[test]
    fn a_token_that_is_not_three_base64url_parts_is_refused() {
        for token in [
            "",
            "a.b",
            "a.b.c.d",
            "..",
            "eyJhbGciOiJFUzI1NiJ9..AAAA",
            "eyJhbGciOiJFUzI1NiJ9.e30.",
            // Padding and characters outside the alphabet are not base64url.
            "eyJhbGciOiJFUzI1NiJ9.e30=.AAAA",
            "eyJhbGciOiJFUzI1NiJ9.e+0.AAAA",
        ] {
            assert!(
                matches!(Jws::parse(token), Err(JoseError::Malformed(_))),
                "{token:?}"
            );
        }
        assert!(Jws::parse(&"a".repeat(MAX_TOKEN_BYTES + 1)).is_err());
    }
}
