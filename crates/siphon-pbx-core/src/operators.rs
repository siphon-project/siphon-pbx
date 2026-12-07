//! Operators: the accounts that run a siphon-pbx rather than one organisation on it. An operator
//! creates organisations and gives them hostnames. Operators sign in only at the operator address,
//! and an operator's session is never a user's.
//!
//! The first operator is created with the one-time code from the log. Every operator after that is
//! invited by one already there, through a link that works once, and all operators are equal: any of
//! them may invite another or remove another. Nobody removes themselves, which with the lock that
//! serialises every change to who the operators are is what keeps at least one of them.

use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::invites::IssuedInvite;
use crate::password_lockout::{self, Account};
use crate::second_factor::{self, SignedIn, SigningIn};
use crate::second_factor_policy::{self, Facts, SecondFactorStanding, SignedInWith};
use crate::security_policy;
use crate::sessions::{NewSession, check_password, hash_password};
use crate::setup::clean_email;
use crate::{OperatorId, OperatorTokenId, clean_name, password, time};

/// How long an operator's session lasts: shorter than a user's, since an operator can read every
/// organisation's calls.
pub const OPERATOR_SESSION_LIFETIME: Duration = Duration::from_secs(12 * 60 * 60);
/// How long an invite to become an operator stays usable. Shorter than an organisation's invite, since
/// an operator can read every organisation's calls.
pub const OPERATOR_INVITE_LIFETIME: Duration = Duration::from_secs(48 * 60 * 60);
/// Serialises every change to who the operators are, creating the first and removing one, between
/// concurrent requests and processes.
const OPERATORS_LOCK: i64 = 0x5349_5048_4f4e_4f50;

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
    /// The operator token the request was made with, when it was made with one rather than in a session.
    /// Every change it makes is recorded against both: the operator it acts as, and this token
    /// (`crate::audit`). Never serialised: it is about the request, not the account.
    #[serde(skip)]
    pub via_token: Option<ViaToken>,
}

/// The operator token a request was made with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViaToken {
    pub id: OperatorTokenId,
    /// The token's name, as it is now; the audit log keeps it as it was.
    pub name: String,
    /// What the token may do, as it was issued. Filled for a token that works; empty for a revoked or
    /// expired one, which does nothing. The API reads it to decide a secret authority
    /// ([`crate::audit::SecretAuthority`]); the core never infers one from it.
    pub scopes: Vec<crate::operator_tokens::Scope>,
}

/// Whether any operator exists. Until one does, the operator address offers only setup.
pub async fn exist(database: &Database) -> Result<bool> {
    let connection = database.get().await?;
    let row = connection
        .query_one("SELECT EXISTS (SELECT 1 FROM operators)", &[])
        .await?;
    Ok(row.get(0))
}

/// Insert the operator row every way of becoming an operator ends in, and return its id. The caller holds the
/// operators lock where the rule it enforces needs it, and writes its own audit entry.
async fn insert_operator(
    client: &impl tokio_postgres::GenericClient,
    email: &str,
    name: &str,
    password_hash: &str,
) -> std::result::Result<String, tokio_postgres::Error> {
    Ok(client
        .query_one(
            "INSERT INTO operators (email, name, password_hash) VALUES ($1, $2, $3) RETURNING id::text",
            &[&email, &name, &password_hash],
        )
        .await?
        .get(0))
}

/// What is stored as the password of an operator created with none: not a hash of anything, so no password
/// verifies against it ([`password::verify`] refuses what is not in its own form). The account cannot sign in
/// until one is set (`siphon-pbx reset-password --operator`); it exists to own tokens.
const NO_PASSWORD: &str = "!";

