//! Microsoft Teams Direct Routing: the extensions that ring a Teams user.
//!
//! The deployment is one Direct Routing SBC (`config::TeamsConfig`), and an organisation is a derived trunk
//! under it, `<label>.<base>`, where the label is the operator's to give (`tenants::set_teams_label`).
//! Microsoft finds the customer tenant by that FQDN, so by the time a call from Teams is read its
//! organisation is already known; a Teams line only has to say which of that organisation's extensions a
//! Teams user's number is. See migration 0066 for why the number is unique per organisation and not across
//! the deployment, and why the organisation's own administrator may therefore bind it.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ExtensionId;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::{TenantId, is_uuid};

/// The longest DNS label, in characters (RFC 1035 section 2.3.4).
pub const MAX_LABEL: usize = 63;

/// One extension's Teams line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamsLine {
    pub extension: ExtensionId,
    /// The Teams user's E.164 number, `+` and digits.
    pub number: String,
}

/// What an organisation's administrator sends to bind an extension to a Teams user.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewTeamsLine {
    /// The Teams user's number, in international form: `+` and the full number.
    pub number: String,
}

/// A Teams user's number as it is stored: E.164, `+` and 2 to 15 digits, with the visual separators RFC
/// 3966 allows removed. The same reading an IMS line's number gets (`ims_lines::e164`), so a number means
/// one thing wherever this PBX stores one.
pub fn check_number(text: &str) -> Result<String> {
    let trimmed = text.trim();
    crate::ims_lines::e164(trimmed).ok_or_else(|| {
        Error::Invalid(format!(
            "{trimmed:?} is not an E.164 number: give + and the full international number, as Teams shows it"
        ))
    })
}

/// An organisation's Teams subdomain label as it is stored, or why it is refused: one DNS label, written
/// lower-case, of letters, digits and hyphens, 1 to [`MAX_LABEL`] of them, neither starting nor ending with
/// a hyphen. Upper case is folded rather than refused, because DNS compares case-insensitively and the
/// label is typed by a person. The table's CHECK says the same.
pub fn check_label(text: &str) -> Result<String> {
    let label = text.trim().to_ascii_lowercase();
    let valid = (1..=MAX_LABEL).contains(&label.len())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !label.starts_with('-')
        && !label.ends_with('-');
    if valid {
        Ok(label)
    } else {
        Err(Error::Invalid(format!(
            "{:?} is not a subdomain label: give one name of letters, digits and hyphens, at most {MAX_LABEL} long, such as \"office\"",
            text.trim()
        )))
    }
}

/// Every Teams line of an organisation, by extension number.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<TeamsLine>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT extension_number, number FROM teams_lines
             WHERE tenant_id = $1::text::uuid
             ORDER BY length(extension_number), extension_number",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows.iter().map(line).collect())
}

/// The Teams line of one extension, if it has one: what ringing that extension rings in Teams.
pub async fn for_extension(
    database: &Database,
    tenant: &TenantId,
    extension: &str,
) -> Result<Option<TeamsLine>> {
    if !is_uuid(tenant.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT extension_number, number FROM teams_lines
             WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[&tenant.as_str(), &extension],
        )
        .await?;
    Ok(row.as_ref().map(line))
}

/// The Teams line an organisation has for a Teams user's number: which extension a call that user places
/// from Teams is. `None` when the organisation has bound no extension to that number, or `number` is not
/// one at all, which is a Teams user this organisation does not serve.
pub async fn by_number(
    database: &Database,
    tenant: &TenantId,
    number: &str,
) -> Result<Option<TeamsLine>> {
    if !is_uuid(tenant.as_str()) {
        return Ok(None);
    }
    let Ok(number) = check_number(number) else {
        return Ok(None);
    };
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT extension_number, number FROM teams_lines
             WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number],
        )
        .await?;
    Ok(row.as_ref().map(line))
}

/// Bind an extension to a Teams user's number, replacing the binding it had.
///
/// An organisation's own write, not the operator's alone: the number only means something inside the
/// organisation the call from Teams has already been placed in, so whoever binds it can only ever reach
/// their own extensions with it. A number another extension of the same organisation holds is refused.
pub async fn bind(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    extension: &str,
    line: &NewTeamsLine,
) -> Result<TeamsLine> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let number = check_number(&line.number)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let exists: bool = transaction
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2)",
            &[&tenant.as_str(), &extension],
        )
        .await?
        .get(0);
    if !exists {
        return Err(Error::NotFound("extension"));
    }
    transaction
        .execute(
            "INSERT INTO teams_lines (tenant_id, extension_number, number)
             VALUES ($1::text::uuid, $2, $3)
             ON CONFLICT (tenant_id, extension_number) DO UPDATE SET number = excluded.number",
            &[&tenant.as_str(), &extension, &number],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{number} is already another extension's Teams user")
        }))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "teams_line.bound",
        &format!("{extension} {number}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(TeamsLine {
        extension: ExtensionId::from(extension.to_owned()),
        number,
    })
}

/// Take an extension's Teams line away. The Teams user is untouched; ringing the extension no longer
/// reaches them.
pub async fn unbind(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    extension: &str,
) -> Result<()> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .query_opt(
            "DELETE FROM teams_lines WHERE tenant_id = $1::text::uuid AND extension_number = $2
             RETURNING number",
            &[&tenant.as_str(), &extension],
        )
        .await?
        .ok_or(Error::NotFound("Teams line"))?;
    let number: String = removed.get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "teams_line.unbound",
        &format!("{extension} {number}"),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

fn line(row: &tokio_postgres::Row) -> TeamsLine {
    TeamsLine {
        extension: ExtensionId::from(row.get::<_, String>(0)),
        number: row.get(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_teams_number_is_e164_with_its_separators_removed() {
        for typed in [" +15550100 ", "+1-555-0100", "+1(555)0100", "+1.555.0100"] {
            assert_eq!(
                check_number(typed).unwrap_or_else(|error| panic!("{typed:?}: {error}")),
                "+15550100",
                "{typed:?}"
            );
        }
        // A space is not one of the separators RFC 3966 allows in a number, and `ims_lines::e164`, whose
        // reading this shares, refuses it; a local number has no country, and a URI is not a number.
        for refused in [
            "",
            "+1 555 0100",
            "15550100",
            "+0123",
            "+1",
            "+1555010012345678",
            "tel:+15550100",
        ] {
            assert!(
                matches!(check_number(refused), Err(Error::Invalid(_))),
                "{refused:?} was accepted"
            );
        }
    }

    #[test]
    fn a_label_is_one_lower_case_dns_label() {
        assert_eq!(check_label("office").expect("a label"), "office");
        assert_eq!(check_label(" Office-2 ").expect("folded"), "office-2");
        assert_eq!(check_label("7").expect("one digit"), "7");
        let longest = "a".repeat(MAX_LABEL);
        assert_eq!(check_label(&longest).expect("the longest"), longest);
        for refused in [
            String::new(),
            "-office".to_owned(),
            "office-".to_owned(),
            "of.fice".to_owned(),
            "of_fice".to_owned(),
            "of fice".to_owned(),
            "kantoor\u{e9}".to_owned(),
            "a".repeat(MAX_LABEL + 1),
        ] {
            assert!(
                matches!(check_label(&refused), Err(Error::Invalid(_))),
                "{refused:?} was accepted"
            );
        }
    }
}
