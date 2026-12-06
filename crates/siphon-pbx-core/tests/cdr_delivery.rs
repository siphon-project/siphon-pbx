//! Delivering call detail records against a real Postgres and a fake receiver on loopback: which receivers a
//! frozen record is queued for, the worker's attempts, backoff and dead letters, the signature over the exact
//! bytes sent, resending, a bulk resend after an outage, the scopes of a list, and the outbox's retention.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::calls::{self, CallDetails, CallRecord, EndedBy};
use siphon_pbx_core::cdr::{self, Cursor};
use siphon_pbx_core::cdr_delivery::{self, Target};
use siphon_pbx_core::cdr_freeze;
use siphon_pbx_core::cdr_webhook::{self, Filter, Policy, Scope, Start, State, Worker};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::recording_delivery::{DeploymentSettings, OrganisationSettings};
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::voice_bots::PrivateNetworks;
use siphon_pbx_core::{TenantId, instances, leader, retention_sweep, tenants};
use siphon_pbx_flow::executor::Outcome;
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn key() -> MasterKey {
    MasterKey::new([7; 32])
}

struct World {
    test: TestDatabase,
    operator: SessionOperator,
    first: TenantId,
    second: TenantId,
}

async fn organisation(database: &Database, operator: &SessionOperator, name: &str) -> TenantId {
    tenants::create(
        database,
        operator,
        &Organisation {
            name: name.to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").unwrap(),
        },
        &NumberPlan {
            country_code: "99".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: Vec::new(),
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        },
    )
    .await
    .expect("organisation")
}

async fn set_up() -> World {
    let test = TestDatabase::migrated().await.expect("test database");
    let operator = SessionOperator {
        operator_id: operators::create_first(
            &test.database,
            &NewOperator {
                name: "Robin Hale".to_owned(),
                email: "operator@example.com".to_owned(),
                password: "correct horse battery staple".to_owned(),
            },
        )
        .await
        .expect("operator"),
        name: "Robin Hale".to_owned(),
        email: "operator@example.com".to_owned(),
        via_token: None,
    };
    let first = organisation(&test.database, &operator, "Example Office").await;
    let second = organisation(&test.database, &operator, "Example Workshop").await;
    World {
        test,
        operator,
        first,
        second,
    }
}

