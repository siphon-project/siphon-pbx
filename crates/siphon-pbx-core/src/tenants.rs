//! Organisations as an operator creates and oversees them. An organisation's own settings live in
//! [`crate::organisation`], its hostnames in [`crate::hostnames`].

use std::time::SystemTime;

use serde::Serialize;
use siphon_pbx_flow::numbers::NumberPlan;
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::hostnames::Hostname;
use crate::invites::IssuedInvite;
use crate::locale::Locale;
use crate::operators::SessionOperator;
use crate::organisation::{Organisation, stored_plan, zone};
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
    /// The URI its IMS core takes a conference factory request at, in the canonical form
    /// [`crate::ims_lines::canonical_conference_factory`] gives. An originating call to it is continued to
    /// the core unchanged, never run through the outbound flow.
    pub conference_factory_uri: Option<String>,
    /// The operator's own identifier for it, from their own systems, once they have given it one. Unique
    /// across the deployment; told to a voice bot whose setting asks for whose call it is.
    pub external_ref: Option<String>,
    /// Its Microsoft Teams subdomain label, once the operator has given it one: it is the derived trunk
    /// `<label>.<base>` to Teams, where the base is the deployment's SBC FQDN. See `crate::teams`.
    pub teams_label: Option<String>,
    /// How its people dial. Every organisation is created with one; `None` is an organisation created before
    /// that was required, whose plan nobody has set since, and which therefore cannot read a dialled number.
    pub dialling_plan: Option<NumberPlan>,
    /// Whether its first administrator has an account. Until then it takes an invite.
    pub has_administrator: bool,
    pub open_invite: Option<OpenInvite>,
    /// When the operator disabled it, or `None` while it is enabled. A disabled organisation takes no new
    /// call and is closed on its own hostnames; see [`disable`].
    pub disabled_at: Option<jiff::Timestamp>,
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
        tenants.ims_pcscf, tenants.external_ref, tenants.disabled_at, tenants.teams_label,
        tenants.dialling_plan::text, tenants.conference_factory_uri
    FROM tenants
    LEFT JOIN tenant_invites ON tenant_invites.tenant_id = tenants.id
        AND tenant_invites.accepted_at IS NULL AND tenant_invites.expires_at > now()";

/// Create an organisation with no administrator and no hostname yet. The operator gives it a
/// hostname, then invites its first administrator.
///
/// **It is created with its dialling plan, which is required:** an organisation without one cannot tell a
/// number at home from one abroad, so a flow that diverts to or dials out an E.164 number fails every call.
/// A plan [`NumberPlan::check`] refuses is refused here, before anything is written.
///
/// When the operator provides a voice bot and has said new organisations start with a flow to it, the
/// organisation is created with that flow published, in this same transaction: both or neither
/// (`new_organisation_flow`). Otherwise it is created with no flow at all.
pub async fn create(
    database: &Database,
    by: &SessionOperator,
    organisation: &Organisation,
    dialling_plan: &NumberPlan,
) -> Result<TenantId> {
    let organisation = organisation.cleaned()?;
    let plan = stored_plan(dialling_plan)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let id: String = transaction
        .query_one(
            "INSERT INTO tenants (name, time_zone, dialling_plan) VALUES ($1, $2, $3::text::jsonb)
             RETURNING id::text",
            &[&organisation.name, &organisation.time_zone.as_str(), &plan],
        )
        .await?
        .get(0);
    let tenant = TenantId::new(id);
    created_in(&transaction, by, &tenant, &organisation.name, dialling_plan).await?;
    transaction.commit().await?;
    Ok(tenant)
}

