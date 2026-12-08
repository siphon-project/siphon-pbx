//! Whose wallet signed an Arnacon request, and who owns an Arnacon name: the arithmetic, with no I/O and no
//! clock. The chain lookup that uses it is `arnacon_chain`.
//!
//! An Arnacon app signs `x-data` (`<uuid>:<timestamp>`) with the wallet that owns its identity, as an
//! Ethereum `personal_sign` (EIP-191 version `0x45`): the signature is over
//! `keccak256("\x19Ethereum Signed Message:\n" + <byte length in decimal> + x-data)`. The signer is recovered
//! from the signature (secp256k1 public-key recovery), and its address is the last 20 bytes of the keccak-256
//! of the uncompressed public key. That address must own the identity: for a name, the Arnacon NameWrapper's
//! `ownerOf(uint256(namehash(name)))` (EIP-137 namehash).
//!
//! **What is accepted is what Arnacon's own server accepts** (ethers v5 `verifyMessage`, whose
//! `splitSignature` reads the bytes):
//!
//! * 65 bytes, `r || s || v`, with `v` 27 or 28, or the bare recovery id 0 or 1; or 64 bytes, the EIP-2098
//!   compact form, with the recovery parity in the top bit of `s`;
//! * hex, with or without a `0x` prefix, and with the doubled `0x0x` an Android client of theirs writes;
//! * a high `s` (above half the curve order). ethers v5 does not refuse one, and recovery is well defined for
//!   it. The only thing low-`s` buys is that one signer cannot produce a second valid signature over the same
//!   bytes, and nothing here keys on the signature: siphon-sip refuses a repeated `x-data` by its UUID.

use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use sha3::{Digest, Keccak256};

/// The prefix of an EIP-191 `personal_sign` message, before the decimal length of the message in bytes.
const PERSONAL_SIGN_PREFIX: &[u8] = b"\x19Ethereum Signed Message:\n";

/// The ABI selector of `ownerOf(uint256)`: the first four bytes of its signature's keccak-256 (ERC-721).
pub const OWNER_OF_SELECTOR: [u8; 4] = [0x63, 0x52, 0x21, 0x1e];

/// The keccak-256 of `data`, as Ethereum uses it (the original Keccak padding, not SHA3-256's).
pub fn keccak256(data: &[u8]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update(data);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&hasher.finalize());
    hash
}

/// A 20-byte Ethereum address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Address(pub [u8; 20]);

impl Address {
    /// The zero address: what a NameWrapper answers for a name it does not hold.
    pub const ZERO: Address = Address([0u8; 20]);

    /// Lower-case hex with a `0x` prefix.
    pub fn to_hex(&self) -> String {
        format!("0x{}", hex(&self.0))
    }

    /// An address written as 40 hex digits, with or without `0x`, in any case (the EIP-55 checksum's mixed case
    /// is read, not checked).
    pub fn parse(text: &str) -> Option<Address> {
        let digits = text.trim();
        let digits = digits.strip_prefix("0x").unwrap_or(digits);
        let bytes = unhex(digits)?;
        <[u8; 20]>::try_from(bytes.as_slice()).ok().map(Address)
    }
}

/// Why a signature could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    #[error("the signature is not hex")]
    NotHex,
    #[error("the signature is {0} bytes; 65 (r, s, v) or 64 (EIP-2098 compact) are accepted")]
    Length(usize),
    #[error("the signature's v is {0}; 27, 28, 0 or 1 are accepted")]
    RecoveryByte(u8),
    #[error("the signature's r or s is not a valid scalar")]
    Scalars,
    #[error("no public key recovers from the signature")]
    Unrecoverable,
}

/// A signature as read: `r`, `s` (with the compact form's parity bit cleared) and the y parity of `R`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoverableSignature {
    pub r: [u8; 32],
    pub s: [u8; 32],
    pub y_odd: bool,
}

