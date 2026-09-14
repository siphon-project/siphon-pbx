//! Base64url without padding (RFC 4648 section 5), the form WebAuthn exchanges its byte strings in: the
//! challenge, the user handle and credential ids in the options a browser is given, and the client data,
//! authenticator data and signature in what it sends back.
//!
//! Decoding is strict, so a byte string has one written form: no padding, nothing outside the alphabet,
//! and the unused bits of the last character zero.

/// The alphabet of RFC 4648 section 5.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `bytes` in base64url, without padding: four characters for every three bytes, and two or three for
/// the one or two bytes left over.
pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let bits = group.iter().enumerate().fold(0u32, |bits, (index, byte)| {
            bits | (u32::from(*byte) << (16 - 8 * index))
        });
        for index in 0..=group.len() {
            let value = (bits >> (18 - 6 * index)) & 0x3f;
            text.push(char::from(ALPHABET[value as usize]));
        }
    }
    text
}

/// The bytes `text` is the unpadded base64url of; `None` for anything else.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    // One character left over is six bits: not even a byte.
    if text.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3 + 2);
    for group in text.as_bytes().chunks(4) {
        let mut bits = 0u32;
        for (index, character) in group.iter().enumerate() {
            let value = ALPHABET.iter().position(|letter| letter == character)?;
            bits |= (value as u32) << (18 - 6 * index);
        }
        let length = group.len() * 6 / 8;
        // The bits of the last character past the last whole byte are zero in the one written form.
        if bits & ((1u32 << (24 - 8 * length)) - 1) != 0 {
            return None;
        }
        bytes.extend_from_slice(&bits.to_be_bytes()[1..=length]);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::from_hex;

    #[test]
    fn encoding_matches_the_rfc_4648_test_vectors_without_their_padding() {
        // RFC 4648 section 10, the BASE64 vectors. None of them has a character where base64 and base64url
        // differ, so each is its base64url form once the padding is taken off.
        for (input, base64) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            let unpadded = base64.trim_end_matches('=');
            assert_eq!(encode(input.as_bytes()), unpadded, "{input:?}");
            assert_eq!(
                decode(unpadded).as_deref(),
                Some(input.as_bytes()),
                "{input:?}"
            );
        }
    }

    #[test]
    fn the_url_safe_characters_match_the_webauthn_test_vectors() {
        // W3C Web Authentication Level 3, section 16.2 and 16.11: `extraData_random`, given both as hex and
        // as b64. The second has both characters base64url uses in place of base64's `+` and `/`.
        for (hex, text) in [
            ("06441e0e375c4c1ad70620302532c4e5", "BkQeDjdcTBrXBiAwJTLE5Q"),
            ("07f0d3e60ed90fffbd3932d85f922f11", "B_DT5g7ZD_-9OTLYX5IvEQ"),
        ] {
            let bytes = from_hex(hex).expect("hex");
            assert_eq!(encode(&bytes), text);
            assert_eq!(decode(text), Some(bytes));
        }
    }

    #[test]
    fn anything_but_unpadded_base64url_is_refused() {
        for text in [
            "Zg==", "Zg=", "Z", "Zh", "Zm9vYh", "Zm9v+", "Zm9v/", "Zm 9v", "Zm9v\n", "Zm9vé",
        ] {
            assert_eq!(decode(text), None, "{text:?}");
        }
    }
}
