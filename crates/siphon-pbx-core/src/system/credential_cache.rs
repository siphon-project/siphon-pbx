//! Keeping this node's siphon-sip from authenticating a phone against a credential that has changed.
//!
//! siphon-sip caches each credential lookup for [`crate::siphon_sip`]'s cache length. A digest that fails
//! against a cached hash re-reads the view once, so a password that was reset works at once; but one that
//! *matches* is never re-read, so a deleted extension's password, or the one a phone had before a reset, goes
//! on authenticating until the entry runs out. Every write that changes what the view returns records which
//! credentials it changed ([`crate::credential_changes`]), and this module turns those records into
//! `POST /admin/auth/cache/invalidate` on this node's own siphon-sip.
//!
//! # Why every node reads the records, rather than the writer flushing
//!
//! Each node runs a siphon-sip of its own, with a cache of its own, whose admin API is on that node's
//! loopback. The node that took the write cannot reach the others'. So each node keeps its own place in the
//! sequence of changes and flushes what it has not flushed yet: at once when it made the change itself (a
//! nudge, [`CredentialCacheSync::changed`], raised by the route after the write commits) and within
//! [`SYNC_EVERY`] when another node did.
//!
//! # A flush that fails is retried, never dropped
//!
//! The node's place only moves once siphon-sip has answered every flush of a pass, so a flush that fails is
//! sent again on the next pass, with anything that changed meanwhile. A node that has never flushed (this
//! process just started) or that fell behind changes old enough to have been pruned drops siphon-sip's whole
//! cache, because it can no longer say what changed.
//!
//! # Arnacon app identities that were withdrawn end their sessions here too
//!
//! The same records name the app identities whose binding went ([`credential_changes`]), and a pass asks
//! this node's siphon-sip to end their app sessions (`POST /admin/app_clients/revoke`), after the
//! credentials. A siphon-sip with no app listener (404) holds none, which is not a failure.
//!
//! A node that cannot say what changed (it just started, or fell behind pruned changes) cannot name those
//! identities, and there is no "end every session" to fall back on. It does not need one: siphon-sip
//! rechecks an identity with siphon-pbx before every call it places, which refuses one no longer bound
//! and closes its channel, and no session outlives `max_session_ms` (12 hours as rendered). So what such a
//! node misses is bounded to a session that places no call, and lasts no longer than that.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use super::sip_admin::{CachedCredentials, SipAdmin, SipAdminError};
use crate::credential_changes::{self, Changed, Pending};
use crate::db::Database;
use crate::sip_credentials;

/// How often a node looks for credentials another node changed. It bounds how long a deleted extension's
/// old password can still authenticate through *another* node's siphon-sip (the node that took the write
/// flushes its own at once), and costs one indexed read of one row per node per interval.
pub const SYNC_EVERY: Duration = Duration::from_secs(5);

/// How long a recorded change is kept. A node that has not read the records for this long drops its
/// siphon-sip's whole cache instead of what changed, so this only has to outlast an ordinary outage.
pub const KEEP_CHANGES_FOR: Duration = Duration::from_secs(24 * 60 * 60);

/// How often a node prunes changes older than [`KEEP_CHANGES_FOR`].
const PRUNE_EVERY: Duration = Duration::from_secs(60 * 60);

/// How often a node deletes the device credentials that have expired. siphon-sip refuses one at its expiry
/// whatever this does, so this is how long a device whose credential expired can still be reached through the
/// binding it already holds.
pub const EXPIRE_EVERY: Duration = Duration::from_secs(30);

/// More distinct entries than this in one pass and the whole cache is dropped instead, so a bulk change
/// (an organisation's whole numbering plan) is one request rather than a burst of them.
const MOST_ENTRIES_PER_PASS: usize = 64;

/// A request, from whoever changed a credential on this node, that this node flush now.
#[derive(Debug, Default)]
pub struct CredentialCacheSync {
    wanted: Notify,
    /// How many nudges have been raised, which is what lets a test say a write asked for a flush.
    raised: AtomicU64,
}

impl CredentialCacheSync {
    /// Ask for a flush of whatever changed. Never blocks, never fails, never waits for siphon-sip: the
    /// change is already recorded in the database, and this only makes this node act on it sooner.
    pub fn changed(&self) {
        self.raised.fetch_add(1, Ordering::Relaxed);
        // A permit with nobody waiting is kept, so a nudge raised mid-pass is not lost.
        self.wanted.notify_one();
    }

