//! Sending each frozen call detail record to the receivers: the outbox and the worker.
//!
//! **What is sent.** One `POST` per record and receiver, `Content-Type: application/json`, the body the
//! record exactly as it is stored (`cdrs.record`, read once as text, so the bytes signed are the bytes sent;
//! the shape is [`crate::cdr::Cdr`]). Headers: `Authorization: Bearer <token>`, `X-Siphon-Event: cdr`, and
//! `X-Siphon-Timestamp` / `X-Siphon-Signature`, the signature being
//! [`crate::recording_delivery::sign`] over `timestamp + "." + body` exactly as for recorded calls.
//!
//! **When it is queued.** `enqueue` runs in the transaction that freezes the record
//! ([`crate::cdr_freeze`]), so a crash cannot freeze a record and lose its delivery. It writes one row for
//! each receiver there is at that moment: the operator's, which gets every organisation's records, and the
//! organisation's own, when it is set, enabled and the operator lets organisations set one. A receiver set
//! later does not send records that were frozen before (the operator can backfill with [`resend_from`]).
//! With no receiver nothing is queued.
//!
//! **How it is sent.** The worker, on every node, takes one due row at a time with `FOR UPDATE SKIP LOCKED`
//! and moves its `next_attempt_at` ahead by a lease, so a worker that dies mid-send leaves the row to be
//! taken up again. Only a 2xx is success. Anything else, a timeout included, is tried again after a doubling
//! wait; after [`Policy::most_attempts`] the row is `dead`. A receiver that is gone, or an address the
//! operator's private networks no longer allow, is `dead` at once with the reason. **A dead row is kept** so
//! an administrator can see why and send it again ([`resend`]).
//!
//! **At least once.** A crash after the receiver answered and before the row says so, or a resend, sends a
//! record twice. A receiver dedupes on the record's `cdr_id`, which is the same on every attempt.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::cdr::Cursor;
use crate::cdr_delivery::{self, Target};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::https::{self, HttpError, Limits, Request};
use crate::operators::SessionOperator;
use crate::outbox::{Wake, backoff};
use crate::recording_delivery::{self, Receiver};
use crate::recording_upload::{MAX_RESPONSE_BYTES, answer_text, truncated};
use crate::seal::MasterKey;
use crate::voice_bots::PrivateNetworks;
use crate::{TenantId, time};

/// How often the worker looks at the outbox when nothing wakes it: the backstop for a retry coming due and
/// for a row queued by another node.
const POLL_EVERY: Duration = Duration::from_secs(30);
/// The most rows one pass takes.
const PASS_LIMIT: usize = 200;
/// How long a delivered row is kept before the sweep removes it, as for recorded calls.
pub use crate::recording_upload::DELIVERED_KEPT_DAYS;
/// The most deliveries a list answers.
pub const MAX_LIST: i64 = 500;
/// The value of the `X-Siphon-Event` header.
pub const EVENT: &str = "cdr";

static DELIVERED: AtomicU64 = AtomicU64::new(0);
static DEAD: AtomicU64 = AtomicU64::new(0);
static RETRIED: AtomicU64 = AtomicU64::new(0);

/// What this process has done since it started, for `/metrics`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub delivered: u64,
    /// Rows given up, whether after the most attempts or found unsendable.
    pub dead: u64,
    /// Attempts that failed and were put back for another.
    pub retried: u64,
}

pub fn counters() -> Counters {
    Counters {
        delivered: DELIVERED.load(Ordering::Relaxed),
        dead: DEAD.load(Ordering::Relaxed),
        retried: RETRIED.load(Ordering::Relaxed),
    }
}

/// How the outbox is worked.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// How long after a first failed attempt the next one is made; it doubles with every attempt after, up to
    /// [`Policy::longest_wait`].
    pub first_retry: Duration,
    pub longest_wait: Duration,
    /// How many attempts a record gets before it is `dead`.
    pub most_attempts: i32,
    /// How long a row taken up is kept from every other worker.
    pub lease: Duration,
    /// How long one request may take in total.
    pub request_deadline: Duration,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            first_retry: Duration::from_secs(60),
            longest_wait: Duration::from_secs(3600),
            // 1 + 2 + 4 + 8 + 16 + 32 minutes and then an hour: about two hours of a receiver being down.
            most_attempts: 8,
            lease: Duration::from_secs(5 * 60),
            request_deadline: Duration::from_secs(30),
        }
    }
}

