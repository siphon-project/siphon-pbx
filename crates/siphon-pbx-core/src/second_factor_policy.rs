//! Requiring a second factor: by the deployment (every operator, every organisation's users) or by one
//! organisation (its own users).
//!
//! **What counts.** An account meets the requirement with a confirmed authenticator app, or with a passkey
//! made for the address its passkeys are made for now ([`crate::passkeys::list`] marks the others
//! unusable, and an unusable one is no factor). A sign-in through an identity provider is exempt, since the
//! provider is where the factor is asked for; the same account signing in with its password is not.
//!
//! **When it starts to bite.** Not at once: an account has a grace of [`SecondFactorConfig::grace_days`]
//! from the latest of when it was made, when the deployment's switch was first seen on and when its
//! organisation turned the requirement on. After that its session is *enrolment only*: it can set a
//! factor up and sign out, and nothing else. There is nothing per account to write for any of this, and
//! nothing to clear: [`standing`] is decided with every request from facts the lookup that finds the
//! session reads anyway, so turning a switch on reaches sessions already open, and enrolling lifts the
//! restriction on the very next request.
//!
//! **What it does not touch.** API tokens, operator tokens and SIP never had a second factor to ask for,
//! and are not asked for one.
//!
//! The deployment's switches are the environment's ([`SecondFactorConfig`]). Every start writes them to the
//! one row of `deployment_second_factor_policy` ([`apply_deployment`]), which is what lets a node that
//! never read the environment decide the same way, and what remembers when a switch was first seen on.

use std::time::SystemTime;

use serde::Serialize;
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::config::{ConfigError, environment};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::sessions::SessionUser;
use crate::{TenantId, time};

/// How many days an account has to enrol, unless the deployment says otherwise.
pub const DEFAULT_GRACE_DAYS: u32 = 14;
/// The most days of grace the deployment may give: ten years, far past any real policy, and a bound the
/// stored column checks too.
pub const MAXIMUM_GRACE_DAYS: u32 = 3650;

/// What a deployment requires of the accounts it has, as the environment (or the file's
/// `second_factor` section) sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecondFactorConfig {
    /// Every operator needs a second factor.
    #[serde(default)]
    pub require_operators: bool,
    /// Every user of every organisation needs a second factor.
    #[serde(default)]
    pub require_organisations: bool,
    /// Days an account has to enrol before its session is restricted to enrolling.
    #[serde(default = "default_grace_days")]
    pub grace_days: u32,
}

fn default_grace_days() -> u32 {
    DEFAULT_GRACE_DAYS
}

impl Default for SecondFactorConfig {
    fn default() -> Self {
        Self {
            require_operators: false,
            require_organisations: false,
            grace_days: DEFAULT_GRACE_DAYS,
        }
    }
}

