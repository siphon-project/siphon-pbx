//! The deployment's sign-in lockout and idle timeout settings, and where every node reads them from.
//!
//! The settings are the environment's ([`SecurityConfig`]). Every start writes them to the one row of
//! `deployment_security_policy` ([`apply_deployment`]), and the sign-in ([`crate::password_lockout`]) and the
//! per-request session lookups ([`crate::sessions`], [`crate::operators`], [`crate::views`]) read them from
//! there. That is the second factor requirement's approach ([`crate::second_factor_policy`]), for the same
//! reason: a node that never read the environment decides exactly as the rest do, and nothing is threaded
//! through the application state for a setting only a query needs. The row also keeps the key the lockout
//! hashes an account's identity under, which has to be the same on every node.

use serde::Deserialize;

use crate::config::{ConfigError, environment};
use crate::db::Database;
use crate::error::{Error, Result};

/// Wrong passwords for one account, within the window, that lock it.
pub const DEFAULT_LOCKOUT_FAILURES: u32 = 10;
/// The minutes the wrong passwords are counted over.
pub const DEFAULT_LOCKOUT_WINDOW_MINUTES: u32 = 15;
/// The minutes password sign-in stays locked.
pub const DEFAULT_LOCKOUT_MINUTES: u32 = 15;
/// The minutes an operator's session may sit unused before it ends.
pub const DEFAULT_OPERATOR_IDLE_MINUTES: u32 = 60;
/// The minutes an organisation user's session may sit unused: never, by default, so a browser phone
/// waiting for a call is not signed out.
pub const DEFAULT_USER_IDLE_MINUTES: u32 = 0;

/// The most wrong passwords the lockout may be set to wait for.
pub const MAXIMUM_LOCKOUT_FAILURES: u32 = 1_000_000;
/// The most minutes any of the window, the lock and the idle timeouts may be: a year, far past any real
/// policy, and inside what the stored columns and Postgres intervals hold.
pub const MAXIMUM_MINUTES: u32 = 525_600;

/// How an account is locked after wrong passwords and how long a session may sit unused, as the
/// environment (or the file's `security` section) sets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecurityConfig {
    /// Wrong passwords for one account, within the window, that lock password sign-in for it. At least 1;
    /// to turn the lockout off, set it high.
    #[serde(default = "default_lockout_failures")]
    pub account_lockout_failures: u32,
    /// The minutes the wrong passwords are counted over. At least 1.
    #[serde(default = "default_lockout_window_minutes")]
    pub account_lockout_window_minutes: u32,
    /// The minutes the lock lasts. At least 1.
    #[serde(default = "default_lockout_minutes")]
    pub account_lockout_minutes: u32,
    /// Idle minutes after which an operator's session ends; 0 is off.
    #[serde(default = "default_operator_idle_minutes")]
    pub operator_session_idle_minutes: u32,
    /// Idle minutes after which an organisation user's session ends; 0 is off.
    #[serde(default = "default_user_idle_minutes")]
    pub session_idle_minutes: u32,
}

fn default_lockout_failures() -> u32 {
    DEFAULT_LOCKOUT_FAILURES
}

fn default_lockout_window_minutes() -> u32 {
    DEFAULT_LOCKOUT_WINDOW_MINUTES
}

fn default_lockout_minutes() -> u32 {
    DEFAULT_LOCKOUT_MINUTES
}

fn default_operator_idle_minutes() -> u32 {
    DEFAULT_OPERATOR_IDLE_MINUTES
}

fn default_user_idle_minutes() -> u32 {
    DEFAULT_USER_IDLE_MINUTES
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            account_lockout_failures: DEFAULT_LOCKOUT_FAILURES,
            account_lockout_window_minutes: DEFAULT_LOCKOUT_WINDOW_MINUTES,
            account_lockout_minutes: DEFAULT_LOCKOUT_MINUTES,
            operator_session_idle_minutes: DEFAULT_OPERATOR_IDLE_MINUTES,
            session_idle_minutes: DEFAULT_USER_IDLE_MINUTES,
        }
    }
}