/// Where a record's delivery is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Due,
    Delivered,
    Dead,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Due => "due",
            Self::Delivered => "delivered",
            Self::Dead => "dead",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        [Self::Due, Self::Delivered, Self::Dead]
            .into_iter()
            .find(|state| state.as_str() == text)
            .ok_or_else(|| {
                Error::Invalid(format!(
                    "{text:?} is not a delivery state: use due, delivered or dead"
                ))
            })
    }
}

/// Queue the record frozen as `cdr_seq` of `tenant` for every receiver there is, in the transaction that
/// froze it. Answers how many rows were written: none when there is no receiver.
///
/// **Not recording delivery's "the organisation's receiver wins".** The operator's receiver (platform
/// mediation and billing) needs every organisation's records and an organisation's own (its CRM) needs its
/// own, so each receiver that exists gets a row.
pub(crate) async fn enqueue(
    client: &impl GenericClient,
    cdr_seq: i64,
    tenant: &TenantId,
) -> Result<u64> {
    Ok(client
        .execute(
            "INSERT INTO cdr_delivery_outbox (cdr_seq, tenant_id, receiver)
             SELECT $1::bigint, $2::text::uuid, 'deployment'
             WHERE EXISTS (SELECT 1 FROM deployment_cdr_delivery WHERE url IS NOT NULL)
             UNION ALL
             SELECT $1::bigint, $2::text::uuid, 'organisation'
             WHERE EXISTS (SELECT 1 FROM tenant_cdr_delivery own
                           JOIN deployment_cdr_delivery policy ON policy.singleton
                           WHERE own.tenant_id = $2::text::uuid AND own.enabled
                             AND policy.organisations_may_set_their_own)
             ON CONFLICT (cdr_seq, receiver) DO NOTHING",
            &[&cdr_seq, &tenant.as_str()],
        )
        .await?)
}

/// One record's delivery to one receiver, as a list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Delivery {
    /// The delivery's own id, which a resend names.
    pub id: i64,
    /// The record's id, which the receiver dedupes on.
    pub cdr_id: Option<String>,
    pub call_id: String,
    /// The organisation the record belongs to.
    pub organisation_id: String,
    pub receiver: Target,
    pub state: State,
    pub attempts: i32,
    /// When the next attempt is made, for a row that is `due`.
    pub next_attempt_at: jiff::Timestamp,
    /// Why the last attempt did not succeed.
    pub last_error: Option<String>,
    /// The status the receiver last answered, when it answered.
    pub last_status: Option<i32>,
    pub queued_at: jiff::Timestamp,
    pub delivered_at: Option<jiff::Timestamp>,
}

/// Whose deliveries a read or a resend covers.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    /// One organisation's own receiver's: it sees nothing of the operator's.
    Organisation(&'a TenantId),
    /// Every receiver's, optionally of one organisation: the operator's.
    Operator(Option<&'a TenantId>),
}

impl Scope<'_> {
    /// The organisation the scope is narrowed to, as text for a query, and whether only the organisation's
    /// own receiver counts.
    fn bounds(&self) -> (Option<String>, bool) {
        match self {
            Self::Organisation(tenant) => (Some(tenant.as_str().to_owned()), true),
            Self::Operator(tenant) => (tenant.map(|tenant| tenant.as_str().to_owned()), false),
        }
    }
}

/// What a list may be narrowed by.
#[derive(Debug, Clone, Copy, Default)]
pub struct Filter {
    pub state: Option<State>,
    /// Only rows with an id below this: the id of the last row of the previous page.
    pub before: Option<i64>,
    pub limit: i64,
}