/// Read an `x-sign` value.
pub fn parse_signature(text: &str) -> Result<RecoverableSignature, SignatureError> {
    let mut digits = text.trim();
    // At most two prefixes: the doubled "0x0x" is the Android client's, and nothing writes more.
    for _ in 0..2 {
        if let Some(rest) = digits.strip_prefix("0x") {
            digits = rest;
        }
    }
    let bytes = unhex(digits).ok_or(SignatureError::NotHex)?;
    let mut r = [0u8; 32];
    let mut s = [0u8; 32];
    match bytes.len() {
        65 => {
            r.copy_from_slice(&bytes[..32]);
            s.copy_from_slice(&bytes[32..64]);
            let y_odd = match bytes[64] {
                27 | 0 => false,
                28 | 1 => true,
                other => return Err(SignatureError::RecoveryByte(other)),
            };
            Ok(RecoverableSignature { r, s, y_odd })
        }
        64 => {
            r.copy_from_slice(&bytes[..32]);
            s.copy_from_slice(&bytes[32..]);
            let y_odd = s[0] & 0x80 != 0;
            s[0] &= 0x7f;
            Ok(RecoverableSignature { r, s, y_odd })
        }
        other => Err(SignatureError::Length(other)),
    }
}

/// The EIP-191 `personal_sign` hash of `message`: its length is counted in bytes, not characters.
pub fn personal_sign_hash(message: &[u8]) -> [u8; 32] {
    let mut hasher = Keccak256::new();
    hasher.update(PERSONAL_SIGN_PREFIX);
    hasher.update(message.len().to_string().as_bytes());
    hasher.update(message);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&hasher.finalize());
    hash
}

/// The address whose key made `signature` over the 32-byte `hash`.
pub fn recover_address(
    hash: &[u8; 32],
    signature: &RecoverableSignature,
) -> Result<Address, SignatureError> {
    let scalars =
        Signature::from_scalars(signature.r, signature.s).map_err(|_| SignatureError::Scalars)?;
    let key =
        VerifyingKey::recover_from_prehash(hash, &scalars, RecoveryId::new(signature.y_odd, false))
            .map_err(|_| SignatureError::Unrecoverable)?;
    Ok(address_of(&key))
}

/// The address of a public key: the last 20 bytes of the keccak-256 of its uncompressed point, without the
/// SEC1 `0x04` tag.
pub fn address_of(key: &VerifyingKey) -> Address {
    let point = key.to_sec1_point(false);
    let hash = keccak256(&point.as_bytes()[1..]);
    let mut address = [0u8; 20];
    address.copy_from_slice(&hash[12..]);
    Address(address)
}

/// The signer of an Arnacon request: the address whose wallet signed `x_data` as a `personal_sign`.
pub fn signer_of(x_sign: &str, x_data: &str) -> Result<Address, SignatureError> {
    let signature = parse_signature(x_sign)?;
    recover_address(&personal_sign_hash(x_data.as_bytes()), &signature)
}

/// `message` signed by `key` as an Ethereum `personal_sign`, as ethers' `signMessage` and eth-account's
/// `sign_message` write it: `0x`, then `r || s || v` in hex with `v` 27 or 28. The signature is RFC 6979
/// deterministic with a low `s`, as both of theirs are, so the same key and message give the same bytes.
pub fn personal_sign(key: &k256::ecdsa::SigningKey, message: &str) -> String {
    let (signature, recovery) =
        key.sign_prehash_recoverable(&personal_sign_hash(message.as_bytes()));
    let mut bytes = signature.to_bytes().to_vec();
    bytes.push(27 + u8::from(recovery.is_y_odd()));
    format!("0x{}", hex(&bytes))
}

/// The EIP-137 namehash of `name`, a dot-separated name already in its normalised (lower-case) form. The
/// empty name hashes to 32 zero bytes.
pub fn namehash(name: &str) -> [u8; 32] {
    let mut node = [0u8; 32];
    if name.is_empty() {
        return node;
    }
    for label in name.rsplit('.') {
        let mut joined = [0u8; 64];
        joined[..32].copy_from_slice(&node);
        joined[32..].copy_from_slice(&keccak256(label.as_bytes()));
        node = keccak256(&joined);
    }
    node
}

/// The `eth_call` data that asks a NameWrapper who owns `name`: `ownerOf(uint256(namehash(name)))`.
pub fn owner_of_call(name: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(36);
    data.extend_from_slice(&OWNER_OF_SELECTOR);
    data.extend_from_slice(&namehash(name));
    data
}

/// The address an `eth_call` returned as one ABI word: 32 bytes, the first 12 zero. Anything else is not an
/// address and `None`.
pub fn address_word(word: &[u8]) -> Option<Address> {
    if word.len() != 32 || word[..12].iter().any(|byte| *byte != 0) {
        return None;
    }
    let mut address = [0u8; 20];
    address.copy_from_slice(&word[12..]);
    Some(Address(address))
}

