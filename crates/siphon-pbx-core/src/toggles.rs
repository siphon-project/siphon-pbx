//! Toggles: named switches an override block branches on ("night service", "office closed").

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ToggleId;
use siphon_pbx_flow::model::Reference;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::{FlowUse, ensure_unused, flows_using};
use crate::{TenantId, clean_name, is_uuid, time};

/// A toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Toggle {
    pub id: ToggleId,
    pub name: String,
    pub on: bool,
    pub changed_at: jiff::Timestamp,
    /// The flows whose draft or live version branches on it, by name.
    pub used_in: Vec<FlowUse>,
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

/// A toggle as stored; [`with_uses`] fills in the flows that use it.
fn from_row(row: &tokio_postgres::Row) -> Result<Toggle> {
    Ok(Toggle {
        id: ToggleId::from(row.get::<_, String>(0)),
        name: row.get(1),
        on: row.get(2),
        changed_at: time::timestamp(row.get::<_, SystemTime>(3))?,
        used_in: Vec::new(),
    })
}

/// Fill in which flows use each toggle, reading the flows once for all of them.
async fn with_uses(
    client: &impl GenericClient,
    tenant: &TenantId,
    toggles: &mut [Toggle],
) -> Result<()> {
    let references: Vec<Reference<'_>> = toggles
        .iter()
        .map(|toggle| Reference::Toggle(&toggle.id))
        .collect();
    let uses = flows_using(client, tenant, &references).await?;
    for (toggle, used_in) in toggles.iter_mut().zip(uses) {
        toggle.used_in = used_in;
    }
    Ok(())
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
    let mut toggles = rows.iter().map(from_row).collect::<Result<Vec<_>>>()?;
    with_uses(&*connection, tenant, &mut toggles).await?;
    Ok(toggles)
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
    let mut toggle = from_row(&row)?;
    with_uses(&transaction, tenant, std::slice::from_mut(&mut toggle)).await?;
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
    let mut toggle = from_row(&row)?;
    with_uses(&transaction, tenant, std::slice::from_mut(&mut toggle)).await?;
    audit::record(&transaction, Some(tenant), by, "toggle.updated", &name).await?;
    transaction.commit().await?;
    Ok(toggle)
}

/// Put a toggle in a state without naming it, for something that is flipping it rather than editing it.
///
/// [`update`] is a rename-or-flip: its body carries the name, because that is what the console's form
/// sends. A feature code dialled from a desk phone has no name to send and no business sending one — it
/// knows which toggle and which state, and nothing else — so re-using `update` would mean reading the
/// name back first and writing it again unchanged, which is two statements and a window in which a
/// rename could be undone by somebody dialling a code. This is one statement.
///
/// Returns what the toggle became, and whether that was a change: `changed_at` moves only on a real
/// flip, exactly as [`update`] has it, and the caller needs to know which happened to say so.
///
/// Takes a client rather than the pool so the flip and the record of what flipped it commit together.
pub async fn set(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &ToggleId,
    on: bool,
) -> Result<SetToggle> {
    check_id(id)?;
    let row = client
        .query_opt(
            "UPDATE toggles SET is_on = $3,
                 changed_at = CASE WHEN is_on = $3 THEN changed_at ELSE now() END
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name, is_on, changed_at",
            &[&tenant.as_str(), &id.as_str(), &on],
        )
        .await?
        .ok_or(Error::NotFound("toggle"))?;
    Ok(SetToggle {
        name: row.get(0),
        on: row.get(1),
        changed_at: time::timestamp(row.get::<_, SystemTime>(2))?,
    })
}

/// What a toggle became when something set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetToggle {
    pub name: String,
    pub on: bool,
    pub changed_at: jiff::Timestamp,
}

/// What the toggle is now, holding the row until the caller's transaction ends.
///
/// `FOR UPDATE`, and that is the point of it rather than an optimisation. Flipping a toggle is a
/// read-modify-write, and the two halves have to be one act: without the lock two calls dialling the
/// same code in the same instant could both read `off` and both write `on`, and one of the two people
/// would be told the switch moved when their own flip changed nothing. Only useful inside a
/// transaction, which is why it takes a client rather than the pool.
pub async fn locked_state(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &ToggleId,
) -> Result<bool> {
    check_id(id)?;
    Ok(client
        .query_opt(
            "SELECT is_on FROM toggles WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("toggle"))?
        .get(0))
}

/// The feature codes that flip this toggle, by code.
///
/// Its own query rather than a `Reference`: `references::users_of` answers which *flows* name a thing,
/// and a feature code is not a flow. Keeping them apart means the refusal below can say which it is.
async fn codes_flipping(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &ToggleId,
) -> Result<Vec<String>> {
    let rows = client
        .query(
            "SELECT code FROM feature_codes
             WHERE tenant_id = $1::text::uuid AND toggle_id = $2::text::uuid ORDER BY code",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Delete a toggle no flow branches on and no feature code flips.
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
    // The same rule as a flow still using it, for the other kind of user. The database would refuse
    // this anyway — the reference is `ON DELETE RESTRICT` — but it would refuse with a constraint name,
    // and an operator deleting a toggle deserves to be told which code still flips it.
    let codes = codes_flipping(&transaction, tenant, id).await?;
    if !codes.is_empty() {
        return Err(Error::Conflict(format!(
            "the toggle is still flipped by the feature code {}",
            codes.join(", ")
        )));
    }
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