/// The deliveries in `scope`, newest first.
pub async fn list(database: &Database, scope: Scope<'_>, filter: Filter) -> Result<Vec<Delivery>> {
    let (tenant, own_only) = scope.bounds();
    let state = filter.state.map(State::as_str);
    let limit = filter.limit.clamp(1, MAX_LIST);
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT o.id, c.record->>'cdr_id', c.call_id::text, o.tenant_id::text, o.receiver, o.state,
                    o.attempts, o.next_attempt_at, o.last_error, o.last_status, o.created_at,
                    o.delivered_at
             FROM cdr_delivery_outbox o
             JOIN cdrs c ON c.seq = o.cdr_seq
             WHERE ($1::text IS NULL OR o.tenant_id = $1::text::uuid)
               AND (NOT $2::boolean OR o.receiver = 'organisation')
               AND ($3::text IS NULL OR o.state = $3)
               AND ($4::bigint IS NULL OR o.id < $4)
             ORDER BY o.id DESC
             LIMIT $5",
            &[&tenant, &own_only, &state, &filter.before, &limit],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Delivery {
                id: row.get(0),
                cdr_id: row.get(1),
                call_id: row.get(2),
                organisation_id: row.get(3),
                receiver: Target::parse(row.get(4))?,
                state: State::parse(row.get(5))?,
                attempts: row.get(6),
                next_attempt_at: time::timestamp(row.get(7))?,
                last_error: row.get(8),
                last_status: row.get(9),
                queued_at: time::timestamp(row.get(10))?,
                delivered_at: row
                    .get::<_, Option<std::time::SystemTime>>(11)
                    .map(time::timestamp)
                    .transpose()?,
            })
        })
        .collect()
}

/// Send one delivery again: from the start, its attempts counted afresh. Allowed for a `dead` row and for a
/// `delivered` one (the receiver may have lost it); refused for one still queued. 404 for a row outside the
/// scope.
pub async fn resend(database: &Database, scope: Scope<'_>, id: i64) -> Result<()> {
    let (tenant, own_only) = scope.bounds();
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT state FROM cdr_delivery_outbox
             WHERE id = $1 AND ($2::text IS NULL OR tenant_id = $2::text::uuid)
               AND (NOT $3::boolean OR receiver = 'organisation')
             FOR UPDATE",
            &[&id, &tenant, &own_only],
        )
        .await?
        .ok_or(Error::NotFound("delivery"))?;
    if State::parse(row.get(0))? == State::Due {
        return Err(Error::Conflict(
            "this record is still queued and will be sent; there is nothing to resend yet"
                .to_owned(),
        ));
    }
    transaction
        .execute(
            "UPDATE cdr_delivery_outbox
             SET state = 'due', attempts = 0, next_attempt_at = now(), last_error = NULL,
                 last_status = NULL, delivered_at = NULL
             WHERE id = $1",
            &[&id],
        )
        .await?;
    transaction.commit().await?;
    Ok(())
}

/// Where a bulk resend starts.
#[derive(Debug, Clone, Copy)]
pub struct Start {
    /// After this record, as the cursor the read API gave out.
    pub cursor: Option<Cursor>,
    /// Records that ended at or after this time.
    pub since: Option<jiff::Timestamp>,
}

