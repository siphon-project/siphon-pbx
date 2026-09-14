//! Signing in and out.

use std::time::{Duration, SystemTime};

use serde::Serialize;

use crate::db::Database;
use crate::error::{Error, Result};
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
}

/// A new session: the token for the cookie and when it expires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub token: String,
    pub expires_at: SystemTime,
}

/// Start a session for a user who has just proven who they are (setup, sign-in).
pub async fn start(database: &Database, user: &UserId) -> Result<NewSession> {
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + SESSION_LIFETIME;
    let connection = database.get().await?;
    connection
        .execute(
            "INSERT INTO sessions (token_hash, user_id, tenant_id, expires_at)
             SELECT $1, id, tenant_id, $3 FROM users WHERE id = $2::text::uuid",
            &[&token_hash, &user.as_str(), &expires_at],
        )
        .await?;
    connection
        .execute("DELETE FROM sessions WHERE expires_at < now()", &[])
        .await?;
    Ok(NewSession { token, expires_at })
}

/// Sign in with an e-mail address and password. `None` when either is wrong; which one is not
/// revealed, not even through timing.
pub async fn sign_in(database: &Database, email: &str, secret: &str) -> Result<Option<NewSession>> {
    let stored = {
        let connection = database.get().await?;
        connection
            .query_opt(
                "SELECT id::text, password_hash FROM users WHERE lower(email) = lower($1)",
                &[&email.trim()],
            )
            .await?
            .map(|row| {
                (
                    UserId::new(row.get::<_, String>(0)),
                    row.get::<_, String>(1),
                )
            })
    };
    match check_password(stored, secret).await? {
        Some(user) => Ok(Some(start(database, &user).await?)),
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

/// The user a session token belongs to, if the session exists and has not expired.
pub async fn user(database: &Database, token: &str) -> Result<Option<SessionUser>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT users.id::text, users.tenant_id::text, users.name, users.email
             FROM sessions JOIN users ON users.id = sessions.user_id
             WHERE sessions.token_hash = $1 AND sessions.expires_at > now()",
            &[&password::token_hash(token)],
        )
        .await?;
    Ok(row.map(|row| SessionUser {
        user_id: UserId::new(row.get::<_, String>(0)),
        tenant_id: TenantId::new(row.get::<_, String>(1)),
        name: row.get(2),
        email: row.get(3),
    }))
}

/// End a session.
pub async fn end(database: &Database, token: &str) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM sessions WHERE token_hash = $1",
            &[&password::token_hash(token)],
        )
        .await?;
    Ok(())
}