impl SecondFactorConfig {
    /// These settings with the environment on top, as every other setting is read: a variable that is set
    /// and not blank wins over the file's key, and blank is unset. A switch is `true` or `false` and
    /// nothing else; the grace is a whole number of days, 0 included.
    pub fn with_environment(
        mut self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> std::result::Result<Self, ConfigError> {
        let set = |variable: &str| {
            lookup(variable)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let switch =
            |variable: &'static str, current: bool| -> std::result::Result<bool, ConfigError> {
                match set(variable).as_deref() {
                    None => Ok(current),
                    Some("true") => Ok(true),
                    Some("false") => Ok(false),
                    Some(other) => Err(ConfigError::Environment {
                        variable,
                        reason: format!("{other:?} is not true or false"),
                    }),
                }
            };
        self.require_operators = switch(
            environment::REQUIRE_SECOND_FACTOR_OPERATORS,
            self.require_operators,
        )?;
        self.require_organisations = switch(
            environment::REQUIRE_SECOND_FACTOR_ORGANISATIONS,
            self.require_organisations,
        )?;
        if let Some(days) = set(environment::SECOND_FACTOR_GRACE_DAYS) {
            self.grace_days = days.parse().map_err(|error| ConfigError::Environment {
                variable: environment::SECOND_FACTOR_GRACE_DAYS,
                reason: format!("{error}"),
            })?;
        }
        Ok(self)
    }

    /// Refuse a grace the stored policy cannot hold, so the process stops at start rather than at the
    /// first request.
    pub fn validate(&self) -> std::result::Result<(), ConfigError> {
        if self.grace_days > MAXIMUM_GRACE_DAYS {
            return Err(ConfigError::Invalid(format!(
                "second_factor.grace_days is {}; it is at most {MAXIMUM_GRACE_DAYS}",
                self.grace_days
            )));
        }
        Ok(())
    }
}

/// How a session came to be, which decides whether the requirement applies to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignedInWith {
    /// A right password, and its code when the account has a factor on.
    Password,
    /// A passkey. It stands in for the second factor, so it is a factor itself.
    Passkey,
    /// An identity provider, which asks for its own factor: exempt.
    Sso,
    /// Accepting an invite, which sets a password: treated as a password sign-in.
    Invite,
}

impl SignedInWith {
    /// How the `signed_in_with` column spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Password => "password",
            Self::Passkey => "passkey",
            Self::Sso => "sso",
            Self::Invite => "invite",
        }
    }

    fn parse(stored: &str) -> Result<Self> {
        [Self::Password, Self::Passkey, Self::Sso, Self::Invite]
            .into_iter()
            .find(|known| known.as_str() == stored)
            .ok_or_else(|| Error::Corrupt {
                what: "session sign-in method",
                reason: format!("{stored:?} is not one of the known ways"),
            })
    }
}

/// Where a session stands against the second factor requirement, decided with every request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecondFactorStanding {
    /// Nothing requires the account to have a second factor.
    NotRequired,
    /// It is required and the account has one.
    Compliant,
    /// It is required, the account has none, and this session came through an identity provider.
    Exempt,
    /// It is required and the account has none, but has until `deadline`.
    Grace { deadline: jiff::Timestamp },
    /// It is required, the account has none and its time is up: the session may enrol and sign out only.
    EnrolmentOnly,
}

impl SecondFactorStanding {
    /// Whether the session is restricted to enrolling.
    pub fn is_enrolment_only(self) -> bool {
        self == Self::EnrolmentOnly
    }

    /// How the API says it.
    pub fn report(self) -> SecondFactorReport {
        let (required, standing, deadline) = match self {
            Self::NotRequired => (false, "not_required", None),
            Self::Compliant => (true, "compliant", None),
            Self::Exempt => (true, "exempt", None),
            Self::Grace { deadline } => (true, "grace", Some(deadline)),
            Self::EnrolmentOnly => (true, "enrolment_only", None),
        };
        SecondFactorReport {
            required,
            standing,
            deadline,
        }
    }
}

/// A session's second factor standing as the API serialises it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct SecondFactorReport {
    /// Whether anything requires this account to have a second factor.
    pub required: bool,
    /// `not_required`, `compliant`, `exempt` (signed in through an identity provider), `grace` or
    /// `enrolment_only`.
    pub standing: &'static str,
    /// When the grace ends, while `standing` is `grace`.
    pub deadline: Option<jiff::Timestamp>,
}

/// When an account's grace ends: `grace_days` after the latest of its creation and `required_since`, the
/// latest moment the requirement applied to it. `None` when nothing requires it of the account.
pub fn deadline(
    required_since: Option<jiff::Timestamp>,
    created_at: jiff::Timestamp,
    grace_days: u32,
) -> Option<jiff::Timestamp> {
    let started = required_since?.max(created_at);
    let grace = jiff::SignedDuration::from_hours(i64::from(grace_days) * 24);
    Some(started.checked_add(grace).unwrap_or(jiff::Timestamp::MAX))
}

