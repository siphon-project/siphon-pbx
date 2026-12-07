//! A second sign-in factor from an authenticator app, for an organisation's users and operators alike.
//!
//! An account turns it on in two steps. Enrolment makes a secret, seals it under the master key and
//! shows it once, as base32 text and as an `otpauth://` link. A code from the app then proves the app
//! holds it: the factor is on, ten recovery codes are made and shown once, and the account's other
//! sessions end. From then on a right password starts a pending sign-in instead of a session, and a code
//! from the app or an unused recovery code completes it, within five minutes and five wrong codes. Ten
//! wrong codes in a row, however many pending sign-ins they are spread over, lock the factor for fifteen
//! minutes, during which no code is checked.
//!
//! Without a master key nothing is enrolled, and an account whose factor is on cannot complete signing
//! in: its secret cannot be read, and letting it in on its password alone would make the factor
//! decorative.

use std::time::{Duration, SystemTime};

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::accounts::locked_password_hash;
use crate::audit::{self, Actor};
use crate::branding;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::{self, SessionOperator};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::second_factor_policy::{self, SignedInWith};
use crate::sessions::{self, NewSession, SessionUser, check_password};
use crate::{OperatorId, TenantId, UserId, password, time, totp};

/// How many recovery codes an account has at a time.
pub const RECOVERY_CODES: usize = 10;
/// How long a pending sign-in waits for its code.
pub const PENDING_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// How many wrong codes end a pending sign-in.
pub const PENDING_ATTEMPTS: i32 = 5;
/// How many wrong codes in a row, over every pending sign-in of an account, lock its second factor. A
/// new pending sign-in only takes the password again, so without this a code could be guessed five
/// tries at a time for as long as the password is known.
pub const LOCK_AFTER_WRONG_CODES: i32 = 10;
/// How long a locked second factor refuses every code.
pub const LOCK_DURATION: Duration = Duration::from_secs(15 * 60);
/// The bytes of an authenticator app's secret: as long as the HMAC-SHA-1 it keys.
const SECRET_BYTES: usize = 20;
/// The random bytes of a recovery code: 64 bits.
const RECOVERY_CODE_BYTES: usize = 8;
/// The column a secret is sealed for, in either kind of account's table.
const SECRET_COLUMN: &str = "secret";

/// The tables one kind of account keeps its second factor, recovery codes, pending sign-ins and
/// sessions in, and the column naming the account in each.
struct Storage {
    factors: &'static str,
    recovery_codes: &'static str,
    pending: &'static str,
    sessions: &'static str,
    account: &'static str,
}

const USERS: Storage = Storage {
    factors: "second_factors",
    recovery_codes: "recovery_codes",
    pending: "pending_sign_ins",
    sessions: "sessions",
    account: "user_id",
};

const OPERATORS: Storage = Storage {
    factors: "operator_second_factors",
    recovery_codes: "operator_recovery_codes",
    pending: "operator_pending_sign_ins",
    sessions: "operator_sessions",
    account: "operator_id",
};

fn storage(account: Actor<'_>) -> &'static Storage {
    match account {
        Actor::User(_) => &USERS,
        Actor::Operator(_) => &OPERATORS,
    }
}

fn account_id<'a>(account: Actor<'a>) -> &'a str {
    match account {
        Actor::User(user) => user.user_id.as_str(),
        Actor::Operator(operator) => operator.operator_id.as_str(),
    }
}

fn email<'a>(account: Actor<'a>) -> &'a str {
    match account {
        Actor::User(user) => &user.email,
        Actor::Operator(operator) => &operator.email,
    }
}

/// The organisation an account's changes are recorded for: a user's own, none for an operator.
fn organisation<'a>(account: Actor<'a>) -> Option<&'a TenantId> {
    match account {
        Actor::User(user) => Some(&user.tenant_id),
        Actor::Operator(_) => None,
    }
}

/// An enrolment just started: the secret for the authenticator app, as text to type in and as a link
/// to open. This is the only time it is shown; no `Debug`, so it cannot end up in a log.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Enrolment {
    /// The secret in base32.
    pub secret: String,
    /// The `otpauth://` link carrying the secret, the issuer and the account.
    pub uri: String,
}

/// Recovery codes just made. This is the only time they are shown; no `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct RecoveryCodes {
    pub recovery_codes: Vec<String>,
}

