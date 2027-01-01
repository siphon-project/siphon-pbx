//! The numbers an organisation owns: a list of its own, one entry per number or per block of consecutive
//! numbers, each optionally assigned to a trunk.
//!
//! **A number used to exist only as a claim by a flow**, so a trunk could not be given a number of its own and
//! an extension's outbound caller ID had to be a number some flow happened to claim, real or not. The list
//! is what the rest answers to now: a flow may claim only numbers in it (the flow validator, through
//! [`siphon_pbx_flow::directory::OwnedNumbers`], and again at publish), an extension's caller ID is chosen
//! from it, and a trunk presents one of the numbers assigned to it.
//!
//! **The span model is the blocks' own.** An entry is the half-open span of its numbers' values, 7 to 15
//! digits and none starting with `0` (see [`NumericNumber`]), so both spellings of a number read as one and
//! no number is held twice on the system (an exclusion constraint). A number the list cannot hold, a short
//! one or one with a leading `0`, is not an outbound caller ID and is not held to the list when a flow claims
//! it.
//!
//! **Removing and reassigning.** An entry a live flow claims a number of, or an extension uses as its
//! outbound caller ID, cannot be removed: the refusal names which, because the claim would otherwise point at
//! a number the organisation no longer owns. A trunk's presented number that an entry's removal or
//! reassignment leaves outside the trunk's own numbers is cleared, in the same transaction and recorded in the
//! audit log: it is the trunk's own setting and the fall-back is what every trunk did before it had one (the
//! carrier picks), so refusing would only make the administrator unset it first.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::directory::OwnedNumbers;
use siphon_pbx_flow::model::{NumberRange, NumericNumber};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, is_exclusion_violation};
use crate::trunks::{self, Trunk};
use crate::{OrganisationNumberId, TenantId, TrunkId, is_uuid};

/// The longest label, in characters. The database holds the same limit.
pub const MAX_LABEL_CHARS: usize = 100;

/// An entry of the list as read back: one number or a block, written with a leading `+`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationNumber {
    pub id: OrganisationNumberId,
    /// The first number of the entry, `+` and digits.
    pub from: String,
    /// The last number of the entry, which it includes. The same as `from` for a single number.
    pub to: String,
    pub label: Option<String>,
    /// The trunk it is assigned to, if one.
    pub trunk: Option<TrunkId>,
    pub created_at: jiff::Timestamp,
}

/// An entry as written. A single number leaves `to` out.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NumberEntry {
    pub from: String,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub trunk: Option<TrunkId>,
}

const COLUMNS: &str = "organisation_numbers.id::text, lower(organisation_numbers.span)::text,
    (upper(organisation_numbers.span) - 1)::text, organisation_numbers.label,
    organisation_numbers.trunk_id::text, organisation_numbers.created_at";

fn from_row(row: &tokio_postgres::Row) -> Result<OrganisationNumber> {
    Ok(OrganisationNumber {
        id: OrganisationNumberId::new(row.get::<_, String>(0)),
        from: format!("+{}", row.get::<_, String>(1)),
        to: format!("+{}", row.get::<_, String>(2)),
        label: row.get(3),
        trunk: row.get::<_, Option<String>>(4).map(TrunkId::new),
        created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(5))?,
    })
}

fn check_id(id: &OrganisationNumberId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("number"))
    }
}

