//! Administrator passwords and session tokens.
//!
//! Passwords are stored as PBKDF2-HMAC-SHA256 with a random 16-byte salt and 600 000 iterations
//! (the OWASP recommendation for this algorithm), in a self-describing string so the iteration
//! count can rise later without breaking existing hashes:
//! `pbkdf2-sha256$<iterations>$<salt hex>$<key hex>`.
//!
//! Session tokens are 32 random bytes, handed to the browser in hex; only their SHA-256 is stored.

use std::num::NonZeroU32;

use ring::rand::{SecureRandom, SystemRandom};
use ring::{digest, pbkdf2};

use crate::error::{Error, Result};

const ALGORITHM: pbkdf2::Algorithm = pbkdf2::PBKDF2_HMAC_SHA256;
const SCHEME: &str = "pbkdf2-sha256";
/// Iterations for new hashes.
pub const ITERATIONS: u32 = 600_000;
const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;
/// The shortest password accepted for an administrator.
pub const MIN_PASSWORD_CHARS: usize = 12;
/// The longest password accepted. PBKDF2 hashes any length, but a megabyte of "password" is an
/// attempt to make the server work, not a password.
pub const MAX_PASSWORD_CHARS: usize = 256;

/// Bytes as lower-case hex.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Fill `buffer` from the operating system's random number generator.
pub(crate) fn fill_random(buffer: &mut [u8]) -> Result<()> {
    SystemRandom::new().fill(buffer).map_err(|_| Error::Random)
}

/// Hex as bytes; `None` for an odd length or a pair that is not a number in base 16.
pub(crate) fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok())
        .collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    fill_random(&mut bytes)?;
    Ok(bytes)
}

fn derive(iterations: NonZeroU32, salt: &[u8], password: &str) -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    pbkdf2::derive(ALGORITHM, iterations, salt, password.as_bytes(), &mut key);
    key
}

/// Whether `password` is acceptable for an administrator; the reason if not.
pub fn check_strength(password: &str) -> std::result::Result<(), String> {
    let chars = password.chars().count();
    if chars < MIN_PASSWORD_CHARS {
        return Err(format!(
            "the password needs at least {MIN_PASSWORD_CHARS} characters"
        ));
    }
    if chars > MAX_PASSWORD_CHARS {
        return Err(format!(
            "the password may have at most {MAX_PASSWORD_CHARS} characters"
        ));
    }
    Ok(())
}

/// Hash a password for storage.
pub fn hash(password: &str) -> Result<String> {
    let salt: [u8; SALT_LEN] = random()?;
    let iterations = NonZeroU32::new(ITERATIONS).ok_or(Error::Random)?;
    let key = derive(iterations, &salt, password);
    Ok(format!(
        "{SCHEME}${ITERATIONS}${}${}",
        to_hex(&salt),
        to_hex(&key)
    ))
}

/// Whether `password` matches `stored`. Constant-time in the comparison; a malformed stored value
/// never matches.
pub fn verify(password: &str, stored: &str) -> bool {
    let mut parts = stored.split('$');
    let (Some(scheme), Some(iterations), Some(salt), Some(key), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    let (Some(iterations), Some(salt), Some(key)) = (
        iterations.parse::<u32>().ok().and_then(NonZeroU32::new),
        from_hex(salt),
        from_hex(key),
    ) else {
        return false;
    };
    scheme == SCHEME
        && pbkdf2::verify(ALGORITHM, iterations, &salt, password.as_bytes(), &key).is_ok()
}

/// Spend the same time as verifying a real password, for sign-ins to unknown accounts, so response
/// times do not reveal which addresses have one.
pub fn verify_nothing(password: &str) {
    let iterations = NonZeroU32::new(ITERATIONS).unwrap_or(NonZeroU32::MIN);
    let _ = derive(iterations, &[0u8; SALT_LEN], password);
}

/// A new random token (a user's or an operator's session, an invite): the value to hand out and the
/// hash to store.
pub fn new_token() -> Result<(String, Vec<u8>)> {
    let token = to_hex(&random::<32>()?);
    let hash = token_hash(&token);
    Ok((token, hash))
}

/// The stored form of a token.
pub fn token_hash(token: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, token.as_bytes())
        .as_ref()
        .to_vec()
}