/// Where a session stands: a pure decision over the facts the lookup read, so the SQL only gathers and
/// every combination can be tabulated.
///
/// - not required (`deadline` is `None`): [`SecondFactorStanding::NotRequired`];
/// - required and the account has a factor: [`SecondFactorStanding::Compliant`];
/// - required, none, and the session came through an identity provider: [`SecondFactorStanding::Exempt`];
/// - required, none and before the deadline: [`SecondFactorStanding::Grace`];
/// - otherwise [`SecondFactorStanding::EnrolmentOnly`]. The deadline itself is already past.
pub fn standing(
    deadline: Option<jiff::Timestamp>,
    compliant: bool,
    signed_in_with: SignedInWith,
    now: jiff::Timestamp,
) -> SecondFactorStanding {
    let Some(deadline) = deadline else {
        return SecondFactorStanding::NotRequired;
    };
    if compliant {
        SecondFactorStanding::Compliant
    } else if signed_in_with == SignedInWith::Sso {
        SecondFactorStanding::Exempt
    } else if now < deadline {
        SecondFactorStanding::Grace { deadline }
    } else {
        SecondFactorStanding::EnrolmentOnly
    }
}

// The SQL that gathers the facts, shared by the per-request lookups and the guards so one definition of
// "has a factor" and "is required" exists. They name the tables `users`, `tenants`, `operators` and
// `policy` (the one row of `deployment_second_factor_policy`, left joined, so a database without it
// requires nothing).

const USER_HAS_AUTHENTICATOR: &str = "EXISTS (SELECT 1 FROM second_factors
    WHERE second_factors.user_id = users.id AND second_factors.confirmed_at IS NOT NULL)";
// A passkey is usable when made for the organisation's first hostname, as `passkeys::list` reads it.
const USER_HAS_PASSKEY: &str = "EXISTS (SELECT 1 FROM passkeys WHERE passkeys.user_id = users.id
    AND passkeys.rp_id = (SELECT tenant_hostnames.hostname FROM tenant_hostnames
        WHERE tenant_hostnames.tenant_id = users.tenant_id
        ORDER BY tenant_hostnames.created_at, tenant_hostnames.hostname LIMIT 1))";
const USER_REQUIRED: &str =
    "(tenants.second_factor_required_at IS NOT NULL OR policy.organisations_since IS NOT NULL)";
const OPERATOR_HAS_AUTHENTICATOR: &str = "EXISTS (SELECT 1 FROM operator_second_factors
    WHERE operator_second_factors.operator_id = operators.id
      AND operator_second_factors.confirmed_at IS NOT NULL)";
const OPERATOR_HAS_PASSKEY: &str = "EXISTS (SELECT 1 FROM operator_passkeys
    WHERE operator_passkeys.operator_id = operators.id
      AND operator_passkeys.rp_id = policy.operator_relying_party_id)";
const OPERATOR_REQUIRED: &str = "(policy.operators_since IS NOT NULL)";
const USER_FROM: &str = "users JOIN tenants ON tenants.id = users.tenant_id
    LEFT JOIN deployment_second_factor_policy AS policy ON true";
const OPERATOR_FROM: &str = "operators LEFT JOIN deployment_second_factor_policy AS policy ON true";

/// The columns a user session lookup adds after the user's own, read by [`Facts::read`] from `first`.
pub(crate) fn user_fact_columns() -> String {
    format!(
        "sessions.signed_in_with, users.created_at,
         greatest(tenants.second_factor_required_at, policy.organisations_since),
         coalesce(policy.grace_days, {DEFAULT_GRACE_DAYS}),
         ({USER_HAS_AUTHENTICATOR} OR {USER_HAS_PASSKEY}), now()"
    )
}

/// The tables a user session lookup reads `users` from, beside `sessions`.
pub(crate) fn user_tables() -> &'static str {
    USER_FROM
}

