//! Locking an account's password sign-in after repeated wrong passwords, across every address and every node.
//!
//! The per-address throttle in the API is in memory and counts one address; a guesser spreading wrong
//! passwords over many addresses, or over several nodes, is never slowed by it. This counts them against the
//! *account*, in the database, so it holds whoever sends them and wherever they land.
//!
//! **What is counted and what is locked.** Wrong passwords for one account (an organisation's user by their
//! organisation and address, an operator by their address) within a window. At the limit, password sign-in
//! for that account is refused for a while ([`Error::AccountLocked`]). Passkey and identity provider
//! sign-in are not password sign-in and keep working, so a deliberate lockout costs its victim little. The
//! second factor's codes keep their own lock ([`crate::second_factor`]).
//!
//! **No oracle.** The account is identified by a keyed hash of its normalised address, so an address that is
//! no account is counted, and locked, exactly as one that is: the locked reply says nothing about which
//! accounts exist, and no address is stored in clear. The lock is checked *before* the password is, so the
//! reply is the same whether the password sent was right or wrong.
//!
//! **Logic and storage.** [`decide`] is the whole of the logic, pure and on the clock it is given; the SQL
//! only keeps its state. The deployment's settings are read from the policy row
//! ([`crate::security_policy`]).

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use ring::hmac;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, time};

/// What an account's wrong passwords have come to, as stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct State {
    /// Wrong passwords in the current window.
    pub failures: u32,
    /// When the current window began; `None` when there is none.
    pub window_started_at: Option<Timestamp>,
    /// Until when password sign-in is locked; `None`, or in the past, when it is not.
    pub locked_until: Option<Timestamp>,
}

/// The deployment's lockout settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Wrong passwords within the window that lock the account.
    pub failures: u32,
    /// How long wrong passwords are counted for, from the first of them.
    pub window: SignedDuration,
    /// How long the lock lasts.
    pub lock: SignedDuration,
}

/// What happened that the state has to take account of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A sign-in is about to check the password.
    Check,
    /// The password was wrong.
    WrongPassword,
    /// The password was right.
    RightPassword,
}

/// What [`decide`] says to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Go on and check the password.
    Allowed,
    /// The account is locked until then; the password is not looked at.
    Locked { until: Timestamp },
    /// This wrong password reached the limit: the account is locked until then.
    NewlyLocked { until: Timestamp },
    /// The password was right and the count is cleared.
    Cleared,
}

/// The new state and what to do, for `event` at `now`. Pure: it reads no clock and touches no storage.
///
/// - A lock in force ([`State::locked_until`] after `now`) answers [`Outcome::Locked`] to everything and
///   changes nothing: not even a right password lifts it, and a wrong one is not counted on top.
/// - A wrong password outside a window (none yet, or the last one ended) starts a window at `now` with one
///   failure; inside one it adds to it. Reaching the limit locks for the policy's lock time and starts the
///   count again, so a lock that ends gives a full allowance, not one wrong password to lock again.
/// - A right password, with no lock in force, clears the count.
pub fn decide(state: State, event: Event, now: Timestamp, policy: &Policy) -> (State, Outcome) {
    if let Some(until) = state.locked_until
        && until > now
    {
        return (state, Outcome::Locked { until });
    }
    match event {
        Event::Check => (state, Outcome::Allowed),
        Event::RightPassword => (State::default(), Outcome::Cleared),
        Event::WrongPassword => {
            let in_window = state
                .window_started_at
                .and_then(|started| started.checked_add(policy.window).ok())
                .is_some_and(|ends| ends > now);
            let (failures, started) = match (in_window, state.window_started_at) {
                (true, Some(started)) => (state.failures.saturating_add(1), started),
                _ => (1, now),
            };
            if failures >= policy.failures {
                // Saturating at the end of time is a lock that never ends, which a setting this large
                // would not reach (the limit on the minutes keeps it a year at most).
                let until = now.checked_add(policy.lock).unwrap_or(Timestamp::MAX);
                (
                    State {
                        failures: 0,
                        window_started_at: None,
                        locked_until: Some(until),
                    },
                    Outcome::NewlyLocked { until },
                )
            } else {
                (
                    State {
                        failures,
                        window_started_at: Some(started),
                        locked_until: None,
                    },
                    Outcome::Allowed,
                )
            }
        }
    }
}

