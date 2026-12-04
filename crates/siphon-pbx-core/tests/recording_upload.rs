//! Delivering recorded calls against a real Postgres and a fake receiver on loopback: the settings and
//! their sealed secrets, the outbox written in the call's own transaction, the worker's attempts, backoff and
//! dead letters, resending, and retention.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::call_recordings::{self, Format, NewPart};
use siphon_pbx_core::calls::{self, CallDetails, CallRecord};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::recording_delivery::{self, DeploymentSettings, OrganisationSettings, Source};
use siphon_pbx_core::recording_upload::{self, Policy, State, Worker};
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::voice_bots::PrivateNetworks;
use siphon_pbx_core::{TenantId, instances, leader, tenants};
use siphon_pbx_flow::executor::Outcome;
use siphon_pbx_flow::ids::NodeId;
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const STEREO: &[u8] = include_bytes!("fixtures/ogg_opus/stereo_48k.opus");

fn key() -> MasterKey {
    MasterKey::new([7; 32])
}

struct World {
    test: TestDatabase,
    operator: SessionOperator,
    tenant: TenantId,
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
    let tenant = tenants::create(
        &test.database,
        &operator,
        &Organisation {
            name: "Example Office".to_owned(),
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
    .expect("organisation");
    World {
        test,
        operator,
        tenant,
    }
}

/// Set the operator's receiver at `url` and answer the signing secret that was shown.
async fn deployment_receiver(world: &World, url: &str) -> String {
    recording_delivery::set_deployment(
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

async fn a_call(world: &World, sip_call_id: &str, recorded_parts: u32) -> String {
    calls::record(
        &world.test.database,
        &instances::NodeId::default(),
        &CallRecord {
            details: CallDetails {
                recorded_parts,
                ..CallDetails::default()
            },
            tenant: world.tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: jiff::Timestamp::now(),
            ended_at: jiff::Timestamp::now(),
            final_code: Some(200),
            outcome: Outcome::HungUp {
                node: NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call")
}

async fn store_part(world: &World, call_id: &str, position: i32) {
    call_recordings::store(
        &world.test.database,
        &world.tenant,
        call_id,
        &NewPart {
            position,
            started_at: jiff::Timestamp::now(),
            key: &format!("part-{call_id}-{position}"),
            format: Format::OggOpus,
            source: siphon_pbx_core::call_recordings::Source::Own,
            audio: STEREO,
        },
    )
    .await
    .expect("store the part");
}

/// A recorded call with `parts` stored parts, queued and made due as the live adapter does.
async fn a_due_call(world: &World, sip_call_id: &str, parts: i32) -> String {
    let call_id = a_call(world, sip_call_id, u32::try_from(parts).unwrap()).await;
    for position in 1..=parts {
        store_part(world, &call_id, position).await;
    }
    recording_upload::recordings_imported(
        &world.test.database,
        &call_id,
        u32::try_from(parts).unwrap(),
    )
    .await
    .expect("imported");
    call_id
}

async fn state_of(
    database: &Database,
    call_id: &str,
) -> (String, i32, Option<String>, Option<i32>) {
    let row = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT state, attempts, last_error, last_status
             FROM recording_upload_outbox WHERE call_id = $1::text::uuid",
            &[&call_id],
        )
        .await
        .expect("the outbox row");
    (row.get(0), row.get(1), row.get(2), row.get(3))
}

async fn rows(database: &Database) -> i64 {
    database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT count(*) FROM recording_upload_outbox", &[])
        .await
        .expect("count")
        .get(0)
}

// ── a receiver on loopback ───────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Received {
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Reply {
    Status(u16),
    /// Accept the request and never answer.
    Silence,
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
                        headers,
                        body: buffer[head_end..head_end + length].to_vec(),
                    };
                    let reply = decide(&request);
                    log.lock().unwrap().push(request);
                    match reply {
                        Reply::Status(status) => {
                            let text = format!(
                                "HTTP/1.1 {status} X\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok"
                            );
                            let _ = stream.write_all(text.as_bytes()).await;
                            let _ = stream.shutdown().await;
                        }
                        Reply::Silence => {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                        }
                    }
                });
            }
        });
        Self { address, received }
    }

    fn url(&self) -> String {
        format!("http://{}/in", self.address)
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

/// A policy that retries at once, so a pass runs a call through every attempt it gets.
fn immediate() -> Policy {
    Policy {
        first_retry: Duration::ZERO,
        request_deadline: Duration::from_secs(5),
        ..Policy::default()
    }
}

// ── the outbox row ───────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_recorded_call_is_queued_with_its_record_only_when_there_is_a_receiver_to_send_it_to() {
    let world = set_up().await;
    let database = &world.test.database;

    // No receiver yet: a recorded call is not queued.
    let before = a_call(&world, "before-receiver@example.invalid", 1).await;
    assert_eq!(rows(database).await, 0, "no receiver, nothing queued");

    deployment_receiver(&world, "https://receiver.example.com/in").await;
    // The positive control for the line above and for the one below: the same call, once there is a receiver.
    let recorded = a_call(&world, "after-receiver@example.invalid", 2).await;
    let unrecorded = a_call(&world, "unrecorded@example.invalid", 0).await;
    assert_eq!(rows(database).await, 1, "only the recorded call is queued");
    let (state, attempts, _, _) = state_of(database, &recorded).await;
    assert_eq!((state.as_str(), attempts), ("awaiting_recordings", 0));
    let expected: i32 = database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT expected_parts FROM recording_upload_outbox WHERE call_id = $1::text::uuid",
            &[&recorded],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(expected, 2);
    for call in [&before, &unrecorded] {
        let queued = database
            .get()
            .await
            .unwrap()
            .query_opt(
                "SELECT 1 FROM recording_upload_outbox WHERE call_id = $1::text::uuid",
                &[call],
            )
            .await
            .unwrap();
        assert!(queued.is_none(), "{call} was queued");
    }
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_failed_call_record_leaves_no_outbox_row_behind() {
    let world = set_up().await;
    deployment_receiver(&world, "https://receiver.example.com/in").await;
    let database = &world.test.database;
    // A record that cannot be written (it ends before it started) is refused before anything is queued.
    let outcome = calls::record(
        database,
        &instances::NodeId::default(),
        &CallRecord {
            details: CallDetails {
                recorded_parts: 1,
                ..CallDetails::default()
            },
            tenant: world.tenant.clone(),
            sip_call_id: "refused@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: String::new(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: jiff::Timestamp::now(),
            ended_at: jiff::Timestamp::now() - jiff::SignedDuration::from_secs(5),
            final_code: Some(200),
            outcome: Outcome::HungUp {
                node: NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await;
    assert!(outcome.is_err());
    assert_eq!(rows(database).await, 0);
    // Positive control: a valid record of the same shape queues.
    a_call(&world, "accepted@example.invalid", 1).await;
    assert_eq!(rows(database).await, 1);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_end_of_the_import_makes_the_upload_due_and_an_import_that_stored_nothing_drops_it() {
    let world = set_up().await;
    let database = &world.test.database;
    deployment_receiver(&world, "https://receiver.example.com/in").await;
    let stored = a_call(&world, "stored@example.invalid", 1).await;
    let nothing = a_call(&world, "nothing@example.invalid", 1).await;

    assert!(
        recording_upload::recordings_imported(database, &stored, 1)
            .await
            .unwrap()
    );
    assert_eq!(state_of(database, &stored).await.0, "due");
    // Said twice, it moves nothing the second time: only a row still waiting is moved.
    assert!(
        !recording_upload::recordings_imported(database, &stored, 1)
            .await
            .unwrap()
    );

    assert!(
        !recording_upload::recordings_imported(database, &nothing, 0)
            .await
            .unwrap()
    );
    assert_eq!(
        rows(database).await,
        1,
        "the upload with nothing to send is dropped"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_still_waiting_on_its_audio_is_sent_with_what_exists_only_once_the_wait_is_over() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url()).await;
    // Two parts were expected; one was stored; the import never reported.
    let call = a_call(&world, "waiting@example.invalid", 2).await;
    store_part(&world, &call, 1).await;

    let patient = worker(database, Policy::default());
    assert_eq!(
        patient.send_due().await.unwrap().taken_up,
        0,
        "ten minutes have not passed"
    );
    assert_eq!(state_of(database, &call).await.0, "awaiting_recordings");

    let impatient = worker(
        database,
        Policy {
            awaiting_limit: Duration::ZERO,
            ..Policy::default()
        },
    );
    let pass = impatient.send_due().await.unwrap();
    assert_eq!((pass.taken_up, pass.delivered), (1, 1));
    let sent = receiver.requests();
    let body = String::from_utf8_lossy(&sent[0].body);
    assert!(body.contains(r#""complete":false"#), "{body}");
    assert!(body.contains(r#""missing_recordings":1"#), "{body}");
    assert!(body.contains("name=\"audio_1\""), "{body}");
    assert!(!body.contains("name=\"audio_2\""), "{body}");
    world.test.finish().await.expect("cleanup");
}

// ── the worker ───────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_due_call_is_delivered_once_with_a_valid_bearer_signature_metadata_and_every_part() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    let secret = deployment_receiver(&world, &receiver.url()).await;
    let call = a_due_call(&world, "delivered@example.invalid", 2).await;

    let pass = worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!((pass.taken_up, pass.delivered), (1, 1));
    let (state, attempts, error, status) = state_of(database, &call).await;
    assert_eq!(
        (state.as_str(), attempts, error, status),
        ("delivered", 1, None, Some(200))
    );

    let sent = receiver.requests();
    assert_eq!(sent.len(), 1, "one upload per call");
    let request = &sent[0];
    assert_eq!(request.headers["authorization"], "Bearer deployment-token");
    assert!(request.headers["content-type"].starts_with("multipart/form-data; boundary=siphon-"));
    let timestamp = &request.headers["x-siphon-timestamp"];
    let expected = recording_delivery::sign(&secret, timestamp, &request.body);
    assert_eq!(
        request.headers["x-siphon-signature"], expected,
        "the signature verifies"
    );
    // The control: it does not verify under another secret, so the comparison above can fail.
    assert_ne!(
        request.headers["x-siphon-signature"],
        recording_delivery::sign("another-secret", timestamp, &request.body)
    );
    let body = String::from_utf8_lossy(&request.body);
    assert!(body.contains(&format!("\"call_id\":\"{call}\"")), "{body}");
    assert!(body.contains("name=\"metadata\""));
    assert!(body.contains("name=\"audio_1\"") && body.contains("name=\"audio_2\""));
    assert_eq!(
        request
            .body
            .windows(STEREO.len())
            .filter(|window| *window == STEREO)
            .count(),
        2,
        "both parts' audio is in the body, byte for byte"
    );

    // And a second pass sends nothing: it is delivered.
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

/// A recording session another PBX sent (SIPREC) goes out exactly as a recorded call does, saying it is one
/// and who was on which side.
#[tokio::test]
async fn a_siprec_session_is_delivered_like_a_recorded_call_saying_so_and_who_took_part() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    let secret = deployment_receiver(&world, &receiver.url()).await;
    let session = serde_json::json!({
        "session_id": "c2Vzc2lvbg==",
        "sip_session_ids": ["call-1@example.test"],
        "datamode": "complete",
        "participants": [
            {"participant_id": "p-b", "aor": "sip:+15550100002@example.test", "name": "Bob"},
            {"participant_id": "p-a", "aor": "sip:+15550100001@example.test", "name": "Alice"},
        ],
        "streams": [{"stream_id": "s-0", "label": "1", "media": "audio"}, {"stream_id": "s-1", "label": "2", "media": "audio"}],
        "participant_stream": [
            {"participant_id": "p-a", "send": ["s-0"], "recv": ["s-1"]},
            {"participant_id": "p-b", "send": ["s-1"], "recv": ["s-0"]},
        ],
    });
    let started: jiff::Timestamp = "2026-11-19T10:00:00Z".parse().unwrap();
    let call = calls::record_siprec(
        database,
        &instances::NodeId::default(),
        &calls::SiprecCall {
            tenant: world.tenant.clone(),
            sip_call_id: "rec-1@example.test".to_owned(),
            caller_number: "+15550100001".to_owned(),
            caller_name: "Alice".to_owned(),
            dialled_number: "+15550100002".to_owned(),
            started_at: started,
            ended_at: "2026-11-19T10:01:00Z".parse().unwrap(),
            source: None,
            selected_by: None,
            recorded_parts: 1,
            metadata: session,
        },
    )
    .await
    .expect("recorded");
    call_recordings::store(
        database,
        &world.tenant,
        &call,
        &NewPart {
            position: 1,
            started_at: started,
            key: "siprec-0123456789abcdef0123456789abcdef/s-0.opus",
            format: Format::OggOpus,
            source: siphon_pbx_core::call_recordings::Source::Siprec,
            audio: STEREO,
        },
    )
    .await
    .expect("stored");
    recording_upload::recordings_imported(database, &call, 1)
        .await
        .expect("imported");

    let pass = worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!((pass.taken_up, pass.delivered), (1, 1));

    let sent = receiver.requests();
    assert_eq!(sent.len(), 1);
    let request = &sent[0];
    let timestamp = &request.headers["x-siphon-timestamp"];
    assert_eq!(
        request.headers["x-siphon-signature"],
        recording_delivery::sign(&secret, timestamp, &request.body),
        "signed as every upload is"
    );
    let body = String::from_utf8_lossy(&request.body);
    let header = body.find("name=\"metadata\"").expect("the metadata part");
    let start = header + body[header..].find('{').expect("its JSON");
    let metadata: serde_json::Value = serde_json::Deserializer::from_str(&body[start..])
        .into_iter::<serde_json::Value>()
        .next()
        .expect("one JSON document")
        .expect("JSON");
    assert_eq!(metadata["source"], "siprec");
    assert_eq!(metadata["call_id"], call.as_str());
    assert_eq!(metadata["direction"], serde_json::Value::Null);
    assert_eq!(metadata["caller"]["number"], "+15550100001");
    assert_eq!(metadata["caller"]["name"], "Alice");
    assert_eq!(metadata["called"]["number"], "+15550100002");
    assert_eq!(metadata["outcome"]["detail"], "siprec_recorded");
    assert_eq!(metadata["siprec"]["session_id"], "c2Vzc2lvbg==");
    let sides: Vec<(String, String)> = metadata["siprec"]["participants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|participant| {
            (
                participant["name"].as_str().unwrap().to_owned(),
                participant["side"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        sides,
        vec![
            ("Bob".to_owned(), "right".to_owned()),
            ("Alice".to_owned(), "left".to_owned())
        ]
    );
    assert_eq!(metadata["recordings"][0]["channels"], 2);
    assert_eq!(
        request
            .body
            .windows(STEREO.len())
            .filter(|window| *window == STEREO)
            .count(),
        1,
        "the session's audio is in the body, byte for byte"
    );
    let stored: String = database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT source FROM call_recordings WHERE call_id = $1::text::uuid",
            &[&call],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, "siprec");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_refusal_is_retried_after_the_backoff_and_a_later_2xx_delivers_it() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(500)).await;
    deployment_receiver(&world, &receiver.url()).await;
    let call = a_due_call(&world, "retried@example.invalid", 1).await;

    let steady = worker(database, Policy::default());
    assert_eq!(steady.send_due().await.unwrap().taken_up, 1);
    let (state, attempts, error, status) = state_of(database, &call).await;
    assert_eq!((state.as_str(), attempts, status), ("due", 1, Some(500)));
    assert!(error.unwrap().contains("500"));
    // The wait is a minute: the row is not taken again now.
    assert_eq!(steady.send_due().await.unwrap().taken_up, 0);
    let wait: f64 = database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT extract(epoch FROM next_attempt_at - now())::float8
             FROM recording_upload_outbox WHERE call_id = $1::text::uuid",
            &[&call],
        )
        .await
        .unwrap()
        .get(0);
    assert!(
        (55.0..=60.5).contains(&wait),
        "the first wait is a minute, not {wait}"
    );

    // Only a 2xx counts: a 3xx and a 4xx are failures too.
    for (code, expected_attempts) in [(302, 2), (404, 3)] {
        database
            .get()
            .await
            .unwrap()
            .execute(
                "UPDATE recording_upload_outbox SET next_attempt_at = now() WHERE call_id = $1::text::uuid",
                &[&call],
            )
            .await
            .unwrap();
        let receiver = Receiver::start(move |_| Reply::Status(code)).await;
        recording_delivery::set_deployment(
            database,
            &world.operator,
            Some(&key()),
            &PrivateNetworks::none(),
            &DeploymentSettings {
                url: receiver.url(),
                token: None,
                organisations_may_set_their_own: None,
            },
        )
        .await
        .unwrap();
        steady.send_due().await.unwrap();
        let (state, attempts, _, status) = state_of(database, &call).await;
        assert_eq!(
            (state.as_str(), attempts, status),
            ("due", expected_attempts, Some(i32::from(code)))
        );
    }

    // The receiver comes back.
    let back = Receiver::start(|_| Reply::Status(204)).await;
    recording_delivery::set_deployment(
        database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: back.url(),
            token: None,
            organisations_may_set_their_own: None,
        },
    )
    .await
    .unwrap();
    database
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE recording_upload_outbox SET next_attempt_at = now() WHERE call_id = $1::text::uuid",
            &[&call],
        )
        .await
        .unwrap();
    assert_eq!(steady.send_due().await.unwrap().delivered, 1);
    assert_eq!(state_of(database, &call).await.0, "delivered");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_receiver_that_never_answers_is_a_timeout_and_the_call_is_tried_again() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Silence).await;
    deployment_receiver(&world, &receiver.url()).await;
    let call = a_due_call(&world, "silent@example.invalid", 1).await;
    let impatient = worker(
        database,
        Policy {
            request_deadline: Duration::from_millis(300),
            ..Policy::default()
        },
    );
    assert_eq!(impatient.send_due().await.unwrap().delivered, 0);
    let (state, attempts, error, status) = state_of(database, &call).await;
    assert_eq!((state.as_str(), attempts, status), ("due", 1, None));
    assert!(error.unwrap().contains("did not answer"));
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_is_dead_after_eight_attempts_and_kept_and_never_holds_up_the_next_one() {
    let world = set_up().await;
    let database = &world.test.database;
    let failing_call = Arc::new(Mutex::new(String::new()));
    let which = Arc::clone(&failing_call);
    let receiver = Receiver::start(move |request| {
        let body = String::from_utf8_lossy(&request.body);
        if body.contains(&which.lock().unwrap().clone()) {
            Reply::Status(503)
        } else {
            Reply::Status(200)
        }
    })
    .await;
    deployment_receiver(&world, &receiver.url()).await;
    let failing = a_due_call(&world, "failing@example.invalid", 1).await;
    failing_call.lock().unwrap().clone_from(&failing);
    let fine = a_due_call(&world, "fine@example.invalid", 1).await;

    let pass = worker(database, immediate()).send_due().await.unwrap();
    assert_eq!(pass.delivered, 1, "the other call went through");
    assert_eq!(
        pass.taken_up, 9,
        "eight attempts at the failing call and one at the other"
    );
    let (state, attempts, error, status) = state_of(database, &failing).await;
    assert_eq!((state.as_str(), attempts, status), ("dead", 8, Some(503)));
    assert!(error.unwrap().contains("503"));
    assert_eq!(state_of(database, &fine).await.0, "delivered");
    assert_eq!(
        rows(database).await,
        2,
        "a dead row is kept, unlike the voicemail outbox's"
    );
    // Dead means not taken again.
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn several_workers_at_once_send_each_call_exactly_once() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url()).await;
    let mut calls = Vec::new();
    for index in 0..60 {
        calls.push(a_due_call(&world, &format!("many-{index}@example.invalid"), 1).await);
    }
    // Eight workers, as eight nodes would be, each taking whatever is due until nothing is.
    let mut running = Vec::new();
    for _ in 0..8 {
        let worker = worker(database, Policy::default());
        running.push(tokio::spawn(async move { worker.send_due().await }));
    }
    let mut delivered = 0;
    for handle in running {
        delivered += handle.await.unwrap().unwrap().delivered;
    }
    assert_eq!(delivered, 60);
    let sent = receiver.requests();
    assert_eq!(sent.len(), 60, "no call was sent twice");
    for call in &calls {
        let uploads = sent
            .iter()
            .filter(|request| String::from_utf8_lossy(&request.body).contains(call.as_str()))
            .count();
        assert_eq!(uploads, 1, "{call}");
        assert_eq!(state_of(database, call).await.0, "delivered");
    }
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_whose_audio_is_gone_is_dead_at_once_with_the_reason_and_the_next_call_still_goes() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url()).await;
    let no_audio = a_due_call(&world, "no-audio@example.invalid", 1).await;
    let fine = a_due_call(&world, "fine-control@example.invalid", 1).await;
    database
        .get()
        .await
        .unwrap()
        .execute(
            "DELETE FROM call_recordings WHERE call_id = $1::text::uuid",
            &[&no_audio],
        )
        .await
        .unwrap();
    let pass = worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!((pass.taken_up, pass.delivered), (2, 1));
    let (state, attempts, error, _) = state_of(database, &no_audio).await;
    assert_eq!(
        (state.as_str(), attempts),
        ("dead", 1),
        "not retried: trying again changes nothing"
    );
    assert!(error.unwrap().contains("no stored audio"));
    assert_eq!(state_of(database, &fine).await.0, "delivered");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_whose_receiver_was_removed_is_dead_at_once_and_goes_when_one_is_back_and_it_is_resent()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url()).await;
    let call = a_due_call(&world, "no-receiver@example.invalid", 1).await;
    recording_delivery::clear_deployment(database, &world.operator)
        .await
        .unwrap();
    let pass = worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!(pass.delivered, 0);
    let (state, attempts, error, _) = state_of(database, &call).await;
    assert_eq!((state.as_str(), attempts), ("dead", 1));
    assert!(error.unwrap().contains("no receiver"));
    assert!(receiver.requests().is_empty());

    // The control: with a receiver back and a resend, the same call is delivered.
    deployment_receiver(&world, &receiver.url()).await;
    recording_upload::resend(database, &world.tenant, &call)
        .await
        .unwrap();
    assert_eq!(
        worker(database, Policy::default())
            .send_due()
            .await
            .unwrap()
            .delivered,
        1
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_plain_http_receiver_off_loopback_is_sent_to_only_inside_a_private_network_the_operator_named()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url()).await;
    let call = a_due_call(&world, "private@example.invalid", 1).await;
    // Move the receiver to a private address nothing listens on.
    database
        .get()
        .await
        .unwrap()
        .execute(
            "UPDATE deployment_recording_delivery SET url = 'http://10.9.9.9:9/in'",
            &[],
        )
        .await
        .unwrap();
    let fast = Policy {
        request_deadline: Duration::from_millis(300),
        ..Policy::default()
    };

    // No network named: refused before anything is sent, and dead at once with the reason.
    worker(database, fast).send_due().await.unwrap();
    let (state, _, error, _) = state_of(database, &call).await;
    assert_eq!(state, "dead");
    assert!(error.unwrap().contains("plain http://"));

    // Named: the credential is allowed onto the network, so an attempt is made (nothing answers there, so it
    // fails and is retried) instead of being refused as unprotected.
    recording_upload::resend(database, &world.tenant, &call)
        .await
        .unwrap();
    let named = Worker::new(
        database.clone(),
        Some(Arc::new(key())),
        Arc::new(PrivateNetworks::parse(&["10.9.0.0/16"]).unwrap()),
        fast,
    );
    named.send_due().await.unwrap();
    let (state, attempts, error, _) = state_of(database, &call).await;
    assert_eq!((state.as_str(), attempts), ("due", 1));
    let error = error.unwrap();
    assert!(!error.contains("credential cannot be sent"), "{error}");
    world.test.finish().await.expect("cleanup");
}

// ── resend and retention ─────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_dead_or_delivered_call_can_be_sent_again_and_a_queued_one_or_one_without_audio_cannot() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|_| Reply::Status(200)).await;
    deployment_receiver(&world, &receiver.url()).await;
    let call = a_due_call(&world, "resend@example.invalid", 1).await;

    // Queued: refused, with a reason.
    let refused = recording_upload::resend(database, &world.tenant, &call).await;
    assert!(
        matches!(refused, Err(Error::Conflict(ref reason)) if reason.contains("still queued")),
        "{refused:?}"
    );

    worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!(state_of(database, &call).await.0, "delivered");
    // The control for the refusal above: delivered can be sent again.
    recording_upload::resend(database, &world.tenant, &call)
        .await
        .unwrap();
    let (state, attempts, error, status) = state_of(database, &call).await;
    assert_eq!(
        (state.as_str(), attempts, error, status),
        ("due", 0, None, None)
    );
    worker(database, Policy::default())
        .send_due()
        .await
        .unwrap();
    assert_eq!(
        receiver.requests().len(),
        2,
        "the receiver was sent it again"
    );

    // Another organisation's call is not found.
    let other = tenants::create(
        database,
        &world.operator,
        &Organisation {
            name: "Other Office".to_owned(),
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
    .unwrap();
    assert!(matches!(
        recording_upload::resend(database, &other, &call).await,
        Err(Error::NotFound(_))
    ));
    assert!(
        recording_upload::list(database, &other, None, 10)
            .await
            .unwrap()
            .is_empty()
    );

    // Retention removed the audio: refused with that reason.
    database
        .get()
        .await
        .unwrap()
        .execute("DELETE FROM call_recordings", &[])
        .await
        .unwrap();
    let removed = recording_upload::resend(database, &world.tenant, &call).await;
    assert!(
        matches!(removed, Err(Error::Conflict(ref reason)) if reason.contains("retention")),
        "{removed:?}"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_list_is_the_organisations_own_and_can_be_narrowed_by_state() {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|request| {
        if String::from_utf8_lossy(&request.body).contains("dead-one") {
            Reply::Status(500)
        } else {
            Reply::Status(200)
        }
    })
    .await;
    deployment_receiver(&world, &receiver.url()).await;
    let delivered = a_due_call(&world, "delivered-one@example.invalid", 1).await;
    let dead = a_due_call(&world, "dead-one@example.invalid", 1).await;
    let waiting = a_call(&world, "waiting-one@example.invalid", 1).await;
    worker(database, immediate()).send_due().await.unwrap();

    let all = recording_upload::list(database, &world.tenant, None, 100)
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    for (state, expected) in [
        (State::Delivered, &delivered),
        (State::Dead, &dead),
        (State::AwaitingRecordings, &waiting),
    ] {
        let narrowed = recording_upload::list(database, &world.tenant, Some(state), 100)
            .await
            .unwrap();
        assert_eq!(narrowed.len(), 1, "{state:?}");
        assert_eq!(&narrowed[0].call_id, expected);
    }
    assert!(
        recording_upload::list(database, &world.tenant, Some(State::Due), 100)
            .await
            .unwrap()
            .is_empty()
    );
    let counts = recording_upload::counts(database).await.unwrap();
    assert_eq!(
        (counts.due, counts.awaiting_recordings, counts.dead),
        (0, 1, 1)
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_sweep_removes_delivered_uploads_after_a_week_and_dead_ones_after_the_recording_retention()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let receiver = Receiver::start(|request| {
        if String::from_utf8_lossy(&request.body).contains("sweep-dead") {
            Reply::Status(500)
        } else {
            Reply::Status(200)
        }
    })
    .await;
    deployment_receiver(&world, &receiver.url()).await;
    a_due_call(&world, "sweep-delivered@example.invalid", 1).await;
    a_due_call(&world, "sweep-dead@example.invalid", 1).await;
    worker(database, immediate()).send_due().await.unwrap();
    assert_eq!(rows(database).await, 2);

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
    let now = jiff::Timestamp::now();
    // Six days on: a delivered upload is still kept (the control for the removal below).
    let six_days = now + jiff::SignedDuration::from_hours(6 * 24);
    assert_eq!(
        recording_upload::prune(database, &node, 30, six_days)
            .await
            .unwrap(),
        Some(0)
    );
    // Eight days on: the delivered one goes, the dead one stays inside the 30 day recording retention.
    let eight_days = now + jiff::SignedDuration::from_hours(8 * 24);
    assert_eq!(
        recording_upload::prune(database, &node, 30, eight_days)
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(rows(database).await, 1);
    let dead = recording_upload::list(database, &world.tenant, Some(State::Dead), 10)
        .await
        .unwrap();
    assert_eq!(dead.len(), 1);
    // Thirty-one days on: the dead one goes too.
    let past_retention = now + jiff::SignedDuration::from_hours(31 * 24);
    assert_eq!(
        recording_upload::prune(database, &node, 30, past_retention)
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(rows(database).await, 0);
    // A node that does not hold the lease sweeps nothing.
    let other = instances::register(
        database,
        &instances::NodeId::parse("pbx-node-b").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .unwrap();
    assert_eq!(
        recording_upload::prune(database, &other, 30, past_retention)
            .await
            .unwrap(),
        None
    );
    world.test.finish().await.expect("cleanup");
}

// ── the settings ─────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_signing_secret_is_shown_once_sealed_at_rest_and_never_in_any_view() {
    let world = set_up().await;
    let database = &world.test.database;
    let written = recording_delivery::set_deployment(
        database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: "https://receiver.example.com/in".to_owned(),
            token: Some("a-bearer-token".to_owned()),
            organisations_may_set_their_own: None,
        },
    )
    .await
    .unwrap();
    let secret = written.signing_secret.clone().expect("shown on creation");
    assert_eq!(secret.len(), 64);
    assert!(written.settings.has_token && written.settings.has_signing_secret);

    // Sealed at rest: neither plaintext is in the row.
    let row = database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT token, signing_secret FROM deployment_recording_delivery",
            &[],
        )
        .await
        .unwrap();
    let (sealed_token, sealed_secret): (Vec<u8>, Vec<u8>) = (row.get(0), row.get(1));
    for (sealed, plain) in [
        (&sealed_token, "a-bearer-token"),
        (&sealed_secret, secret.as_str()),
    ] {
        assert!(
            !sealed
                .windows(plain.len())
                .any(|window| window == plain.as_bytes())
        );
    }
    // And opens, for a send, under the right key only.
    let connection = database.get().await.unwrap();
    let receiver = recording_delivery::resolve(&*connection, Some(&key()), &world.tenant)
        .await
        .unwrap()
        .expect("a receiver");
    assert_eq!(
        (receiver.token(), receiver.signing_secret()),
        ("a-bearer-token", secret.as_str())
    );
    assert!(
        recording_delivery::resolve(&*connection, Some(&MasterKey::new([8; 32])), &world.tenant)
            .await
            .is_err(),
        "another master key opens nothing"
    );

    // Not in any view, and a later write without a token shows no secret.
    let later = recording_delivery::set_deployment(
        database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: "https://other.example.com/in".to_owned(),
            token: None,
            organisations_may_set_their_own: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(later.signing_secret, None, "shown once, on creation");
    let view = serde_json::to_string(&recording_delivery::deployment(&*connection).await.unwrap())
        .unwrap();
    let organisation = serde_json::to_string(
        &recording_delivery::organisation(&*connection, &world.tenant)
            .await
            .unwrap(),
    )
    .unwrap();
    for text in [
        &view,
        &organisation,
        &serde_json::to_string(&later).unwrap(),
    ] {
        assert!(
            !text.contains(&secret) && !text.contains("a-bearer-token"),
            "{text}"
        );
    }
    // The token was kept across that write.
    assert_eq!(
        recording_delivery::resolve(&*connection, Some(&key()), &world.tenant)
            .await
            .unwrap()
            .unwrap()
            .token(),
        "a-bearer-token"
    );

    // A rotation shows a new one, once, and the old one is no longer the key.
    let rotated =
        recording_delivery::rotate_deployment_secret(database, &world.operator, Some(&key()))
            .await
            .unwrap();
    let fresh = rotated.signing_secret.expect("shown on rotation");
    assert_ne!(fresh, secret);
    assert_eq!(
        recording_delivery::resolve(&*connection, Some(&key()), &world.tenant)
            .await
            .unwrap()
            .unwrap()
            .signing_secret(),
        fresh
    );
    // Without a master key nothing is stored.
    let refused =
        recording_delivery::rotate_deployment_secret(database, &world.operator, None).await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_own_receiver_wins_where_the_operator_allows_it_and_is_off_where_it_does_not()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let tenant = &world.tenant;
    deployment_receiver(&world, "https://deployment.example.com/in").await;
    let own = OrganisationSettings {
        url: "https://own.example.com/in".to_owned(),
        token: Some("own-token".to_owned()),
        enabled: None,
    };
    let actor = Actor::Operator(&world.operator);
    let written = recording_delivery::set_organisation(
        database,
        actor,
        tenant,
        Some(&key()),
        &PrivateNetworks::none(),
        &own,
    )
    .await
    .unwrap();
    assert_eq!(written.signing_secret.as_ref().map(String::len), Some(64));
    assert_eq!(written.settings.in_use, Source::Organisation);
    let connection = database.get().await.unwrap();
    let resolved = recording_delivery::resolve(&*connection, Some(&key()), tenant)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (resolved.url.as_str(), resolved.token(), resolved.source),
        (
            "https://own.example.com/in",
            "own-token",
            Source::Organisation
        )
    );

    // The operator forbids it: the organisation's receiver is treated as off, and the operator's is used.
    recording_delivery::set_deployment(
        database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: "https://deployment.example.com/in".to_owned(),
            token: None,
            organisations_may_set_their_own: Some(false),
        },
    )
    .await
    .unwrap();
    let view = recording_delivery::organisation(&*connection, tenant)
        .await
        .unwrap();
    assert_eq!(
        (view.in_use, view.organisations_may_set_their_own),
        (Source::Deployment, false)
    );
    assert_eq!(
        recording_delivery::resolve(&*connection, Some(&key()), tenant)
            .await
            .unwrap()
            .unwrap()
            .source,
        Source::Deployment
    );
    // And it cannot set one while forbidden (the control is the write above, allowed).
    let refused = recording_delivery::set_organisation(
        database,
        actor,
        tenant,
        Some(&key()),
        &PrivateNetworks::none(),
        &own,
    )
    .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");

    // Allowed again, and disabled: back to the operator's, the organisation's kept.
    recording_delivery::set_deployment(
        database,
        &world.operator,
        Some(&key()),
        &PrivateNetworks::none(),
        &DeploymentSettings {
            url: "https://deployment.example.com/in".to_owned(),
            token: None,
            organisations_may_set_their_own: Some(true),
        },
    )
    .await
    .unwrap();
    let disabled = recording_delivery::set_organisation(
        database,
        actor,
        tenant,
        Some(&key()),
        &PrivateNetworks::none(),
        &OrganisationSettings {
            url: own.url.clone(),
            token: None,
            enabled: Some(false),
        },
    )
    .await
    .unwrap();
    assert_eq!(disabled.signing_secret, None);
    assert_eq!(disabled.settings.in_use, Source::Deployment);
    assert!(
        disabled
            .settings
            .own
            .is_some_and(|own| !own.enabled && own.has_token)
    );

    // Removing it removes its secrets, and with no operator receiver either nothing is sent anywhere.
    recording_delivery::remove_organisation(database, actor, tenant)
        .await
        .unwrap();
    recording_delivery::clear_deployment(database, &world.operator)
        .await
        .unwrap();
    assert!(
        recording_delivery::resolve(&*connection, Some(&key()), tenant)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        recording_delivery::organisation(&*connection, tenant)
            .await
            .unwrap()
            .in_use,
        Source::None
    );
    // A call recorded now is not queued, which is what "nowhere" means.
    a_call(&world, "nowhere@example.invalid", 1).await;
    assert_eq!(rows(database).await, 0);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn settings_changes_are_audited_without_a_secret_in_the_entry() {
    let world = set_up().await;
    let database = &world.test.database;
    let secret = deployment_receiver(&world, "https://receiver.example.com/in").await;
    recording_delivery::rotate_deployment_secret(database, &world.operator, Some(&key()))
        .await
        .unwrap();
    let rows = database
        .get()
        .await
        .unwrap()
        .query(
            "SELECT action, subject FROM audit_log WHERE action LIKE 'deployment_recording_delivery.%'
             ORDER BY id",
            &[],
        )
        .await
        .unwrap();
    let entries: Vec<(String, String)> = rows.iter().map(|row| (row.get(0), row.get(1))).collect();
    assert_eq!(entries[0].0, "deployment_recording_delivery.set");
    assert_eq!(
        entries[1].0,
        "deployment_recording_delivery.rotate_signing_secret"
    );
    assert!(entries.iter().all(|(_, subject)| !subject.contains(&secret) && !subject.contains("deployment-token")));
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn applying_the_same_files_twice_writes_once_and_a_changed_secret_is_seen() {
    use siphon_pbx_core::recording_delivery::WantedDeployment;
    let world = set_up().await;
    let database = &world.test.database;
    let wanted = WantedDeployment {
        url: "https://receiver.example.com/in".to_owned(),
        token: "applied-token".to_owned(),
        signing_secret: "0123456789abcdef0123456789abcdef0123".to_owned(),
        organisations_may_set_their_own: Some(false),
    };
    let check = recording_delivery::apply_deployment(
        database,
        &world.operator,
        Some(&key()),
        &wanted,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        check.changed,
        [
            "url",
            "token",
            "signing_secret",
            "organisations_may_set_their_own"
        ]
    );
    assert!(!check.written, "--check writes nothing");
    let first = recording_delivery::apply_deployment(
        database,
        &world.operator,
        Some(&key()),
        &wanted,
        true,
    )
    .await
    .unwrap();
    assert!(first.written);
    let again = recording_delivery::apply_deployment(
        database,
        &world.operator,
        Some(&key()),
        &wanted,
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        (again.changed.len(), again.written),
        (0, false),
        "idempotent"
    );
    let audited: i64 = database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT count(*) FROM audit_log WHERE action = 'deployment_recording_delivery.set'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(audited, 1, "the second apply recorded nothing");
    let rotated = WantedDeployment {
        signing_secret: "fedcba9876543210fedcba9876543210fedc".to_owned(),
        ..wanted
    };
    let third = recording_delivery::apply_deployment(
        database,
        &world.operator,
        Some(&key()),
        &rotated,
        true,
    )
    .await
    .unwrap();
    assert_eq!(third.changed, ["signing_secret"]);
    let connection = database.get().await.unwrap();
    assert_eq!(
        recording_delivery::resolve(&*connection, Some(&key()), &world.tenant)
            .await
            .unwrap()
            .unwrap()
            .signing_secret(),
        "fedcba9876543210fedcba9876543210fedc"
    );
    world.test.finish().await.expect("cleanup");
}
