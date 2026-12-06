//! Where call detail records are sent: the receivers and their credentials.
//!
//! The same two layers as [`crate::recording_delivery`], and the same credentials in the same way (a token the
//! administrator supplies, a signing secret siphon-pbx generates and shows once, both sealed under the master
//! key to their own row and column, the address checked when it is saved and again before every send). What
//! differs is how the two receivers relate.
//!
//! **Both receivers get a record; neither wins.** A recording goes to one place, so an organisation's own
//! receiver replaces the operator's there. A call detail record is the platform's billing and mediation input
//! as much as the organisation's own CRM's, so the operator's receiver gets **every** organisation's records
//! and an organisation's own receiver (where the operator lets it set one, and while it is `enabled`) gets
//! that organisation's as well. `cdr_webhook::enqueue` writes one outbox row per receiver there is.
//!
//! The signature, the headers and the URL rule are recording delivery's; see its module documentation.

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::recording_delivery::{
    AddressWords, DeploymentApplied, DeploymentSettings, DeploymentView, OrganisationSettings,
    OwnView, Receiver, Source, WantedDeployment, Written, check_address, check_token,
    generate_signing_secret, given, open_value, seal_value, sealing_key,
};
use crate::seal::MasterKey;
use crate::voice_bots::PrivateNetworks;

const DEPLOYMENT_TABLE: &str = "deployment_cdr_delivery";
const TENANT_TABLE: &str = "tenant_cdr_delivery";
const TOKEN_COLUMN: &str = "token";
const SIGNING_COLUMN: &str = "signing_secret";
/// The row a deployment-wide secret is sealed to: the table holds exactly one.
const DEPLOYMENT_ROW: &str = "singleton";

/// Which of the two receivers a record is sent to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The operator's, which gets every organisation's records.
    Deployment,
    /// The organisation's own, which gets that organisation's.
    Organisation,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Deployment => "deployment",
            Self::Organisation => "organisation",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        [Self::Deployment, Self::Organisation]
            .into_iter()
            .find(|target| target.as_str() == text)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "{text:?} is not a receiver: use deployment or organisation"
                ))
            })
    }
}

/// A CDR receiver's address, checked: [`crate::recording_delivery::check_url`]'s rule in this receiver's words.
pub fn check_url(text: &str, private_networks: &PrivateNetworks) -> Result<String> {
    check_address(
        text,
        private_networks,
        &AddressWords {
            noun: "receiver address",
            example: "https://receiver.example.com/cdrs",
            credentials: "the token is a setting of its own",
            exposure: "the receiver's token and every call detail record would cross the network in clear text",
            instead: "serve the receiver over https://, or run it on this machine and reach it over loopback",
            crossing: "the token, the signature and the records then cross that network in clear text too",
        },
    )
    .map(|(url, _)| url)
}

/// The operator's receiver, as the console reads it. Neither secret is in it.
pub async fn deployment(client: &impl GenericClient) -> Result<DeploymentView> {
    let row = client
        .query_one(
            "SELECT url, token IS NOT NULL, signing_secret IS NOT NULL, organisations_may_set_their_own
             FROM deployment_cdr_delivery",
            &[],
        )
        .await?;
    Ok(DeploymentView {
        url: row.get(0),
        has_token: row.get(1),
        has_signing_secret: row.get(2),
        organisations_may_set_their_own: row.get(3),
    })
}

/// What an organisation sees: its own receiver, whether it may set one, and where the operator's receiver
/// (which gets the organisation's records too) is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationView {
    pub own: Option<OwnView>,
    /// The operator's say: false while organisations may not set a receiver of their own.
    pub organisations_may_set_their_own: bool,
    /// Whether the organisation's own receiver is being sent to now: set, enabled and allowed.
    pub own_in_use: bool,
    /// Where the operator's receiver is, when there is one. It gets this organisation's records as well; its
    /// credentials are never shown.
    pub deployment_url: Option<String>,
}

