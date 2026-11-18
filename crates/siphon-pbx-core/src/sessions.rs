//! Signing in and out of an organisation. A session belongs to one organisation and is only found
//! when asked for on that organisation's behalf (for a request to one of its hostnames), so a session
//! sent to another organisation is no session there.

use std::time::{Duration, SystemTime};

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::second_factor::{self, SignedIn, SigningIn};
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

/// Start a session for a user who has just proven who they are (setup, sign-in).
pub async fn start(database: &Database, user: &UserId) -> Result<NewSession> {
    let connection = database.get().await?;
    start_in(&*connection, user).await
}

/// Start a user's session through `client`, such as in the transaction that proved who they are.
pub(crate) async fn start_in(client: &impl GenericClient, user: &UserId) -> Result<NewSession> {
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + SESSION_LIFETIME;
    client
        .execute(
            "INSERT INTO sessions (token_hash, user_id, tenant_id, expires_at)
             SELECT $1, id, tenant_id, $3 FROM users WHERE id = $2::text::uuid",
            &[&token_hash, &user.as_str(), &expires_at],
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
pub async fn sign_in(
    database: &Database,
    tenant: &TenantId,
    email: &str,
    secret: &str,
    now: jiff::Timestamp,
) -> Result<Option<SignedIn>> {
    let stored = {
        let connection = database.get().await?;
        connection
            .query_opt(
                "SELECT id::text, password_hash FROM users
                 WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2)",
                &[&tenant.as_str(), &email.trim()],
            )
            .await?
            // An account an identity provider made has no password, so no password opens it: checked like
            // an address with no account, which takes as long and says nothing more.
            .and_then(|row| {
                Some((
                    UserId::new(row.get::<_, String>(0)),
                    row.get::<_, Option<String>>(1)?,
                ))
            })
    };
    match check_password(stored, secret).await? {
        Some(user) => Ok(Some(
            second_factor::after_password(
                database,
                SigningIn::User {
                    user: &user,
                    tenant,
                },
                now,
            )
            .await?,
        )),
        None => Ok(None),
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
/// expired.
pub async fn user(
    database: &Database,
    tenant: &TenantId,
    token: &str,
) -> Result<Option<SessionUser>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT users.id::text, users.tenant_id::text, users.name, users.email, users.role
             FROM sessions JOIN users ON users.id = sessions.user_id
             WHERE sessions.token_hash = $1 AND sessions.tenant_id = $2::text::uuid
               AND sessions.expires_at > now()",
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?;
    row.map(|row| {
        Ok(SessionUser {
            user_id: UserId::new(row.get::<_, String>(0)),
            tenant_id: TenantId::new(row.get::<_, String>(1)),
            name: row.get(2),
            email: row.get(3),
            role: Role::parse(row.get(4))?,
        })
    })
    .transpose()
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
