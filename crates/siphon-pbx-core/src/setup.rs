//! Setting an organisation up: what its first administrator sends when accepting the operator's
//! invite ([`crate::invites::accept`]), including an optional range of extensions.

use serde::Deserialize;
use siphon_pbx_flow::ids::ExtensionId;

use crate::clean_name;
use crate::error::{Error, Result};
use crate::extensions::check_number;
use crate::organisation::Organisation;

/// The most extensions setup creates in one go.
pub const MAX_SETUP_EXTENSIONS: u16 = 500;

/// What the first administrator of an invited organisation sends: the organisation's name and time
/// zone (prefilled from what the operator entered), their own name and password, and optionally a
/// range of extensions. Their e-mail address is the one the invite was issued for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TenantSetup {
    pub organisation: Organisation,
    pub administrator: InvitedAdministrator,
    #[serde(default)]
    pub extensions: Option<ExtensionRange>,
}

/// An invited administrator; the address comes from the invite.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvitedAdministrator {
    pub name: String,
    pub password: String,
}

/// Consecutive extensions to create: `count` numbers from `first`, named in order by `names`
/// (numbers beyond the names are created unnamed, shown by number).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRange {
    pub first: String,
    pub count: u16,
    #[serde(default)]
    pub names: Vec<String>,
}

impl ExtensionRange {
    /// The numbers and names this range creates.
    pub fn extensions(&self) -> Result<Vec<(ExtensionId, String)>> {
        check_number(&self.first)?;
        if self.count == 0 || self.count > MAX_SETUP_EXTENSIONS {
            return Err(Error::Invalid(format!(
                "setup creates between 1 and {MAX_SETUP_EXTENSIONS} extensions"
            )));
        }
        if self.names.len() > usize::from(self.count) {
            return Err(Error::Invalid(format!(
                "{} names were given for {} extensions",
                self.names.len(),
                self.count
            )));
        }
        let first: u32 = self
            .first
            .parse()
            .map_err(|_| Error::Invalid(format!("{:?} is not an extension number", self.first)))?;
        let width = self.first.len();
        (0..u32::from(self.count))
            .map(|offset| {
                let number = format!("{:0width$}", first + offset);
                check_number(&number)?;
                if number.len() != width {
                    return Err(Error::Invalid(format!(
                        "the range from {} runs past {} digits",
                        self.first, width
                    )));
                }
                let name = self
                    .names
                    .get(usize::try_from(offset).unwrap_or(usize::MAX))
                    .map(|name| name.trim())
                    .filter(|name| !name.is_empty())
                    .map_or_else(
                        || Ok(format!("Extension {number}")),
                        |name| clean_name("extension", name),
                    )?;
                Ok((ExtensionId::from(number), name))
            })
            .collect()
    }
}

/// An e-mail address as an account name: trimmed, one `@` with something on both sides.
pub(crate) fn clean_email(email: &str) -> Result<String> {
    let email = email.trim();
    let valid = email.len() <= 254
        && email.split('@').count() == 2
        && email.split('@').all(|part| !part.is_empty())
        && !email.chars().any(char::is_whitespace);
    if valid {
        Ok(email.to_owned())
    } else {
        Err(Error::Invalid(format!(
            "{email:?} is not an e-mail address"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn range(first: &str, count: u16, names: &[&str]) -> ExtensionRange {
        ExtensionRange {
            first: first.to_owned(),
            count,
            names: names.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    #[test]
    fn a_range_numbers_consecutively_and_names_in_order() {
        let created = range("201", 4, &["Alex Morgan", " ", "Robin Hale"])
            .extensions()
            .expect("valid");
        let listed: Vec<(&str, &str)> = created
            .iter()
            .map(|(number, name)| (number.as_str(), name.as_str()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("201", "Alex Morgan"),
                ("202", "Extension 202"),
                ("203", "Robin Hale"),
                ("204", "Extension 204"),
            ]
        );
    }

    #[test]
    fn a_range_stays_within_its_width_and_limits() {
        assert!(range("998", 3, &[]).extensions().is_err());
        assert!(range("201", 0, &[]).extensions().is_err());
        assert!(range("201", 2, &["a", "b", "c"]).extensions().is_err());
        assert!(range("20x", 2, &[]).extensions().is_err());
        assert_eq!(range("1000", 3, &[]).extensions().expect("valid").len(), 3);
    }

    #[test]
    fn e_mail_addresses_need_one_at_sign_with_both_sides() {
        assert_eq!(
            clean_email(" admin@example.com ").expect("valid"),
            "admin@example.com"
        );
        for bad in [
            "admin",
            "@example.com",
            "admin@",
            "a@b@c",
            "ad min@example.com",
        ] {
            assert!(clean_email(bad).is_err(), "{bad}");
        }
    }
}