/// The account a password is being tried against, which is all the lockout needs to find its count.
#[derive(Debug, Clone, Copy)]
pub enum Account<'a> {
    /// A user of `tenant`, by the address sent.
    User {
        tenant: &'a TenantId,
        email: &'a str,
    },
    /// An operator, by the address sent.
    Operator { email: &'a str },
}

impl Account<'_> {
    fn kind(self) -> &'static str {
        match self {
            Self::User { .. } => "user",
            Self::Operator { .. } => "operator",
        }
    }

    /// The bytes the keyed hash is taken of: the kind, the organisation for a user, and the address as
    /// signing in compares it (trimmed, case folded). Fields are separated by a byte no address holds.
    fn identity(self) -> Vec<u8> {
        let (tenant, email) = match self {
            Self::User { tenant, email } => (tenant.as_str(), email),
            Self::Operator { email } => ("", email),
        };
        let mut identity = Vec::new();
        identity.extend_from_slice(self.kind().as_bytes());
        identity.push(0);
        identity.extend_from_slice(tenant.as_bytes());
        identity.push(0);
        identity.extend_from_slice(email.trim().to_lowercase().as_bytes());
        identity
    }
}

/// A sign-in that has passed the lock: what the lockout needs to count its outcome. Made by [`guard`].
#[derive(Debug)]
pub(crate) struct Guard {
    kind: &'static str,
    subject: Vec<u8>,
    policy: Policy,
}

/// Check that `account` is not locked at `now`, before its password is looked at.
///
/// # Errors
/// [`Error::AccountLocked`] when it is, with how long until it is not.
pub(crate) async fn guard(
    client: &impl GenericClient,
    account: Account<'_>,
    now: Timestamp,
) -> Result<Guard> {
    let row = client
        .query_one(
            "SELECT lockout_failures, lockout_window_minutes, lockout_minutes, subject_key
             FROM deployment_security_policy",
            &[],
        )
        .await?;
    let minutes = |index: usize| SignedDuration::from_mins(i64::from(row.get::<_, i32>(index)));
    let policy = Policy {
        failures: u32::try_from(row.get::<_, i32>(0)).map_err(|_| Error::Corrupt {
            what: "lockout policy",
            reason: "a negative number of wrong passwords".to_owned(),
        })?,
        window: minutes(1),
        lock: minutes(2),
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, row.get::<_, Vec<u8>>(3).as_slice());
    let subject = hmac::sign(&key, &account.identity()).as_ref().to_vec();
    let guard = Guard {
        kind: account.kind(),
        subject,
        policy,
    };
    let state = guard.read(client, false).await?;
    match decide(state, Event::Check, now, &guard.policy).1 {
        Outcome::Locked { until } => Err(Error::AccountLocked {
            retry_after: retry_after(now, until),
        }),
        _ => Ok(guard),
    }
}

/// How long from `now` until `until`, at least a second.
fn retry_after(now: Timestamp, until: Timestamp) -> Duration {
    let remaining = Duration::try_from(until.duration_since(now)).unwrap_or(Duration::ZERO);
    remaining.max(Duration::from_secs(1))
}

impl Guard {
    /// The stored state of the account, if there is one; with `lock`, the row is locked for the
    /// transaction it is read in, so concurrent wrong passwords are counted one after the other.
    async fn read(&self, client: &impl GenericClient, lock: bool) -> Result<State> {
        let query = if lock {
            "SELECT failures, window_started_at, locked_until FROM password_failures
             WHERE kind = $1 AND subject = $2 FOR UPDATE"
        } else {
            "SELECT failures, window_started_at, locked_until FROM password_failures
             WHERE kind = $1 AND subject = $2"
        };
        let Some(row) = client
            .query_opt(query, &[&self.kind, &self.subject])
            .await?
        else {
            return Ok(State::default());
        };
        let instant = |value: Option<std::time::SystemTime>| value.map(time::timestamp).transpose();
        Ok(State {
            failures: u32::try_from(row.get::<_, i32>(0)).unwrap_or(0),
            window_started_at: instant(row.get(1))?,
            locked_until: instant(row.get(2))?,
        })
    }

