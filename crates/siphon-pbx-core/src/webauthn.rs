//! WebAuthn as a relying party checks it (W3C Web Authentication Level 3, sections 6.1, 6.5.1, 7.1 and
//! 7.2): the client data a browser collected, the authenticator data an authenticator signed, a
//! registration's attestation object and an authentication's assertion. No storage and no clock:
//! [`crate::passkeys`] keeps the credentials and the ceremonies.
//!
//! Every ceremony requires the user to be present and verified, which is what lets a passkey stand for
//! both factors. Only the `none` attestation format is accepted: siphon-pbx trusts no authenticator maker,
//! so an attestation statement it would not check proves nothing, and a registration offering one is
//! refused rather than half-checked. A credential used inside a frame of another site (`crossOrigin`,
//! `topOrigin`) is refused too: siphon-pbx is never framed.

use ring::digest;
use serde::Deserialize;

use crate::base64url;
use crate::cbor::{self, CborError, Value};
use crate::cose::{CoseError, PublicKey};
use crate::totp::equal_in_constant_time;

/// The longest credential id accepted (section 6.5.1).
pub const MAX_CREDENTIAL_ID_BYTES: usize = 1023;
/// The largest client data accepted. A browser's is a few hundred bytes.
pub const MAX_CLIENT_DATA_BYTES: usize = 16 * 1024;
/// The largest signature accepted: RS256 with an 8192-bit modulus.
pub const MAX_SIGNATURE_BYTES: usize = 1024;

/// The client data type of a registration and of an authentication.
const CREATE: &str = "webauthn.create";
const GET: &str = "webauthn.get";
/// The fixed start of authenticator data: the RP ID hash, the flags and the signature counter.
const HEADER_BYTES: usize = 37;
const RP_ID_HASH_BYTES: usize = 32;
const AAGUID_BYTES: usize = 16;
/// A UTF-8 byte order mark, which a client data parser strips (sections 7.1 and 7.2).
const BYTE_ORDER_MARK: &[u8] = &[0xef, 0xbb, 0xbf];

/// The flags of authenticator data (section 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flags(u8);

impl Flags {
    const USER_PRESENT: u8 = 0x01;
    const USER_VERIFIED: u8 = 0x04;
    const BACKUP_ELIGIBLE: u8 = 0x08;
    const BACKED_UP: u8 = 0x10;
    const ATTESTED_CREDENTIAL_DATA: u8 = 0x40;
    const EXTENSION_DATA: u8 = 0x80;

    /// UP: the authenticator tested that someone is there.
    pub fn user_present(self) -> bool {
        self.0 & Self::USER_PRESENT != 0
    }

    /// UV: the authenticator verified who is there, by a PIN or biometrics.
    pub fn user_verified(self) -> bool {
        self.0 & Self::USER_VERIFIED != 0
    }

    /// BE: the credential can be backed up to other devices.
    pub fn backup_eligible(self) -> bool {
        self.0 & Self::BACKUP_ELIGIBLE != 0
    }

    /// BS: the credential is backed up.
    pub fn backed_up(self) -> bool {
        self.0 & Self::BACKED_UP != 0
    }

    /// AT: attested credential data follows the header.
    pub fn attested_credential_data(self) -> bool {
        self.0 & Self::ATTESTED_CREDENTIAL_DATA != 0
    }

    /// ED: extension outputs end the authenticator data.
    pub fn extension_data(self) -> bool {
        self.0 & Self::EXTENSION_DATA != 0
    }
}

/// The credential a registration's authenticator data attests (section 6.5.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttestedCredential {
    pub aaguid: [u8; AAGUID_BYTES],
    pub credential_id: Vec<u8>,
    /// The credential public key as the authenticator encoded it: a COSE_Key.
    pub public_key: Vec<u8>,
}

/// Authenticator data (section 6.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthenticatorData {
    pub rp_id_hash: [u8; RP_ID_HASH_BYTES],
    pub flags: Flags,
    pub sign_count: u32,
    pub attested_credential: Option<AttestedCredential>,
}