/// The organisation's entries, in number order.
pub async fn list(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Vec<OrganisationNumber>> {
    client
        .query(
            &format!(
                "SELECT {COLUMNS} FROM organisation_numbers
                 WHERE tenant_id = $1::text::uuid ORDER BY span"
            ),
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(from_row)
        .collect()
}

/// An entry as a picker needs it: the numbers and nothing else, no label and no trunk. What the designer's
/// choices and the MCP directory offer a member or a token that holds only the flows section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NumberChoice {
    pub from: String,
    pub to: String,
}

/// The organisation's numbers as pickers read them, in number order.
pub async fn choices(client: &impl GenericClient, tenant: &TenantId) -> Result<Vec<NumberChoice>> {
    Ok(list(client, tenant)
        .await?
        .into_iter()
        .map(|entry| NumberChoice {
            from: entry.from,
            to: entry.to,
        })
        .collect())
}

/// What the organisation owns, in the form the flow validator reads.
pub async fn owned(client: &impl GenericClient, tenant: &TenantId) -> Result<OwnedNumbers> {
    let rows = client
        .query(
            "SELECT lower(span), upper(span) - 1 FROM organisation_numbers
             WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(OwnedNumbers::new(
        rows.iter()
            .map(|row| (row.get::<_, i64>(0), row.get::<_, i64>(1))),
    ))
}

/// The numbers assigned to each of the organisation's trunks, in the form the flow executor reads them: the
/// ones a trunk is delivered and presents. A number assigned to no trunk is in no trunk's list.
pub async fn by_trunk(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<std::collections::BTreeMap<TrunkId, OwnedNumbers>> {
    let rows = client
        .query(
            "SELECT trunk_id::text, lower(span), upper(span) - 1 FROM organisation_numbers
             WHERE tenant_id = $1::text::uuid AND trunk_id IS NOT NULL",
            &[&tenant.as_str()],
        )
        .await?;
    let mut blocks: std::collections::BTreeMap<TrunkId, Vec<(i64, i64)>> =
        std::collections::BTreeMap::new();
    for row in &rows {
        blocks
            .entry(TrunkId::new(row.get::<_, String>(0)))
            .or_default()
            .push((row.get(1), row.get(2)));
    }
    Ok(blocks
        .into_iter()
        .map(|(trunk, blocks)| (trunk, OwnedNumbers::new(blocks)))
        .collect())
}

/// Whether `number` is one of the organisation's own numbers, under either E.164 spelling. `false` for a
/// number the list cannot hold.
pub async fn owns(client: &impl GenericClient, tenant: &TenantId, number: &str) -> Result<bool> {
    let Some(number) = NumericNumber::parse(number) else {
        return Ok(false);
    };
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM organisation_numbers
                            WHERE tenant_id = $1::text::uuid AND span @> $2::bigint)",
            &[&tenant.as_str(), &number.value],
        )
        .await?
        .get(0))
}

/// The organisation that owns `number`, whichever spelling it is written in and whether the organisation
/// holds it on its own or inside a block. Numbers are unique across the whole system, so there is at most
/// one. `None` for a number nobody owns and for one the list cannot hold.
pub async fn owner(client: &impl GenericClient, number: &str) -> Result<Option<TenantId>> {
    let Some(number) = NumericNumber::parse(number) else {
        return Ok(None);
    };
    Ok(client
        .query_opt(
            "SELECT tenant_id::text FROM organisation_numbers WHERE span @> $1::bigint LIMIT 1",
            &[&number.value],
        )
        .await?
        .map(|row| TenantId::new(row.get::<_, String>(0))))
}

fn checked_label(label: Option<&str>) -> Result<Option<String>> {
    let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) else {
        return Ok(None);
    };
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(Error::Invalid(format!(
            "a label is at most {MAX_LABEL_CHARS} characters"
        )));
    }
    Ok(Some(label.to_owned()))
}

/// The entry's first and last value, refusing what is not one number or a block of them.
fn checked_span(entry: &NumberEntry) -> Result<(i64, i64)> {
    let range = NumberRange {
        from: entry.from.trim().to_owned(),
        to: entry.to.as_deref().unwrap_or(&entry.from).trim().to_owned(),
    };
    let (first, last) = range.bounds().map_err(|fault| {
        Error::Invalid(format!(
            "{}-{} is not a number or a block: {fault}",
            range.from, range.to
        ))
    })?;
    Ok((first.value, last.value))
}

async fn ensure_trunk(
    client: &impl GenericClient,
    tenant: &TenantId,
    trunk: &TrunkId,
) -> Result<()> {
    if is_uuid(trunk.as_str())
        && client
            .query_opt(
                "SELECT 1 FROM trunks WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[&tenant.as_str(), &trunk.as_str()],
            )
            .await?
            .is_some()
    {
        Ok(())
    } else {
        Err(Error::NotFound("trunk"))
    }
}

