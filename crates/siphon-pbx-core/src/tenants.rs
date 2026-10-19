//! Organisations as an operator creates and oversees them. An organisation's own settings live in
//! [`crate::organisation`], its hostnames in [`crate::hostnames`].

use std::time::SystemTime;

use serde::Serialize;
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::hostnames::Hostname;
use crate::invites::IssuedInvite;
use crate::locale::Locale;
use crate::operators::SessionOperator;
use crate::organisation::{Organisation, zone};
use crate::{TenantId, is_uuid, time};

/// An organisation as the operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tenant {
    pub id: TenantId,
    #[serde(flatten)]
    pub organisation: Organisation,
    /// The hostnames it answers on, the first first, as [`crate::hostnames::list`] orders them.
    pub hostnames: Vec<Hostname>,
    /// The realm its phones register in, once the operator has given it one.
    pub sip_domain: Option<Hostname>,
    /// The IMS home domain its public identities are in, when it is served through an IMS core. What an
    /// IMS URI the PBX builds for it is written in: a company number presented on a call going out, and
    /// a number dialled out. See `crate::ims_lines`.
    pub ims_domain: Option<Hostname>,
    /// Its internet-facing P-CSCF, where a desk phone that is an IMS subscriber registers over TLS.
    pub ims_pcscf: Option<Hostname>,
    /// The operator's own identifier for it, from their own systems, once they have given it one. Unique
    /// across the deployment; told to a voice bot whose setting asks for whose call it is.
    pub external_ref: Option<String>,
    /// Whether its first administrator has an account. Until then it takes an invite.
    pub has_administrator: bool,
    pub open_invite: Option<OpenInvite>,
}

/// An invite that is neither accepted nor expired. Its token is not kept, so it cannot be shown again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenInvite {
    pub email: String,
    pub expires_at: jiff::Timestamp,
}

/// Every organisation with its hostnames, whether it has an administrator, and its open invite. At
/// most one invite joins each row: an organisation has one invite not accepted at a time.
const SELECT_TENANTS: &str = "SELECT tenants.id::text, tenants.name, tenants.time_zone,
        ARRAY(SELECT hostname FROM tenant_hostnames
              WHERE tenant_hostnames.tenant_id = tenants.id
              ORDER BY tenant_hostnames.created_at, tenant_hostnames.hostname),
        EXISTS (SELECT 1 FROM users WHERE users.tenant_id = tenants.id),
        tenant_invites.email, tenant_invites.expires_at, tenants.sip_domain, tenants.ims_domain,
        tenants.ims_pcscf, tenants.external_ref
    FROM tenants
    LEFT JOIN tenant_invites ON tenant_invites.tenant_id = tenants.id
        AND tenant_invites.accepted_at IS NULL AND tenant_invites.expires_at > now()";

/// Create an organisation with no administrator and no hostname yet. The operator gives it a
/// hostname, then invites its first administrator.
///
/// When the operator provides a voice bot and has said new organisations start with a flow to it, the
/// organisation is created with that flow published, in this same transaction: both or neither
/// (`new_organisation_flow`). Otherwise it is created with no flow at all.
pub async fn create(
    database: &Database,
    by: &SessionOperator,
    organisation: &Organisation,
) -> Result<TenantId> {
    let organisation = organisation.cleaned()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let id: String = transaction
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ($1, $2) RETURNING id::text",
            &[&organisation.name, &organisation.time_zone.as_str()],
        )
        .await?
        .get(0);
    let tenant = TenantId::new(id);
    created_in(&transaction, by, &tenant, &organisation.name).await?;
    transaction.commit().await?;
    Ok(tenant)
}

/// What every way of creating an organisation does once its row is in: record it, and give it the flow to
/// the operator's voice bot when the operator has said new organisations start with one.
async fn created_in(
    transaction: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    name: &str,
) -> Result<()> {
    audit::record(
        transaction,
        Some(tenant),
        Actor::Operator(by),
        "organisation.created",
        name,
    )
    .await?;
    crate::new_organisation_flow::provision(transaction, by, tenant, name).await?;
    Ok(())
}