    /// Count a wrong password at `now`, and lock the account when it is the one that reaches the limit.
    /// `known` is the account when it exists, for the audit entry: an address that is no account has
    /// none, and is only logged.
    pub(crate) async fn wrong_password(
        &self,
        database: &Database,
        known: Option<Actor<'_>>,
        now: Timestamp,
    ) -> Result<()> {
        let mut connection = database.get().await?;
        let transaction = connection.transaction().await?;
        transaction
            .execute(
                "INSERT INTO password_failures (kind, subject) VALUES ($1, $2)
                 ON CONFLICT DO NOTHING",
                &[&self.kind, &self.subject],
            )
            .await?;
        let state = self.read(&transaction, true).await?;
        let (next, outcome) = decide(state, Event::WrongPassword, now, &self.policy);
        transaction
            .execute(
                "UPDATE password_failures
                 SET failures = $3, window_started_at = $4, locked_until = $5
                 WHERE kind = $1 AND subject = $2",
                &[
                    &self.kind,
                    &self.subject,
                    &i32::try_from(next.failures).unwrap_or(i32::MAX),
                    &next.window_started_at.map(time::system_time),
                    &next.locked_until.map(time::system_time),
                ],
            )
            .await?;
        // Rows that no longer count for anything (no lock in force, no window running) are dropped as new
        // ones are written, so the table holds what is happening now and nothing else.
        let expired = now
            .checked_sub(self.policy.window)
            .unwrap_or(Timestamp::MIN);
        transaction
            .execute(
                "DELETE FROM password_failures
                 WHERE (locked_until IS NULL OR locked_until <= $1)
                   AND (window_started_at IS NULL OR window_started_at <= $2)",
                &[&time::system_time(now), &time::system_time(expired)],
            )
            .await?;
        if let Outcome::NewlyLocked { until } = outcome {
            tracing::warn!(
                kind = self.kind,
                known_account = known.is_some(),
                account = known.map(|actor| actor.id()),
                %until,
                "an account was locked after repeated wrong passwords: password sign-in is refused for it until then"
            );
            if let Some(actor) = known {
                audit::record(
                    &transaction,
                    actor.organisation(),
                    actor,
                    "account.locked",
                    actor.email(),
                )
                .await?;
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    /// The password was right: clear the account's count.
    pub(crate) async fn right_password(&self, client: &impl GenericClient) -> Result<()> {
        client
            .execute(
                "DELETE FROM password_failures WHERE kind = $1 AND subject = $2",
                &[&self.kind, &self.subject],
            )
            .await?;
        Ok(())
    }
}

/// Lift the lock and clear the count of `account`, in `client`'s transaction: what a reset of its password
/// does, since whoever could run that could change the password anyway.
pub(crate) async fn clear(client: &impl GenericClient, account: Account<'_>) -> Result<()> {
    let key: Vec<u8> = client
        .query_one("SELECT subject_key FROM deployment_security_policy", &[])
        .await?
        .get(0);
    let key = hmac::Key::new(hmac::HMAC_SHA256, &key);
    let subject = hmac::sign(&key, &account.identity()).as_ref().to_vec();
    client
        .execute(
            "DELETE FROM password_failures WHERE kind = $1 AND subject = $2",
            &[&account.kind(), &subject],
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: Policy = Policy {
        failures: 3,
        window: SignedDuration::from_mins(15),
        lock: SignedDuration::from_mins(10),
    };

    fn at(minutes: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + minutes * 60).expect("timestamp")
    }

    /// Feed `events` (each at its minute) through [`decide`] and return the final state and every outcome.
    fn run(events: &[(Event, i64)]) -> (State, Vec<Outcome>) {
        let mut state = State::default();
        let mut outcomes = Vec::new();
        for &(event, minute) in events {
            let (next, outcome) = decide(state, event, at(minute), &POLICY);
            state = next;
            outcomes.push(outcome);
        }
        (state, outcomes)
    }

    #[test]
    fn wrong_passwords_under_the_limit_are_counted_and_allowed() {
        let (state, outcomes) = run(&[(Event::WrongPassword, 0), (Event::WrongPassword, 1)]);
        assert_eq!(outcomes, [Outcome::Allowed, Outcome::Allowed]);
        assert_eq!(state.failures, 2);
        assert_eq!(state.window_started_at, Some(at(0)));
        assert_eq!(state.locked_until, None);
    }

    #[test]
    fn the_wrong_password_that_reaches_the_limit_locks_and_starts_the_count_again() {
        let (state, outcomes) = run(&[
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 1),
            (Event::WrongPassword, 2),
        ]);
        assert_eq!(outcomes[2], Outcome::NewlyLocked { until: at(12) });
        assert_eq!(state.locked_until, Some(at(12)));
        assert_eq!(state.failures, 0);
        assert_eq!(state.window_started_at, None);
    }

    #[test]
    fn a_lock_in_force_refuses_a_check_a_right_password_and_a_wrong_one_alike() {
        let locked = [
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 0),
        ];
        for event in [Event::Check, Event::RightPassword, Event::WrongPassword] {
            let mut sequence = locked.to_vec();
            sequence.push((event, 5));
            let (state, outcomes) = run(&sequence);
            assert_eq!(
                outcomes[3],
                Outcome::Locked { until: at(10) },
                "{event:?} while locked"
            );
            assert_eq!(
                state.locked_until,
                Some(at(10)),
                "{event:?} changes nothing"
            );
        }
    }

    #[test]
    fn a_check_before_the_lock_was_set_is_allowed_which_is_the_positive_control() {
        let (_, outcomes) = run(&[
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 1),
            (Event::Check, 2),
            (Event::RightPassword, 2),
        ]);
        assert_eq!(outcomes[2], Outcome::Allowed);
        assert_eq!(outcomes[3], Outcome::Cleared);
    }