/// Whether `presented` equals `expected`, compared in constant time, for a shared secret checked on
/// every request. Both are hashed to fixed-length digests first, so neither the comparison nor its
/// timing reveals the secret or its length.
pub fn secret_matches(presented: &str, expected: &str) -> bool {
    let (presented, expected) = (token_hash(presented), token_hash(expected));
    // Equal-length SHA-256 digests: fold every byte's difference so the time does not depend on
    // where they first differ.
    presented.len() == expected.len()
        && presented
            .iter()
            .zip(&expected)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

/// A random value for one-time codes, in hex.
pub fn random_hex(bytes: usize) -> Result<String> {
    let mut buffer = vec![0u8; bytes];
    fill_random(&mut buffer)?;
    Ok(to_hex(&buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derivation_matches_the_rfc_7914_pbkdf2_hmac_sha256_vector() {
        // RFC 7914 section 11: P = "passwd", S = "salt", c = 1, dkLen = 64 (first 32 bytes here).
        let key = derive(NonZeroU32::MIN, b"salt", "passwd");
        assert_eq!(
            to_hex(&key),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
    }

    #[test]
    fn a_stored_hash_in_the_documented_format_verifies() {
        // "passwd" with salt "salt" (73616c74) at one iteration, written by hand in the stored
        // format, so the parser is checked against the format rather than against `hash`.
        let stored = "pbkdf2-sha256$1$73616c74$55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc";
        assert!(verify("passwd", stored));
        assert!(!verify("passwe", stored));
    }

    #[test]
    fn hashes_verify_and_are_salted() {
        let first = hash("correct horse battery").expect("hash");
        let second = hash("correct horse battery").expect("hash");
        assert_ne!(first, second);
        assert!(first.starts_with("pbkdf2-sha256$600000$"));
        assert!(verify("correct horse battery", &first));
        assert!(!verify("correct horse battery!", &first));
    }

    #[test]
    fn malformed_stored_values_never_match() {
        for stored in [
            "",
            "pbkdf2-sha256$1$73616c74",
            "pbkdf2-sha1$1$73616c74$55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc",
            "pbkdf2-sha256$0$73616c74$55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc",
            "pbkdf2-sha256$1$7361zz74$55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc",
            "pbkdf2-sha256$1$73616c74$55ac$extra",
        ] {
            assert!(!verify("passwd", stored), "{stored:?}");
        }
    }

    #[test]
    fn session_tokens_are_random_and_stored_hashed() {
        let (token, hash) = new_token().expect("token");
        let (other, _) = new_token().expect("token");
        assert_eq!(token.len(), 64);
        assert_ne!(token, other);
        assert_eq!(hash, token_hash(&token));
        // SHA-256("abc"), FIPS 180-2 appendix B.1.
        assert_eq!(
            to_hex(&token_hash("abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn short_and_absurdly_long_passwords_are_refused() {
        assert!(check_strength("short").is_err());
        assert!(check_strength("twelve chars").is_ok());
        assert!(check_strength(&"x".repeat(257)).is_err());
    }

    #[test]
    fn a_shared_secret_matches_only_itself() {
        assert!(secret_matches("3f9a0c5e7b1d", "3f9a0c5e7b1d"));
        assert!(!secret_matches("3f9a0c5e7b1d", "3f9a0c5e7b1e"));
        assert!(!secret_matches("3f9a0c5e7b1d", "3f9a0c5e7b1d0"));
        assert!(!secret_matches("", "3f9a0c5e7b1d"));
    }
}
