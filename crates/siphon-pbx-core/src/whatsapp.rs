//! WhatsApp Business Calling: the numbers an organisation takes WhatsApp calls on.
//!
//! Meta delivers every business number's calls from one shared set of networks (`config::WhatsAppConfig`)
//! to the deployment's one SIP TLS listener, and names the number in the Request-URI. Nothing else says
//! which organisation a call is for, so the number is unique across the deployment and it has to be one the
//! organisation owns (`numbers`): an organisation cannot take calls on a number it does not hold. See
//! migration 0157 for why that is checked here and not by a foreign key.

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::{TenantId, is_uuid, numbers};
use siphon_pbx_flow::model::NumericNumber;

/// A number an organisation takes WhatsApp calls on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WhatsAppNumber {
    /// The business number, E.164, `+` and digits.
    pub number: String,
    pub created_at: jiff::Timestamp,
}

/// A WhatsApp business number as it is stored: `+` and 7 to 15 digits, the first not 0, with the visual
/// separators RFC 3966 allows removed. The range an organisation's own numbers are held in
/// (`numbers`), because a WhatsApp number must be one of them.
pub fn check_number(text: &str) -> Result<String> {
    let trimmed = text.trim();
    let refused = || {
        Error::Invalid(format!(
            "{trimmed:?} is not a WhatsApp business number: give + and the full international number, 7 to 15 digits"
        ))
    };
    let canonical = crate::ims_lines::e164(trimmed).ok_or_else(refused)?;
    NumericNumber::parse(&canonical).ok_or_else(refused)?;
    Ok(canonical)
}

/// The number a call's Request-URI names, in the form it is stored, or `None` when it is no number a
/// business could hold: what a lookup by the dialled number reads, so a call to a short or malformed
/// number is simply nobody's. The leading `+` is optional, as Meta may deliver the digits alone.
pub fn delivered_number(delivered: &str) -> Option<String> {
    siphon_pbx_flow::numbers::delivered_e164(None, delivered)
        .filter(|number| NumericNumber::parse(number).is_some())
}

/// Every WhatsApp number of an organisation, in number order.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<WhatsAppNumber>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    connection
        .query(
            "SELECT number, created_at FROM whatsapp_numbers
             WHERE tenant_id = $1::text::uuid ORDER BY length(number), number",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(WhatsAppNumber {
                number: row.get(0),
                created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(1))?,
            })
        })
        .collect()
}

/// The organisation a WhatsApp call to `number` is for, if any organisation has bound it: what a call from
/// Meta's networks is resolved by. `None` for a number nobody bound and for one that is no number.
pub async fn by_number(database: &Database, number: &str) -> Result<Option<TenantId>> {
    let Some(number) = delivered_number(number) else {
        return Ok(None);
    };
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT tenant_id::text FROM whatsapp_numbers WHERE number = $1",
            &[&number],
        )
        .await?
        .map(|row| TenantId::new(row.get::<_, String>(0))))
}

/// Bind one of the organisation's own numbers to take WhatsApp calls. Binding a number the organisation
/// already has bound is accepted and changes nothing.
///
/// **Refused** when the organisation does not own the number ([`Error::Invalid`]) and when another
/// organisation has bound it ([`Error::Conflict`]). Ownership is read under a share lock on the
/// organisation's row, which `numbers::remove` takes exclusively, so a number cannot be removed from the
/// organisation between the check and the write.
pub async fn bind(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &str,
) -> Result<WhatsAppNumber> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let number = check_number(number)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    if !numbers::owns(&transaction, tenant, &number).await? {
        return Err(Error::Invalid(format!(
            "{number} is not one of this organisation's numbers: add it under Numbers first"
        )));
    }
    let existing = transaction
        .query_opt(
            "SELECT tenant_id::text, created_at FROM whatsapp_numbers WHERE number = $1",
            &[&number],
        )
        .await?;
    if let Some(row) = existing {
        if row.get::<_, String>(0) != tenant.as_str() {
            return Err(Error::Conflict(format!(
                "{number} is already taking WhatsApp calls for another organisation"
            )));
        }
        return Ok(WhatsAppNumber {
            number,
            created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(1))?,
        });
    }
    let row = transaction
        .query_one(
            "INSERT INTO whatsapp_numbers (number, tenant_id) VALUES ($1, $2::text::uuid)
             RETURNING created_at",
            &[&number, &tenant.as_str()],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{number} is already taking WhatsApp calls for another organisation")
        }))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "whatsapp_number.bound",
        &number,
    )
    .await?;
    transaction.commit().await?;
    Ok(WhatsAppNumber {
        number,
        created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(0))?,
    })
}

/// Stop taking WhatsApp calls on a number: a call to it is nobody's from then on. The number stays the
/// organisation's own.
pub async fn unbind(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &str,
) -> Result<()> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let number = check_number(number).map_err(|_| Error::NotFound("WhatsApp number"))?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "DELETE FROM whatsapp_numbers WHERE tenant_id = $1::text::uuid AND number = $2
             RETURNING number",
            &[&tenant.as_str(), &number],
        )
        .await?
        .ok_or(Error::NotFound("WhatsApp number"))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "whatsapp_number.unbound",
        &number,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// The organisation's WhatsApp numbers inside `first` to `last`, the values of a span of its own numbers:
/// what removing that span would leave taking calls on a number the organisation no longer owns.
pub(crate) async fn within(
    client: &impl GenericClient,
    tenant: &TenantId,
    first: i64,
    last: i64,
) -> Result<Vec<String>> {
    Ok(client
        .query(
            "SELECT number FROM whatsapp_numbers
             WHERE tenant_id = $1::text::uuid
               AND substr(number, 2)::bigint BETWEEN $2::bigint AND $3::bigint
             ORDER BY number",
            &[&tenant.as_str(), &first, &last],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_business_number_is_e164_in_the_range_an_organisation_holds_numbers_in() {
        for typed in [" +15550100123 ", "+1-555-010-0123", "+1(555)0100123"] {
            assert_eq!(
                check_number(typed).unwrap_or_else(|error| panic!("{typed:?}: {error}")),
                "+15550100123",
                "{typed:?}"
            );
        }
        // Too short to be held in the list, no `+`, a leading zero and a URI are not business numbers.
        for refused in [
            "",
            "+155501",
            "15550100123",
            "+05550100123",
            "tel:+15550100123",
        ] {
            assert!(
                matches!(check_number(refused), Err(Error::Invalid(_))),
                "{refused:?} was accepted"
            );
        }
    }

    #[test]
    fn a_delivered_number_reads_with_or_without_its_plus_and_never_as_a_short_number() {
        assert_eq!(
            delivered_number("15550100123").as_deref(),
            Some("+15550100123")
        );
        assert_eq!(
            delivered_number("+15550100123").as_deref(),
            Some("+15550100123")
        );
        for nobodys in ["", "201", "+201", "0155501", "sip", "1555010012x"] {
            assert_eq!(delivered_number(nobodys), None, "{nobodys:?}");
        }
    }
}
