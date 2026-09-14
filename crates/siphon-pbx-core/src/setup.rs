//! First start: creating the organisation, its first administrator and, optionally, a range of
//! extensions, in one transaction. Until that has happened the API only offers setup.

use serde::Deserialize;
use siphon_pbx_flow::ids::ExtensionId;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::extensions::check_number;
use crate::organisation::Organisation;
use crate::{TenantId, UserId, clean_name, password};

/// Serialises setup between concurrent requests and processes.
const SETUP_LOCK: i64 = 0x5349_5048_4f4e_5053;
/// The most extensions setup creates in one go.
pub const MAX_SETUP_EXTENSIONS: u16 = 500;

/// Everything the setup page collects.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub organisation: Organisation,
    pub administrator: NewAdministrator,
    #[serde(default)]
    pub extensions: Option<ExtensionRange>,
}

/// The first administrator account.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewAdministrator {
    pub name: String,
    pub email: String,
    pub password: String,
}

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

/// Whether setup has been completed: an administrator exists.
pub async fn is_complete(database: &Database) -> Result<bool> {
    let connection = database.get().await?;
    let row = connection
        .query_one("SELECT EXISTS (SELECT 1 FROM users)", &[])
        .await?;
    Ok(row.get(0))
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

/// Complete setup. Refused once an administrator exists.
pub async fn complete(database: &Database, setup: &Setup) -> Result<(TenantId, UserId)> {
    let organisation = setup.organisation.cleaned()?;
    let name = clean_name("administrator", &setup.administrator.name)?;
    let email = clean_email(&setup.administrator.email)?;
    password::check_strength(&setup.administrator.password).map_err(Error::Invalid)?;
    let extensions = match &setup.extensions {
        Some(range) => range.extensions()?,
        None => Vec::new(),
    };
    let secret = setup.administrator.password.clone();
    let password_hash = tokio::task::spawn_blocking(move || password::hash(&secret))
        .await
        .map_err(|_| Error::Invalid("hashing the password was interrupted".to_owned()))??;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&SETUP_LOCK])
        .await?;
    let done: bool = transaction
        .query_one("SELECT EXISTS (SELECT 1 FROM users)", &[])
        .await?
        .get(0);
    if done {
        return Err(Error::Conflict(
            "setup has already been completed".to_owned(),
        ));
    }
    let tenant: String = transaction
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ($1, $2) RETURNING id::text",
            &[&organisation.name, &organisation.time_zone.as_str()],
        )
        .await?
        .get(0);
    let user: String = transaction
        .query_one(
            "INSERT INTO users (tenant_id, email, name, password_hash)
             VALUES ($1::text::uuid, $2, $3, $4) RETURNING id::text",
            &[&tenant, &email, &name, &password_hash],
        )
        .await?
        .get(0);
    for (number, name) in &extensions {
        transaction
            .execute(
                "INSERT INTO extensions (tenant_id, number, name) VALUES ($1::text::uuid, $2, $3)",
                &[&tenant, &number.as_str(), name],
            )
            .await?;
    }
    transaction.commit().await?;
    Ok((TenantId::new(tenant), UserId::new(user)))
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
