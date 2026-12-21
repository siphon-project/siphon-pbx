//! WhatsApp Business Calling: the numbers an organisation takes WhatsApp calls on.
//!
//! Meta delivers every business number's calls from one shared set of networks (`config::WhatsAppConfig`)
//! to the deployment's one SIP TLS listener, and names the number in the Request-URI. Nothing else says
//! which organisation a call is for, so the number is unique across the deployment and it has to be one the
//! organisation owns (`numbers`): an organisation cannot take calls on a number it does not hold. See
//! migration 0157 for why that is checked here and not by a foreign key.

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor, SecretAuthority};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::trunks::{DigestAccount, Password};
use crate::{TenantId, is_uuid, numbers};
use siphon_pbx_flow::model::NumericNumber;

const SEALED_TABLE: &str = "whatsapp_numbers";
const SEALED_COLUMN: &str = "password";
/// The longest SIP password accepted. Meta's are short generated strings; this only keeps a pasted
/// document out of a sealed column.
const MAX_PASSWORD_BYTES: usize = 256;

/// A number an organisation takes WhatsApp calls on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WhatsAppNumber {
    /// The business number, E.164, `+` and digits.
    pub number: String,
    pub created_at: jiff::Timestamp,
    /// Whether Meta's SIP password for the number is stored, which is what lets the number place calls to
    /// WhatsApp users and not only take them. The password itself is never returned.
    pub has_password: bool,
}

/// The digest username Meta expects for a business number.
///
/// Meta's SIP guide requires the digest `username` to match the user part of the From, "the fully normalized
/// business phone number", and its example answers a challenge for `From: sip:+12145551869@...` with
/// `username="12145551869"`: the digits without the `+`, which stays in the URIs only. Stored numbers are E.164
/// with the `+` ([`check_number`]), so it is dropped here, the one place the username is made.
pub fn digest_username(number: &str) -> String {
    number.strip_prefix('+').unwrap_or(number).to_owned()
}

/// What a call placed from a business number has to work with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundAccount {
    /// The organisation has not bound this number to WhatsApp (or has unbound it since a flow named it).
    NotBound,
    /// The number takes WhatsApp calls but holds no SIP password, so it cannot place one.
    NoPassword,
    /// The number can place calls with these credentials.
    Ready(DigestAccount),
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
            "SELECT number, created_at, password IS NOT NULL FROM whatsapp_numbers
             WHERE tenant_id = $1::text::uuid ORDER BY length(number), number",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(WhatsAppNumber {
                number: row.get(0),
                created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(1))?,
                has_password: row.get(2),
            })
        })
        .collect()
}