/// What every way of creating an organisation does once its row is in: record it and the dialling plan it
/// was created with (as setting the plan later is recorded), and give it the flow to the operator's voice
/// bot when the operator has said new organisations start with one.
async fn created_in(
    transaction: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    name: &str,
    dialling_plan: &NumberPlan,
) -> Result<()> {
    audit::record(
        transaction,
        Some(tenant),
        Actor::Operator(by),
        "organisation.created",
        name,
    )
    .await?;
    audit::record(
        transaction,
        Some(tenant),
        Actor::Operator(by),
        "organisation.dialling_plan_updated",
        &dialling_plan.country_code,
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
    // Every credential of the realm it had stops being served, and so does every binding under it: another
    // organisation may take that domain next. Any credential of the realm it has now may have been cached
    // while another organisation held that domain.
    if let Some(previous) = previous.as_deref() {
        crate::credential_changes::record(
            transaction,
            crate::credential_changes::Change::RealmWithdrawn(previous),
        )
        .await?;
    }
    if let Some(next) = next {
        crate::credential_changes::record(
            transaction,
            crate::credential_changes::Change::Realm(next),
        )
        .await?;
    }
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

/// An organisation's conference factory URI, canonical, for an originating call to be read against. `None`
/// when it has none, which leaves every call read as it was.
pub async fn conference_factory_uri(database: &Database, id: &TenantId) -> Result<Option<String>> {
    if !is_uuid(id.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT conference_factory_uri FROM tenants WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    Ok(row.and_then(|row| row.get::<_, Option<String>>(0)))
}

/// Give an organisation the URI its IMS core takes a conference factory request at, or take it away with
/// `None`. Whatever is given is stored as [`crate::ims_lines::canonical_conference_factory`] writes it, and a
/// text that is not a SIP URI with a user and a host is refused before anything is written.
pub async fn set_conference_factory_uri(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    uri: Option<&str>,
) -> Result<()> {
    let next = uri
        .map(crate::ims_lines::canonical_conference_factory)
        .transpose()?;
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let previous: Option<String> = transaction
        .query_opt(
            "SELECT conference_factory_uri FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    if previous == next {
        return Ok(());
    }
    transaction
        .execute(
            "UPDATE tenants SET conference_factory_uri = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &next],
        )
        .await?;
    let (action, subject) = match (next.as_deref(), previous.as_deref()) {
        (Some(uri), _) => ("conference_factory_uri.set", uri),
        (None, Some(previous)) => ("conference_factory_uri.cleared", previous),
        (None, None) => ("conference_factory_uri.cleared", ""),
    };
    audit::record(&transaction, Some(id), Actor::Operator(by), action, subject).await?;
    transaction.commit().await?;
    Ok(())
}

/// An organisation's Teams subdomain label: it is `<label>.<base>` to Microsoft Teams, where the base is
/// the deployment's SBC FQDN. `None` when the operator has given it none, which is an organisation no
/// call from Teams can reach.
pub async fn teams_label(database: &Database, id: &TenantId) -> Result<Option<String>> {
    if !is_uuid(id.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT teams_label FROM tenants WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    Ok(row.and_then(|row| row.get::<_, Option<String>>(0)))
}

/// Give an organisation its Teams subdomain label, or take it away with `None`. Operator-only, because
/// the label has to be in DNS and covered by the SBC's certificate, neither of which an organisation
/// controls; and one another organisation holds is refused, since a call from Teams is placed in an
/// organisation by that label alone (`crate::teams`).
pub async fn set_teams_label(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    label: Option<&str>,
) -> Result<()> {
    let next = label.map(crate::teams::check_label).transpose()?;
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let previous: Option<String> = transaction
        .query_opt(
            "SELECT teams_label FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    if previous == next {
        return Ok(());
    }
    transaction
        .execute(
            "UPDATE tenants SET teams_label = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &next],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!(
                "{} is already another organisation's Teams subdomain",
                next.as_deref().unwrap_or_default()
            )
        }))?;
    let (action, subject) = match (next.as_deref(), previous.as_deref()) {
        (Some(label), _) => ("teams_label.set", label),
        (None, Some(previous)) => ("teams_label.cleared", previous),
        (None, None) => ("teams_label.cleared", ""),
    };
    audit::record(&transaction, Some(id), Actor::Operator(by), action, subject).await?;
    transaction.commit().await?;
    Ok(())
}

/// The organisation whose Teams subdomain label is `label`, if any: which organisation a call from Teams
/// for the derived trunk `<label>.<base>` is. Compared as DNS compares it, without regard to case; a value
/// that is not a label at all is nobody's.
pub async fn tenant_for_teams_label(database: &Database, label: &str) -> Result<Option<TenantId>> {
    let Ok(label) = crate::teams::check_label(label) else {
        return Ok(None);
    };
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT id::text FROM tenants WHERE teams_label = $1",
            &[&label],
        )
        .await?;
    Ok(row.map(|row| TenantId::new(row.get::<_, String>(0))))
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
    /// Required, as it is for [`create`].
    pub dialling_plan: NumberPlan,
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
    let plan = stored_plan(&provision.dialling_plan)?;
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
            "INSERT INTO tenants (name, time_zone, external_ref, dialling_plan)
             VALUES ($1, $2, $3, $4::text::jsonb) RETURNING id::text",
            &[
                &organisation.name,
                &organisation.time_zone.as_str(),
                &reference,
                &plan,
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
    created_in(
        &transaction,
        by,
        &tenant,
        &organisation.name,
        &provision.dialling_plan,
    )
    .await?;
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

/// The organisation with external reference `reference` (read as [`check_external_ref`] reads it) and whether
/// it is disabled, in one lookup: what every request to a deployment in single-organisation mode needs to know
/// before it is served. `None` once the organisation is gone.
pub async fn id_and_state_with_external_ref(
    database: &Database,
    reference: &str,
) -> Result<Option<(TenantId, bool)>> {
    let reference = check_external_ref(reference)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT id::text, disabled_at IS NOT NULL FROM tenants WHERE external_ref = $1",
            &[&reference],
        )
        .await?;
    Ok(row.map(|row| (TenantId::new(row.get::<_, String>(0)), row.get(1))))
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

/// Whether an organisation is disabled. An id that names no organisation is not: there is nothing to refuse
/// on its behalf, and whatever asked finds that out from its own lookup.
pub async fn is_disabled(database: &Database, id: &TenantId) -> Result<bool> {
    if !is_uuid(id.as_str()) {
        return Ok(false);
    }
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT disabled_at IS NOT NULL FROM tenants WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?
        .is_some_and(|row| row.get::<_, bool>(0)))
}

/// What [`disable`] or [`enable`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switched {
    /// The organisation was in the other state and is now in the one asked for.
    /// `withdrew_app_identities` is whether disabling it withdrew Arnacon identities, whose app sessions
    /// every node's siphon-sip is to end: never on enabling, and never for an organisation with no line.
    Changed { withdrew_app_identities: bool },
    /// It already was; nothing was written, not even to the audit log.
    Unchanged,
}