/// Every organisation, in order of name.
pub async fn list(database: &Database) -> Result<Vec<Tenant>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!("{SELECT_TENANTS} ORDER BY lower(tenants.name), tenants.id"),
            &[],
        )
        .await?;
    rows.iter().map(tenant).collect()
}

/// One organisation.
pub async fn get(database: &Database, id: &TenantId) -> Result<Tenant> {
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!("{SELECT_TENANTS} WHERE tenants.id = $1::text::uuid"),
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    tenant(&row)
}

/// The organisation whose SIP domain is `domain`, if any. The certificate gate uses this so a phone
/// reaching its SIP domain over TLS gets a certificate issued, even when that domain is not also one of
/// the organisation's web hostnames.
pub async fn with_sip_domain(database: &Database, domain: &Hostname) -> Result<Option<TenantId>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT id::text FROM tenants WHERE sip_domain = $1",
            &[&domain.as_str()],
        )
        .await?;
    Ok(row.map(|row| TenantId::new(row.get::<_, String>(0))))
}

/// An organisation's SIP domain — the realm its phones register under — for building an extension's
/// address-of-record `sip:<number>@<domain>`. `None` when the operator has not given it one. Stored in
/// its canonical [`Hostname`] form, so it is returned as text ready to place in a URI.
pub async fn sip_domain(database: &Database, id: &TenantId) -> Result<Option<String>> {
    if !is_uuid(id.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT sip_domain FROM tenants WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    Ok(row.and_then(|row| row.get::<_, Option<String>>(0)))
}

/// Give an organisation the SIP domain its phones register in, or take it away with `None`. An IP
/// address and a domain another organisation has are refused. Credentials issued for an earlier
/// domain stop being served, since their digests were made for that domain.
pub async fn set_sip_domain(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    domain: Option<&Hostname>,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    set_sip_domain_in(&transaction, by, id, domain).await?;
    transaction.commit().await?;
    Ok(())
}

/// [`set_sip_domain`], in a transaction the caller commits.
async fn set_sip_domain_in(
    transaction: &impl GenericClient,
    by: &SessionOperator,
    id: &TenantId,
    domain: Option<&Hostname>,
) -> Result<()> {
    if let Some(domain) = domain
        && domain.is_ip_address()
    {
        return Err(Error::Invalid(format!(
            "{domain} is an IP address; a SIP domain is a name"
        )));
    }
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let previous: Option<String> = transaction
        .query_opt(
            "SELECT sip_domain FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let next = domain.map(Hostname::as_str);
    if previous.as_deref() == next {
        return Ok(());
    }
    transaction
        .execute(
            "UPDATE tenants SET sip_domain = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &next],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!(
                "{} is already another organisation's SIP domain",
                next.unwrap_or_default()
            )
        }))?;
    let (action, subject) = match (next, previous.as_deref()) {
        (Some(domain), _) => ("sip_domain.set", domain),
        (None, Some(previous)) => ("sip_domain.cleared", previous),
        (None, None) => ("sip_domain.cleared", ""),
    };
    audit::record(transaction, Some(id), Actor::Operator(by), action, subject).await
}