/// Queue every stored record from a point on for `receiver` again, for a receiver that was down or lost them:
/// a delivery that was `delivered` or `dead` goes back to `due`, one still `due` is left alone, and a record
/// that has no delivery for the receiver (frozen before it was set, or its finished row pruned) is queued.
/// An organisation's own receiver is queued only for organisations that have a usable one. Answers how many
/// deliveries were queued.
pub async fn resend_from(
    database: &Database,
    by: &SessionOperator,
    receiver: Target,
    from: Start,
) -> Result<u64> {
    if from.cursor.is_none() && from.since.is_none() {
        return Err(Error::Invalid(
            "say where to start: give a cursor from the records API, or since (a time), or both"
                .to_owned(),
        ));
    }
    let after_xid = from.cursor.as_ref().map(Cursor::xid_text);
    let after_seq = from.cursor.as_ref().map(Cursor::seq);
    let since = from.since.map(time::system_time);
    let usable = match receiver {
        Target::Deployment => {
            "EXISTS (SELECT 1 FROM deployment_cdr_delivery WHERE url IS NOT NULL)"
        }
        Target::Organisation => {
            "EXISTS (SELECT 1 FROM tenant_cdr_delivery own
                     JOIN deployment_cdr_delivery policy ON policy.singleton
                     WHERE own.tenant_id = c.tenant_id AND own.enabled
                       AND policy.organisations_may_set_their_own)"
        }
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let queued = transaction
        .execute(
            &format!(
                "INSERT INTO cdr_delivery_outbox AS o (cdr_seq, tenant_id, receiver)
                 SELECT c.seq, c.tenant_id, $1
                 FROM cdrs c
                 WHERE ($2::text IS NULL OR (c.xid, c.seq) > ($2::text::xid8, $3::bigint))
                   AND ($4::timestamptz IS NULL OR c.ended_at >= $4)
                   AND {usable}
                 ON CONFLICT (cdr_seq, receiver) DO UPDATE
                 SET state = 'due', attempts = 0, next_attempt_at = now(), last_error = NULL,
                     last_status = NULL, delivered_at = NULL
                 WHERE o.state <> 'due'"
            ),
            &[&receiver.as_str(), &after_xid, &after_seq, &since],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "cdr_delivery.resend_from",
        &format!("{} receiver, {queued} queued", receiver.as_str()),
    )
    .await?;
    transaction.commit().await?;
    Ok(queued)
}

/// What the outbox holds, for `/metrics`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// Deliveries waiting for a worker or for a retry.
    pub due: i64,
    /// Deliveries given up, kept for a resend.
    pub dead: i64,
    /// Deliveries answered 2xx and not yet pruned.
    pub delivered: i64,
}

pub async fn counts(database: &Database) -> Result<Counts> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT count(*) FILTER (WHERE state = 'due'),
                    count(*) FILTER (WHERE state = 'dead'),
                    count(*) FILTER (WHERE state = 'delivered')
             FROM cdr_delivery_outbox",
            &[],
        )
        .await?;
    Ok(Counts {
        due: row.get(0),
        dead: row.get(1),
        delivered: row.get(2),
    })
}

// ---------------------------------------------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------------------------------------------

/// The worker that sends what the outbox holds.
#[derive(Clone)]
pub struct Worker {
    database: Database,
    key: Option<Arc<MasterKey>>,
    private_networks: Arc<PrivateNetworks>,
    policy: Policy,
}

/// A delivery as a worker takes it up.
struct Taken {
    id: i64,
    cdr_seq: i64,
    tenant: TenantId,
    receiver: Target,
    attempts: i32,
}

/// How one attempt ended.
#[derive(Debug)]
enum Attempt {
    Delivered {
        status: u16,
    },
    /// May succeed next time: a refusal, a timeout, an unreachable receiver.
    Retry {
        reason: String,
        status: Option<u16>,
    },
    /// Cannot succeed until somebody changes something: kept as `dead` at once.
    Unsendable(String),
}

/// What one pass over the outbox did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pass {
    pub taken_up: usize,
    pub delivered: usize,
}

impl Worker {
    pub fn new(
        database: Database,
        key: Option<Arc<MasterKey>>,
        private_networks: Arc<PrivateNetworks>,
        policy: Policy,
    ) -> Self {
        Self {
            database,
            key,
            private_networks,
            policy,
        }
    }

    /// Work the outbox until the process ends: a pass now, then one whenever `wake` says a delivery was
    /// queued and at least every 30 seconds.
    pub async fn run(self, wake: Wake) {
        loop {
            if let Err(error) = self.send_due().await {
                tracing::warn!(%error, "the CDR delivery outbox could not be worked; trying again shortly");
            }
            tokio::select! {
                () = wake.woken() => {}
                () = tokio::time::sleep(POLL_EVERY) => {}
            }
        }
    }