/// Why a registration or an assertion is refused. None of them carries what was sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    #[error("{0} is larger than accepted")]
    TooLarge(&'static str),
    #[error("the client data is not the JSON a browser sends")]
    ClientData,
    #[error("the client data is for another kind of ceremony")]
    WrongType,
    #[error("the challenge is not the one this ceremony issued")]
    WrongChallenge,
    #[error("the origin is not this site's")]
    WrongOrigin,
    #[error("the credential was used inside a frame of another site")]
    CrossOrigin,
    #[error("the authenticator data is for another site")]
    WrongRelyingParty,
    #[error("the authenticator did not test that the user is present")]
    UserNotPresent,
    #[error("the authenticator did not verify the user")]
    UserNotVerified,
    #[error("the authenticator data says a credential that cannot be backed up is")]
    BackupState,
    #[error("the authenticator data is malformed: {0}")]
    AuthenticatorData(&'static str),
    #[error("the credential id is longer than {MAX_CREDENTIAL_ID_BYTES} bytes")]
    CredentialIdTooLong,
    #[error("the attestation object is malformed: {0}")]
    AttestationObject(&'static str),
    #[error("the attestation is not accepted: only a passkey without an attestation statement is")]
    UnsupportedAttestation,
    #[error(transparent)]
    Cbor(#[from] CborError),
    #[error(transparent)]
    Key(#[from] CoseError),
    #[error("the signature does not verify")]
    BadSignature,
}

/// What a ceremony expects of what the browser sends back.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    /// The SHA-256 of the challenge the ceremony issued: only its hash is kept.
    pub challenge_hash: &'a [u8],
    /// The origin a browser on the ceremony's site reports, such as `https://office.example.com`.
    pub origin: &'a str,
    /// The RP ID the ceremony's passkey is made for, such as `office.example.com`.
    pub rp_id: &'a str,
}

/// A registration that passed every check: the credential to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRegistration {
    pub credential_id: Vec<u8>,
    pub public_key: PublicKey,
    /// The COSE_Key as the authenticator sent it, which is what is stored.
    pub public_key_cose: Vec<u8>,
    pub sign_count: u32,
    pub flags: Flags,
}

/// An assertion that passed every check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedAssertion {
    pub sign_count: u32,
    pub flags: Flags,
}

/// The members of client data that are checked (section 5.8.1). The rest, such as `extraData`, is left.
#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(rename = "crossOrigin", default)]
    cross_origin: Option<bool>,
    #[serde(rename = "topOrigin", default)]
    top_origin: Option<String>,
}

fn sha256(bytes: &[u8]) -> digest::Digest {
    digest::digest(&digest::SHA256, bytes)
}

fn client_data(json: &[u8]) -> Result<ClientData, Refusal> {
    if json.len() > MAX_CLIENT_DATA_BYTES {
        return Err(Refusal::TooLarge("the client data"));
    }
    let json = json.strip_prefix(BYTE_ORDER_MARK).unwrap_or(json);
    serde_json::from_slice(json).map_err(|_| Refusal::ClientData)
}

/// Section 7.1 steps 5 to 10 and section 7.2 steps 8 to 13: the type, the challenge, the origin, and no
/// frame of another site.
fn check_client_data(json: &[u8], kind: &str, expected: &Expected<'_>) -> Result<(), Refusal> {
    let data = client_data(json)?;
    if data.kind != kind {
        return Err(Refusal::WrongType);
    }
    let challenge = base64url::decode(&data.challenge).ok_or(Refusal::WrongChallenge)?;
    if !equal_in_constant_time(sha256(&challenge).as_ref(), expected.challenge_hash) {
        return Err(Refusal::WrongChallenge);
    }
    if data.origin != expected.origin {
        return Err(Refusal::WrongOrigin);
    }
    if data.cross_origin == Some(true) || data.top_origin.is_some() {
        return Err(Refusal::CrossOrigin);
    }
    Ok(())
}

/// Section 7.1 steps 13 to 16 and section 7.2 steps 14 to 17: the RP ID hash, UP, UV, and BS only with
/// BE.
fn check_authenticator_data(
    data: &AuthenticatorData,
    expected: &Expected<'_>,
) -> Result<(), Refusal> {
    if !equal_in_constant_time(&data.rp_id_hash, sha256(expected.rp_id.as_bytes()).as_ref()) {
        return Err(Refusal::WrongRelyingParty);
    }
    if !data.flags.user_present() {
        return Err(Refusal::UserNotPresent);
    }
    if !data.flags.user_verified() {
        return Err(Refusal::UserNotVerified);
    }
    if data.flags.backed_up() && !data.flags.backup_eligible() {
        return Err(Refusal::BackupState);
    }
    Ok(())
}