/// A call of `tenant` that ended a minute ago, past the settle window, so one freeze pass makes its record.
async fn a_call(world: &World, tenant: &TenantId, name: &str) {
    let ended = jiff::Timestamp::now() - jiff::SignedDuration::from_secs(60);
    let started = ended - jiff::SignedDuration::from_secs(30);
    calls::record(
        &world.test.database,
        &instances::NodeId::default(),
        &CallRecord {
            details: CallDetails {
                answered_at: Some(started + jiff::SignedDuration::from_secs(2)),
                ended_by: Some(EndedBy::BridgedParty),
                ..CallDetails::default()
            },
            tenant: tenant.clone(),
            sip_call_id: format!("{name}@example.invalid"),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: started,
            ended_at: ended,
            final_code: Some(200),
            outcome: Outcome::Answered {
                by: ExtensionId::from("101"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call");
}

/// Freeze everything that is queued, which queues the deliveries.
async fn freeze(world: &World) {
    cdr_freeze::Worker::new(world.test.database.clone())
        .freeze_due()
        .await
        .expect("freeze");
}

async fn number(world: &World, sql: &str) -> i64 {
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(sql, &[])
        .await
        .expect("count")
        .get(0)
}

/// How many deliveries are queued for `receiver` of `tenant`.
async fn queued(world: &World, tenant: &TenantId, receiver: &str) -> i64 {
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT count(*) FROM cdr_delivery_outbox WHERE tenant_id = $1::text::uuid AND receiver = $2",
            &[&tenant.as_str(), &receiver],
        )
        .await
        .expect("count")
        .get(0)
}

async fn deployment_receiver(world: &World, url: &str) -> String {
    cdr_delivery::set_deployment(
        &world.test.database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: url.to_owned(),
            token: Some("deployment-token".to_owned()),
            organisations_may_set_their_own: None,
        },
    )
    .await
    .expect("set the receiver")
    .signing_secret
    .expect("shown on creation")
}

async fn organisation_receiver(world: &World, tenant: &TenantId, url: &str) -> String {
    cdr_delivery::set_organisation(
        &world.test.database,
        Actor::Operator(&world.operator),
        tenant,
        Some(&key()),
        &PrivateNetworks::none(),
        &OrganisationSettings {
            url: url.to_owned(),
            token: Some("organisation-token".to_owned()),
            enabled: None,
        },
    )
    .await
    .expect("set the organisation's receiver")
    .signing_secret
    .expect("shown on creation")
}

// ── a receiver on loopback ───────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Received {
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Reply {
    Status(u16),
}

type Decide = dyn Fn(&Received) -> Reply + Send + Sync;

struct Receiver {
    address: std::net::SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
}

impl Receiver {
    async fn start(decide: impl Fn(&Received) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let received = Arc::new(Mutex::new(Vec::new()));
        let decide: Arc<Decide> = Arc::new(decide);
        let log = Arc::clone(&received);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let (log, decide) = (Arc::clone(&log), Arc::clone(&decide));
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 16 * 1024];
                    let head_end = loop {
                        let read = stream.read(&mut chunk).await.unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(at) = buffer.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            break at + 4;
                        }
                    };
                    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
                    let path = head
                        .lines()
                        .next()
                        .and_then(|line| line.split(' ').nth(1))
                        .unwrap_or_default()
                        .to_owned();
                    let headers: HashMap<String, String> = head
                        .lines()
                        .skip(1)
                        .filter_map(|line| line.split_once(':'))
                        .map(|(name, value)| {
                            (name.trim().to_ascii_lowercase(), value.trim().to_owned())
                        })
                        .collect();
                    let length: usize = headers
                        .get("content-length")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(0);
                    while buffer.len() < head_end + length {
                        let read = stream.read(&mut chunk).await.unwrap_or(0);
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                    }
                    let request = Received {
                        path,
                        headers,
                        body: buffer[head_end..head_end + length].to_vec(),
                    };
                    let Reply::Status(status) = decide(&request);
                    log.lock().unwrap().push(request);
                    let text = format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
                    );
                    let _ = stream.write_all(text.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        Self { address, received }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    fn requests(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }
}

fn worker(database: &Database, policy: Policy) -> Worker {
    Worker::new(
        database.clone(),
        Some(Arc::new(key())),
        Arc::new(PrivateNetworks::none()),
        policy,
    )
}

/// A policy that retries at once, so a pass runs a delivery through every attempt it gets.
fn immediate() -> Policy {
    Policy {
        first_retry: Duration::ZERO,
        request_deadline: Duration::from_secs(5),
        ..Policy::default()
    }
}

/// HMAC-SHA256 built by hand from the SHA-256 digest (RFC 2104), so the check on a signature shares nothing
/// with `sign`, which uses the library's HMAC.
fn independent_hmac_hex(key: &[u8], message: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut padded = [0u8; BLOCK];
    padded[..key.len()].copy_from_slice(key);
    let inner: Vec<u8> = padded
        .iter()
        .map(|byte| byte ^ 0x36)
        .chain(message.iter().copied())
        .collect();
    let inner_digest = ring::digest::digest(&ring::digest::SHA256, &inner);
    let outer: Vec<u8> = padded
        .iter()
        .map(|byte| byte ^ 0x5c)
        .chain(inner_digest.as_ref().iter().copied())
        .collect();
    ring::digest::digest(&ring::digest::SHA256, &outer)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

async fn state_of(world: &World, id: i64) -> (String, i32, Option<String>, Option<i32>) {
    let row = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT state, attempts, last_error, last_status FROM cdr_delivery_outbox WHERE id = $1",
            &[&id],
        )
        .await
        .expect("the outbox row");
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

async fn only_delivery(world: &World) -> i64 {
    number(world, "SELECT id FROM cdr_delivery_outbox").await
}

// ── which receivers a record is queued for ───────────────────────────────────────────────────────────

#[tokio::test]
async fn a_frozen_record_is_queued_once_for_each_receiver_there_is_and_for_none_otherwise() {
    let world = set_up().await;

    // No receiver at all: nothing is queued, however many records are frozen.
    a_call(&world, &world.first, "none").await;
    freeze(&world).await;
    assert_eq!(number(&world, "SELECT count(*) FROM cdrs").await, 1);
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        0
    );

    // The operator's receiver gets every organisation's records, an organisation with none of its own too.
    deployment_receiver(&world, "https://receiver.example.com/cdrs").await;
    a_call(&world, &world.first, "deployment-first").await;
    a_call(&world, &world.second, "deployment-second").await;
    freeze(&world).await;
    assert_eq!(queued(&world, &world.first, "deployment").await, 1);
    assert_eq!(queued(&world, &world.second, "deployment").await, 1);
    assert_eq!(
        number(
            &world,
            "SELECT count(*) FROM cdr_delivery_outbox WHERE receiver = 'organisation'"
        )
        .await,
        0
    );

    // An organisation's own as well, and only for that organisation: two rows for its record (one per
    // receiver), one for the other organisation's.
    organisation_receiver(&world, &world.first, "https://own.example.com/cdrs").await;
    a_call(&world, &world.first, "both-first").await;
    a_call(&world, &world.second, "both-second").await;
    freeze(&world).await;
    assert_eq!(queued(&world, &world.first, "deployment").await, 2);
    assert_eq!(queued(&world, &world.first, "organisation").await, 1);
    assert_eq!(queued(&world, &world.second, "deployment").await, 2);
    assert_eq!(queued(&world, &world.second, "organisation").await, 0);

    // The operator forbids organisations their own: the organisation's receiver is kept but gets nothing new
    // (the control for the row above), while the operator's still does.
    cdr_delivery::set_deployment(
        &world.test.database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: "https://receiver.example.com/cdrs".to_owned(),
            token: None,
            organisations_may_set_their_own: Some(false),
        },
    )
    .await
    .expect("forbid");
    a_call(&world, &world.first, "forbidden").await;
    freeze(&world).await;
    assert_eq!(queued(&world, &world.first, "organisation").await, 1);
    assert_eq!(queued(&world, &world.first, "deployment").await, 3);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_receiver_alone_gets_only_its_organisations_records() {
    let world = set_up().await;
    organisation_receiver(&world, &world.first, "https://own.example.com/cdrs").await;
    a_call(&world, &world.first, "own-first").await;
    a_call(&world, &world.second, "own-second").await;
    freeze(&world).await;
    assert_eq!(queued(&world, &world.first, "organisation").await, 1);
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        1
    );

    // Disabled: kept, and nothing more is queued for it.
    cdr_delivery::set_organisation(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.first,
        Some(&key()),
        &PrivateNetworks::none(),
        &OrganisationSettings {
            url: "https://own.example.com/cdrs".to_owned(),
            token: None,
            enabled: Some(false),
        },
    )
    .await
    .expect("disable");
    a_call(&world, &world.first, "own-disabled").await;
    freeze(&world).await;
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        1
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_second_freeze_of_one_call_queues_nothing_more() {
    let world = set_up().await;
    deployment_receiver(&world, "https://receiver.example.com/cdrs").await;
    a_call(&world, &world.first, "twice").await;
    freeze(&world).await;
    // Put the call's queue entry back, as a node that died after committing would leave it.
    world
        .test
        .database
        .get()
        .await
        .unwrap()
        .execute(
            "INSERT INTO cdr_outbox (call_id, tenant_id, due_at)
             SELECT call_id, tenant_id, now() FROM cdrs",
            &[],
        )
        .await
        .unwrap();
    freeze(&world).await;
    assert_eq!(number(&world, "SELECT count(*) FROM cdrs").await, 1);
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        1
    );
    world.test.finish().await.expect("cleanup");
}