    #[test]
    fn the_lock_ends_at_its_time_and_gives_a_full_allowance_again() {
        let (state, outcomes) = run(&[
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 0),
            (Event::Check, 9),
            (Event::Check, 10),
            (Event::WrongPassword, 10),
        ]);
        assert_eq!(outcomes[3], Outcome::Locked { until: at(10) });
        assert_eq!(outcomes[4], Outcome::Allowed, "at the end time it is over");
        assert_eq!(
            outcomes[5],
            Outcome::Allowed,
            "one wrong does not lock again"
        );
        assert_eq!(state.failures, 1);
        assert_eq!(state.locked_until, None);
    }

    #[test]
    fn a_wrong_password_after_the_window_ended_starts_a_new_window() {
        let (state, outcomes) = run(&[
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 1),
            (Event::WrongPassword, 15),
            (Event::WrongPassword, 16),
        ]);
        assert!(
            outcomes.iter().all(|outcome| *outcome == Outcome::Allowed),
            "two, then the window ended, then two more: never three in a window: {outcomes:?}"
        );
        assert_eq!(state.failures, 2);
        assert_eq!(state.window_started_at, Some(at(15)));
    }

    #[test]
    fn the_window_is_counted_from_its_first_wrong_password_not_the_latest() {
        let (_, outcomes) = run(&[
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 14),
            (Event::WrongPassword, 14),
        ]);
        assert_eq!(
            outcomes[2],
            Outcome::NewlyLocked { until: at(24) },
            "three inside the 15 minutes from the first"
        );
    }

    #[test]
    fn a_right_password_clears_the_count_so_the_next_wrong_ones_start_over() {
        let (state, outcomes) = run(&[
            (Event::WrongPassword, 0),
            (Event::WrongPassword, 1),
            (Event::RightPassword, 2),
            (Event::WrongPassword, 3),
            (Event::WrongPassword, 4),
        ]);
        assert_eq!(outcomes[2], Outcome::Cleared);
        assert!(
            outcomes.iter().all(|outcome| !matches!(
                outcome,
                Outcome::Locked { .. } | Outcome::NewlyLocked { .. }
            )),
            "{outcomes:?}"
        );
        assert_eq!(state.failures, 2);
    }

    #[test]
    fn a_limit_of_one_locks_on_the_first_wrong_password() {
        let policy = Policy {
            failures: 1,
            ..POLICY
        };
        let (_, outcome) = decide(State::default(), Event::WrongPassword, at(0), &policy);
        assert_eq!(outcome, Outcome::NewlyLocked { until: at(10) });
    }

    #[test]
    fn the_subject_is_by_kind_organisation_and_folded_address() {
        let tenant = TenantId::new("00000000-0000-4000-8000-000000000001".to_owned());
        let other = TenantId::new("00000000-0000-4000-8000-000000000002".to_owned());
        let user = |tenant: &TenantId, email: &str| Account::User { tenant, email }.identity();
        assert_eq!(
            user(&tenant, " Ann@Example.com "),
            user(&tenant, "ann@example.com"),
            "case and surrounding space do not make another account"
        );
        assert_ne!(
            user(&tenant, "ann@example.com"),
            user(&other, "ann@example.com")
        );
        assert_ne!(
            user(&tenant, "ann@example.com"),
            Account::Operator {
                email: "ann@example.com"
            }
            .identity()
        );
    }

    #[test]
    fn retry_after_rounds_up_and_is_never_less_than_a_second() {
        assert_eq!(retry_after(at(0), at(1)), Duration::from_secs(60));
        assert_eq!(retry_after(at(1), at(0)), Duration::from_secs(1));
    }
}