    /// Take up every delivery that is due, one at a time, and send it.
    pub async fn send_due(&self) -> Result<Pass> {
        let mut pass = Pass::default();
        while pass.taken_up < PASS_LIMIT {
            let Some(taken) = self.take_next().await? else {
                break;
            };
            pass.taken_up += 1;
            let attempt = self.attempt(&taken).await;
            if matches!(attempt, Attempt::Delivered { .. }) {
                pass.delivered += 1;
            }
            self.finish(&taken, attempt).await?;
        }
        Ok(pass)
    }

    /// The next delivery due, taken from every other worker for the length of the lease.
    async fn take_next(&self) -> Result<Option<Taken>> {
        let connection = self.database.get().await?;
        let lease = self.policy.lease.as_secs_f64();
        let row = connection
            .query_opt(
                "UPDATE cdr_delivery_outbox
                 SET attempts = attempts + 1, next_attempt_at = now() + make_interval(secs => $1)
                 WHERE id = (
                     SELECT id FROM cdr_delivery_outbox
                     WHERE state = 'due' AND next_attempt_at <= now()
                     ORDER BY next_attempt_at, id
                     LIMIT 1
                     FOR UPDATE SKIP LOCKED
                 )
                 RETURNING id, cdr_seq, tenant_id::text, receiver, attempts",
                &[&lease],
            )
            .await?;
        row.map(|row| {
            Ok(Taken {
                id: row.get(0),
                cdr_seq: row.get(1),
                tenant: TenantId::new(row.get::<_, String>(2)),
                receiver: Target::parse(row.get(3))?,
                attempts: row.get(4),
            })
        })
        .transpose()
    }

    async fn finish(&self, taken: &Taken, attempt: Attempt) -> Result<()> {
        let connection = self.database.get().await?;
        match attempt {
            Attempt::Delivered { status } => {
                DELIVERED.fetch_add(1, Ordering::Relaxed);
                tracing::info!(
                    delivery = taken.id,
                    tenant = %taken.tenant.as_str(),
                    receiver = taken.receiver.as_str(),
                    attempts = taken.attempts,
                    status,
                    "a call detail record was delivered to the receiver"
                );
                connection
                    .execute(
                        "UPDATE cdr_delivery_outbox
                         SET state = 'delivered', delivered_at = now(), last_error = NULL,
                             last_status = $2
                         WHERE id = $1",
                        &[&taken.id, &i32::from(status)],
                    )
                    .await?;
            }
            Attempt::Retry { reason, status } if taken.attempts < self.policy.most_attempts => {
                RETRIED.fetch_add(1, Ordering::Relaxed);
                let wait = backoff(
                    self.policy.first_retry,
                    self.policy.longest_wait,
                    taken.attempts,
                );
                tracing::warn!(
                    delivery = taken.id,
                    tenant = %taken.tenant.as_str(),
                    receiver = taken.receiver.as_str(),
                    attempts = taken.attempts,
                    retry_in_secs = wait.as_secs(),
                    reason = %reason,
                    "a call detail record was not delivered; it will be tried again"
                );
                connection
                    .execute(
                        "UPDATE cdr_delivery_outbox
                         SET next_attempt_at = now() + make_interval(secs => $2),
                             last_error = $3, last_status = $4
                         WHERE id = $1",
                        &[
                            &taken.id,
                            &wait.as_secs_f64(),
                            &truncated(&reason),
                            &status.map(i32::from),
                        ],
                    )
                    .await?;
            }
            Attempt::Retry { reason, status } => {
                self.give_up(&connection, taken, &reason, status).await?;
            }
            Attempt::Unsendable(reason) => {
                self.give_up(&connection, taken, &reason, None).await?;
            }
        }
        Ok(())
    }

    async fn give_up(
        &self,
        connection: &crate::db::Connection,
        taken: &Taken,
        reason: &str,
        status: Option<u16>,
    ) -> Result<()> {
        DEAD.fetch_add(1, Ordering::Relaxed);
        tracing::error!(
            delivery = taken.id,
            tenant = %taken.tenant.as_str(),
            receiver = taken.receiver.as_str(),
            attempts = taken.attempts,
            reason = %reason,
            "a call detail record was not delivered and is given up; it is kept and can be sent again"
        );
        connection
            .execute(
                "UPDATE cdr_delivery_outbox
                 SET state = 'dead', last_error = $2, last_status = $3
                 WHERE id = $1",
                &[&taken.id, &truncated(reason), &status.map(i32::from)],
            )
            .await?;
        Ok(())
    }

