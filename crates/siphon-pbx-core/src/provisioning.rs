//! Provisioning links: how a phone is set up without anybody typing a credential into it.
//!
//! An administrator asks for a link for an extension. What comes back is a URL on one of the
//! organisation's own hostnames, carrying a token that works once and expires in minutes. Opening
//! it returns that extension's configuration for the phone that asked (see [`crate::linphone`]),
//! and spends the token. The console shows the URL as a QR code as well, which is the whole point
//! on a mobile: the phone's camera reads it and Linphone applies it.
//!
//! The link is a credential. The configuration it returns carries the extension's MD5 HA1, which
//! answers a digest challenge exactly as the password does, so anyone who fetches the link can
//! register as that extension. Hence: a short life, one use, only the token's SHA-256 stored, and a
//! new link voiding the one before it. Issuing is the accountable act, so that is what the audit
//! log records: an administrator chose to hand a credential out. Spending a link has no actor to
//! record (whoever fetched it held the link and nothing else), so it is written on the token row as
//! `used_at` and logged, rather than attributed to somebody who was not there.
//!
//! Nothing here is Linphone-specific. A profile is what any phone needs to register, and the
//! document a given phone reads is rendered from it.

use std::time::{Duration, SystemTime};

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::sessions::SessionUser;
use crate::{TenantId, password, time};
use siphon_pbx_flow::ids::ExtensionId;

/// How long a provisioning link stays usable. Long enough to walk to the phone with it, short
/// enough that a link left in a chat window is worthless by the time anyone finds it.
pub const PROVISIONING_LIFETIME: Duration = Duration::from_secs(15 * 60);

/// A link just issued. The token is shown this once; no `Debug`, so it cannot end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedLink {
    pub token: String,
    pub expires_at: jiff::Timestamp,
}

/// What a phone needs to register as an extension. Read out of storage when a link is spent, and
/// never written down anywhere else.
#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    /// The extension's number, which is also the SIP username.
    pub number: String,
    /// What to show as the caller's name on the phone.
    pub name: String,
    /// The organisation's SIP domain: where the phone registers.
    pub sip_domain: String,
    /// The realm the stored digest was made for, which is the SIP domain while the credential is
    /// current.
    pub realm: String,
    /// The MD5 HA1 of the extension's credential, which the phone answers a challenge with in place
    /// of the password nobody kept.
    pub ha1_md5: String,
}

/// Issue a provisioning link for an extension. Refused while the extension has no credential, or
/// while the digests it has were made for a SIP domain the organisation no longer uses: there would
/// be nothing for a phone to register with. Any link issued before and not used stops working.
pub async fn issue(
    database: &Database,
    by: &SessionUser,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<IssuedLink> {
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + PROVISIONING_LIFETIME;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The credential and the organisation's SIP domain are read under one lock, so a domain change
    // cannot land between the check and the link being issued.
    let row = transaction
        .query_opt(
            "SELECT extension_credentials.realm = tenants.sip_domain
             FROM extensions
             JOIN tenants ON tenants.id = extensions.tenant_id
             LEFT JOIN extension_credentials
               ON extension_credentials.tenant_id = extensions.tenant_id
              AND extension_credentials.number = extensions.number
             WHERE extensions.tenant_id = $1::text::uuid AND extensions.number = $2
             FOR SHARE OF tenants",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?;
    match row.get::<_, Option<bool>>(0) {
        Some(true) => {}
        Some(false) => {
            return Err(Error::Conflict(
                "this extension's password was issued for a SIP domain the organisation no longer \
                 uses: give it a new password first"
                    .to_owned(),
            ));
        }
        None => {
            return Err(Error::Conflict(
                "this extension has no password yet: issue one, then a provisioning link sets a \
                 phone up with it"
                    .to_owned(),
            ));
        }
    }
    // The link issued before this one is void, used or not, and so is anything long expired.
    transaction
        .execute(
            "DELETE FROM extension_provisioning_tokens
             WHERE (tenant_id = $1::text::uuid AND number = $2) OR expires_at < now() - interval '1 day'",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO extension_provisioning_tokens
                 (token_hash, tenant_id, number, issued_by, expires_at)
             VALUES ($1, $2::text::uuid, $3, $4::text::uuid, $5)",
            &[
                &token_hash,
                &tenant.as_str(),
                &number.as_str(),
                &by.user_id.as_str(),
                &expires_at,
            ],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        Actor::User(by),
        "provisioning.issued",
        number.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(IssuedLink {
        token,
        expires_at: time::timestamp(expires_at)?,
    })
}

/// Spend a provisioning link and read the profile it stands for. The same `NotFound` whether the
/// token is wrong, already used, expired or another organisation's, so the answer tells an
/// unauthenticated caller nothing about which.
pub async fn redeem(database: &Database, tenant: &TenantId, token: &str) -> Result<Profile> {
    let token_hash = password::token_hash(token);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The row is locked and marked used in the same transaction the profile is read in, so two
    // requests with one token cannot both be answered.
    let row = transaction
        .query_opt(
            "SELECT extensions.number, extensions.name, tenants.sip_domain,
                    extension_credentials.realm, extension_credentials.ha1_md5
             FROM extension_provisioning_tokens AS token
             JOIN extensions
               ON extensions.tenant_id = token.tenant_id AND extensions.number = token.number
             JOIN tenants ON tenants.id = token.tenant_id
             JOIN extension_credentials
               ON extension_credentials.tenant_id = token.tenant_id
              AND extension_credentials.number = token.number
             WHERE token.token_hash = $1 AND token.tenant_id = $2::text::uuid
               AND token.used_at IS NULL AND token.expires_at > now()
               AND extension_credentials.realm = tenants.sip_domain
             FOR UPDATE OF token",
            &[&token_hash, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("provisioning link"))?;
    let profile = Profile {
        number: row.get(0),
        name: row.get(1),
        sip_domain: row.get(2),
        realm: row.get(3),
        ha1_md5: row.get(4),
    };
    transaction
        .execute(
            "UPDATE extension_provisioning_tokens SET used_at = now() WHERE token_hash = $1",
            &[&token_hash],
        )
        .await?;
    transaction.commit().await?;
    tracing::info!(
        tenant = %tenant.as_str(),
        extension = %profile.number,
        "provisioning link used"
    );
    Ok(profile)
}