/// An organisation's IMS home domain, for writing an IMS URI of its own. `None` when it has none.
pub async fn ims_domain(database: &Database, id: &TenantId) -> Result<Option<String>> {
    if !is_uuid(id.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT ims_domain FROM tenants WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    Ok(row.and_then(|row| row.get::<_, Option<String>>(0)))
}

/// Give an organisation the IMS home domain its public identities are in, or take it away with `None`.
/// Unlike a SIP domain it may be shared: several organisations can live in the operator's own IMS
/// domain, told apart by their public identities, which `crate::ims_lines` keeps unique.
pub async fn set_ims_domain(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    domain: Option<&Hostname>,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    set_ims_domain_in(&transaction, by, id, domain).await?;
    transaction.commit().await?;
    Ok(())
}

/// [`set_ims_domain`], in a transaction the caller commits.
async fn set_ims_domain_in(
    transaction: &impl GenericClient,
    by: &SessionOperator,
    id: &TenantId,
    domain: Option<&Hostname>,
) -> Result<()> {
    if let Some(domain) = domain
        && domain.is_ip_address()
    {
        return Err(Error::Invalid(format!(
            "{domain} is an IP address; an IMS domain is a name"
        )));
    }
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let previous: Option<String> = transaction
        .query_opt(
            "SELECT ims_domain FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let next = domain.map(Hostname::as_str);
    if previous.as_deref() == next {
        return Ok(());
    }
    transaction
        .execute(
            "UPDATE tenants SET ims_domain = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &next],
        )
        .await?;
    let (action, subject) = match (next, previous.as_deref()) {
        (Some(domain), _) => ("ims_domain.set", domain),
        (None, Some(previous)) => ("ims_domain.cleared", previous),
        (None, None) => ("ims_domain.cleared", ""),
    };
    audit::record(transaction, Some(id), Actor::Operator(by), action, subject).await
}

/// Give an organisation the internet-facing P-CSCF its IMS desk phones register through, or take it
/// away with `None`. A name rather than an address: the phone checks the P-CSCF's TLS certificate
/// against it.
pub async fn set_ims_pcscf(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    pcscf: Option<&Hostname>,
) -> Result<()> {
    if let Some(pcscf) = pcscf
        && pcscf.is_ip_address()
    {
        return Err(Error::Invalid(format!(
            "{pcscf} is an IP address; the P-CSCF is named, so a phone can check its certificate"
        )));
    }
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let next = pcscf.map(Hostname::as_str);
    let updated = transaction
        .execute(
            "UPDATE tenants SET ims_pcscf = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &next],
        )
        .await?;
    if updated == 0 {
        return Err(Error::NotFound("organisation"));
    }
    let (action, subject) = match next {
        Some(pcscf) => ("ims_pcscf.set", pcscf),
        None => ("ims_pcscf.cleared", ""),
    };
    audit::record(&transaction, Some(id), Actor::Operator(by), action, subject).await?;
    transaction.commit().await?;
    Ok(())
}

/// The longest external reference, in characters.
pub const MAX_EXTERNAL_REF: usize = 128;

/// An external reference as submitted, trimmed, or why it is refused.
///
/// Printable ASCII only, 1 to [`MAX_EXTERNAL_REF`] characters once trimmed: it is an identifier from the
/// operator's own systems, read back by a voice bot or a billing run exactly as it was typed, so it holds no
/// control character, no line break and nothing a terminal or a bidi algorithm could render as something
/// else. The table's CHECK says the same.
pub fn check_external_ref(reference: &str) -> Result<String> {
    let trimmed = reference.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(
            "an external reference cannot be empty; send null to clear it".to_owned(),
        ));
    }
    if trimmed.chars().count() > MAX_EXTERNAL_REF {
        return Err(Error::Invalid(format!(
            "an external reference may have at most {MAX_EXTERNAL_REF} characters"
        )));
    }
    if !trimmed
        .bytes()
        .all(|byte| byte == b' ' || byte.is_ascii_graphic())
    {
        return Err(Error::Invalid(
            "an external reference holds printable ASCII only: letters, digits, spaces and punctuation, no line breaks or other characters".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Give an organisation the operator's own identifier for it, **once**. An organisation that has none takes
/// one; the one it has, sent again, changes nothing; any other value, `None` included, is refused while it
/// has one, because a reference other systems hold is how they find the organisation again (see
/// [`provision`]), and one that could be moved or taken away would make that lookup name a different
/// organisation, or none, from one request to the next. One another organisation already has is refused.
/// Recorded in the organisation's audit log against the operator.
pub async fn set_external_ref(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    reference: Option<&str>,
) -> Result<()> {
    let next = reference.map(check_external_ref).transpose()?;
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let previous: Option<String> = transaction
        .query_opt(
            "SELECT external_ref FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    let reference = match (previous.as_deref(), next.as_deref()) {
        (previous, next) if previous == next => return Ok(()),
        (Some(previous), _) => {
            return Err(Error::Conflict(format!(
                "the organisation's external reference is {previous}, and once set it is neither changed nor removed"
            )));
        }
        (None, Some(next)) => next,
        (None, None) => return Ok(()),
    };
    set_external_ref_in(&transaction, by, id, reference).await?;
    transaction.commit().await?;
    Ok(())
}

/// Write an external reference onto an organisation that has none, in a transaction the caller commits.
async fn set_external_ref_in(
    transaction: &impl GenericClient,
    by: &SessionOperator,
    id: &TenantId,
    reference: &str,
) -> Result<()> {
    transaction
        .execute(
            "UPDATE tenants SET external_ref = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &reference],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{reference} is already another organisation's external reference")
        }))?;
    audit::record(
        transaction,
        Some(id),
        Actor::Operator(by),
        "external_ref.set",
        reference,
    )
    .await
}

/// The organisation whose external reference is `reference`, if one is. `reference` is read as
/// [`check_external_ref`] reads it, so it finds the organisation by the value that was stored.
pub async fn with_external_ref(database: &Database, reference: &str) -> Result<Option<Tenant>> {
    let reference = check_external_ref(reference)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!("{SELECT_TENANTS} WHERE tenants.external_ref = $1"),
            &[&reference],
        )
        .await?;
    row.as_ref().map(tenant).transpose()
}