/// Set the operator's receiver, or change it. The first time it needs a token and makes the signing secret,
/// which is returned once; after that a write without a token keeps the one it has.
pub async fn set_deployment(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    private_networks: &PrivateNetworks,
    settings: &DeploymentSettings,
) -> Result<Written<DeploymentView>> {
    let url = check_url(&settings.url, private_networks)?;
    let token = given(settings.token.as_deref())
        .map(check_token)
        .transpose()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let before = transaction
        .query_one(
            "SELECT url IS NOT NULL, organisations_may_set_their_own
             FROM deployment_cdr_delivery FOR UPDATE",
            &[],
        )
        .await?;
    let existed: bool = before.get(0);
    let allowed_before: bool = before.get(1);
    let allowed = settings
        .organisations_may_set_their_own
        .unwrap_or(allowed_before);
    let mut shown = None;
    if existed {
        let sealed = token
            .as_deref()
            .map(|token| {
                seal_value(
                    sealing_key(key)?,
                    DEPLOYMENT_TABLE,
                    TOKEN_COLUMN,
                    DEPLOYMENT_ROW,
                    token,
                )
            })
            .transpose()?;
        transaction
            .execute(
                "UPDATE deployment_cdr_delivery
                 SET url = $1, token = COALESCE($2::bytea, token),
                     organisations_may_set_their_own = $3, updated_at = now()",
                &[&url, &sealed, &allowed],
            )
            .await?;
    } else {
        let Some(token) = token else {
            return Err(first_write_needs_a_token());
        };
        let secret = generate_signing_secret()?;
        let sealing = sealing_key(key)?;
        let sealed_token = seal_value(
            sealing,
            DEPLOYMENT_TABLE,
            TOKEN_COLUMN,
            DEPLOYMENT_ROW,
            &token,
        )?;
        let sealed_secret = seal_value(
            sealing,
            DEPLOYMENT_TABLE,
            SIGNING_COLUMN,
            DEPLOYMENT_ROW,
            &secret,
        )?;
        transaction
            .execute(
                "UPDATE deployment_cdr_delivery
                 SET url = $1, token = $2, signing_secret = $3,
                     organisations_may_set_their_own = $4, updated_at = now()",
                &[&url, &sealed_token, &sealed_secret, &allowed],
            )
            .await?;
        shown = Some(secret);
    }
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_cdr_delivery.set",
        &url,
    )
    .await?;
    if allowed != allowed_before {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_cdr_delivery.organisations_may_set_their_own",
            if allowed { "on" } else { "off" },
        )
        .await?;
    }
    let settings = deployment(&transaction).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: shown,
    })
}

fn first_write_needs_a_token() -> Error {
    Error::Invalid(
        "the receiver needs a token the first time it is set: it is sent as the Authorization: Bearer of every record"
            .to_owned(),
    )
}

/// Make the operator's signing secret anew and return it, once. The old one stops verifying at once.
pub async fn rotate_deployment_secret(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
) -> Result<Written<DeploymentView>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let configured: bool = transaction
        .query_one(
            "SELECT url IS NOT NULL FROM deployment_cdr_delivery FOR UPDATE",
            &[],
        )
        .await?
        .get(0);
    if !configured {
        return Err(Error::Conflict(
            "no receiver is set, so there is no signing secret to rotate".to_owned(),
        ));
    }
    let secret = generate_signing_secret()?;
    let sealed = seal_value(
        sealing_key(key)?,
        DEPLOYMENT_TABLE,
        SIGNING_COLUMN,
        DEPLOYMENT_ROW,
        &secret,
    )?;
    transaction
        .execute(
            "UPDATE deployment_cdr_delivery SET signing_secret = $1, updated_at = now()",
            &[&sealed],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_cdr_delivery.rotate_signing_secret",
        "deployment",
    )
    .await?;
    let settings = deployment(&transaction).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: Some(secret),
    })
}