/// Whether an account's second factor is on, and how many of its recovery codes are still unused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub recovery_codes_left: i64,
}

/// What a code sent to confirm an enrolment came to.
pub enum Confirmation {
    /// The factor is on, with these recovery codes, and the account's other sessions have ended.
    Confirmed(RecoveryCodes),
    /// The code is not the app's, for this moment; nothing changed.
    WrongCode,
}

/// What a change that needs the account's password came to.
pub enum PasswordChecked<T> {
    Done(T),
    /// The password is not right, or the session the change was sent in is not the account's (any
    /// more); nothing changed.
    WrongPassword,
}

/// A sign-in whose password was right and whose code is still to come. The token is shown this once;
/// no `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct PendingSignIn {
    /// The token completing the sign-in is sent with.
    pub pending: String,
    pub expires_at: jiff::Timestamp,
}

/// What a right password leads to.
pub enum SignedIn {
    /// The account has no second factor on: a session.
    Session(NewSession),
    /// The account has one: a pending sign-in, waiting for a code.
    SecondFactor(PendingSignIn),
}

/// What completes a pending sign-in: a code from the authenticator app, or a recovery code. No `Debug`.
#[derive(Clone, Copy)]
pub enum SecondStep<'a> {
    Code(&'a str),
    RecoveryCode(&'a str),
}

/// What completing a pending sign-in came to.
pub enum Completion {
    /// The code was right: a session.
    SignedIn(NewSession),
    /// The code was wrong; the pending sign-in waits for another.
    WrongCode,
    /// The pending sign-in is unknown here, has expired, or has had too many wrong codes, and is gone:
    /// the password has to be given again.
    SignInAgain,
    /// The account's second factor is locked after too many wrong codes in a row, until `until`. The
    /// code was not checked, and the pending sign-in is gone.
    Locked { until: jiff::Timestamp },
}

/// A failure to seal or open a secret as a core error: the random number generator as itself, anything
/// else as a secret that cannot be read. Neither carries the secret.
fn sealing_failed(error: SealError) -> Error {
    match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "authenticator app secret",
            reason: other.to_string(),
        },
    }
}

fn open_secret(
    key: &MasterKey,
    storage: &Storage,
    account: &str,
    sealed: &[u8],
) -> Result<Vec<u8>> {
    seal::open(
        key,
        &Context::new(storage.factors, SECRET_COLUMN, account),
        sealed,
    )
    .map_err(sealing_failed)
}

/// A step as Postgres stores it.
fn step_for_storage(step: u64) -> Result<i64> {
    i64::try_from(step).map_err(|_| Error::Invalid("the time is out of range".to_owned()))
}

/// A step as Postgres stored it.
fn stored_step(step: Option<i64>) -> Result<Option<u64>> {
    step.map(|step| {
        u64::try_from(step).map_err(|_| Error::Corrupt {
            what: "second factor",
            reason: format!("{step} is not a step"),
        })
    })
    .transpose()
}

/// A new recovery code, as it is shown (four groups of four hex digits) and as it is stored.
fn new_recovery_code() -> Result<(String, Vec<u8>)> {
    let digits = password::random_hex(RECOVERY_CODE_BYTES)?;
    let shown = digits
        .as_bytes()
        .chunks(4)
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>()
        .join("-");
    Ok((shown, password::token_hash(&digits)))
}

/// The stored form of a recovery code as it was typed, with spaces and dashes left out and in any case;
/// `None` for anything but sixteen hex digits.
fn recovery_code_hash(typed: &str) -> Option<Vec<u8>> {
    let digits: String = typed
        .chars()
        .filter(|character| !character.is_whitespace() && *character != '-')
        .map(|character| character.to_ascii_lowercase())
        .collect();
    (digits.len() == 2 * RECOVERY_CODE_BYTES && digits.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| password::token_hash(&digits))
}

/// Replace an account's recovery codes with ten new ones.
async fn replace_recovery_codes(
    client: &impl GenericClient,
    storage: &Storage,
    account: &str,
) -> Result<RecoveryCodes> {
    client
        .execute(
            &format!(
                "DELETE FROM {} WHERE {} = $1::text::uuid",
                storage.recovery_codes, storage.account
            ),
            &[&account],
        )
        .await?;
    let mut recovery_codes = Vec::with_capacity(RECOVERY_CODES);
    for _ in 0..RECOVERY_CODES {
        let (code, hash) = new_recovery_code()?;
        client
            .execute(
                &format!(
                    "INSERT INTO {} ({}, code_hash) VALUES ($1::text::uuid, $2)",
                    storage.recovery_codes, storage.account
                ),
                &[&account, &hash],
            )
            .await?;
        recovery_codes.push(code);
    }
    Ok(RecoveryCodes { recovery_codes })
}

