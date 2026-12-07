//! Signing in and out of an organisation. A session belongs to one organisation and is only found
//! when asked for on that organisation's behalf (for a request to one of its hostnames), so a session
//! sent to another organisation is no session there.

use std::time::{Duration, SystemTime};

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::audit::Actor;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::password_lockout::{self, Account};
use crate::second_factor::{self, SignedIn, SigningIn};
use crate::second_factor_policy::{self, Facts, SecondFactorStanding, SignedInWith};
use crate::security_policy;
use crate::users::Role;
use crate::{TenantId, UserId, password};

/// How long a session lasts after signing in.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Who a session belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionUser {
    pub user_id: UserId,
    #[serde(skip)]
    pub tenant_id: TenantId,
    pub name: String,
    pub email: String,
    /// What they may do in the organisation, read afresh with every request, so a role change or a
    /// removal takes effect on the next one.
    pub role: Role,
}

/// A new session: the token for the cookie and when it expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub token: String,
    pub expires_at: SystemTime,
}

/// Start a session for a user who has just proven who they are (setup, sign-in), made the way
/// `signed_in_with` says, which is what a requirement for a second factor reads it by.
pub async fn start(
    database: &Database,
    user: &UserId,
    signed_in_with: SignedInWith,
) -> Result<NewSession> {
    let connection = database.get().await?;
    start_in(&*connection, user, signed_in_with).await
}

/// Start a user's session through `client`, such as in the transaction that proved who they are.
pub(crate) async fn start_in(
    client: &impl GenericClient,
    user: &UserId,
    signed_in_with: SignedInWith,
) -> Result<NewSession> {
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + SESSION_LIFETIME;
    client
        .execute(
            "INSERT INTO sessions (token_hash, user_id, tenant_id, expires_at, signed_in_with)
             SELECT $1, id, tenant_id, $3, $4 FROM users WHERE id = $2::text::uuid",
            &[
                &token_hash,
                &user.as_str(),
                &expires_at,
                &signed_in_with.as_str(),
            ],
        )
        .await?;
    client
        .execute("DELETE FROM sessions WHERE expires_at < now()", &[])
        .await?;
    Ok(NewSession { token, expires_at })
}

/// Sign in to an organisation with an e-mail address and password, at `now`: a session, or, for an
/// account with a second factor on, a pending sign-in that its code completes
/// ([`second_factor::complete_user_sign_in`]). `None` when the address or the password is wrong, or
/// the account is another organisation's; which one is not revealed, not even through timing.
///
/// # Errors
/// [`Error::AccountLocked`] when wrong passwords have locked password sign-in for the address
/// ([`password_lockout`]), checked before the password is, so the same whether it was right or wrong.
pub async fn sign_in(
    database: &Database,
    tenant: &TenantId,
    email: &str,
    secret: &str,
    now: jiff::Timestamp,
) -> Result<Option<SignedIn>> {
    let guard = {
        let connection = database.get().await?;
        password_lockout::guard(&*connection, Account::User { tenant, email }, now).await?
    };
    let (known, stored) = {
        let connection = database.get().await?;
        let row = connection
            .query_opt(
                "SELECT id::text, password_hash, name, email, role FROM users
                 WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2)",
                &[&tenant.as_str(), &email.trim()],
            )
            .await?;
        match row {
            None => (None, None),
            Some(row) => {
                let user = SessionUser {
                    user_id: UserId::new(row.get::<_, String>(0)),
                    tenant_id: tenant.clone(),
                    name: row.get(2),
                    email: row.get(3),
                    role: Role::parse(row.get(4))?,
                };
                // An account an identity provider made has no password, so no password opens it: checked
                // like an address with no account, which takes as long and says nothing more.
                let stored = row
                    .get::<_, Option<String>>(1)
                    .map(|hash| (user.user_id.clone(), hash));
                (Some(user), stored)
            }
        }
    };
    match check_password(stored, secret).await? {
        Some(user) => {
            {
                let connection = database.get().await?;
                guard.right_password(&*connection).await?;
            }
            Ok(Some(
                second_factor::after_password(
                    database,
                    SigningIn::User {
                        user: &user,
                        tenant,
                    },
                    now,
                )
                .await?,
            ))
        }
        None => {
            guard
                .wrong_password(database, known.as_ref().map(Actor::User), now)
                .await?;
            Ok(None)
        }
    }
}