/// Disable an organisation. Its data is kept, untouched; from now on siphon-pbx refuses every **new** call to
/// any of its numbers and from any of its phones, and every request on its own hostnames but the status and
/// the brand, so its people cannot sign in, its sessions stop working and its API tokens and provisioning
/// links are refused. A call already up is not torn down. Its phones may still register, and its trunks still
/// register with their carriers, so enabling it again restores everything at once.
///
/// Idempotent: disabling a disabled organisation changes nothing and is not recorded again. Recorded in the
/// organisation's own audit log against the operator.
pub async fn disable(database: &Database, by: &SessionOperator, id: &TenantId) -> Result<Switched> {
    switch(database, by, id, true).await
}

/// Enable a disabled organisation again: everything [`disable`] refused works again at once. Idempotent.
pub async fn enable(database: &Database, by: &SessionOperator, id: &TenantId) -> Result<Switched> {
    switch(database, by, id, false).await
}

async fn switch(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    disable: bool,
) -> Result<Switched> {
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT name, disabled_at IS NOT NULL FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let (name, disabled): (String, bool) = (row.get(0), row.get(1));
    if disabled == disable {
        return Ok(Switched::Unchanged);
    }
    transaction
        .execute(
            "UPDATE tenants SET disabled_at = CASE WHEN $2 THEN now() ELSE NULL END
             WHERE id = $1::text::uuid",
            &[&id.as_str(), &disable],
        )
        .await?;
    // A disabled organisation's Arnacon lines may place no call, and their app sessions end on every node.
    // Enabling it again lets the apps connect again; nothing is recorded for that.
    let withdrew_app_identities = disable
        && crate::credential_changes::record(
            &transaction,
            crate::credential_changes::Change::AppIdentitiesOfOrganisation(id),
        )
        .await?
            > 0;
    let action = if disable {
        "organisation.disabled"
    } else {
        "organisation.enabled"
    };
    audit::record(&transaction, Some(id), Actor::Operator(by), action, &name).await?;
    transaction.commit().await?;
    Ok(Switched::Changed {
        withdrew_app_identities,
    })
}

