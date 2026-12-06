//! The organisation (tenant) itself: its name and its time zone.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, parse_stored, to_stored};
use crate::{FlowId, TenantId, clean_name};
use tokio_postgres::GenericClient;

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

/// How the organisation's people dial, or `None` until an administrator has said.
///
/// Kept apart from [`Organisation`], which is also built for an invite page and for the operator's
/// list, neither of which reads this column: a struct that carried it would answer `None` there and
/// be believed.
pub async fn dialling_plan(database: &Database, tenant: &TenantId) -> Result<Option<NumberPlan>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT dialling_plan::text FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    row.get::<_, Option<String>>(0)
        .map(|json| parse_stored("dialling plan", &json))
        .transpose()
}

/// The flow a call one of the organisation's own phones places runs, or `None` until an
/// administrator has chosen one. Without it the organisation places no outbound calls.
pub async fn outbound_flow(database: &Database, tenant: &TenantId) -> Result<Option<FlowId>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT outbound_flow_id::text FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    Ok(row.get::<_, Option<String>>(0).map(FlowId::new))
}

/// The flow a call placed from `extension` runs: the extension's own when it names one, else the
/// organisation's ([`outbound_flow`]); `None` when neither is set.
///
/// An extension that names a flow never falls back to the organisation's when its own cannot run (never
/// published): the caller finds the flow named here and refuses the call, because falling back would lift the
/// restriction the flow exists to express.
pub async fn outbound_flow_for(
    database: &Database,
    tenant: &TenantId,
    extension: &ExtensionId,
) -> Result<Option<FlowId>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT COALESCE(extensions.outbound_flow_id, tenants.outbound_flow_id)::text
             FROM tenants
             LEFT JOIN extensions ON extensions.tenant_id = tenants.id AND extensions.number = $2
             WHERE tenants.id = $1::text::uuid",
            &[&tenant.as_str(), &extension.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    Ok(row.get::<_, Option<String>>(0).map(FlowId::new))
}

/// Choose the flow outbound calls run, or take it away with `None`.
pub async fn set_outbound_flow(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    flow: Option<&FlowId>,
) -> Result<Option<FlowId>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored = set_outbound_flow_in(&transaction, by, tenant, flow).await?;
    transaction.commit().await?;
    Ok(stored)
}

/// [`set_outbound_flow`] inside a transaction the caller holds and commits.
pub(crate) async fn set_outbound_flow_in(
    transaction: &impl GenericClient,
    by: Actor<'_>,
    tenant: &TenantId,
    flow: Option<&FlowId>,
) -> Result<Option<FlowId>> {
    // Only this organisation's own flow. The foreign key alone would take anybody's, and an outbound
    // flow belonging to another organisation would place these calls through their trunks.
    let updated = transaction
        .execute(
            "UPDATE tenants SET outbound_flow_id = (
                 SELECT id FROM flows
                 WHERE id = $2::text::uuid AND tenant_id = $1::text::uuid
             )
             WHERE id = $1::text::uuid",
            &[&tenant.as_str(), &flow.map(FlowId::as_str)],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("organisation"));
    }
    let stored = transaction
        .query_one(
            "SELECT outbound_flow_id::text FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .get::<_, Option<String>>(0)
        .map(FlowId::new);
    // Asked for one and got none: it was not this organisation's flow, or it does not exist.
    if flow.is_some() && stored.is_none() {
        return Err(Error::NotFound("flow"));
    }
    audit::record(
        transaction,
        Some(tenant),
        by,
        "organisation.outbound_flow_set",
        stored.as_ref().map_or("none", FlowId::as_str),
    )
    .await?;
    Ok(stored)
}

/// A plan as it is stored, once [`NumberPlan::check`] has accepted it. Refused as invalid, naming the field
/// the API reads it from, so a request that carries an unusable plan is told which part of it to fix.
pub(crate) fn stored_plan(plan: &NumberPlan) -> Result<String> {
    plan.check()
        .map_err(|error| Error::Invalid(format!("dialling_plan: {error}")))?;
    to_stored("dialling plan", plan)
}

/// Set the organisation's dialling conventions, or replace them. There is no way to clear them: an organisation
/// is created with a plan and keeps one, and one created before that was required can be given one here.
pub async fn set_dialling_plan(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    plan: &NumberPlan,
) -> Result<NumberPlan> {
    let stored = stored_plan(plan)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let updated = transaction
        .execute(
            "UPDATE tenants SET dialling_plan = $2::text::jsonb WHERE id = $1::text::uuid",
            &[&tenant.as_str(), &stored],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("organisation"));
    }
    // An emergency number that is already an extension would ring that extension instead of reaching the
    // emergency services (see `extensions::refuse_emergency_numbers`, the check the other way round).
    // Checked with the row updated above locked, so an extension being created at the same moment waits.
    let taken: Option<String> = transaction
        .query_opt(
            "SELECT number FROM extensions
             WHERE tenant_id = $1::text::uuid AND number = ANY($2)
             ORDER BY length(number), number LIMIT 1",
            &[&tenant.as_str(), &plan.emergency_numbers],
        )
        .await?
        .map(|row| row.get(0));
    if let Some(number) = taken {
        return Err(Error::Invalid(format!(
            "plan: emergency number {number} is extension {number} of this organisation, and dialling \
             it would ring that extension; give the extension another number first"
        )));
    }
    // A longest extension number shorter than an extension that exists would stop that extension being
    // read as one: its number would classify as a number to dial out.
    let too_long: Option<String> = transaction
        .query_opt(
            "SELECT number FROM extensions
             WHERE tenant_id = $1::text::uuid AND length(number) > $2
             ORDER BY length(number) DESC, number LIMIT 1",
            &[&tenant.as_str(), &(plan.extension_digits as i32)],
        )
        .await?
        .map(|row| row.get(0));
    if let Some(number) = too_long {
        return Err(Error::Invalid(format!(
            "dialling_plan: extension_digits is {}, but extension {number} of this organisation has {} \
             digits; give that extension a shorter number first, or allow longer extension numbers",
            plan.extension_digits,
            number.len()
        )));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "organisation.dialling_plan_updated",
        &plan.country_code,
    )
    .await?;
    transaction.commit().await?;
    Ok(plan.clone())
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