/// Create the operator with `email` unless one has it, with no password, and say whether this call made it. For
/// the one-shot that gives a deployment without a console its first operator: idempotent by address, so a
/// playbook can run it every time. The change is recorded as the console records the first operator's, against
/// the account itself.
pub async fn ensure(database: &Database, name: &str, email: &str) -> Result<(OperatorId, bool)> {
    let name = clean_name("operator", name)?;
    let email = clean_email(email)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&OPERATORS_LOCK])
        .await?;
    if let Some(row) = transaction
        .query_opt(
            "SELECT id::text FROM operators WHERE lower(email) = lower($1)",
            &[&email],
        )
        .await?
    {
        return Ok((OperatorId::new(row.get::<_, String>(0)), false));
    }
    let id = insert_operator(&transaction, &email, &name, NO_PASSWORD).await?;
    let created = SessionOperator {
        operator_id: OperatorId::new(id),
        name,
        email,
        via_token: None,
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
    Ok((created.operator_id, true))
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
        .execute("SELECT pg_advisory_xact_lock($1)", &[&OPERATORS_LOCK])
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
    let id = insert_operator(&transaction, &email, &name, &password_hash).await?;
    // The first operator creates themselves.
    let created = SessionOperator {
        operator_id: OperatorId::new(id),
        name,
        email,
        via_token: None,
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
///
/// # Errors
/// [`Error::AccountLocked`] when wrong passwords have locked password sign-in for the address
/// ([`crate::password_lockout`]), checked before the password is, so the same whether it was right or wrong.
pub async fn sign_in(
    database: &Database,
    email: &str,
    secret: &str,
    now: jiff::Timestamp,
) -> Result<Option<SignedIn>> {
    let guard = {
        let connection = database.get().await?;
        password_lockout::guard(&*connection, Account::Operator { email }, now).await?
    };
    let known = {
        let connection = database.get().await?;
        connection
            .query_opt(
                "SELECT id::text, password_hash, name, email FROM operators WHERE lower(email) = lower($1)",
                &[&email.trim()],
            )
            .await?
            .map(|row| {
                (
                    SessionOperator {
                        operator_id: OperatorId::new(row.get::<_, String>(0)),
                        name: row.get(2),
                        email: row.get(3),
                        via_token: None,
                    },
                    row.get::<_, String>(1),
                )
            })
    };
    let stored = known
        .as_ref()
        .map(|(operator, hash)| (operator.operator_id.clone(), hash.clone()));
    match check_password(stored, secret).await? {
        Some(operator) => {
            {
                let connection = database.get().await?;
                guard.right_password(&*connection).await?;
            }
            Ok(Some(
                second_factor::after_password(database, SigningIn::Operator(&operator), now)
                    .await?,
            ))
        }
        None => {
            guard
                .wrong_password(
                    database,
                    known
                        .as_ref()
                        .map(|(operator, _)| Actor::Operator(operator)),
                    now,
                )
                .await?;
            Ok(None)
        }
    }
}

/// Start a session for an operator who has just proven who they are, made the way `signed_in_with` says.
pub async fn start_session(
    database: &Database,
    operator: &OperatorId,
    signed_in_with: SignedInWith,
) -> Result<NewSession> {
    let connection = database.get().await?;
    start_session_in(&*connection, operator, signed_in_with).await
}

/// Start an operator's session through `client`, such as in the transaction that proved who they are.
pub(crate) async fn start_session_in(
    client: &impl GenericClient,
    operator: &OperatorId,
    signed_in_with: SignedInWith,
) -> Result<NewSession> {
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + OPERATOR_SESSION_LIFETIME;
    client
        .execute(
            "INSERT INTO operator_sessions (token_hash, operator_id, expires_at, signed_in_with)
             VALUES ($1, $2::text::uuid, $3, $4)",
            &[
                &token_hash,
                &operator.as_str(),
                &expires_at,
                &signed_in_with.as_str(),
            ],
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

/// The operator a session token belongs to, if the session exists and has not expired. It says nothing of
/// the second factor requirement: a request that is answered for the operator reads
/// [`session_operator_with_standing`].
pub async fn session_operator(database: &Database, token: &str) -> Result<Option<SessionOperator>> {
    Ok(session_operator_with_standing(database, token)
        .await?
        .map(|(operator, _)| operator))
}

/// [`session_operator`], and where the session stands against the second factor requirement, decided now
/// from facts read in the same query; see [`crate::sessions::user_with_standing`], which also says how a
/// session that sat idle ends and when use is written.
pub async fn session_operator_with_standing(
    database: &Database,
    token: &str,
) -> Result<Option<(SessionOperator, SecondFactorStanding)>> {
    let connection = database.get().await?;
    let token_hash = password::token_hash(token);
    let row = connection
        .query_opt(
            &format!(
                "SELECT operators.id::text, operators.name, operators.email,
                        operator_sessions.last_seen_at < now() - {refresh}, {facts}
                 FROM operator_sessions JOIN {tables} ON operators.id = operator_sessions.operator_id
                 WHERE operator_sessions.token_hash = $1 AND operator_sessions.expires_at > now()
                   AND {not_idle}",
                refresh = security_policy::SEEN_REFRESH,
                facts = second_factor_policy::operator_fact_columns(),
                tables = second_factor_policy::operator_tables(),
                not_idle = security_policy::OPERATOR_SESSION_NOT_IDLE,
            ),
            &[&token_hash],
        )
        .await?;
    let Some(row) = row else { return Ok(None) };
    if row.get::<_, bool>(3) {
        connection
            .execute(
                "UPDATE operator_sessions SET last_seen_at = now() WHERE token_hash = $1",
                &[&token_hash],
            )
            .await?;
    }
    let standing = Facts::read(&row, 4)?.standing();
    Ok(Some((
        SessionOperator {
            operator_id: OperatorId::new(row.get::<_, String>(0)),
            name: row.get(1),
            email: row.get(2),
            via_token: None,
        },
        standing,
    )))
}

/// The operator who signs in with `email`, compared as signing in compares it, or `None` when nobody does.
///
/// For a change made where siphon-pbx runs rather than through a session, such as `siphon-pbx brand
/// apply`: the change is recorded against this operator exactly as one they made in the console would be,
/// so the audit log needs no third kind of actor (an older release would read one as corrupt).
pub async fn by_email(database: &Database, email: &str) -> Result<Option<SessionOperator>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT id::text, name, email FROM operators WHERE lower(email) = lower($1)",
            &[&email.trim()],
        )
        .await?;
    Ok(row.map(|row| SessionOperator {
        operator_id: OperatorId::new(row.get::<_, String>(0)),
        name: row.get(1),
        email: row.get(2),
        via_token: None,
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

/// An operator, as the list of operators shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorRecord {
    pub id: OperatorId,
    pub name: String,
    pub email: String,
    pub created_at: jiff::Timestamp,
}

/// Every operator, oldest first.
pub async fn list(database: &Database) -> Result<Vec<OperatorRecord>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT id::text, name, email, created_at FROM operators ORDER BY created_at, email",
            &[],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            Ok(OperatorRecord {
                id: OperatorId::new(row.get::<_, String>(0)),
                name: row.get(1),
                email: row.get(2),
                created_at: time::timestamp(row.get(3))?,
            })
        })
        .collect()
}

/// Invite `email` to become an operator. Refused for an address that already has an operator account.
/// An open invite issued before for the same address is void from now on, so issuing another is also
/// how a link that went astray is withdrawn.
pub async fn invite(
    database: &Database,
    by: &SessionOperator,
    email: &str,
) -> Result<IssuedInvite> {
    let email = clean_email(email)?;
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + OPERATOR_INVITE_LIFETIME;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let taken: bool = transaction
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM operators WHERE lower(email) = lower($1))",
            &[&email],
        )
        .await?
        .get(0);
    if taken {
        return Err(Error::Conflict(format!(
            "{email} already has an operator account"
        )));
    }
    transaction
        .execute(
            "DELETE FROM operator_invites WHERE lower(email) = lower($1) AND accepted_at IS NULL",
            &[&email],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO operator_invites (token_hash, email, issued_by, expires_at)
             VALUES ($1, $2, $3::text::uuid, $4)",
            &[&token_hash, &email, &by.operator_id.as_str(), &expires_at],
        )
        .await
        // Two invites for one address racing each other: the index lets only one stay open.
        .map_err(conflict_on_duplicate(|| {
            format!("{email} was invited a moment ago; try again")
        }))?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "operator.invited",
        &email,
    )
    .await?;
    transaction.commit().await?;
    Ok(IssuedInvite {
        token,
        email,
        expires_at: time::timestamp(expires_at)?,
    })
}