/// Start turning a second factor on for `account`: a fresh secret, sealed and stored unconfirmed, in
/// place of one an earlier enrolment left unconfirmed. Refused while the factor is on, and without a
/// master key.
pub async fn start_enrolment(
    database: &Database,
    master_key: Option<&MasterKey>,
    account: Actor<'_>,
    now: jiff::Timestamp,
) -> Result<Enrolment> {
    let key = master_key.ok_or(Error::MasterKeyMissing)?;
    let storage = storage(account);
    let id = account_id(account);
    let mut secret = [0u8; SECRET_BYTES];
    password::fill_random(&mut secret)?;
    let sealed = seal::seal(
        key,
        &Context::new(storage.factors, SECRET_COLUMN, id),
        &secret,
    )
    .map_err(sealing_failed)?;

    let connection = database.get().await?;
    let stored = connection
        .query_opt(
            &format!(
                "INSERT INTO {factors} ({account}, secret, created_at) VALUES ($1::text::uuid, $2, $3)
                 ON CONFLICT ({account}) DO UPDATE
                     SET secret = EXCLUDED.secret, created_at = EXCLUDED.created_at,
                         last_used_step = NULL
                     WHERE {factors}.confirmed_at IS NULL
                 RETURNING 1",
                factors = storage.factors,
                account = storage.account,
            ),
            &[&id, &sealed, &time::system_time(now)],
        )
        .await?;
    if stored.is_none() {
        return Err(Error::Conflict(
            "two-step sign-in is already on; turn it off first to set up another app".to_owned(),
        ));
    }
    // An organisation's users see its name in their app, so two accounts with one address stay apart. An
    // operator sees the deployment's product name, the brand's; it is read only here, so an app keeps the
    // name it was enrolled under, and the issuer plays no part in checking a code.
    let issuer = match account {
        Actor::User(user) => connection
            .query_one(
                "SELECT name FROM tenants WHERE id = $1::text::uuid",
                &[&user.tenant_id.as_str()],
            )
            .await?
            .get::<_, String>(0),
        Actor::Operator(_) => branding::fetch(&*connection).await?.product_name,
    };
    Ok(Enrolment {
        secret: totp::base32(&secret),
        uri: totp::otpauth_uri(&issuer, email(account), &secret),
    })
}

/// Confirm `account`'s enrolment with a code from its app: the factor is on from `now`, ten recovery
/// codes replace any it had, and every session of the account but `session_token` ends, all in one
/// transaction with the audit entry. The code's step counts as used.
pub async fn confirm_enrolment(
    database: &Database,
    master_key: Option<&MasterKey>,
    account: Actor<'_>,
    session_token: &str,
    code: &str,
    now: jiff::Timestamp,
) -> Result<Confirmation> {
    let key = master_key.ok_or(Error::MasterKeyMissing)?;
    let storage = storage(account);
    let id = account_id(account);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "SELECT secret, confirmed_at IS NOT NULL FROM {} WHERE {} = $1::text::uuid FOR UPDATE",
                storage.factors, storage.account
            ),
            &[&id],
        )
        .await?
        .ok_or_else(|| {
            Error::Conflict("start setting up two-step sign-in before confirming it".to_owned())
        })?;
    if row.get::<_, bool>(1) {
        return Err(Error::Conflict("two-step sign-in is already on".to_owned()));
    }
    let secret = open_secret(key, storage, id, row.get(0))?;
    let Some(step) = totp::verify(&secret, code, now, None) else {
        return Ok(Confirmation::WrongCode);
    };
    transaction
        .execute(
            &format!(
                "UPDATE {} SET confirmed_at = $2, last_used_step = $3 WHERE {} = $1::text::uuid",
                storage.factors, storage.account
            ),
            &[&id, &time::system_time(now), &step_for_storage(step)?],
        )
        .await?;
    let recovery_codes = replace_recovery_codes(&transaction, storage, id).await?;
    transaction
        .execute(
            &format!(
                "DELETE FROM {} WHERE {} = $1::text::uuid AND token_hash <> $2",
                storage.sessions, storage.account
            ),
            &[&id, &password::token_hash(session_token)],
        )
        .await?;
    audit::record(
        &transaction,
        organisation(account),
        account,
        "second_factor.enabled",
        email(account),
    )
    .await?;
    transaction.commit().await?;
    Ok(Confirmation::Confirmed(recovery_codes))
}