// ── the worker ───────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_record_is_posted_as_stored_with_a_signature_that_verifies_over_the_exact_bytes() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    let secret = deployment_receiver(&world, &receiver.url("/cdrs")).await;
    a_call(&world, &world.first, "delivered").await;
    freeze(&world).await;
    let id = only_delivery(&world).await;

    let pass = worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!((pass.taken_up, pass.delivered), (1, 1));
    let (state, attempts, error, status) = state_of(&world, id).await;
    assert_eq!(
        (state.as_str(), attempts, error, status),
        ("delivered", 1, None, Some(200))
    );

    let sent = receiver.requests();
    assert_eq!(sent.len(), 1, "one POST per record and receiver");
    let request = &sent[0];
    assert_eq!(request.path, "/cdrs");
    assert_eq!(request.headers["authorization"], "Bearer deployment-token");
    assert_eq!(request.headers["content-type"], "application/json");
    assert_eq!(request.headers["x-siphon-event"], "cdr");
    let timestamp = &request.headers["x-siphon-timestamp"];
    let mut message = timestamp.clone().into_bytes();
    message.push(b'.');
    message.extend_from_slice(&request.body);
    assert_eq!(
        request.headers["x-siphon-signature"],
        independent_hmac_hex(secret.as_bytes(), &message),
        "the signature verifies over timestamp + '.' + the bytes that were sent"
    );
    // The control: another key does not verify, so the comparison above can fail.
    assert_ne!(
        request.headers["x-siphon-signature"],
        independent_hmac_hex(b"another-secret", &message)
    );

    // The body is the stored record, byte for byte, and names the record the receiver dedupes on.
    let stored: String = database
        .get()
        .await
        .unwrap()
        .query_one("SELECT record::text FROM cdrs", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(String::from_utf8(request.body.clone()).unwrap(), stored);
    let record: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(record["disposition"], "answered");
    assert!(record["cdr_id"].as_str().is_some_and(|id| id.len() == 36));

    // A second pass sends nothing: it is delivered.
    assert_eq!(
        worker(database, Policy::default())
            .send_due()
            .await
            .unwrap()
            .taken_up,
        0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_refusal_is_retried_after_the_backoff_and_only_a_2xx_delivers_it() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(500)).await;
    deployment_receiver(&world, &receiver.url("/cdrs")).await;
    a_call(&world, &world.first, "retried").await;
    freeze(&world).await;
    let id = only_delivery(&world).await;

    let steady = worker(database, Policy::default());
    assert_eq!(steady.send_due().await.unwrap().taken_up, 1);
    let (state, attempts, error, status) = state_of(&world, id).await;
    assert_eq!((state.as_str(), attempts, status), ("due", 1, Some(500)));
    assert!(error.unwrap().contains("500"));
    // The wait is a minute: it is not taken again now.
    assert_eq!(steady.send_due().await.unwrap().taken_up, 0);
    let wait: f64 = database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT extract(epoch FROM next_attempt_at - now())::float8 FROM cdr_delivery_outbox WHERE id = $1",
            &[&id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        (55.0..=60.5).contains(&wait),
        "the first wait is a minute, not {wait}"
    );

    // A 3xx and a 4xx are failures too; then the receiver comes back.
    for code in [302u16, 404] {
        database
            .get()
            .await
            .unwrap()
            .execute(
                "UPDATE cdr_delivery_outbox SET next_attempt_at = now()",
                &[],
            )
            .await
            .unwrap();
        let other = Receiver::start(move |_| Reply::Status(code)).await;
        deployment_receiver_url(&world, &other.url("/cdrs")).await;
        steady.send_due().await.unwrap();
        assert_eq!(state_of(&world, id).await.3, Some(i32::from(code)));
        assert_eq!(state_of(&world, id).await.0, "due");
    }
    let back = Receiver::start(|_| Reply::Status(204)).await;
    deployment_receiver_url(&world, &back.url("/cdrs")).await;
    database
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE cdr_delivery_outbox SET next_attempt_at = now()",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(steady.send_due().await.unwrap().delivered, 1);
    assert_eq!(state_of(&world, id).await.0, "delivered");
    world.test.finish().await.expect("cleanup");
}

