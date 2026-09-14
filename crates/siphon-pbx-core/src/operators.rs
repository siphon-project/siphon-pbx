//! Operators: the accounts that run a siphon-pbx rather than one organisation on it. An operator
//! creates organisations and gives them hostnames. Operators sign in only at the operator address,
//! and an operator's session is never a user's.

use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::second_factor::{self, SignedIn, SigningIn};
use crate::sessions::{NewSession, check_password, hash_password};
use crate::setup::clean_email;
use crate::{OperatorId, clean_name, password};

/// How long an operator's session lasts: shorter than a user's, since an operator can read every
/// organisation's calls.
pub const OPERATOR_SESSION_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// Serialises creating the first operator between concurrent requests and processes.
const FIRST_OPERATOR_LOCK: i64 = 0x5349_5048_4f4e_4f50;

/// A new operator account.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewOperator {
    pub name: String,
    pub email: String,
    pub password: String,
}

/// Who an operator session belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionOperator {
    pub operator_id: OperatorId,
    pub name: String,
    pub email: String,
}

/// Whether any operator exists. Until one does, the operator address offers only setup.
pub async fn exist(database: &Database) -> Result<bool> {
    let connection = database.get().await?;
    let row = connection
        .query_one("SELECT EXISTS (SELECT 1 FROM operators)", &[])
        .await?;
    Ok(row.get(0))
}

/// Create the first operator. Refused once any operator exists, including one another request
/// created a moment earlier.
pub async fn create_first(database: &Database, operator: &NewOperator) -> Result<OperatorId> {
    let name = clean_name("operator", &operator.name)?;
    let email = clean_email(&operator.email)?;
    password::check_strength(&operator.password).map_err(Error::Invalid)?;
    let password_hash = hash_password(&operator.password).await?;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&FIRST_OPERATOR_LOCK])
        .await?;
    let exists: bool = transaction
        .query_one("SELECT EXISTS (SELECT 1 FROM operators)", &[])
        .await?
        .get(0);
    if exists {
        return Err(Error::Conflict(
            "the first operator has already been created".to_owned(),
        ));
    }
    let id: String = transaction
        .query_one(
            "INSERT INTO operators (email, name, password_hash) VALUES ($1, $2, $3) RETURNING id::text",
            &[&email, &name, &password_hash],
        )
        .await?
        .get(0);
    // The first operator creates themselves.
    let created = SessionOperator {
        operator_id: OperatorId::new(id),
        name,
        email,
    };
    audit::record(
        &transaction,
        None,
        Actor::Operator(&created),
        "operator.created",
        &created.email,
    )
    .await?;
    transaction.commit().await?;
    Ok(created.operator_id)
}

/// Sign an operator in at `now`: a session, or, with a second factor on, a pending sign-in that its code
/// completes ([`second_factor::complete_operator_sign_in`]). `None` when the address or the password is
/// wrong; which one is not revealed, not even through timing.
pub async fn sign_in(
    database: &Database,
    email: &str,
    secret: &str,
    now: jiff::Timestamp,
) -> Result<Option<SignedIn>> {
    let stored = {
        let connection = database.get().await?;
        connection
            .query_opt(
                "SELECT id::text, password_hash FROM operators WHERE lower(email) = lower($1)",
                &[&email.trim()],
            )
            .await?
            .map(|row| {
                (
                    OperatorId::new(row.get::<_, String>(0)),
                    row.get::<_, String>(1),
                )
            })
    };
    match check_password(stored, secret).await? {
        Some(operator) => Ok(Some(
            second_factor::after_password(database, SigningIn::Operator(&operator), now).await?,
        )),
        None => Ok(None),
    }
}

/// Start a session for an operator who has just proven who they are.
pub async fn start_session(database: &Database, operator: &OperatorId) -> Result<NewSession> {
    let connection = database.get().await?;
    start_session_in(&*connection, operator).await
}

/// Start an operator's session through `client`, such as in the transaction that proved who they are.
pub(crate) async fn start_session_in(
    client: &impl GenericClient,
    operator: &OperatorId,
) -> Result<NewSession> {
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + OPERATOR_SESSION_LIFETIME;
    client
        .execute(
            "INSERT INTO operator_sessions (token_hash, operator_id, expires_at)
             VALUES ($1, $2::text::uuid, $3)",
            &[&token_hash, &operator.as_str(), &expires_at],
        )
        .await?;
    client
        .execute(
            "DELETE FROM operator_sessions WHERE expires_at < now()",
            &[],
        )
        .await?;
    Ok(NewSession { token, expires_at })
}

/// The operator a session token belongs to, if the session exists and has not expired.
pub async fn session_operator(database: &Database, token: &str) -> Result<Option<SessionOperator>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT operators.id::text, operators.name, operators.email
             FROM operator_sessions JOIN operators ON operators.id = operator_sessions.operator_id
             WHERE operator_sessions.token_hash = $1 AND operator_sessions.expires_at > now()",
            &[&password::token_hash(token)],
        )
        .await?;
    Ok(row.map(|row| SessionOperator {
        operator_id: OperatorId::new(row.get::<_, String>(0)),
        name: row.get(1),
        email: row.get(2),
    }))
}

/// End an operator's session.
pub async fn end_session(database: &Database, token: &str) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM operator_sessions WHERE token_hash = $1",
            &[&password::token_hash(token)],
        )
        .await?;
    Ok(())
}
