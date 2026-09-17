//! Extensions: the internal numbers people and phones answer on.
//!
//! An extension's number is its identity (flows and queues name extensions by number), so it is
//! fixed once created; renumbering is creating the new number and deleting the old one.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::model::Reference;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name};

/// The shortest and longest extension numbers.
pub const NUMBER_DIGITS: std::ops::RangeInclusive<usize> = 2..=6;

/// An extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    pub number: ExtensionId,
    pub name: String,
}

/// The changeable part of an extension.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionUpdate {
    pub name: String,
}

/// Whether `number` can be an extension number: 2 to 6 digits, not starting with 0 (0 reaches an
/// outside line on most desks).
pub fn check_number(number: &str) -> Result<()> {
    let digits = number.chars().all(|character| character.is_ascii_digit());
    if !digits || !NUMBER_DIGITS.contains(&number.len()) || number.starts_with('0') {
        return Err(Error::Invalid(format!(
            "{number:?} is not an extension number: use 2 to 6 digits, not starting with 0"
        )));
    }
    Ok(())
}

/// Whether an extension with this number exists in the organisation. Used to decide whether a dialled
/// internal number should be rung directly (an internal call needs no flow).
pub async fn exists(database: &Database, tenant: &TenantId, number: &str) -> Result<bool> {
    let connection = database.get().await?;
    Ok(connection
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2)",
            &[&tenant.as_str(), &number],
        )
        .await?
        .get(0))
}

/// All extensions, by number.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Extension>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT number, name FROM extensions WHERE tenant_id = $1::text::uuid
             ORDER BY length(number), number",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| Extension {
            number: ExtensionId::from(row.get::<_, String>(0)),
            name: row.get(1),
        })
        .collect())
}

/// Create an extension.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    extension: &Extension,
) -> Result<Extension> {
    check_number(extension.number.as_str())?;
    let name = clean_name("extension", &extension.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "INSERT INTO extensions (tenant_id, number, name) VALUES ($1::text::uuid, $2, $3)",
            &[&tenant.as_str(), &extension.number.as_str(), &name],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("extension {} already exists", extension.number)
        }))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.created",
        extension.number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: extension.number.clone(),
        name,
    })
}

/// Rename an extension.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
    update: &ExtensionUpdate,
) -> Result<Extension> {
    let name = clean_name("extension", &update.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let updated = transaction
        .execute(
            "UPDATE extensions SET name = $3 WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str(), &name],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("extension"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.updated",
        number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(Extension {
        number: number.clone(),
        name,
    })
}

/// Delete an extension no flow or queue uses.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(
        &transaction,
        tenant,
        Reference::Extension(number),
        "extension",
    )
    .await?;
    let deleted = transaction
        .execute(
            "DELETE FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?;
    if deleted == 0 {
        return Err(Error::NotFound("extension"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "extension.deleted",
        number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_numbers_are_short_digit_strings() {
        for good in ["20", "201", "4711", "999999"] {
            assert!(check_number(good).is_ok(), "{good}");
        }
        for bad in ["2", "0201", "1234567", "20a", "+201", "*30", ""] {
            assert!(check_number(bad).is_err(), "{bad}");
        }
    }
}