    /// How many nudges have been raised since this started.
    pub fn raised(&self) -> u64 {
        self.raised.load(Ordering::Relaxed)
    }
}

/// How far this node has flushed: the newest generation its siphon-sip has dropped everything up to, or
/// `None` before its first flush.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flushed(pub Option<i64>);

/// What became of one pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pass {
    /// Nothing had changed.
    Current,
    /// siphon-sip dropped every entry these scopes name.
    Flushed(Vec<CachedCredentials>),
    /// Something could not be read or flushed; the place did not move and the next pass tries again.
    /// `through` is the generation the pass was flushing up to, when it got as far as reading it.
    Failed {
        reason: String,
        through: Option<i64>,
    },
}

/// What one pass asks siphon-sip to drop for `pending`: one request per changed user, one per changed
/// realm that takes the place of its users, or the whole cache when the node cannot say what changed or
/// when that would be more than 64 requests.
pub fn scopes(pending: &Pending) -> Vec<CachedCredentials> {
    if !pending.complete {
        return vec![CachedCredentials::Everything];
    }
    let realms: BTreeSet<&str> = pending
        .changes
        .iter()
        .filter(|changed| changed.username.is_none())
        .map(|changed| changed.realm.as_str())
        .collect();
    let mut scopes: BTreeSet<CachedCredentials> = BTreeSet::new();
    for Changed {
        realm, username, ..
    } in &pending.changes
    {
        match username {
            None => {
                scopes.insert(CachedCredentials::Realm(realm.clone()));
            }
            Some(_) if realms.contains(realm.as_str()) => {}
            Some(username) => {
                scopes.insert(CachedCredentials::User {
                    realm: realm.clone(),
                    username: username.clone(),
                });
            }
        }
    }
    if scopes.len() > MOST_ENTRIES_PER_PASS {
        return vec![CachedCredentials::Everything];
    }
    scopes.into_iter().collect()
}

/// One pass: read what changed since `flushed`, ask siphon-sip to drop it, and return how far this node
/// has now flushed. The place moves only when every request of the pass was answered.
pub async fn sync_once(database: &Database, admin: &SipAdmin, flushed: Flushed) -> (Flushed, Pass) {
    let pending = match credential_changes::since(database, flushed.0).await {
        Ok(pending) => pending,
        Err(error) => {
            return (
                flushed,
                Pass::Failed {
                    reason: format!("reading what changed: {error}"),
                    through: None,
                },
            );
        }
    };
    if pending.complete && pending.changes.is_empty() && pending.app_identities.is_empty() {
        // Generations with no change in them (a write for an organisation with no SIP domain) still move
        // the place, so the next pass does not read them again.
        let pass = if flushed.0 == Some(pending.generation) {
            Pass::Current
        } else {
            Pass::Flushed(Vec::new())
        };
        return (Flushed(Some(pending.generation)), pass);
    }
    let requested = scopes(&pending);
    let mut dropped = requested.clone();
    for scope in &requested {
        match admin.invalidate_credentials(scope).await {
            Ok(()) => {}
            // Nothing cached, so nothing stale, though it says this siphon-sip is not running the
            // configuration this siphon-pbx renders. What it holds in its registrar still goes below.
            Err(SipAdminError::NoCredentialCache { detail }) => {
                tracing::warn!(
                    %detail,
                    "siphon-sip caches no credentials, so there was nothing to drop; it is not running \
                     the configuration siphon-pbx renders, which caches them, until it is restarted"
                );
                dropped.clear();
                break;
            }
            Err(error) => {
                return (
                    flushed,
                    Pass::Failed {
                        reason: format!("dropping {scope:?}: {error}"),
                        through: Some(pending.generation),
                    },
                );
            }
        }
    }
    // After the flush, so the phone cannot register again on a hash cached from before: an extension
    // whose registration was switched off loses the bindings this siphon-sip holds for it. A node that
    // could not say what changed (never flushed, or behind pruned changes) cannot name those, and does not
    // guess: what it holds lapses with its expiry, and nothing is rung for the extension meanwhile.
    for (realm, username) in withdrawn(&pending) {
        match admin.drop_extension_bindings(&username, &realm).await {
            Ok(_) => {}
            Err(error) => {
                return (
                    flushed,
                    Pass::Failed {
                        reason: format!("dropping the bindings of {username}@{realm}: {error}"),
                        through: Some(pending.generation),
                    },
                );
            }
        }
    }
    // A SIP domain no organisation holds any more takes every binding under it, for the same reason.
    for realm in withdrawn_realms(&pending) {
        match admin.drop_realm_bindings(&realm).await {
            Ok(_) => {}
            Err(error) => {
                return (
                    flushed,
                    Pass::Failed {
                        reason: format!("dropping the bindings under {realm}: {error}"),
                        through: Some(pending.generation),
                    },
                );
            }
        }
    }
    // A device credential that was revoked or expired takes the bindings it registered with it, whatever
    // address of record they are under, and leaves the extension's other devices' alone. After the flush, for
    // the reason above. Nothing bound is a 404 from siphon-sip, which the client reads as success.
    for (realm, username) in withdrawn_credentials(&pending) {
        match admin.drop_credential_bindings(&username, &realm).await {
            Ok(_) => {}
            Err(error) => {
                return (
                    flushed,
                    Pass::Failed {
                        reason: format!(
                            "removing the bindings the credential {username} registered in {realm}: {error}"
                        ),
                        through: Some(pending.generation),
                    },
                );
            }
        }
    }
    // Last, so a failure above retries them with the rest. Each is idempotent: ending the sessions of an
    // identity that has none is `{closed: 0}`.
    for identity in withdrawn_app_identities(&pending) {
        match admin.revoke_app_client(identity).await {
            Ok(closed) => {
                tracing::info!(%identity, closed, "ended the app sessions of a withdrawn Arnacon identity");
            }
            Err(SipAdminError::NoAppListener { detail }) => {
                tracing::debug!(%identity, %detail, "no app listener here, so no app session of a withdrawn identity to end");
            }
            Err(error) => {
                return (
                    flushed,
                    Pass::Failed {
                        reason: format!("ending the app sessions of {identity}: {error}"),
                        through: Some(pending.generation),
                    },
                );
            }
        }
    }
    (Flushed(Some(pending.generation)), Pass::Flushed(dropped))
}