/// The organisation's business numbers that can place calls to WhatsApp users: bound, with a SIP password
/// stored. What the flow's directory is told, so a dial out from any other number takes its `no_route` port
/// without a lookup of its own.
pub async fn placing_calls(database: &Database, tenant: &TenantId) -> Result<Vec<String>> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    Ok(connection
        .query(
            "SELECT number FROM whatsapp_numbers
             WHERE tenant_id = $1::text::uuid AND password IS NOT NULL ORDER BY number",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect())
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

/// Bind one of the organisation's own numbers to take WhatsApp calls, and optionally store the SIP password
/// Meta issued for it, which is what lets the number place calls as well. Binding a number the organisation
/// already has bound is accepted; without a `password` it changes nothing, and a password sent replaces the
/// one held.
///
/// **Refused** when the organisation does not own the number ([`Error::Invalid`]), when another
/// organisation has bound it ([`Error::Conflict`]), when the password is empty, over long or holds a control
/// character ([`Error::Invalid`]), and when there is no master key to seal it under ([`Error::Conflict`]).
/// Ownership is read under a share lock on the organisation's row, which `numbers::remove` takes
/// exclusively, so a number cannot be removed from the organisation between the check and the write.
///
/// The password is sealed to the number's row and appears nowhere else: not in the audit entry (which names
/// the number and the fact), not in an error, not in a log.
pub async fn bind(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    number: &str,
    password: Option<&Password>,
) -> Result<WhatsAppNumber> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let number = check_number(number)?;
    // Sealed before anything is locked: a password that cannot be sealed fails with nothing held.
    let sealed = password
        .map(|password| {
            checked_password(password)?;
            seal_password(sealing_key(key)?, &number, password)
        })
        .transpose()?;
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
            "SELECT tenant_id::text, created_at, password IS NOT NULL FROM whatsapp_numbers
             WHERE number = $1 FOR UPDATE",
            &[&number],
        )
        .await?;
    if let Some(row) = existing {
        if row.get::<_, String>(0) != tenant.as_str() {
            return Err(Error::Conflict(format!(
                "{number} is already taking WhatsApp calls for another organisation"
            )));
        }
        let holds_one: bool = row.get(2);
        secrets.may_write("the WhatsApp number", holds_one, sealed.is_some(), false)?;
        if let Some(sealed) = &sealed {
            transaction
                .execute(
                    "UPDATE whatsapp_numbers SET password = $2 WHERE number = $1",
                    &[&number, sealed],
                )
                .await?;
            audit::record(
                &transaction,
                Some(tenant),
                by,
                "whatsapp_number.password_set",
                &number,
            )
            .await?;
            transaction.commit().await?;
        }
        return Ok(WhatsAppNumber {
            number,
            created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(1))?,
            has_password: holds_one || sealed.is_some(),
        });
    }
    secrets.may_write("the WhatsApp number", false, sealed.is_some(), false)?;
    let row = transaction
        .query_one(
            "INSERT INTO whatsapp_numbers (number, tenant_id, password)
             VALUES ($1, $2::text::uuid, $3) RETURNING created_at",
            &[&number, &tenant.as_str(), &sealed],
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
    if sealed.is_some() {
        audit::record(
            &transaction,
            Some(tenant),
            by,
            "whatsapp_number.password_set",
            &number,
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(WhatsAppNumber {
        number,
        created_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(0))?,
        has_password: sealed.is_some(),
    })
}

/// What a call placed from `number` of `tenant` has to work with: the credentials Meta's challenge is
/// answered with, or why there are none. The password is opened here, for one call, and goes nowhere but
/// the leg.
///
/// An error is a stored password that will not open (a changed master key, a damaged row), which is
/// [`Error::Corrupt`] and names neither the password nor the key.
pub async fn outbound_account(
    database: &Database,
    key: &MasterKey,
    tenant: &TenantId,
    number: &str,
) -> Result<OutboundAccount> {
    if !is_uuid(tenant.as_str()) {
        return Ok(OutboundAccount::NotBound);
    }
    let Ok(number) = check_number(number) else {
        return Ok(OutboundAccount::NotBound);
    };
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT password FROM whatsapp_numbers WHERE number = $1 AND tenant_id = $2::text::uuid",
            &[&number, &tenant.as_str()],
        )
        .await?
    else {
        return Ok(OutboundAccount::NotBound);
    };
    let Some(sealed) = row.get::<_, Option<Vec<u8>>>(0) else {
        return Ok(OutboundAccount::NoPassword);
    };
    let corrupt = |reason: String| Error::Corrupt {
        what: "WhatsApp number",
        reason,
    };
    let opened = seal::open(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, &number),
        &sealed,
    )
    .map_err(|error| corrupt(format!("its password will not open: {error}")))?;
    let password =
        String::from_utf8(opened).map_err(|_| corrupt("its password is not text".to_owned()))?;
    Ok(OutboundAccount::Ready(DigestAccount {
        username: digest_username(&number),
        password,
        // Meta's challenge names its own realm; any is answered.
        realm: None,
    }))
}

/// What a SIP password may be: Meta's are generated strings, so anything empty, over long or with a control
/// character is a paste gone wrong. Never trimmed: a space is part of a password.
fn checked_password(password: &Password) -> Result<()> {
    let text = password.expose();
    if text.is_empty() {
        return Err(Error::Invalid(
            "the SIP password is empty: paste the one Meta issued for this number".to_owned(),
        ));
    }
    if text.len() > MAX_PASSWORD_BYTES {
        return Err(Error::Invalid(format!(
            "the SIP password is longer than {MAX_PASSWORD_BYTES} bytes, which no Meta password is"
        )));
    }
    if text.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "the SIP password holds a control character, so it was not pasted as it was issued"
                .to_owned(),
        ));
    }
    Ok(())
}

/// The key a WhatsApp number's password is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a WhatsApp number's SIP password cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal a number's password to its row.
fn seal_password(key: &MasterKey, number: &str, password: &Password) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, number),
        password.expose().as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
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

    #[test]
    fn the_digest_username_is_the_business_number_without_its_plus() {
        // Meta's SIP guide: `Proxy-Authorization: Digest username="12145551869", realm="wa.meta.vc"` for a
        // business presenting `From: sip:+12145551869@...`. The `+` stays in the URI only.
        assert_eq!(digest_username("+15550100123"), "15550100123");
    }
}