impl AuthenticatorData {
    /// Authenticator data as an authenticator wrote it: the header, attested credential data when AT is
    /// set, extension outputs when ED is set, and nothing after them.
    pub fn parse(bytes: &[u8]) -> Result<Self, Refusal> {
        if bytes.len() > cbor::MAX_BYTES {
            return Err(Refusal::TooLarge("the authenticator data"));
        }
        let (header, mut rest) = bytes
            .split_first_chunk::<HEADER_BYTES>()
            .ok_or(Refusal::AuthenticatorData("shorter than 37 bytes"))?;
        let mut rp_id_hash = [0u8; RP_ID_HASH_BYTES];
        rp_id_hash.copy_from_slice(&header[..RP_ID_HASH_BYTES]);
        let flags = Flags(header[32]);
        let sign_count = u32::from_be_bytes([header[33], header[34], header[35], header[36]]);

        let attested_credential = if flags.attested_credential_data() {
            let cut_short =
                || Refusal::AuthenticatorData("the attested credential data is cut short");
            let (aaguid, after) = rest
                .split_first_chunk::<AAGUID_BYTES>()
                .ok_or_else(cut_short)?;
            let (length, after) = after.split_first_chunk::<2>().ok_or_else(cut_short)?;
            let length = usize::from(u16::from_be_bytes(*length));
            if length > MAX_CREDENTIAL_ID_BYTES {
                return Err(Refusal::CredentialIdTooLong);
            }
            if length == 0 {
                return Err(Refusal::AuthenticatorData("the credential id is empty"));
            }
            let (credential_id, after) = after.split_at_checked(length).ok_or_else(cut_short)?;
            let (key, used) = cbor::decode_prefix(after)?;
            if !matches!(key, Value::Map(_)) {
                return Err(Refusal::Key(CoseError::Malformed("not a map")));
            }
            let (public_key, after) = after.split_at_checked(used).ok_or_else(cut_short)?;
            rest = after;
            Some(AttestedCredential {
                aaguid: *aaguid,
                credential_id: credential_id.to_vec(),
                public_key: public_key.to_vec(),
            })
        } else {
            None
        };

        if flags.extension_data() {
            let (extensions, used) = cbor::decode_prefix(rest)?;
            if !matches!(extensions, Value::Map(_)) {
                return Err(Refusal::AuthenticatorData("the extensions are not a map"));
            }
            rest = rest.get(used..).unwrap_or_default();
        }
        if !rest.is_empty() {
            return Err(Refusal::AuthenticatorData(
                "bytes follow the authenticator data",
            ));
        }
        Ok(Self {
            rp_id_hash,
            flags,
            sign_count,
            attested_credential,
        })
    }
}

/// The challenge client data answers: what finds the ceremony it belongs to.
pub fn challenge(client_data_json: &[u8]) -> Result<Vec<u8>, Refusal> {
    base64url::decode(&client_data(client_data_json)?.challenge).ok_or(Refusal::WrongChallenge)
}

/// Verify a registration (section 7.1) against what its ceremony expects: the credential it adds.
pub fn verify_registration(
    client_data_json: &[u8],
    attestation_object: &[u8],
    expected: &Expected<'_>,
) -> Result<VerifiedRegistration, Refusal> {
    check_client_data(client_data_json, CREATE, expected)?;
    let object = cbor::decode(attestation_object)?;
    let format = object
        .get_text_key("fmt")
        .and_then(Value::text)
        .ok_or(Refusal::AttestationObject("no format"))?;
    let statement = object
        .get_text_key("attStmt")
        .ok_or(Refusal::AttestationObject("no attestation statement"))?;
    let authenticator_data = object
        .get_text_key("authData")
        .and_then(Value::bytes)
        .ok_or(Refusal::AttestationObject("no authenticator data"))?;
    let data = AuthenticatorData::parse(authenticator_data)?;
    check_authenticator_data(&data, expected)?;
    let credential = data.attested_credential.ok_or(Refusal::AuthenticatorData(
        "a registration without attested credential data",
    ))?;
    // Section 7.1 step 17: the key's algorithm is one the ceremony offered, which is every accepted one.
    let public_key = PublicKey::from_cose(&credential.public_key)?;
    // Section 8.7: a `none` attestation has an empty statement.
    if format != "none" {
        return Err(Refusal::UnsupportedAttestation);
    }
    if *statement != Value::Map(Vec::new()) {
        return Err(Refusal::AttestationObject(
            "a none attestation with a statement",
        ));
    }
    Ok(VerifiedRegistration {
        credential_id: credential.credential_id,
        public_key,
        public_key_cose: credential.public_key,
        sign_count: data.sign_count,
        flags: data.flags,
    })
}