/// The app identities withdrawn in `pending`, whose sessions every node ends on its own siphon-sip. Empty for
/// a pass that cannot say what changed: see the module documentation for what bounds that.
pub fn withdrawn_app_identities(pending: &Pending) -> &[String] {
    if !pending.complete {
        return &[];
    }
    &pending.app_identities
}

/// The extensions whose registration was switched off in `pending`, by realm and number: the ones whose
/// bindings every node removes from its own siphon-sip. Empty for a pass that cannot say what changed.
pub fn withdrawn(pending: &Pending) -> BTreeSet<(String, String)> {
    if !pending.complete {
        return BTreeSet::new();
    }
    pending
        .changes
        .iter()
        .filter(|changed| changed.drops_registration)
        .filter_map(|changed| Some((changed.realm.clone(), changed.username.clone()?)))
        .collect()
}

/// The SIP domains no organisation holds any more in `pending`: every binding under each is removed from
/// every node's siphon-sip. Empty for a pass that cannot say what changed, as [`withdrawn`] is.
pub fn withdrawn_realms(pending: &Pending) -> BTreeSet<String> {
    if !pending.complete {
        return BTreeSet::new();
    }
    pending
        .changes
        .iter()
        .filter(|changed| changed.drops_registration && changed.username.is_none())
        .map(|changed| changed.realm.clone())
        .collect()
}

/// The device credentials revoked or expired in `pending`, by realm and digest username: the ones whose
/// bindings every node removes from its own siphon-sip. Empty for a pass that cannot say what changed, as
/// [`withdrawn`] is.
pub fn withdrawn_credentials(pending: &Pending) -> BTreeSet<(String, String)> {
    if !pending.complete {
        return BTreeSet::new();
    }
    pending
        .changes
        .iter()
        .filter(|changed| changed.drops_credential_bindings)
        .filter_map(|changed| Some((changed.realm.clone(), changed.username.clone()?)))
        .collect()
}