    /// One attempt: read what is to be sent, send it, and say how it went.
    async fn attempt(&self, taken: &Taken) -> Attempt {
        let connection = match self.database.get().await {
            Ok(connection) => connection,
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the database could not be reached: {error}"),
                    status: None,
                };
            }
        };
        let receiver = match cdr_delivery::resolve(
            &*connection,
            self.key.as_deref(),
            &taken.tenant,
            taken.receiver,
        )
        .await
        {
            Ok(Some(receiver)) => receiver,
            Ok(None) => {
                return Attempt::Unsendable(format!(
                    "the {} receiver is not set any more, or may not be used, so there is nowhere to send it",
                    taken.receiver.as_str()
                ));
            }
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the receiver's settings could not be read: {error}"),
                    status: None,
                };
            }
        };
        // Checked again here, so narrowing the operator's private networks stops sends to a receiver that is
        // no longer on one rather than trusting what was true when the address was saved.
        if let Err(error) = cdr_delivery::check_url(&receiver.url, &self.private_networks) {
            return Attempt::Unsendable(error.to_string());
        }
        let body = match connection
            .query_opt(
                "SELECT record::text FROM cdrs WHERE seq = $1",
                &[&taken.cdr_seq],
            )
            .await
        {
            Ok(Some(row)) => row.get::<_, String>(0).into_bytes(),
            Ok(None) => return Attempt::Unsendable("the record is gone".to_owned()),
            Err(error) => {
                return Attempt::Retry {
                    reason: format!("the record could not be read: {error}"),
                    status: None,
                };
            }
        };
        drop(connection);
        match self.post(&receiver, body).await {
            Ok(response) if response.is_success() => Attempt::Delivered {
                status: response.status,
            },
            Ok(response) => Attempt::Retry {
                reason: format!(
                    "the receiver answered {}{}",
                    response.status,
                    answer_text(&response.body)
                ),
                status: Some(response.status),
            },
            Err(error) => Attempt::Retry {
                reason: error.to_string(),
                status: None,
            },
        }
    }

    /// Sign and send one body.
    async fn post(
        &self,
        receiver: &Receiver,
        body: Vec<u8>,
    ) -> std::result::Result<https::Response, HttpError> {
        let timestamp = jiff::Timestamp::now().as_second().to_string();
        let signature = recording_delivery::sign(receiver.signing_secret(), &timestamp, &body);
        let mut request = Request::post(&receiver.url, "application/json", body)?
            .secret_header("authorization", &format!("Bearer {}", receiver.token()))?
            .header("x-siphon-event", EVENT)?
            .header("x-siphon-timestamp", &timestamp)?
            .secret_header("x-siphon-signature", &signature)?;
        // The address passed `check_url`, which is where a plain-http receiver on a private network was
        // allowed; this says so to the client, which would otherwise refuse a credential there.
        if receiver.url.starts_with("http://") {
            request = request.on_a_private_network();
        }
        https::send(
            request,
            Limits {
                deadline: self.policy.request_deadline,
                max_response_bytes: MAX_RESPONSE_BYTES,
            },
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_is_named_by_the_words_the_api_uses() {
        for state in [State::Due, State::Delivered, State::Dead] {
            assert_eq!(State::parse(state.as_str()).ok(), Some(state));
        }
        for text in ["", "sent", "awaiting_recordings", "Due"] {
            assert!(State::parse(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn the_default_policy_gives_eight_attempts_over_about_two_hours() {
        let policy = Policy::default();
        assert_eq!(policy.most_attempts, 8);
        let waits: u64 = (1..policy.most_attempts)
            .map(|attempts| {
                backoff(policy.first_retry, policy.longest_wait, attempts).as_secs() / 60
            })
            .sum();
        // 1 + 2 + 4 + 8 + 16 + 32 + 60 minutes between the eight attempts.
        assert_eq!(waits, 123);
    }
}