/// Turn `account`'s second factor off, proven by the session it is signed in with and its password:
/// the secret, the recovery codes and any pending sign-in go, with the audit entry, in one transaction.
/// Needs no master key.
pub async fn disable(
    database: &Database,
    account: Actor<'_>,
    session_token: &str,
    secret: &str,
) -> Result<PasswordChecked<()>> {
    let storage = storage(account);
    let id = account_id(account);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored =
        locked_password_hash(&transaction, account, &password::token_hash(session_token)).await?;
    if check_password(stored.map(|hash| ((), hash)), secret)
        .await?
        .is_none()
    {
        return Ok(PasswordChecked::WrongPassword);
    }
    let removed = transaction
        .query_opt(
            &format!(
                "DELETE FROM {} WHERE {} = $1::text::uuid RETURNING confirmed_at IS NOT NULL",
                storage.factors, storage.account
            ),
            &[&id],
        )
        .await?;
    // An enrolment never confirmed is not a factor that is on; the transaction leaves it as it was.
    if !removed.is_some_and(|row| row.get::<_, bool>(0)) {
        return Err(Error::Conflict("two-step sign-in is not on".to_owned()));
    }
    for table in [storage.recovery_codes, storage.pending] {
        transaction
            .execute(
                &format!(
                    "DELETE FROM {table} WHERE {} = $1::text::uuid",
                    storage.account
                ),
                &[&id],
            )
            .await?;
    }
    // An account that must have a second factor keeps one: this would leave it with none, and its next
    // session would be restricted to enrolling. Asked after the removal, so a passkey that stays counts.
    let left = second_factor_policy::compliance(&transaction, account).await?;
    if left.required && !left.compliant() {
        return Err(Error::SecondFactorRequired(
            "a second factor is required of this account, so two-step sign-in cannot be turned off while it has no passkey",
        ));
    }
    audit::record(
        &transaction,
        organisation(account),
        account,
        "second_factor.disabled",
        email(account),
    )
    .await?;
    transaction.commit().await?;
    Ok(PasswordChecked::Done(()))
}

/// Replace `account`'s recovery codes with ten new ones, proven by the session it is signed in with and
/// its password. The codes it had stop working.
pub async fn regenerate_recovery_codes(
    database: &Database,
    account: Actor<'_>,
    session_token: &str,
    secret: &str,
) -> Result<PasswordChecked<RecoveryCodes>> {
    let storage = storage(account);
    let id = account_id(account);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored =
        locked_password_hash(&transaction, account, &password::token_hash(session_token)).await?;
    if check_password(stored.map(|hash| ((), hash)), secret)
        .await?
        .is_none()
    {
        return Ok(PasswordChecked::WrongPassword);
    }
    let on = transaction
        .query_opt(
            &format!(
                "SELECT 1 FROM {} WHERE {} = $1::text::uuid AND confirmed_at IS NOT NULL FOR UPDATE",
                storage.factors, storage.account
            ),
            &[&id],
        )
        .await?;
    if on.is_none() {
        return Err(Error::Conflict("two-step sign-in is not on".to_owned()));
    }
    let recovery_codes = replace_recovery_codes(&transaction, storage, id).await?;
    audit::record(
        &transaction,
        organisation(account),
        account,
        "recovery_codes.regenerated",
        email(account),
    )
    .await?;
    transaction.commit().await?;
    Ok(PasswordChecked::Done(recovery_codes))
}

/// Whether `account`'s second factor is on, and how many recovery codes it has left.
pub async fn status(database: &Database, account: Actor<'_>) -> Result<Status> {
    let storage = storage(account);
    let connection = database.get().await?;
    let row = connection
        .query_one(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {factors} WHERE {account} = $1::text::uuid
                                  AND confirmed_at IS NOT NULL),
                        (SELECT count(*) FROM {codes} WHERE {account} = $1::text::uuid
                           AND used_at IS NULL)",
                factors = storage.factors,
                codes = storage.recovery_codes,
                account = storage.account,
            ),
            &[&account_id(account)],
        )
        .await?;
    Ok(Status {
        enabled: row.get(0),
        recovery_codes_left: row.get(1),
    })
}

