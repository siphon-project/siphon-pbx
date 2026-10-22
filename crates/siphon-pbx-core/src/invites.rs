//! Invites: how an organisation gets its first administrator. The operator issues one for an address,
//! and the link carries a token that works once, before it expires, on one of the organisation's own
//! hostnames. Only a hash of the token is stored.

use std::time::{Duration, SystemTime};

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::locale::Locale;
use crate::operators::SessionOperator;
use crate::organisation::{Organisation, zone};
use crate::sessions::{SessionUser, hash_password};
use crate::setup::{TenantSetup, clean_email};
use crate::{TenantId, UserId, clean_name, password, time};

/// How long an invite stays usable.
pub const INVITE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// An invite just issued. The token is for the link and is shown once; no `Debug`, so it cannot end
/// up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedInvite {
    pub token: String,
    pub email: String,
    pub expires_at: jiff::Timestamp,
}

/// What an open invite says, for the page that accepts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InviteDetails {
    pub email: String,
    pub organisation: Organisation,
    pub expires_at: jiff::Timestamp,
}

/// Issue an invite for an organisation's first administrator. Refused while the organisation already
/// has an administrator, or has no hostname to accept the invite on. An open invite issued before is
/// void from now on.
pub async fn issue(
    database: &Database,
    tenant: &TenantId,
    email: &str,
    by: &SessionOperator,
) -> Result<IssuedInvite> {
    issue_with_locale(database, tenant, email, None, by).await
}

/// [`issue`], with the language the administrator starts in once they accept it.
pub async fn issue_with_locale(
    database: &Database,
    tenant: &TenantId,
    email: &str,
    locale: Option<Locale>,
    by: &SessionOperator,
) -> Result<IssuedInvite> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let issued = issue_in(&transaction, tenant, email, locale, by).await?;
    transaction.commit().await?;
    Ok(issued)
}

/// [`issue`], in a transaction the caller commits: so an organisation can be created with its invite in
/// one, and neither exists without the other.
pub(crate) async fn issue_in(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    email: &str,
    locale: Option<Locale>,
    by: &SessionOperator,
) -> Result<IssuedInvite> {
    let email = clean_email(email)?;
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + INVITE_LIFETIME;

    // The organisation's row is locked first, here and in `accept`, so the two never wait on each other.
    let row = transaction
        .query_opt(
            "SELECT EXISTS (SELECT 1 FROM users WHERE tenant_id = tenants.id),
                    EXISTS (SELECT 1 FROM tenant_hostnames WHERE tenant_id = tenants.id)
             FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    if row.get::<_, bool>(0) {
        return Err(Error::Conflict(
            "this organisation already has an administrator".to_owned(),
        ));
    }
    if !row.get::<_, bool>(1) {
        return Err(Error::Conflict(
            "give the organisation a hostname first: the invite is accepted there".to_owned(),
        ));
    }
    transaction
        .execute(
            "DELETE FROM tenant_invites WHERE tenant_id = $1::text::uuid AND accepted_at IS NULL",
            &[&tenant.as_str()],
        )
        .await?;
    // An invite with no language writes the row it always wrote, so only a chosen language needs 0060's column.
    let inserted = match locale {
        None => {
            transaction
                .execute(
                    "INSERT INTO tenant_invites (token_hash, tenant_id, email, issued_by, expires_at)
                     VALUES ($1, $2::text::uuid, $3, $4::text::uuid, $5)",
                    &[
                        &token_hash,
                        &tenant.as_str(),
                        &email,
                        &by.operator_id.as_str(),
                        &expires_at,
                    ],
                )
                .await
        }
        Some(locale) => {
            transaction
                .execute(
                    "INSERT INTO tenant_invites (token_hash, tenant_id, email, issued_by, expires_at, locale)
                     VALUES ($1, $2::text::uuid, $3, $4::text::uuid, $5, $6)",
                    &[
                        &token_hash,
                        &tenant.as_str(),
                        &email,
                        &by.operator_id.as_str(),
                        &expires_at,
                        &locale.as_str(),
                    ],
                )
                .await
        }
    };
    inserted?;
    audit::record(
        transaction,
        Some(tenant),
        Actor::Operator(by),
        "invite.issued",
        &email,
    )
    .await?;
    Ok(IssuedInvite {
        token,
        email,
        expires_at: time::timestamp(expires_at)?,
    })
}

/// What an open invite says. The same `NotFound` whether the token is wrong, used, expired or another
/// organisation's, so the answer tells nothing about which.
pub async fn peek(database: &Database, tenant: &TenantId, token: &str) -> Result<InviteDetails> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenant_invites.email, tenants.name, tenants.time_zone, tenant_invites.expires_at
             FROM tenant_invites JOIN tenants ON tenants.id = tenant_invites.tenant_id
             WHERE tenant_invites.token_hash = $1 AND tenant_invites.tenant_id = $2::text::uuid
               AND tenant_invites.accepted_at IS NULL AND tenant_invites.expires_at > now()",
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?;
    Ok(InviteDetails {
        email: row.get(0),
        organisation: Organisation {
            name: row.get(1),
            time_zone: zone(row.get(2))?,
        },
        expires_at: time::timestamp(row.get::<_, SystemTime>(3))?,
    })
}

