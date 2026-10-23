//! Secrets kept recoverable in the database but never in plain text: a trunk's password, an
//! authenticator app's secret.
//!
//! A value is sealed with AES-256-GCM under the master key, with the table, the column and the row it
//! is stored in as additional data, so a sealed value copied to another row or column does not open.
//! The sealed form is one byte string:
//!
//! ```text
//! version (1) | key id (4) | nonce (12) | ciphertext | tag (16)
//! ```
//!
//! The key id is the first four bytes of the key's SHA-256. It tells a value sealed under another key
//! apart from a tampered one, and says nothing usable about the key. Every seal takes a fresh random
//! nonce. The key comes from the file `init-secrets` generates (`master_key_file`); without that file
//! nothing sealed can be opened again.

use std::fmt;

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::digest;

use crate::password::{fill_random, to_hex};

/// The length of a master key in bytes.
pub const KEY_LEN: usize = 32;
/// The length of a key id in bytes.
pub const KEY_ID_LEN: usize = 4;
/// The format version this release writes and opens.
pub const VERSION: u8 = 1;
/// Where the key id ends and the nonce begins.
const KEY_ID_END: usize = 1 + KEY_ID_LEN;
/// Where the nonce ends and the ciphertext begins.
const HEADER_LEN: usize = KEY_ID_END + NONCE_LEN;

/// Why a value could not be sealed or opened. None of these carries key material or plaintext.
#[derive(Debug, thiserror::Error)]
pub enum SealError {
    /// Sealed in a format this release does not know, such as by a newer release.
    #[error("the sealed value has format version {0}, which this release cannot open")]
    UnknownVersion(u8),
    /// Sealed under another master key than the one configured.
    #[error(
        "the value was sealed under master key {sealed}, but the configured master key is {configured}"
    )]
    DifferentKey { sealed: KeyId, configured: KeyId },
    /// The value was altered or cut short, or it belongs to another row or column.
    #[error(
        "the sealed value failed authentication: it was altered, or it belongs to another row or column"
    )]
    Authentication,
    /// The operating system's random number generator failed.
    #[error("the system random number generator failed")]
    Random,
    /// The cryptography library refused the key.
    #[error("the AES-256-GCM key could not be set up")]
    KeySetup,
    /// The value is longer than AES-GCM can seal.
    #[error("the value is too long to seal")]
    TooLong,
}

/// The first four bytes of a master key's SHA-256, written in hex.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyId([u8; KEY_ID_LEN]);

impl KeyId {
    /// The id as it is stored at the start of a sealed value.
    pub fn as_bytes(&self) -> &[u8; KEY_ID_LEN] {
        &self.0
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&to_hex(&self.0))
    }
}

/// The key every secret in the database is sealed under. Its `Debug` shows the key id only.
pub struct MasterKey {
    bytes: [u8; KEY_LEN],
    id: KeyId,
}

impl MasterKey {
    /// A master key from its 32 bytes.
    pub fn new(bytes: [u8; KEY_LEN]) -> Self {
        let digest = digest::digest(&digest::SHA256, &bytes);
        let mut id = [0; KEY_ID_LEN];
        id.copy_from_slice(&digest.as_ref()[..KEY_ID_LEN]);
        Self {
            bytes,
            id: KeyId(id),
        }
    }

    /// A master key from exactly 64 hexadecimal characters, as its file holds it; `None` for
    /// anything else.
    pub fn from_hex(text: &str) -> Option<Self> {
        // Checked character by character first: parsing a pair alone would also take "+f".
        if text.len() != 2 * KEY_LEN || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        crate::password::from_hex(text)?
            .try_into()
            .ok()
            .map(Self::new)
    }

    /// The key id sealed values carry.
    pub fn id(&self) -> KeyId {
        self.id
    }

    /// The key's own bytes, for deriving a key of another purpose from it (see
    /// [`crate::cluster_hop::HopKey::derive`]). Crate-private: nothing outside derives from it.
    pub(crate) fn bytes(&self) -> &[u8; KEY_LEN] {
        &self.bytes
    }