/// An account whose password has just been found right.
#[derive(Clone, Copy)]
pub(crate) enum SigningIn<'a> {
    /// A user, signing in to their organisation.
    User {
        user: &'a UserId,
        tenant: &'a TenantId,
    },
    Operator(&'a OperatorId),
}

/// What a right password leads to for `account` at `now`: a session when it has no second factor on,
/// otherwise a pending sign-in that waits [`PENDING_LIFETIME`] for a code.
pub(crate) async fn after_password(
    database: &Database,
    account: SigningIn<'_>,
    now: jiff::Timestamp,
) -> Result<SignedIn> {
    let (storage, id) = match account {
        SigningIn::User { user, .. } => (&USERS, user.as_str()),
        SigningIn::Operator(operator) => (&OPERATORS, operator.as_str()),
    };
    let connection = database.get().await?;
    let on: bool = connection
        .query_one(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM {} WHERE {} = $1::text::uuid AND confirmed_at IS NOT NULL)",
                storage.factors, storage.account
            ),
            &[&id],
        )
        .await?
        .get(0);
    if !on {
        let session = match account {
            SigningIn::User { user, .. } => {
                sessions::start_in(&*connection, user, SignedInWith::Password).await?
            }
            SigningIn::Operator(operator) => {
                operators::start_session_in(&*connection, operator, SignedInWith::Password).await?
            }
        };
        return Ok(SignedIn::Session(session));
    }

    let (token, token_hash) = password::new_token()?;
    let now = time::system_time(now);
    let expires_at = now + PENDING_LIFETIME;
    match account {
        SigningIn::User { user, tenant } => {
            connection
                .execute(
                    "INSERT INTO pending_sign_ins (token_hash, user_id, tenant_id, expires_at)
                     VALUES ($1, $2::text::uuid, $3::text::uuid, $4)",
                    &[&token_hash, &user.as_str(), &tenant.as_str(), &expires_at],
                )
                .await?
        }
        SigningIn::Operator(operator) => {
            connection
                .execute(
                    "INSERT INTO operator_pending_sign_ins (token_hash, operator_id, expires_at)
                     VALUES ($1, $2::text::uuid, $3)",
                    &[&token_hash, &operator.as_str(), &expires_at],
                )
                .await?
        }
    };
    connection
        .execute(
            &format!("DELETE FROM {} WHERE expires_at < $1", storage.pending),
            &[&now],
        )
        .await?;
    Ok(SignedIn::SecondFactor(PendingSignIn {
        pending: token,
        expires_at: time::timestamp(expires_at)?,
    }))
}

/// End a pending sign-in, whatever became of it.
async fn end_pending(
    client: &impl GenericClient,
    storage: &Storage,
    token_hash: &[u8],
) -> Result<()> {
    client
        .execute(
            &format!("DELETE FROM {} WHERE token_hash = $1", storage.pending),
            &[&token_hash],
        )
        .await?;
    Ok(())
}

/// The account a pending sign-in belongs to.
enum Account {
    User(SessionUser),
    Operator(SessionOperator),
}

impl Account {
    fn actor(&self) -> Actor<'_> {
        match self {
            Self::User(user) => Actor::User(user),
            Self::Operator(operator) => Actor::Operator(operator),
        }
    }
}

/// Complete a user's pending sign-in to the organisation `tenant` with `step`, at `now`. Another
/// organisation's pending sign-in is not found here.
pub async fn complete_user_sign_in(
    database: &Database,
    master_key: Option<&MasterKey>,
    tenant: &TenantId,
    pending: &str,
    step: SecondStep<'_>,
    now: jiff::Timestamp,
) -> Result<Completion> {
    complete(database, master_key, Some(tenant), pending, step, now).await
}

/// Complete an operator's pending sign-in with `step`, at `now`.
pub async fn complete_operator_sign_in(
    database: &Database,
    master_key: Option<&MasterKey>,
    pending: &str,
    step: SecondStep<'_>,
    now: jiff::Timestamp,
) -> Result<Completion> {
    complete(database, master_key, None, pending, step, now).await
}