/// An invite to issue with a new organisation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInvite {
    pub email: String,
    /// The language the administrator starts in once they accept it.
    pub locale: Option<Locale>,
}

/// An organisation as one request creates it: its settings, and optionally everything the operator would
/// otherwise set one call at a time afterwards. Each part is checked by the same function its own route uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Provision {
    pub organisation: Organisation,
    /// When given, the organisation is created only if no organisation has it (see [`provision`]).
    pub external_ref: Option<String>,
    pub hostname: Option<Hostname>,
    pub sip_domain: Option<Hostname>,
    pub ims_domain: Option<Hostname>,
    /// Issued last, so it is accepted on the hostname given here.
    pub invite: Option<NewInvite>,
}

/// What [`provision`] did.
pub enum Provisioned {
    /// It created the organisation, with every part it was given, and the invite when one was asked for. The
    /// invite's token is in this and nowhere else.
    Created {
        tenant: TenantId,
        invite: Option<IssuedInvite>,
    },
    /// An organisation already has the external reference: it is this one, and nothing was written. Not even
    /// compared with what was asked for: creating is what this does, and changing an organisation is done
    /// through the routes that change each thing.
    Existing(TenantId),
}

/// Create an organisation with everything `provision` names, in one transaction: every part or none, so a
/// failure in any of them (a hostname another organisation has, an invite with no hostname to accept it on)
/// leaves nothing behind. With an external reference it is **idempotent**: an organisation that already has
/// the reference is answered as [`Provisioned::Existing`] and nothing is written, including when two requests
/// race to create it, since the reference's unique index lets one commit and the other finds the first's.
///
/// When the operator has said new organisations start with a flow to their voice bot, that flow is created in
/// this same transaction, as [`create`] does.
pub async fn provision(
    database: &Database,
    by: &SessionOperator,
    operator_host: &Hostname,
    provision: &Provision,
) -> Result<Provisioned> {
    let organisation = provision.organisation.cleaned()?;
    let reference = provision
        .external_ref
        .as_deref()
        .map(check_external_ref)
        .transpose()?;
    if let Some(reference) = &reference
        && let Some(existing) = existing_with(database, reference).await?
    {
        return Ok(Provisioned::Existing(existing));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let inserted = transaction
        .query_one(
            "INSERT INTO tenants (name, time_zone, external_ref) VALUES ($1, $2, $3) RETURNING id::text",
            &[
                &organisation.name,
                &organisation.time_zone.as_str(),
                &reference,
            ],
        )
        .await;
    let id: String = match inserted {
        Ok(row) => row.get(0),
        // Another request created it between the lookup above and this insert, and has committed: its
        // organisation is the answer. Looked up outside this transaction, which the refused insert aborted.
        Err(error) if crate::error::is_unique_violation(&error) && reference.is_some() => {
            drop(transaction);
            drop(connection);
            let reference = reference.as_deref().unwrap_or_default();
            return existing_with(database, reference)
                .await?
                .map(Provisioned::Existing)
                .ok_or_else(|| {
                    Error::Conflict(format!(
                        "{reference} was taken by an organisation that is gone again; send the request again"
                    ))
                });
        }
        Err(error) => return Err(error.into()),
    };
    let tenant = TenantId::new(id);
    created_in(&transaction, by, &tenant, &organisation.name).await?;
    if let Some(reference) = &reference {
        audit::record(
            &transaction,
            Some(&tenant),
            Actor::Operator(by),
            "external_ref.set",
            reference,
        )
        .await?;
    }
    if let Some(hostname) = &provision.hostname {
        crate::hostnames::add_in(&transaction, by, &tenant, hostname, operator_host).await?;
    }
    if let Some(domain) = &provision.sip_domain {
        set_sip_domain_in(&transaction, by, &tenant, Some(domain)).await?;
    }
    if let Some(domain) = &provision.ims_domain {
        set_ims_domain_in(&transaction, by, &tenant, Some(domain)).await?;
    }
    let invite = match &provision.invite {
        Some(invite) => Some(
            crate::invites::issue_in(&transaction, &tenant, &invite.email, invite.locale, by)
                .await?,
        ),
        None => None,
    };
    transaction.commit().await?;
    Ok(Provisioned::Created { tenant, invite })
}

/// The id of the organisation with external reference `reference`, already checked.
async fn existing_with(database: &Database, reference: &str) -> Result<Option<TenantId>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT id::text FROM tenants WHERE external_ref = $1",
            &[&reference],
        )
        .await?;
    Ok(row.map(|row| TenantId::new(row.get::<_, String>(0))))
}