/// Check a password against a stored account, taking as long whether or not the account exists, so
/// timing tells neither which addresses have an account nor which part was wrong. The account's id
/// when the password matches.
pub(crate) async fn check_password<I: Send + 'static>(
    stored: Option<(I, String)>,
    secret: &str,
) -> Result<Option<I>> {
    let secret = secret.to_owned();
    tokio::task::spawn_blocking(move || match stored {
        Some((account, hash)) => password::verify(&secret, &hash).then_some(account),
        None => {
            password::verify_nothing(&secret);
            None
        }
    })
    .await
    .map_err(|_| Error::Invalid("checking the password was interrupted".to_owned()))
}

/// Hash a new password for storage, on a blocking thread like [`check_password`]: at the iterations it
/// takes, hashing on the runtime would hold up the other requests sharing its thread.
pub(crate) async fn hash_password(secret: &str) -> Result<String> {
    let secret = secret.to_owned();
    tokio::task::spawn_blocking(move || password::hash(&secret))
        .await
        .map_err(|_| Error::Invalid("hashing the password was interrupted".to_owned()))?
}

/// The user a session token belongs to, if the session is the organisation's, exists and has not
/// expired. It says nothing of the second factor requirement: a request that is answered for the user
/// reads [`user_with_standing`].
pub async fn user(
    database: &Database,
    tenant: &TenantId,
    token: &str,
) -> Result<Option<SessionUser>> {
    Ok(user_with_standing(database, tenant, token)
        .await?
        .map(|(user, _)| user))
}

/// [`user`], and where the session stands against the second factor requirement
/// ([`second_factor_policy::standing`]), decided now from facts read in the same query, so a requirement
/// turned on, and an account enrolling, reach a session already open with its next request.
///
/// A session unused for longer than the deployment's idle timeout for organisation users
/// ([`crate::security_policy`], off unless set) is no session, exactly as an expired one is. Every request
/// it does answer counts as use: `last_seen_at` is written when it is a minute old, so a busy console does
/// not write on every request.
pub async fn user_with_standing(
    database: &Database,
    tenant: &TenantId,
    token: &str,
) -> Result<Option<(SessionUser, SecondFactorStanding)>> {
    let connection = database.get().await?;
    let token_hash = password::token_hash(token);
    let row = connection
        .query_opt(
            &format!(
                "SELECT users.id::text, users.tenant_id::text, users.name, users.email, users.role,
                        sessions.last_seen_at < now() - {refresh}, {facts}
                 FROM sessions JOIN {tables} ON users.id = sessions.user_id
                 WHERE sessions.token_hash = $1 AND sessions.tenant_id = $2::text::uuid
                   AND sessions.expires_at > now() AND {not_idle}",
                refresh = security_policy::SEEN_REFRESH,
                facts = second_factor_policy::user_fact_columns(),
                tables = second_factor_policy::user_tables(),
                not_idle = security_policy::USER_SESSION_NOT_IDLE,
            ),
            &[&token_hash, &tenant.as_str()],
        )
        .await?;
    let Some(row) = row else { return Ok(None) };
    if row.get::<_, bool>(5) {
        connection
            .execute(
                "UPDATE sessions SET last_seen_at = now() WHERE token_hash = $1",
                &[&token_hash],
            )
            .await?;
    }
    let standing = Facts::read(&row, 6)?.standing();
    Ok(Some((
        SessionUser {
            user_id: UserId::new(row.get::<_, String>(0)),
            tenant_id: TenantId::new(row.get::<_, String>(1)),
            name: row.get(2),
            email: row.get(3),
            role: Role::parse(row.get(4))?,
        },
        standing,
    )))
}

/// End one of the organisation's sessions. Another organisation's session is left alone.
pub async fn end(database: &Database, tenant: &TenantId, token: &str) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM sessions WHERE token_hash = $1 AND tenant_id = $2::text::uuid",
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?;
    Ok(())
}