/// Clear the operator's receiver, its secrets with it. Records already queued for it stay in the outbox and
/// are given up with a reason when they come due, as no receiver is left.
pub async fn clear_deployment(database: &Database, by: &SessionOperator) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "UPDATE deployment_cdr_delivery
             SET url = NULL, token = NULL, signing_secret = NULL, updated_at = now()",
            &[],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_cdr_delivery.cleared",
        "deployment",
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Make the deployment's receiver what `wanted` says, for configuration management: the signing secret is
/// supplied, and the stored secrets are opened to compare, so applying the same files twice writes nothing
/// and records nothing. With `write` false it only reports what would change.
pub async fn apply_deployment(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    wanted: &WantedDeployment,
    write: bool,
) -> Result<DeploymentApplied> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            "SELECT url, token, signing_secret, organisations_may_set_their_own
             FROM deployment_cdr_delivery FOR UPDATE",
            &[],
        )
        .await?;
    let stored_url: Option<String> = row.get(0);
    let stored_allowed: bool = row.get(3);
    let opened = |column: usize, name: &'static str| -> Result<Option<String>> {
        row.get::<_, Option<Vec<u8>>>(column)
            .map(|sealed| open_value(key, DEPLOYMENT_TABLE, name, DEPLOYMENT_ROW, &sealed))
            .transpose()
    };
    let (stored_token, stored_secret) = if stored_url.is_some() {
        (opened(1, TOKEN_COLUMN)?, opened(2, SIGNING_COLUMN)?)
    } else {
        (None, None)
    };
    let allowed = wanted
        .organisations_may_set_their_own
        .unwrap_or(stored_allowed);
    let changed: Vec<&'static str> = [
        ("url", stored_url.as_deref() != Some(wanted.url.as_str())),
        (
            "token",
            stored_token.as_deref() != Some(wanted.token.as_str()),
        ),
        (
            "signing_secret",
            stored_secret.as_deref() != Some(wanted.signing_secret.as_str()),
        ),
        ("organisations_may_set_their_own", allowed != stored_allowed),
    ]
    .into_iter()
    .filter(|(_, differs)| *differs)
    .map(|(name, _)| name)
    .collect();
    if changed.is_empty() || !write {
        return Ok(DeploymentApplied {
            changed,
            written: false,
        });
    }
    let sealing = sealing_key(key)?;
    let sealed_token = seal_value(
        sealing,
        DEPLOYMENT_TABLE,
        TOKEN_COLUMN,
        DEPLOYMENT_ROW,
        &wanted.token,
    )?;
    let sealed_secret = seal_value(
        sealing,
        DEPLOYMENT_TABLE,
        SIGNING_COLUMN,
        DEPLOYMENT_ROW,
        &wanted.signing_secret,
    )?;
    transaction
        .execute(
            "UPDATE deployment_cdr_delivery
             SET url = $1, token = $2, signing_secret = $3, organisations_may_set_their_own = $4,
                 updated_at = now()",
            &[&wanted.url, &sealed_token, &sealed_secret, &allowed],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_cdr_delivery.set",
        &wanted.url,
    )
    .await?;
    if changed.contains(&"signing_secret") && stored_secret.is_some() {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_cdr_delivery.rotate_signing_secret",
            "deployment",
        )
        .await?;
    }
    if allowed != stored_allowed {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_cdr_delivery.organisations_may_set_their_own",
            if allowed { "on" } else { "off" },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(DeploymentApplied {
        changed,
        written: true,
    })
}

/// An organisation's view: its own receiver, whether it may set one, and where the operator's is.
pub async fn organisation(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<OrganisationView> {
    let deployment = deployment(client).await?;
    let own = client
        .query_opt(
            "SELECT url, enabled, token IS NOT NULL, signing_secret IS NOT NULL
             FROM tenant_cdr_delivery WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .map(|row| OwnView {
            url: row.get(0),
            enabled: row.get(1),
            has_token: row.get(2),
            has_signing_secret: row.get(3),
        });
    let own_in_use = own
        .as_ref()
        .is_some_and(|own| own.enabled && deployment.organisations_may_set_their_own);
    Ok(OrganisationView {
        own,
        organisations_may_set_their_own: deployment.organisations_may_set_their_own,
        own_in_use,
        deployment_url: deployment.url,
    })
}

/// Set the organisation's own receiver, or change it. Refused while the operator does not let organisations set
/// one. The first time it needs a token and makes the signing secret, which is returned once.
pub async fn set_organisation(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    private_networks: &PrivateNetworks,
    settings: &OrganisationSettings,
) -> Result<Written<OrganisationView>> {
    let url = check_url(&settings.url, private_networks)?;
    let token = given(settings.token.as_deref())
        .map(check_token)
        .transpose()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let allowed: bool = transaction
        .query_one(
            "SELECT organisations_may_set_their_own FROM deployment_cdr_delivery FOR SHARE",
            &[],
        )
        .await?
        .get(0);
    if !allowed {
        return Err(Error::Conflict(
            "the operator does not let organisations set a receiver of their own for call detail records, so this organisation cannot"
                .to_owned(),
        ));
    }
    let existing = transaction
        .query_opt(
            "SELECT enabled FROM tenant_cdr_delivery WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?;
    let mut shown = None;
    let enabled = settings
        .enabled
        .unwrap_or_else(|| existing.as_ref().is_none_or(|row| row.get(0)));
    if existing.is_some() {
        let sealed = token
            .as_deref()
            .map(|token| {
                seal_value(
                    sealing_key(key)?,
                    TENANT_TABLE,
                    TOKEN_COLUMN,
                    tenant.as_str(),
                    token,
                )
            })
            .transpose()?;
        transaction
            .execute(
                "UPDATE tenant_cdr_delivery
                 SET url = $2, token = COALESCE($3::bytea, token), enabled = $4, updated_at = now()
                 WHERE tenant_id = $1::text::uuid",
                &[&tenant.as_str(), &url, &sealed, &enabled],
            )
            .await?;
    } else {
        let Some(token) = token else {
            return Err(first_write_needs_a_token());
        };
        let secret = generate_signing_secret()?;
        let sealing = sealing_key(key)?;
        let sealed_token =
            seal_value(sealing, TENANT_TABLE, TOKEN_COLUMN, tenant.as_str(), &token)?;
        let sealed_secret = seal_value(
            sealing,
            TENANT_TABLE,
            SIGNING_COLUMN,
            tenant.as_str(),
            &secret,
        )?;
        transaction
            .execute(
                "INSERT INTO tenant_cdr_delivery (tenant_id, url, token, signing_secret, enabled)
                 VALUES ($1::text::uuid, $2, $3, $4, $5)",
                &[
                    &tenant.as_str(),
                    &url,
                    &sealed_token,
                    &sealed_secret,
                    &enabled,
                ],
            )
            .await?;
        shown = Some(secret);
    }
    audit::record(&transaction, Some(tenant), by, "cdr_delivery.set", &url).await?;
    let settings = organisation(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: shown,
    })
}

/// Make the organisation's signing secret anew and return it, once.
pub async fn rotate_organisation_secret(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
) -> Result<Written<OrganisationView>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM tenant_cdr_delivery WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .is_some();
    if !exists {
        return Err(Error::NotFound("call detail record receiver"));
    }
    let secret = generate_signing_secret()?;
    let sealed = seal_value(
        sealing_key(key)?,
        TENANT_TABLE,
        SIGNING_COLUMN,
        tenant.as_str(),
        &secret,
    )?;
    transaction
        .execute(
            "UPDATE tenant_cdr_delivery SET signing_secret = $2, updated_at = now()
             WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str(), &sealed],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "cdr_delivery.rotate_signing_secret",
        "organisation",
    )
    .await?;
    let settings = organisation(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: Some(secret),
    })
}

