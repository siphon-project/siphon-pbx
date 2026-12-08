//! An account's password, a user's and an operator's alike: changed by its owner, or reset from the
//! command line when it has been forgotten.
//!
//! A change is proven by the session it is made in and the current password, and the account's other
//! sessions end with it: whoever changes a password because it leaked wants every device that used it
//! signed out. A reset is proven by being able to run siphon-pbx against its database at all, and ends
//! every way in that the forgotten password opened.

use serde::Deserialize;
use tokio_postgres::Transaction;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::password_lockout::{self, Account};
use crate::sessions::{SessionUser, check_password, hash_password};
use crate::{OperatorId, TenantId, UserId, password, second_factor, sip_credentials};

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
    // An account an identity provider made has no password, and so no password to prove: the same answer as
    // a session that is not the account's.
    Ok(row.and_then(|row| row.get::<_, Option<String>>(0)))
}

/// Whose forgotten password to reset: an operator, or a user of one organisation, by the address they
/// sign in with. The address is found as sign-in finds it, whatever its case and the space around it.
#[derive(Debug, Clone, Copy)]
pub enum ResetFor<'a> {
    Operator {
        email: &'a str,
    },
    User {
        tenant: &'a TenantId,
        email: &'a str,
    },
}

/// A password just reset. This is the only time it is shown; no `Debug`, so it cannot end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct PasswordReset {
    /// The account's address, as it is stored.
    pub email: String,
    /// The new password, generated as a phone's is.
    pub password: String,
    /// Whether signing in still asks for a code from the authenticator app, which a reset leaves on.
    pub second_factor: bool,
}

/// The account a reset found, as the audit log names it.
enum Found {
    User(SessionUser),
    Operator(SessionOperator),
}

impl Found {
    fn actor(&self) -> Actor<'_> {
        match self {
            Self::User(user) => Actor::User(user),
            Self::Operator(operator) => Actor::Operator(operator),
        }
    }
}

/// Give `account` a new, generated password, for someone who has forgotten theirs and can run
/// siphon-pbx against its database (`siphon-pbx reset-password`), which already gives them more than
/// the password would. In one transaction the password is replaced and every session of the account
/// ends, with its pending sign-ins and any passkey it was part way through adding, since each of those
/// was proven with the old password. Its second factor and its passkeys stay. The reset is in the
/// audit log as `password.reset` under the account itself, since the command line has no account of
/// its own. The account's lock after wrong passwords ([`crate::password_lockout`]) is lifted with it.
/// `None`, with nothing changed, when there is no such account.
pub async fn reset_password(
    database: &Database,
    account: ResetFor<'_>,
) -> Result<Option<PasswordReset>> {
    // Made and hashed before the account's row is locked, since hashing takes a while.
    let new_password = sip_credentials::new_password()?;
    let password_hash = hash_password(&new_password).await?;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let found = match account {
        ResetFor::User { tenant, email } => {
            let Some(row) = transaction
                .query_opt(
                    "SELECT id::text, name, email, role FROM users
                     WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2)
                     FOR UPDATE",
                    &[&tenant.as_str(), &email.trim()],
                )
                .await?
            else {
                return Ok(None);
            };
            let user = SessionUser {
                user_id: UserId::new(row.get::<_, String>(0)),
                tenant_id: tenant.clone(),
                name: row.get(1),
                email: row.get(2),
                role: crate::users::Role::parse(row.get(3))?,
            };
            transaction
                .execute(
                    "UPDATE users SET password_hash = $2 WHERE id = $1::text::uuid",
                    &[&user.user_id.as_str(), &password_hash],
                )
                .await?;
            for ended in ["sessions", "pending_sign_ins", "passkey_ceremonies"] {
                transaction
                    .execute(
                        &format!("DELETE FROM {ended} WHERE user_id = $1::text::uuid"),
                        &[&user.user_id.as_str()],
                    )
                    .await?;
            }
            // The reset is how a locked account is opened again at once, by whoever can run it.
            password_lockout::clear(
                &transaction,
                Account::User {
                    tenant,
                    email: &user.email,
                },
            )
            .await?;
            Found::User(user)
        }
        ResetFor::Operator { email } => {
            let Some(row) = transaction
                .query_opt(
                    "SELECT id::text, name, email FROM operators
                     WHERE lower(email) = lower($1)
                     FOR UPDATE",
                    &[&email.trim()],
                )
                .await?
            else {
                return Ok(None);
            };
            let operator = SessionOperator {
                operator_id: OperatorId::new(row.get::<_, String>(0)),
                name: row.get(1),
                email: row.get(2),
                via_token: None,
            };
            transaction
                .execute(
                    "UPDATE operators SET password_hash = $2 WHERE id = $1::text::uuid",
                    &[&operator.operator_id.as_str(), &password_hash],
                )
                .await?;
            for ended in [
                "operator_sessions",
                "operator_pending_sign_ins",
                "operator_passkey_ceremonies",
            ] {
                transaction
                    .execute(
                        &format!("DELETE FROM {ended} WHERE operator_id = $1::text::uuid"),
                        &[&operator.operator_id.as_str()],
                    )
                    .await?;
            }
            password_lockout::clear(
                &transaction,
                Account::Operator {
                    email: &operator.email,
                },
            )
            .await?;
            Found::Operator(operator)
        }
    };
    let actor = found.actor();
    audit::record(
        &transaction,
        actor.organisation(),
        actor,
        "password.reset",
        actor.email(),
    )
    .await?;
    transaction.commit().await?;
    let second_factor = second_factor::status(database, actor).await?.enabled;
    Ok(Some(PasswordReset {
        email: actor.email().to_owned(),
        password: new_password,
        second_factor,
    }))
}
