//! An account changing its own password, a user's and an operator's alike. The change is proven by the
//! session it is made in and the current password, and the account's other sessions end with it:
//! whoever changes a password because it leaked wants every device that used it signed out.

use serde::Deserialize;
use tokio_postgres::Transaction;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::password;
use crate::sessions::{check_password, hash_password};

/// A password change, as the account's owner sends it. No `Debug`, so neither password can end up in
/// a log.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordChange {
    pub current_password: String,
    pub new_password: String,
}

/// What became of a password change whose new password is strong enough.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordChanged {
    /// The new password is stored and every other session of the account has ended.
    Changed,
    /// The current password is not right, or the session it was sent in is not the account's (any
    /// more); nothing changed.
    WrongCurrentPassword,
}

/// Change the password of `account`, signed in with `session_token`: keep that session, end the
/// account's others, and record the change, all in one transaction. A new password too weak for
/// [`password::check_strength`] is refused before anything else is looked at.
pub async fn change_password(
    database: &Database,
    account: Actor<'_>,
    session_token: &str,
    change: &PasswordChange,
) -> Result<PasswordChanged> {
    password::check_strength(&change.new_password).map_err(Error::Invalid)?;
    let token_hash = password::token_hash(session_token);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored = locked_password_hash(&transaction, account, &token_hash)
        .await?
        .map(|hash| ((), hash));
    if check_password(stored, &change.current_password)
        .await?
        .is_none()
    {
        return Ok(PasswordChanged::WrongCurrentPassword);
    }
    let password_hash = hash_password(&change.new_password).await?;

    let (tenant, email) = match account {
        Actor::User(user) => {
            transaction
                .execute(
                    "UPDATE users SET password_hash = $2 WHERE id = $1::text::uuid",
                    &[&user.user_id.as_str(), &password_hash],
                )
                .await?;
            transaction
                .execute(
                    "DELETE FROM sessions WHERE user_id = $1::text::uuid AND token_hash <> $2",
                    &[&user.user_id.as_str(), &token_hash],
                )
                .await?;
            (Some(&user.tenant_id), user.email.as_str())
        }
        Actor::Operator(operator) => {
            transaction
                .execute(
                    "UPDATE operators SET password_hash = $2 WHERE id = $1::text::uuid",
                    &[&operator.operator_id.as_str(), &password_hash],
                )
                .await?;
            transaction
                .execute(
                    "DELETE FROM operator_sessions
                     WHERE operator_id = $1::text::uuid AND token_hash <> $2",
                    &[&operator.operator_id.as_str(), &token_hash],
                )
                .await?;
            (None, operator.email.as_str())
        }
    };
    audit::record(&transaction, tenant, account, "password.changed", email).await?;
    transaction.commit().await?;
    Ok(PasswordChanged::Changed)
}

/// The password hash of `account`, found only through the session with `token_hash` it makes a change
/// in; `None` when that session is not the account's (any more). The account's row stays locked until
/// `transaction` ends, so two changes at once take turns and the second is checked against the
/// password the first stored.
pub(crate) async fn locked_password_hash(
    transaction: &Transaction<'_>,
    account: Actor<'_>,
    token_hash: &[u8],
) -> Result<Option<String>> {
    let row = match account {
        Actor::User(user) => {
            transaction
                .query_opt(
                    "SELECT users.password_hash
                     FROM sessions JOIN users ON users.id = sessions.user_id
                     WHERE sessions.token_hash = $1 AND sessions.user_id = $2::text::uuid
                       AND sessions.tenant_id = $3::text::uuid AND sessions.expires_at > now()
                     FOR UPDATE OF users",
                    &[&token_hash, &user.user_id.as_str(), &user.tenant_id.as_str()],
                )
                .await?
        }
        Actor::Operator(operator) => {
            transaction
                .query_opt(
                    "SELECT operators.password_hash
                     FROM operator_sessions JOIN operators ON operators.id = operator_sessions.operator_id
                     WHERE operator_sessions.token_hash = $1
                       AND operator_sessions.operator_id = $2::text::uuid
                       AND operator_sessions.expires_at > now()
                     FOR UPDATE OF operators",
                    &[&token_hash, &operator.operator_id.as_str()],
                )
                .await?
        }
    };
    Ok(row.map(|row| row.get::<_, String>(0)))
}