/// What an open invite to become an operator says, for the page that accepts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorInviteDetails {
    pub email: String,
    /// The name of the operator who issued it.
    pub invited_by: String,
    pub expires_at: jiff::Timestamp,
}

/// What an open invite to become an operator says. The same `NotFound` whether the token is wrong,
/// used, expired or withdrawn, so the answer tells nothing about which.
pub async fn peek_invite(database: &Database, token: &str) -> Result<OperatorInviteDetails> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT operator_invites.email, operators.name, operator_invites.expires_at
             FROM operator_invites JOIN operators ON operators.id = operator_invites.issued_by
             WHERE operator_invites.token_hash = $1
               AND operator_invites.accepted_at IS NULL AND operator_invites.expires_at > now()",
            &[&password::token_hash(token)],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?;
    Ok(OperatorInviteDetails {
        email: row.get(0),
        invited_by: row.get(1),
        expires_at: time::timestamp(row.get::<_, SystemTime>(2))?,
    })
}

/// What somebody accepting an invite to become an operator types; the address is the invite's.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoiningOperator {
    pub name: String,
    pub password: String,
}

/// Accept an invite: create the operator account, with the invite's address, and use the invite up,
/// in one transaction. What the new operator typed is checked before the invite is touched, so a
/// mistake does not use it up.
pub async fn accept_invite(
    database: &Database,
    token: &str,
    joining: &JoiningOperator,
) -> Result<OperatorId> {
    let name = clean_name("operator", &joining.name)?;
    password::check_strength(&joining.password).map_err(Error::Invalid)?;
    let password_hash = hash_password(&joining.password).await?;
    let token_hash = password::token_hash(token);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let email: String = transaction
        .query_opt(
            "SELECT email FROM operator_invites
             WHERE token_hash = $1 AND accepted_at IS NULL AND expires_at > now()
             FOR UPDATE",
            &[&token_hash],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?
        .get(0);
    let id = insert_operator(&transaction, &email, &name, &password_hash)
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{email} already has an operator account")
        }))?;
    transaction
        .execute(
            "UPDATE operator_invites SET accepted_at = now() WHERE token_hash = $1",
            &[&token_hash],
        )
        .await?;
    // The operator the invite has just created is the one who joined.
    let joined = SessionOperator {
        operator_id: OperatorId::new(id),
        name,
        email,
        via_token: None,
    };
    audit::record(
        &transaction,
        None,
        Actor::Operator(&joined),
        "operator.joined",
        &joined.email,
    )
    .await?;
    transaction.commit().await?;
    Ok(joined.operator_id)
}

/// Remove another operator: their sessions end, and their second factor, passkeys and open invites go
/// with the account.
///
/// Refused for yourself, and refused when `by` is no operator any more, checked under the lock every
/// change to who the operators are takes. Together they are what keeps at least one operator: whoever
/// removes somebody is an operator other than the one removed, and is still there once the removal is
/// done. That covers the last operator too, since the only one they could remove is themselves.
/// Without the lock, two operators removing each other at once would each find the other still there
/// and leave none.
pub async fn remove(database: &Database, by: &SessionOperator, id: &OperatorId) -> Result<()> {
    if &by.operator_id == id {
        return Err(Error::Conflict(
            "you cannot remove your own operator account; another operator can".to_owned(),
        ));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&OPERATORS_LOCK])
        .await?;
    let still_there: bool = transaction
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM operators WHERE id = $1::text::uuid)",
            &[&by.operator_id.as_str()],
        )
        .await?
        .get(0);
    if !still_there {
        return Err(Error::Conflict(
            "your own operator account has just been removed".to_owned(),
        ));
    }
    let email: String = transaction
        .query_opt(
            "DELETE FROM operators WHERE id = $1::text::uuid RETURNING email",
            &[&id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("operator"))?
        .get(0);
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "operator.removed",
        &email,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}