/// Lower-case hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}

/// The bytes of an even number of hex digits, in either case; `None` for anything else.
pub fn unhex(digits: &str) -> Option<Vec<u8>> {
    let (pairs, odd) = digits.as_bytes().as_chunks::<2>();
    if !odd.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|[high, low]| Some(nibble(*high)? << 4 | nibble(*low)?))
        .collect()
}

fn nibble(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        b'A'..=b'F' => Some(digit - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::SigningKey;

    fn bytes32(text: &str) -> [u8; 32] {
        let bytes = unhex(text.trim_start_matches("0x")).expect("hex");
        <[u8; 32]>::try_from(bytes.as_slice()).expect("32 bytes")
    }

    /// go-ethereum `core/types/hashes.go`, `EmptyCodeHash = crypto.Keccak256Hash(nil)`:
    /// <https://github.com/ethereum/go-ethereum/blob/master/core/types/hashes.go>.
    #[test]
    fn keccak_of_nothing_is_go_ethereums_empty_code_hash() {
        assert_eq!(
            hex(&keccak256(b"")),
            "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"
        );
    }

    /// ERC-721 states its ERC-165 interface identifier as `0x80ac58cd`, which is by definition the XOR of the
    /// selectors of its nine functions: <https://github.com/ethereum/ERCs/blob/master/ERCS/erc-721.md>. That
    /// checks the keccak and the selector rule against the spec, `ownerOf(uint256)` among them, rather than
    /// against a selector copied from somewhere.
    #[test]
    fn erc_721s_interface_id_is_the_xor_of_its_selectors_and_owner_of_is_among_them() {
        let functions = [
            "balanceOf(address)",
            "ownerOf(uint256)",
            "safeTransferFrom(address,address,uint256,bytes)",
            "safeTransferFrom(address,address,uint256)",
            "transferFrom(address,address,uint256)",
            "approve(address,uint256)",
            "setApprovalForAll(address,bool)",
            "getApproved(uint256)",
            "isApprovedForAll(address,address)",
        ];
        let mut interface = [0u8; 4];
        for function in functions {
            let hash = keccak256(function.as_bytes());
            for (byte, selector_byte) in interface.iter_mut().zip(&hash[..4]) {
                *byte ^= selector_byte;
            }
        }
        assert_eq!(interface, [0x80, 0xac, 0x58, 0xcd]);
        assert_eq!(keccak256(b"ownerOf(uint256)")[..4], OWNER_OF_SELECTOR);
    }

    /// EIP-137 section "Namehash algorithm", its three stated values:
    /// <https://github.com/ethereum/EIPs/blob/master/EIPS/eip-137.md>.
    #[test]
    fn namehash_matches_eip_137() {
        assert_eq!(namehash(""), [0u8; 32]);
        assert_eq!(
            hex(&namehash("eth")),
            "93cdeb708b7545dc668eb9280176169d1c33cfd8ed6f04690a0bcc88a93fc4ae"
        );
        assert_eq!(
            hex(&namehash("foo.eth")),
            "de9b09fd7c5f901e23a3f19fecc54828e9c848539801e86591bd9801b019f84f"
        );
    }

    /// eth-account's `sign_message` and `recover_message` doctests (`eth_account/account.py`, run in its CI):
    /// key `0xb25c..b364`, message "I♥SF" (6 bytes, 4 characters), hash `0x1476..f750`, signature `0xe6ca..1c`,
    /// signer `0x5ce9..B12E`. <https://github.com/ethereum/eth-account/blob/main/eth_account/account.py>.
    const ETH_ACCOUNT_KEY: &str =
        "b25c7db31feed9122727bf0939dc769a96564b2de4c4726d035b36ecf1e5b364";
    const ETH_ACCOUNT_MESSAGE: &str = "I♥SF";
    const ETH_ACCOUNT_HASH: &str =
        "1476abb745d423bf09273f1afd887d951181d25adc66c4834a70491911b7f750";
    const ETH_ACCOUNT_SIGNATURE: &str = "0xe6ca9bba58c88611fad66a6ce8f996908195593807c4b38bd528d2cff09d4eb33e5bfbbf4d3e39b1a2fd816a7680c19ebebaf3a141b239934ad43cb33fcec8ce1c";
    const ETH_ACCOUNT_SIGNER: &str = "0x5ce9454909639D2D17A3F753ce7d93fa0b9aB12E";

    #[test]
    fn the_personal_sign_hash_counts_bytes_not_characters() {
        assert_eq!(ETH_ACCOUNT_MESSAGE.chars().count(), 4);
        assert_eq!(
            hex(&personal_sign_hash(ETH_ACCOUNT_MESSAGE.as_bytes())),
            ETH_ACCOUNT_HASH
        );
    }

    #[test]
    fn the_signer_of_eth_accounts_vector_is_its_stated_address() {
        let signer = signer_of(ETH_ACCOUNT_SIGNATURE, ETH_ACCOUNT_MESSAGE).expect("recovers");
        assert_eq!(Some(signer), Address::parse(ETH_ACCOUNT_SIGNER));
        // The same key, derived rather than recovered, is the same address: the derivation is what
        // `address_of` does for the EIP-2098 vectors below, whose page states no address.
        let key = SigningKey::from_slice(&bytes32(ETH_ACCOUNT_KEY)).expect("a key");
        assert_eq!(address_of(key.verifying_key()), signer);
    }

    /// Signing is the same vector the other way round: eth-account's key over "I♥SF" gives exactly its
    /// stated signature, byte for byte, because both sides sign deterministically (RFC 6979, low `s`).
    #[test]
    fn signing_eth_accounts_message_with_its_key_gives_its_stated_signature() {
        let key = SigningKey::from_slice(&bytes32(ETH_ACCOUNT_KEY)).expect("a key");
        assert_eq!(
            personal_sign(&key, ETH_ACCOUNT_MESSAGE),
            ETH_ACCOUNT_SIGNATURE
        );
        // The control: another message is another signature, which still recovers to the key.
        let other = personal_sign(&key, "I♥SF!");
        assert_ne!(other, ETH_ACCOUNT_SIGNATURE);
        assert_eq!(
            signer_of(&other, "I♥SF!").ok(),
            Address::parse(ETH_ACCOUNT_SIGNER)
        );
    }

    #[test]
    fn v_may_be_the_bare_recovery_id_and_the_prefix_doubled_or_absent() {
        let digits = ETH_ACCOUNT_SIGNATURE.trim_start_matches("0x");
        let expected = Address::parse(ETH_ACCOUNT_SIGNER);
        let bare_recovery_id = format!("{}01", &digits[..128]);
        for written in [
            digits.to_owned(),
            format!("0x0x{digits}"),
            digits.to_ascii_uppercase(),
            bare_recovery_id,
        ] {
            assert_eq!(
                signer_of(&written, ETH_ACCOUNT_MESSAGE).ok(),
                expected,
                "{written}"
            );
        }
    }

    /// A high `s` is accepted, as ethers v5 accepts it: `n - s` with the parity flipped is the same signer.
    #[test]
    fn a_high_s_recovers_the_same_signer() {
        let signature = parse_signature(ETH_ACCOUNT_SIGNATURE).expect("reads");
        let low = Signature::from_scalars(signature.r, signature.s).expect("scalars");
        let negated = Signature::from_scalars(signature.r, -*low.s()).expect("scalars");
        let mut high_s = [0u8; 32];
        high_s.copy_from_slice(&negated.s().to_bytes());
        assert!(high_s[0] & 0x80 != 0, "n - s of this vector is high");
        let high = RecoverableSignature {
            r: signature.r,
            s: high_s,
            y_odd: !signature.y_odd,
        };
        assert_eq!(
            recover_address(&personal_sign_hash(ETH_ACCOUNT_MESSAGE.as_bytes()), &high).ok(),
            Address::parse(ETH_ACCOUNT_SIGNER)
        );
    }

    /// EIP-2098 "Test Cases": <https://github.com/ethereum/ERCs/blob/master/ERCS/erc-2098.md>. The page states
    /// the key, the message, `r`, `s`, `v` and the compact form, but neither the signer's address nor how the
    /// message was hashed. So: both forms must recover the same signer, and that signer must be the address of
    /// the stated key under the `personal_sign` hash (a different hash would recover a different key).
    const EIP_2098_KEY: &str = "1234567890123456789012345678901234567890123456789012345678901234";
    const EIP_2098_CASES: [(&str, &str, &str, u8, &str); 2] = [
        (
            "Hello World",
            "68a020a209d3d56c46f38cc50a33f704f4a9a10a59377f8dd762ac66910e9b90",
            "7e865ad05c4035ab5792787d4a0297a43617ae897930a6fe4d822b8faea52064",
            27,
            "7e865ad05c4035ab5792787d4a0297a43617ae897930a6fe4d822b8faea52064",
        ),
        (
            "It's a small(er) world",
            "9328da16089fcba9bececa81663203989f2df5fe1faa6291a45381c81bd17f76",
            "139c6d6b623b42da56557e5e734a43dc83345ddfadec52cbe24d0cc64f550793",
            28,
            "939c6d6b623b42da56557e5e734a43dc83345ddfadec52cbe24d0cc64f550793",
        ),
    ];

    /// The address of EIP-2098's key, derived the way the eth-account vector above checked.
    pub(crate) fn eip_2098_signer() -> Address {
        let key = SigningKey::from_slice(&bytes32(EIP_2098_KEY)).expect("a key");
        address_of(key.verifying_key())
    }

    #[test]
    fn both_eip_2098_forms_recover_the_personal_sign_signer_of_its_key() {
        for (message, r, s, v, compact_s) in EIP_2098_CASES {
            let full = format!("0x{r}{s}{v:02x}");
            let compact = format!("0x{r}{compact_s}");
            assert_eq!(
                signer_of(&full, message).ok(),
                Some(eip_2098_signer()),
                "{message}: r, s, v"
            );
            assert_eq!(
                signer_of(&compact, message).ok(),
                Some(eip_2098_signer()),
                "{message}: compact"
            );
        }
    }

    #[test]
    fn what_is_not_a_signature_is_refused_for_its_own_reason() {
        let digits = ETH_ACCOUNT_SIGNATURE.trim_start_matches("0x");
        assert_eq!(parse_signature("zz"), Err(SignatureError::NotHex));
        assert_eq!(parse_signature("abc"), Err(SignatureError::NotHex));
        assert_eq!(parse_signature("0x0x0xab"), Err(SignatureError::NotHex));
        assert_eq!(
            parse_signature(&digits[..126]),
            Err(SignatureError::Length(63))
        );
        assert_eq!(
            parse_signature(&format!("{digits}00")),
            Err(SignatureError::Length(66))
        );
        assert_eq!(
            parse_signature(&format!("{}1d", &digits[..128])),
            Err(SignatureError::RecoveryByte(29))
        );
        let zero_r = format!("{}{}1b", "0".repeat(64), &digits[64..128]);
        assert_eq!(
            signer_of(&zero_r, ETH_ACCOUNT_MESSAGE),
            Err(SignatureError::Scalars)
        );
        // The positive control: the same vector, untouched, recovers.
        assert!(signer_of(ETH_ACCOUNT_SIGNATURE, ETH_ACCOUNT_MESSAGE).is_ok());
    }

    #[test]
    fn a_signature_over_other_bytes_recovers_someone_else() {
        let other = signer_of(ETH_ACCOUNT_SIGNATURE, "I♥SF!").expect("recovers a key");
        assert_ne!(Some(other), Address::parse(ETH_ACCOUNT_SIGNER));
    }

    #[test]
    fn the_owner_call_is_the_selector_and_the_namehash() {
        let call = owner_of_call("foo.eth");
        assert_eq!(call.len(), 36);
        assert_eq!(
            hex(&call),
            "6352211ede9b09fd7c5f901e23a3f19fecc54828e9c848539801e86591bd9801b019f84f"
        );
    }

    #[test]
    fn an_address_word_has_twelve_zero_bytes_first() {
        let mut word = [0u8; 32];
        word[12..].copy_from_slice(&[0xab; 20]);
        assert_eq!(address_word(&word), Some(Address([0xab; 20])));
        word[11] = 1;
        assert_eq!(address_word(&word), None);
        assert_eq!(address_word(&[0u8; 31]), None);
    }

    #[test]
    fn an_address_reads_in_any_case_and_writes_lower_case() {
        let address = Address::parse(ETH_ACCOUNT_SIGNER).expect("an address");
        assert_eq!(
            address.to_hex(),
            "0x5ce9454909639d2d17a3f753ce7d93fa0b9ab12e"
        );
        assert_eq!(Address::parse(&address.to_hex()[2..]), Some(address));
        assert_eq!(Address::parse("0x12"), None);
    }
}