/// Flush this node's siphon-sip of every credential that changes, for as long as this runs: whenever this
/// node changed one, and every [`SYNC_EVERY`] for those another node changed. Every [`EXPIRE_EVERY`] it also
/// deletes the device credentials that have expired ([`sip_credentials::expire_devices`]), which is a change
/// like any other and so reaches every node through the same records.
///
/// Never returns, and nothing here is fatal: a failed pass is said and tried again.
pub async fn keep_flushed(
    database: Database,
    admin: Arc<SipAdmin>,
    sync: Arc<CredentialCacheSync>,
) {
    let mut flushed = Flushed::default();
    // A failure is said once for each change it leaves unflushed, and again when it is over: a siphon-sip
    // that is down is retried every few seconds, and an error per attempt would bury what it says.
    let mut failing = false;
    let mut reported: Option<Option<i64>> = None;
    let mut pruned_at: Option<Instant> = None;
    let mut expired_at: Option<Instant> = None;
    loop {
        // Before the pass, so what it deletes is flushed and its bindings removed in this very pass.
        if expired_at.is_none_or(|at| at.elapsed() >= EXPIRE_EVERY) {
            expired_at = Some(Instant::now());
            match sip_credentials::expire_devices(&database).await {
                Ok(0) => {}
                Ok(expired) => tracing::info!(expired, "removed device credentials that expired"),
                Err(error) => tracing::error!(
                    %error,
                    "could not remove the device credentials that expired; siphon-sip refuses them \
                     already, and this is tried again"
                ),
            }
        }
        let (now_flushed, pass) = sync_once(&database, &admin, flushed).await;
        match pass {
            Pass::Current => {}
            Pass::Flushed(scopes) => {
                if failing {
                    tracing::info!("siphon-sip's credential cache can be flushed again");
                    failing = false;
                    reported = None;
                }
                if !scopes.is_empty() {
                    tracing::info!(
                        generation = now_flushed.0,
                        dropped = ?scopes,
                        "siphon-sip dropped the cached credentials that changed"
                    );
                }
            }
            Pass::Failed { reason, through } => {
                failing = true;
                if reported != Some(through) {
                    reported = Some(through);
                    if flushed.0.is_none() {
                        // The first flush after this process started is a precaution (it cannot know what
                        // changed while it was not running), and siphon-sip coming up a moment after
                        // siphon-pbx is ordinary.
                        tracing::warn!(
                            %reason,
                            "could not drop siphon-sip's cached credentials yet; trying again"
                        );
                    } else {
                        tracing::error!(
                            %reason,
                            flushed_through = flushed.0,
                            changed_through = through,
                            "siphon-sip may still hold cached credentials that changed, and could not be \
                             asked to drop them; until it is, a deleted or replaced password can still \
                             register through it. Trying again every few seconds"
                        );
                    }
                }
            }
        }
        flushed = now_flushed;
        if pruned_at.is_none_or(|at| at.elapsed() >= PRUNE_EVERY) {
            match credential_changes::prune(&database, KEEP_CHANGES_FOR).await {
                Ok(deleted) => {
                    tracing::debug!(deleted, "pruned old credential changes");
                    pruned_at = Some(Instant::now());
                }
                Err(error) => tracing::warn!(%error, "could not prune old credential changes"),
            }
        }
        // A nudge raised during the pass was kept, so this returns at once for it.
        let _ = tokio::time::timeout(SYNC_EVERY, sync.wanted.notified()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(realm: &str, username: &str) -> Changed {
        Changed {
            realm: realm.to_owned(),
            username: Some(username.to_owned()),
            drops_registration: false,
            drops_credential_bindings: false,
        }
    }

    fn realm(realm: &str) -> Changed {
        Changed {
            realm: realm.to_owned(),
            username: None,
            drops_registration: false,
            drops_credential_bindings: false,
        }
    }

    fn pending(complete: bool, changes: Vec<Changed>) -> Pending {
        Pending {
            generation: 9,
            complete,
            changes,
            app_identities: Vec::new(),
        }
    }

    #[test]
    fn only_a_node_that_can_say_what_changed_names_app_identities_to_revoke() {
        let mut with = pending(true, Vec::new());
        with.app_identities = vec!["alice.example.global".to_owned(), "15550100".to_owned()];
        assert_eq!(
            withdrawn_app_identities(&with),
            ["alice.example.global".to_owned(), "15550100".to_owned()]
        );
        // A node that cannot say what changed names none: it does not guess, and siphon-sip's per-call
        // recheck and session cap bound what it misses.
        with.complete = false;
        assert!(withdrawn_app_identities(&with).is_empty());
    }

    #[test]
    fn a_node_that_cannot_say_what_changed_drops_everything() {
        assert_eq!(
            scopes(&pending(false, vec![user("a.test", "201")])),
            vec![CachedCredentials::Everything]
        );
        // The positive control: the same change, complete, drops one user and nothing else.
        assert_eq!(
            scopes(&pending(true, vec![user("a.test", "201")])),
            vec![CachedCredentials::User {
                realm: "a.test".to_owned(),
                username: "201".to_owned()
            }]
        );
    }

    #[test]
    fn a_changed_realm_takes_the_place_of_its_users_and_no_other_realms() {
        let flushed = scopes(&pending(
            true,
            vec![
                user("a.test", "201"),
                realm("a.test"),
                user("b.test", "201"),
                user("b.test", "201"),
            ],
        ));
        assert_eq!(
            flushed,
            vec![
                CachedCredentials::Realm("a.test".to_owned()),
                CachedCredentials::User {
                    realm: "b.test".to_owned(),
                    username: "201".to_owned()
                },
            ]
        );
    }

    #[test]
    fn a_bulk_change_is_one_request_for_the_whole_cache() {
        let many: Vec<Changed> = (0..=MOST_ENTRIES_PER_PASS)
            .map(|number| user("a.test", &number.to_string()))
            .collect();
        assert_eq!(
            scopes(&pending(true, many.clone())),
            vec![CachedCredentials::Everything]
        );
        // One fewer is still sent user by user.
        assert_eq!(
            scopes(&pending(true, many[1..].to_vec())).len(),
            MOST_ENTRIES_PER_PASS
        );
    }

    #[test]
    fn only_a_switched_off_registration_names_bindings_to_drop() {
        let mut off = user("a.test", "201");
        off.drops_registration = true;
        let changes = vec![off, user("a.test", "202"), realm("b.test")];
        assert_eq!(
            withdrawn(&pending(true, changes.clone())),
            BTreeSet::from([("a.test".to_owned(), "201".to_owned())])
        );
        // A node that cannot say what changed names none, which is what it does not guess.
        assert!(withdrawn(&pending(false, changes)).is_empty());
    }

    #[test]
    fn only_a_withdrawn_realm_names_every_binding_under_it_to_drop() {
        let mut gone = realm("old.test");
        gone.drops_registration = true;
        // A user whose registration was switched off drops by address of record, the other set; a realm
        // that is only flushed (its credentials cached) drops nothing.
        let mut off = user("a.test", "201");
        off.drops_registration = true;
        let changes = vec![gone, off, realm("new.test"), user("a.test", "202")];
        assert_eq!(
            withdrawn_realms(&pending(true, changes.clone())),
            BTreeSet::from(["old.test".to_owned()])
        );
        assert_eq!(
            withdrawn(&pending(true, changes.clone())),
            BTreeSet::from([("a.test".to_owned(), "201".to_owned())])
        );
        // A node that cannot say what changed names none, as for the other sets.
        assert!(withdrawn_realms(&pending(false, changes)).is_empty());
    }

    #[test]
    fn only_a_gone_device_credential_names_bindings_to_remove_by_credential() {
        let mut gone = user("a.test", "201-k3x9qa");
        gone.drops_credential_bindings = true;
        // A switched-off registration drops bindings by address of record, which is the other set.
        let mut off = user("a.test", "202");
        off.drops_registration = true;
        let changes = vec![gone, user("a.test", "201-m4z2bb"), off, realm("b.test")];
        assert_eq!(
            withdrawn_credentials(&pending(true, changes.clone())),
            BTreeSet::from([("a.test".to_owned(), "201-k3x9qa".to_owned())])
        );
        assert_eq!(
            withdrawn(&pending(true, changes.clone())),
            BTreeSet::from([("a.test".to_owned(), "202".to_owned())])
        );
        // A node that cannot say what changed names none, as for the other set.
        assert!(withdrawn_credentials(&pending(false, changes)).is_empty());
    }

    #[test]
    fn a_device_credential_is_flushed_by_its_own_username_and_not_its_extensions() {
        let mut gone = user("a.test", "201-k3x9qa");
        gone.drops_credential_bindings = true;
        assert_eq!(
            scopes(&pending(true, vec![gone])),
            vec![CachedCredentials::User {
                realm: "a.test".to_owned(),
                username: "201-k3x9qa".to_owned()
            }]
        );
    }

    #[tokio::test]
    async fn a_nudge_raised_before_anyone_waits_is_kept_rather_than_missed() {
        let sync = CredentialCacheSync::default();
        sync.changed();
        assert_eq!(sync.raised(), 1);
        tokio::time::timeout(Duration::from_secs(5), sync.wanted.notified())
            .await
            .expect("a nudge raised before the wait is still delivered");
    }
}