/// The columns an operator session lookup adds after the operator's own; see [`user_fact_columns`].
pub(crate) fn operator_fact_columns() -> String {
    format!(
        "operator_sessions.signed_in_with, operators.created_at, policy.operators_since,
         coalesce(policy.grace_days, {DEFAULT_GRACE_DAYS}),
         ({OPERATOR_HAS_AUTHENTICATOR} OR {OPERATOR_HAS_PASSKEY}), now()"
    )
}

/// The tables an operator session lookup reads `operators` from, beside `operator_sessions`.
pub(crate) fn operator_tables() -> &'static str {
    OPERATOR_FROM
}

/// What one session lookup read, from which [`Facts::standing`] decides.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Facts {
    signed_in_with: SignedInWith,
    created_at: jiff::Timestamp,
    required_since: Option<jiff::Timestamp>,
    grace_days: u32,
    compliant: bool,
    now: jiff::Timestamp,
}

impl Facts {
    /// Read the facts from the six columns of [`user_fact_columns`] or [`operator_fact_columns`] that start
    /// at column `first`.
    pub(crate) fn read(row: &Row, first: usize) -> Result<Self> {
        let timestamp = |index: usize| -> Result<jiff::Timestamp> {
            time::timestamp(row.get::<_, SystemTime>(index))
        };
        let grace: i32 = row.get(first + 3);
        Ok(Self {
            signed_in_with: SignedInWith::parse(row.get(first))?,
            created_at: timestamp(first + 1)?,
            required_since: row
                .get::<_, Option<SystemTime>>(first + 2)
                .map(time::timestamp)
                .transpose()?,
            grace_days: u32::try_from(grace).map_err(|_| Error::Corrupt {
                what: "second factor grace",
                reason: format!("{grace} days is negative"),
            })?,
            compliant: row.get(first + 4),
            now: timestamp(first + 5)?,
        })
    }

    /// Where the session stands.
    pub(crate) fn standing(&self) -> SecondFactorStanding {
        standing(
            deadline(self.required_since, self.created_at, self.grace_days),
            self.compliant,
            self.signed_in_with,
            self.now,
        )
    }
}

/// Write the deployment's switches to the policy row, at start. Idempotent and safe for every node to run
/// at once: one `UPDATE` of one row. A switch that is on keeps the moment it was first seen on (the start
/// of everyone's grace); a switch that is off clears it, so turning it off and on again starts the grace
/// again. `operator_relying_party_id` is the host operators' passkeys are made for.
pub async fn apply_deployment(
    database: &Database,
    config: &SecondFactorConfig,
    operator_relying_party_id: &str,
) -> Result<()> {
    config
        .validate()
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let connection = database.get().await?;
    connection
        .execute(
            "UPDATE deployment_second_factor_policy SET
                 operators_since = CASE WHEN $1 THEN coalesce(operators_since, now()) END,
                 organisations_since = CASE WHEN $2 THEN coalesce(organisations_since, now()) END,
                 grace_days = $3,
                 operator_relying_party_id = $4",
            &[
                &config.require_operators,
                &config.require_organisations,
                &i32::try_from(config.grace_days)
                    .map_err(|_| Error::Invalid("the grace is too long".to_owned()))?,
                &operator_relying_party_id,
            ],
        )
        .await?;
    Ok(())
}

/// Whether an account is required to have a second factor, and which kinds it has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Compliance {
    pub required: bool,
    pub authenticator: bool,
    pub passkey: bool,
}

impl Compliance {
    pub(crate) fn compliant(self) -> bool {
        self.authenticator || self.passkey
    }
}