    fn cipher(&self) -> Result<LessSafeKey, SealError> {
        UnboundKey::new(&AES_256_GCM, &self.bytes)
            .map(LessSafeKey::new)
            .map_err(|_| SealError::KeySetup)
    }
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MasterKey")
            .field("id", &format_args!("{}", self.id))
            .finish_non_exhaustive()
    }
}

/// What a sealed value is and where it is stored. It is bound to the value as additional data, so
/// the value opens only in the same table, column and row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Context<'a> {
    table: &'static str,
    column: &'static str,
    row: &'a str,
}

impl<'a> Context<'a> {
    /// The context of a value stored in `column` of `table`, in the row with the id `row`.
    pub fn new(table: &'static str, column: &'static str, row: &'a str) -> Self {
        Self { table, column, row }
    }

    /// The additional data: each part preceded by its length in bytes (eight, big-endian), so no two
    /// contexts share one.
    fn additional_data(&self) -> Vec<u8> {
        let mut data = Vec::new();
        for part in [self.table, self.column, self.row] {
            data.extend_from_slice(&(part.len() as u64).to_be_bytes());
            data.extend_from_slice(part.as_bytes());
        }
        data
    }
}

/// Seal `plaintext` under `key` for the place `context` names.
pub fn seal(
    key: &MasterKey,
    context: &Context<'_>,
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    let mut nonce = [0; NONCE_LEN];
    fill_random(&mut nonce).map_err(|_| SealError::Random)?;
    seal_with_nonce(key, nonce, &context.additional_data(), plaintext)
}

/// Open a value sealed under `key` for the place `context` names.
pub fn open(key: &MasterKey, context: &Context<'_>, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
    open_with_additional_data(key, &context.additional_data(), sealed)
}

/// Seal with a given nonce and additional data. Private: [`seal`] is the only caller outside the
/// tests, and it always passes a fresh random nonce.
fn seal_with_nonce(
    key: &MasterKey,
    nonce: [u8; NONCE_LEN],
    additional_data: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, SealError> {
    let mut sealed = Vec::with_capacity(HEADER_LEN + plaintext.len() + AES_256_GCM.tag_len());
    sealed.push(VERSION);
    sealed.extend_from_slice(key.id.as_bytes());
    sealed.extend_from_slice(&nonce);
    sealed.extend_from_slice(plaintext);
    let tag = key
        .cipher()?
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(additional_data),
            &mut sealed[HEADER_LEN..],
        )
        .map_err(|_| SealError::TooLong)?;
    sealed.extend_from_slice(tag.as_ref());
    Ok(sealed)
}