/// Complete a pending sign-in: a user's of the organisation `tenant`, or an operator's without one. The
/// pending sign-in and the factor stay locked until the outcome is committed, so two tries at once take
/// turns: a code accepted for one is a used step for the other, and each wrong code is counted.
async fn complete(
    database: &Database,
    master_key: Option<&MasterKey>,
    tenant: Option<&TenantId>,
    pending: &str,
    step: SecondStep<'_>,
    now: jiff::Timestamp,
) -> Result<Completion> {
    let key = master_key.ok_or(Error::MasterKeyMissing)?;
    let token_hash = password::token_hash(pending);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let found = match tenant {
        Some(tenant) => transaction
            .query_opt(
                "SELECT users.id::text, users.name, users.email, pending_sign_ins.expires_at,
                        pending_sign_ins.failed_attempts, users.role
                 FROM pending_sign_ins JOIN users ON users.id = pending_sign_ins.user_id
                 WHERE pending_sign_ins.token_hash = $1
                   AND pending_sign_ins.tenant_id = $2::text::uuid
                 FOR UPDATE OF pending_sign_ins",
                &[&token_hash, &tenant.as_str()],
            )
            .await?
            .map(|row| {
                let user = SessionUser {
                    user_id: UserId::new(row.get::<_, String>(0)),
                    tenant_id: tenant.clone(),
                    name: row.get(1),
                    email: row.get(2),
                    role: crate::users::Role::parse(row.get(5))?,
                };
                Ok::<_, Error>((Account::User(user), row.get(3), row.get(4)))
            })
            .transpose()?,
        None => transaction
            .query_opt(
                "SELECT operators.id::text, operators.name, operators.email,
                        operator_pending_sign_ins.expires_at, operator_pending_sign_ins.failed_attempts
                 FROM operator_pending_sign_ins
                 JOIN operators ON operators.id = operator_pending_sign_ins.operator_id
                 WHERE operator_pending_sign_ins.token_hash = $1
                 FOR UPDATE OF operator_pending_sign_ins",
                &[&token_hash],
            )
            .await?
            .map(|row| {
                let operator = SessionOperator {
                    operator_id: OperatorId::new(row.get::<_, String>(0)),
                    name: row.get(1),
                    email: row.get(2),
                    via_token: None,
                };
                (Account::Operator(operator), row.get(3), row.get(4))
            }),
    };
    let Some((account, expires_at, failed_attempts)) = found else {
        return Ok(Completion::SignInAgain);
    };
    let (expires_at, failed_attempts): (SystemTime, i32) = (expires_at, failed_attempts);
    let actor = account.actor();
    let storage = storage(actor);
    let id = account_id(actor);

    let Some(factor) = transaction
        .query_opt(
            &format!(
                "SELECT secret, last_used_step, wrong_codes, locked_until FROM {}
                 WHERE {} = $1::text::uuid AND confirmed_at IS NOT NULL FOR UPDATE",
                storage.factors, storage.account
            ),
            &[&id],
        )
        .await?
    else {
        // The factor was turned off after the password was given: signing in starts over, and the
        // password alone decides.
        end_pending(&transaction, storage, &token_hash).await?;
        transaction.commit().await?;
        return Ok(Completion::SignInAgain);
    };
    // A locked factor refuses before anything is checked, so a guess sent while it is locked says
    // nothing about the code.
    if let Some(until) = factor
        .get::<_, Option<SystemTime>>(3)
        .filter(|until| *until > time::system_time(now))
    {
        let until = time::timestamp(until)?;
        end_pending(&transaction, storage, &token_hash).await?;
        transaction.commit().await?;
        return Ok(Completion::Locked { until });
    }
    if expires_at <= time::system_time(now) {
        end_pending(&transaction, storage, &token_hash).await?;
        transaction.commit().await?;
        return Ok(Completion::SignInAgain);
    }

    let accepted = match step {
        SecondStep::Code(code) => {
            let secret = open_secret(key, storage, id, factor.get(0))?;
            match totp::verify(&secret, code, now, stored_step(factor.get(1))?) {
                Some(step) => {
                    transaction
                        .execute(
                            &format!(
                                "UPDATE {} SET last_used_step = $2 WHERE {} = $1::text::uuid",
                                storage.factors, storage.account
                            ),
                            &[&id, &step_for_storage(step)?],
                        )
                        .await?;
                    true
                }
                None => false,
            }
        }
        SecondStep::RecoveryCode(code) => match recovery_code_hash(code) {
            Some(hash) => {
                let used = transaction
                    .execute(
                        &format!(
                            "UPDATE {} SET used_at = $3
                             WHERE {} = $1::text::uuid AND code_hash = $2 AND used_at IS NULL",
                            storage.recovery_codes, storage.account
                        ),
                        &[&id, &hash, &time::system_time(now)],
                    )
                    .await?
                    == 1;
                if used {
                    audit::record(
                        &transaction,
                        organisation(actor),
                        actor,
                        "recovery_code.used",
                        email(actor),
                    )
                    .await?;
                }
                used
            }
            None => false,
        },
    };

    if accepted {
        transaction
            .execute(
                &format!(
                    "UPDATE {} SET wrong_codes = 0, locked_until = NULL WHERE {} = $1::text::uuid",
                    storage.factors, storage.account
                ),
                &[&id],
            )
            .await?;
        end_pending(&transaction, storage, &token_hash).await?;
        let session = match &account {
            Account::User(user) => {
                sessions::start_in(&transaction, &user.user_id, SignedInWith::Password).await?
            }
            Account::Operator(operator) => {
                operators::start_session_in(
                    &transaction,
                    &operator.operator_id,
                    SignedInWith::Password,
                )
                .await?
            }
        };
        transaction.commit().await?;
        return Ok(Completion::SignedIn(session));
    }

    let wrong_codes = factor.get::<_, i32>(2) + 1;
    if wrong_codes >= LOCK_AFTER_WRONG_CODES {
        let locked_until = time::system_time(now) + LOCK_DURATION;
        transaction
            .execute(
                &format!(
                    "UPDATE {} SET wrong_codes = 0, locked_until = $2 WHERE {} = $1::text::uuid",
                    storage.factors, storage.account
                ),
                &[&id, &locked_until],
            )
            .await?;
        audit::record(
            &transaction,
            organisation(actor),
            actor,
            "second_factor.locked",
            email(actor),
        )
        .await?;
        let until = time::timestamp(locked_until)?;
        end_pending(&transaction, storage, &token_hash).await?;
        transaction.commit().await?;
        return Ok(Completion::Locked { until });
    }
    transaction
        .execute(
            &format!(
                "UPDATE {} SET wrong_codes = $2 WHERE {} = $1::text::uuid",
                storage.factors, storage.account
            ),
            &[&id, &wrong_codes],
        )
        .await?;
    let failed_attempts = failed_attempts + 1;
    if failed_attempts >= PENDING_ATTEMPTS {
        end_pending(&transaction, storage, &token_hash).await?;
        transaction.commit().await?;
        return Ok(Completion::SignInAgain);
    }
    transaction
        .execute(
            &format!(
                "UPDATE {} SET failed_attempts = $2 WHERE token_hash = $1",
                storage.pending
            ),
            &[&token_hash, &failed_attempts],
        )
        .await?;
    transaction.commit().await?;
    Ok(Completion::WrongCode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recovery_code_is_sixteen_random_hex_digits_in_groups_of_four_stored_as_their_sha_256() {
        let (code, hash) = new_recovery_code().expect("a code");
        let (other, _) = new_recovery_code().expect("a code");
        assert_ne!(code, other);
        let groups: Vec<&str> = code.split('-').collect();
        assert_eq!(groups.len(), 4, "{code}");
        assert!(
            groups
                .iter()
                .all(|group| group.len() == 4 && group.bytes().all(|byte| byte.is_ascii_hexdigit())),
            "{code}"
        );
        assert_eq!(hash, password::token_hash(&code.replace('-', "")));
        assert_eq!(recovery_code_hash(&code), Some(hash));
    }

    #[test]
    fn a_recovery_code_is_read_without_its_dashes_spaces_or_case() {
        let stored = recovery_code_hash("0123-4567-89ab-cdef");
        assert!(stored.is_some());
        for typed in [
            "0123456789abcdef",
            "0123 4567 89AB CDEF",
            " 0123-4567-89Ab-cdef\n",
        ] {
            assert_eq!(recovery_code_hash(typed), stored, "{typed:?}");
        }
        for wrong in [
            "",
            "0123-4567-89ab-cde",
            "0123-4567-89ab-cdef-0",
            "0123-4567-89ab-cdeg",
            "0123_4567_89ab_cdef",
        ] {
            assert_eq!(recovery_code_hash(wrong), None, "{wrong:?}");
        }
    }
}
