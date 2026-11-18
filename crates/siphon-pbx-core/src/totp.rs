//! Codes from an authenticator app: HOTP (RFC 4226), TOTP (RFC 6238), and the base32 (RFC 4648) an app
//! is given its secret in.
//!
//! A code is six digits of the HMAC-SHA-1 of the number of 30-second steps since the Unix epoch. A code
//! is accepted from the step before the current one to the step after it, so a clock a little off or a
//! code typed as its step runs out still works, and never for a step at or before the last one
//! accepted, so a code seen over someone's shoulder does not work a second time.

use ring::hmac;

/// The length of a step in seconds.
pub const STEP_SECONDS: u64 = 30;
/// The digits of a code.
pub const DIGITS: u32 = 6;

/// The base32 alphabet of RFC 4648 section 6.
const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// `bytes` in base32 as RFC 4648 section 6 writes it: five bits a character, padded with `=` to a
/// multiple of eight characters. Twenty bytes, a secret's length, take exactly 32 and need no padding.
pub fn base32(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(5) * 8);
    for group in bytes.chunks(5) {
        let bits = (0..5).fold(0u64, |bits, index| {
            (bits << 8) | u64::from(group.get(index).copied().unwrap_or(0))
        });
        let characters = (group.len() * 8).div_ceil(5);
        for index in 0..8 {
            if index < characters {
                let value = (bits >> (35 - 5 * index)) & 0x1f;
                text.push(char::from(BASE32_ALPHABET[value as usize]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

/// The HMAC-SHA-1 of `counter`, as eight bytes big-endian, under `secret`.
fn hmac_sha1(secret: &[u8], counter: u64) -> hmac::Tag {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret);
    hmac::sign(&key, &counter.to_be_bytes())
}

/// Dynamic truncation (RFC 4226 section 5.3): the 31 low bits of the four bytes that the low four bits
/// of the last byte point at. An HMAC-SHA-1 is always 20 bytes, so an offset of at most 15 and the three
/// bytes after it are always within it.
fn truncate(digest: &[u8]) -> u32 {
    let offset = usize::from(digest[digest.len() - 1] & 0x0f);
    u32::from_be_bytes([
        digest[offset],
        digest[offset + 1],
        digest[offset + 2],
        digest[offset + 3],
    ]) & 0x7fff_ffff
}

/// The HOTP value of `counter` with `digits` digits, leading zeros included.
fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    let value = truncate(hmac_sha1(secret, counter).as_ref()) % 10u32.pow(digits);
    format!("{value:0width$}", width = digits as usize)
}

/// The step `at` falls in; `None` before the Unix epoch, which no clock this runs on shows.
pub fn step_at(at: jiff::Timestamp) -> Option<u64> {
    u64::try_from(at.as_second())
        .ok()
        .map(|seconds| seconds / STEP_SECONDS)
}

/// The code of `step`, as an authenticator app shows it.
pub fn code(secret: &[u8], step: u64) -> String {
    hotp(secret, step, DIGITS)
}

/// The step `typed` is the code of, when that is the step `at` falls in or one next to it, and later
/// than `last_used`. Spaces between the digits are allowed. Every step is compared, each in constant
/// time, so how long this takes says nothing about which one matched; when a code is that of two steps,
/// the later one is taken, so the same code is never accepted twice.
pub fn verify(
    secret: &[u8],
    typed: &str,
    at: jiff::Timestamp,
    last_used: Option<u64>,
) -> Option<u64> {
    let digits: Vec<u8> = typed
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    if digits.len() != DIGITS as usize || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let current = step_at(at)?;
    let mut matched = None;
    for step in current.saturating_sub(1)..=current.saturating_add(1) {
        let equal = equal_in_constant_time(code(secret, step).as_bytes(), &digits);
        if equal && last_used.is_none_or(|last| step > last) {
            matched = Some(step);
        }
    }
    matched
}

/// Whether two byte strings are equal, comparing every byte whatever the first difference.
pub(crate) fn equal_in_constant_time(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

/// The `otpauth://` link an authenticator app reads a secret from: the issuer and the account as its
/// label, and SHA-1, six digits and 30-second steps said explicitly rather than left to the app's
/// defaults.
pub fn otpauth_uri(issuer: &str, account: &str, secret: &[u8]) -> String {
    let issuer = percent_encoded(issuer);
    format!(
        "otpauth://totp/{issuer}:{}?secret={}&issuer={issuer}&algorithm=SHA1&digits={DIGITS}&period={STEP_SECONDS}",
        percent_encoded(account),
        base32(secret).trim_end_matches('='),
    )
}

/// `text` with every byte but RFC 3986's unreserved characters written as `%` and two hex digits.
pub(crate) fn percent_encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::to_hex;

    /// The secret of RFC 4226 appendix D and RFC 6238 appendix B: the ASCII string
    /// "12345678901234567890".
    const SECRET: &[u8] = b"12345678901234567890";

    #[test]
    fn base32_matches_the_rfc_4648_test_vectors() {
        // RFC 4648 section 10.
        for (input, expected) in [
            ("", ""),
            ("f", "MY======"),
            ("fo", "MZXQ===="),
            ("foo", "MZXW6==="),
            ("foob", "MZXW6YQ="),
            ("fooba", "MZXW6YTB"),
            ("foobar", "MZXW6YTBOI======"),
        ] {
            assert_eq!(base32(input.as_bytes()), expected, "{input:?}");
        }
    }

    #[test]
    fn hotp_matches_the_rfc_4226_test_values() {
        // RFC 4226 appendix D: for each count, table 1's HMAC-SHA-1, and table 2's truncated value in
        // hexadecimal and decimal and the HOTP value.
        for (count, hmac, truncated_hex, truncated_decimal, hotp_value) in [
            (
                0,
                "cc93cf18508d94934c64b65d8ba7667fb7cde4b0",
                "4c93cf18",
                1284755224,
                "755224",
            ),
            (
                1,
                "75a48a19d4cbe100644e8ac1397eea747a2d33ab",
                "41397eea",
                1094287082,
                "287082",
            ),
            (
                2,
                "0bacb7fa082fef30782211938bc1c5e70416ff44",
                "82fef30",
                137359152,
                "359152",
            ),
            (
                3,
                "66c28227d03a2d5529262ff016a1e6ef76557ece",
                "66ef7655",
                1726969429,
                "969429",
            ),
            (
                4,
                "a904c900a64b35909874b33e61c5938a8e15ed1c",
                "61c5938a",
                1640338314,
                "338314",
            ),
            (
                5,
                "a37e783d7b7233c083d4f62926c7a25f238d0316",
                "33c083d4",
                868254676,
                "254676",
            ),
            (
                6,
                "bc9cd28561042c83f219324d3c607256c03272ae",
                "7256c032",
                1918287922,
                "287922",
            ),
            (
                7,
                "a4fb960c0bc06e1eabb804e5b397cdc4b45596fa",
                "4e5b397",
                82162583,
                "162583",
            ),
            (
                8,
                "1b3c89f65e6c9e883012052823443f048b4332db",
                "2823443f",
                673399871,
                "399871",
            ),
            (
                9,
                "1637409809a679dc698207310c8c7fc07290d9e5",
                "2679dc69",
                645520489,
                "520489",
            ),
        ] {
            let digest = hmac_sha1(SECRET, count);
            assert_eq!(to_hex(digest.as_ref()), hmac, "count {count}");
            let truncated = truncate(digest.as_ref());
            assert_eq!(format!("{truncated:x}"), truncated_hex, "count {count}");
            assert_eq!(truncated, truncated_decimal, "count {count}");
            assert_eq!(hotp(SECRET, count, 6), hotp_value, "count {count}");
            assert_eq!(code(SECRET, count), hotp_value, "count {count}");
        }
    }

    #[test]
    fn totp_matches_the_rfc_6238_sha_1_test_vectors_at_eight_digits() {
        // RFC 6238 appendix B, the rows in SHA1 mode: the time in seconds, T in hexadecimal, and the
        // eight-digit TOTP.
        for (time, step_hex, expected) in [
            (59, "0000000000000001", "94287082"),
            (1111111109, "00000000023523EC", "07081804"),
            (1111111111, "00000000023523ED", "14050471"),
            (1234567890, "000000000273EF07", "89005924"),
            (2000000000, "0000000003F940AA", "69279037"),
            (20000000000, "0000000027BC86AA", "65353130"),
        ] {
            let at = jiff::Timestamp::from_second(time).expect("a timestamp");
            let step = step_at(at).expect("a time after the epoch");
            assert_eq!(format!("{step:016X}"), step_hex, "{time}");
            assert_eq!(hotp(SECRET, step, 8), expected, "{time}");
        }
    }

    /// 2005-03-18T01:58:29Z, a time of RFC 6238 appendix B.
    fn at() -> jiff::Timestamp {
        jiff::Timestamp::from_second(1111111109).expect("a timestamp")
    }

    #[test]
    fn a_code_is_accepted_from_the_step_before_to_the_step_after() {
        let current = step_at(at()).expect("a step");
        for step in [current - 1, current, current + 1] {
            assert_eq!(
                verify(SECRET, &code(SECRET, step), at(), None),
                Some(step),
                "{step}"
            );
        }
        for step in [current - 2, current + 2] {
            assert_eq!(
                verify(SECRET, &code(SECRET, step), at(), None),
                None,
                "{step}"
            );
        }
        assert_eq!(
            verify(
                b"another secret of twenty",
                &code(SECRET, current),
                at(),
                None
            ),
            None
        );
    }

    #[test]
    fn a_step_at_or_before_the_last_one_used_is_refused() {
        let current = step_at(at()).expect("a step");
        for step in [current - 1, current] {
            assert_eq!(
                verify(SECRET, &code(SECRET, step), at(), Some(current)),
                None,
                "{step}"
            );
        }
        assert_eq!(
            verify(SECRET, &code(SECRET, current + 1), at(), Some(current)),
            Some(current + 1)
        );
    }

    #[test]
    fn only_six_digits_are_a_code_though_spaces_between_them_are_allowed() {
        let current = step_at(at()).expect("a step");
        let typed = code(SECRET, current);
        assert_eq!(typed.len(), 6);
        let spaced = format!(" {} {} ", &typed[..3], &typed[3..]);
        assert_eq!(verify(SECRET, &spaced, at(), None), Some(current));
        let longer = format!("{typed}0");
        let shorter = &typed[..5];
        let lettered = format!("{shorter}a");
        let eastern_arabic: String = typed
            .chars()
            .map(|digit| {
                char::from_u32(0x0660 + digit.to_digit(10).expect("a digit")).expect("a digit")
            })
            .collect();
        for wrong in [
            "",
            longer.as_str(),
            shorter,
            lettered.as_str(),
            eastern_arabic.as_str(),
        ] {
            assert_eq!(verify(SECRET, wrong, at(), None), None, "{wrong:?}");
        }
    }

    #[test]
    fn a_time_before_the_epoch_has_no_step() {
        assert_eq!(
            step_at(jiff::Timestamp::from_second(-1).expect("a timestamp")),
            None
        );
        assert_eq!(step_at(jiff::Timestamp::UNIX_EPOCH), Some(0));
        assert_eq!(
            step_at(jiff::Timestamp::from_second(29).expect("a timestamp")),
            Some(0)
        );
        assert_eq!(
            step_at(jiff::Timestamp::from_second(30).expect("a timestamp")),
            Some(1)
        );
    }

    #[test]
    fn the_otpauth_link_carries_the_secret_and_names_issuer_and_account_percent_encoded() {
        // GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ is the secret's base32 as Python's base64 module writes it,
        // and the percent-encoded names are what Python's urllib.parse.quote writes with nothing kept
        // as safe: implementations independent of this one.
        assert_eq!(base32(SECRET), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(
            otpauth_uri("Example Office B.V.", "admin+pbx@example.com", SECRET),
            "otpauth://totp/Example%20Office%20B.V.:admin%2Bpbx%40example.com\
             ?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Example%20Office%20B.V.\
             &algorithm=SHA1&digits=6&period=30"
        );
        assert!(
            otpauth_uri("Café:Zürich", "a@example.com", SECRET)
                .starts_with("otpauth://totp/Caf%C3%A9%3AZ%C3%BCrich:a%40example.com?")
        );
    }
}