/// Add a number or a block of consecutive numbers to the organisation, optionally assigned to a trunk of its
/// own. Refused if any number in it is already held, by this organisation or any other on the system.
pub async fn add(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    entry: &NumberEntry,
) -> Result<OrganisationNumber> {
    let (first, last) = checked_span(entry)?;
    let label = checked_label(entry.label.as_deref())?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    if let Some(trunk) = &entry.trunk {
        ensure_trunk(&transaction, tenant, trunk).await?;
    }
    let trunk = entry.trunk.as_ref().map(TrunkId::as_str);
    let row = transaction
        .query_one(
            "INSERT INTO organisation_numbers (tenant_id, trunk_id, span, label)
             VALUES ($1::text::uuid, $2::text::uuid, int8range($3::bigint, $4::bigint + 1, '[)'), $5)
             RETURNING id::text, lower(span)::text, (upper(span) - 1)::text, label, trunk_id::text,
                       created_at",
            &[&tenant.as_str(), &trunk, &first, &last, &label],
        )
        .await
        .map_err(|error| {
            if is_exclusion_violation(&error) {
                Error::Conflict(format!(
                    "{} is already held: a number belongs to one organisation, once",
                    describe(first, last)
                ))
            } else {
                Error::Database(error)
            }
        })?;
    let added = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "number.added",
        &describe(first, last),
    )
    .await?;
    transaction.commit().await?;
    Ok(added)
}

fn describe(first: i64, last: i64) -> String {
    if first == last {
        format!("+{first}")
    } else {
        format!("+{first}-+{last}")
    }
}