/// `account`'s [`Compliance`] as `client` sees it, which inside a transaction includes that transaction's own
/// changes: a guard asks it after making the change and lets the transaction roll back on a refusal.
pub(crate) async fn compliance(
    client: &impl GenericClient,
    account: Actor<'_>,
) -> Result<Compliance> {
    let (query, id) = match account {
        Actor::User(user) => (
            format!(
                "SELECT {USER_REQUIRED}, {USER_HAS_AUTHENTICATOR}, {USER_HAS_PASSKEY}
                 FROM {USER_FROM} WHERE users.id = $1::text::uuid"
            ),
            user.user_id.as_str(),
        ),
        Actor::Operator(operator) => (
            format!(
                "SELECT {OPERATOR_REQUIRED}, {OPERATOR_HAS_AUTHENTICATOR}, {OPERATOR_HAS_PASSKEY}
                 FROM {OPERATOR_FROM} WHERE operators.id = $1::text::uuid"
            ),
            operator.operator_id.as_str(),
        ),
    };
    let row = client
        .query_opt(&query, &[&id])
        .await?
        .ok_or(Error::NotFound("account"))?;
    Ok(Compliance {
        required: row.get(0),
        authenticator: row.get(1),
        passkey: row.get(2),
    })
}

/// An organisation's requirement, as an administrator sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct OrganisationPolicy {
    /// Whether the organisation's users need a second factor, by its own setting or the deployment's.
    pub required: bool,
    /// Whether the deployment requires it of every organisation, so the organisation's own setting can
    /// neither add to it nor lift it.
    pub required_by_deployment: bool,
    /// The days an account has to enrol.
    pub grace_days: u32,
}

/// The requirement on organisation `tenant`.
pub async fn organisation_policy(
    database: &Database,
    tenant: &TenantId,
) -> Result<OrganisationPolicy> {
    let connection = database.get().await?;
    organisation_policy_in(&*connection, tenant).await
}