/// Change the operator's receiver address, keeping its credentials.
async fn deployment_receiver_url(world: &World, url: &str) {
    cdr_delivery::set_deployment(
        &world.test.database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: url.to_owned(),
            token: None,
            organisations_may_set_their_own: None,
        },
    )
    .await
    .expect("change the address");
}

#[tokio::test]
async fn a_record_is_dead_after_eight_attempts_and_kept_and_never_holds_up_the_next_one() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|request| {
        if String::from_utf8_lossy(&request.body).contains("failing@example.invalid") {
            Reply::Status(503)
        } else {
            Reply::Status(200)
        }
    })
    .await;
    deployment_receiver(&world, &receiver.url("/cdrs")).await;
    a_call(&world, &world.first, "failing").await;
    freeze(&world).await;
    a_call(&world, &world.first, "fine").await;
    freeze(&world).await;

    let pass = worker(database, immediate()).send_due().await.unwrap();
    assert_eq!(pass.delivered, 1, "the other record went through");
    assert_eq!(
        pass.taken_up, 9,
        "eight attempts at the failing record and one at the other"
    );
    let failing = number(
        &world,
        "SELECT o.id FROM cdr_delivery_outbox o JOIN cdrs c ON c.seq = o.cdr_seq WHERE o.state = 'dead'",
    )
    .await;
    let (state, attempts, error, status) = state_of(&world, failing).await;
    assert_eq!((state.as_str(), attempts, status), ("dead", 8, Some(503)));
    assert!(error.unwrap().contains("503"));
    assert_eq!(
        number(
            &world,
            "SELECT count(*) FROM cdr_delivery_outbox WHERE state = 'delivered'"
        )
        .await,
        1
    );
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        2,
        "a dead row is kept"
    );
    assert_eq!(
        worker(database, immediate())
            .send_due()
            .await
            .unwrap()
            .taken_up,
        0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_receiver_that_is_gone_or_an_address_no_longer_allowed_is_dead_at_once_with_the_reason() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url("/cdrs")).await;
    a_call(&world, &world.first, "gone").await;
    freeze(&world).await;
    cdr_delivery::clear_deployment(database, &world.operator)
        .await
        .unwrap();
    assert_eq!(
        worker(database, immediate())
            .send_due()
            .await
            .unwrap()
            .taken_up,
        1
    );
    let id = only_delivery(&world).await;
    let (state, attempts, error, _) = state_of(&world, id).await;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert!(error.unwrap().contains("not set any more"));

    // An address the operator's networks no longer allow: written past the check, as narrowing the networks
    // after the address was saved would leave it. The positive control is the delivery above that went to a
    // loopback address and the resend below, which goes through once the address is allowed again.
    database
        .get()
        .await
        .unwrap()
        .execute("DELETE FROM cdr_delivery_outbox", &[])
        .await
        .unwrap();
    deployment_receiver(&world, &receiver.url("/cdrs")).await;
    a_call(&world, &world.first, "refused").await;
    freeze(&world).await;
    database
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE deployment_cdr_delivery SET url = 'http://203.0.113.9/in'",
            &[],
        )
        .await
        .unwrap();
    worker(database, immediate()).send_due().await.unwrap();
    let id = only_delivery(&world).await;
    let (state, attempts, error, _) = state_of(&world, id).await;
    assert_eq!(
        (state.as_str(), attempts),
        ("dead", 1),
        "no second attempt at an address that is refused"
    );
    assert!(error.unwrap().contains("plain http://"));
    assert!(
        receiver.requests().is_empty(),
        "nothing was sent to either address"
    );
    world.test.finish().await.expect("cleanup");
}