/// Open with given additional data: the version first, then the key id, then authentication.
fn open_with_additional_data(
    key: &MasterKey,
    additional_data: &[u8],
    sealed: &[u8],
) -> Result<Vec<u8>, SealError> {
    let Some(&version) = sealed.first() else {
        return Err(SealError::Authentication);
    };
    if version != VERSION {
        return Err(SealError::UnknownVersion(version));
    }
    let sealed_id: [u8; KEY_ID_LEN] = sealed
        .get(1..KEY_ID_END)
        .and_then(|id| id.try_into().ok())
        .ok_or(SealError::Authentication)?;
    if sealed_id != key.id.0 {
        return Err(SealError::DifferentKey {
            sealed: KeyId(sealed_id),
            configured: key.id,
        });
    }
    let nonce: [u8; NONCE_LEN] = sealed
        .get(KEY_ID_END..HEADER_LEN)
        .and_then(|nonce| nonce.try_into().ok())
        .ok_or(SealError::Authentication)?;
    let mut buffer = sealed
        .get(HEADER_LEN..)
        .ok_or(SealError::Authentication)?
        .to_vec();
    let plaintext_length = key
        .cipher()?
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(additional_data),
            &mut buffer,
        )
        .map_err(|_| SealError::Authentication)?
        .len();
    buffer.truncate(plaintext_length);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::from_hex;

    fn bytes(hex: &str) -> Vec<u8> {
        from_hex(hex).expect("hex")
    }

    fn key(hex: &str) -> MasterKey {
        MasterKey::new(bytes(hex).try_into().expect("a 32-byte key"))
    }

    /// One AES-256-GCM known answer, every field in hex as its source prints it.
    struct Vector {
        key: &'static str,
        nonce: &'static str,
        additional_data: &'static str,
        plaintext: &'static str,
        ciphertext: &'static str,
        tag: &'static str,
    }

    /// The sealed value must be the header followed by exactly the published ciphertext and tag, and
    /// the published ciphertext and tag must open to the published plaintext.
    fn check(vector: &Vector) {
        let key = key(vector.key);
        let nonce: [u8; NONCE_LEN] = bytes(vector.nonce).try_into().expect("a 96-bit nonce");
        let additional_data = bytes(vector.additional_data);
        let sealed =
            seal_with_nonce(&key, nonce, &additional_data, &bytes(vector.plaintext)).expect("seal");
        assert_eq!(sealed[0], VERSION);
        assert_eq!(&sealed[1..KEY_ID_END], key.id().as_bytes());
        assert_eq!(&sealed[KEY_ID_END..HEADER_LEN], &nonce);
        assert_eq!(
            to_hex(&sealed[HEADER_LEN..]),
            format!("{}{}", vector.ciphertext, vector.tag)
        );
        let opened = open_with_additional_data(&key, &additional_data, &sealed).expect("open");
        assert_eq!(to_hex(&opened), vector.plaintext);
    }

    /// The key of test cases 15 and 16 below.
    const SPECIFICATION_KEY: &str = concat!(
        "feffe9928665731c6d6a8f9467308308",
        "feffe9928665731c6d6a8f9467308308"
    );

    #[test]
    fn sealing_matches_the_gcm_specification_without_additional_data() {
        // McGrew and Viega, "The Galois/Counter Mode of Operation (GCM)", revised, appendix B,
        // test case 15.
        check(&Vector {
            key: SPECIFICATION_KEY,
            nonce: "cafebabefacedbaddecaf888",
            additional_data: "",
            plaintext: concat!(
                "d9313225f88406e5a55909c5aff5269a",
                "86a7a9531534f7da2e4c303d8a318a72",
                "1c3c0c95956809532fcf0e2449a6b525",
                "b16aedf5aa0de657ba637b391aafd255"
            ),
            ciphertext: concat!(
                "522dc1f099567d07f47f37a32a84427d",
                "643a8cdcbfe5c0c97598a2bd2555d1aa",
                "8cb08e48590dbb3da7b08b1056828838",
                "c5f61e6393ba7a0abcc9f662898015ad"
            ),
            tag: "b094dac5d93471bdec1a502270e3cc6c",
        });
    }

    #[test]
    fn sealing_matches_the_gcm_specification_with_additional_data() {
        // McGrew and Viega, "The Galois/Counter Mode of Operation (GCM)", revised, appendix B,
        // test case 16.
        check(&Vector {
            key: SPECIFICATION_KEY,
            nonce: "cafebabefacedbaddecaf888",
            additional_data: concat!("feedfacedeadbeeffeedfacedeadbeef", "abaddad2"),
            plaintext: concat!(
                "d9313225f88406e5a55909c5aff5269a",
                "86a7a9531534f7da2e4c303d8a318a72",
                "1c3c0c95956809532fcf0e2449a6b525",
                "b16aedf5aa0de657ba637b39"
            ),
            ciphertext: concat!(
                "522dc1f099567d07f47f37a32a84427d",
                "643a8cdcbfe5c0c97598a2bd2555d1aa",
                "8cb08e48590dbb3da7b08b1056828838",
                "c5f61e6393ba7a0abcc9f662"
            ),
            tag: "76fc6ece0f4e1768cddf8853bb2d551b",
        });
    }

    #[test]
    fn sealing_matches_the_nist_cavp_vectors_with_and_without_additional_data() {
        // NIST CAVP, gcmtestvectors.zip, gcmEncryptExtIV256.rsp: the first vector (Count = 0) of
        // [Keylen = 256] [IVlen = 96] [PTlen = 408] [AADlen = 0] [Taglen = 128].
        check(&Vector {
            key: "1fded32d5999de4a76e0f8082108823aef60417e1896cf4218a2fa90f632ec8a",
            nonce: "1f3afa4711e9474f32e70462",
            additional_data: "",
            plaintext: "06b2c75853df9aeb17befd33cea81c630b0fc53667ff45199c629c8e15dce41e530aa792f796b8138eeab2e86c7b7bee1d40b0",
            ciphertext: "91fbd061ddc5a7fcc9513fcdfdc9c3a7c5d4d64cedf6a9c24ab8a77c36eefbf1c5dc00bc50121b96456c8cd8b6ff1f8b3e480f",
            tag: "30096d340f3d5c42d82a6f475def23eb",
        });
        // The same file, the first vector of
        // [Keylen = 256] [IVlen = 96] [PTlen = 408] [AADlen = 160] [Taglen = 128].
        check(&Vector {
            key: "24501ad384e473963d476edcfe08205237acfd49b5b8f33857f8114e863fec7f",
            nonce: "9ff18563b978ec281b3f2794",
            additional_data: "adb5ec720ccf9898500028bf34afccbcaca126ef",
            plaintext: "27f348f9cdc0c5bd5e66b1ccb63ad920ff2219d14e8d631b3872265cf117ee86757accb158bd9abb3868fdc0d0b074b5f01b2c",
            ciphertext: "eb7cb754c824e8d96f7c6d9b76c7d26fb874ffbf1d65c6f64a698d839b0b06145dae82057ad55994cf59ad7f67c0fa5e85fab8",
            tag: "bc95c532fecc594c36d1550286a7a3f0",
        });
    }

    #[test]
    fn the_key_id_is_the_start_of_the_keys_sha_256_and_debug_shows_nothing_else() {
        let key = key(SPECIFICATION_KEY);
        // SHA-256 over the key's 32 bytes begins 7f70dfd8, computed with Python's hashlib, an
        // implementation independent of the one used here.
        assert_eq!(key.id().to_string(), "7f70dfd8");
        let debug = format!("{key:?}");
        assert!(debug.contains("7f70dfd8"), "{debug}");
        assert!(!debug.contains("feffe992"), "{debug}");
        assert!(!debug.contains("254"), "the key's bytes leak into {debug}");
    }

    #[test]
    fn a_key_file_holds_exactly_64_hexadecimal_characters() {
        let parsed = MasterKey::from_hex(SPECIFICATION_KEY).expect("a key");
        assert_eq!(parsed.id(), key(SPECIFICATION_KEY).id());
        assert_eq!(
            MasterKey::from_hex(&SPECIFICATION_KEY.to_uppercase()).map(|key| key.id()),
            Some(parsed.id())
        );
        for malformed in [
            String::new(),
            SPECIFICATION_KEY[..63].to_owned(),
            format!("{SPECIFICATION_KEY}00"),
            format!(" {}", &SPECIFICATION_KEY[1..]),
            "+f".repeat(32),
            "zz".repeat(32),
            "é".repeat(32),
        ] {
            assert!(MasterKey::from_hex(&malformed).is_none(), "{malformed:?}");
        }
    }

    const ROW: &str = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";
    const OTHER_ROW: &str = "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d";
    const PLAINTEXT: &[u8] = b"correct horse battery staple";

    #[test]
    fn a_sealed_value_opens_in_its_own_place() {
        let key = key(SPECIFICATION_KEY);
        let context = Context::new("trunks", "password", ROW);
        let sealed = seal(&key, &context, PLAINTEXT).expect("seal");
        assert_eq!(sealed.len(), HEADER_LEN + PLAINTEXT.len() + 16);
        assert_eq!(open(&key, &context, &sealed).expect("open"), PLAINTEXT);
        let empty = seal(&key, &context, b"").expect("seal nothing");
        assert_eq!(open(&key, &context, &empty).expect("open nothing"), b"");
    }

    #[test]
    fn two_seals_of_the_same_plaintext_differ() {
        let key = key(SPECIFICATION_KEY);
        let context = Context::new("trunks", "password", ROW);
        let first = seal(&key, &context, PLAINTEXT).expect("seal");
        let second = seal(&key, &context, PLAINTEXT).expect("seal");
        assert_ne!(first, second);
        assert_ne!(
            first[KEY_ID_END..HEADER_LEN],
            second[KEY_ID_END..HEADER_LEN]
        );
        assert_eq!(open(&key, &context, &first).expect("open"), PLAINTEXT);
        assert_eq!(open(&key, &context, &second).expect("open"), PLAINTEXT);
    }

    #[test]
    fn a_flipped_bit_anywhere_fails_to_open() {
        let key = key(SPECIFICATION_KEY);
        let context = Context::new("trunks", "password", ROW);
        let sealed = seal(&key, &context, PLAINTEXT).expect("seal");
        for index in 0..sealed.len() {
            for bit in 0..8 {
                let mut altered = sealed.clone();
                altered[index] ^= 1 << bit;
                let error = open(&key, &context, &altered).expect_err("an altered value opened");
                match index {
                    0 => assert!(matches!(error, SealError::UnknownVersion(_)), "{error}"),
                    1..KEY_ID_END => {
                        assert!(matches!(error, SealError::DifferentKey { .. }), "{error}");
                    }
                    _ => assert!(matches!(error, SealError::Authentication), "{error}"),
                }
            }
        }
        for length in 0..sealed.len() {
            assert!(
                open(&key, &context, &sealed[..length]).is_err(),
                "cut to {length} bytes"
            );
        }
    }

    #[test]
    fn a_value_sealed_by_an_unknown_version_is_named_as_such() {
        let key = key(SPECIFICATION_KEY);
        let context = Context::new("trunks", "password", ROW);
        let mut sealed = seal(&key, &context, PLAINTEXT).expect("seal");
        sealed[0] = 2;
        assert!(matches!(
            open(&key, &context, &sealed),
            Err(SealError::UnknownVersion(2))
        ));
    }

    #[test]
    fn a_sealed_value_does_not_open_in_another_row_column_or_table() {
        let key = key(SPECIFICATION_KEY);
        let sealed = seal(&key, &Context::new("trunks", "password", ROW), PLAINTEXT).expect("seal");
        for elsewhere in [
            Context::new("trunks", "password", OTHER_ROW),
            Context::new("trunks", "username", ROW),
            Context::new("users", "password", ROW),
        ] {
            assert!(
                matches!(
                    open(&key, &elsewhere, &sealed),
                    Err(SealError::Authentication)
                ),
                "{elsewhere:?}"
            );
        }
    }

    #[test]
    fn a_value_sealed_under_another_key_names_both_keys() {
        let first = key(SPECIFICATION_KEY);
        let second = key("1fded32d5999de4a76e0f8082108823aef60417e1896cf4218a2fa90f632ec8a");
        let context = Context::new("trunks", "password", ROW);
        let sealed = seal(&first, &context, PLAINTEXT).expect("seal");
        match open(&second, &context, &sealed) {
            Err(error @ SealError::DifferentKey { sealed, configured }) => {
                assert_eq!(sealed, first.id());
                assert_eq!(configured, second.id());
                let message = error.to_string();
                assert!(message.contains(&first.id().to_string()), "{message}");
                assert!(message.contains(&second.id().to_string()), "{message}");
            }
            other => panic!("expected the key mismatch, got {other:?}"),
        }
    }

    #[test]
    fn contexts_that_differ_only_in_where_a_part_ends_are_distinct() {
        assert_ne!(
            Context::new("trunks", "password", ROW).additional_data(),
            Context::new("trunk", "spassword", ROW).additional_data()
        );
        assert_ne!(
            Context::new("a", "bc", "d").additional_data(),
            Context::new("ab", "c", "d").additional_data()
        );
        assert_ne!(
            Context::new("a", "b", "").additional_data(),
            Context::new("a", "", "b").additional_data()
        );
    }
}