/// Remove the organisation's own receiver, its secrets with it. Records already queued for it are given up
/// with a reason when they come due.
pub async fn remove_organisation(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .execute(
            "DELETE FROM tenant_cdr_delivery WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("call detail record receiver"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "cdr_delivery.removed",
        "organisation",
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// The receiver `target` names for `tenant` as a send uses it, credentials opened: `None` when there is none
/// (the operator's cleared, the organisation's removed, disabled, or no longer allowed).
pub async fn resolve(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    target: Target,
) -> Result<Option<Receiver>> {
    match target {
        Target::Organisation => {
            let Some(row) = client
                .query_opt(
                    "SELECT own.url, own.token, own.signing_secret
                     FROM tenant_cdr_delivery own
                     JOIN deployment_cdr_delivery policy ON policy.singleton
                     WHERE own.tenant_id = $1::text::uuid AND own.enabled
                       AND policy.organisations_may_set_their_own",
                    &[&tenant.as_str()],
                )
                .await?
            else {
                return Ok(None);
            };
            let (token, signing): (Vec<u8>, Vec<u8>) = (row.get(1), row.get(2));
            Ok(Some(Receiver::opened(
                row.get(0),
                Source::Organisation,
                open_value(key, TENANT_TABLE, TOKEN_COLUMN, tenant.as_str(), &token)?,
                open_value(key, TENANT_TABLE, SIGNING_COLUMN, tenant.as_str(), &signing)?,
            )))
        }
        Target::Deployment => {
            let row = client
                .query_one(
                    "SELECT url, token, signing_secret FROM deployment_cdr_delivery",
                    &[],
                )
                .await?;
            let Some(url) = row.get::<_, Option<String>>(0) else {
                return Ok(None);
            };
            let (token, signing): (Vec<u8>, Vec<u8>) = (row.get(1), row.get(2));
            Ok(Some(Receiver::opened(
                url,
                Source::Deployment,
                open_value(key, DEPLOYMENT_TABLE, TOKEN_COLUMN, DEPLOYMENT_ROW, &token)?,
                open_value(
                    key,
                    DEPLOYMENT_TABLE,
                    SIGNING_COLUMN,
                    DEPLOYMENT_ROW,
                    &signing,
                )?,
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receiver_is_named_deployment_or_organisation_and_nothing_else() {
        assert_eq!(Target::parse("deployment").ok(), Some(Target::Deployment));
        assert_eq!(
            Target::parse("organisation").ok(),
            Some(Target::Organisation)
        );
        for text in ["", "tenant", "Deployment", "both"] {
            assert!(Target::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn the_address_rule_is_the_recording_receivers_in_this_receivers_words() {
        let none = PrivateNetworks::none();
        for url in ["https://receiver.example.com/cdrs", "http://127.0.0.1:9/in"] {
            assert!(check_url(url, &none).is_ok(), "{url}");
            assert!(
                crate::recording_delivery::check_url(url, &none).is_ok(),
                "{url}"
            );
        }
        let refused = check_url("http://receiver.example.com/cdrs", &none)
            .expect_err("plain http off loopback")
            .to_string();
        assert!(refused.contains("call detail record"), "{refused}");
        assert!(check_url("https://user:secret@receiver.example.com/", &none).is_err());
    }
}