/// Verify an assertion (section 7.2) made with `public_key` against what its ceremony expects. The
/// signature counter is the caller's to compare with [`counter_suggests_clone`].
pub fn verify_assertion(
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
    public_key: &PublicKey,
    expected: &Expected<'_>,
) -> Result<VerifiedAssertion, Refusal> {
    if signature.len() > MAX_SIGNATURE_BYTES {
        return Err(Refusal::TooLarge("the signature"));
    }
    check_client_data(client_data_json, GET, expected)?;
    let data = AuthenticatorData::parse(authenticator_data)?;
    if data.attested_credential.is_some() {
        return Err(Refusal::AuthenticatorData(
            "attested credential data in an assertion",
        ));
    }
    check_authenticator_data(&data, expected)?;
    // Section 7.2 steps 19 and 20: the signature is over the authenticator data and the client data's hash.
    let mut message = Vec::with_capacity(authenticator_data.len() + digest::SHA256_OUTPUT_LEN);
    message.extend_from_slice(authenticator_data);
    message.extend_from_slice(sha256(client_data_json).as_ref());
    if !public_key.verify(&message, signature) {
        return Err(Refusal::BadSignature);
    }
    Ok(VerifiedAssertion {
        sign_count: data.sign_count,
        flags: data.flags,
    })
}

/// Whether a signature counter suggests the authenticator was cloned (section 6.1.1): either the stored
/// or the received counter is non-zero, and the received one is not greater. Authenticators that keep no
/// counter always send zero.
pub fn counter_suggests_clone(stored: u32, received: u32) -> bool {
    (stored != 0 || received != 0) && received <= stored
}

#[cfg(test)]
mod test_vectors;

#[cfg(test)]
mod tests {
    use super::test_vectors::{
        FIDO_U2F_ES256, NONE_ES256, NONE_ES256_CROSS_ORIGIN, NONE_ES256_LONG_CREDENTIAL_ID,
        NONE_ES256_TOP_ORIGIN, PACKED_ED448, PACKED_ED25519, PACKED_ES256, PACKED_ES384,
        PACKED_ES512, PACKED_RS256, PACKED_SELF_ES256, TPM_ES256, Vector,
    };
    use super::*;
    use crate::cose::Algorithm;
    use crate::password::from_hex;

    /// The RP ID and origin every test vector is made for (section 16).
    const RP_ID: &str = "example.org";
    const ORIGIN: &str = "https://example.org";

    const ALL: [&Vector; 13] = [
        &NONE_ES256,
        &PACKED_SELF_ES256,
        &NONE_ES256_CROSS_ORIGIN,
        &NONE_ES256_TOP_ORIGIN,
        &NONE_ES256_LONG_CREDENTIAL_ID,
        &PACKED_ES256,
        &PACKED_ES384,
        &PACKED_ES512,
        &PACKED_RS256,
        &PACKED_ED25519,
        &PACKED_ED448,
        &TPM_ES256,
        &FIDO_U2F_ES256,
    ];

    fn hex(text: &str) -> Vec<u8> {
        from_hex(text).expect("hex")
    }

    fn hash(bytes: &[u8]) -> Vec<u8> {
        sha256(bytes).as_ref().to_vec()
    }

