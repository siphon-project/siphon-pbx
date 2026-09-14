//! The organisation (tenant) itself: its name and its time zone.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::schedule::ZoneName;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, clean_name};

/// An organisation's own settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Organisation {
    pub name: String,
    /// The zone new schedules start in, and the zone the simulator reads clock times in.
    pub time_zone: ZoneName,
}

impl Organisation {
    pub(crate) fn cleaned(&self) -> Result<Self> {
        Ok(Self {
            name: clean_name("organisation", &self.name)?,
            time_zone: self.time_zone.clone(),
        })
    }
}

pub(crate) fn zone(stored: &str) -> Result<ZoneName> {
    ZoneName::new(stored).map_err(|error| Error::Corrupt {
        what: "time zone",
        reason: error.to_string(),
    })
}

/// The organisation's settings.
pub async fn get(database: &Database, tenant: &TenantId) -> Result<Organisation> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT name, time_zone FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    Ok(Organisation {
        name: row.get(0),
        time_zone: zone(row.get(1))?,
    })
}

/// Change the organisation's settings.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    organisation: &Organisation,
) -> Result<Organisation> {
    let organisation = organisation.cleaned()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let updated = transaction
        .execute(
            "UPDATE tenants SET name = $2, time_zone = $3 WHERE id = $1::text::uuid",
            &[
                &tenant.as_str(),
                &organisation.name,
                &organisation.time_zone.as_str(),
            ],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("organisation"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "organisation.updated",
        &organisation.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(organisation)
}