async fn organisation_policy_in(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<OrganisationPolicy> {
    let row = client
        .query_opt(
            &format!(
                "SELECT tenants.second_factor_required_at IS NOT NULL,
                        policy.organisations_since IS NOT NULL,
                        coalesce(policy.grace_days, {DEFAULT_GRACE_DAYS})
                 FROM tenants LEFT JOIN deployment_second_factor_policy AS policy ON true
                 WHERE tenants.id = $1::text::uuid"
            ),
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let (own, by_deployment, grace): (bool, bool, i32) = (row.get(0), row.get(1), row.get(2));
    Ok(OrganisationPolicy {
        required: own || by_deployment,
        required_by_deployment: by_deployment,
        grace_days: u32::try_from(grace).unwrap_or(DEFAULT_GRACE_DAYS),
    })
}

/// Turn the requirement on or off for the organisation `tenant`, as `by`, one of its administrators, with
/// the audit entry in the same transaction.
///
/// - Turning it on needs the administrator to have a factor themselves ([`Error::EnrolFirst`]), or their own
///   session would be restricted to enrolling the moment their grace ran out and nobody could undo it.
/// - It cannot be turned off while the deployment requires it ([`Error::SecondFactorRequired`]).
/// - Turning it on when it is on keeps the moment it was first turned on, so the grace does not restart.
pub async fn set_organisation_requirement(
    database: &Database,
    by: &SessionUser,
    tenant: &TenantId,
    required: bool,
) -> Result<OrganisationPolicy> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let current = organisation_policy_in(&transaction, tenant).await?;
    if required {
        if !compliance(&transaction, Actor::User(by)).await?.compliant() {
            return Err(Error::EnrolFirst);
        }
        transaction
            .execute(
                "UPDATE tenants SET second_factor_required_at = coalesce(second_factor_required_at, now())
                 WHERE id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await?;
    } else {
        if current.required_by_deployment {
            return Err(Error::SecondFactorRequired(
                "the deployment requires a second factor of every organisation, so this organisation cannot turn it off",
            ));
        }
        transaction
            .execute(
                "UPDATE tenants SET second_factor_required_at = NULL WHERE id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await?;
    }
    audit::record(
        &transaction,
        Some(tenant),
        Actor::User(by),
        "organisation.second_factor_required_set",
        if required { "on" } else { "off" },
    )
    .await?;
    let saved = organisation_policy_in(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(saved)
}

/// Whose second factor to reset.
#[derive(Debug, Clone, Copy)]
pub enum ResetFor<'a> {
    /// An operator, by the address they sign in with.
    Operator { email: &'a str },
    /// A user of `tenant`, by the address they sign in with there.
    User {
        tenant: &'a TenantId,
        email: &'a str,
    },
}

/// What a reset removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondFactorReset {
    /// The account's address, as it is stored.
    pub email: String,
    /// How many passkeys went.
    pub passkeys_removed: u64,
    /// Whether an authenticator app was on.
    pub authenticator_removed: bool,
}

/// Remove an account's second factor, recovery codes, pending sign-ins and passkeys, and end its sessions,
/// recorded against the operator `by` (the command line has no account of its own) in one transaction.
/// For an account that lost its device: afterwards a required account past its grace signs in to a
/// session that may enrol and nothing else. `None`, with nothing changed, when there is no such account.
pub async fn reset(
    database: &Database,
    by: &crate::operators::SessionOperator,
    account: ResetFor<'_>,
) -> Result<Option<SecondFactorReset>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let (id, email, tenant, tables): (String, String, Option<&TenantId>, &Tables) = match account {
        ResetFor::User { tenant, email } => {
            let Some(row) = transaction
                .query_opt(
                    "SELECT id::text, email FROM users
                     WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2) FOR UPDATE",
                    &[&tenant.as_str(), &email.trim()],
                )
                .await?
            else {
                return Ok(None);
            };
            (row.get(0), row.get(1), Some(tenant), &USER_TABLES)
        }
        ResetFor::Operator { email } => {
            let Some(row) = transaction
                .query_opt(
                    "SELECT id::text, email FROM operators
                     WHERE lower(email) = lower($1) FOR UPDATE",
                    &[&email.trim()],
                )
                .await?
            else {
                return Ok(None);
            };
            (row.get(0), row.get(1), None, &OPERATOR_TABLES)
        }
    };
    let mut authenticator_removed = false;
    let mut passkeys_removed = 0;
    for table in tables.removed {
        let removed = transaction
            .execute(
                &format!(
                    "DELETE FROM {table} WHERE {} = $1::text::uuid",
                    tables.account
                ),
                &[&id],
            )
            .await?;
        if *table == tables.factors {
            authenticator_removed = removed > 0;
        } else if *table == tables.passkeys {
            passkeys_removed = removed;
        }
    }
    audit::record(
        &transaction,
        tenant,
        Actor::Operator(by),
        "second_factor.reset",
        &email,
    )
    .await?;
    transaction.commit().await?;
    Ok(Some(SecondFactorReset {
        email,
        passkeys_removed,
        authenticator_removed,
    }))
}

/// The tables one kind of account keeps what a reset removes in.
struct Tables {
    account: &'static str,
    factors: &'static str,
    passkeys: &'static str,
    removed: &'static [&'static str],
}

const USER_TABLES: Tables = Tables {
    account: "user_id",
    factors: "second_factors",
    passkeys: "passkeys",
    removed: &[
        "second_factors",
        "recovery_codes",
        "pending_sign_ins",
        "passkeys",
        "passkey_ceremonies",
        "sessions",
    ],
};