    fn expected(challenge_hash: &[u8]) -> Expected<'_> {
        Expected {
            challenge_hash,
            origin: ORIGIN,
            rp_id: RP_ID,
        }
    }

    /// The authenticator data inside a vector's attestation object.
    fn registration_authenticator_data(vector: &Vector) -> Vec<u8> {
        cbor::decode(&hex(vector.registration.attestation_object))
            .expect("an attestation object")
            .get_text_key("authData")
            .and_then(Value::bytes)
            .expect("authenticator data")
            .to_vec()
    }

    /// The credential a vector registers.
    fn registered(vector: &Vector) -> AttestedCredential {
        AuthenticatorData::parse(&registration_authenticator_data(vector))
            .expect("authenticator data")
            .attested_credential
            .expect("a credential")
    }

    fn key(vector: &Vector) -> PublicKey {
        PublicKey::from_cose(&registered(vector).public_key).expect("an accepted key")
    }

    fn register(vector: &Vector) -> Result<VerifiedRegistration, Refusal> {
        let challenge_hash = hash(&hex(vector.registration.challenge));
        verify_registration(
            &hex(vector.registration.client_data_json),
            &hex(vector.registration.attestation_object),
            &expected(&challenge_hash),
        )
    }

    fn authenticate(vector: &Vector) -> Result<VerifiedAssertion, Refusal> {
        let challenge_hash = hash(&hex(vector.authentication.challenge));
        verify_assertion(
            &hex(vector.authentication.client_data_json),
            &hex(vector.authentication.authenticator_data),
            &hex(vector.authentication.signature),
            &key(vector),
            &expected(&challenge_hash),
        )
    }

    /// What an assertion signs: the authenticator data, then the SHA-256 of the client data.
    fn signed(vector: &Vector) -> Vec<u8> {
        let mut message = hex(vector.authentication.authenticator_data);
        message.extend(hash(&hex(vector.authentication.client_data_json)));
        message
    }

    fn flipped(bytes: &[u8], index: usize) -> Vec<u8> {
        let mut changed = bytes.to_vec();
        changed[index] ^= 0x01;
        changed
    }

    #[test]
    fn every_published_registration_carries_its_credential_id_aaguid_and_rp_id_hash() {
        for vector in ALL {
            let data = AuthenticatorData::parse(&registration_authenticator_data(vector))
                .unwrap_or_else(|refusal| panic!("{}: {refusal}", vector.section));
            assert_eq!(
                data.rp_id_hash.to_vec(),
                hash(RP_ID.as_bytes()),
                "{}",
                vector.section
            );
            assert!(data.flags.attested_credential_data(), "{}", vector.section);
            let credential = data.attested_credential.expect("a credential");
            assert_eq!(
                credential.credential_id,
                hex(vector.registration.credential_id),
                "{}",
                vector.section
            );
            assert_eq!(
                credential.aaguid.to_vec(),
                hex(vector.registration.aaguid),
                "{}",
                vector.section
            );
        }
        assert_eq!(
            registered(&NONE_ES256_LONG_CREDENTIAL_ID)
                .credential_id
                .len(),
            1023
        );
    }

    #[test]
    fn the_published_keys_are_read_for_the_accepted_algorithms_and_refused_for_the_rest() {
        for (vector, algorithm) in [
            (&NONE_ES256, Algorithm::Es256),
            (&PACKED_SELF_ES256, Algorithm::Es256),
            (&NONE_ES256_CROSS_ORIGIN, Algorithm::Es256),
            (&NONE_ES256_TOP_ORIGIN, Algorithm::Es256),
            (&NONE_ES256_LONG_CREDENTIAL_ID, Algorithm::Es256),
            (&PACKED_ES256, Algorithm::Es256),
            (&TPM_ES256, Algorithm::Es256),
            (&FIDO_U2F_ES256, Algorithm::Es256),
            (&PACKED_RS256, Algorithm::Rs256),
            (&PACKED_ED25519, Algorithm::Ed25519),
        ] {
            assert_eq!(key(vector).algorithm(), algorithm, "{}", vector.section);
        }
        for (vector, identifier) in [
            (&PACKED_ES384, -35),
            (&PACKED_ES512, -36),
            (&PACKED_ED448, -53),
        ] {
            assert_eq!(
                PublicKey::from_cose(&registered(vector).public_key),
                Err(CoseError::UnsupportedAlgorithm(identifier)),
                "{}",
                vector.section
            );
        }
    }

    #[test]
    fn every_published_signature_verifies_under_its_key_and_a_flipped_bit_does_not() {
        for vector in [
            &NONE_ES256,
            &PACKED_SELF_ES256,
            &NONE_ES256_CROSS_ORIGIN,
            &NONE_ES256_TOP_ORIGIN,
            &NONE_ES256_LONG_CREDENTIAL_ID,
            &PACKED_ES256,
            &TPM_ES256,
            &FIDO_U2F_ES256,
            &PACKED_RS256,
            &PACKED_ED25519,
        ] {
            let key = key(vector);
            let message = signed(vector);
            let signature = hex(vector.authentication.signature);
            assert!(key.verify(&message, &signature), "{}", vector.section);
            for index in [signature.len() / 2, signature.len() - 1] {
                assert!(
                    !key.verify(&message, &flipped(&signature, index)),
                    "{} signature byte {index}",
                    vector.section
                );
            }
            // The last byte of the signature counter.
            assert!(
                !key.verify(&flipped(&message, 36), &signature),
                "{}",
                vector.section
            );
        }
    }

    #[test]
    fn the_published_assertions_with_user_verification_verify() {
        for vector in [&NONE_ES256_LONG_CREDENTIAL_ID, &PACKED_ES256, &TPM_ES256] {
            let verified = authenticate(vector)
                .unwrap_or_else(|refusal| panic!("{}: {refusal}", vector.section));
            assert_eq!(verified.sign_count, 0, "{}", vector.section);
            assert!(verified.flags.user_present() && verified.flags.user_verified());
        }
    }

    #[test]
    fn a_published_assertion_without_user_verification_is_refused() {
        for vector in [&NONE_ES256, &PACKED_RS256, &PACKED_ED25519, &FIDO_U2F_ES256] {
            assert_eq!(
                authenticate(vector),
                Err(Refusal::UserNotVerified),
                "{}",
                vector.section
            );
        }
    }

    #[test]
    fn a_published_registration_passes_every_check_before_the_user_verification_it_lacks() {
        for vector in [&NONE_ES256, &NONE_ES256_LONG_CREDENTIAL_ID] {
            let challenge_hash = hash(&hex(vector.registration.challenge));
            check_client_data(
                &hex(vector.registration.client_data_json),
                CREATE,
                &expected(&challenge_hash),
            )
            .unwrap_or_else(|refusal| panic!("{}: {refusal}", vector.section));
            let data = AuthenticatorData::parse(&registration_authenticator_data(vector))
                .expect("authenticator data");
            assert_eq!(data.rp_id_hash.to_vec(), hash(RP_ID.as_bytes()));
            assert!(data.flags.user_present(), "{}", vector.section);
            assert!(!data.flags.user_verified(), "{}", vector.section);
            assert_eq!(
                register(vector),
                Err(Refusal::UserNotVerified),
                "{}",
                vector.section
            );
        }
    }

    #[test]
    fn a_published_registration_is_refused_for_the_first_thing_it_lacks() {
        for (vector, refusal) in [
            (&NONE_ES256_CROSS_ORIGIN, Refusal::CrossOrigin),
            (&NONE_ES256_TOP_ORIGIN, Refusal::CrossOrigin),
            (&PACKED_ES384, Refusal::UserNotVerified),
            (&PACKED_ED25519, Refusal::UserNotVerified),
            (&PACKED_ED448, Refusal::UserNotVerified),
            (&FIDO_U2F_ES256, Refusal::UserNotVerified),
            (
                &PACKED_ES512,
                Refusal::Key(CoseError::UnsupportedAlgorithm(-36)),
            ),
            (&PACKED_SELF_ES256, Refusal::UnsupportedAttestation),
            (&PACKED_ES256, Refusal::UnsupportedAttestation),
            (&PACKED_RS256, Refusal::UnsupportedAttestation),
            (&TPM_ES256, Refusal::UnsupportedAttestation),
        ] {
            assert_eq!(register(vector), Err(refusal), "{}", vector.section);
        }
    }

    #[test]
    fn an_assertion_is_refused_for_another_type_challenge_origin_or_rp_id() {
        let vector = &PACKED_ES256;
        let key = key(vector);
        let client_data_json = hex(vector.authentication.client_data_json);
        let authenticator_data = hex(vector.authentication.authenticator_data);
        let signature = hex(vector.authentication.signature);
        let challenge_hash = hash(&hex(vector.authentication.challenge));
        let verify = |client_data_json: &[u8], expected: Expected<'_>| {
            verify_assertion(
                client_data_json,
                &authenticator_data,
                &signature,
                &key,
                &expected,
            )
        };
        assert!(verify(&client_data_json, expected(&challenge_hash)).is_ok());

        // A registration's client data is not an authentication's.
        assert_eq!(
            verify(
                &hex(vector.registration.client_data_json),
                expected(&challenge_hash)
            ),
            Err(Refusal::WrongType)
        );
        // Another ceremony's challenge, and a challenge that is not base64url.
        let registration_challenge = hash(&hex(vector.registration.challenge));
        assert_eq!(
            verify(&client_data_json, expected(&registration_challenge)),
            Err(Refusal::WrongChallenge)
        );
        assert_eq!(
            verify(
                br#"{"type":"webauthn.get","challenge":"not base64url!","origin":"https://example.org"}"#,
                expected(&challenge_hash)
            ),
            Err(Refusal::WrongChallenge)
        );
        // The origin is compared exactly: scheme, host and port.
        for origin in [
            "http://example.org",
            "https://example.org:443",
            "https://example.org:8443",
            "https://www.example.org",
            "https://example.com",
            "https://example.org/",
            "https://EXAMPLE.org",
        ] {
            assert_eq!(
                verify(
                    &client_data_json,
                    Expected {
                        origin,
                        ..expected(&challenge_hash)
                    }
                ),
                Err(Refusal::WrongOrigin),
                "{origin}"
            );
        }
        for rp_id in ["example.com", "www.example.org", "org", "example.org."] {
            assert_eq!(
                verify(
                    &client_data_json,
                    Expected {
                        rp_id,
                        ..expected(&challenge_hash)
                    }
                ),
                Err(Refusal::WrongRelyingParty),
                "{rp_id}"
            );
        }
    }

    #[test]
    fn a_flipped_bit_in_the_signature_or_what_it_signs_is_refused() {
        let vector = &PACKED_ES256;
        let key = key(vector);
        let client_data_json = hex(vector.authentication.client_data_json);
        let authenticator_data = hex(vector.authentication.authenticator_data);
        let signature = hex(vector.authentication.signature);
        let challenge_hash = hash(&hex(vector.authentication.challenge));
        let expected = expected(&challenge_hash);
        // A letter of the extraData text, which keeps the client data valid JSON.
        let extra = client_data_json
            .windows(15)
            .position(|window| window == b"may be extended")
            .expect("extraData in the client data");
        for (client_data_json, authenticator_data, signature) in [
            (
                client_data_json.clone(),
                authenticator_data.clone(),
                flipped(&signature, 40),
            ),
            (
                client_data_json.clone(),
                authenticator_data.clone(),
                flipped(&signature, signature.len() - 1),
            ),
            (
                client_data_json.clone(),
                flipped(&authenticator_data, 36),
                signature.clone(),
            ),
            (
                flipped(&client_data_json, extra),
                authenticator_data.clone(),
                signature.clone(),
            ),
        ] {
            assert_eq!(
                verify_assertion(
                    &client_data_json,
                    &authenticator_data,
                    &signature,
                    &key,
                    &expected
                ),
                Err(Refusal::BadSignature)
            );
        }
    }

    /// Authenticator data for `example.org` with `flags` and `rest` after the header.
    fn authenticator_data_with(flags: u8, rest: &[u8]) -> Vec<u8> {
        let mut data = hash(RP_ID.as_bytes());
        data.push(flags);
        data.extend([0, 0, 0, 0]);
        data.extend(rest);
        data
    }

    /// Attested credential data with a zero AAGUID, `credential_id` and `public_key`.
    fn attested(declared_length: u16, credential_id: &[u8], public_key: &[u8]) -> Vec<u8> {
        let mut data = vec![0; AAGUID_BYTES];
        data.extend(declared_length.to_be_bytes());
        data.extend(credential_id);
        data.extend(public_key);
        data
    }

    #[test]
    fn malformed_authenticator_data_is_refused() {
        let es256_key = registered(&NONE_ES256).public_key;
        let present_and_verified = 0x05;
        let at = 0x40;
        let ed = 0x80;
        for (data, refusal) in [
            (
                authenticator_data_with(present_and_verified, &[])[..36].to_vec(),
                Refusal::AuthenticatorData("shorter than 37 bytes"),
            ),
            (
                authenticator_data_with(present_and_verified, &[0]),
                Refusal::AuthenticatorData("bytes follow the authenticator data"),
            ),
            (
                authenticator_data_with(present_and_verified | at, &[0; 17]),
                Refusal::AuthenticatorData("the attested credential data is cut short"),
            ),
            (
                authenticator_data_with(
                    present_and_verified | at,
                    &attested(1024, &[7; 1024], &es256_key),
                ),
                Refusal::CredentialIdTooLong,
            ),
            (
                authenticator_data_with(present_and_verified | at, &attested(0, &[], &es256_key)),
                Refusal::AuthenticatorData("the credential id is empty"),
            ),
            (
                // The credential id takes the key's first byte, and what is left starts with an integer.
                authenticator_data_with(
                    present_and_verified | at,
                    &attested(33, &[7; 32], &es256_key),
                ),
                Refusal::Key(CoseError::Malformed("not a map")),
            ),
            (
                authenticator_data_with(present_and_verified | at, &attested(2, &[7; 2], &[0xa1])),
                Refusal::Cbor(CborError::Truncated),
            ),
            (
                authenticator_data_with(present_and_verified | ed, &[0xff]),
                Refusal::Cbor(CborError::Malformed("a break outside an indefinite length")),
            ),
            (
                authenticator_data_with(present_and_verified | ed, &[0x80]),
                Refusal::AuthenticatorData("the extensions are not a map"),
            ),
            (
                authenticator_data_with(present_and_verified | ed, &[0xa0, 0x00]),
                Refusal::AuthenticatorData("bytes follow the authenticator data"),
            ),
        ] {
            assert_eq!(AuthenticatorData::parse(&data), Err(refusal));
        }
        // Extension outputs after the credential are read past, and so is an empty map on its own.
        let mut with_extensions = attested(2, &[7; 2], &es256_key);
        with_extensions.extend([0xa1, 0x63, b'f', b'o', b'o', 0xf5]);
        let parsed = AuthenticatorData::parse(&authenticator_data_with(
            present_and_verified | at | ed,
            &with_extensions,
        ))
        .expect("authenticator data with extensions");
        assert_eq!(
            parsed.attested_credential.expect("a credential").public_key,
            es256_key
        );
        assert!(
            AuthenticatorData::parse(&authenticator_data_with(present_and_verified | ed, &[0xa0]))
                .is_ok()
        );
    }

    #[test]
    fn malformed_ceremony_data_is_refused() {
        let vector = &NONE_ES256_LONG_CREDENTIAL_ID;
        let challenge_hash = hash(&hex(vector.registration.challenge));
        let client_data_json = hex(vector.registration.client_data_json);
        let object = hex(vector.registration.attestation_object);
        let register = |client_data_json: &[u8], object: &[u8]| {
            verify_registration(client_data_json, object, &expected(&challenge_hash))
        };
        let mut longer = object.clone();
        longer.push(0);
        for (client_data_json, object, refusal) in [
            (
                client_data_json.clone(),
                object[..object.len() - 1].to_vec(),
                Refusal::Cbor(CborError::Truncated),
            ),
            (
                client_data_json.clone(),
                longer,
                Refusal::Cbor(CborError::TrailingBytes),
            ),
            (
                client_data_json.clone(),
                vec![0x80],
                Refusal::AttestationObject("no format"),
            ),
            (b"not json".to_vec(), object.clone(), Refusal::ClientData),
            (
                vec![b' '; MAX_CLIENT_DATA_BYTES + 1],
                object.clone(),
                Refusal::TooLarge("the client data"),
            ),
        ] {
            assert_eq!(register(&client_data_json, &object), Err(refusal));
        }
        // A byte order mark before the client data is stripped, as a UTF-8 decode does.
        let mut marked = BYTE_ORDER_MARK.to_vec();
        marked.extend(&client_data_json);
        assert_eq!(register(&marked, &object), Err(Refusal::UserNotVerified));

        // An assertion's authenticator data has no attested credential data.
        let key = key(vector);
        let challenge_hash = hash(&hex(vector.authentication.challenge));
        assert_eq!(
            verify_assertion(
                &hex(vector.authentication.client_data_json),
                &registration_authenticator_data(vector),
                &hex(vector.authentication.signature),
                &key,
                &expected(&challenge_hash),
            ),
            Err(Refusal::AuthenticatorData(
                "attested credential data in an assertion"
            ))
        );
        assert_eq!(
            verify_assertion(
                &hex(vector.authentication.client_data_json),
                &hex(vector.authentication.authenticator_data),
                &[0; MAX_SIGNATURE_BYTES + 1],
                &key,
                &expected(&challenge_hash),
            ),
            Err(Refusal::TooLarge("the signature"))
        );
    }

    #[test]
    fn the_challenge_is_read_from_the_client_data() {
        for vector in ALL {
            assert_eq!(
                challenge(&hex(vector.registration.client_data_json)),
                Ok(hex(vector.registration.challenge)),
                "{}",
                vector.section
            );
            assert_eq!(
                challenge(&hex(vector.authentication.client_data_json)),
                Ok(hex(vector.authentication.challenge)),
                "{}",
                vector.section
            );
        }
        assert_eq!(challenge(b"{}"), Err(Refusal::ClientData));
        assert_eq!(
            challenge(br#"{"type":"webauthn.get","challenge":"*","origin":"https://example.org"}"#),
            Err(Refusal::WrongChallenge)
        );
    }

    #[test]
    fn the_counter_suggests_a_clone_only_when_it_does_not_go_up() {
        for (stored, received, clone) in [
            (0, 0, false),
            (0, 1, false),
            (5, 6, false),
            (5, 5, true),
            (5, 4, true),
            (1, 0, true),
            (u32::MAX, u32::MAX, true),
        ] {
            assert_eq!(
                counter_suggests_clone(stored, received),
                clone,
                "{stored} {received}"
            );
        }
    }
}
