//! Storage against a real Postgres: migrations and their rolling-upgrade gates, setup and sign-in,
//! every kind of configuration, and flows from draft to live version and back.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use siphon_pbx_core::error::Error;
use siphon_pbx_core::extensions::{self, Extension, ExtensionUpdate};
use siphon_pbx_core::flows::{self, PublishOutcome};
use siphon_pbx_core::mailboxes::{self, MailboxSettings};
use siphon_pbx_core::migrate::{MIGRATIONS, Migration, MigrationError, migrate};
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::schedules::{self, OverrideRequest};
use siphon_pbx_core::setup::{self, ExtensionRange, NewAdministrator, Setup};
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::toggles::{self, ToggleSettings};
use siphon_pbx_core::{TenantId, UserId, directory, instances, prompts, queues, sessions};
use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, NodeId, PromptId, QueueId, ScheduleId};
use siphon_pbx_flow::model::{Block, Edge, Flow, Inbound, Node, Position, RingExtension, port};
use siphon_pbx_flow::queue::{QueueMember, QueueSettings, QueueStrategy};
use siphon_pbx_flow::schedule::{OverrideReset, Schedule, ScheduleOutcome, ZoneName};

const PASSWORD: &str = "correct horse battery staple";

fn setup_request() -> Setup {
    Setup {
        organisation: Organisation {
            name: "Example Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").unwrap(),
        },
        administrator: NewAdministrator {
            name: "Alex Morgan".to_owned(),
            email: "admin@example.com".to_owned(),
            password: PASSWORD.to_owned(),
        },
        extensions: Some(ExtensionRange {
            first: "201".to_owned(),
            count: 4,
            names: vec!["Alex Morgan".to_owned(), "Sam Carter".to_owned()],
        }),
    }
}

async fn set_up() -> (TestDatabase, TenantId, UserId) {
    let test = TestDatabase::migrated().await.expect("test database");
    let (tenant, user) = setup::complete(&test.database, &setup_request())
        .await
        .expect("setup");
    (test, tenant, user)
}

/// A WAV file of `milliseconds` of silence at 8 kHz mono, built from the RIFF layout.
fn wav(milliseconds: u32) -> Vec<u8> {
    let data_len = milliseconds * 16;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0, data_len as usize));
    bytes
}

fn ring_flow(name: &str, number: &str, extension: &str) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec![number.to_owned()],
                }),
            },
            Node {
                id: NodeId::from("ring"),
                position: Position::default(),
                label: None,
                block: Block::RingExtension(RingExtension {
                    extension: ExtensionId::from(extension),
                    timeout_secs: 20,
                }),
            },
            Node {
                id: NodeId::from("bye"),
                position: Position::default(),
                label: None,
                block: Block::HangUp,
            },
        ],
        edges: [
            ("inbound", port::NEXT, "ring"),
            ("ring", port::NO_ANSWER, "bye"),
            ("ring", port::BUSY, "bye"),
            ("ring", port::UNAVAILABLE, "bye"),
        ]
        .into_iter()
        .map(|(from, port, to)| Edge {
            from: NodeId::from(from),
            port: port.into(),
            to: NodeId::from(to),
        })
        .collect(),
    }
}

fn migration(
    version: i32,
    name: &'static str,
    compatible_from: i32,
    sql: &'static str,
) -> Migration {
    Migration {
        version,
        name,
        compatible_from,
        sql,
    }
}