impl SecurityConfig {
    /// These settings with the environment on top, as every other setting is read: a variable that is set
    /// and not blank wins over the file's key, and blank is unset. Each is a whole number of minutes (or
    /// of wrong passwords).
    pub fn with_environment(
        mut self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> std::result::Result<Self, ConfigError> {
        let whole =
            |variable: &'static str, current: u32| -> std::result::Result<u32, ConfigError> {
                match lookup(variable)
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
                {
                    None => Ok(current),
                    Some(value) => value.parse().map_err(|error| ConfigError::Environment {
                        variable,
                        reason: format!("{error}"),
                    }),
                }
            };
        self.account_lockout_failures = whole(
            environment::ACCOUNT_LOCKOUT_FAILURES,
            self.account_lockout_failures,
        )?;
        self.account_lockout_window_minutes = whole(
            environment::ACCOUNT_LOCKOUT_WINDOW_MINUTES,
            self.account_lockout_window_minutes,
        )?;
        self.account_lockout_minutes = whole(
            environment::ACCOUNT_LOCKOUT_MINUTES,
            self.account_lockout_minutes,
        )?;
        self.operator_session_idle_minutes = whole(
            environment::OPERATOR_SESSION_IDLE_MINUTES,
            self.operator_session_idle_minutes,
        )?;
        self.session_idle_minutes =
            whole(environment::SESSION_IDLE_MINUTES, self.session_idle_minutes)?;
        Ok(self)
    }

    /// Refuse settings the stored policy cannot hold or that would decide nothing, so the process stops at
    /// start rather than at the first sign-in.
    pub fn validate(&self) -> std::result::Result<(), ConfigError> {
        let at_least_one = [
            ("account_lockout_failures", self.account_lockout_failures),
            (
                "account_lockout_window_minutes",
                self.account_lockout_window_minutes,
            ),
            ("account_lockout_minutes", self.account_lockout_minutes),
        ];
        for (name, value) in at_least_one {
            if value == 0 {
                return Err(ConfigError::Invalid(format!(
                    "security.{name} must be at least 1; to turn the lockout off, set security.account_lockout_failures high"
                )));
            }
        }
        if self.account_lockout_failures > MAXIMUM_LOCKOUT_FAILURES {
            return Err(ConfigError::Invalid(format!(
                "security.account_lockout_failures is {}; it is at most {MAXIMUM_LOCKOUT_FAILURES}",
                self.account_lockout_failures
            )));
        }
        let minutes = [
            (
                "account_lockout_window_minutes",
                self.account_lockout_window_minutes,
            ),
            ("account_lockout_minutes", self.account_lockout_minutes),
            (
                "operator_session_idle_minutes",
                self.operator_session_idle_minutes,
            ),
            ("session_idle_minutes", self.session_idle_minutes),
        ];
        for (name, value) in minutes {
            if value > MAXIMUM_MINUTES {
                return Err(ConfigError::Invalid(format!(
                    "security.{name} is {value}; it is at most {MAXIMUM_MINUTES} (a year)"
                )));
            }
        }
        Ok(())
    }
}

/// Write the deployment's settings to the policy row, at start. Idempotent and safe for every node to run at
/// once: one `UPDATE` of one row, which leaves the subject key alone.
pub async fn apply_deployment(database: &Database, config: &SecurityConfig) -> Result<()> {
    config
        .validate()
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let value = |number: u32| {
        i32::try_from(number)
            .map_err(|_| Error::Invalid("a security setting is too large".to_owned()))
    };
    let connection = database.get().await?;
    connection
        .execute(
            "UPDATE deployment_security_policy SET
                 lockout_failures = $1, lockout_window_minutes = $2, lockout_minutes = $3,
                 operator_idle_minutes = $4, user_idle_minutes = $5",
            &[
                &value(config.account_lockout_failures)?,
                &value(config.account_lockout_window_minutes)?,
                &value(config.account_lockout_minutes)?,
                &value(config.operator_session_idle_minutes)?,
                &value(config.session_idle_minutes)?,
            ],
        )
        .await?;
    Ok(())
}

/// Whether the user session `sessions` is still within its idle timeout, as SQL. The policy row is read by
/// a subquery: it has exactly one row, and a lookup's own joins stay as they are.
pub(crate) const USER_SESSION_NOT_IDLE: &str =
    "((SELECT user_idle_minutes FROM deployment_security_policy) = 0
     OR sessions.last_seen_at > now()
        - make_interval(mins => (SELECT user_idle_minutes FROM deployment_security_policy)))";

