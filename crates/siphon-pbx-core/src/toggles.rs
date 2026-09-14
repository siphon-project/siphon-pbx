//! Toggles: named switches an override block branches on ("night service", "office closed").

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ToggleId;
use siphon_pbx_flow::model::Reference;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name, is_uuid, time};

/// A toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Toggle {
    pub id: ToggleId,
    pub name: String,
    pub on: bool,
    pub changed_at: jiff::Timestamp,
}

/// A toggle as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToggleSettings {
    pub name: String,
    #[serde(default)]
    pub on: bool,
}

fn check_id(id: &ToggleId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("toggle"))
    }
}

fn from_row(row: &tokio_postgres::Row) -> Result<Toggle> {
    Ok(Toggle {
        id: ToggleId::from(row.get::<_, String>(0)),
        name: row.get(1),
        on: row.get(2),
        changed_at: time::timestamp(row.get::<_, SystemTime>(3))?,
    })
}

const COLUMNS: &str = "id::text, name, is_on, changed_at";

/// All toggles, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Toggle>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM toggles WHERE tenant_id = $1::text::uuid ORDER BY name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// Create a toggle.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &ToggleSettings,
) -> Result<Toggle> {
    let name = clean_name("toggle", &settings.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO toggles (tenant_id, name, is_on) VALUES ($1::text::uuid, $2, $3)
                 RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &name, &settings.on],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a toggle named \u{201c}{name}\u{201d} already exists")
        }))?;
    let toggle = from_row(&row)?;
    audit::record(&transaction, Some(tenant), by, "toggle.created", &name).await?;
    transaction.commit().await?;
    Ok(toggle)
}

/// Rename a toggle or flip it. `changed_at` moves only when it is flipped.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ToggleId,
    settings: &ToggleSettings,
) -> Result<Toggle> {
    check_id(id)?;
    let name = clean_name("toggle", &settings.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE toggles SET name = $3, is_on = $4,
                     changed_at = CASE WHEN is_on = $4 THEN changed_at ELSE now() END
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str(), &name, &settings.on],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a toggle named \u{201c}{name}\u{201d} already exists")
        }))?
        .ok_or(Error::NotFound("toggle"))?;
    let toggle = from_row(&row)?;
    audit::record(&transaction, Some(tenant), by, "toggle.updated", &name).await?;
    transaction.commit().await?;
    Ok(toggle)
}

/// Delete a toggle no flow uses.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &ToggleId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(&transaction, tenant, Reference::Toggle(id), "toggle").await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM toggles WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("toggle"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "toggle.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}