/// Clear the presented number of every trunk of `tenant` that no longer holds it among its own numbers,
/// returning the trunks it cleared.
async fn clear_stranded_presented_numbers(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Vec<String>> {
    Ok(client
        .query(
            "UPDATE trunks SET presented_number = NULL
             WHERE tenant_id = $1::text::uuid AND presented_number IS NOT NULL
               AND NOT EXISTS (
                   SELECT 1 FROM organisation_numbers
                   WHERE organisation_numbers.tenant_id = trunks.tenant_id
                     AND organisation_numbers.trunk_id = trunks.id
                     AND organisation_numbers.span @>
                         regexp_replace(trunks.presented_number, '^\\+', '')::bigint)
             RETURNING name",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

/// Assign an entry to one of the organisation's trunks, or with `None` to none. Clears the presented number of
/// the trunk that loses a number it presented.
pub async fn assign(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &OrganisationNumberId,
    trunk: Option<&TrunkId>,
) -> Result<OrganisationNumber> {
    change(database, by, tenant, id, Some(trunk), None).await
}

/// What an operator changes about an entry in one request: the trunk it is assigned to and its label. What is
/// left out stays as it is, and the flow the number is attached to is no part of it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Amendment {
    /// Move the entry to this trunk of the organisation.
    #[serde(default)]
    pub trunk_id: Option<TrunkId>,
    /// The new label; an empty one takes the label off.
    #[serde(default)]
    pub label: Option<String>,
}

/// Move an entry to another trunk and/or relabel it, in one transaction: the entry keeps its id and its
/// number, so the organisation owns the number throughout and a flow that claims it is untouched. A trunk that
/// loses a number it presented stops presenting it, as for [`assign`]. Nothing at all to change is refused.
pub async fn amend(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &OrganisationNumberId,
    amendment: &Amendment,
) -> Result<OrganisationNumber> {
    if amendment.trunk_id.is_none() && amendment.label.is_none() {
        return Err(Error::Invalid(
            "give a trunk_id, a label, or both: there is nothing to change".to_owned(),
        ));
    }
    let label = match amendment.label.as_deref() {
        Some(text) => Some(checked_label(Some(text))?),
        None => None,
    };
    change(
        database,
        by,
        tenant,
        id,
        amendment.trunk_id.as_ref().map(Some),
        label,
    )
    .await
}

/// The one write of an entry's trunk and label. `trunk` and `label` are `None` to leave the column as it is,
/// and `Some(None)` to clear it.
async fn change(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &OrganisationNumberId,
    trunk: Option<Option<&TrunkId>>,
    label: Option<Option<String>>,
) -> Result<OrganisationNumber> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    if let Some(Some(trunk)) = trunk {
        ensure_trunk(&transaction, tenant, trunk).await?;
    }
    let change_trunk = trunk.is_some();
    let trunk_text = trunk.flatten().map(TrunkId::as_str);
    let change_label = label.is_some();
    let label_text = label.flatten();
    let row = transaction
        .query_opt(
            "UPDATE organisation_numbers
                SET trunk_id = CASE WHEN $3 THEN $4::text::uuid ELSE trunk_id END,
                    label = CASE WHEN $5 THEN $6 ELSE label END
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING id::text, lower(span)::text, (upper(span) - 1)::text, label, trunk_id::text,
                       created_at",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &change_trunk,
                &trunk_text,
                &change_label,
                &label_text,
            ],
        )
        .await?
        .ok_or(Error::NotFound("number"))?;
    let changed = from_row(&row)?;
    let cleared = clear_stranded_presented_numbers(&transaction, tenant).await?;
    let (action, detail) = match (change_trunk, change_label) {
        (true, false) => (
            "number.assigned",
            format!(
                "{} to {}",
                describe_entry(&changed),
                trunk_text.unwrap_or("no trunk")
            ),
        ),
        _ => (
            "number.amended",
            format!(
                "{}: trunk {}, label {}",
                describe_entry(&changed),
                changed.trunk.as_ref().map_or("none", TrunkId::as_str),
                changed.label.as_deref().unwrap_or("none")
            ),
        ),
    };
    audit::record(&transaction, Some(tenant), by, action, &detail).await?;
    record_cleared(&transaction, tenant, by, &cleared).await?;
    transaction.commit().await?;
    Ok(changed)
}

fn describe_entry(entry: &OrganisationNumber) -> String {
    if entry.from == entry.to {
        entry.from.clone()
    } else {
        format!("{}-{}", entry.from, entry.to)
    }
}

async fn record_cleared(
    client: &impl GenericClient,
    tenant: &TenantId,
    by: Actor<'_>,
    trunks: &[String],
) -> Result<()> {
    for name in trunks {
        audit::record(
            client,
            Some(tenant),
            by,
            "trunk.presented_number_cleared",
            name,
        )
        .await?;
    }
    Ok(())
}

/// Remove an entry. Refused while a live flow claims a number the organisation would no longer own, or an
/// extension uses one of its numbers as its outbound caller ID, or the organisation takes WhatsApp calls on
/// one; the message says which.
pub async fn remove(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &OrganisationNumberId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Exclusive, so a flow publish or an extension's caller ID being set, which hold the row shared for
    // their own check, is waited for and then sees the entry gone.
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let row = transaction
        .query_opt(
            "DELETE FROM organisation_numbers
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING lower(span), upper(span) - 1",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("number"))?;
    let (first, last): (i64, i64) = (row.get(0), row.get(1));
    let remaining = owned(&transaction, tenant).await?;
    ensure_nothing_stranded(&transaction, tenant, &remaining, first, last).await?;
    let cleared = clear_stranded_presented_numbers(&transaction, tenant).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "number.removed",
        &describe(first, last),
    )
    .await?;
    record_cleared(&transaction, tenant, by, &cleared).await?;
    transaction.commit().await?;
    Ok(())
}

/// Refuse the removal of `first` to `last` if a live flow claims, or an extension presents, a number in it
/// that `remaining` does not hold.
async fn ensure_nothing_stranded(
    client: &impl GenericClient,
    tenant: &TenantId,
    remaining: &OwnedNumbers,
    first: i64,
    last: i64,
) -> Result<()> {
    let single_claims = client
        .query(
            "SELECT flows.name, flow_numbers.number FROM flow_numbers
             JOIN flows ON flows.id = flow_numbers.flow_id
             WHERE flow_numbers.tenant_id = $1::text::uuid
               AND flow_numbers.number ~ '^\\+?[1-9][0-9]{6,14}$'
               AND regexp_replace(flow_numbers.number, '^\\+', '')::bigint BETWEEN $2::bigint AND $3::bigint
             ORDER BY flow_numbers.number",
            &[&tenant.as_str(), &first, &last],
        )
        .await?;
    for row in &single_claims {
        let number: String = row.get(1);
        if remaining.owns(&number) == Some(false) {
            return Err(Error::Conflict(format!(
                "{number} is claimed by flow \u{201c}{}\u{201d}; remove it there first",
                row.get::<_, String>(0)
            )));
        }
    }
    let block_claims = client
        .query(
            "SELECT flows.name, lower(flow_number_ranges.span), upper(flow_number_ranges.span) - 1
             FROM flow_number_ranges JOIN flows ON flows.id = flow_number_ranges.flow_id
             WHERE flow_number_ranges.tenant_id = $1::text::uuid
               AND flow_number_ranges.span && int8range($2::bigint, $3::bigint + 1, '[)')
             ORDER BY lower(flow_number_ranges.span)",
            &[&tenant.as_str(), &first, &last],
        )
        .await?;
    for row in &block_claims {
        let (claim_first, claim_last): (i64, i64) = (row.get(1), row.get(2));
        if !remaining.covers(claim_first, claim_last) {
            return Err(Error::Conflict(format!(
                "the block +{claim_first}-+{claim_last} is claimed by flow \u{201c}{}\u{201d}; remove it there first",
                row.get::<_, String>(0)
            )));
        }
    }
    let callers = client
        .query(
            "SELECT number, outbound_caller_id FROM extensions
             WHERE tenant_id = $1::text::uuid AND outbound_caller_id ~ '^\\+?[1-9][0-9]{6,14}$'
             ORDER BY number",
            &[&tenant.as_str()],
        )
        .await?;
    for row in &callers {
        let caller_id: String = row.get(1);
        let within = NumericNumber::parse(&caller_id)
            .is_some_and(|number| first <= number.value && number.value <= last);
        if within && remaining.owns(&caller_id) == Some(false) {
            return Err(Error::Conflict(format!(
                "{caller_id} is the outbound caller ID of extension {}; change that first",
                row.get::<_, String>(0)
            )));
        }
    }
    for number in crate::whatsapp::within(client, tenant, first, last).await? {
        if remaining.owns(&number) == Some(false) {
            return Err(Error::Conflict(format!(
                "{number} takes WhatsApp calls; stop that under WhatsApp first"
            )));
        }
    }
    Ok(())
}

/// Say which of the trunk's own numbers a call out over it shows when a flow's caller ID is "the trunk's own
/// number", or with `None` that it shows none and the carrier picks.
///
/// **Refused unless the number lies inside a number or block assigned to this trunk**, so a trunk cannot
/// present a number it was never given, or one assigned to another trunk. The number is kept as written, and
/// either E.164 spelling is accepted.
pub async fn set_presented_number(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    trunk: &TrunkId,
    number: Option<&str>,
) -> Result<Trunk> {
    let number = number.map(str::trim).filter(|number| !number.is_empty());
    let value = match number {
        Some(number) => Some(NumericNumber::parse(number).ok_or_else(|| {
            Error::Invalid(format!(
                "{number} is not a number a trunk can present: use 7 to 15 digits, not starting with 0, \
                 optionally with a leading +"
            ))
        })?),
        None => None,
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    ensure_trunk(&transaction, tenant, trunk).await?;
    if let (Some(number), Some(value)) = (number, value) {
        let held = transaction
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM organisation_numbers
                                WHERE tenant_id = $1::text::uuid AND trunk_id = $2::text::uuid
                                  AND span @> $3::bigint)",
                &[&tenant.as_str(), &trunk.as_str(), &value.value],
            )
            .await?
            .get::<_, bool>(0);
        if !held {
            return Err(Error::Invalid(format!(
                "{number} is not one of this trunk's own numbers: assign it to the trunk first"
            )));
        }
    }
    transaction
        .execute(
            "UPDATE trunks SET presented_number = $3, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &trunk.as_str(), &number],
        )
        .await?;
    let updated = trunks::fetch(&transaction, tenant, trunk).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "trunk.presented_number_set",
        &format!(
            "{} to {}",
            updated.name,
            number.unwrap_or("the carrier's choice")
        ),
    )
    .await?;
    transaction.commit().await?;
    Ok(updated)
}