/// Whether the operator session `operator_sessions` is still within its idle timeout, as SQL.
pub(crate) const OPERATOR_SESSION_NOT_IDLE: &str =
    "((SELECT operator_idle_minutes FROM deployment_security_policy) = 0
     OR operator_sessions.last_seen_at > now()
        - make_interval(mins => (SELECT operator_idle_minutes FROM deployment_security_policy)))";

/// How stale `last_seen_at` has to be before a request writes it, as SQL: a busy console does not write on
/// every request, and an idle timeout is measured in minutes.
pub(crate) const SEEN_REFRESH: &str = "interval '1 minute'";

#[cfg(test)]
mod tests {
    use super::*;

    fn environment_of(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| (*value).to_owned())
        }
    }

    #[test]
    fn the_defaults_are_ten_in_fifteen_for_fifteen_and_an_hour_for_operators() {
        let config = SecurityConfig::default();
        assert_eq!(config.account_lockout_failures, 10);
        assert_eq!(config.account_lockout_window_minutes, 15);
        assert_eq!(config.account_lockout_minutes, 15);
        assert_eq!(config.operator_session_idle_minutes, 60);
        assert_eq!(config.session_idle_minutes, 0);
        config.validate().expect("the defaults are valid");
    }

    #[test]
    fn the_environment_overrides_each_setting_and_blank_is_unset() {
        let config = SecurityConfig::default()
            .with_environment(environment_of(&[
                (environment::ACCOUNT_LOCKOUT_FAILURES, "3"),
                (environment::ACCOUNT_LOCKOUT_WINDOW_MINUTES, " 5 "),
                (environment::ACCOUNT_LOCKOUT_MINUTES, ""),
                (environment::OPERATOR_SESSION_IDLE_MINUTES, "0"),
                (environment::SESSION_IDLE_MINUTES, "30"),
            ]))
            .expect("read");
        assert_eq!(config.account_lockout_failures, 3);
        assert_eq!(config.account_lockout_window_minutes, 5);
        assert_eq!(config.account_lockout_minutes, 15, "blank is unset");
        assert_eq!(config.operator_session_idle_minutes, 0);
        assert_eq!(config.session_idle_minutes, 30);
    }

    #[test]
    fn a_setting_that_is_not_a_whole_number_is_refused_by_name() {
        let error = SecurityConfig::default()
            .with_environment(environment_of(&[(
                environment::SESSION_IDLE_MINUTES,
                "soon",
            )]))
            .expect_err("not a number");
        assert!(
            error
                .to_string()
                .contains(environment::SESSION_IDLE_MINUTES),
            "{error}"
        );
    }

    #[test]
    fn a_lockout_setting_of_zero_is_refused_and_an_idle_timeout_of_zero_is_off() {
        for broken in [
            SecurityConfig {
                account_lockout_failures: 0,
                ..SecurityConfig::default()
            },
            SecurityConfig {
                account_lockout_window_minutes: 0,
                ..SecurityConfig::default()
            },
            SecurityConfig {
                account_lockout_minutes: 0,
                ..SecurityConfig::default()
            },
        ] {
            assert!(broken.validate().is_err(), "{broken:?}");
        }
        SecurityConfig {
            operator_session_idle_minutes: 0,
            session_idle_minutes: 0,
            ..SecurityConfig::default()
        }
        .validate()
        .expect("idle timeouts of 0 are off, which is allowed");
    }

    #[test]
    fn settings_past_the_limits_are_refused() {
        assert!(
            SecurityConfig {
                account_lockout_failures: MAXIMUM_LOCKOUT_FAILURES + 1,
                ..SecurityConfig::default()
            }
            .validate()
            .is_err()
        );
        assert!(
            SecurityConfig {
                session_idle_minutes: MAXIMUM_MINUTES + 1,
                ..SecurityConfig::default()
            }
            .validate()
            .is_err()
        );
        SecurityConfig {
            account_lockout_failures: MAXIMUM_LOCKOUT_FAILURES,
            account_lockout_minutes: MAXIMUM_MINUTES,
            ..SecurityConfig::default()
        }
        .validate()
        .expect("the limits themselves are allowed");
    }
}