fn tenant(row: &Row) -> Result<Tenant> {
    let open_invite = match (
        row.get::<_, Option<String>>(5),
        row.get::<_, Option<SystemTime>>(6),
    ) {
        (Some(email), Some(expires_at)) => Some(OpenInvite {
            email,
            expires_at: time::timestamp(expires_at)?,
        }),
        _ => None,
    };
    Ok(Tenant {
        id: TenantId::new(row.get::<_, String>(0)),
        organisation: Organisation {
            name: row.get(1),
            time_zone: zone(row.get(2))?,
        },
        hostnames: row
            .get::<_, Vec<String>>(3)
            .into_iter()
            .map(Hostname::from_stored)
            .collect(),
        sip_domain: row.get::<_, Option<String>>(7).map(Hostname::from_stored),
        ims_domain: row.get::<_, Option<String>>(8).map(Hostname::from_stored),
        ims_pcscf: row.get::<_, Option<String>>(9).map(Hostname::from_stored),
        external_ref: row.get(10),
        has_administrator: row.get(4),
        open_invite,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_external_reference_is_trimmed_printable_ascii_of_bounded_length() {
        assert_eq!(
            check_external_ref("  CUST-0042 ").expect("accepted"),
            "CUST-0042"
        );
        assert_eq!(
            check_external_ref("acct 42/a").expect("spaces and punctuation are fine"),
            "acct 42/a"
        );
        let longest = "x".repeat(MAX_EXTERNAL_REF);
        assert_eq!(check_external_ref(&longest).expect("the longest"), longest);
        for refused in [
            String::new(),
            "   ".to_owned(),
            "x".repeat(MAX_EXTERNAL_REF + 1),
            "CUST\n42".to_owned(),
            "CUST\t42".to_owned(),
            "CUST\u{7f}42".to_owned(),
            "Kund\u{e9}".to_owned(),
            "CUST\u{202e}42".to_owned(),
        ] {
            assert!(
                matches!(check_external_ref(&refused), Err(Error::Invalid(_))),
                "{refused:?} was accepted"
            );
        }
    }
}