// ── resending ────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_dead_or_delivered_delivery_is_sent_again_and_a_queued_one_or_another_organisations_is_not()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(503)).await;
    deployment_receiver(&world, &receiver.url("/cdrs")).await;
    organisation_receiver(&world, &world.first, &receiver.url("/own")).await;
    a_call(&world, &world.first, "resent").await;
    freeze(&world).await;
    let dead_deployment = number(
        &world,
        "SELECT id FROM cdr_delivery_outbox WHERE receiver = 'deployment'",
    )
    .await;
    let own = number(
        &world,
        "SELECT id FROM cdr_delivery_outbox WHERE receiver = 'organisation'",
    )
    .await;

    // Queued: nothing to resend yet.
    let queued_error = cdr_webhook::resend(database, Scope::Operator(None), own).await;
    assert!(
        matches!(queued_error, Err(Error::Conflict(_))),
        "{queued_error:?}"
    );

    worker(database, immediate()).send_due().await.unwrap();
    assert_eq!(state_of(&world, own).await.0, "dead");

    // The organisation reaches its own delivery; the other organisation, and the operator's delivery, are
    // not its to touch (the control is the success beside them).
    let other = cdr_webhook::resend(database, Scope::Organisation(&world.second), own).await;
    assert!(matches!(other, Err(Error::NotFound(_))), "{other:?}");
    let operators_row =
        cdr_webhook::resend(database, Scope::Organisation(&world.first), dead_deployment).await;
    assert!(
        matches!(operators_row, Err(Error::NotFound(_))),
        "{operators_row:?}"
    );
    cdr_webhook::resend(database, Scope::Organisation(&world.first), own)
        .await
        .unwrap();
    let (state, attempts, error, status) = state_of(&world, own).await;
    assert_eq!(
        (state.as_str(), attempts, error, status),
        ("due", 0, None, None)
    );
    // The operator reaches either.
    cdr_webhook::resend(database, Scope::Operator(None), dead_deployment)
        .await
        .unwrap();
    assert_eq!(state_of(&world, dead_deployment).await.0, "due");
    // And one that was delivered can go again.
    let good = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver_url(&world, &good.url("/cdrs")).await;
    worker(database, immediate()).send_due().await.unwrap();
    assert_eq!(state_of(&world, dead_deployment).await.0, "delivered");
    cdr_webhook::resend(database, Scope::Operator(None), dead_deployment)
        .await
        .unwrap();
    assert_eq!(state_of(&world, dead_deployment).await.0, "due");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_bulk_resend_queues_the_records_from_a_point_for_the_receiver_that_missed_them() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;

    // Three records frozen before any receiver existed: nothing to deliver, and nothing queued.
    for name in ["early-1", "early-2", "early-3"] {
        a_call(&world, &world.first, name).await;
    }
    freeze(&world).await;
    deployment_receiver(&world, &receiver.url("/cdrs")).await;
    a_call(&world, &world.second, "late").await;
    freeze(&world).await;
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        1
    );
    worker(database, immediate()).send_due().await.unwrap();
    assert_eq!(receiver.requests().len(), 1);

    // Without a starting point it is refused, so it is never everything by accident.
    let nowhere = cdr_webhook::resend_from(
        database,
        &world.operator,
        Target::Deployment,
        Start {
            cursor: None,
            since: None,
        },
    )
    .await;
    assert!(matches!(nowhere, Err(Error::Invalid(_))), "{nowhere:?}");

    // From the cursor after the first record: the two later early ones and the late one (delivered, so it
    // goes back to due).
    let page = loop {
        let page = cdr::page(database, cdr::Scope::All, None, 100)
            .await
            .unwrap();
        if page.records.len() == 4 {
            break page;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let after_first: Cursor = page.records[0].cursor;
    let queued = cdr_webhook::resend_from(
        database,
        &world.operator,
        Target::Deployment,
        Start {
            cursor: Some(after_first),
            since: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(queued, 3);
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        3
    );
    // Idempotent while they wait: a row already due is left alone, so a second call queues nothing.
    // (The late one went from delivered to due above; the others are new and due.)
    let again = cdr_webhook::resend_from(
        database,
        &world.operator,
        Target::Deployment,
        Start {
            cursor: Some(after_first),
            since: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(again, 0);

    // `since` in the future matches no record: the control for the two above.
    let none = cdr_webhook::resend_from(
        database,
        &world.operator,
        Target::Deployment,
        Start {
            cursor: None,
            since: Some(jiff::Timestamp::now() + jiff::SignedDuration::from_secs(3600)),
        },
    )
    .await
    .unwrap();
    assert_eq!(none, 0);
    // Every record since long ago, for a receiver that is not set: nothing is queued for it.
    let unset = cdr_webhook::resend_from(
        database,
        &world.operator,
        Target::Organisation,
        Start {
            cursor: None,
            since: Some(jiff::Timestamp::UNIX_EPOCH),
        },
    )
    .await
    .unwrap();
    assert_eq!(unset, 0);

    let delivered_before = receiver.requests().len();
    assert_eq!(
        worker(database, immediate())
            .send_due()
            .await
            .unwrap()
            .delivered,
        3
    );
    assert_eq!(receiver.requests().len(), delivered_before + 3);
    world.test.finish().await.expect("cleanup");
}

// ── lists, metrics and retention ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_organisation_lists_only_its_own_receivers_deliveries_and_the_operator_all_of_them() {
    let world = set_up().await;
    let database = &world.test.database;
    deployment_receiver(&world, "https://receiver.example.com/cdrs").await;
    organisation_receiver(&world, &world.first, "https://own.example.com/cdrs").await;
    a_call(&world, &world.first, "listed-first").await;
    a_call(&world, &world.second, "listed-second").await;
    freeze(&world).await;
    let filter = Filter {
        state: None,
        before: None,
        limit: 100,
    };

    let own = cdr_webhook::list(database, Scope::Organisation(&world.first), filter)
        .await
        .unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].receiver, Target::Organisation);
    assert!(own[0].cdr_id.as_deref().is_some_and(|id| id.len() == 36));
    assert!(
        cdr_webhook::list(database, Scope::Organisation(&world.second), filter)
            .await
            .unwrap()
            .is_empty()
    );

    let all = cdr_webhook::list(database, Scope::Operator(None), filter)
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    assert!(
        all.windows(2).all(|pair| pair[0].id > pair[1].id),
        "newest first"
    );
    let second = cdr_webhook::list(database, Scope::Operator(Some(&world.second)), filter)
        .await
        .unwrap();
    assert_eq!(second.len(), 1);
    let page = cdr_webhook::list(
        database,
        Scope::Operator(None),
        Filter {
            before: Some(all[0].id),
            limit: 100,
            state: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(page.len(), 2);
    let dead = cdr_webhook::list(
        database,
        Scope::Operator(None),
        Filter {
            state: Some(State::Dead),
            ..filter
        },
    )
    .await
    .unwrap();
    assert!(dead.is_empty());
    assert_eq!(cdr_webhook::counts(database).await.unwrap().due, 3);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_sweep_removes_finished_deliveries_and_never_a_queued_one() {
    let world = set_up().await;
    let database = &world.test.database;
    let node = instances::register(
        database,
        &instances::NodeId::parse("pbx-node-a").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .unwrap();
    assert_eq!(
        leader::claim(database, &node, leader::LEASE).await.unwrap(),
        leader::Lease::Held
    );
    deployment_receiver(&world, "https://receiver.example.com/cdrs").await;
    for name in ["swept-1", "swept-2", "swept-3"] {
        a_call(&world, &world.first, name).await;
    }
    freeze(&world).await;
    database
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE cdr_delivery_outbox SET state = 'delivered', delivered_at = now() - interval '30 days'
             WHERE id = (SELECT min(id) FROM cdr_delivery_outbox)",
            &[],
        )
        .await
        .unwrap();
    database
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE cdr_delivery_outbox SET state = 'dead', created_at = now() - interval '60 days'
             WHERE id = (SELECT max(id) FROM cdr_delivery_outbox)",
            &[],
        )
        .await
        .unwrap();
    let now = jiff::Timestamp::now();
    let (rows, _) = retention_sweep::cdr_outboxes(
        database,
        &node,
        &world.first,
        now - jiff::SignedDuration::from_hours(24 * 7),
        now - jiff::SignedDuration::from_hours(24 * 30),
    )
    .await
    .unwrap()
    .expect("the leader sweeps");
    assert_eq!(rows, 2);
    assert_eq!(
        cdr_webhook::counts(database).await.unwrap(),
        cdr_webhook::Counts {
            due: 1,
            dead: 0,
            delivered: 0
        }
    );
    // A record's retention takes its deliveries with it.
    database
        .get()
        .await
        .unwrap()
        .execute("DELETE FROM cdrs", &[])
        .await
        .unwrap();
    assert_eq!(
        number(&world, "SELECT count(*) FROM cdr_delivery_outbox").await,
        0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_signing_secret_is_shown_once_and_sealed_at_rest_and_the_changes_are_audited() {
    let world = set_up().await;
    let database = &world.test.database;
    let secret = deployment_receiver(&world, "https://receiver.example.com/cdrs").await;
    assert_eq!(secret.len(), 64);
    let view = cdr_delivery::deployment(&*database.get().await.unwrap())
        .await
        .unwrap();
    assert!(view.has_token && view.has_signing_secret);
    assert!(!format!("{view:?}").contains(&secret));
    let stored: Vec<u8> = database
        .get()
        .await
        .unwrap()
        .query_one("SELECT signing_secret FROM deployment_cdr_delivery", &[])
        .await
        .unwrap()
        .get(0);
    assert!(
        !stored
            .windows(secret.len())
            .any(|window| window == secret.as_bytes()),
        "sealed"
    );
    let rotated = cdr_delivery::rotate_deployment_secret(database, &world.operator, Some(&key()))
        .await
        .unwrap();
    assert_ne!(rotated.signing_secret.as_deref(), Some(secret.as_str()));
    let entries = number(
        &world,
        "SELECT count(*) FROM audit_log WHERE action LIKE 'deployment_cdr_delivery.%' AND subject LIKE '%deployment-token%'",
    )
    .await;
    assert_eq!(entries, 0, "no secret in an audit entry");
    assert!(number(&world, "SELECT count(*) FROM audit_log WHERE action = 'deployment_cdr_delivery.rotate_signing_secret'").await >= 1);
    world.test.finish().await.expect("cleanup");
}
