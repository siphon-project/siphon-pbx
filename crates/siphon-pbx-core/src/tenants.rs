//! Organisations as an operator creates them. An organisation's own settings live in
//! [`crate::organisation`], its hostnames in [`crate::hostnames`].

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::organisation::Organisation;

/// Create an organisation with no administrator and no hostname yet. The operator gives it a
/// hostname, then invites its first administrator.
pub async fn create(database: &Database, organisation: &Organisation) -> Result<TenantId> {
    let organisation = organisation.cleaned()?;
    let connection = database.get().await?;
    let id: String = connection
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ($1, $2) RETURNING id::text",
            &[&organisation.name, &organisation.time_zone.as_str()],
        )
        .await?
        .get(0);
    Ok(TenantId::new(id))
}