#[tokio::test]
async fn migrations_apply_once() {
    let test = TestDatabase::empty().await.expect("test database");
    let mut connection = test.database.get().await.expect("connection");
    let first = migrate(&mut connection, MIGRATIONS).await.expect("migrate");
    assert_eq!(first.applied, vec![1]);
    let second = migrate(&mut connection, MIGRATIONS)
        .await
        .expect("migrate again");
    assert!(second.applied.is_empty());
    assert_eq!(second.schema_version, 1);
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_older_release_runs_against_expanded_schemas_but_not_contracted_ones() {
    let test = TestDatabase::empty().await.expect("test database");
    let mut connection = test.database.get().await.expect("connection");
    let one = migration(1, "initial", 1, MIGRATIONS[0].sql);
    let expanding = migration(2, "add notes", 1, "CREATE TABLE notes (id integer)");
    migrate(&mut connection, &[one, expanding])
        .await
        .expect("new release migrates");
    // The old release knows only migration 1; migration 2 declared it still works.
    migrate(&mut connection, &[one])
        .await
        .expect("old release still starts");

    let contracting = migration(3, "drop notes", 3, "DROP TABLE notes");
    migrate(&mut connection, &[one, expanding, contracting])
        .await
        .expect("newest release migrates");
    let refused = migrate(&mut connection, &[one]).await.expect_err("too new");
    assert!(
        matches!(
            refused,
            MigrationError::TooNew {
                applied: 3,
                needs: 3,
                known: 1
            }
        ),
        "{refused}"
    );
    let renamed = migration(2, "something else", 1, "");
    let diverged = migrate(&mut connection, &[one, renamed])
        .await
        .expect_err("diverged");
    assert!(
        matches!(diverged, MigrationError::Diverged { version: 2, .. }),
        "{diverged}"
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_contracting_migration_waits_for_older_instances_to_stop() {
    let test = TestDatabase::migrated().await.expect("test database");
    let old = instances::register(&test.database, "0.1.0", 1)
        .await
        .expect("register");
    let mut connection = test.database.get().await.expect("connection");
    let one = migration(1, "initial", 1, MIGRATIONS[0].sql);

    let expanding = migration(2, "add notes", 1, "CREATE TABLE notes (id integer)");
    migrate(&mut connection, &[one, expanding])
        .await
        .expect("an expanding migration runs next to the old release");

    let contracting = migration(3, "drop notes", 2, "DROP TABLE notes");
    let blocked = migrate(&mut connection, &[one, expanding, contracting])
        .await
        .expect_err("the old release is still running");
    assert!(
        matches!(
            &blocked,
            MigrationError::OlderInstancesRunning {
                version: 3,
                oldest: 1,
                needs: 2,
                ..
            }
        ),
        "{blocked}"
    );
    assert!(blocked.to_string().contains("release 0.1.0 (schema 1)"));
    let running = instances::running(&test.database).await.expect("running");
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].release, "0.1.0");

    instances::deregister(&test.database, &old)
        .await
        .expect("old release stops");
    let report = migrate(&mut connection, &[one, expanding, contracting])
        .await
        .expect("nothing in the way any more");
    assert_eq!(report.applied, vec![3]);
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn setup_happens_once_and_signs_the_administrator_in() {
    let test = TestDatabase::migrated().await.expect("test database");
    assert!(!setup::is_complete(&test.database).await.expect("status"));
    let (tenant, user) = setup::complete(&test.database, &setup_request())
        .await
        .expect("setup");
    assert!(setup::is_complete(&test.database).await.expect("status"));
    let again = setup::complete(&test.database, &setup_request()).await;
    assert!(matches!(again, Err(Error::Conflict(_))));

    let organisation = organisation::get(&test.database, &tenant)
        .await
        .expect("organisation");
    assert_eq!(organisation.name, "Example Office");
    let created = extensions::list(&test.database, &tenant)
        .await
        .expect("extensions");
    let names: Vec<&str> = created
        .iter()
        .map(|extension| extension.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "Alex Morgan",
            "Sam Carter",
            "Extension 203",
            "Extension 204"
        ]
    );

    let wrong = sessions::sign_in(&test.database, "admin@example.com", "not the password")
        .await
        .expect("sign in");
    assert!(wrong.is_none());
    let unknown = sessions::sign_in(&test.database, "nobody@example.com", PASSWORD)
        .await
        .expect("sign in");
    assert!(unknown.is_none());
    let session = sessions::sign_in(&test.database, " Admin@Example.com", PASSWORD)
        .await
        .expect("sign in")
        .expect("signed in");
    let signed_in = sessions::user(&test.database, &session.token)
        .await
        .expect("lookup")
        .expect("valid session");
    assert_eq!(signed_in.user_id, user);
    assert_eq!(signed_in.tenant_id, tenant);
    sessions::end(&test.database, &session.token)
        .await
        .expect("sign out");
    assert!(
        sessions::user(&test.database, &session.token)
            .await
            .expect("lookup")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn extensions_are_unique_and_kept_while_a_flow_rings_them() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let duplicate = extensions::create(
        database,
        &tenant,
        &Extension {
            number: ExtensionId::from("201"),
            name: "Again".to_owned(),
        },
    )
    .await;
    assert!(matches!(duplicate, Err(Error::Conflict(_))));
    let renamed = extensions::update(
        database,
        &tenant,
        &ExtensionId::from("203"),
        &ExtensionUpdate {
            name: "Robin Hale".to_owned(),
        },
    )
    .await
    .expect("rename");
    assert_eq!(renamed.name, "Robin Hale");

    let flow = flows::create(database, &tenant, "Main line")
        .await
        .expect("flow");
    flows::save_draft(
        database,
        &tenant,
        &flow.summary.id,
        1,
        &ring_flow("Main line", "+15550100", "203"),
    )
    .await
    .expect("save");
    let refused = extensions::delete(database, &tenant, &ExtensionId::from("203")).await;
    match refused {
        Err(Error::Conflict(message)) => {
            assert!(
                message.contains("the draft of flow \u{201c}Main line\u{201d}"),
                "{message}"
            );
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    extensions::delete(database, &tenant, &ExtensionId::from("204"))
        .await
        .expect("an unused extension goes");
    assert!(matches!(
        extensions::delete(database, &tenant, &ExtensionId::from("204")).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn prompts_keep_their_audio_and_length() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let audio = wav(2500);
    let prompt = prompts::create(database, &tenant, "Welcome", &audio)
        .await
        .expect("upload");
    assert_eq!(prompt.duration_ms, 2500);
    assert_eq!(prompt.size_bytes, audio.len() as u64);
    assert_eq!(
        prompts::audio(database, &tenant, &prompt.id)
            .await
            .expect("audio"),
        audio
    );
    let not_wav = prompts::create(database, &tenant, "Bad", b"ID3 not a wav").await;
    assert!(matches!(not_wav, Err(Error::Invalid(_))));
    let same_name = prompts::create(database, &tenant, "Welcome", &audio).await;
    assert!(matches!(same_name, Err(Error::Conflict(_))));

    let mailbox = mailboxes::create(
        database,
        &tenant,
        &MailboxSettings {
            name: "General".to_owned(),
            greeting: Some(prompt.id.clone()),
            max_message_secs: Some(120),
        },
    )
    .await
    .expect("mailbox");
    match prompts::delete(database, &tenant, &prompt.id).await {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("mailbox \u{201c}General\u{201d}"))
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    mailboxes::delete(database, &tenant, &mailbox.id)
        .await
        .expect("mailbox goes");
    prompts::delete(database, &tenant, &prompt.id)
        .await
        .expect("prompt goes");
    assert!(matches!(
        prompts::audio(database, &tenant, &PromptId::from("not-a-uuid")).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_directory_sees_everything_a_flow_can_name() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let prompt = prompts::create(database, &tenant, "Hold", &wav(4000))
        .await
        .expect("prompt");
    let schedule: Schedule = serde_json::from_str(
        r#"{ "name": "Office hours", "time_zone": "Europe/Amsterdam",
             "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }"#,
    )
    .unwrap();
    let schedule = schedules::create(database, &tenant, &schedule)
        .await
        .expect("schedule");
    let now = "2026-09-16T15:00:00Z".parse().unwrap();
    let forced = schedules::set_override(
        database,
        &tenant,
        &schedule.id,
        OverrideRequest {
            forced: ScheduleOutcome::Outside,
            reset: OverrideReset::Manual,
        },
        now,
    )
    .await
    .expect("override");
    assert_eq!(
        schedules::status(&forced, now).outcome,
        ScheduleOutcome::Outside
    );
    let toggle = toggles::create(
        database,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: true,
        },
    )
    .await
    .expect("toggle");
    let queue = queues::create(
        database,
        &tenant,
        &QueueSettings {
            name: "Sales".to_owned(),
            strategy: QueueStrategy::LeastRecent,
            max_wait_secs: 180,
            join_when_empty: true,
            leave_when_empty: false,
            hold_music: Some(prompt.id.clone()),
            announcements: None,
            agent_ring_secs: 20,
            agent_retry_secs: 5,
            wrap_up_secs: 15,
            members: vec![QueueMember {
                extension: ExtensionId::from("201"),
                priority: 1,
                dynamic: false,
            }],
        },
    )
    .await
    .expect("queue");

    let seen = directory::load(database, &tenant).await.expect("directory");
    assert!(seen.has_extension(&ExtensionId::from("202")));
    assert!(!seen.extension_available(&ExtensionId::from("202")));
    assert_eq!(seen.prompt_duration_ms(&prompt.id), Some(4000));
    assert!(
        seen.schedule(&ScheduleId::from(schedule.id.as_str()))
            .is_some()
    );
    assert!(seen.schedule_override(&schedule.id).is_some());
    assert!(seen.toggle_on(&toggle.id));
    assert_eq!(
        seen.queue(&queue.id).map(|settings| settings.name.as_str()),
        Some("Sales")
    );

    match extensions::delete(database, &tenant, &ExtensionId::from("201")).await {
        Err(Error::Conflict(message)) => assert!(message.contains("queue \u{201c}Sales\u{201d}")),
        other => panic!("expected a conflict, got {other:?}"),
    }
    let mut stranger = queue.settings.clone();
    stranger.members[0].extension = ExtensionId::from("999");
    assert!(matches!(
        queues::update(database, &tenant, &queue.id, &stranger).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        queues::get(
            database,
            &tenant,
            &QueueId::from("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b")
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        mailboxes::update(
            database,
            &tenant,
            &MailboxId::from("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
            &MailboxSettings {
                name: "Nobody".to_owned(),
                greeting: None,
                max_message_secs: None,
            }
        )
        .await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_flow_goes_from_draft_to_live_and_back() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let created = flows::create(database, &tenant, "Main line")
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    assert_eq!(created.summary.revision, 1);
    assert!(created.summary.draft_changed);

    let seen = directory::load(database, &tenant).await.expect("directory");
    match flows::publish(database, &tenant, &id, 1, &user, &seen)
        .await
        .expect("publish")
    {
        PublishOutcome::Refused { validation } => assert!(!validation.is_publishable()),
        other => panic!("the starter has no number, got {other:?}"),
    }

    let saved = flows::save_draft(
        database,
        &tenant,
        &id,
        1,
        &ring_flow("Main line", "+15550100", "201"),
    )
    .await
    .expect("save");
    assert_eq!(saved.summary.revision, 2);
    let stale = flows::save_draft(
        database,
        &tenant,
        &id,
        1,
        &ring_flow("Main line", "+15550100", "202"),
    )
    .await;
    assert!(matches!(stale, Err(Error::Conflict(_))));

    match flows::publish(database, &tenant, &id, 2, &user, &seen)
        .await
        .expect("publish")
    {
        PublishOutcome::Published { version, .. } => assert_eq!(version, 1),
        other => panic!("expected version 1, got {other:?}"),
    }
    let listed = flows::list(database, &tenant).await.expect("list");
    assert_eq!(listed[0].live_version, Some(1));
    assert_eq!(listed[0].numbers, vec!["+15550100"]);
    assert!(!listed[0].draft_changed);

    // A second flow cannot take the same number.
    let other = flows::create(database, &tenant, "Support line")
        .await
        .expect("flow");
    flows::save_draft(
        database,
        &tenant,
        &other.summary.id,
        1,
        &ring_flow("Support line", "+15550100", "202"),
    )
    .await
    .expect("save");
    match flows::publish(database, &tenant, &other.summary.id, 2, &user, &seen).await {
        Err(Error::Conflict(message)) => {
            assert!(
                message.contains("already leads to flow \u{201c}Main line\u{201d}"),
                "{message}"
            );
        }
        other => panic!("expected a conflict, got {other:?}"),
    }

    // Version 2 rings 202; rolling back makes version 1 live again.
    flows::save_draft(
        database,
        &tenant,
        &id,
        2,
        &ring_flow("Main line", "+15550100", "202"),
    )
    .await
    .expect("save");
    assert!(matches!(
        flows::publish(database, &tenant, &id, 3, &user, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { version: 2, .. }
    ));
    let versions = flows::versions(database, &tenant, &id)
        .await
        .expect("versions");
    assert_eq!(
        versions
            .iter()
            .map(|version| version.version)
            .collect::<Vec<_>>(),
        vec![2, 1]
    );
    assert!(versions[0].live);
    assert_eq!(versions[0].published_by.as_deref(), Some("Alex Morgan"));
    let rolled_back = flows::make_live(database, &tenant, &id, 1, &seen)
        .await
        .expect("make live")
        .expect("still valid");
    assert_eq!(rolled_back.summary.live_version, Some(1));
    let first = flows::version(database, &tenant, &id, 1)
        .await
        .expect("version 1");
    assert!(
        matches!(&first.nodes[1].block, Block::RingExtension(ring) if ring.extension.as_str() == "201")
    );

    flows::delete(database, &tenant, &id).await.expect("delete");
    let freed = flows::publish(database, &tenant, &other.summary.id, 2, &user, &seen)
        .await
        .expect("publish");
    assert!(
        matches!(freed, PublishOutcome::Published { version: 1, .. }),
        "the number is free again"
    );
    test.finish().await.expect("cleanup");
}