/// Delete an organisation and everything it has.
///
/// **Two deliberate steps:** it must be disabled first, so no new call is taking its numbers while it goes and
/// whoever deletes it has already seen what disabling it did. And it is refused while it still has anything
/// another system routes to this PBX by: a number, a block of numbers or a catch-all one of its flows claims (a
/// carrier still delivers those here), a trunk (which registers with its carrier) or an IMS line (which an
/// S-CSCF hands calls over for). Each is named with its count, so the operator knows what to release first.
///
/// **Nor while it has a call in progress**, since deleting would take away the rows the call is writing to.
/// Disabling stops new calls; this waits for the ones already up. Two signals, counted together:
///
/// * **Calls a flow took**, read from `capture_claims`: the actor claims a call's capture, in the shared
///   database, as soon as its flow is looked up, and every leg it places as it places it. A claim from the
///   last four hours (the `b2bua.max_call_duration_secs` this deployment renders) with neither a `calls` row nor a `call_legs` row of
///   that Call-ID is a call not yet recorded, which is a call not yet over. Because it is in the database it
///   sees a call on **any** instance, so it holds as it is once there is more than one node. It errs toward
///   refusing: a call whose record failed, or that was up when its process died, keeps counting until it is
///   four hours old, the longest siphon-sip lets any call run.
/// * **Calls placed through the API**, which claim nothing: `placed_in_progress`, the caller's count from the
///   originator's registry. **That registry is this process's memory**, so with more than one node a call
///   another node placed is not seen. A placed call is bounded by the voice block's own limit and its
///   organisation's tokens are refused once it is disabled, so the gap is a short one, but it is a gap.
///
/// Everything else goes with it in the same transaction, through the `ON DELETE CASCADE` every table holding an
/// organisation's rows has on `tenants` or on a parent that has: its users and their sessions, extensions,
/// flows and versions, prompts, mailboxes and messages, calls and their recordings and transcripts, API
/// tokens, providers, voice bots and its own audit log. Captured SIP attributed to it is not a reference
/// (`capture_packets` has none, on purpose) and ages out with its partition, as it does for anything deleted.
/// Its external reference is free again, so a provisioning request naming it creates a new organisation.
///
/// Recorded in the operator's own audit log, with no organisation, since the organisation's log goes with it.
pub async fn delete(
    database: &Database,
    by: &SessionOperator,
    id: &TenantId,
    placed_in_progress: usize,
) -> Result<()> {
    if !is_uuid(id.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT name, external_ref, disabled_at IS NOT NULL,
                    (SELECT count(*) FROM flow_numbers WHERE tenant_id = tenants.id),
                    (SELECT count(*) FROM flow_number_ranges WHERE tenant_id = tenants.id),
                    (SELECT count(*) FROM flow_catch_all WHERE tenant_id = tenants.id),
                    (SELECT count(*) FROM trunks WHERE tenant_id = tenants.id),
                    (SELECT count(*) FROM ims_lines WHERE tenant_id = tenants.id),
                    (SELECT count(*) FROM capture_claims
                     WHERE capture_claims.tenant_id = tenants.id
                       AND capture_claims.claimed_at > now() - make_interval(secs => $2::bigint::double precision)
                       AND NOT EXISTS (SELECT 1 FROM calls
                                       WHERE calls.tenant_id = tenants.id
                                         AND calls.sip_call_id = capture_claims.call_id)
                       AND NOT EXISTS (SELECT 1 FROM call_legs JOIN calls ON calls.id = call_legs.call_id
                                       WHERE calls.tenant_id = tenants.id
                                         AND call_legs.sip_call_id = capture_claims.call_id)),
                    sip_domain,
                    (SELECT count(*) FROM organisation_numbers WHERE tenant_id = tenants.id)
             FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[
                &id.as_str(),
                &i64::from(crate::siphon_sip::MAX_CALL_DURATION_SECS),
            ],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let name: String = row.get(0);
    let external_ref: Option<String> = row.get(1);
    if !row.get::<_, bool>(2) {
        return Err(Error::Conflict(format!(
            "{name} is enabled; disable it first, then delete it"
        )));
    }
    let blockers: [(i64, &str, &str); 6] = [
        // The list a flow's claims are held to: numbers the organisation still owns are released first, as the
        // ones its flows claim are, so none is left held by an organisation that no longer exists to answer it.
        (row.get(10), "owned number", "owned numbers"),
        (row.get(3), "number", "numbers"),
        (row.get(4), "block of numbers", "blocks of numbers"),
        (row.get(5), "catch-all flow", "catch-all flows"),
        (row.get(6), "trunk", "trunks"),
        (row.get(7), "IMS line", "IMS lines"),
    ];
    let named: Vec<String> = blockers
        .iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| format!("{count} {}", if *count == 1 { one } else { many }))
        .collect();
    let calls = usize::try_from(row.get::<_, i64>(8))
        .unwrap_or(usize::MAX)
        .saturating_add(placed_in_progress);
    let mut refusals = Vec::new();
    if !named.is_empty() {
        refusals.push(format!(
            "{name} still has {}: another system routes calls here by them, so release them first (unpublish \
             or change the flows that claim numbers, remove its owned numbers, delete the trunks, unbind the IMS lines)",
            named.join(", ")
        ));
    }
    if calls > 0 {
        refusals.push(format!(
            "{name} has {calls} {} in progress; wait for {} to end, or end {} from the System view",
            if calls == 1 { "call" } else { "calls" },
            if calls == 1 { "it" } else { "them" },
            if calls == 1 { "it" } else { "them" },
        ));
    }
    if !refusals.is_empty() {
        return Err(Error::Conflict(refusals.join(". ")));
    }
    // The organisation's outbound flow is a reference from its own row to one of its own flows; cleared first
    // so the flows' cascade has no column to set on the row being deleted.
    transaction
        .execute(
            "UPDATE tenants SET outbound_flow_id = NULL WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    // Its Arnacon lines go with it (the cascade), so their identities are read and recorded first. Disabling
    // it recorded them already; a session that came up since, which the recheck refuses a call to, still ends.
    crate::credential_changes::record(
        &transaction,
        crate::credential_changes::Change::AppIdentitiesOfOrganisation(id),
    )
    .await?;
    transaction
        .execute(
            "DELETE FROM tenants WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    // Its credentials went with it, and siphon-sip may still hold any of them cached, and bindings under its
    // domain, which an organisation created later with that domain would otherwise be rung at.
    if let Some(realm) = row.get::<_, Option<String>>(9) {
        crate::credential_changes::record(
            &transaction,
            crate::credential_changes::Change::RealmWithdrawn(&realm),
        )
        .await?;
    }
    let subject = match &external_ref {
        Some(reference) => format!("{name} ({id}, external reference {reference})"),
        None => format!("{name} ({id})"),
    };
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "organisation.deleted",
        &subject,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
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
        conference_factory_uri: row.get(14),
        external_ref: row.get(10),
        teams_label: row.get(12),
        dialling_plan: row
            .get::<_, Option<String>>(13)
            .map(|json| crate::error::parse_stored("dialling plan", &json))
            .transpose()?,
        has_administrator: row.get(4),
        open_invite,
        disabled_at: row
            .get::<_, Option<SystemTime>>(11)
            .map(time::timestamp)
            .transpose()?,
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
