//! The language the app speaks: a user's own choice, an operator's own choice, and an organisation's
//! default for people who have not chosen.
//!
//! Each is optional. `None` means nobody has chosen, and the app resolves the language itself: a user's
//! choice, then their organisation's default, then the languages the browser asks for, then English. The
//! server only stores the choices; the resolution happens where the browser's languages are known.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::sessions::SessionUser;
use crate::{TenantId, is_uuid};

/// A language the app has its text in. The database lists the same ones in a CHECK on every column that
/// stores one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Locale {
    /// English, the language the app is written in.
    En,
    /// Dutch.
    Nl,
}

impl Locale {
    /// Every language, in the order a picker lists them.
    pub const ALL: [Self; 2] = [Self::En, Self::Nl];

    /// The code stored and sent: a lowercase ISO 639-1 language code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Nl => "nl",
        }
    }

    /// The language a stored code names. Anything else is not a language this release has text for.
    pub fn parse(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|locale| locale.as_str() == code)
    }
}

impl fmt::Display for Locale {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A stored code read back. The CHECK keeps anything else out, so a value it does not know is a row
/// written past the release.
fn stored(code: Option<String>) -> Result<Option<Locale>> {
    code.map(|code| {
        Locale::parse(&code).ok_or_else(|| Error::Corrupt {
            what: "language",
            reason: format!("{code:?} is not a language this release knows"),
        })
    })
    .transpose()
}

/// The language a user chose, or `None` when they have not.
pub async fn user(database: &Database, user: &SessionUser) -> Result<Option<Locale>> {
    if !is_uuid(user.user_id.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT locale FROM users WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&user.tenant_id.as_str(), &user.user_id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("user"))?;
    stored(row.get(0))
}

/// Set the language the signed-in user sees, or clear their choice with `None`. A person's own
/// preference, so it is not written to the organisation's audit log.
pub async fn set_user(
    database: &Database,
    user: &SessionUser,
    locale: Option<Locale>,
) -> Result<Option<Locale>> {
    if !is_uuid(user.user_id.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let connection = database.get().await?;
    let updated = connection
        .execute(
            "UPDATE users SET locale = $3 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &user.tenant_id.as_str(),
                &user.user_id.as_str(),
                &locale.map(Locale::as_str),
            ],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("user"));
    }
    Ok(locale)
}

/// The language an operator chose, or `None` when they have not.
pub async fn operator(database: &Database, operator: &SessionOperator) -> Result<Option<Locale>> {
    if !is_uuid(operator.operator_id.as_str()) {
        return Err(Error::NotFound("operator"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT locale FROM operators WHERE id = $1::text::uuid",
            &[&operator.operator_id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("operator"))?;
    stored(row.get(0))
}

/// Set the language the signed-in operator sees, or clear their choice with `None`.
pub async fn set_operator(
    database: &Database,
    operator: &SessionOperator,
    locale: Option<Locale>,
) -> Result<Option<Locale>> {
    if !is_uuid(operator.operator_id.as_str()) {
        return Err(Error::NotFound("operator"));
    }
    let connection = database.get().await?;
    let updated = connection
        .execute(
            "UPDATE operators SET locale = $2 WHERE id = $1::text::uuid",
            &[&operator.operator_id.as_str(), &locale.map(Locale::as_str)],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("operator"));
    }
    Ok(locale)
}

/// The language an organisation's people see until they choose one, or `None` when the organisation has
/// not said.
pub async fn organisation_default(
    database: &Database,
    tenant: &TenantId,
) -> Result<Option<Locale>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT default_locale FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    stored(row.get(0))
}

/// Set the language an organisation's people see until they choose one, or clear it with `None`. A
/// setting of the organisation, so it is recorded in its audit log against whoever made it.
pub async fn set_organisation_default(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    locale: Option<Locale>,
) -> Result<Option<Locale>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let updated = transaction
        .execute(
            "UPDATE tenants SET default_locale = $2 WHERE id = $1::text::uuid",
            &[&tenant.as_str(), &locale.map(Locale::as_str)],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("organisation"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "organisation.default_locale_set",
        locale.map_or("none", Locale::as_str),
    )
    .await?;
    transaction.commit().await?;
    Ok(locale)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_reads_back_from_the_code_it_is_stored_as() {
        for locale in Locale::ALL {
            assert_eq!(Locale::parse(locale.as_str()), Some(locale));
            assert_eq!(locale.to_string(), locale.as_str());
        }
        assert_eq!(Locale::parse("nl"), Some(Locale::Nl));
        assert_eq!(Locale::parse("fr"), None);
        // Codes are exact: neither a region nor a capital is accepted for one.
        assert_eq!(Locale::parse("nl-NL"), None);
        assert_eq!(Locale::parse("NL"), None);
    }

    #[test]
    fn a_language_is_sent_as_its_lowercase_code_and_an_unknown_one_is_refused() {
        assert_eq!(
            serde_json::to_string(&Some(Locale::Nl)).expect("json"),
            "\"nl\""
        );
        assert_eq!(
            serde_json::from_str::<Option<Locale>>("null").expect("json"),
            None
        );
        assert_eq!(
            serde_json::from_str::<Locale>("\"en\"").expect("json"),
            Locale::En
        );
        assert!(serde_json::from_str::<Locale>("\"fr\"").is_err());
    }

    #[test]
    fn a_stored_code_the_release_does_not_know_is_corrupt_not_english() {
        assert_eq!(stored(None).expect("none"), None);
        assert_eq!(stored(Some("nl".to_owned())).expect("nl"), Some(Locale::Nl));
        assert!(matches!(
            stored(Some("fr".to_owned())),
            Err(Error::Corrupt { .. })
        ));
    }
}