const OPERATOR_TABLES: Tables = Tables {
    account: "operator_id",
    factors: "operator_second_factors",
    passkeys: "operator_passkeys",
    removed: &[
        "operator_second_factors",
        "operator_recovery_codes",
        "operator_pending_sign_ins",
        "operator_passkeys",
        "operator_passkey_ceremonies",
        "operator_sessions",
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> jiff::Timestamp {
        text.parse().expect("timestamp")
    }

    #[test]
    fn the_deadline_is_the_grace_after_the_latest_of_creation_and_the_requirement() {
        let created = at("2026-01-01T00:00:00Z");
        let required = at("2026-03-01T00:00:00Z");
        // Nothing requires it: no deadline.
        assert_eq!(deadline(None, created, 14), None);
        // The requirement came after the account: it starts the grace.
        assert_eq!(
            deadline(Some(required), created, 14),
            Some(at("2026-03-15T00:00:00Z"))
        );
        // The account came after the requirement: its own creation does.
        assert_eq!(
            deadline(Some(created), required, 14),
            Some(at("2026-03-15T00:00:00Z"))
        );
        // No grace: the requirement applies at once.
        assert_eq!(deadline(Some(required), created, 0), Some(required));
    }

    #[test]
    fn a_session_stands_as_the_table_says() {
        let now = at("2026-06-15T12:00:00Z");
        let ends = at("2026-06-20T00:00:00Z");
        let before = Some(ends);
        let after = Some(at("2026-06-01T00:00:00Z"));
        use SecondFactorStanding::*;
        use SignedInWith::*;
        // (deadline, compliant, signed in with, expected)
        let table = [
            (None, false, Password, NotRequired),
            (None, true, Password, NotRequired),
            (None, false, Sso, NotRequired),
            // Required and compliant, however the session was made.
            (before, true, Password, Compliant),
            (after, true, Password, Compliant),
            (after, true, Passkey, Compliant),
            (after, true, Sso, Compliant),
            // Inside the grace.
            (before, false, Password, Grace { deadline: ends }),
            (before, false, Passkey, Grace { deadline: ends }),
            (before, false, Invite, Grace { deadline: ends }),
            // Past it: enrolment only, except through an identity provider.
            (after, false, Password, EnrolmentOnly),
            (after, false, Passkey, EnrolmentOnly),
            (after, false, Invite, EnrolmentOnly),
            (after, false, Sso, Exempt),
            (before, false, Sso, Exempt),
        ];
        for (deadline, compliant, with, expected) in table {
            assert_eq!(
                standing(deadline, compliant, with, now),
                expected,
                "{deadline:?} compliant={compliant} with={with:?}"
            );
        }
        // The deadline instant itself is already past.
        let deadline = at("2026-06-15T12:00:00Z");
        assert_eq!(
            standing(Some(deadline), false, Password, now),
            EnrolmentOnly
        );
        assert_eq!(
            standing(Some(deadline), false, Password, at("2026-06-15T11:59:59Z")),
            Grace { deadline }
        );
    }

    #[test]
    fn only_an_expired_grace_restricts_a_session_to_enrolling() {
        assert!(SecondFactorStanding::EnrolmentOnly.is_enrolment_only());
        for other in [
            SecondFactorStanding::NotRequired,
            SecondFactorStanding::Compliant,
            SecondFactorStanding::Exempt,
            SecondFactorStanding::Grace {
                deadline: at("2026-06-20T00:00:00Z"),
            },
        ] {
            assert!(!other.is_enrolment_only(), "{other:?}");
        }
    }

    #[test]
    fn the_report_names_the_standing_and_carries_the_deadline_only_in_a_grace() {
        let deadline = at("2026-06-20T00:00:00Z");
        let report = SecondFactorStanding::Grace { deadline }.report();
        assert_eq!(
            serde_json::to_value(report).expect("json"),
            serde_json::json!({
                "required": true,
                "standing": "grace",
                "deadline": "2026-06-20T00:00:00Z",
            })
        );
        assert_eq!(
            serde_json::to_value(SecondFactorStanding::NotRequired.report()).expect("json"),
            serde_json::json!({"required": false, "standing": "not_required", "deadline": null})
        );
        assert_eq!(
            SecondFactorStanding::EnrolmentOnly.report().standing,
            "enrolment_only"
        );
    }

    #[test]
    fn every_way_a_session_was_made_reads_back_and_an_unknown_one_is_corrupt() {
        for with in [
            SignedInWith::Password,
            SignedInWith::Passkey,
            SignedInWith::Sso,
            SignedInWith::Invite,
        ] {
            assert_eq!(SignedInWith::parse(with.as_str()).expect("known"), with);
        }
        assert!(SignedInWith::parse("magic").is_err());
    }

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn nothing_is_required_and_the_grace_is_fourteen_days_until_the_deployment_says_otherwise() {
        let config = SecondFactorConfig::default()
            .with_environment(lookup(&[]))
            .expect("defaults");
        assert!(!config.require_operators);
        assert!(!config.require_organisations);
        assert_eq!(config.grace_days, 14);
    }

    #[test]
    fn the_environment_sets_the_switches_and_the_grace_and_wins_over_the_file() {
        let from_file = SecondFactorConfig {
            require_operators: true,
            require_organisations: false,
            grace_days: 3,
        };
        let set = from_file
            .with_environment(lookup(&[
                (environment::REQUIRE_SECOND_FACTOR_OPERATORS, "false"),
                (environment::REQUIRE_SECOND_FACTOR_ORGANISATIONS, "true"),
                (environment::SECOND_FACTOR_GRACE_DAYS, "0"),
            ]))
            .expect("set");
        assert!(!set.require_operators);
        assert!(set.require_organisations);
        assert_eq!(set.grace_days, 0, "a grace of 0 is allowed");
        // Blank, as a compose variable passed through empty arrives, leaves the file's values.
        let blank = from_file
            .with_environment(lookup(&[
                (environment::REQUIRE_SECOND_FACTOR_OPERATORS, " "),
                (environment::REQUIRE_SECOND_FACTOR_ORGANISATIONS, ""),
                (environment::SECOND_FACTOR_GRACE_DAYS, ""),
            ]))
            .expect("blank");
        assert_eq!(blank, from_file);
    }

    #[test]
    fn a_switch_that_is_not_true_or_false_and_a_grace_that_is_not_a_number_name_their_variable() {
        for (variable, value) in [
            (environment::REQUIRE_SECOND_FACTOR_OPERATORS, "yes"),
            (environment::REQUIRE_SECOND_FACTOR_ORGANISATIONS, "TRUE"),
            (environment::REQUIRE_SECOND_FACTOR_ORGANISATIONS, "1"),
            (environment::SECOND_FACTOR_GRACE_DAYS, "-1"),
            (environment::SECOND_FACTOR_GRACE_DAYS, "two weeks"),
        ] {
            let error = SecondFactorConfig::default()
                .with_environment(lookup(&[(variable, value)]))
                .expect_err(value);
            assert!(error.to_string().contains(variable), "{value}: {error}");
        }
    }

    #[test]
    fn a_grace_past_ten_years_is_refused_and_ten_years_is_not() {
        let at_the_limit = SecondFactorConfig {
            grace_days: MAXIMUM_GRACE_DAYS,
            ..SecondFactorConfig::default()
        };
        assert!(at_the_limit.validate().is_ok());
        let past = SecondFactorConfig {
            grace_days: MAXIMUM_GRACE_DAYS + 1,
            ..SecondFactorConfig::default()
        };
        assert!(past.validate().is_err());
    }

    #[test]
    fn the_file_section_names_its_keys_and_refuses_others() {
        let parsed: SecondFactorConfig =
            parse_section("{\"require_operators\": true}").expect("parses");
        assert!(parsed.require_operators);
        assert_eq!(parsed.grace_days, 14);
        assert!(parse_section("{\"require_operator\": true}").is_err());
    }

    /// The section as JSON, which YAML reads as a subset of: the struct's serde attributes are what is
    /// under test, not the YAML reader.
    fn parse_section(text: &str) -> std::result::Result<SecondFactorConfig, serde_json::Error> {
        serde_json::from_str(text)
    }
}
