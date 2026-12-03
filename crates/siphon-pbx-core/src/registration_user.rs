//! A trunk's registration number: the user part of the address-of-record it registers under, when that is
//! not its Digest username.
//!
//! For a carrier that keys its accounts by phone number: its registrar answers a REGISTER whose To and From
//! carry the account username with 404, and wants `sip:<number>@<registrar>` there, the username being used
//! only in the Digest `Authorization`. The number is the user part of a SIP URI, so this is only what such a
//! user part may be; [`crate::trunks::registration_aor`] forms the address from it.

use crate::error::{Error, Result};

/// The longest registration number accepted, which migration 0131's CHECK also holds the column to.
pub const MAX_LENGTH: usize = 64;

/// A registration number as typed; none if left blank. It is the user part of a SIP URI (RFC 3261
/// section 25.1: `unreserved / escaped / user-unreserved`), so it is spelled the same in the REGISTER's To
/// and From and in the key siphon-sip keeps the registration under. `;` is refused although the grammar
/// allows it (it starts a user parameter), as are `:` (the password separator) and `@`. A leading `+` and
/// digits, a phone number, are the usual case.
pub fn checked(text: Option<&str>) -> Result<Option<String>> {
    let Some(user) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    if let Some(offending) = user
        .chars()
        .find(|character| character.is_whitespace() || matches!(character, '@' | ':' | ';'))
    {
        let named = if offending.is_whitespace() {
            "spaces".to_owned()
        } else {
            format!("{offending:?}")
        };
        return Err(Error::Invalid(format!(
            "{user:?} is not a registration number: it cannot contain {named} (it is the user part of a SIP address)"
        )));
    }
    if !is_sip_user(user) {
        return Err(Error::Invalid(format!(
            "{user:?} is not a registration number: use letters, digits and -_.!~*'()&=+$,?/ or %HH escapes"
        )));
    }
    if user.len() > MAX_LENGTH {
        return Err(Error::Invalid(format!(
            "a trunk's registration number may have at most {MAX_LENGTH} characters"
        )));
    }
    Ok(Some(user.to_owned()))
}

/// Whether `text` is a non-empty SIP user part without `;`: alphanumerics, marks, user-unreserved
/// characters and well-formed `%HH` escapes.
fn is_sip_user(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'%' {
            let escaped = bytes
                .get(index + 1..index + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit));
            if !escaped {
                return false;
            }
            index += 3;
            continue;
        }
        if !(byte.is_ascii_alphanumeric() || b"-_.!~*'()&=+$,?/".contains(&byte)) {
            return false;
        }
        index += 1;
    }
    index > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registration_number_is_a_sip_user_part() {
        for (typed, kept) in [
            (" +15550123 ", "+15550123"),
            ("15550123", "15550123"),
            ("0031-20.555_01", "0031-20.555_01"),
            ("a%2Fb", "a%2Fb"),
            ("x&y=z+1$,?/!~*'()", "x&y=z+1$,?/!~*'()"),
        ] {
            assert_eq!(
                checked(Some(typed))
                    .expect("registration number")
                    .as_deref(),
                Some(kept),
                "{typed}"
            );
        }
        assert_eq!(checked(None).expect("none"), None);
        assert_eq!(checked(Some("   ")).expect("blank"), None);
        let longest = "7".repeat(MAX_LENGTH);
        assert!(checked(Some(&longest)).is_ok());
    }

    #[test]
    fn a_registration_number_that_is_not_a_sip_user_part_is_refused() {
        for (refused, named) in [
            ("5550@carrier.invalid", "'@'"),
            ("555:0123", "':'"),
            ("555;0123", "';'"),
            ("555 0123", "spaces"),
            ("555\t0123", "spaces"),
        ] {
            let message = checked(Some(refused)).expect_err(refused).to_string();
            assert!(message.contains(named), "{refused}: {message}");
        }
        for refused in [
            "a\"b",
            "a\\b",
            "bü",
            "a<b>",
            "a%2",
            "a%zz",
            "%",
            "a#b",
            "a[b]",
            "a{b}",
            &"7".repeat(MAX_LENGTH + 1),
        ] {
            assert!(checked(Some(refused)).is_err(), "{refused}");
        }
    }
}