/// Accept an invite: set the organisation up and create its first administrator, with the invite's
/// address, in one transaction. Everything the administrator typed is checked before the invite is
/// touched, so a mistake does not use it up.
pub async fn accept(
    database: &Database,
    tenant: &TenantId,
    token: &str,
    setup: &TenantSetup,
) -> Result<UserId> {
    let organisation = setup.organisation.cleaned()?;
    let name = clean_name("administrator", &setup.administrator.name)?;
    password::check_strength(&setup.administrator.password).map_err(Error::Invalid)?;
    let extensions = match &setup.extensions {
        Some(range) => range.extensions()?,
        None => Vec::new(),
    };
    let password_hash = hash_password(&setup.administrator.password).await?;
    let token_hash = password::token_hash(token);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let has_administrator: bool = transaction
        .query_opt(
            "SELECT EXISTS (SELECT 1 FROM users WHERE tenant_id = tenants.id)
             FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?
        .get(0);
    // The language is read through the row as JSON, which names a column only if the schema has it, so a
    // database not yet at 0060 accepts an invite exactly as before rather than failing on a missing column.
    let invited = transaction
        .query_opt(
            "SELECT email, to_jsonb(tenant_invites) ->> 'locale' FROM tenant_invites
             WHERE token_hash = $1 AND tenant_id = $2::text::uuid
               AND accepted_at IS NULL AND expires_at > now()
             FOR UPDATE",
            &[&token_hash, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?;
    let email: String = invited.get(0);
    let locale = invited
        .get::<_, Option<String>>(1)
        .map(|code| {
            Locale::parse(&code).ok_or_else(|| Error::Corrupt {
                what: "invitation",
                reason: format!("{code} is not a language this release knows"),
            })
        })
        .transpose()?;
    if has_administrator {
        return Err(Error::Conflict(
            "this organisation already has an administrator".to_owned(),
        ));
    }
    transaction
        .execute(
            "UPDATE tenants SET name = $2, time_zone = $3 WHERE id = $1::text::uuid",
            &[
                &tenant.as_str(),
                &organisation.name,
                &organisation.time_zone.as_str(),
            ],
        )
        .await?;
    let user: String = transaction
        .query_one(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, $2, $3, $4, 'admin') RETURNING id::text",
            &[&tenant.as_str(), &email, &name, &password_hash],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{email} already has an administrator account")
        }))?
        .get(0);
    // The language the operator issued the invite in is the administrator's own from the start, as if they
    // had chosen it; they can change it like any other choice of theirs.
    if let Some(locale) = locale {
        transaction
            .execute(
                "UPDATE users SET locale = $2 WHERE id = $1::text::uuid",
                &[&user, &locale.as_str()],
            )
            .await?;
    }
    crate::extensions::refuse_emergency_numbers(
        &transaction,
        tenant,
        "extensions",
        extensions.iter().map(|(number, _)| number.as_str()),
    )
    .await?;
    for (number, name) in &extensions {
        transaction
            .execute(
                "INSERT INTO extensions (tenant_id, number, name) VALUES ($1::text::uuid, $2, $3)",
                &[&tenant.as_str(), &number.as_str(), name],
            )
            .await?;
        // Each with the mailbox of its own, as an extension created afterwards gets: an organisation
        // that has just been set up takes messages without anybody configuring it to.
        crate::mailboxes::insert_personal(&transaction, tenant, number, name).await?;
    }
    transaction
        .execute(
            "UPDATE tenant_invites SET accepted_at = now() WHERE token_hash = $1",
            &[&token_hash],
        )
        .await?;
    // The administrator the invite has just created is the one who set the organisation up.
    let administrator = SessionUser {
        user_id: UserId::new(user),
        tenant_id: tenant.clone(),
        name,
        email,
        role: crate::users::Role::Admin,
    };
    audit::record(
        &transaction,
        Some(tenant),
        Actor::User(&administrator),
        "invite.accepted",
        &administrator.email,
    )
    .await?;
    transaction.commit().await?;
    Ok(administrator.user_id)
}
