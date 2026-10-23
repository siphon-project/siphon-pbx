//! Storage against a real Postgres: migrations and their rolling-upgrade gates, setup and sign-in,
//! every kind of configuration, and flows from draft to live version and back.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use serde_json::{Value, json};
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::accounts::{self, PasswordChange, PasswordChanged, ResetFor};
use siphon_pbx_core::ai::providers::{
    self as providers, ApiKey, Capability, Hosting, ModelSettings, ProviderKind, ProviderSettings,
    VoiceSettings,
};
use siphon_pbx_core::ai::speech;
use siphon_pbx_core::ai::transcript::{Segment, Speaker, Transcript};
use siphon_pbx_core::api_tokens::{self, NewToken, Scope};
use siphon_pbx_core::audit::{self, Actor, AuditScope};
use siphon_pbx_core::brand_apply;
use siphon_pbx_core::branding;
use siphon_pbx_core::call_recordings;
use siphon_pbx_core::calls::{self, CallRecord};
use siphon_pbx_core::capture::attribution::{self, Attribution, ExchangeKind};
use siphon_pbx_core::capture::{self, CaptureScope, Packet, Peer};
use siphon_pbx_core::cose::Algorithm;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::extensions::{self, ExtensionUpdate, NewExtension};
use siphon_pbx_core::feature_codes::{self, FeatureAction, FeatureCodeSettings};
use siphon_pbx_core::flows::{self, PublishOutcome};
use siphon_pbx_core::hostnames::{self, Hostname, PublicAddress};
use siphon_pbx_core::invites;
use siphon_pbx_core::mail;
use siphon_pbx_core::mailboxes::{self, EmailDelivery, MailboxSettings};
use siphon_pbx_core::migrate::{
    MIGRATIONS, Migration, MigrationError, latest_version, migrate, schema_version,
};
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::passkeys::{self, Finished, PasskeyRefusal, RelyingParty};
use siphon_pbx_core::provisioning;
use siphon_pbx_core::references::{self, FlowUse};
use siphon_pbx_core::registrations::{self, AorBindings, Binding, TrunkReport, TrunkState};
use siphon_pbx_core::schedules::{self, OverrideRequest};
use siphon_pbx_core::seal::{self, Context, MasterKey};
use siphon_pbx_core::second_factor::{
    self, Completion, Confirmation, PasswordChecked, SecondStep, SignedIn, Status,
};
use siphon_pbx_core::sessions::NewSession;
use siphon_pbx_core::setup::{ExtensionRange, InvitedAdministrator, TenantSetup};
use siphon_pbx_core::smtp_sink::{self, SinkBehaviour, SmtpSink};
use siphon_pbx_core::tenants;
use siphon_pbx_core::testing::{SoftwareAuthenticator, TestDatabase};
use siphon_pbx_core::toggles::{self, ToggleSettings};
use siphon_pbx_core::transcripts;
use siphon_pbx_core::trunk_hosts;
use siphon_pbx_core::trunks::{
    self, Authentication, CarrierMedia, Direction, DiversionHeaders, Identification, Password,
    Transport, Trunk, TrunkMedia, TrunkSettings,
};
use siphon_pbx_core::users;
use siphon_pbx_core::views::{self, Viewing};
use siphon_pbx_core::voicemail;
use siphon_pbx_core::voicemail_email;
use siphon_pbx_core::wav;
use siphon_pbx_core::webauthn::Refusal;
use siphon_pbx_core::{
    AiModelId, AiProviderId, AiVoiceId, ApiTokenId, FlowId, PasskeyId, TenantId, TrunkId, UserId,
    base64url, directory, instances, leader, password, prompts, queues, sessions, sip_credentials,
    totp,
};
use siphon_pbx_flow::directory::{Directory, ExtensionState};
use siphon_pbx_flow::executor::{Outcome, Step, TraceEntry};
use siphon_pbx_flow::ids::{
    ExtensionId, MailboxId, NodeId, PortId, PromptId, QueueId, ScheduleId, ToggleId,
};
use siphon_pbx_flow::model::FlowDirection;
use siphon_pbx_flow::model::ToggleSetting;
use siphon_pbx_flow::model::{
    Announcement, Block, Edge, Flow, Inbound, Node, NumberRange, Override, Position, Reference,
    RingExtension, Voicemail, VoicemailTarget, port,
};
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::queue::{QueueMember, QueueSettings, QueueStrategy};
use siphon_pbx_flow::schedule::{
    OverrideReset, Schedule, ScheduleOutcome, ScheduleOverride, ZoneName,
};
use siphon_pbx_flow::validate::validate;
use tokio_postgres::error::SqlState;

const PASSWORD: &str = "correct horse battery staple";

/// The time these tests sign in at. Core functions are handed the time rather than reading the clock,
/// so a second factor's codes and expiries are checked at times the tests choose.
fn now() -> jiff::Timestamp {
    "2026-09-14T09:00:00Z".parse().unwrap()
}

/// `now` moved on by `seconds`.
fn later(seconds: i64) -> jiff::Timestamp {
    now()
        .checked_add(jiff::SignedDuration::from_secs(seconds))
        .unwrap()
}

/// The session a right password starts for an account without a second factor.
fn session_of(signed_in: SignedIn) -> NewSession {
    match signed_in {
        SignedIn::Session(session) => session,
        SignedIn::SecondFactor(_) => panic!("a second factor was asked for"),
    }
}

/// An organisation onboarded the way an operator does it: created, given a hostname, and set up by
/// its first administrator through an invite, with four extensions.
async fn set_up() -> (TestDatabase, TenantId, UserId) {
    set_up_on(TestDatabase::migrated().await.expect("test database")).await
}

/// The same organisation on a database migrated only as far as `version`, for a test that has to write
/// the way the release before a migration wrote and then run it. Safe for any `version` whose schema
/// still serves these calls: nothing here touches a table a later migration changes, except the
/// organisation's own creation, which `set_up_on` writes the way the release before wrote it.
async fn set_up_at(version: i32) -> (TestDatabase, TenantId, UserId) {
    set_up_on(
        TestDatabase::migrated_to(version)
            .await
            .expect("test database"),
    )
    .await
}

async fn set_up_on(test: TestDatabase) -> (TestDatabase, TenantId, UserId) {
    let database = &test.database;
    let issuer = SessionOperator {
        operator_id: operators::create_first(
            database,
            &operator("Robin Hale", "operator@example.com", PASSWORD),
        )
        .await
        .expect("operator"),
        name: "Robin Hale".to_owned(),
        email: "operator@example.com".to_owned(),
        via_token: None,
    };
    // Creating an organisation reads whether it starts with a flow to the operator's bot (0055, 0056), so on
    // a schema older than that its row is written directly, as the release before wrote it.
    let schema = schema_version(&*database.get().await.expect("connection"))
        .await
        .expect("version");
    let tenant = if schema >= 56 {
        tenants::create(database, &issuer, &amsterdam("Example Office"), &a_plan())
            .await
            .expect("organisation")
    } else {
        TenantId::new(
            database
                .get()
                .await
                .expect("connection")
                .query_one(
                    "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'Europe/Amsterdam')
                     RETURNING id::text",
                    &[],
                )
                .await
                .expect("organisation")
                .get::<_, String>(0),
        )
    };
    hostnames::add(
        database,
        &issuer,
        &tenant,
        &Hostname::parse("office.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    let invite = invites::issue(database, &tenant, "admin@example.com", &issuer)
        .await
        .expect("invite");
    let user = invites::accept(
        database,
        &tenant,
        &invite.token,
        &TenantSetup {
            organisation: amsterdam("Example Office"),
            administrator: InvitedAdministrator {
                name: "Alex Morgan".to_owned(),
                password: PASSWORD.to_owned(),
            },
            extensions: Some(ExtensionRange {
                first: "201".to_owned(),
                count: 4,
                names: vec!["Alex Morgan".to_owned(), "Sam Carter".to_owned()],
            }),
        },
    )
    .await
    .expect("accept");
    (test, tenant, user)
}

/// A WAV file of `milliseconds` of silence at 8 kHz mono, built from the RIFF layout.
fn wav(milliseconds: u32) -> Vec<u8> {
    pcm_wav(milliseconds, 8000, 1)
}

/// A WAV file of `milliseconds` of 16-bit PCM silence at `sample_rate` with `channels`, built from
/// the RIFF layout.
fn pcm_wav(milliseconds: u32, sample_rate: u32, channels: u16) -> Vec<u8> {
    let block_align = channels * 2;
    let data_len = milliseconds * sample_rate / 1000 * u32::from(block_align);
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(channels.to_le_bytes());
    bytes.extend(sample_rate.to_le_bytes());
    bytes.extend((sample_rate * u32::from(block_align)).to_le_bytes());
    bytes.extend(block_align.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0, data_len as usize));
    bytes
}

/// A WAV file of `milliseconds` of G.711 A-law at 8 kHz mono, built from the RIFF layout. Every
/// sample is code 0xD5, which G.711 expands to +8.
fn a_law_wav(milliseconds: u32) -> Vec<u8> {
    let data_len = milliseconds * 8;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(6u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0xD5, data_len as usize));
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
                    ..Inbound::default()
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

/// A flow whose override block branches on `toggle`, both ways to a hang-up.
/// A flow whose one step hands the caller to `bot`, or to whichever bot the organisation has when `bot`
/// is `None` — which is the shape of a version published before a flow could say.
/// Settings for a voice bot somebody else runs, which is what every bot was before a deployment could run
/// one. Every field a hosted bot uses stays off, so a test that names none of them is testing the kind it
/// says it is.
fn endpoint_bot(
    name: &str,
    endpoint: &str,
    secret: Option<&str>,
) -> siphon_pbx_core::voice_bots::VoiceBotSettings {
    siphon_pbx_core::voice_bots::VoiceBotSettings {
        name: name.to_owned(),
        kind: None,
        endpoint: Some(endpoint.to_owned()),
        secret: secret.map(siphon_pbx_core::voice_bots::BotSecret::new),
        language_model: None,
        speech_to_text: None,
        local_speech_to_text: None,
        voice: None,
        local_voice: None,
        context: None,
        media: None,
    }
}

fn voice_flow(name: &str, number: &str, bot: Option<&str>) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec![number.to_owned()],
                    ..Inbound::default()
                }),
            },
            Node {
                id: NodeId::from("bot"),
                position: Position::default(),
                label: None,
                block: Block::VoiceBot(siphon_pbx_flow::model::VoiceBot {
                    bot: bot.map(siphon_pbx_flow::ids::VoiceBotId::from),
                    instructions: "Answer questions about opening hours.".to_owned(),
                    max_secs: 120,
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
            ("inbound", port::NEXT, "bot"),
            ("bot", port::COMPLETED, "bye"),
            ("bot", port::UNAVAILABLE, "bye"),
        ]
        .into_iter()
        .map(|(from, port, to)| Edge {
            from: NodeId::from(from),
            port: PortId::from(port),
            to: NodeId::from(to),
        })
        .collect(),
    }
}

fn override_flow(name: &str, number: &str, toggle: &ToggleId) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec![number.to_owned()],
                    ..Inbound::default()
                }),
            },
            Node {
                id: NodeId::from("night"),
                position: Position::default(),
                label: None,
                block: Block::Override(Override {
                    toggle: toggle.clone(),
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
            ("inbound", port::NEXT, "night"),
            ("night", port::NORMAL, "bye"),
            ("night", port::OVERRIDE, "bye"),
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

/// A flow that answers `number` with `prompt`, then hangs up.
fn announcement_flow(name: &str, number: &str, prompt: &PromptId) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec![number.to_owned()],
                    ..Inbound::default()
                }),
            },
            Node {
                id: NodeId::from("welcome"),
                position: Position::default(),
                label: None,
                block: Block::Announcement(Announcement {
                    prompt: prompt.clone(),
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
            ("inbound", port::NEXT, "welcome"),
            ("welcome", port::NEXT, "bye"),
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
    let every: Vec<i32> = MIGRATIONS
        .iter()
        .map(|migration| migration.version)
        .collect();
    assert_eq!(
        first.applied, every,
        "a fresh database gets every migration"
    );
    let second = migrate(&mut connection, MIGRATIONS)
        .await
        .expect("migrate again");
    assert!(second.applied.is_empty());
    assert_eq!(second.schema_version, latest_version());
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_schema_version_is_the_newest_migration_applied_and_zero_before_any() {
    let test = TestDatabase::empty().await.expect("test database");
    let mut connection = test.database.get().await.expect("connection");
    assert_eq!(
        schema_version(&*connection).await.expect("version"),
        0,
        "a database never migrated"
    );
    migrate(&mut connection, &MIGRATIONS[..3])
        .await
        .expect("migrate part of the way");
    assert_eq!(schema_version(&*connection).await.expect("version"), 3);
    migrate(&mut connection, MIGRATIONS).await.expect("migrate");
    assert_eq!(
        schema_version(&*connection).await.expect("version"),
        latest_version()
    );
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
async fn second_factors_wait_for_older_releases_to_stop_and_older_releases_refuse_them() {
    // A release before second factors signs every account in with its password alone, so none may run
    // against a schema that has them.
    let test = TestDatabase::empty().await.expect("test database");
    let position = MIGRATIONS
        .iter()
        .position(|migration| migration.name == "second factors")
        .expect("the second factors migration");
    let second_factors = MIGRATIONS[position];
    let before = &MIGRATIONS[..position];
    let with = &MIGRATIONS[..=position];
    let known_before = before.last().expect("migrations before it").version;
    let mut connection = test.database.get().await.expect("connection");
    migrate(&mut connection, before)
        .await
        .expect("the older release migrates");
    let old = register_as_an_older_release(&test.database, "0.1.0", known_before).await;

    let blocked = migrate(&mut connection, with)
        .await
        .expect_err("the older release is still running");
    assert!(
        matches!(
            &blocked,
            MigrationError::OlderInstancesRunning { version, oldest, needs, .. }
                if *version == second_factors.version
                    && *oldest == known_before
                    && *needs == second_factors.version
        ),
        "{blocked}"
    );
    instances::deregister(&test.database, &old)
        .await
        .expect("the older release stops");
    let report = migrate(&mut connection, with)
        .await
        .expect("nothing in the way any more");
    assert_eq!(report.applied, vec![second_factors.version]);

    let refused = migrate(&mut connection, before)
        .await
        .expect_err("the older release starts again");
    assert!(
        matches!(
            refused,
            MigrationError::TooNew { applied, needs, known }
                if applied == second_factors.version
                    && needs == second_factors.version
                    && known == known_before
        ),
        "{refused}"
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_contracting_migration_waits_for_older_instances_to_stop() {
    let test = TestDatabase::migrated().await.expect("test database");
    // A release from before the next migrations, still running: it knows this release's schema and
    // nothing later.
    let current = latest_version();
    let old = instances::register(
        &test.database,
        &instances::NodeId::default(),
        &instances::Role::default(),
        "0.1.0",
        current,
    )
    .await
    .expect("register");
    let mut connection = test.database.get().await.expect("connection");

    // Two migrations after the ones this release ships: one that only adds, and so keeps the
    // compatibility the shipped list ends with, and one that takes away.
    let compatible_now = MIGRATIONS.last().expect("migrations").compatible_from;
    let next = current + 1;
    let expanding = migration(
        next,
        "add notes",
        compatible_now,
        "CREATE TABLE notes (id integer)",
    );
    let contracting = migration(next + 1, "drop notes", next, "DROP TABLE notes");
    let mut with_expanding = MIGRATIONS.to_vec();
    with_expanding.push(expanding);
    let mut with_both = with_expanding.clone();
    with_both.push(contracting);

    migrate(&mut connection, &with_expanding)
        .await
        .expect("an expanding migration runs next to the old release");

    let blocked = migrate(&mut connection, &with_both)
        .await
        .expect_err("the old release is still running");
    assert!(
        matches!(
            &blocked,
            MigrationError::OlderInstancesRunning { oldest, needs, .. }
                if *oldest == current && *needs == next
        ),
        "{blocked}"
    );
    assert!(
        blocked
            .to_string()
            .contains(&format!("release 0.1.0 (schema {current})"))
    );
    let running = instances::live(&test.database).await.expect("running");
    assert_eq!(running.len(), 1);
    assert_eq!(running[0].release, "0.1.0");

    instances::deregister(&test.database, &old)
        .await
        .expect("old release stops");
    let report = migrate(&mut connection, &with_both)
        .await
        .expect("nothing in the way any more");
    assert_eq!(report.applied, vec![next + 1]);
    drop(connection);
    test.finish().await.expect("cleanup");
}

/// Register a process the way a release from before node ids did: its row names no node, so this works
/// against a schema older than the one that added the column, where `instances::register` cannot.
async fn register_as_an_older_release(
    database: &siphon_pbx_core::db::Database,
    release: &str,
    schema_version: i32,
) -> instances::Registration {
    let connection = database.get().await.expect("connection");
    let row = connection
        .query_one(
            "INSERT INTO instances (release, schema_version) VALUES ($1, $2) RETURNING id::text",
            &[&release, &schema_version],
        )
        .await
        .expect("register as an older release");
    instances::Registration {
        id: row.get(0),
        node: instances::NodeId::default(),
        role: instances::Role::default(),
    }
}

/// A process registered as `node` on `database`, as the binary registers one.
async fn node(database: &siphon_pbx_core::db::Database, node: &str) -> instances::Registration {
    instances::register(
        database,
        &instances::NodeId::parse(node).expect("node id"),
        &instances::Role::default(),
        "test",
        latest_version(),
    )
    .await
    .expect("register")
}

/// A process alone on its database, holding the leader lease as such a process does from its first beat.
async fn leading(database: &siphon_pbx_core::db::Database) -> instances::Registration {
    let registration = node(database, "pbx-node-a").await;
    assert_eq!(
        leader::claim(database, &registration, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Held,
        "a node alone on its database leads"
    );
    registration
}

#[tokio::test]
async fn two_nodes_on_one_database_are_both_live_under_their_own_ids_and_exactly_one_leads() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let first = node(database, "pbx-node-a").await;
    let second = node(database, "pbx-node-b").await;
    // Both beat; both try for the lease, as each does every heartbeat.
    let claims = [
        leader::claim(database, &first, leader::LEASE)
            .await
            .expect("claim"),
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
    ];
    assert_eq!(claims, [leader::Lease::Held, leader::Lease::HeldElsewhere]);
    // Renewing is idempotent for the holder and still refused to the other.
    assert_eq!(
        leader::claim(database, &first, leader::LEASE)
            .await
            .expect("renew"),
        leader::Lease::Held
    );
    assert_eq!(
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::HeldElsewhere
    );

    let live = instances::live(database).await.expect("live");
    let mut nodes: Vec<&str> = live
        .iter()
        .map(|instance| instance.node_id.as_str())
        .collect();
    nodes.sort_unstable();
    assert_eq!(
        nodes,
        ["pbx-node-a", "pbx-node-b"],
        "both are members, each by its own id"
    );
    let leaders: Vec<&str> = live
        .iter()
        .filter(|instance| instance.leader)
        .map(|instance| instance.id.as_str())
        .collect();
    assert_eq!(
        leaders,
        [first.id.as_str()],
        "exactly one leads, and it is the first to claim"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_whose_heartbeat_stopped_is_no_longer_a_member() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let stalled = node(database, "pbx-node-a").await;
    let beating = node(database, "pbx-node-b").await;
    // The window is the database's clock against the row's last beat, so age the row rather than wait.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE instances SET last_seen = now() - interval '31 seconds' WHERE id = $1::text::uuid",
            &[&stalled.id],
        )
        .await
        .expect("age the stalled node");
    let live = instances::live(database).await.expect("live");
    let ids: Vec<&str> = live.iter().map(|instance| instance.id.as_str()).collect();
    // The positive control is the other node, which is still listed by the same query.
    assert_eq!(ids, [beating.id.as_str()]);
    // A beat puts it back.
    instances::heartbeat(database, &stalled, "test", latest_version())
        .await
        .expect("beat");
    assert_eq!(instances::live(database).await.expect("live").len(), 2);
    test.finish().await.expect("cleanup");
}

/// A heartbeat short enough that a takeover is measured in a second rather than in half a minute, with a
/// lease of two of them, the same proportion `leader::LEASE` has to `instances::HEARTBEAT_EVERY`.
const TEST_BEAT: std::time::Duration = std::time::Duration::from_millis(400);

#[tokio::test]
async fn a_leader_that_stops_renewing_is_replaced_within_two_heartbeats_and_not_before_its_lease_ends()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let lease = TEST_BEAT * 2;
    assert_eq!(
        leader::LEASE.as_millis() / siphon_pbx_core::instances::HEARTBEAT_EVERY.as_millis(),
        lease.as_millis() / TEST_BEAT.as_millis(),
        "the test keeps the real lease-to-beat proportion"
    );
    let first = node(database, "pbx-node-a").await;
    let second = node(database, "pbx-node-b").await;
    assert_eq!(
        leader::claim(database, &first, lease).await.expect("claim"),
        leader::Lease::Held
    );
    // The first node stops here: it never beats again. The second beats on its own schedule.
    let mut beats = 0;
    let took_over_at = loop {
        tokio::time::sleep(TEST_BEAT).await;
        beats += 1;
        match leader::claim(database, &second, lease)
            .await
            .expect("claim")
        {
            leader::Lease::Held => break beats,
            leader::Lease::HeldElsewhere => {}
            leader::Lease::Busy => panic!("nothing holds the lease row"),
        }
        assert!(beats < 10, "the second node never took over");
    };
    // Not on the first beat, when the stopped leader's lease is still good: a takeover before the lease
    // ends would let two nodes lead at once.
    assert!(
        took_over_at >= 2,
        "taken over at beat {took_over_at}, before the lease ran out"
    );
    // And by the third, which is two beats after the first renewal the stopped leader missed.
    assert!(took_over_at <= 3, "taken over only at beat {took_over_at}");
    // The stopped node, back at last, finds it has lost the lease rather than taking it back.
    assert_eq!(
        leader::claim(database, &first, lease).await.expect("claim"),
        leader::Lease::HeldElsewhere
    );
    let leaders: Vec<String> = instances::live(database)
        .await
        .expect("live")
        .into_iter()
        .filter(|instance| instance.leader)
        .map(|instance| instance.id)
        .collect();
    assert_eq!(leaders, std::slice::from_ref(&second.id));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_leader_that_stops_cleanly_hands_over_at_the_next_beat_rather_than_after_its_lease() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let first = leading(database).await;
    let second = node(database, "pbx-node-b").await;
    assert_eq!(
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::HeldElsewhere,
        "the control: while the leader runs, its lease is its own"
    );
    instances::deregister(database, &first).await.expect("stop");
    // Twenty seconds of lease were left, and none of it has to run out.
    assert_eq!(
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Held
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_that_lost_the_lease_cannot_start_leader_only_work() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let lease = TEST_BEAT;
    let first = node(database, "pbx-node-a").await;
    let second = node(database, "pbx-node-b").await;
    assert_eq!(
        leader::claim(database, &first, lease).await.expect("claim"),
        leader::Lease::Held
    );
    {
        let mut connection = database.get().await.expect("connection");
        assert!(
            leader::hold(&mut connection, &first)
                .await
                .expect("hold")
                .is_some(),
            "the control: while its lease is good, the leader may work"
        );
    }
    tokio::time::sleep(lease + std::time::Duration::from_millis(200)).await;
    // Expired and not yet taken: the first node has not renewed, so it is not the leader any more, whatever
    // it last believed.
    {
        let mut connection = database.get().await.expect("connection");
        assert!(
            leader::hold(&mut connection, &first)
                .await
                .expect("hold")
                .is_none(),
            "a lease past its expiry by the database's clock lets no work start"
        );
    }
    assert_eq!(
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Held
    );
    let mut connection = database.get().await.expect("connection");
    assert!(
        leader::hold(&mut connection, &first)
            .await
            .expect("hold")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_takeover_waits_for_the_leader_only_work_in_progress() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let lease = TEST_BEAT;
    let first = node(database, "pbx-node-a").await;
    let second = node(database, "pbx-node-b").await;
    assert_eq!(
        leader::claim(database, &first, lease).await.expect("claim"),
        leader::Lease::Held
    );
    let mut working = database.get().await.expect("connection");
    let work = leader::hold(&mut working, &first)
        .await
        .expect("hold")
        .expect("the leader may work");
    // The lease runs out while the work is still going.
    tokio::time::sleep(lease + std::time::Duration::from_millis(200)).await;
    assert_eq!(
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Busy,
        "the lease has run out, but the work under it has not finished, so nobody else may lead yet"
    );
    work.commit().await.expect("the work finishes");
    drop(working);
    assert_eq!(
        leader::claim(database, &second, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Held,
        "the positive control: once the work is done the expired lease is taken"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_sweep_runs_once_across_two_nodes_and_still_runs_on_one() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let first = leading(database).await;
    let second = node(database, "pbx-node-b").await;
    let call = a_finished_call(database, &tenant, "b2b-two-node-sweep@invalid").await;
    call_recordings::store(
        database,
        &tenant,
        &call,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "two-node-part",
            audio: &wav(1_000),
        },
    )
    .await
    .expect("store");
    let later = jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48);
    // Both nodes sweep at the same moment, as their schedules will sometimes have them do.
    let (on_first, on_second) = tokio::join!(
        call_recordings::prune(database, &first, 1, later),
        call_recordings::prune(database, &second, 1, later),
    );
    assert_eq!(on_first.expect("sweep"), Some(1), "the leader sweeps");
    assert_eq!(on_second.expect("sweep"), None, "the other node does not");
    // The capture sweep is held to the same lease.
    assert!(
        capture::prune(database, &second, 1, later)
            .await
            .expect("prune")
            .is_none()
    );
    assert!(
        capture::prune(database, &first, 1, later)
            .await
            .expect("prune")
            .is_some()
    );
    test.finish().await.expect("cleanup");
}

/// A schedule's stored definition, or a part of it, as the database holds it.
async fn stored_definition(test: &TestDatabase, id: &ScheduleId, path: &str) -> serde_json::Value {
    let connection = test.database.get().await.expect("connection");
    let text: String = connection
        .query_one(
            "SELECT (definition #> $2::text::text[])::text FROM schedules WHERE id = $1::text::uuid",
            &[&id.as_str(), &path],
        )
        .await
        .expect("schedule")
        .get(0);
    serde_json::from_str(&text).expect("json")
}

#[tokio::test]
async fn stored_rules_running_past_midnight_become_two_rules_that_say_the_same() {
    // Schema 10 is the last whose release read an end at or before the start as running past
    // midnight, and wrote such rules.
    let test = TestDatabase::migrated_to(10).await.expect("test database");
    let database = &test.database;
    let mut connection = database.get().await.expect("connection");
    let tenant = TenantId::new(
        connection
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'UTC')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("organisation")
            .get::<_, String>(0),
    );
    let mut stored = Vec::new();
    for definition in [
        r#"{ "name": "Night desk", "time_zone": "UTC", "holidays": [], "weekly": [
               { "days": ["fri"], "start": "22:00", "end": "06:00" },
               { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" },
               { "days": ["sat","sun"], "start": "23:00", "end": "01:30" } ] }"#,
        r#"{ "name": "Evening line", "time_zone": "UTC", "holidays": [], "weekly": [
               { "days": ["mon","tue","wed","thu","fri"], "start": "18:00", "end": "00:00" } ] }"#,
        r#"{ "name": "Office hours", "time_zone": "Europe/Amsterdam",
             "holidays": [ { "name": "Christmas", "date": "2026-12-25", "annual": true } ], "weekly": [
               { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }"#,
    ] {
        let row = connection
            .query_one(
                "INSERT INTO schedules (tenant_id, definition) VALUES ($1::text::uuid, $2::text::jsonb)
                 RETURNING id::text",
                &[&tenant.as_str(), &definition],
            )
            .await
            .expect("schedule as an older release stored it");
        stored.push(ScheduleId::from(row.get::<_, String>(0)));
    }
    let [night_desk, evening_line, office_hours] = stored.try_into().expect("three schedules");
    assert!(
        matches!(
            schedules::get(database, &tenant, &night_desk, now()).await,
            Err(Error::Corrupt { .. })
        ),
        "this release cannot read a rule running past midnight"
    );
    let office_before = stored_definition(&test, &office_hours, "{}").await;

    // What migration 11 itself writes; later migrations rewrite other parts of a schedule.
    let through_schema_11: Vec<Migration> = MIGRATIONS
        .iter()
        .copied()
        .take_while(|migration| migration.version <= 11)
        .collect();
    let report = migrate(&mut connection, &through_schema_11)
        .await
        .expect("migrate");
    assert_eq!(report.applied, vec![11]);

    // An overnight rule becomes its days up to 24:00 and the following days from 00:00, in its place.
    let night_desk_rules = serde_json::json!([
        { "days": ["fri"], "start": "22:00", "end": "24:00" },
        { "days": ["sat"], "start": "00:00", "end": "06:00" },
        { "days": ["mon", "tue", "wed", "thu", "fri"], "start": "08:30", "end": "17:30" },
        { "days": ["sat", "sun"], "start": "23:00", "end": "24:00" },
        { "days": ["mon", "sun"], "start": "00:00", "end": "01:30" },
    ]);
    // One that ended at 00:00 had nothing after midnight: it just ends at 24:00.
    let evening_line_rules = serde_json::json!([
        { "days": ["mon", "tue", "wed", "thu", "fri"], "start": "18:00", "end": "24:00" },
    ]);
    assert_eq!(
        stored_definition(&test, &night_desk, "{weekly}").await,
        night_desk_rules
    );
    assert_eq!(
        stored_definition(&test, &evening_line, "{weekly}").await,
        evening_line_rules
    );
    assert_eq!(
        stored_definition(&test, &office_hours, "{}").await,
        office_before,
        "a schedule without such a rule is left as it was"
    );

    // This release reads them once the database is at its own schema.
    migrate(&mut connection, MIGRATIONS)
        .await
        .expect("migrate the rest");
    drop(connection);

    let night_desk = schedules::get(database, &tenant, &night_desk, now())
        .await
        .expect("night desk reads");
    let evening_line = schedules::get(database, &tenant, &evening_line, now())
        .await
        .expect("evening line reads");
    schedules::get(database, &tenant, &office_hours, now())
        .await
        .expect("office hours reads");
    assert_eq!(night_desk.schedule.name, "Night desk");
    assert_eq!(
        serde_json::to_value(&night_desk.schedule.weekly).unwrap(),
        night_desk_rules
    );
    assert_eq!(
        serde_json::to_value(&evening_line.schedule.weekly).unwrap(),
        evening_line_rules
    );

    // What the hours say is what they said before, in UTC; 2026-09-18 is a Friday.
    use ScheduleOutcome::{Inside, Outside};
    for (record, instant, expected) in [
        (&night_desk, "2026-09-18T17:29:00Z", Inside),
        (&night_desk, "2026-09-18T21:59:00Z", Outside),
        (&night_desk, "2026-09-18T22:00:00Z", Inside),
        (&night_desk, "2026-09-18T23:59:00Z", Inside),
        (&night_desk, "2026-09-19T00:00:00Z", Inside),
        (&night_desk, "2026-09-19T05:59:00Z", Inside),
        (&night_desk, "2026-09-19T06:00:00Z", Outside),
        (&night_desk, "2026-09-18T00:30:00Z", Outside),
        (&night_desk, "2026-09-19T23:30:00Z", Inside),
        (&night_desk, "2026-09-20T01:29:00Z", Inside),
        (&night_desk, "2026-09-20T01:30:00Z", Outside),
        (&night_desk, "2026-09-20T23:00:00Z", Inside),
        (&night_desk, "2026-09-21T00:00:00Z", Inside),
        (&night_desk, "2026-09-21T01:30:00Z", Outside),
        (&night_desk, "2026-09-22T00:30:00Z", Outside),
        (&evening_line, "2026-09-16T17:59:00Z", Outside),
        (&evening_line, "2026-09-16T18:00:00Z", Inside),
        (&evening_line, "2026-09-16T23:59:00Z", Inside),
        (&evening_line, "2026-09-17T00:00:00Z", Outside),
        (&evening_line, "2026-09-19T00:30:00Z", Outside),
    ] {
        assert_eq!(
            record.schedule.evaluate(instant.parse().unwrap()).outcome,
            expected,
            "{} at {instant}",
            record.schedule.name
        );
    }
    assert_eq!(
        night_desk
            .schedule
            .next_change_after("2026-09-18T23:00:00Z".parse().unwrap()),
        Some("2026-09-19T06:00:00Z".parse().unwrap()),
        "Friday's shift still runs to 06:00 without a change at midnight"
    );
    assert_eq!(
        evening_line
            .schedule
            .next_change_after("2026-09-16T23:00:00Z".parse().unwrap()),
        Some("2026-09-17T00:00:00Z".parse().unwrap())
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn stored_holidays_on_one_date_become_ranges_of_that_one_day() {
    // Schema 11 is the last whose release stored a holiday as one date.
    let test = TestDatabase::migrated_to(11).await.expect("test database");
    let database = &test.database;
    let mut connection = database.get().await.expect("connection");
    let tenant = TenantId::new(
        connection
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'UTC')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("organisation")
            .get::<_, String>(0),
    );
    let mut stored = Vec::new();
    for definition in [
        r#"{ "name": "Office hours", "time_zone": "Europe/Amsterdam", "weekly": [
               { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ],
             "holidays": [ { "name": "Christmas", "date": "2026-12-25", "annual": true },
                           { "name": "Company day", "date": "2026-09-21", "annual": false } ] }"#,
        r#"{ "name": "Always closed", "time_zone": "UTC", "weekly": [], "holidays": [] }"#,
    ] {
        let row = connection
            .query_one(
                "INSERT INTO schedules (tenant_id, definition) VALUES ($1::text::uuid, $2::text::jsonb)
                 RETURNING id::text",
                &[&tenant.as_str(), &definition],
            )
            .await
            .expect("schedule as an older release stored it");
        stored.push(ScheduleId::from(row.get::<_, String>(0)));
    }
    let [office_hours, always_closed] = stored.try_into().expect("two schedules");
    assert!(
        matches!(
            schedules::get(database, &tenant, &office_hours, now()).await,
            Err(Error::Corrupt { .. })
        ),
        "this release cannot read a holiday on one date"
    );
    let always_closed_before = stored_definition(&test, &always_closed, "{}").await;

    let report = migrate(&mut connection, MIGRATIONS).await.expect("migrate");
    assert_eq!(
        report.applied.first(),
        Some(&12),
        "the holiday migration is the first applied past schema 11"
    );
    drop(connection);

    // Each holiday becomes a range of its one day, in its place.
    let ranges = serde_json::json!([
        { "name": "Christmas", "from": "2026-12-25", "to": "2026-12-25", "annual": true },
        { "name": "Company day", "from": "2026-09-21", "to": "2026-09-21", "annual": false },
    ]);
    assert_eq!(
        stored_definition(&test, &office_hours, "{holidays}").await,
        ranges
    );
    assert_eq!(
        stored_definition(&test, &always_closed, "{}").await,
        always_closed_before,
        "a schedule without holidays is left as it was"
    );

    let office_hours = schedules::get(database, &tenant, &office_hours, now())
        .await
        .expect("office hours reads");
    schedules::get(database, &tenant, &always_closed, now())
        .await
        .expect("always closed reads");
    assert_eq!(
        serde_json::to_value(&office_hours.schedule.holidays).unwrap(),
        ranges
    );

    // Each is a holiday on the one day it was and on neither side of it, in Amsterdam's time.
    use ScheduleOutcome::{Holiday, Inside, Outside};
    for (instant, expected, what) in [
        ("2026-12-24T10:00:00Z", Inside, "Thursday 24 December"),
        ("2026-12-24T23:00:00Z", Holiday, "00:00 on Christmas Day"),
        ("2026-12-25T22:59:00Z", Holiday, "23:59 on Christmas Day"),
        ("2026-12-25T23:00:00Z", Outside, "Saturday 26 December"),
        ("2027-12-24T23:00:00Z", Holiday, "Christmas the year after"),
        (
            "2026-09-20T21:59:00Z",
            Outside,
            "Sunday 20 September, 23:59",
        ),
        ("2026-09-20T22:00:00Z", Holiday, "00:00 on the company day"),
        ("2026-09-21T21:59:00Z", Holiday, "23:59 on the company day"),
        ("2026-09-22T08:00:00Z", Inside, "Tuesday 22 September"),
        (
            "2027-09-21T08:00:00Z",
            Inside,
            "the company day does not repeat",
        ),
    ] {
        assert_eq!(
            office_hours
                .schedule
                .evaluate(instant.parse().unwrap())
                .outcome,
            expected,
            "{what}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_invited_administrator_signs_in_only_for_their_own_organisation() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let organisation = organisation::get(database, &tenant)
        .await
        .expect("organisation");
    assert_eq!(organisation.name, "Example Office");
    let created = extensions::list(database, &tenant)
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
    let other = tenants::create(
        database,
        &the_operator(&test).await,
        &amsterdam("Other Office"),
        &a_plan(),
    )
    .await
    .expect("second organisation");

    let wrong = sessions::sign_in(
        database,
        &tenant,
        "admin@example.com",
        "not the password",
        now(),
    )
    .await
    .expect("sign in");
    assert!(wrong.is_none());
    let unknown = sessions::sign_in(database, &tenant, "nobody@example.com", PASSWORD, now())
        .await
        .expect("sign in");
    assert!(unknown.is_none());
    // The right address and password sign nobody in at another organisation.
    let elsewhere = sessions::sign_in(database, &other, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in");
    assert!(elsewhere.is_none());

    let session = sessions::sign_in(database, &tenant, " Admin@Example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let signed_in = sessions::user(database, &tenant, &session.token)
        .await
        .expect("lookup")
        .expect("valid session");
    assert_eq!(signed_in.user_id, user);
    assert_eq!(signed_in.tenant_id, tenant);
    // Another organisation neither finds the session nor ends it.
    assert!(
        sessions::user(database, &other, &session.token)
            .await
            .expect("lookup")
            .is_none()
    );
    sessions::end(database, &other, &session.token)
        .await
        .expect("sign out elsewhere");
    assert!(
        sessions::user(database, &tenant, &session.token)
            .await
            .expect("lookup")
            .is_some()
    );
    sessions::end(database, &tenant, &session.token)
        .await
        .expect("sign out");
    assert!(
        sessions::user(database, &tenant, &session.token)
            .await
            .expect("lookup")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

/// A flow answering `number` by leaving a message in `mailbox`, which it names outright.
fn named_mailbox_flow(name: &str, number: &str, mailbox: &MailboxId) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec![number.to_owned()],
                    ..Inbound::default()
                }),
            },
            Node {
                id: NodeId::from("message"),
                position: Position::default(),
                label: None,
                block: Block::Voicemail(Voicemail {
                    mailbox: VoicemailTarget::Mailbox(mailbox.clone()),
                }),
            },
        ],
        edges: vec![Edge {
            from: NodeId::from("inbound"),
            port: port::NEXT.into(),
            to: NodeId::from("message"),
        }],
    }
}

#[tokio::test]
async fn every_extension_has_a_mailbox_of_its_own_that_follows_its_name() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    // The extensions the organisation was set up with have one each, named after them.
    let created = extensions::list(database, &tenant)
        .await
        .expect("extensions");
    assert!(
        created.iter().all(|extension| extension.mailbox.is_some()),
        "{created:?}"
    );
    let mailboxes = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes");
    let alex = mailboxes
        .iter()
        .find(|mailbox| mailbox.extension.as_ref() == Some(&ExtensionId::from("201")))
        .expect("201's own mailbox")
        .clone();
    assert_eq!(alex.name, "Alex Morgan (201)");

    // The one it belongs to is what a flow ringing it resolves through.
    let directory = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        directory.extension_mailbox(&ExtensionId::from("201")),
        Some(alex.id.clone())
    );

    // Renaming the extension renames its mailbox; renaming the mailbox itself is refused, since the
    // next rename of the extension would undo it.
    let renamed = extensions::update(
        database,
        by,
        &tenant,
        &ExtensionId::from("201"),
        &ExtensionUpdate {
            name: "Alex Moreno".to_owned(),
        },
    )
    .await
    .expect("rename");
    assert_eq!(renamed.mailbox.as_ref(), Some(&alex.id));
    let after = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes");
    assert!(
        after
            .iter()
            .any(|mailbox| mailbox.name == "Alex Moreno (201)"),
        "{after:?}"
    );
    let elsewhere = mailboxes::update(
        database,
        by,
        &tenant,
        &alex.id,
        &MailboxSettings {
            name: "Somewhere else".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await;
    assert!(matches!(elsewhere, Err(Error::Invalid(_))), "{elsewhere:?}");
    let kept = mailboxes::update(
        database,
        by,
        &tenant,
        &alex.id,
        &MailboxSettings {
            name: "Alex Moreno (201)".to_owned(),
            greeting: None,
            max_message_secs: Some(45),
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("its own settings can still be changed");
    assert_eq!(kept.max_message_secs, Some(45));
    assert_eq!(kept.extension, Some(ExtensionId::from("201")));

    // An extension can be created without one, and given one afterwards; twice is a conflict.
    let lift = extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: ExtensionId::from("4711"),
            name: "Lift".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("extension");
    assert_eq!(lift.mailbox, None);
    let given = mailboxes::create_for_extension(database, by, &tenant, &ExtensionId::from("4711"))
        .await
        .expect("a mailbox after all");
    assert_eq!(given.name, "Lift (4711)");
    assert!(matches!(
        mailboxes::create_for_extension(database, by, &tenant, &ExtensionId::from("4711")).await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        mailboxes::create_for_extension(database, by, &tenant, &ExtensionId::from("4712")).await,
        Err(Error::NotFound(_))
    ));

    // Taking a mailbox away is deleting it: one answer to whether an extension has one.
    mailboxes::delete(database, by, &tenant, &given.id)
        .await
        .expect("the mailbox goes");
    let listed = extensions::list(database, &tenant)
        .await
        .expect("extensions");
    let lift = listed
        .iter()
        .find(|extension| extension.number == ExtensionId::from("4711"))
        .expect("the lift");
    assert_eq!(lift.mailbox, None);

    // Two extensions may share a name; their mailboxes are told apart by the number.
    extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: ExtensionId::from("4712"),
            name: "Alex Moreno".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("a namesake");
    let names: Vec<String> = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes")
        .into_iter()
        .map(|mailbox| mailbox.name)
        .collect();
    assert!(names.contains(&"Alex Moreno (201)".to_owned()), "{names:?}");
    assert!(
        names.contains(&"Alex Moreno (4712)".to_owned()),
        "{names:?}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_extensions_mailbox_goes_with_it_unless_a_flow_records_into_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let mailbox = extensions::list(database, &tenant)
        .await
        .expect("extensions")
        .into_iter()
        .find(|extension| extension.number == ExtensionId::from("204"))
        .expect("204")
        .mailbox
        .expect("204's own mailbox");
    voicemail::save(
        database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &mailbox,
            key: "a-message",
            sip_call_id: "message@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(1_000),
    )
    .await
    .expect("a message");
    assert_eq!(
        voicemail::list(database, &everything(&tenant), &mailbox)
            .await
            .expect("inbox")
            .len(),
        1
    );

    // A flow recording into it holds the extension back: deleting the extension would take the
    // mailbox that flow names.
    let flow = flows::create(database, by, &tenant, "Desk line", FlowDirection::Inbound)
        .await
        .expect("flow");
    flows::save_draft(
        database,
        &tenant,
        &flow.summary.id,
        1,
        &named_mailbox_flow("Desk line", "+15550100", &mailbox),
    )
    .await
    .expect("save");
    match extensions::delete(database, by, &tenant, &ExtensionId::from("204")).await {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("Desk line"), "{message}");
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    flows::delete(database, by, &tenant, &flow.summary.id)
        .await
        .expect("the flow goes");

    extensions::delete(database, by, &tenant, &ExtensionId::from("204"))
        .await
        .expect("the extension goes");
    assert!(
        mailboxes::list(database, &everything(&tenant))
            .await
            .expect("mailboxes")
            .iter()
            .all(|listed| listed.id != mailbox),
        "the mailbox goes with the extension"
    );
    assert!(matches!(
        voicemail::list(database, &everything(&tenant), &mailbox).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_extensions_an_older_release_stored_are_given_a_mailbox_each() {
    // Schema 22 is the last whose release knew nothing of a mailbox belonging to an extension.
    let test = TestDatabase::migrated_to(22).await.expect("test database");
    let mut connection = test.database.get().await.expect("connection");
    let tenant = TenantId::new(
        connection
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'UTC')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("organisation")
            .get::<_, String>(0),
    );
    for (number, name) in [("201", "Alex Morgan"), ("202", "Sam Carter")] {
        connection
            .execute(
                "INSERT INTO extensions (tenant_id, number, name) VALUES ($1::text::uuid, $2, $3)",
                &[&tenant.as_str(), &number, &name],
            )
            .await
            .expect("extension as an older release stored it");
    }
    // A mailbox that release's administrator made by hand, named as a personal one would be.
    connection
        .execute(
            "INSERT INTO mailboxes (tenant_id, name) VALUES ($1::text::uuid, 'Alex Morgan (201)')",
            &[&tenant.as_str()],
        )
        .await
        .expect("a shared mailbox");

    let report = migrate(&mut connection, MIGRATIONS).await.expect("migrate");
    // 23 gives each extension its mailbox, 24 adds what a message-waiting light reads from it, and 25
    // to 41 ride along: what a trunk's carrier recognises a call out by, who captured traffic concerns,
    // the day a captured packet is partitioned into, an organisation's AI providers, which diversion
    // headers a trunk sends, the recognisers and language models on those providers, the legs a call
    // placed, where its voice bot is, where a call's transcript is kept, the blocks of numbers a flow
    // claims, an operator's way into an organisation, the invites that bring in another operator, an
    // organisation's roles with the extensions its users hold, the SMTP server mail leaves through,
    // who shares a mailbox with which calls a member placed, whether a mailbox emails a new message,
    // which starts off, the name and id that make a voice bot one of several, whether that bot is
    // reached at somebody else's endpoint or run by this deployment, what a call out offers a carrier
    // for its media, the feature codes an organisation's own phones may dial, and where a call's audio
    // is sent to be transcribed, the parts a recorded call's audio is kept in, whether that
    // transcriber is somebody else's endpoint or one this deployment runs, the third thing a model
    // may be set up for, the deployment's brand, its dark accent and its files, and the language each
    // person sees, the IMS lines an extension is reached through, the theme a brand's pages open in, the
    // voice bot the operator provides, whether a new organisation starts with a flow to it, what a bot
    // is told about a call, the IMS registrations of an IMS line's devices, the operator's own tokens, the
    // language an invite was issued in, the token and trunk of a call placed through the API, the second
    // thing a feature code may do, the node each process runs as with the leader lease, whether an
    // organisation is disabled, the order registration pushes are kept in, the Teams subdomain of an
    // organisation with the extensions that ring a Teams user, the node each registration, call and leg
    // was written by, which SIP credentials changed, which node registers each trunk, a voice bot's wider plain-ws check, whether organisations may add bots, an organisation's own address rules, whether a call out leaves from a trunk's owner, how the engine treats a voice bot's audio, and the operator's country and network rules. No mailbox
    // reads any of them.
    assert_eq!(
        report.applied,
        vec![
            23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44,
            45, 46, 47, 48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66,
            67, 68, 69, 70, 71, 72, 73, 74, 75,
        ]
    );
    drop(connection);

    let listed = extensions::list(&test.database, &tenant)
        .await
        .expect("extensions");
    assert!(
        listed.iter().all(|extension| extension.mailbox.is_some()),
        "{listed:?}"
    );
    let mailboxes = mailboxes::list(&test.database, &everything(&tenant))
        .await
        .expect("mailboxes");
    // Three: the two the migration made and the one that was there, which keeps its name and
    // belongs to nobody.
    assert_eq!(mailboxes.len(), 3);
    assert_eq!(
        mailboxes
            .iter()
            .filter(|mailbox| mailbox.name == "Alex Morgan (201)")
            .count(),
        2
    );
    assert_eq!(
        mailboxes
            .iter()
            .filter(|mailbox| mailbox.extension.is_none())
            .count(),
        1
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn extensions_are_unique_and_kept_while_a_flow_rings_them() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let duplicate = extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: ExtensionId::from("201"),
            name: "Again".to_owned(),
            voicemail: true,
        },
    )
    .await;
    assert!(matches!(duplicate, Err(Error::Conflict(_))));
    let renamed = extensions::update(
        database,
        by,
        &tenant,
        &ExtensionId::from("203"),
        &ExtensionUpdate {
            name: "Robin Hale".to_owned(),
        },
    )
    .await
    .expect("rename");
    assert_eq!(renamed.name, "Robin Hale");

    let flow = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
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
    let refused = extensions::delete(database, by, &tenant, &ExtensionId::from("203")).await;
    match refused {
        Err(Error::Conflict(message)) => {
            assert!(
                message.contains("the draft of flow \u{201c}Main line\u{201d}"),
                "{message}"
            );
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    extensions::delete(database, by, &tenant, &ExtensionId::from("204"))
        .await
        .expect("an unused extension goes");
    assert!(matches!(
        extensions::delete(database, by, &tenant, &ExtensionId::from("204")).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn prompts_keep_their_audio_and_length() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let audio = wav(2500);
    let prompt = prompts::create(database, by, &tenant, "Welcome", &audio)
        .await
        .expect("upload");
    assert_eq!(prompt.duration_ms, 2500);
    assert_eq!(prompt.size_bytes, audio.len() as u64);
    assert_eq!(
        prompts::audio(database, &tenant, &prompt.id)
            .await
            .expect("audio")
            .wav,
        audio
    );
    let not_wav = prompts::create(database, by, &tenant, "Bad", b"ID3 not a wav").await;
    assert!(matches!(not_wav, Err(Error::Invalid(_))));
    let same_name = prompts::create(database, by, &tenant, "Welcome", &audio).await;
    assert!(matches!(same_name, Err(Error::Conflict(_))));

    let mailbox = mailboxes::create(
        database,
        by,
        &tenant,
        &MailboxSettings {
            name: "General".to_owned(),
            greeting: Some(prompt.id.clone()),
            max_message_secs: Some(120),
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("mailbox");
    match prompts::delete(database, by, &tenant, &prompt.id).await {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("mailbox \u{201c}General\u{201d}"))
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
    mailboxes::delete(database, by, &tenant, &mailbox.id)
        .await
        .expect("mailbox goes");
    prompts::delete(database, by, &tenant, &prompt.id)
        .await
        .expect("prompt goes");
    assert!(matches!(
        prompts::audio(database, &tenant, &PromptId::from("not-a-uuid")).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn voicemail_keeps_completed_audio_isolates_tenants_and_deletes_messages() {
    let (test, tenant, _) = set_up().await;
    let administrator = the_administrator(&test, &tenant).await;
    let mailbox = mailboxes::create(
        &test.database,
        Actor::User(&administrator),
        &tenant,
        &MailboxSettings {
            name: "Inbox".to_owned(),
            greeting: None,
            max_message_secs: Some(30),
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .unwrap();
    let recording = voicemail::Recording {
        tenant: &tenant,
        mailbox: &mailbox.id,
        key: "unique-recording",
        sip_call_id: "message@example.invalid",
        caller_number: Some("+15550142"),
        caller_name: Some("Caller"),
    };
    assert!(
        voicemail::save(&test.database, None, &recording, b"unfinished")
            .await
            .is_err()
    );
    assert!(
        voicemail::list(&test.database, &everything(&tenant), &mailbox.id)
            .await
            .unwrap()
            .is_empty()
    );
    let audio = wav(1500);
    assert_eq!(
        voicemail::save(&test.database, None, &recording, &audio)
            .await
            .unwrap(),
        1500
    );
    voicemail::save(&test.database, None, &recording, &audio)
        .await
        .unwrap();
    let messages = voicemail::list(&test.database, &everything(&tenant), &mailbox.id)
        .await
        .unwrap();
    assert_eq!(messages.len(), 1, "completion is idempotent");
    let message = &messages[0];
    assert_eq!(message.caller_number.as_deref(), Some("+15550142"));
    assert_eq!(message.duration_ms, 1500);
    assert_eq!(
        voicemail::audio(
            &test.database,
            None,
            &everything(&tenant),
            &mailbox.id,
            &message.id
        )
        .await
        .unwrap(),
        audio
    );
    let other = TenantId::new("11111111-1111-1111-1111-111111111111");
    assert!(matches!(
        voicemail::list(&test.database, &everything(&other), &mailbox.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        voicemail::audio(
            &test.database,
            None,
            &everything(&other),
            &mailbox.id,
            &message.id
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        voicemail::delete(
            &test.database,
            None,
            &everything(&other),
            &mailbox.id,
            &message.id
        )
        .await,
        Err(Error::NotFound(_))
    ));
    voicemail::delete(
        &test.database,
        None,
        &everything(&tenant),
        &mailbox.id,
        &message.id,
    )
    .await
    .unwrap();
    assert!(
        voicemail::list(&test.database, &everything(&tenant), &mailbox.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        voicemail::audio(
            &test.database,
            None,
            &everything(&tenant),
            &mailbox.id,
            &message.id
        )
        .await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.unwrap();
}

#[tokio::test]
async fn a_phones_summary_is_the_mailbox_its_extension_owns_and_goes_when_that_does() {
    use siphon_pbx_core::message_waiting;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    // The organisation was set up with extensions 201 to 204, each with the mailbox of its own. That
    // ownership *is* the light: a phone subscribes to its own address-of-record and the summary names
    // that account, so the mailbox it owns is the only one whose counts can truthfully go in it.
    let mailbox = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes")
        .into_iter()
        .find(|mailbox| {
            mailbox
                .extension
                .as_ref()
                .is_some_and(|owner| owner.as_str() == "201")
        })
        .expect("extension 201 owns a mailbox");
    assert_eq!(
        message_waiting::summary(database, &tenant, "201", "office.test")
            .await
            .expect("a summary")
            .map(|summary| summary.body()),
        Some(
            "Messages-Waiting: no\r\nMessage-Account: sip:201@office.test\r\nVoice-Message: 0/0 (0/0)\r\n"
                .to_owned()
        )
    );

    // A mailbox a team shares lights nothing, however full it is: no phone can subscribe to a shared
    // mailbox's account, so there is no subscription its counts could appear on.
    let shared = mailboxes::create(
        database,
        by,
        &tenant,
        &MailboxSettings {
            name: "Sales".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("a shared mailbox");
    assert_eq!(shared.extension, None);
    voicemail::save(
        database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &shared.id,
            key: "shared-recording",
            sip_call_id: "shared@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(1500),
    )
    .await
    .expect("a message in the shared mailbox");
    assert_eq!(
        message_waiting::summary(database, &tenant, "201", "office.test")
            .await
            .expect("a summary")
            .expect("201 owns one")
            .new_messages,
        0,
        "a shared mailbox is nobody's light"
    );

    // A message in its own mailbox puts the light on.
    voicemail::save(
        database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &mailbox.id,
            key: "owned-recording",
            sip_call_id: "owned@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(1500),
    )
    .await
    .expect("a message in its own mailbox");
    let waiting = message_waiting::summary(database, &tenant, "201", "office.test")
        .await
        .expect("a summary")
        .expect("201 owns one");
    assert_eq!((waiting.new_messages, waiting.old_messages), (1, 0));
    assert!(waiting.body().starts_with("Messages-Waiting: yes\r\n"));

    // Taking the mailbox away leaves nothing to subscribe to, and giving it back an empty one.
    mailboxes::delete(database, by, &tenant, &mailbox.id)
        .await
        .expect("the mailbox goes");
    assert_eq!(
        message_waiting::summary(database, &tenant, "201", "office.test")
            .await
            .expect("a summary"),
        None
    );
    mailboxes::create_for_extension(database, by, &tenant, &ExtensionId::from("201"))
        .await
        .expect("the mailbox comes back");
    assert_eq!(
        message_waiting::summary(database, &tenant, "201", "office.test")
            .await
            .expect("a summary")
            .expect("201 owns one again")
            .new_messages,
        0
    );

    // Deleting the extension takes its mailbox with it, so the light goes with the phone it was on.
    extensions::delete(database, by, &tenant, &ExtensionId::from("201"))
        .await
        .expect("the extension goes");
    assert_eq!(
        message_waiting::summary(database, &tenant, "201", "office.test")
            .await
            .expect("a summary"),
        None
    );
    assert!(
        mailboxes::list(database, &everything(&tenant))
            .await
            .expect("mailboxes")
            .iter()
            .all(|listed| listed
                .extension
                .as_ref()
                .is_none_or(|owner| owner.as_str() != "201"))
    );
    // None of it touched the shared mailbox.
    assert_eq!(
        voicemail::list(database, &everything(&tenant), &shared.id)
            .await
            .expect("messages")
            .len(),
        1
    );
    test.finish().await.expect("cleanup");
}

/// A stand-in for siphon-sip's script: answers every push with `status_line` and reports what it was
/// sent. `requests` yields one entry per push, head and body together.
async fn a_script_answering(
    status_line: &'static str,
) -> (
    std::net::SocketAddr,
    tokio::sync::mpsc::UnboundedReceiver<String>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a test listener");
    let address = listener.local_addr().expect("its address");
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            while let Ok(count) = stream.read(&mut chunk).await {
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..count]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            let answer = format!("{status_line}\r\nContent-Length: 0\r\n\r\n");
            let _ = stream.write_all(answer.as_bytes()).await;
            let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
        }
    });
    (address, receiver)
}

#[tokio::test]
async fn a_mailbox_that_changes_is_pushed_to_every_phone_watching_its_extension() {
    use siphon_pbx_core::message_waiting::{self, Notifier};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let operator = the_operator(&test).await;
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    // The mailbox extension 201 owns, which is the one its phones are told about.
    let mailbox = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes")
        .into_iter()
        .find(|mailbox| {
            mailbox
                .extension
                .as_ref()
                .is_some_and(|owner| owner.as_str() == "201")
        })
        .expect("extension 201 owns a mailbox");

    // Two phones of the same extension may each hold a subscription; a refresh of one of them extends
    // that dialog rather than adding a third.
    for dialog in ["desk-phone", "softphone", "desk-phone"] {
        assert!(
            message_waiting::subscribed(database, &tenant, "201", "office.test", dialog, 300)
                .await
                .expect("recorded")
        );
    }
    assert_eq!(
        message_waiting::watchers(database, &tenant, "201")
            .await
            .expect("watchers"),
        vec!["desk-phone".to_owned(), "softphone".to_owned()]
    );
    // An identifier that could not be part of a URL, and a subscription with no time left, are refused.
    for refused in ["../etc/passwd", ""] {
        assert!(
            !message_waiting::subscribed(database, &tenant, "201", "office.test", refused, 300)
                .await
                .expect("refused")
        );
    }
    assert!(
        !message_waiting::subscribed(database, &tenant, "201", "office.test", "stale", 0)
            .await
            .expect("refused")
    );

    // A message left in the mailbox reaches both phones, as the body they are to send.
    let (address, mut pushed) = a_script_answering("HTTP/1.1 204 No Content").await;
    let notifier = Notifier::new(&format!("http://{address}"), "t0ken").expect("a notifier");
    voicemail::save(
        database,
        Some(&notifier),
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &mailbox.id,
            key: "pushed-recording",
            sip_call_id: "pushed@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(1500),
    )
    .await
    .expect("a saved message");
    let mut dialogs = Vec::new();
    for _ in 0..2 {
        let request = pushed.recv().await.expect("a push");
        let (head, body) = request.split_once("\r\n\r\n").expect("a body");
        let target = head.lines().next().expect("a request line").to_owned();
        assert!(head.contains("Authorization: Bearer t0ken"), "{head}");
        let payload: Value = serde_json::from_str(body).expect("json");
        assert_eq!(
            payload["content_type"],
            "application/simple-message-summary"
        );
        assert_eq!(
            payload["body"],
            "Messages-Waiting: yes\r\nMessage-Account: sip:201@office.test\r\nVoice-Message: 1/0 (0/0)\r\n"
        );
        dialogs.push(target);
    }
    dialogs.sort();
    assert_eq!(
        dialogs,
        vec![
            "POST /message-waiting/desk-phone HTTP/1.1".to_owned(),
            "POST /message-waiting/softphone HTTP/1.1".to_owned()
        ]
    );

    // Playing it back is what marks it heard, so the next push says the light is out.
    let messages = voicemail::list(database, &everything(&tenant), &mailbox.id)
        .await
        .expect("messages");
    voicemail::audio(
        database,
        Some(&notifier),
        &everything(&tenant),
        &mailbox.id,
        &messages[0].id,
    )
    .await
    .expect("audio");
    for _ in 0..2 {
        let request = pushed.recv().await.expect("a push");
        assert!(request.contains("Voice-Message: 0/1 (0/0)"), "{request}");
    }

    // A dialog siphon-sip no longer holds is dropped, so nothing is pushed to it again.
    let (gone_address, mut refused) = a_script_answering("HTTP/1.1 404 Not Found").await;
    let gone = Notifier::new(&format!("http://{gone_address}"), "t0ken").expect("a notifier");
    voicemail::delete(
        database,
        Some(&gone),
        &everything(&tenant),
        &mailbox.id,
        &messages[0].id,
    )
    .await
    .expect("deleted");
    for _ in 0..2 {
        refused.recv().await.expect("a push");
    }
    assert_eq!(
        message_waiting::watchers(database, &tenant, "201")
            .await
            .expect("watchers"),
        Vec::<String>::new()
    );

    // A subscription whose time has run out is cleared when the extension's dialogs are next read: it is
    // one siphon-sip has already ended by itself.
    message_waiting::subscribed(database, &tenant, "201", "office.test", "lapsed", 300)
        .await
        .expect("recorded");
    database
        .get()
        .await
        .expect("a connection")
        .execute(
            "UPDATE message_waiting_subscriptions SET expires_at = now() - interval '1 second'",
            &[],
        )
        .await
        .expect("lapse it");
    assert_eq!(
        message_waiting::watchers(database, &tenant, "201")
            .await
            .expect("watchers"),
        Vec::<String>::new()
    );

    // A mailbox a team shares belongs to no extension, so a message left in it is nobody's light and
    // pushes to nobody — even with a phone subscribed and a notifier that works.
    message_waiting::subscribed(database, &tenant, "201", "office.test", "desk-phone", 300)
        .await
        .expect("recorded");
    let shared = mailboxes::create(
        database,
        Actor::User(&administrator),
        &tenant,
        &MailboxSettings {
            name: "Sales".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("a shared mailbox");
    voicemail::save(
        database,
        Some(&notifier),
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &shared.id,
            key: "shared-recording",
            sip_call_id: "shared@example.invalid",
            caller_number: None,
            caller_name: None,
        },
        &wav(1500),
    )
    .await
    .expect("a saved message");
    assert!(
        pushed.try_recv().is_err(),
        "a mailbox nobody owns pushed anyway"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn prompts_in_other_encodings_are_stored_as_16_bit_pcm() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let prompt = prompts::create(database, by, &tenant, "Welcome", &a_law_wav(2500))
        .await
        .expect("upload");
    assert_eq!(
        (prompt.duration_ms, prompt.sample_rate, prompt.channels),
        (2500, 8000, 1)
    );
    let audio = prompts::audio(database, &tenant, &prompt.id)
        .await
        .expect("audio")
        .wav;
    assert_eq!(prompt.size_bytes, audio.len() as u64);
    // A 44-byte PCM header (format tag 1, 16 bits per sample), then two bytes per sample.
    assert_eq!(&audio[..4], b"RIFF");
    assert_eq!(&audio[20..22], &1u16.to_le_bytes());
    assert_eq!(&audio[34..36], &16u16.to_le_bytes());
    assert_eq!(&audio[36..40], b"data");
    assert_eq!(audio.len(), 44 + 2500 * 16);
    assert!(
        audio[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .all(|sample| *sample == 8i16.to_le_bytes())
    );

    // 12 MB of A-law is within the upload limit, but 24 MB as 16-bit PCM.
    match prompts::create(database, by, &tenant, "Long", &a_law_wav(1_500_000)).await {
        Err(Error::Invalid(message)) => assert!(message.contains("16-bit PCM"), "{message}"),
        other => panic!("expected the converted size to be refused, got {other:?}"),
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_prompts_audio_is_replaced_keeping_its_id_its_name_and_every_use() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let prompt = prompts::create(database, by, &tenant, "Welcome", &wav(2500))
        .await
        .expect("upload");
    let flow = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow");
    flows::save_draft(
        database,
        &tenant,
        &flow.summary.id,
        1,
        &announcement_flow("Main line", "+15550100", &prompt.id),
    )
    .await
    .expect("save");
    mailboxes::create(
        database,
        by,
        &tenant,
        &MailboxSettings {
            name: "General".to_owned(),
            greeting: Some(prompt.id.clone()),
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("mailbox");

    let replacement = pcm_wav(1200, 16_000, 2);
    let replaced = prompts::replace_audio(database, by, &tenant, &prompt.id, &replacement)
        .await
        .expect("replace");
    assert_eq!(
        (&replaced.id, replaced.name.as_str(), replaced.created_at),
        (&prompt.id, "Welcome", prompt.created_at)
    );
    assert_eq!(
        (
            replaced.duration_ms,
            replaced.sample_rate,
            replaced.channels,
            replaced.size_bytes
        ),
        (1200, 16_000, 2, replacement.len() as u64)
    );
    assert_eq!(
        prompts::audio(database, &tenant, &prompt.id)
            .await
            .expect("audio")
            .wav,
        replacement
    );
    assert_eq!(
        prompts::list(database, &tenant).await.expect("list"),
        vec![replaced.clone()]
    );
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 1)
        .await
        .expect("audit log");
    assert_eq!(
        (log[0].action.as_str(), log[0].subject.as_str()),
        ("prompt.audio_replaced", "Welcome")
    );

    // Everything that plays it still names it: the flow validates against the directory, which has
    // the new length, and the mailbox keeps it as its greeting.
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(seen.prompt_duration_ms(&prompt.id), Some(1200));
    let draft = flows::get(database, &tenant, &flow.summary.id)
        .await
        .expect("flow")
        .draft;
    assert_eq!(validate(&draft, &seen).issues, vec![]);
    let general = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes")
        .into_iter()
        .find(|mailbox| mailbox.name == "General")
        .expect("the mailbox that plays it");
    assert_eq!(general.greeting, Some(prompt.id.clone()));

    // Audio that does not convert, or comes to too much once converted, changes nothing.
    assert!(matches!(
        prompts::replace_audio(database, by, &tenant, &prompt.id, b"ID3 not a wav").await,
        Err(Error::Invalid(_))
    ));
    match prompts::replace_audio(database, by, &tenant, &prompt.id, &a_law_wav(1_500_000)).await {
        Err(Error::Invalid(message)) => assert!(message.contains("16-bit PCM"), "{message}"),
        other => panic!("expected the converted size to be refused, got {other:?}"),
    }
    assert_eq!(
        prompts::audio(database, &tenant, &prompt.id)
            .await
            .expect("audio")
            .wav,
        replacement
    );
    assert_eq!(
        prompts::list(database, &tenant).await.expect("list"),
        vec![replaced.clone()]
    );
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    assert_eq!(
        log.iter()
            .filter(|entry| entry.action == "prompt.audio_replaced")
            .count(),
        1
    );

    // Another organisation does not find the prompt, and an id that is not one is not found either.
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    assert!(matches!(
        prompts::replace_audio(
            database,
            Actor::Operator(&operator),
            &other,
            &prompt.id,
            &wav(1000)
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        prompts::replace_audio(
            database,
            by,
            &tenant,
            &PromptId::from("not-a-uuid"),
            &wav(1000)
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        prompts::audio(database, &tenant, &prompt.id)
            .await
            .expect("audio")
            .wav,
        replacement
    );
    test.finish().await.expect("cleanup");
}

/// Weekday hours in Amsterdam, 08:30 to 17:30.
fn weekday_hours(name: &str) -> Schedule {
    serde_json::from_value(json!({ "name": name, "time_zone": "Europe/Amsterdam",
        "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }))
    .unwrap()
}

/// Force `schedule` outside hours from `set_at`, until the hours next change or until it is set back.
async fn force_closed(
    test: &TestDatabase,
    by: Actor<'_>,
    tenant: &TenantId,
    schedule: &ScheduleId,
    reset: OverrideReset,
    set_at: jiff::Timestamp,
) {
    schedules::set_override(
        &test.database,
        by,
        tenant,
        schedule,
        OverrideRequest {
            forced: ScheduleOutcome::Outside,
            reset,
        },
        set_at,
    )
    .await
    .expect("override");
}

/// The override stored with a schedule, as the database holds it.
async fn stored_override(test: &TestDatabase, schedule: &ScheduleId) -> Option<Value> {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT override_state::text FROM schedules WHERE id = $1::text::uuid",
            &[&schedule.as_str()],
        )
        .await
        .expect("schedule")
        .get::<_, Option<String>>(0)
        .map(|text| serde_json::from_str(&text).unwrap())
}

#[tokio::test]
async fn an_override_until_the_hours_change_is_cleared_by_the_first_read_after_they_have_and_nothing_else_is()
 {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = other_organisation(&test, &operator).await;
    let other_administrator = the_administrator(&test, &other).await;
    let office = schedules::create(database, by, &tenant, &weekday_hours("Office hours"))
        .await
        .expect("schedule");
    let support = schedules::create(database, by, &tenant, &weekday_hours("Support hours"))
        .await
        .expect("schedule");
    let elsewhere = schedules::create(
        database,
        Actor::User(&other_administrator),
        &other,
        &weekday_hours("Office hours"),
    )
    .await
    .expect("the other organisation's schedule");

    // Wednesday 16 September 2026, 16:00 in Amsterdam: the office closes early until the hours next
    // change at 17:30, and support until someone sets it back.
    let set_at: jiff::Timestamp = "2026-09-16T14:00:00.123456789Z".parse().unwrap();
    let before_closing: jiff::Timestamp = "2026-09-16T15:29:59Z".parse().unwrap();
    let closing: jiff::Timestamp = "2026-09-16T15:30:00Z".parse().unwrap();
    force_closed(
        &test,
        by,
        &tenant,
        &office.id,
        OverrideReset::NextChange,
        set_at,
    )
    .await;
    force_closed(
        &test,
        by,
        &tenant,
        &support.id,
        OverrideReset::Manual,
        set_at,
    )
    .await;
    force_closed(
        &test,
        Actor::User(&other_administrator),
        &other,
        &elsewhere.id,
        OverrideReset::NextChange,
        set_at,
    )
    .await;
    let stored = stored_override(&test, &office.id).await;
    assert!(stored.is_some());

    // Until closing time every read keeps it.
    let forced = schedules::get(database, &tenant, &office.id, before_closing)
        .await
        .expect("read");
    assert_eq!(
        forced.override_state.as_ref().map(|state| state.reset),
        Some(OverrideReset::NextChange)
    );
    assert!(
        schedules::list(database, &tenant, before_closing)
            .await
            .expect("list")
            .iter()
            .all(|record| record.override_state.is_some())
    );
    assert!(
        directory::load(database, &tenant, before_closing)
            .await
            .expect("directory")
            .schedule_override(&office.id)
            .is_some()
    );
    assert_eq!(stored_override(&test, &office.id).await, stored);

    // From closing time it has lapsed: a read clears it from storage and answers without it.
    let cleared = schedules::get(database, &tenant, &office.id, closing)
        .await
        .expect("read");
    assert_eq!(cleared.override_state, None);
    assert_eq!(stored_override(&test, &office.id).await, None);
    assert!(
        cleared.updated_at > forced.updated_at,
        "clearing it changes the schedule"
    );
    assert_eq!(
        schedules::get(database, &tenant, &office.id, closing)
            .await
            .expect("read again"),
        cleared
    );

    // The list, and the directory the flows and the simulator read, clear it the same way.
    force_closed(
        &test,
        by,
        &tenant,
        &office.id,
        OverrideReset::NextChange,
        set_at,
    )
    .await;
    let listed = schedules::list(database, &tenant, closing)
        .await
        .expect("list");
    let listed_office = listed
        .iter()
        .find(|record| record.id == office.id)
        .expect("office hours");
    assert_eq!(listed_office.override_state, None);
    assert_eq!(stored_override(&test, &office.id).await, None);
    force_closed(
        &test,
        by,
        &tenant,
        &office.id,
        OverrideReset::NextChange,
        set_at,
    )
    .await;
    let seen = directory::load(database, &tenant, closing)
        .await
        .expect("directory");
    assert!(seen.schedule(&office.id).is_some());
    assert!(seen.schedule_override(&office.id).is_none());
    assert_eq!(stored_override(&test, &office.id).await, None);

    // One forced until someone sets it back stays, however much later it is read.
    assert!(seen.schedule_override(&support.id).is_some());
    let a_year_on: jiff::Timestamp = "2027-09-16T15:30:00Z".parse().unwrap();
    let support = schedules::get(database, &tenant, &support.id, a_year_on)
        .await
        .expect("read");
    assert_eq!(
        support.override_state.as_ref().map(|state| state.reset),
        Some(OverrideReset::Manual)
    );
    assert!(stored_override(&test, &support.id).await.is_some());

    // Reading one organisation's schedules leaves another's as they were.
    assert!(stored_override(&test, &elsewhere.id).await.is_some());

    // Nobody changed anything when it lapsed, so the audit log has nothing for it.
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    assert!(
        log.iter()
            .filter(|entry| entry.action.starts_with("schedule."))
            .all(|entry| ["schedule.created", "schedule.override_set"]
                .contains(&entry.action.as_str())),
        "{log:?}"
    );
    test.finish().await.expect("cleanup");
}

/// Wait until a statement in the test database waits on a lock another connection holds.
async fn a_statement_waits_on_a_lock(test: &TestDatabase) {
    for _ in 0..1000 {
        let waiting: i64 = test
            .database
            .get()
            .await
            .expect("connection")
            .query_one(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
                &[],
            )
            .await
            .expect("activity")
            .get(0);
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("no statement came to wait on the lock");
}

#[tokio::test]
async fn a_read_that_found_an_override_lapsed_leaves_one_set_since_in_place() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let office = schedules::create(database, by, &tenant, &weekday_hours("Office hours"))
        .await
        .expect("schedule");
    // Closed early at 16:00 on Wednesday 16 September 2026, until closing time at 17:30.
    force_closed(
        &test,
        by,
        &tenant,
        &office.id,
        OverrideReset::NextChange,
        "2026-09-16T14:00:00Z".parse().unwrap(),
    )
    .await;

    // After closing time someone forces it again, and has not committed when a read comes across the
    // lapsed override. The read's clearing waits on their row lock.
    let since = ScheduleOverride {
        forced: ScheduleOutcome::Holiday,
        set_at: "2026-09-16T15:45:00Z".parse().unwrap(),
        reset: OverrideReset::Manual,
    };
    let mut connection = database.get().await.expect("connection");
    let transaction = connection.transaction().await.expect("transaction");
    transaction
        .execute(
            "UPDATE schedules SET override_state = $2::text::jsonb WHERE id = $1::text::uuid",
            &[&office.id.as_str(), &serde_json::to_string(&since).unwrap()],
        )
        .await
        .expect("forced again");
    let read_at: jiff::Timestamp = "2026-09-16T15:50:00Z".parse().unwrap();
    let reading = tokio::spawn({
        let database = database.clone();
        let tenant = tenant.clone();
        let id = office.id.clone();
        async move { schedules::get(&database, &tenant, &id, read_at).await }
    });
    a_statement_waits_on_a_lock(&test).await;
    transaction.commit().await.expect("commit");
    drop(connection);

    let read = reading.await.expect("the read ran").expect("read");
    assert_eq!(
        read.override_state, None,
        "the read answers what it found, an override that had lapsed"
    );
    assert_eq!(
        stored_override(&test, &office.id).await,
        Some(serde_json::to_value(&since).unwrap()),
        "the override set since stays"
    );
    assert_eq!(
        schedules::get(database, &tenant, &office.id, read_at)
            .await
            .expect("read again")
            .override_state,
        Some(since)
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_directory_sees_everything_a_flow_can_name() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let prompt = prompts::create(database, by, &tenant, "Hold", &wav(4000))
        .await
        .expect("prompt");
    let schedule: Schedule = serde_json::from_str(
        r#"{ "name": "Office hours", "time_zone": "Europe/Amsterdam",
             "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }"#,
    )
    .unwrap();
    let schedule = schedules::create(database, by, &tenant, &schedule)
        .await
        .expect("schedule");
    let now = "2026-09-16T15:00:00Z".parse().unwrap();
    let forced = schedules::set_override(
        database,
        by,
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
        by,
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
        by,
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

    let seen = directory::load(database, &tenant, now)
        .await
        .expect("directory");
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

    match extensions::delete(database, by, &tenant, &ExtensionId::from("201")).await {
        Err(Error::Conflict(message)) => assert!(message.contains("queue \u{201c}Sales\u{201d}")),
        other => panic!("expected a conflict, got {other:?}"),
    }
    let mut stranger = queue.settings.clone();
    stranger.members[0].extension = ExtensionId::from("999");
    assert!(matches!(
        queues::update(database, by, &tenant, &queue.id, &stranger).await,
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
            by,
            &tenant,
            &MailboxId::from("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"),
            &MailboxSettings {
                name: "Nobody".to_owned(),
                greeting: None,
                max_message_secs: None,
                email_delivery: EmailDelivery::Off,
            }
        )
        .await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_flow_goes_from_draft_to_live_and_back() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let created = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    assert_eq!(created.summary.revision, 1);
    assert!(created.summary.draft_changed);

    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    match flows::publish(database, by, &tenant, &id, 1, &seen)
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

    match flows::publish(database, by, &tenant, &id, 2, &seen)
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
    let other = flows::create(
        database,
        by,
        &tenant,
        "Support line",
        FlowDirection::Inbound,
    )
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
    match flows::publish(database, by, &tenant, &other.summary.id, 2, &seen).await {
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
        flows::publish(database, by, &tenant, &id, 3, &seen)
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
    let rolled_back = flows::make_live(database, by, &tenant, &id, 1, &seen)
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

    flows::delete(database, by, &tenant, &id)
        .await
        .expect("delete");
    let freed = flows::publish(database, by, &tenant, &other.summary.id, 2, &seen)
        .await
        .expect("publish");
    assert!(
        matches!(freed, PublishOutcome::Published { version: 1, .. }),
        "the number is free again"
    );

    // Creating, publishing, making live and deleting are logged; saved drafts and refused publishes
    // are not.
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str)> = log
        .iter()
        .take_while(|entry| entry.action.starts_with("flow."))
        .map(|entry| (entry.action.as_str(), entry.subject.as_str()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("flow.published", "Support line version 1"),
            ("flow.deleted", "Main line"),
            ("flow.made_live", "Main line version 1"),
            ("flow.published", "Main line version 2"),
            ("flow.created", "Support line"),
            ("flow.published", "Main line version 1"),
            ("flow.created", "Main line"),
        ]
    );
    assert!(
        log.iter()
            .take(recorded.len())
            .all(|entry| entry.actor == "Alex Morgan")
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_toggle_lists_the_flows_whose_draft_or_live_version_branches_on_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");
    assert!(night.used_in.is_empty());
    toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Lunch break".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    let published = |outcome: PublishOutcome| matches!(outcome, PublishOutcome::Published { .. });

    // One flow for each way of naming it: in the draft only, in the live version only, in both, and
    // in neither.
    let draft_only = flows::create(database, by, &tenant, "Night line", FlowDirection::Inbound)
        .await
        .expect("flow")
        .summary
        .id;
    flows::save_draft(
        database,
        &tenant,
        &draft_only,
        1,
        &override_flow("Night line", "+15550101", &night.id),
    )
    .await
    .expect("save");
    let live_only = flows::create(
        database,
        by,
        &tenant,
        "Support line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;
    flows::save_draft(
        database,
        &tenant,
        &live_only,
        1,
        &override_flow("Support line", "+15550102", &night.id),
    )
    .await
    .expect("save");
    assert!(published(
        flows::publish(database, by, &tenant, &live_only, 2, &seen)
            .await
            .expect("publish")
    ));
    flows::save_draft(
        database,
        &tenant,
        &live_only,
        2,
        &ring_flow("Support line", "+15550102", "201"),
    )
    .await
    .expect("save");
    let both = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow")
        .summary
        .id;
    flows::save_draft(
        database,
        &tenant,
        &both,
        1,
        &override_flow("Main line", "+15550100", &night.id),
    )
    .await
    .expect("save");
    assert!(published(
        flows::publish(database, by, &tenant, &both, 2, &seen)
            .await
            .expect("publish")
    ));
    let neither = flows::create(database, by, &tenant, "Sales line", FlowDirection::Inbound)
        .await
        .expect("flow")
        .summary
        .id;
    flows::save_draft(
        database,
        &tenant,
        &neither,
        1,
        &ring_flow("Sales line", "+15550103", "202"),
    )
    .await
    .expect("save");
    assert!(published(
        flows::publish(database, by, &tenant, &neither, 2, &seen)
            .await
            .expect("publish")
    ));

    // Another organisation's draft names the same toggle.
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let stranger = flows::create(
        database,
        Actor::Operator(&operator),
        &other,
        "Main line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;
    flows::save_draft(
        database,
        &other,
        &stranger,
        1,
        &override_flow("Main line", "+15550199", &night.id),
    )
    .await
    .expect("save");

    let use_of = |flow: &FlowId, name: &str, draft: bool, live: bool| FlowUse {
        flow_id: flow.clone(),
        flow: name.to_owned(),
        draft,
        live,
    };
    let everywhere = vec![
        use_of(&both, "Main line", true, true),
        use_of(&draft_only, "Night line", true, false),
        use_of(&live_only, "Support line", false, true),
    ];
    let listed = toggles::list(database, &tenant).await.expect("list");
    assert_eq!(
        listed
            .iter()
            .map(|toggle| toggle.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Lunch break", "Night service"]
    );
    assert!(listed[0].used_in.is_empty());
    assert_eq!(listed[1].used_in, everywhere);
    let connection = database.get().await.expect("connection");
    assert_eq!(
        references::flows_using(&*connection, &other, &[Reference::Toggle(&night.id)])
            .await
            .expect("the other organisation's uses"),
        vec![vec![use_of(&stranger, "Main line", true, false)]]
    );
    drop(connection);

    // Flipping it answers with its uses, and while a flow uses it, it stays.
    let flipped = toggles::update(
        database,
        by,
        &tenant,
        &night.id,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: true,
        },
    )
    .await
    .expect("flipped");
    assert!(flipped.on);
    assert_eq!(flipped.used_in, everywhere);
    match toggles::delete(database, by, &tenant, &night.id).await {
        Err(Error::Conflict(message)) => assert_eq!(
            message,
            "the toggle is still used by flow \u{201c}Main line\u{201d}, the draft of flow \
             \u{201c}Night line\u{201d}, the live version of flow \u{201c}Support line\u{201d}"
        ),
        other => panic!("expected a conflict, got {other:?}"),
    }

    // A deleted flow uses nothing; once none of its own organisation's flows do, the toggle goes.
    flows::delete(database, by, &tenant, &both)
        .await
        .expect("delete");
    assert_eq!(
        toggles::list(database, &tenant).await.expect("list")[1].used_in,
        everywhere[1..]
    );
    flows::delete(database, by, &tenant, &draft_only)
        .await
        .expect("delete");
    flows::delete(database, by, &tenant, &live_only)
        .await
        .expect("delete");
    assert!(
        toggles::list(database, &tenant).await.expect("list")[1]
            .used_in
            .is_empty()
    );
    toggles::delete(database, by, &tenant, &night.id)
        .await
        .expect("an unused toggle goes");
    test.finish().await.expect("cleanup");
}

/// A SIP message as the collector would have filed it.
fn sip_packet(call_id: &str, at: jiff::Timestamp, first_line: &str) -> Packet {
    Packet {
        captured_at: at,
        call_id: call_id.to_owned(),
        protocol: 1,
        transport: 17,
        source_address: "192.0.2.10".to_owned(),
        source_port: 5060,
        destination_address: "192.0.2.20".to_owned(),
        destination_port: 5060,
        capture_id: 2001,
        node: Some("siphon-sip".to_owned()),
        summary: Some(first_line.to_owned()),
        payload: format!("{first_line}\r\nCall-ID: {call_id}\r\n\r\n").into_bytes(),
        attribution: None,
    }
}

/// An RTCP receiver report block (RFC 3550 section 6.4.2) losing `fraction_lost`/256 of its packets.
fn rtcp_packet(call_id: &str, at: jiff::Timestamp, fraction_lost: u8, jitter: u32) -> Packet {
    let mut payload = vec![0x81, 201];
    payload.extend(7u16.to_be_bytes());
    payload.extend(0x1234_5678u32.to_be_bytes());
    payload.extend(0xdead_beefu32.to_be_bytes());
    payload.push(fraction_lost);
    payload.extend([0, 0, 12]);
    payload.extend(4000u32.to_be_bytes());
    payload.extend(jitter.to_be_bytes());
    payload.extend([0; 8]);
    Packet {
        captured_at: at,
        call_id: call_id.to_owned(),
        protocol: 5,
        transport: 17,
        source_address: "192.0.2.10".to_owned(),
        source_port: 16384,
        destination_address: "192.0.2.20".to_owned(),
        destination_port: 16385,
        capture_id: 2002,
        node: Some("siphon-rtp".to_owned()),
        summary: None,
        payload,
        attribution: None,
    }
}

#[tokio::test]
async fn captured_traffic_is_kept_per_call_and_read_back_as_quality_and_a_pcap() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let now: jiff::Timestamp = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");

    let call = "3c26700a1e91@192.0.2.10";
    let later = |seconds: i64| {
        now.checked_add(jiff::SignedDuration::from_secs(seconds))
            .expect("in range")
    };
    let packets = vec![
        sip_packet(call, now, "INVITE sip:201@pbx.example"),
        sip_packet(call, later(1), "200 OK"),
        rtcp_packet(call, later(5), 0, 40),
        rtcp_packet(call, later(10), 26, 400),
        sip_packet("another@192.0.2.11", later(2), "OPTIONS sip:pbx.example"),
    ];
    assert_eq!(capture::store(database, &packets).await.expect("store"), 5);
    assert_eq!(capture::store(database, &[]).await.expect("nothing"), 0);

    let since = now
        .checked_sub(jiff::SignedDuration::from_hours(1))
        .expect("in range");
    let listed =
        |kind| capture::recent_exchanges(database, CaptureScope::Everything, kind, since, 10);
    let exchanges = listed(None).await.expect("exchanges");
    assert_eq!(exchanges.len(), 2);
    let summary = exchanges
        .iter()
        .find(|entry| entry.call_id == call)
        .expect("the call");
    assert_eq!(summary.packets, 4);
    assert_eq!(summary.sip_packets, 2);
    assert_eq!(summary.rtcp_packets, 2);
    assert_eq!(
        summary.first_line.as_deref(),
        Some("INVITE sip:201@pbx.example")
    );
    assert_eq!(summary.method.as_deref(), Some("INVITE"));
    assert_eq!(summary.kind, ExchangeKind::Call);
    assert_eq!(summary.source_address, "192.0.2.10");
    assert!(summary.nodes.contains(&"siphon-sip".to_owned()));
    assert!(summary.nodes.contains(&"siphon-rtp".to_owned()));

    // The keepalive is listed as what it is, not as a call, and each kind can be asked for alone. The
    // response captured for the call names no method, so it does not decide the call's kind either.
    let keepalive = exchanges
        .iter()
        .find(|entry| entry.call_id == "another@192.0.2.11")
        .expect("the keepalive");
    assert_eq!(keepalive.kind, ExchangeKind::Keepalive);
    assert_eq!(keepalive.method.as_deref(), Some("OPTIONS"));
    let only_calls = listed(Some(ExchangeKind::Call)).await.expect("calls");
    assert_eq!(
        only_calls
            .iter()
            .map(|entry| &entry.call_id)
            .collect::<Vec<_>>(),
        vec![call]
    );
    let only_keepalives = listed(Some(ExchangeKind::Keepalive))
        .await
        .expect("keepalives");
    assert_eq!(
        only_keepalives
            .iter()
            .map(|entry| &entry.call_id)
            .collect::<Vec<_>>(),
        vec!["another@192.0.2.11"]
    );
    for empty in [
        ExchangeKind::Registration,
        ExchangeKind::Subscription,
        ExchangeKind::Other,
        ExchangeKind::Media,
    ] {
        assert!(
            listed(Some(empty)).await.expect("a kind").is_empty(),
            "nothing captured here is {empty:?}"
        );
    }

    let stored = capture::exchange_packets(database, CaptureScope::Everything, call, 100)
        .await
        .expect("packets");
    assert_eq!(stored.len(), 4);
    assert!(stored[0].text().expect("SIP is text").starts_with("INVITE"));
    assert_eq!(stored[2].text(), None, "RTCP is not text");

    let quality = capture::quality(&stored).expect("the call had RTCP");
    assert_eq!(quality.reports, 2);
    assert!((quality.worst_loss_percent - 10.156).abs() < 0.01);
    assert!((quality.worst_jitter_ms - 50.0).abs() < 0.001);
    assert!(
        quality.mos < 3.6,
        "ten percent lost is not a good call: {}",
        quality.mos
    );

    let pcap = capture::as_pcap(&stored);
    assert_eq!(&pcap[0..4], &0xa1b2_c3d4u32.to_be_bytes(), "classic pcap");
    let text = String::from_utf8_lossy(&pcap);
    assert!(
        text.contains("INVITE sip:201@pbx.example"),
        "the SIP is in the file"
    );

    assert!(matches!(
        capture::exchange_packets(database, CaptureScope::Everything, "never-happened", 10).await,
        Err(Error::NotFound("exchange"))
    ));
    test.finish().await.expect("cleanup");
}

/// A HEP packet as a sender put it on the wire, for the tests that go through the ingest filter.
fn hep_captured(payload: &[u8], at: jiff::Timestamp) -> capture::hep::Captured {
    capture::hep::Captured {
        source: "192.0.2.10".parse().expect("address"),
        source_port: 5060,
        destination: "192.0.2.20".parse().expect("address"),
        destination_port: 5060,
        seconds: u32::try_from(at.as_second()).expect("after the epoch"),
        microseconds: 0,
        protocol: capture::hep::PROTOCOL_SIP,
        transport: capture::hep::TRANSPORT_UDP,
        capture_id: 2001,
        correlation_id: None,
        node: Some("siphon-sip".to_owned()),
        payload: payload.to_vec(),
    }
}

#[tokio::test]
async fn a_keepalive_never_reaches_storage_and_a_registration_does() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let now: jiff::Timestamp = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");

    // A trunk's keepalive and its answer, a phone's keepalive and its challenge: the whole transaction,
    // in both directions, the way it arrives every refresh interval.
    let keepalives: &[&[u8]] = &[
        b"OPTIONS sip:pbx.example SIP/2.0\r\nCall-ID: ping-in@192.0.2.10\r\nCSeq: 1 OPTIONS\r\n\r\n",
        b"SIP/2.0 200 OK\r\nCall-ID: ping-in@192.0.2.10\r\nCSeq: 1 OPTIONS\r\n\r\n",
        b"OPTIONS sip:carrier.example SIP/2.0\r\nCall-ID: ping-out@192.0.2.20\r\nCSeq: 7 OPTIONS\r\n\r\n",
        b"SIP/2.0 401 Unauthorized\r\nCall-ID: ping-out@192.0.2.20\r\nCSeq: 7 OPTIONS\r\n\r\n",
    ];
    // A registration and its challenge, and a call: what the filter must leave alone.
    let kept: &[&[u8]] = &[
        b"REGISTER sip:pbx.example SIP/2.0\r\nCall-ID: reg@192.0.2.10\r\nCSeq: 1 REGISTER\r\n\r\n",
        b"SIP/2.0 401 Unauthorized\r\nCall-ID: reg@192.0.2.10\r\nCSeq: 1 REGISTER\r\n\r\n",
        b"INVITE sip:201@pbx.example SIP/2.0\r\nCall-ID: call@192.0.2.10\r\nCSeq: 1 INVITE\r\n\r\n",
    ];
    let mut packets = Vec::new();
    for payload in keepalives.iter().chain(kept) {
        if let Ok(packet) = Packet::from_hep(hep_captured(payload, now)) {
            packets.push(packet);
        }
    }
    assert_eq!(
        packets.len(),
        kept.len(),
        "only the registration and the call survive the ingest filter"
    );
    assert_eq!(
        capture::store(database, &packets).await.expect("store"),
        kept.len() as u64
    );

    let since = now
        .checked_sub(jiff::SignedDuration::from_hours(1))
        .expect("in range");
    let listed =
        |kind| capture::recent_exchanges(database, CaptureScope::Everything, kind, since, 50);
    let mut call_ids: Vec<String> = listed(None)
        .await
        .expect("exchanges")
        .into_iter()
        .map(|exchange| exchange.call_id)
        .collect();
    call_ids.sort();
    assert_eq!(
        call_ids,
        vec!["call@192.0.2.10".to_owned(), "reg@192.0.2.10".to_owned()],
        "neither keepalive exchange was stored"
    );
    assert!(
        listed(Some(ExchangeKind::Keepalive))
            .await
            .expect("keepalives")
            .is_empty(),
        "there is no keepalive to read back"
    );
    let registration = listed(Some(ExchangeKind::Registration))
        .await
        .expect("registrations");
    assert_eq!(registration.len(), 1, "the REGISTER is still captured");
    assert_eq!(registration[0].call_id, "reg@192.0.2.10");
    assert_eq!(
        registration[0].sip_packets, 2,
        "its challenge is captured with it"
    );
    // And the payloads are really there to read, not merely counted.
    let stored =
        capture::exchange_packets(database, CaptureScope::Everything, "reg@192.0.2.10", 10)
            .await
            .expect("packets");
    assert!(
        stored[0]
            .text()
            .expect("SIP is text")
            .starts_with("REGISTER")
    );
    assert!(matches!(
        capture::exchange_packets(database, CaptureScope::Everything, "ping-in@192.0.2.10", 10)
            .await,
        Err(Error::NotFound("exchange"))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_months_an_older_release_captured_into_become_days_without_their_keepalives() {
    // Schema 26 is the last whose release partitioned captured traffic by the month.
    let test = TestDatabase::migrated_to(26).await.expect("test database");
    let database = &test.database;
    let now = jiff::Timestamp::now();
    let today = now.to_zoned(jiff::tz::TimeZone::UTC).date();
    let days_ago = |days: i64| {
        now.checked_sub(jiff::SignedDuration::from_hours(days * 24))
            .expect("in range")
    };

    // The month partitions that release made, covering everything the rows below fall in.
    {
        let connection = database.get().await.expect("connection");
        let two_back = today
            .checked_sub(jiff::ToSpan::months(2))
            .expect("two months back");
        let mut month =
            jiff::civil::Date::new(two_back.year(), two_back.month(), 1).expect("the first");
        for _ in 0..4 {
            let next = month
                .checked_add(jiff::ToSpan::month(1))
                .expect("the next month");
            connection
                .batch_execute(&format!(
                    "CREATE TABLE IF NOT EXISTS capture_packets_{}_{:02}
                         PARTITION OF capture_packets
                         FOR VALUES FROM ('{month} 00:00:00+00') TO ('{next} 00:00:00+00')",
                    month.year(),
                    month.month()
                ))
                .await
                .expect("a month of its own");
            month = next;
        }
    }

    // A call inside the window, a call well outside it, and a keepalive transaction inside it: the
    // request and the 200 OK that names OPTIONS only in its CSeq.
    let keepalive = |first_line: &str, call_id: &str| Packet {
        payload: format!("{first_line}\r\nCall-ID: {call_id}\r\nCSeq: 4 OPTIONS\r\n\r\n")
            .into_bytes(),
        ..sip_packet(call_id, days_ago(2), first_line)
    };
    capture::store(
        database,
        &[
            sip_packet(
                "inside@192.0.2.10",
                days_ago(2),
                "INVITE sip:201@pbx.example",
            ),
            sip_packet(
                "outside@192.0.2.10",
                days_ago(40),
                "INVITE sip:202@pbx.example",
            ),
            keepalive("OPTIONS sip:pbx.example", "ping@192.0.2.10"),
            keepalive("200 OK", "ping@192.0.2.10"),
        ],
    )
    .await
    .expect("store, as that release did");

    {
        let mut connection = database.get().await.expect("connection");
        let report = migrate(&mut connection, MIGRATIONS).await.expect("migrate");
        // 27 repartitions the captured traffic; 28 to 42 ride along and add an organisation's AI
        // providers, the diversion headers a trunk sends, the models on those providers, the legs a call
        // placed, its voice bot, a call's transcript, the blocks of numbers a flow claims, an operator's
        // way into an organisation, the invites that bring in another operator, an organisation's roles,
        // the SMTP server mail leaves through, who shares a mailbox and placed a call, the voicemail email
        // outbox, the name and id that make a voice bot one of several, and whether a bot is reached at
        // somebody else's endpoint or run by this deployment, what a call out offers a carrier for its
        // media, the feature codes an organisation's own phones may dial, and where a call's audio is
        // sent to be transcribed, the parts a recorded call's audio is kept in, whether that
        // transcriber is somebody else's endpoint or one this deployment runs, the third thing a model
        // may be set up for, the deployment's brand, its dark accent and its files, and the language each
        // person sees, the IMS lines an extension is reached through, the theme a brand's pages open in,
        // the voice bot the operator provides, whether a new organisation starts with a flow to it, what a
        // bot is told about a call, the IMS registrations of an IMS line's devices, the operator's own tokens,
        // the language an invite was issued in, the token and trunk of a call placed through the API, the
        // second thing a feature code may do, the node each process runs as with the leader lease, whether
        // an organisation is disabled, the order registration pushes are kept in, the Teams subdomain of an
        // organisation with the extensions that ring a Teams user, the node each registration, call and leg
        // was written by, which SIP credentials changed, which node registers each trunk, a voice bot's wider plain-ws check, whether organisations may add bots, an organisation's own address rules, whether a call out leaves from a trunk's owner how the engine treats a voice bot's audio and the operator's country and network rules, none of which
        // a capture reads.
        assert_eq!(
            report.applied,
            vec![
                27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47,
                48, 49, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68,
                69, 70, 71, 72, 73, 74, 75,
            ]
        );
    }

    // Every partition is a day now, and no month is left for the sweep to wait a month on.
    let names: Vec<String> = {
        let connection = database.get().await.expect("connection");
        connection
            .query(
                "SELECT child.relname::text
                 FROM pg_inherits
                 JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
                 JOIN pg_class child ON child.oid = pg_inherits.inhrelid
                 WHERE parent.relname = 'capture_packets'
                 ORDER BY 1",
                &[],
            )
            .await
            .expect("partitions")
            .iter()
            .map(|row| row.get(0))
            .collect()
    };
    assert!(!names.is_empty(), "the days of the window were created");
    for name in &names {
        assert_eq!(
            name.split('_').count(),
            5,
            "{name} is not a day (capture_packets_YYYY_MM_DD)"
        );
    }

    // The call inside the window came with it; the one outside did not, and neither did the keepalive.
    let since = days_ago(60);
    let call_ids: Vec<String> =
        capture::recent_exchanges(database, CaptureScope::Everything, None, since, 50)
            .await
            .expect("exchanges")
            .into_iter()
            .map(|exchange| exchange.call_id)
            .collect();
    assert_eq!(
        call_ids,
        vec!["inside@192.0.2.10".to_owned()],
        "the window is carried over, the keepalive is left behind with what is past the window"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn capture_retention_drops_the_days_past_the_window_and_keeps_the_boundary() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let now: jiff::Timestamp = "2026-09-27T15:28:00Z".parse().expect("timestamp");
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");
    let sweeper = leading(database).await;

    // A packet on each of the days around the seven-day boundary, plus one in a month partitioned the
    // way a release before the grain changed would have.
    let day =
        |date: &str| -> jiff::Timestamp { format!("{date}T12:00:00Z").parse().expect("timestamp") };
    for date in ["2026-09-18", "2026-09-19", "2026-09-20", "2026-09-21"] {
        let start = day(date).to_zoned(jiff::tz::TimeZone::UTC).date();
        let connection = database.get().await.expect("connection");
        connection
            .batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS capture_packets_{}_{:02}_{:02}
                     PARTITION OF capture_packets
                     FOR VALUES FROM ('{start} 00:00:00+00') TO ('{} 00:00:00+00')",
                start.year(),
                start.month(),
                start.day(),
                start.tomorrow().expect("the next day")
            ))
            .await
            .expect("a day of its own");
        capture::store(
            database,
            &[sip_packet(
                &format!("on-{date}@192.0.2.10"),
                day(date),
                "INVITE sip:201@pbx.example",
            )],
        )
        .await
        .expect("store");
    }
    {
        let connection = database.get().await.expect("connection");
        connection
            .batch_execute(
                "CREATE TABLE capture_packets_2026_06 PARTITION OF capture_packets
                 FOR VALUES FROM ('2026-06-01 00:00:00+00') TO ('2026-07-01 00:00:00+00')",
            )
            .await
            .expect("a month from before the grain changed");
    }

    // A day begins at UTC midnight, not at midnight wherever the session is set: the very first instant
    // of the 20th lands in the 20th's own partition, whatever the connection's time zone.
    // A day begins at UTC midnight, said outright in every bound, not left to whatever time zone the
    // session happens to be set to. Proven from a session well away from UTC: a partition made there
    // the way the collector makes them lines up with the ones already here, while the same bound
    // written as a bare date runs into the day beside it and is refused. That is what would be lost if
    // the offset were dropped: partitions made under two different sessions either collide, as here, or
    // leave a gap between them that a packet has nowhere to go in.
    {
        // Two days nothing else has made, and they are worked out from the real clock rather than
        // written down: the migration creates the retention window around `now()`, so a fixed pair of
        // dates eventually falls inside it and the create below collides with the migration's own
        // partition instead of with the neighbour this is about. Well past that window, so the prune
        // assertions after this block are untouched — a day in the future is never past the window.
        let midnight = jiff::Timestamp::now()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date()
            .checked_add(jiff::ToSpan::days(60))
            .expect("a day well past the retention window");
        let before = midnight.yesterday().expect("the day before");
        let after = midnight.tomorrow().expect("the day after");
        let named = |day: jiff::civil::Date| {
            format!(
                "capture_packets_{:04}_{:02}_{:02}",
                day.year(),
                day.month(),
                day.day()
            )
        };
        let connection = database.get().await.expect("connection");
        connection
            .batch_execute(&format!(
                "CREATE TABLE {} PARTITION OF capture_packets
                 FOR VALUES FROM ('{before} 00:00:00+00') TO ('{midnight} 00:00:00+00')",
                named(before)
            ))
            .await
            .expect("the neighbour a bare date would run into");
        connection
            // Ahead of UTC, so a bare date means an instant inside the previous day rather than one
            // after it: the collision is the half of the hazard a create can report.
            .batch_execute("SET TIME ZONE 'Asia/Tokyo'")
            .await
            .expect("a session away from UTC");
        let bare = connection
            .batch_execute(&format!(
                "CREATE TABLE {} PARTITION OF capture_packets
                 FOR VALUES FROM ('{midnight}') TO ('{after}')",
                named(midnight)
            ))
            .await;
        assert!(
            bare.is_err(),
            "a bare date means midnight in the session's zone, which runs into the day beside it"
        );
        connection
            .batch_execute(&format!(
                "CREATE TABLE {} PARTITION OF capture_packets
                 FOR VALUES FROM ('{midnight} 00:00:00+00') TO ('{after} 00:00:00+00')",
                named(midnight)
            ))
            .await
            .expect("the offset said outright lines the day up");
        connection
            .execute(
                &format!(
                    "INSERT INTO capture_packets (captured_at, call_id, protocol, transport,
                         source_address, source_port, destination_address, destination_port, payload)
                     VALUES ('{midnight}T00:00:00Z', 'at-midnight@192.0.2.10', 1, 17,
                         '192.0.2.10', 5060, '192.0.2.20', 5060, ''::bytea)"
                ),
                &[],
            )
            .await
            .expect("the first instant of that day");
        let holds: String = connection
            .query_one(
                "SELECT tableoid::regclass::text FROM capture_packets
                 WHERE call_id = 'at-midnight@192.0.2.10'",
                &[],
            )
            .await
            .expect("the packet")
            .get(0);
        assert_eq!(
            holds,
            named(midnight),
            "UTC midnight is the first instant of that UTC day, whatever the session is set to"
        );
        // The connection goes back to the pool, so it must not take that time zone with it.
        connection
            .batch_execute("RESET TIME ZONE")
            .await
            .expect("reset");
    }

    // Seven days back from the 27th cuts at the 20th. The 20th's own partition runs to the 21st, so it
    // is not yet wholly past the window and stays: the window is rounded up, never down.
    let mut dropped = capture::prune(database, &sweeper, 7, now)
        .await
        .expect("prune")
        .expect("the leader sweeps");
    dropped.sort();
    assert_eq!(
        dropped,
        vec![
            "capture_packets_2026_06".to_owned(),
            "capture_packets_2026_09_18".to_owned(),
            "capture_packets_2026_09_19".to_owned(),
        ],
        "every day wholly past the window goes, and a legacy month by the same rule"
    );
    let since = day("2026-09-01");
    let left: Vec<String> =
        capture::recent_exchanges(database, CaptureScope::Everything, None, since, 50)
            .await
            .expect("exchanges")
            .into_iter()
            .map(|exchange| exchange.call_id)
            .collect();
    assert_eq!(
        left,
        vec![
            "at-midnight@192.0.2.10".to_owned(),
            "on-2026-09-21@192.0.2.10".to_owned(),
            "on-2026-09-20@192.0.2.10".to_owned()
        ],
        "the boundary day is kept and the day before it is gone"
    );

    // Running again changes nothing, and a node that does not lead drops nothing even with everything
    // past the window: the lease, not a lock taken per sweep, is what keeps two nodes from both sweeping.
    let again = capture::prune(database, &sweeper, 7, now)
        .await
        .expect("prune")
        .expect("the leader sweeps");
    assert!(again.is_empty(), "there is nothing left past the window");
    let follower = node(database, "pbx-node-b").await;
    assert_eq!(
        capture::prune(database, &follower, 1, now)
            .await
            .expect("prune"),
        None,
        "a sweep on a node that does not lead drops nothing, even with everything past the window"
    );
    assert!(
        !capture::prune(database, &sweeper, 1, now)
            .await
            .expect("prune")
            .expect("the leader sweeps")
            .is_empty(),
        "the positive control: the leader's sweep with the same window drops what is past it"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_dialled_number_resolves_to_the_live_version_of_its_flow() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    let lookup = |number: &'static str| flows::live_for_number(database, number);
    assert!(
        lookup("+15550100").await.expect("lookup").is_none(),
        "nothing is published yet"
    );

    let created = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    flows::save_draft(
        database,
        &tenant,
        &id,
        1,
        &ring_flow("Main line", "+15550100", "201"),
    )
    .await
    .expect("save");
    assert!(matches!(
        flows::publish(database, by, &tenant, &id, 2, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { version: 1, .. }
    ));
    let live = lookup("+15550100")
        .await
        .expect("lookup")
        .expect("the number leads somewhere");
    assert_eq!(live.tenant, tenant);
    assert_eq!(live.flow_id, id);
    assert_eq!(live.version, 1);
    assert_eq!(live.document, ring_flow("Main line", "+15550100", "201"));
    assert!(
        lookup("+15550199").await.expect("lookup").is_none(),
        "an unknown number leads nowhere"
    );

    // New calls enter the newest version; making an earlier one live again takes them back there.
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
        flows::publish(database, by, &tenant, &id, 3, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { version: 2, .. }
    ));
    let live = lookup("+15550100").await.expect("lookup").expect("live");
    assert_eq!(live.version, 2);
    assert_eq!(live.document, ring_flow("Main line", "+15550100", "202"));
    flows::make_live(database, by, &tenant, &id, 1, &seen)
        .await
        .expect("make live")
        .expect("still valid");
    let live = lookup("+15550100").await.expect("lookup").expect("live");
    assert_eq!(live.version, 1);
    assert_eq!(live.document, ring_flow("Main line", "+15550100", "201"));

    // A number the live version no longer carries stops leading here.
    flows::save_draft(
        database,
        &tenant,
        &id,
        3,
        &ring_flow("Main line", "+15550101", "201"),
    )
    .await
    .expect("save");
    assert!(matches!(
        flows::publish(database, by, &tenant, &id, 4, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { version: 3, .. }
    ));
    assert!(lookup("+15550100").await.expect("lookup").is_none());
    assert_eq!(
        lookup("+15550101")
            .await
            .expect("lookup")
            .expect("live")
            .version,
        3
    );

    flows::delete(database, by, &tenant, &id)
        .await
        .expect("delete");
    assert!(
        lookup("+15550101").await.expect("lookup").is_none(),
        "a deleted flow leads nowhere"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_did_resolves_to_its_flow_whether_the_call_carries_the_plus_or_not() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");

    // The operator claims the DID in E.164 with the leading +, as a person enters it.
    let created = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    flows::save_draft(
        database,
        &tenant,
        &id,
        1,
        &ring_flow("Main line", "+15550123", "201"),
    )
    .await
    .expect("save");
    assert!(matches!(
        flows::publish(database, by, &tenant, &id, 2, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { version: 1, .. }
    ));

    // A carrier delivers the DID without the +; it still reaches the flow, and the form with the + does too.
    for dialled in ["15550123", "+15550123"] {
        assert_eq!(
            flows::live_for_number(database, dialled)
                .await
                .expect("lookup")
                .expect("the DID leads to its flow")
                .flow_id,
            id,
            "{dialled}"
        );
    }
    // A different number is still nobody's.
    assert!(
        flows::live_for_number(database, "15550124")
            .await
            .expect("lookup")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

/// A flow that hangs up, claiming exactly what `claim` says.
fn claiming_flow(name: &str, claim: Inbound) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(claim),
            },
            Node {
                id: NodeId::from("bye"),
                position: Position::default(),
                label: None,
                block: Block::HangUp,
            },
        ],
        edges: vec![Edge {
            from: NodeId::from("inbound"),
            port: port::NEXT.into(),
            to: NodeId::from("bye"),
        }],
    }
}

fn block_of(from: &str, to: &str) -> NumberRange {
    NumberRange {
        from: from.to_owned(),
        to: to.to_owned(),
    }
}

/// Create, draft and publish a flow of `tenant` claiming `claim`; the flow's id, or why publishing was
/// refused.
async fn publish_claiming(
    test: &TestDatabase,
    tenant: &TenantId,
    by: Actor<'_>,
    name: &str,
    claim: Inbound,
) -> Result<FlowId, siphon_pbx_core::Error> {
    let database = &test.database;
    let seen = directory::load(database, tenant, now())
        .await
        .expect("directory");
    let created = flows::create(database, by, tenant, name, FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    flows::save_draft(database, tenant, &id, 1, &claiming_flow(name, claim))
        .await
        .expect("save");
    match flows::publish(database, by, tenant, &id, 2, &seen).await? {
        PublishOutcome::Published { .. } => Ok(id),
        PublishOutcome::Refused { validation } => {
            panic!("the flow {name} does not validate: {:?}", validation.issues)
        }
    }
}

#[tokio::test]
async fn a_number_in_a_claimed_block_reaches_its_flow_and_one_outside_the_block_reaches_nothing() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    // A block of ten consecutive numbers, claimed with the leading + an operator naturally types.
    let block = publish_claiming(
        &test,
        &tenant,
        by,
        "Sales block",
        Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the block");

    // Every number of the block reaches it, in both spellings, though no row names any of them.
    for dialled in [
        "15550140",
        "+15550140",
        "15550143",
        "+15550143",
        "15550149",
        "+15550149",
    ] {
        assert_eq!(
            flows::live_for_number(database, dialled)
                .await
                .expect("lookup")
                .expect("a number of the block leads to its flow")
                .flow_id,
            block,
            "{dialled}"
        );
    }
    // And the numbers either side of it reach nothing, which is what stops this passing for a block that
    // claims everything. So do a longer number sharing the block's digits, since a block spans numbers of
    // one length only.
    for outside in ["15550139", "15550150", "+15550139", "155501430", "1555014"] {
        assert!(
            flows::live_for_number(database, outside)
                .await
                .expect("lookup")
                .is_none(),
            "{outside} is outside the block and nothing else claims it"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_number_named_outright_beats_a_block_that_holds_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    let block = publish_claiming(
        &test,
        &tenant,
        by,
        "Sales block",
        Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the block");
    // A direct line inside the block, claimed by name. Publishing it is allowed on purpose: a number a
    // person named is the more specific claim, and refusing it would make "the block goes to reception
    // except this one desk" impossible to express.
    let direct = publish_claiming(
        &test,
        &tenant,
        by,
        "Direct line",
        Inbound {
            numbers: vec!["+15550145".to_owned()],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the direct line");

    for dialled in ["15550145", "+15550145"] {
        assert_eq!(
            flows::live_for_number(database, dialled)
                .await
                .expect("lookup")
                .expect("the named number leads somewhere")
                .flow_id,
            direct,
            "{dialled}: the number named outright wins"
        );
    }
    // Its neighbours in the same block are untouched, so the named number took one number and not the
    // block: without that, a test asserting the direct line wins would also pass if it had swallowed
    // everything.
    for dialled in ["15550144", "15550146"] {
        assert_eq!(
            flows::live_for_number(database, dialled)
                .await
                .expect("lookup")
                .expect("its neighbours still lead to the block")
                .flow_id,
            block,
            "{dialled}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn two_flows_may_not_claim_blocks_that_hold_the_same_number() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    // The second organisation was created outright rather than invited, so it has no administrator of its
    // own; the operator acts for it.
    let for_them = Actor::Operator(&operator);

    publish_claiming(
        &test,
        &tenant,
        by,
        "Sales block",
        Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the first block");

    // An overlapping block of the same organisation is refused, and the message names the flow holding it
    // so the person can go and change the right one.
    let refused = publish_claiming(
        &test,
        &tenant,
        by,
        "Support block",
        Inbound {
            ranges: vec![block_of("+15550145", "+15550159")],
            ..Inbound::default()
        },
    )
    .await
    .expect_err("an overlapping block is refused");
    match &refused {
        siphon_pbx_core::Error::Conflict(message) => {
            assert!(
                message.contains("15550140-15550149") && message.contains("Sales block"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }

    // And across organisations, where the other flow's name is not theirs to see: a number leads to one
    // flow on the whole system, blocks included.
    let refused = publish_claiming(
        &test,
        &other,
        for_them,
        "Their block",
        Inbound {
            ranges: vec![block_of("+15550100", "+15550145")],
            ..Inbound::default()
        },
    )
    .await
    .expect_err("another organisation's overlapping block is refused");
    match &refused {
        siphon_pbx_core::Error::Conflict(message) => {
            assert!(
                message.contains("in use elsewhere on this system")
                    && !message.contains("Sales block"),
                "{message}"
            );
        }
        other => panic!("{other:?}"),
    }

    // The positive control: a block that touches the first without overlapping it publishes, so what was
    // refused above was the overlap and not any second block.
    publish_claiming(
        &test,
        &other,
        for_them,
        "Their other block",
        Inbound {
            ranges: vec![block_of("+15550150", "+15550159")],
            ..Inbound::default()
        },
    )
    .await
    .expect("an adjacent block is allowed");
    assert_eq!(
        flows::live_for_number(database, "15550150")
            .await
            .expect("lookup")
            .expect("the adjacent block leads somewhere")
            .tenant,
        other
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_database_refuses_an_overlapping_block_even_when_nothing_checked_first() {
    // The publish path looks for an overlap before it writes, so it can name the other flow. That check
    // reads the table and the insert follows it, so two publishes racing could both pass it. This is the
    // constraint that holds then, and the reason the resolution query may order blocks without having to
    // separate two that match.
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let held = publish_claiming(
        &test,
        &tenant,
        by,
        "Sales block",
        Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the block");

    let connection = database.get().await.expect("connection");
    let inserted = connection
        .execute(
            "INSERT INTO flow_number_ranges (tenant_id, flow_id, span)
             VALUES ($1::text::uuid, $2::text::uuid, int8range(15550145, 15550160, '[)'))",
            &[&tenant.as_str(), &held.as_str()],
        )
        .await;
    let error = inserted.expect_err("the exclusion constraint refuses an overlapping block");
    assert_eq!(error.code().map(SqlState::code), Some("23P01"), "{error}");

    // A block written the wrong way round, or over an end nothing bounds, is refused too: the resolution
    // query reads both ends of every stored block and a half-written one would read as NULL.
    for span in [
        "int8range(15550160, 15550150, '[)')",
        "int8range(15550150, NULL, '[)')",
        "int8range(NULL, 15550160, '[)')",
        // Shorter than any number a block may span, so it could otherwise claim extensions.
        "int8range(200, 299, '[)')",
        // Longer than E.164 allows.
        "int8range(1000000000000000, 1000000000000009, '[)')",
    ] {
        let refused = connection
            .execute(
                &format!(
                    "INSERT INTO flow_number_ranges (tenant_id, flow_id, span)
                     VALUES ($1::text::uuid, $2::text::uuid, {span})"
                ),
                &[&tenant.as_str(), &held.as_str()],
            )
            .await;
        assert!(refused.is_err(), "{span} was stored");
    }

    // Why the constraint says nothing about which ends are inclusive: int8range is discrete, so Postgres
    // canonicalises every bound to [) before a check or a comparison sees it. A block written with an
    // inclusive upper bound is stored as the half-open span one higher, and the lookup reads it the same
    // way — worth pinning, because a constraint on lower_inc/upper_inc would look like a protection and
    // could never fail.
    let canonical: String = connection
        .query_one("SELECT int8range(15550150, 15550159, '(]')::text", &[])
        .await
        .expect("query")
        .get(0);
    assert_eq!(canonical, "[15550151,15550160)");
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn every_other_number_of_an_organisation_reaches_its_catch_all_flow_and_nothing_claimed_does()
{
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let for_them = Actor::Operator(&operator);

    let named = publish_claiming(
        &test,
        &tenant,
        by,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the named number");
    let block = publish_claiming(
        &test,
        &tenant,
        by,
        "Sales block",
        Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the block");

    // Before a catch-all exists, a number of the organisation that nothing claims leads nowhere: the
    // control for everything below.
    assert!(
        flows::live_for_number(database, "15550199")
            .await
            .expect("lookup")
            .is_none()
    );
    assert!(
        flows::live_catch_all(database, &tenant)
            .await
            .expect("lookup")
            .is_none()
    );

    let catch_all = publish_claiming(
        &test,
        &tenant,
        by,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await
    .expect("publish the catch-all");
    assert_eq!(
        flows::live_catch_all(database, &tenant)
            .await
            .expect("lookup")
            .expect("the organisation has a catch-all")
            .flow_id,
        catch_all
    );

    // It is the least specific claim there is: the named number and the block still win, and they are
    // resolved without the organisation being known at all, which is what keeps the catch-all last.
    assert_eq!(
        flows::live_for_number(database, "15550100")
            .await
            .expect("lookup")
            .expect("the named number still leads to its own flow")
            .flow_id,
        named
    );
    assert_eq!(
        flows::live_for_number(database, "15550143")
            .await
            .expect("lookup")
            .expect("the block still leads to its own flow")
            .flow_id,
        block
    );

    // And it is the organisation's own: another organisation's unclaimed number is not swallowed by it.
    assert!(
        flows::live_catch_all(database, &other)
            .await
            .expect("lookup")
            .is_none()
    );

    // One per organisation, and the second is refused by name.
    let refused = publish_claiming(
        &test,
        &tenant,
        by,
        "Everything else again",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await
    .expect_err("a second catch-all is refused");
    match &refused {
        siphon_pbx_core::Error::Conflict(message) => assert!(
            message.contains("every other number") && message.contains("Everything else"),
            "{message}"
        ),
        other => panic!("{other:?}"),
    }
    // But the other organisation may have one of its own, so what was refused was the second for one
    // organisation rather than the second on the system.
    publish_claiming(
        &test,
        &other,
        for_them,
        "Their everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await
    .expect("another organisation's catch-all is allowed");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_flow_lists_the_blocks_and_the_catch_all_it_claims_and_gives_them_up_when_it_stops() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");

    let id = publish_claiming(
        &test,
        &tenant,
        by,
        "Everything",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ranges: vec![block_of("+15550140", "+15550149")],
            catch_all: true,
        },
    )
    .await
    .expect("publish");
    let listed = flows::list(database, &tenant).await.expect("list");
    let summary = listed.first().expect("the flow is listed");
    assert_eq!(summary.numbers, vec!["+15550100".to_owned()]);
    assert_eq!(
        summary.ranges,
        vec![flows::RangeClaim {
            from: "15550140".to_owned(),
            to: "15550149".to_owned(),
        }]
    );
    assert!(summary.catch_all);
    // And the version history says the same, read from the document that version was published from
    // rather than from the claim tables, which only ever hold what the live version claims.
    let versions = flows::versions(database, &tenant, &id)
        .await
        .expect("versions");
    let first = versions.first().expect("one published version");
    assert_eq!(first.numbers, vec!["+15550100".to_owned()]);
    assert_eq!(
        first.ranges,
        vec![flows::RangeClaim {
            from: "15550140".to_owned(),
            to: "15550149".to_owned(),
        }]
    );
    assert!(first.catch_all);

    // Publishing a version that claims less gives the rest up, so another flow can take it: a claim
    // belongs to the live version, not to the flow.
    flows::save_draft(
        database,
        &tenant,
        &id,
        2,
        &claiming_flow(
            "Everything",
            Inbound {
                numbers: vec!["+15550100".to_owned()],
                ..Inbound::default()
            },
        ),
    )
    .await
    .expect("save");
    assert!(matches!(
        flows::publish(database, by, &tenant, &id, 3, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { version: 2, .. }
    ));
    let listed = flows::list(database, &tenant).await.expect("list");
    let summary = listed.first().expect("the flow is listed");
    assert_eq!(summary.ranges, vec![]);
    assert!(!summary.catch_all);
    // The version that DID claim them still says so: history is not rewritten by what is live now, which
    // is what makes rolling back to it mean something.
    let versions = flows::versions(database, &tenant, &id)
        .await
        .expect("versions");
    let earlier = versions
        .iter()
        .find(|version| version.version == 1)
        .expect("the first version");
    assert_eq!(earlier.ranges.len(), 1);
    assert!(earlier.catch_all);
    assert!(
        flows::live_for_number(database, "15550143")
            .await
            .expect("lookup")
            .is_none(),
        "the block it gave up leads nowhere"
    );
    assert!(
        flows::live_catch_all(database, &tenant)
            .await
            .expect("lookup")
            .is_none()
    );

    // And the same block is free for another flow now.
    publish_claiming(
        &test,
        &tenant,
        by,
        "Sales block",
        Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        },
    )
    .await
    .expect("the released block can be claimed again");
    test.finish().await.expect("cleanup");
}

/// A code is stored, read back by what a phone dialled, changed and given up.
#[tokio::test]
async fn a_feature_code_is_claimed_read_back_by_what_was_dialled_and_given_up() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");

    let claimed = feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Night service on".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: None,
        },
    )
    .await
    .expect("the code is claimed");
    assert_eq!(claimed.code, "*72");
    assert_eq!(
        claimed.action,
        FeatureAction::SetToggle {
            toggle: night.id.clone(),
            state: ToggleSetting::On,
        }
    );

    // Read back by the string a phone dialled, which is the only way the resolver ever asks.
    let found = feature_codes::lookup(database, &tenant, "*72")
        .await
        .expect("lookup")
        .expect("the code is found");
    assert_eq!(found, claimed);

    // Anything not shaped like a code answers nothing, which is also what keeps this off the path of
    // every ordinary call.
    for dialled in ["201", "+15550100", "", "*"] {
        assert!(
            feature_codes::lookup(database, &tenant, dialled)
                .await
                .expect("lookup")
                .is_none(),
            "{dialled} must not resolve to a feature code"
        );
    }

    // Changed in place: same code, different action.
    let changed = feature_codes::update(
        database,
        by,
        &tenant,
        "*72",
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Night service".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::Flip,
            },
            confirmation: None,
        },
    )
    .await
    .expect("the code is changed");
    assert_eq!(
        changed.action,
        FeatureAction::SetToggle {
            toggle: night.id.clone(),
            state: ToggleSetting::Flip,
        }
    );

    // The code itself is its identity, so a body naming a different one is refused rather than
    // quietly claiming it.
    let error = feature_codes::update(
        database,
        by,
        &tenant,
        "*72",
        &FeatureCodeSettings {
            code: "*73".to_owned(),
            name: "Night service".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: None,
        },
    )
    .await
    .expect_err("a code cannot be renamed");
    assert!(matches!(error, Error::Invalid(_)), "{error:?}");

    feature_codes::delete(database, by, &tenant, "*72")
        .await
        .expect("given up");
    assert!(
        feature_codes::lookup(database, &tenant, "*72")
            .await
            .expect("lookup")
            .is_none()
    );
    assert_eq!(
        feature_codes::list(database, &tenant).await.expect("list"),
        vec![]
    );
    test.finish().await.expect("cleanup");
}

/// **The whole reason a feature code is not a flow number: every organisation gets its own `*72`.**
///
/// `flow_numbers` is keyed on the number alone across the system, so a code stored that way could
/// belong to exactly one organisation on the deployment. This is the property that replaces it, and it
/// is asserted in both directions: both organisations hold the same code, and each one's lookup finds
/// its own and never the other's.
#[tokio::test]
async fn two_organisations_hold_the_same_feature_code_and_each_reaches_only_its_own() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let by_other = Actor::Operator(&operator);

    let mine = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");
    let theirs = toggles::create(
        database,
        by_other,
        &other,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("their toggle");

    for (organisation, actor, toggle) in [(&tenant, by, &mine), (&other, by_other, &theirs)] {
        feature_codes::create(
            database,
            actor,
            organisation,
            &FeatureCodeSettings {
                code: "*72".to_owned(),
                name: "Night service on".to_owned(),
                action: FeatureAction::SetToggle {
                    toggle: toggle.id.clone(),
                    state: ToggleSetting::On,
                },
                confirmation: None,
            },
        )
        .await
        .expect("both organisations may hold the same code");
    }

    // Each one's own, and never the other's. Keyed on the toggle rather than on the code, because the
    // code is the same string in both and so says nothing about which row was found.
    let found_mine = feature_codes::lookup(database, &tenant, "*72")
        .await
        .expect("lookup")
        .expect("my code");
    let found_theirs = feature_codes::lookup(database, &other, "*72")
        .await
        .expect("lookup")
        .expect("their code");
    assert_eq!(
        found_mine.action,
        FeatureAction::SetToggle {
            toggle: mine.id.clone(),
            state: ToggleSetting::On,
        }
    );
    assert_eq!(
        found_theirs.action,
        FeatureAction::SetToggle {
            toggle: theirs.id.clone(),
            state: ToggleSetting::On,
        },
        "an organisation's code must flip its own override and never another's"
    );
    test.finish().await.expect("cleanup");
}

/// A code may not name another organisation's override, which is the cross-organisation reach this
/// feature must not have: dialling `*72` on one desk must not be able to close somebody else's office.
/// **A pickup code carries its target in the digits dialled after it**, which is what lets one row
/// serve every extension of the organisation.
///
/// `*8` takes whatever is ringing and `*8201` takes 201's call, and both are the same stored row. The
/// control that makes this about the argument rather than about the code is the exact match beside it:
/// the same lookup for `*8` finds the same row with no argument at all.
#[tokio::test]
async fn a_pickup_code_reaches_the_extension_dialled_after_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*8".to_owned(),
            name: "Pick up".to_owned(),
            action: FeatureAction::PickUp,
            confirmation: None,
        },
    )
    .await
    .expect("the code is claimed");

    let group = feature_codes::lookup_dialled(database, &tenant, "*8")
        .await
        .expect("lookup")
        .expect("the code dialled as it stands");
    assert_eq!(group.code.action, FeatureAction::PickUp);
    assert_eq!(group.argument, None, "nothing was dialled after the code");

    let directed = feature_codes::lookup_dialled(database, &tenant, "*8201")
        .await
        .expect("lookup")
        .expect("the code with an extension after it");
    assert_eq!(directed.code.code, "*8", "the row found is the stored code");
    assert_eq!(directed.argument.as_deref(), Some("201"));

    // The remainder has to be a number an extension could have. Without that, `*8` would answer for
    // anything at all that starts with it.
    for dialled in ["*80", "*81234567", "*8*9"] {
        let found = feature_codes::lookup_dialled(database, &tenant, dialled)
            .await
            .expect("lookup");
        let argument = found.and_then(|dialled| dialled.argument);
        assert!(
            argument.is_none(),
            "{dialled} must not resolve to an extension: {argument:?}"
        );
    }
    test.finish().await.expect("cleanup");
}

/// **A code whose action takes no argument is never prefix-matched**, which is the whole of what makes
/// the matching safe: `*721` must not find `*72` and put the office into night service.
///
/// The pair is the test. The same dialled shape — a stored code plus digits — resolves for a pickup
/// code and not for a toggle code, so this measures `FeatureAction::takes_an_argument` rather than a
/// lookup that happens to refuse everything.
#[tokio::test]
async fn a_mis_keyed_digit_after_a_toggle_code_reaches_nothing() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");

    for settings in [
        FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Night service on".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: None,
        },
        FeatureCodeSettings {
            code: "*8".to_owned(),
            name: "Pick up".to_owned(),
            action: FeatureAction::PickUp,
            confirmation: None,
        },
    ] {
        feature_codes::create(database, by, &tenant, &settings)
            .await
            .expect("the code is claimed");
    }

    assert!(
        feature_codes::lookup_dialled(database, &tenant, "*721")
            .await
            .expect("lookup")
            .is_none(),
        "a digit keyed after a toggle code must reach nothing at all, never the toggle"
    );
    assert_eq!(
        feature_codes::lookup_dialled(database, &tenant, "*81")
            .await
            .expect("lookup")
            .and_then(|dialled| dialled.argument),
        None,
        "one digit is not an extension number, so it names nobody"
    );
    // And the control: the same shape with digits that *are* an extension number does resolve, so the
    // refusals above are about the action and the remainder, not about prefix matching being broken.
    assert_eq!(
        feature_codes::lookup_dialled(database, &tenant, "*812")
            .await
            .expect("lookup")
            .and_then(|dialled| dialled.argument)
            .as_deref(),
        Some("12"),
        "two digits after a pickup code name an extension, so the prefix match does work"
    );

    // An exact code wins over a prefix of it, so an organisation may still claim `*8201` for something
    // of its own.
    feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*8201".to_owned(),
            name: "Night service off".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::Off,
            },
            confirmation: None,
        },
    )
    .await
    .expect("the longer code is claimed");
    let exact = feature_codes::lookup_dialled(database, &tenant, "*8201")
        .await
        .expect("lookup")
        .expect("the exact code");
    assert_eq!(exact.code.code, "*8201", "an exact code beats a prefix");
    assert_eq!(exact.argument, None);
    test.finish().await.expect("cleanup");
}

/// A pickup code cannot announce anything, refused by the API's own check and by the database behind
/// it — and the control beside it is a toggle code, which may.
#[tokio::test]
async fn a_pickup_code_cannot_carry_a_confirmation_prompt() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let prompt = prompts::create(database, by, &tenant, "Closed", &wav(1200))
        .await
        .expect("prompt");
    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");

    let error = feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*8".to_owned(),
            name: "Pick up".to_owned(),
            action: FeatureAction::PickUp,
            confirmation: Some(prompt.id.clone()),
        },
    )
    .await
    .expect_err("a pickup cannot announce anything");
    assert!(matches!(error, Error::Invalid(_)), "{error:?}");

    // The control: the same prompt on a code that does something and hangs up is accepted, so the
    // refusal above is about the pickup and not about the prompt.
    feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Night service on".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: Some(prompt.id.clone()),
        },
    )
    .await
    .expect("a toggle code may announce what it did");

    // And the database holds the same rule, so a direct insert cannot store one either. Checked
    // against the live constraint rather than asserted in a comment.
    let connection = database.get().await.expect("connection");
    let refused = connection
        .execute(
            "INSERT INTO feature_codes (tenant_id, code, name, action, confirmation)
             VALUES ($1::text::uuid, '#8', 'Grab', 'pick_up', $2::text::uuid)",
            &[&tenant.as_str(), &prompt.id.as_str()],
        )
        .await;
    assert!(
        refused.is_err(),
        "the database must refuse a pickup code with a confirmation"
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_feature_code_cannot_name_another_organisations_override() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let theirs = toggles::create(
        database,
        Actor::Operator(&operator),
        &other,
        &ToggleSettings {
            name: "Their night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("their toggle");

    let error = feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Close their office".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: theirs.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: None,
        },
    )
    .await
    .expect_err("another organisation's override may not be named");
    assert!(matches!(error, Error::NotFound("toggle")), "{error:?}");

    // The control, in the same test: the identical call with an override of **our own** succeeds.
    // Without it this would pass just as well against a `create` that refused every override there is,
    // which is the placebo shape this project keeps finding.
    let mine = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "My night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("my toggle");
    feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Close my office".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: mine.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: None,
        },
    )
    .await
    .expect("my own override may be named");
    test.finish().await.expect("cleanup");
}

/// Deleting an override a code flips is refused, naming the code. The same rule as a flow still using
/// one, for the other kind of user — and the reason the reference is `ON DELETE RESTRICT` rather than
/// cascading, which would have taken the code with it in silence.
#[tokio::test]
async fn an_override_a_feature_code_flips_cannot_be_deleted_until_the_code_is_given_up() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");

    // The control first: with no code on it, the override deletes. So the refusal below is the code's
    // doing and not something about this override.
    toggles::delete(database, by, &tenant, &night.id)
        .await
        .expect("an override nothing uses deletes");

    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");
    feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Night service on".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: None,
        },
    )
    .await
    .expect("the code is claimed");

    let error = toggles::delete(database, by, &tenant, &night.id)
        .await
        .expect_err("the override is still flipped by a code");
    match &error {
        Error::Conflict(message) => assert!(
            message.contains("*72"),
            "the refusal must name the code: {message}"
        ),
        other => panic!("expected a conflict naming the code, got {other:?}"),
    }

    // Give the code up and the override deletes, so the refusal is a gate rather than a wall.
    feature_codes::delete(database, by, &tenant, "*72")
        .await
        .expect("given up");
    toggles::delete(database, by, &tenant, &night.id)
        .await
        .expect("the override deletes once no code flips it");
    test.finish().await.expect("cleanup");
}

/// **A feature code can never be an extension, a flow's number, or inside a block of numbers.**
///
/// The precedence rule for feature codes, and the reason there is no precedence rule: a code cannot
/// match the same dialled string as anything else, so nothing has to be ordered against anything. It is
/// the same move migration 0034 made by putting a number block's floor above the longest extension, and
/// it lives here for the same reason that test does — this is the crate that can see both sides. The
/// feature-code rule is `siphon-pbx-core`'s and two of the three it is held against are the flow
/// crate's, and neither crate can see the other's.
///
/// Both directions are asserted, because one alone proves nothing useful:
///
///   * nothing that passes `feature_codes::check_code` may pass any of the three number checks, or a
///     code could swallow a dialled extension before it ever rang;
///   * nothing those three accept may pass `check_code`, or claiming a code could quietly take a
///     number out of service.
///
/// The flow side goes through the **validator** rather than a constant, deliberately. `is_dialable` is
/// private to `siphon-pbx-flow`, and the refusal an author actually meets is the validator's, so
/// driving a real `Inbound` block through `validate` tests the path rather than a value that happens to
/// agree with it.
#[tokio::test]
async fn a_feature_code_can_never_be_a_number() {
    use siphon_pbx_flow::model::{Block, Edge, Flow, Inbound, Node, NumericNumber, Position, port};
    use siphon_pbx_flow::validate::IssueCode;

    /// Whether a flow may claim `number` as an inbound number, asked the way an author asks it.
    fn a_flow_may_claim(number: &str) -> bool {
        let flow = Flow {
            name: "Claim".to_owned(),
            nodes: vec![
                Node {
                    id: siphon_pbx_flow::ids::NodeId::from("in"),
                    position: Position::default(),
                    label: None,
                    block: Block::Inbound(Inbound {
                        numbers: vec![number.to_owned()],
                        ..Inbound::default()
                    }),
                },
                Node {
                    id: siphon_pbx_flow::ids::NodeId::from("bye"),
                    position: Position::default(),
                    label: None,
                    block: Block::HangUp,
                },
            ],
            edges: vec![Edge {
                from: siphon_pbx_flow::ids::NodeId::from("in"),
                port: siphon_pbx_flow::ids::PortId::from(port::NEXT),
                to: siphon_pbx_flow::ids::NodeId::from("bye"),
            }],
        };
        let validation = siphon_pbx_flow::validate::validate(
            &flow,
            &siphon_pbx_flow::directory::StaticDirectory::new(),
        );
        validation.with_code(IssueCode::InvalidNumber).count() == 0
    }

    // The control, first: the helper really does admit an ordinary DID. Without this the three
    // assertions below would pass just as well against a helper that refused everything, which is the
    // placebo shape this project keeps finding.
    assert!(
        a_flow_may_claim("+15550100"),
        "the claim helper must admit an ordinary number, or it proves nothing about the refusals"
    );

    for code in ["*72", "#72", "*8", "##", "*123456", "*123456789012345"] {
        assert!(
            feature_codes::check_code(code).is_ok(),
            "{code} should be a feature code"
        );
        assert!(
            extensions::check_number(code).is_err(),
            "{code} must not also be an extension number"
        );
        assert!(
            NumericNumber::parse(code).is_none(),
            "{code} must not also be one end of a block of numbers"
        );
        assert!(
            !a_flow_may_claim(code),
            "{code} must not also be claimable as a flow's number"
        );
    }

    // And the other way. Every shape of number this system routes, none of which may be a code.
    for number in [
        "20", // the shortest extension
        "201",
        "999999",          // the longest extension
        "+15550100",       // a DID in E.164
        "15550100",        // the same one as a carrier delivers it
        "1000000",         // the shortest number a block may hold
        "999999999999999", // the longest
    ] {
        assert!(
            feature_codes::check_code(number).is_err(),
            "{number} must not also be a feature code"
        );
    }
}

#[tokio::test]
async fn a_block_can_never_claim_an_extension() {
    // The floor on a block's digits is what keeps a block from claiming every extension of an
    // organisation and shadowing the internal ring each of them resolves to. It is declared in the flow
    // crate, which cannot see the extension crate's own bound, so the two are held together here.
    assert!(
        *siphon_pbx_flow::model::RANGE_DIGITS.start() > *extensions::NUMBER_DIGITS.end(),
        "a block's shortest number must be longer than the longest extension"
    );
}

#[tokio::test]
async fn a_finished_call_is_recorded_with_its_path_and_outlives_its_flow() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    let created = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    flows::save_draft(
        database,
        &tenant,
        &id,
        1,
        &ring_flow("Main line", "+15550100", "201"),
    )
    .await
    .expect("save");
    flows::publish(database, by, &tenant, &id, 2, &seen)
        .await
        .expect("publish");

    let started: jiff::Timestamp = "2026-09-16T15:28:00Z".parse().expect("timestamp");
    let ended: jiff::Timestamp = "2026-09-16T15:28:00.250Z".parse().expect("timestamp");
    let outcome = Outcome::FlowError {
        node: Some(NodeId::from("ring")),
        message: "this step could not be carried out: ringing a phone is not available".to_owned(),
    };
    let trace = vec![
        TraceEntry {
            at: started,
            node: Some(NodeId::from("inbound")),
            step: Step::Entered { block: "inbound" },
        },
        TraceEntry {
            at: started,
            node: Some(NodeId::from("ring")),
            step: Step::Entered {
                block: "ring_extension",
            },
        },
        TraceEntry {
            at: ended,
            node: Some(NodeId::from("ring")),
            step: Step::Finished {
                outcome: outcome.clone(),
            },
        },
    ];
    let record = CallRecord {
        tenant: tenant.clone(),
        sip_call_id: "e2e-500-1@example.invalid".to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: None,
        flow_id: Some(id.clone()),
        flow_version: 1,
        started_at: started,
        ended_at: ended,
        final_code: Some(500),
        outcome: outcome.clone(),
        trace: trace.clone(),
        legs: Vec::new(),
    };
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &record,
    )
    .await
    .expect("record");

    let found = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "e2e-500-1@example.invalid",
    )
    .await
    .expect("read");
    assert_eq!(found.len(), 1);
    let call = &found[0];
    assert_eq!(call.sip_call_id, "e2e-500-1@example.invalid");
    assert_eq!(call.dialled_number, "+15550100");
    assert_eq!(call.caller_number, "+15550142");
    assert_eq!(call.caller_name, "Test Caller");
    assert_eq!(call.flow_id.as_ref(), Some(&id));
    assert_eq!(call.flow_version, 1);
    assert_eq!(call.started_at, started);
    assert_eq!(call.ended_at, ended);
    assert_eq!(call.final_code, Some(500));
    assert_eq!(call.outcome, serde_json::to_value(&outcome).unwrap());
    assert_eq!(call.trace, serde_json::to_value(&trace).unwrap());
    assert!(
        calls::by_sip_call_id(
            database,
            &Viewer::Everything(tenant.clone()),
            "someone-else@example.invalid"
        )
        .await
        .expect("read")
        .is_empty()
    );

    // The history stays when the flow goes.
    flows::delete(database, by, &tenant, &id)
        .await
        .expect("delete");
    let kept = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "e2e-500-1@example.invalid",
    )
    .await
    .expect("read");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].flow_id, None);
    assert_eq!(kept[0].flow_version, 1);

    // A record that ends before it started is refused rather than stored.
    let backwards = CallRecord {
        started_at: ended,
        ended_at: started,
        ..record
    };
    assert!(
        calls::record(
            database,
            &siphon_pbx_core::instances::NodeId::default(),
            &backwards
        )
        .await
        .is_err()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn every_leg_a_call_placed_is_stored_with_it_and_read_back_in_ring_order() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let started: jiff::Timestamp = "2026-09-28T09:00:00Z".parse().expect("timestamp");
    let rang: jiff::Timestamp = "2026-09-28T09:00:01Z".parse().expect("timestamp");
    let ended: jiff::Timestamp = "2026-09-28T09:00:09Z".parse().expect("timestamp");
    let leg = |number: &str, outcome: Option<calls::LegOutcome>, code: u16| calls::LegRecord {
        leg_id: format!("leg-{number}"),
        sip_call_id: format!("b2b-{number}@example.invalid"),
        target: format!("sip:{number}@192.0.2.10:5060"),
        aor: Some(format!("sip:{number}@office.test")),
        extension_number: Some(number.to_owned()),
        started_at: rang,
        ended: outcome.map(|outcome| calls::LegEnd {
            outcome,
            code: Some(code),
            reason: Some("Request Terminated".to_owned()),
            at: ended,
        }),
    };
    let record = CallRecord {
        tenant: tenant.clone(),
        sip_call_id: "legs-1@example.invalid".to_owned(),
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
            by: siphon_pbx_flow::ids::ExtensionId::from("202"),
        },
        trace: Vec::new(),
        legs: vec![
            leg("201", Some(calls::LegOutcome::Cancelled), 487),
            leg("202", Some(calls::LegOutcome::Answered), 200),
            // A branch the control plane never reported an outcome for: it must read as still ringing
            // rather than borrow an outcome from the call.
            leg("203", None, 0),
        ],
    };
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &record,
    )
    .await
    .expect("record");

    let found = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "legs-1@example.invalid",
    )
    .await
    .expect("read");
    let [call] = found.as_slice() else {
        panic!("expected one call, got {found:?}");
    };
    assert_eq!(
        call.legs
            .iter()
            .map(|leg| (
                leg.sip_call_id.as_str(),
                leg.extension_number.as_deref(),
                leg.outcome.as_str(),
                leg.code,
                leg.ended_at.is_some()
            ))
            .collect::<Vec<_>>(),
        vec![
            (
                "b2b-201@example.invalid",
                Some("201"),
                "cancelled",
                Some(487),
                true
            ),
            (
                "b2b-202@example.invalid",
                Some("202"),
                "answered",
                Some(200),
                true
            ),
            (
                "b2b-203@example.invalid",
                Some("203"),
                "ringing",
                None,
                false
            ),
        ],
        "the legs read back in the order they were placed, each with its own outcome"
    );
    assert_eq!(call.legs[0].aor.as_deref(), Some("sip:201@office.test"));
    assert_eq!(call.legs[0].target, "sip:201@192.0.2.10:5060");

    // The call log lists them too, so the console does not need a second request per call.
    let listed = calls::list(
        database,
        &Viewer::Everything(tenant.clone()),
        started - jiff::SignedDuration::from_hours(1),
        10,
    )
    .await
    .expect("list");
    let [listed] = listed.as_slice() else {
        panic!("expected one call, got {listed:?}");
    };
    assert_eq!(listed.legs.len(), 3);

    // A leg is part of its call and goes with it. Nothing else can reach these rows, so a deleted call
    // must not leave them behind.
    let connection = database.get().await.expect("connection");
    connection
        .execute(
            "DELETE FROM calls WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("delete");
    let left: i64 = connection
        .query_one("SELECT count(*) FROM call_legs", &[])
        .await
        .expect("count")
        .get(0);
    assert_eq!(left, 0, "the call's legs outlived the call");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_leg_that_cannot_be_stored_takes_its_whole_call_with_it() {
    // The legs are written in the call's own transaction, so a leg the database refuses must not leave a
    // call recorded as if it rang nobody. The refusal is a response code outside SIP's range, which the
    // column's own CHECK would also refuse.
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let at: jiff::Timestamp = "2026-09-28T09:00:00Z".parse().expect("timestamp");
    let record = CallRecord {
        tenant: tenant.clone(),
        sip_call_id: "legs-bad@example.invalid".to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: None,
        flow_id: None,
        flow_version: 0,
        started_at: at,
        ended_at: at,
        final_code: Some(200),
        outcome: Outcome::HungUp {
            node: NodeId::from("bye"),
        },
        trace: Vec::new(),
        legs: vec![calls::LegRecord {
            leg_id: "leg-201".to_owned(),
            sip_call_id: "b2b-201@example.invalid".to_owned(),
            target: "sip:201@192.0.2.10:5060".to_owned(),
            aor: None,
            extension_number: None,
            started_at: at,
            ended: Some(calls::LegEnd {
                outcome: calls::LegOutcome::Rejected,
                code: Some(999),
                reason: None,
                at,
            }),
        }],
    };
    assert!(
        calls::record(
            database,
            &siphon_pbx_core::instances::NodeId::default(),
            &record
        )
        .await
        .is_err()
    );
    assert!(
        calls::by_sip_call_id(
            database,
            &Viewer::Everything(tenant.clone()),
            "legs-bad@example.invalid"
        )
        .await
        .expect("read")
        .is_empty(),
        "the call was recorded although one of its legs could not be"
    );
    // The positive control: the same call with a response code in range is stored, legs and all, so the
    // refusal above is the code and not something else about this call.
    let good = CallRecord {
        legs: vec![calls::LegRecord {
            ended: Some(calls::LegEnd {
                outcome: calls::LegOutcome::Rejected,
                code: Some(486),
                reason: None,
                at,
            }),
            ..record.legs[0].clone()
        }],
        ..record
    };
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &good,
    )
    .await
    .expect("record");
    assert_eq!(
        calls::by_sip_call_id(
            database,
            &Viewer::Everything(tenant.clone()),
            "legs-bad@example.invalid"
        )
        .await
        .expect("read")[0]
            .legs
            .len(),
        1
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn calls_are_listed_newest_first_for_their_own_organisation_under_their_flows_current_name() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let flow = flows::create(database, by, &tenant, "Main line", FlowDirection::Inbound)
        .await
        .expect("flow")
        .summary
        .id;
    let issuer = the_operator(&test).await;
    let other = tenants::create(database, &issuer, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("organisation");
    let other_flow = flows::create(
        database,
        Actor::Operator(&issuer),
        &other,
        "Other line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;

    let at = |text: &str| -> jiff::Timestamp { text.parse().expect("timestamp") };
    let call = |tenant: &TenantId, flow_id: &FlowId, sip_call_id: &str, started_at: &str| {
        let started_at = at(started_at);
        CallRecord {
            tenant: tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: Some(flow_id.clone()),
            flow_version: 1,
            started_at,
            ended_at: started_at,
            final_code: Some(480),
            outcome: Outcome::HungUp {
                node: NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        }
    };
    // Written out of order, so the order read back is the list's own.
    for record in [
        call(
            &tenant,
            &flow,
            "noon@example.invalid",
            "2026-09-16T12:00:00Z",
        ),
        call(
            &tenant,
            &flow,
            "morning@example.invalid",
            "2026-09-16T09:00:00Z",
        ),
        call(
            &other,
            &other_flow,
            "other@example.invalid",
            "2026-09-16T14:00:00Z",
        ),
        call(
            &tenant,
            &flow,
            "afternoon@example.invalid",
            "2026-09-16T15:28:00Z",
        ),
    ] {
        calls::record(
            database,
            &siphon_pbx_core::instances::NodeId::default(),
            &record,
        )
        .await
        .expect("record");
    }

    let listed = |found: &[calls::Call]| -> Vec<String> {
        found.iter().map(|call| call.sip_call_id.clone()).collect()
    };
    let early = at("2026-09-16T08:00:00Z");
    let all = calls::list(database, &Viewer::Everything(tenant.clone()), early, 10)
        .await
        .expect("list");
    assert_eq!(
        listed(&all),
        [
            "afternoon@example.invalid",
            "noon@example.invalid",
            "morning@example.invalid"
        ]
    );
    assert!(all.iter().all(|call| call.flow_id.as_ref() == Some(&flow)
        && call.flow_name.as_deref() == Some("Main line")));
    let by_call_id = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "noon@example.invalid",
    )
    .await
    .expect("read");
    assert_eq!(by_call_id[0].flow_name.as_deref(), Some("Main line"));

    // Only calls that started at or after `since`, and no more than the limit, newest kept.
    assert_eq!(
        listed(
            &calls::list(
                database,
                &Viewer::Everything(tenant.clone()),
                at("2026-09-16T12:00:00Z"),
                10
            )
            .await
            .expect("list")
        ),
        ["afternoon@example.invalid", "noon@example.invalid"]
    );
    assert_eq!(
        listed(
            &calls::list(database, &Viewer::Everything(tenant.clone()), early, 1)
                .await
                .expect("list")
        ),
        ["afternoon@example.invalid"]
    );
    // Each organisation lists its own calls only.
    assert_eq!(
        listed(
            &calls::list(database, &Viewer::Everything(other.clone()), early, 10)
                .await
                .expect("list")
        ),
        ["other@example.invalid"]
    );

    // The name is the flow's name now, not the one it had when the call came in.
    flows::save_draft(
        database,
        &tenant,
        &flow,
        1,
        &ring_flow("Front desk", "+15550100", "201"),
    )
    .await
    .expect("rename");
    assert!(
        calls::list(database, &Viewer::Everything(tenant.clone()), early, 10)
            .await
            .expect("list")
            .iter()
            .all(|call| call.flow_name.as_deref() == Some("Front desk"))
    );

    // A deleted flow names nothing, and its calls stay listed.
    flows::delete(database, by, &tenant, &flow)
        .await
        .expect("delete");
    let kept = calls::list(database, &Viewer::Everything(tenant.clone()), early, 10)
        .await
        .expect("list");
    assert_eq!(kept.len(), 3);
    assert!(
        kept.iter()
            .all(|call| call.flow_id.is_none() && call.flow_name.is_none())
    );
    test.finish().await.expect("cleanup");
}

/// Whether a statement was refused because a row it names belongs to another organisation.
fn refused_as_foreign(result: Result<u64, tokio_postgres::Error>) -> bool {
    result.err().and_then(|error| error.code().cloned()) == Some(SqlState::FOREIGN_KEY_VIOLATION)
}

#[tokio::test]
async fn references_between_rows_never_cross_organisations() {
    let (test, tenant, user) = set_up().await;
    let connection = test.database.get().await.expect("connection");
    let other: String = connection
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ('Other Office', 'Europe/Amsterdam')
             RETURNING id::text",
            &[],
        )
        .await
        .expect("second organisation")
        .get(0);
    let new_flow = "INSERT INTO flows (tenant_id, draft)
                    VALUES ($1::text::uuid, jsonb_build_object('name', $2::text)) RETURNING id::text";
    let flow: String = connection
        .query_one(new_flow, &[&tenant.as_str(), &"Main line"])
        .await
        .expect("flow")
        .get(0);
    let other_flow: String = connection
        .query_one(new_flow, &[&other.as_str(), &"Main line"])
        .await
        .expect("the other organisation's flow")
        .get(0);
    let prompt: String = connection
        .query_one(
            "INSERT INTO prompts (tenant_id, name, duration_ms, sample_rate, channels, audio)
             VALUES ($1::text::uuid, 'Greeting', 1000, 8000, 1, decode('00', 'hex')) RETURNING id::text",
            &[&tenant.as_str()],
        )
        .await
        .expect("prompt")
        .get(0);

    let number = "INSERT INTO flow_numbers (number, tenant_id, flow_id)
                  VALUES ($1, $2::text::uuid, $3::text::uuid)";
    let mailbox = "INSERT INTO mailboxes (tenant_id, name, greeting_prompt_id)
                   VALUES ($1::text::uuid, 'Sales', $2::text::uuid)";
    let version = "INSERT INTO flow_versions (flow_id, tenant_id, version, document, published_by)
                   VALUES ($1::text::uuid, $2::text::uuid, $3, '{}', $4::text::uuid)";
    let session = "INSERT INTO sessions (token_hash, user_id, tenant_id, expires_at)
                   VALUES (decode($1, 'hex'), $2::text::uuid, $3::text::uuid, now() + interval '1 day')";
    let call = "INSERT INTO calls (tenant_id, sip_call_id, dialled_number, caller_number, caller_name,
                                   flow_id, flow_version, started_at, ended_at, final_code, outcome, trace)
                VALUES ($1::text::uuid, $2, '+15550100', '+15550142', 'Test Caller', $3::text::uuid, 1,
                        now(), now(), 480, '{}', '[]')";
    let no_user: Option<&str> = None;

    // Within one organisation every link is accepted.
    connection
        .execute(number, &[&"+15550100", &tenant.as_str(), &flow.as_str()])
        .await
        .expect("its own flow's number");
    connection
        .execute(mailbox, &[&tenant.as_str(), &prompt.as_str()])
        .await
        .expect("a mailbox greeted by its own prompt");
    connection
        .execute(
            version,
            &[&flow.as_str(), &tenant.as_str(), &1, &user.as_str()],
        )
        .await
        .expect("its own flow's version, published by its own administrator");
    connection
        .execute(session, &[&"01", &user.as_str(), &tenant.as_str()])
        .await
        .expect("its own administrator's session");
    connection
        .execute(
            call,
            &[&tenant.as_str(), &"same@example.invalid", &flow.as_str()],
        )
        .await
        .expect("a call through its own flow");

    // Across organisations every one of them is refused.
    assert!(refused_as_foreign(
        connection
            .execute(number, &[&"+15550101", &other.as_str(), &flow.as_str()])
            .await
    ));
    assert!(refused_as_foreign(
        connection
            .execute(mailbox, &[&other.as_str(), &prompt.as_str()])
            .await
    ));
    assert!(refused_as_foreign(
        connection
            .execute(version, &[&flow.as_str(), &other.as_str(), &2, &no_user])
            .await
    ));
    assert!(refused_as_foreign(
        connection
            .execute(
                version,
                &[&other_flow.as_str(), &other.as_str(), &1, &user.as_str()]
            )
            .await
    ));
    assert!(refused_as_foreign(
        connection
            .execute(session, &[&"02", &user.as_str(), &other.as_str()])
            .await
    ));
    assert!(refused_as_foreign(
        connection
            .execute(
                call,
                &[&other.as_str(), &"cross@example.invalid", &flow.as_str()]
            )
            .await
    ));

    // Deleting a flow keeps its calls, still in their organisation.
    connection
        .execute(
            "DELETE FROM flows WHERE id = $1::text::uuid",
            &[&flow.as_str()],
        )
        .await
        .expect("delete the flow");
    let kept = connection
        .query_one(
            "SELECT flow_id IS NULL, tenant_id::text FROM calls WHERE sip_call_id = 'same@example.invalid'",
            &[],
        )
        .await
        .expect("the call is kept");
    assert!(kept.get::<_, bool>(0));
    assert_eq!(kept.get::<_, String>(1), tenant.as_str());

    // Deleting an administrator keeps what they published, still in its organisation.
    let second_flow: String = connection
        .query_one(new_flow, &[&tenant.as_str(), &"Second line"])
        .await
        .expect("second flow")
        .get(0);
    connection
        .execute(
            version,
            &[&second_flow.as_str(), &tenant.as_str(), &1, &user.as_str()],
        )
        .await
        .expect("published by the administrator");
    connection
        .execute(
            "DELETE FROM users WHERE id = $1::text::uuid",
            &[&user.as_str()],
        )
        .await
        .expect("delete the administrator");
    let published = connection
        .query_one(
            "SELECT published_by IS NULL, tenant_id::text FROM flow_versions WHERE flow_id = $1::text::uuid",
            &[&second_flow.as_str()],
        )
        .await
        .expect("the version is kept");
    assert!(published.get::<_, bool>(0));
    assert_eq!(published.get::<_, String>(1), tenant.as_str());

    drop(connection);
    test.finish().await.expect("cleanup");
}

fn operator(name: &str, email: &str, password: &str) -> NewOperator {
    NewOperator {
        name: name.to_owned(),
        email: email.to_owned(),
        password: password.to_owned(),
    }
}

fn amsterdam(name: &str) -> Organisation {
    Organisation {
        name: name.to_owned(),
        time_zone: ZoneName::new("Europe/Amsterdam").unwrap(),
    }
}

/// A dialling plan every organisation is created with. Country code 99 is assigned to no country.
fn a_plan() -> NumberPlan {
    NumberPlan {
        country_code: "99".to_owned(),
        national_prefix: "0".to_owned(),
        international_prefix: "00".to_owned(),
        emergency_numbers: vec!["112".to_owned()],
        premium_prefixes: Vec::new(),
    }
}

#[tokio::test]
async fn the_first_operator_is_created_once_even_when_two_arrive_together() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    assert!(!operators::exist(database).await.expect("exist"));
    assert!(matches!(
        operators::create_first(
            database,
            &operator("Robin Hale", "operator@example.com", "short")
        )
        .await,
        Err(Error::Invalid(_))
    ));

    let first = operator("Robin Hale", "operator@example.com", PASSWORD);
    let second = operator("Sam Carter", "second@example.com", PASSWORD);
    let (one, two) = tokio::join!(
        operators::create_first(database, &first),
        operators::create_first(database, &second)
    );
    assert_eq!(
        [one.is_ok(), two.is_ok()]
            .into_iter()
            .filter(|created| *created)
            .count(),
        1,
        "exactly one of them becomes the first operator"
    );
    let refused = if one.is_err() { one } else { two };
    assert!(matches!(refused, Err(Error::Conflict(_))));
    assert!(operators::exist(database).await.expect("exist"));
    test.finish().await.expect("cleanup");
}

/// The first operator, Robin Hale, as their session names them.
async fn first_operator(database: &siphon_pbx_core::db::Database) -> SessionOperator {
    operators::create_first(
        database,
        &operator("Robin Hale", "operator@example.com", PASSWORD),
    )
    .await
    .expect("first operator");
    signed_in_operator(database, "operator@example.com").await
}

/// The operator with `email`, signed in with [`PASSWORD`], as their session names them.
async fn signed_in_operator(
    database: &siphon_pbx_core::db::Database,
    email: &str,
) -> SessionOperator {
    let session = operators::sign_in(database, email, PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    operators::session_operator(database, &session.token)
        .await
        .expect("session")
        .expect("an operator")
}

/// `by` invites `email`, who joins as `name` with [`PASSWORD`]: the new operator, signed in.
async fn invite_operator(
    database: &siphon_pbx_core::db::Database,
    by: &SessionOperator,
    name: &str,
    email: &str,
) -> SessionOperator {
    let issued = operators::invite(database, by, email)
        .await
        .expect("invite");
    operators::accept_invite(database, &issued.token, &joining(name, PASSWORD))
        .await
        .expect("join");
    signed_in_operator(database, email).await
}

fn joining(name: &str, password: &str) -> operators::JoiningOperator {
    operators::JoiningOperator {
        name: name.to_owned(),
        password: password.to_owned(),
    }
}

#[tokio::test]
async fn an_operator_token_acts_as_its_operator_until_it_is_revoked_expires_or_its_operator_goes() {
    use siphon_pbx_core::operator_tokens::{
        self, NewOperatorToken, Presented, Scope as OperatorScope,
    };
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let robin = first_operator(database).await;
    let sam = invite_operator(database, &robin, "Sam Carter", "sam@example.com").await;
    let new = |name: &str| NewOperatorToken {
        name: name.to_owned(),
        scopes: vec![
            OperatorScope::OrganisationsWrite,
            OperatorScope::OrganisationsRead,
        ],
        expires_in_days: None,
    };

    let issued = operator_tokens::issue(database, &sam, &new("Provisioning"))
        .await
        .expect("issued");
    // Only the hash is kept: the token's text is nowhere in its row.
    let kept: bool = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT strpos(operator_tokens::text, $2) = 0 FROM operator_tokens WHERE id = $1::text::uuid",
            &[&issued.details.id.as_str(), &&issued.token["spbx_op_".len()..]],
        )
        .await
        .expect("row")
        .get(0);
    assert!(kept, "the token's text is stored");
    // A second working token cannot take the name.
    assert!(matches!(
        operator_tokens::issue(database, &robin, &new("Provisioning")).await,
        Err(Error::Conflict(_))
    ));

    // It works, as Sam, with the token named on it, and its use is stamped.
    let Presented::Valid(grant) = operator_tokens::authenticate(database, &issued.token)
        .await
        .expect("authenticate")
    else {
        panic!("the token does not work");
    };
    assert_eq!(grant.operator.operator_id, sam.operator_id);
    assert_eq!(grant.operator.name, "Sam Carter");
    assert_eq!(
        grant
            .operator
            .via_token
            .as_ref()
            .map(|token| token.name.as_str()),
        Some("Provisioning")
    );
    assert!(grant.allows(OperatorScope::OrganisationsWrite));
    assert!(!grant.allows(OperatorScope::VoiceBotWrite));
    let listed = operator_tokens::list(database).await.expect("list");
    assert!(listed[0].last_used_at.is_some(), "{listed:?}");
    assert_eq!(listed[0].created_by, "Sam Carter");

    // A change made with it names the token beside the operator; one made in Sam's session does not.
    let tenant = tenants::create(
        database,
        &grant.operator,
        &amsterdam("Example Branch"),
        &a_plan(),
    )
    .await
    .expect("created");
    // The last thing creating it records is the dialling plan it was created with.
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(entry.action, "organisation.dialling_plan_updated");
    assert_eq!(entry.actor, "Sam Carter");
    assert_eq!(entry.token.as_deref(), Some("Provisioning"));
    tenants::set_external_ref(database, &sam, &tenant, Some("CUST-0001"))
        .await
        .expect("set");
    assert_eq!(
        latest_entry(&test, AuditScope::Tenant(&tenant)).await.token,
        None
    );

    // A token cannot issue or revoke a token, whatever route reached the core.
    assert!(matches!(
        operator_tokens::issue(database, &grant.operator, &new("Minted")).await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        operator_tokens::revoke(database, &grant.operator, &issued.details.id).await,
        Err(Error::Invalid(_))
    ));

    // Something that is no token, or another table's, is unknown.
    for unknown in [
        format!("spbx_op_{}", "0".repeat(64)),
        "spbx_00ff".to_owned(),
        String::new(),
    ] {
        assert_eq!(
            operator_tokens::authenticate(database, &unknown)
                .await
                .expect("authenticate"),
            Presented::Unknown
        );
    }

    // Expired: still known, and known as expired.
    let expiring = operator_tokens::issue(database, &sam, &new("Expiring"))
        .await
        .expect("issued");
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE operator_tokens SET expires_at = now() - interval '1 second' WHERE id = $1::text::uuid",
            &[&expiring.details.id.as_str()],
        )
        .await
        .expect("expire");
    assert!(matches!(
        operator_tokens::authenticate(database, &expiring.token).await.expect("authenticate"),
        Presented::Expired(operator) if operator.operator_id == sam.operator_id
    ));

    // Revoked by another operator: known as revoked, still listed, and its name free again.
    operator_tokens::revoke(database, &robin, &issued.details.id)
        .await
        .expect("revoked");
    assert!(matches!(
        operator_tokens::authenticate(database, &issued.token).await.expect("authenticate"),
        Presented::Revoked(operator) if operator.via_token.is_some()
    ));
    assert!(matches!(
        operator_tokens::revoke(database, &robin, &issued.details.id).await,
        Err(Error::NotFound(_))
    ));
    operator_tokens::issue(database, &sam, &new("Provisioning"))
        .await
        .expect("the name is free once its token is revoked");
    assert!(
        operator_tokens::list(database)
            .await
            .expect("list")
            .iter()
            .any(|token| token.id == issued.details.id && token.revoked_at.is_some())
    );

    // Sam removed: every token that acted as Sam goes with Sam.
    operators::remove(database, &robin, &sam.operator_id)
        .await
        .expect("removed");
    assert_eq!(operator_tokens::list(database).await.expect("list"), vec![]);
    assert_eq!(
        operator_tokens::authenticate(database, &expiring.token)
            .await
            .expect("authenticate"),
        Presented::Unknown
    );
    test.finish().await.expect("cleanup");
}

fn operator_emails(list: &[operators::OperatorRecord]) -> Vec<&str> {
    list.iter()
        .map(|operator| operator.email.as_str())
        .collect()
}

#[tokio::test]
async fn an_operator_invites_another_who_joins_once_with_the_link_and_signs_in() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let robin = first_operator(database).await;

    // An address that already has an operator account is not invited again.
    assert!(matches!(
        operators::invite(database, &robin, " OPERATOR@example.com ").await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        operators::invite(database, &robin, "not an address").await,
        Err(Error::Invalid(_))
    ));

    let issued = operators::invite(database, &robin, " sam@example.com ")
        .await
        .expect("invite");
    assert_eq!(issued.email, "sam@example.com");
    let details = operators::peek_invite(database, &issued.token)
        .await
        .expect("an open invite");
    assert_eq!(details.email, "sam@example.com");
    assert_eq!(details.invited_by, "Robin Hale");
    assert!(matches!(
        operators::peek_invite(database, "not the token").await,
        Err(Error::NotFound(_))
    ));

    // A weak password is refused before the invite is touched, so it still works afterwards.
    assert!(matches!(
        operators::accept_invite(database, &issued.token, &joining("Sam Carter", "short")).await,
        Err(Error::Invalid(_))
    ));
    let sam = operators::accept_invite(database, &issued.token, &joining("Sam Carter", PASSWORD))
        .await
        .expect("join");

    // It worked once: neither reading it nor using it again works now.
    assert!(matches!(
        operators::peek_invite(database, &issued.token).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        operators::accept_invite(database, &issued.token, &joining("Somebody Else", PASSWORD))
            .await,
        Err(Error::NotFound(_))
    ));

    let signed_in = signed_in_operator(database, "sam@example.com").await;
    assert_eq!(signed_in.operator_id, sam);
    assert_eq!(signed_in.name, "Sam Carter");
    let listed = operators::list(database).await.expect("list");
    assert_eq!(
        operator_emails(&listed),
        ["operator@example.com", "sam@example.com"]
    );

    let log = audit::list(database, AuditScope::Everything, None, 10)
        .await
        .expect("audit");
    let entries: Vec<(&str, &str, &str, bool)> = log
        .iter()
        .map(|entry| {
            (
                entry.actor.as_str(),
                entry.action.as_str(),
                entry.subject.as_str(),
                entry.organisation_id.is_none(),
            )
        })
        .collect();
    assert_eq!(
        entries,
        [
            ("Sam Carter", "operator.joined", "sam@example.com", true),
            ("Robin Hale", "operator.invited", "sam@example.com", true),
            (
                "Robin Hale",
                "operator.created",
                "operator@example.com",
                true
            ),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_invite_expires_and_a_newer_one_for_the_address_voids_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let robin = first_operator(database).await;

    let first = operators::invite(database, &robin, "sam@example.com")
        .await
        .expect("invite");
    let second = operators::invite(database, &robin, "SAM@example.com")
        .await
        .expect("invite again");
    // The earlier link is void; the later one is open.
    assert!(matches!(
        operators::peek_invite(database, &first.token).await,
        Err(Error::NotFound(_))
    ));
    operators::peek_invite(database, &second.token)
        .await
        .expect("the later invite is open");

    // The same invite that was open a moment ago is refused once it has expired.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE operator_invites SET created_at = now() - interval '10 days',
                                          expires_at = now() - interval '1 second'",
            &[],
        )
        .await
        .expect("expire the invite");
    assert!(matches!(
        operators::peek_invite(database, &second.token).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        operators::accept_invite(database, &second.token, &joining("Sam Carter", PASSWORD)).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(operators::list(database).await.expect("list").len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_cannot_remove_themselves_and_another_can_remove_them() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let robin = first_operator(database).await;

    // The only operator is the last one, and the only one they could remove is themselves.
    assert!(matches!(
        operators::remove(database, &robin, &robin.operator_id).await,
        Err(Error::Conflict(_))
    ));
    let sam = invite_operator(database, &robin, "Sam Carter", "sam@example.com").await;
    assert!(matches!(
        operators::remove(database, &sam, &sam.operator_id).await,
        Err(Error::Conflict(_))
    ));
    // Somebody else, though, is removed: the invited operator removes the one who invited them.
    operators::remove(database, &sam, &robin.operator_id)
        .await
        .expect("remove the first operator");
    assert_eq!(
        operator_emails(&operators::list(database).await.expect("list")),
        ["sam@example.com"]
    );
    assert!(matches!(
        operators::remove(database, &sam, &robin.operator_id).await,
        Err(Error::NotFound(_))
    ));
    let log = audit::list(database, AuditScope::Everything, None, 1)
        .await
        .expect("audit");
    assert_eq!(log[0].action, "operator.removed");
    assert_eq!(log[0].actor, "Sam Carter");
    assert_eq!(log[0].subject, "operator@example.com");
    assert_eq!(log[0].organisation_id, None);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn two_operators_removing_each_other_at_once_never_leave_none() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let mut survivor = first_operator(database).await;
    // Several rounds, since one race could go either way by luck.
    for round in 0..8 {
        let other = invite_operator(
            database,
            &survivor,
            "Sam Carter",
            &format!("sam{round}@example.com"),
        )
        .await;
        let (one, two) = tokio::join!(
            operators::remove(database, &survivor, &other.operator_id),
            operators::remove(database, &other, &survivor.operator_id)
        );
        assert_eq!(
            [one.is_ok(), two.is_ok()]
                .into_iter()
                .filter(|removed| *removed)
                .count(),
            1,
            "exactly one of the two removals goes through in round {round}"
        );
        let refused = if one.is_err() { &one } else { &two };
        assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
        let left = operators::list(database).await.expect("list");
        assert_eq!(left.len(), 1, "one operator is left after round {round}");
        survivor = signed_in_operator(database, &left[0].email).await;
    }
    test.finish().await.expect("cleanup");
}

/// How many rows of `table` belong to the operator `id`.
async fn operator_rows(
    database: &siphon_pbx_core::db::Database,
    table: &str,
    id: &siphon_pbx_core::OperatorId,
) -> i64 {
    database
        .get()
        .await
        .expect("connection")
        .query_one(
            &format!("SELECT count(*) FROM {table} WHERE operator_id = $1::text::uuid"),
            &[&id.as_str()],
        )
        .await
        .expect("count")
        .get(0)
}

#[tokio::test]
async fn removing_an_operator_ends_their_sessions_and_takes_their_factors_passkeys_and_invites() {
    const TABLES: [&str; 6] = [
        "operator_sessions",
        "operator_second_factors",
        "operator_recovery_codes",
        "operator_pending_sign_ins",
        "operator_passkeys",
        "operator_passkey_ceremonies",
    ];
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let robin = first_operator(database).await;
    let sam = invite_operator(database, &robin, "Sam Carter", "sam@example.com").await;
    let session = operators::start_session(database, &sam.operator_id)
        .await
        .expect("session");
    let invite = operators::invite(database, &sam, "kim@example.com")
        .await
        .expect("sam invites somebody");
    {
        let connection = database.get().await.expect("connection");
        for statement in [
            "INSERT INTO operator_second_factors (operator_id, secret, created_at)
             VALUES ($1::text::uuid, '\\x00', now())",
            "INSERT INTO operator_recovery_codes (operator_id, code_hash) VALUES ($1::text::uuid, '\\x01')",
            "INSERT INTO operator_pending_sign_ins (token_hash, operator_id, expires_at)
             VALUES ('\\x02', $1::text::uuid, now() + interval '5 minutes')",
            "INSERT INTO operator_passkeys (operator_id, credential_id, public_key, algorithm, sign_count,
                                            name, transports, rp_id, created_at)
             VALUES ($1::text::uuid, '\\x03', '\\x04', -7, 0, 'Laptop', '{}', 'pbx.test', now())",
            "INSERT INTO operator_passkey_ceremonies (challenge_hash, purpose, operator_id, rp_id, expires_at)
             VALUES ('\\x05', 'registration', $1::text::uuid, 'pbx.test', now() + interval '5 minutes')",
        ] {
            connection
                .execute(statement, &[&sam.operator_id.as_str()])
                .await
                .expect(statement);
        }
    }
    // Every row is there before the removal, so their absence afterwards is the removal's doing.
    for table in TABLES {
        assert!(
            operator_rows(database, table, &sam.operator_id).await > 0,
            "{table} holds sam's rows first"
        );
    }
    operators::peek_invite(database, &invite.token)
        .await
        .expect("sam's invite is open");

    operators::remove(database, &robin, &sam.operator_id)
        .await
        .expect("remove sam");

    for table in TABLES {
        assert_eq!(
            operator_rows(database, table, &sam.operator_id).await,
            0,
            "{table} kept sam's rows"
        );
    }
    assert_eq!(
        operators::session_operator(database, &session.token)
            .await
            .expect("session"),
        None
    );
    assert!(matches!(
        operators::peek_invite(database, &invite.token).await,
        Err(Error::NotFound(_))
    ));
    // Robin is untouched.
    assert_eq!(
        signed_in_operator(database, "operator@example.com").await,
        robin
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operators_session_and_a_users_session_are_never_taken_for_each_other() {
    // set_up created the first operator, operator@example.com, before onboarding the organisation.
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;

    assert!(
        operators::sign_in(
            database,
            "operator@example.com",
            "not the password at all",
            now()
        )
        .await
        .expect("sign in")
        .is_none()
    );
    let operator_session = operators::sign_in(database, " OPERATOR@example.com ", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let signed_in = operators::session_operator(database, &operator_session.token)
        .await
        .expect("session")
        .expect("an operator");
    assert_eq!(signed_in.email, "operator@example.com");
    assert_eq!(signed_in.name, "Robin Hale");

    // An administrator's address and password do not make an operator, and neither token is taken
    // for the other kind.
    assert!(
        operators::sign_in(database, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_none()
    );
    let user_session = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    assert!(
        sessions::user(database, &tenant, &operator_session.token)
            .await
            .expect("lookup")
            .is_none()
    );
    assert!(
        operators::session_operator(database, &user_session.token)
            .await
            .expect("lookup")
            .is_none()
    );

    operators::end_session(database, &operator_session.token)
        .await
        .expect("sign out");
    assert!(
        operators::session_operator(database, &operator_session.token)
            .await
            .expect("lookup")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hostname_is_stored_in_one_form_and_serves_one_organisation() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let operator_host = Hostname::parse("pbx.test").unwrap();
    let office = Hostname::parse("Office.Example.test.").unwrap();

    hostnames::add(database, &operator, &tenant, &office, &operator_host)
        .await
        .expect("add");
    assert_eq!(
        hostnames::tenant_for(database, &Hostname::parse("office.example.test").unwrap())
            .await
            .expect("lookup"),
        Some(tenant.clone())
    );
    // After the hostname set_up gave the organisation: in the order they were added, though before it by name.
    assert_eq!(
        hostnames::list(database, &tenant).await.expect("list"),
        vec![Hostname::parse("office.test").unwrap(), office.clone()]
    );
    assert_eq!(
        hostnames::tenant_for(database, &Hostname::parse("elsewhere.test").unwrap())
            .await
            .expect("lookup"),
        None
    );

    // The operator's own address, an IP address, and a hostname another organisation holds.
    assert!(matches!(
        hostnames::add(database, &operator, &other, &operator_host, &operator_host).await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        hostnames::add(
            database,
            &operator,
            &other,
            &Hostname::parse("192.0.2.10").unwrap(),
            &operator_host
        )
        .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        hostnames::add(database, &operator, &other, &office, &operator_host).await,
        Err(Error::Conflict(_))
    ));

    // Only the organisation that holds a hostname removes it; then another may take it.
    assert!(matches!(
        hostnames::remove(database, &operator, &other, &office).await,
        Err(Error::NotFound(_))
    ));
    hostnames::remove(database, &operator, &tenant, &office)
        .await
        .expect("remove");
    hostnames::add(database, &operator, &other, &office, &operator_host)
        .await
        .expect("moved");
    assert_eq!(
        hostnames::tenant_for(database, &office)
            .await
            .expect("lookup"),
        Some(other.clone())
    );
    assert_eq!(
        hostnames::list(database, &tenant).await.expect("list"),
        vec![Hostname::parse("office.test").unwrap()]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_address_has_an_account_in_each_organisation_that_invites_it() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    let other = tenants::create(database, &issuer, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    hostnames::add(
        database,
        &issuer,
        &other,
        &Hostname::parse("other.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    let invite = invites::issue(database, &other, "Admin@Example.com", &issuer)
        .await
        .expect("invite");
    let other_password = "another horse battery staple";
    let other_user = invites::accept(
        database,
        &other,
        &invite.token,
        &TenantSetup {
            organisation: amsterdam("Other Office"),
            administrator: InvitedAdministrator {
                name: "Alex Morgan".to_owned(),
                password: other_password.to_owned(),
            },
            extensions: None,
        },
    )
    .await
    .expect("the same address accepted in a second organisation");
    assert_ne!(other_user, user);

    // Each organisation's password signs in to that organisation's account, and nowhere else.
    for (organisation, password, account) in [
        (&tenant, PASSWORD, &user),
        (&other, other_password, &other_user),
    ] {
        let signed_in =
            sessions::sign_in(database, organisation, "admin@example.com", password, now())
                .await
                .expect("sign in")
                .map(session_of)
                .expect("signed in");
        assert_eq!(
            &sessions::user(database, organisation, &signed_in.token)
                .await
                .expect("lookup")
                .expect("a user")
                .user_id,
            account
        );
    }
    for (organisation, password) in [(&tenant, other_password), (&other, PASSWORD)] {
        assert!(
            sessions::sign_in(database, organisation, "admin@example.com", password, now())
                .await
                .expect("sign in")
                .is_none()
        );
    }

    // Within one organisation an address is still one account, whatever its case.
    let duplicate = database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, 'ADMIN@example.com', 'Copy', 'unused', 'admin')",
            &[&tenant.as_str()],
        )
        .await
        .expect_err("a second account for one address");
    assert_eq!(duplicate.code(), Some(&SqlState::UNIQUE_VIOLATION));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_lists_every_organisation_with_its_hostnames_administrator_and_open_invite() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    let other = tenants::create(database, &issuer, &amsterdam("Another Office"), &a_plan())
        .await
        .expect("second organisation");
    hostnames::add(
        database,
        &issuer,
        &other,
        &Hostname::parse("another.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    invites::issue(database, &other, "another@example.com", &issuer)
        .await
        .expect("invite");

    // In order of name.
    let listed = tenants::list(database).await.expect("list");
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0].id, other);
    assert_eq!(listed[0].organisation, amsterdam("Another Office"));
    assert_eq!(
        listed[0].hostnames,
        vec![Hostname::parse("another.test").unwrap()]
    );
    assert!(!listed[0].has_administrator);
    let open = listed[0].open_invite.as_ref().expect("an open invite");
    assert_eq!(open.email, "another@example.com");
    assert!(open.expires_at > jiff::Timestamp::now());
    // set_up's organisation accepted its invite, so none is open.
    assert_eq!(listed[1].id, tenant);
    assert_eq!(
        listed[1].hostnames,
        vec![Hostname::parse("office.test").unwrap()]
    );
    assert!(listed[1].has_administrator);
    assert_eq!(listed[1].open_invite, None);

    assert_eq!(
        tenants::get(database, &other).await.expect("get"),
        listed[0]
    );
    for unknown in ["0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "not-an-id"] {
        assert!(
            matches!(
                tenants::get(database, &TenantId::new(unknown)).await,
                Err(Error::NotFound(_))
            ),
            "{unknown}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_invite_is_accepted_once_before_it_expires_and_only_for_its_organisation() {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let issuer = SessionOperator {
        operator_id: operators::create_first(
            database,
            &operator("Robin Hale", "operator@example.com", PASSWORD),
        )
        .await
        .expect("operator"),
        name: "Robin Hale".to_owned(),
        email: "operator@example.com".to_owned(),
        via_token: None,
    };
    let organisation = amsterdam("Example Office");
    let tenant = tenants::create(database, &issuer, &organisation, &a_plan())
        .await
        .expect("organisation");
    let other = tenants::create(database, &issuer, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let operator_host = Hostname::parse("pbx.test").unwrap();

    // No invite before the organisation has a hostname to accept it on.
    assert!(matches!(
        invites::issue(database, &tenant, "admin@example.com", &issuer).await,
        Err(Error::Conflict(_))
    ));
    hostnames::add(
        database,
        &issuer,
        &tenant,
        &Hostname::parse("office.test").unwrap(),
        &operator_host,
    )
    .await
    .expect("hostname");

    // Issuing again voids the first invite.
    let voided = invites::issue(database, &tenant, "admin@example.com", &issuer)
        .await
        .expect("invite");
    let invite = invites::issue(database, &tenant, " admin@example.com ", &issuer)
        .await
        .expect("reissued invite");
    assert_eq!(invite.email, "admin@example.com");
    assert!(matches!(
        invites::peek(database, &tenant, &voided.token).await,
        Err(Error::NotFound(_))
    ));
    let details = invites::peek(database, &tenant, &invite.token)
        .await
        .expect("peek");
    assert_eq!(details.email, "admin@example.com");
    assert_eq!(details.organisation, organisation);
    // Another organisation's hostname cannot use it.
    assert!(matches!(
        invites::peek(database, &other, &invite.token).await,
        Err(Error::NotFound(_))
    ));

    let setup = |password: &str| TenantSetup {
        organisation: Organisation {
            name: "Example Office B.V.".to_owned(),
            time_zone: ZoneName::new("Europe/London").unwrap(),
        },
        administrator: InvitedAdministrator {
            name: "Alex Morgan".to_owned(),
            password: password.to_owned(),
        },
        extensions: Some(ExtensionRange {
            first: "201".to_owned(),
            count: 2,
            names: Vec::new(),
        }),
    };
    // A weak password is refused before the invite is touched, so it stays usable.
    assert!(matches!(
        invites::accept(database, &tenant, &invite.token, &setup("short")).await,
        Err(Error::Invalid(_))
    ));
    let administrator = invites::accept(database, &tenant, &invite.token, &setup(PASSWORD))
        .await
        .expect("accept");
    // It works once.
    assert!(matches!(
        invites::accept(database, &tenant, &invite.token, &setup(PASSWORD)).await,
        Err(Error::NotFound(_))
    ));

    // Accepting set the organisation up and created its administrator with the invite's address.
    let set_up_as = organisation::get(database, &tenant)
        .await
        .expect("organisation");
    assert_eq!(set_up_as.name, "Example Office B.V.");
    assert_eq!(set_up_as.time_zone.as_str(), "Europe/London");
    let session = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    assert_eq!(
        sessions::user(database, &tenant, &session.token)
            .await
            .expect("lookup")
            .expect("user")
            .user_id,
        administrator
    );
    let extensions: i64 = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT count(*) FROM extensions WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("count")
        .get(0);
    assert_eq!(extensions, 2);
    // With an administrator, the organisation takes no further invite.
    assert!(matches!(
        invites::issue(database, &tenant, "second@example.com", &issuer).await,
        Err(Error::Conflict(_))
    ));

    // An invite past its expiry is gone.
    hostnames::add(
        database,
        &issuer,
        &other,
        &Hostname::parse("other.test").unwrap(),
        &operator_host,
    )
    .await
    .expect("hostname");
    let expiring = invites::issue(database, &other, "other@example.com", &issuer)
        .await
        .expect("invite");
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE tenant_invites
             SET issued_at = now() - interval '9 days', expires_at = now() - interval '1 day'
             WHERE tenant_id = $1::text::uuid",
            &[&other.as_str()],
        )
        .await
        .expect("expire the invite");
    assert!(matches!(
        invites::peek(database, &other, &expiring.token).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        invites::accept(database, &other, &expiring.token, &setup(PASSWORD)).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_reads_only_the_captured_calls_it_claimed() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let other = tenants::create(
        database,
        &the_operator(&test).await,
        &amsterdam("Other Office"),
        &a_plan(),
    )
    .await
    .expect("second organisation");
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");
    let at = |seconds: i64| {
        now.checked_add(jiff::SignedDuration::from_secs(seconds))
            .expect("in range")
    };

    let ours = "ours@192.0.2.10";
    let theirs = "theirs@192.0.2.10";
    let unclaimed = "scan@198.51.100.7";
    capture::store(
        database,
        &[
            // A REGISTER that used the same Call-ID ten minutes earlier is not part of the call.
            sip_packet(ours, at(-600), "REGISTER sip:pbx.example"),
            sip_packet(ours, at(-1), "INVITE sip:+15550100@pbx.example"),
            sip_packet(ours, at(1), "SIP/2.0 480 Temporarily Unavailable"),
            sip_packet(theirs, at(0), "INVITE sip:+15550101@pbx.example"),
            sip_packet(unclaimed, at(0), "INVITE sip:+15550199@pbx.example"),
        ],
    )
    .await
    .expect("store");

    assert!(
        capture::claim(database, &tenant, ours, now)
            .await
            .expect("claim")
    );
    assert!(
        capture::claim(database, &other, theirs, now)
            .await
            .expect("claim")
    );
    // The first claim wins: another organisation cannot take a Call-ID over.
    assert!(
        !capture::claim(database, &other, ours, now)
            .await
            .expect("claim")
    );

    let since = at(-3600);
    let mine = capture::recent_exchanges(database, CaptureScope::Tenant(&tenant), None, since, 10)
        .await
        .expect("exchanges");
    assert_eq!(
        mine.iter()
            .map(|exchange| exchange.call_id.as_str())
            .collect::<Vec<_>>(),
        vec![ours]
    );
    assert_eq!(mine[0].packets, 2, "the earlier REGISTER is not the call's");
    let everything = capture::recent_exchanges(database, CaptureScope::Everything, None, since, 10)
        .await
        .expect("exchanges");
    assert_eq!(everything.len(), 3);
    // The operator sees which organisation took each call, and traffic nobody's flow took.
    let attributed = |call_id: &str| {
        everything
            .iter()
            .find(|exchange| exchange.call_id == call_id)
            .expect("listed")
            .attributed
            .clone()
    };
    assert_eq!(
        attributed(ours),
        Some(capture::Attributed {
            organisation_id: tenant.clone(),
            organisation: "Example Office".to_owned(),
            extension: None,
            trunk: None,
            by_flow: true,
        })
    );
    assert_eq!(
        attributed(theirs).map(|whose| whose.organisation),
        Some("Other Office".to_owned())
    );
    assert_eq!(attributed(unclaimed), None);
    assert_eq!(
        capture::attribution_of(database, CaptureScope::Everything, ours)
            .await
            .expect("attribution")
            .map(|whose| whose.organisation_id),
        Some(tenant.clone())
    );
    assert_eq!(
        capture::attribution_of(database, CaptureScope::Everything, unclaimed)
            .await
            .expect("attribution"),
        None
    );

    assert_eq!(
        capture::exchange_packets(database, CaptureScope::Tenant(&tenant), ours, 100)
            .await
            .expect("packets")
            .len(),
        2
    );
    for foreign in [theirs, unclaimed] {
        assert!(
            matches!(
                capture::exchange_packets(database, CaptureScope::Tenant(&tenant), foreign, 100)
                    .await,
                Err(Error::NotFound("exchange"))
            ),
            "{foreign}"
        );
    }
    assert_eq!(
        capture::exchange_packets(database, CaptureScope::Everything, ours, 100)
            .await
            .expect("packets")
            .len(),
        3
    );
    assert_eq!(
        capture::exchange_packets(database, CaptureScope::Everything, unclaimed, 100)
            .await
            .expect("packets")
            .len(),
        1
    );

    // Claims are pruned with the packets they point at.
    let long_after = now
        .checked_add(jiff::SignedDuration::from_hours(24 * 120))
        .expect("in range");
    let sweeper = leading(database).await;
    capture::prune(database, &sweeper, 30, long_after)
        .await
        .expect("prune")
        .expect("the leader sweeps");
    assert!(
        capture::claim(database, &other, ours, long_after)
            .await
            .expect("claim again"),
        "the old claim went with its month"
    );
    test.finish().await.expect("cleanup");
}

/// A captured SIP message built the way the collector files one, attributed against `peers`.
fn attributed(
    peers: &attribution::Directory,
    call_id: &str,
    at: jiff::Timestamp,
    from: &str,
    to: &str,
    message: &str,
) -> Packet {
    let first_line = message
        .lines()
        .next()
        .expect("a first line")
        .split_whitespace()
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    let mut packet = Packet {
        captured_at: at,
        call_id: call_id.to_owned(),
        protocol: 1,
        transport: 17,
        source_address: from.to_owned(),
        source_port: 5060,
        destination_address: to.to_owned(),
        destination_port: 5060,
        capture_id: 2001,
        node: Some("siphon-sip".to_owned()),
        summary: Some(
            first_line
                .strip_prefix("SIP/2.0 ")
                .unwrap_or(&first_line)
                .to_owned(),
        ),
        payload: message.replace('\n', "\r\n").into_bytes(),
        attribution: None,
    };
    packet.attribute(peers);
    packet
}

#[tokio::test]
async fn captured_sip_is_attributed_to_the_peer_it_names_and_read_back_per_peer() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("pbx.office.test").unwrap()),
    )
    .await
    .expect("our SIP domain");
    // A carrier at a literal address, which is the address siphon-pbx already sends its SIP to.
    let ours_carrier = trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(&MasterKey::new([7; 32])),
        &TrunkSettings {
            host: "198.51.100.9".to_owned(),
            realm: Some("198.51.100.9".to_owned()),
            ..digest_trunk("Carrier", Some("carrier secret"))
        },
    )
    .await
    .expect("our trunk")
    .id;

    // A second organisation, with a SIP domain of its own, an extension of its own and a carrier known
    // only by the network its calls come from.
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    tenants::set_sip_domain(
        database,
        &operator,
        &other,
        Some(&Hostname::parse("pbx.other.test").unwrap()),
    )
    .await
    .expect("their SIP domain");
    extensions::create(
        database,
        Actor::Operator(&operator),
        &other,
        &NewExtension {
            number: ExtensionId::from("301"),
            name: "Their Reception".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("their extension");
    let theirs_carrier = trunks::create(
        database,
        Actor::Operator(&operator),
        &other,
        None,
        &TrunkSettings {
            host: "sip.their-carrier.test".to_owned(),
            ..ip_trunk("Their carrier", &["203.0.113.0/24"])
        },
    )
    .await
    .expect("their trunk")
    .id;

    let peers = attribution::directory(database)
        .await
        .expect("the peers traffic is attributed against");
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");
    let at = |seconds: i64| {
        now.checked_add(jiff::SignedDuration::from_secs(seconds))
            .expect("in range")
    };
    let register = |domain: &str, extension: &str| {
        format!(
            "REGISTER sip:{domain}:5061 SIP/2.0\n\
             From: \"{extension}\" <sip:{extension}@{domain}:5061>;tag=1\n\
             To: \"{extension}\" <sip:{extension}@{domain}:5061>\n\
             CSeq: 52 REGISTER\n\
             Contact: <sip:{extension}@192.0.2.50:12335;transport=TLS>\n\n"
        )
    };

    capture::store(
        database,
        &[
            // Our phone binding its address-of-record, and the challenge it is answered with, which
            // names the extension only in `To`.
            attributed(
                &peers,
                "ours-register",
                at(0),
                "192.0.2.50",
                "192.0.2.1",
                &register("pbx.office.test", "202"),
            ),
            attributed(
                &peers,
                "ours-register",
                at(1),
                "192.0.2.1",
                "192.0.2.50",
                "SIP/2.0 401 Unauthorized\n\
                 From: \"202\" <sip:202@pbx.office.test:5061>;tag=1\n\
                 To: \"202\" <sip:202@pbx.office.test:5061>\n\n",
            ),
            // Our keepalive out to the carrier, at its own address.
            attributed(
                &peers,
                "ours-keepalive",
                at(2),
                "192.0.2.1",
                "198.51.100.9",
                "OPTIONS sip:198.51.100.9:5060 SIP/2.0\n\
                 From: <sip:office@pbx.example.com@198.51.100.9>;tag=1\n\
                 To: <sip:198.51.100.9>\n\n",
            ),
            // Their phone, under their domain: the same shape, a different organisation.
            attributed(
                &peers,
                "theirs-register",
                at(3),
                "192.0.2.60",
                "192.0.2.1",
                &register("pbx.other.test", "301"),
            ),
            // Their carrier, inside the network they declared for it.
            attributed(
                &peers,
                "theirs-keepalive",
                at(4),
                "203.0.113.7",
                "192.0.2.1",
                "OPTIONS sip:pbx@192.0.2.1:5060 SIP/2.0\n\
                 From: <sip:carrier@203.0.113.7>;tag=1\n\
                 To: <sip:pbx@192.0.2.1>\n\n",
            ),
            // A scan on the public port, addressed to nothing this system serves.
            attributed(
                &peers,
                "scan",
                at(5),
                "192.0.2.200",
                "192.0.2.1",
                "OPTIONS sip:100@192.0.2.1 SIP/2.0\n\
                 From: <sip:100@192.0.2.1>;tag=1\n\
                 To: <sip:100@192.0.2.1>\n\n",
            ),
            // Our domain and our extension, sent from the other organisation's carrier network. Two
            // organisations are named, so it is attributed to neither rather than to either.
            attributed(
                &peers,
                "crafted",
                at(6),
                "203.0.113.7",
                "192.0.2.1",
                &register("pbx.office.test", "202"),
            ),
        ],
    )
    .await
    .expect("store");

    let since = at(-60);
    let listed = |scope, kind| async move {
        capture::recent_exchanges(database, scope, kind, since, 50)
            .await
            .expect("exchanges")
    };
    let ids = |exchanges: &[capture::ExchangeSummary]| {
        let mut ids: Vec<String> = exchanges
            .iter()
            .map(|exchange| exchange.call_id.clone())
            .collect();
        ids.sort();
        ids
    };

    // Each organisation reads its own registration and its own carrier's keepalive, and nothing else:
    // not the other organisation's, not the scan, and not the message that named both.
    let mine = listed(CaptureScope::Tenant(&tenant), None).await;
    assert_eq!(ids(&mine), vec!["ours-keepalive", "ours-register"]);
    let theirs = listed(CaptureScope::Tenant(&other), None).await;
    assert_eq!(ids(&theirs), vec!["theirs-keepalive", "theirs-register"]);

    let registration = mine
        .iter()
        .find(|exchange| exchange.call_id == "ours-register")
        .expect("our registration");
    assert_eq!(registration.kind, ExchangeKind::Registration);
    assert_eq!(registration.packets, 2, "the challenge is part of it");
    let whose = registration.attributed.as_ref().expect("attributed");
    assert_eq!(whose.organisation_id, tenant);
    assert_eq!(whose.organisation, "Example Office");
    assert_eq!(
        whose.extension.as_ref().map(|peer| (&peer.id, &peer.name)),
        Some((&"202".to_owned(), &Some("Sam Carter".to_owned())))
    );
    assert_eq!(whose.trunk, None);
    assert!(
        !whose.by_flow,
        "a registration has no flow to be taken by and is not missing one"
    );

    let keepalive = mine
        .iter()
        .find(|exchange| exchange.call_id == "ours-keepalive")
        .expect("our keepalive");
    assert_eq!(keepalive.kind, ExchangeKind::Keepalive);
    let whose = keepalive.attributed.as_ref().expect("attributed");
    assert_eq!(
        whose.trunk.as_ref().map(|peer| (&peer.id, &peer.name)),
        Some((
            &ours_carrier.as_str().to_owned(),
            &Some("Carrier".to_owned())
        ))
    );
    assert_eq!(whose.extension, None);

    // The operator sees everything, and what names no organisation says so rather than guessing.
    let everything = listed(CaptureScope::Everything, None).await;
    assert_eq!(
        ids(&everything),
        vec![
            "crafted",
            "ours-keepalive",
            "ours-register",
            "scan",
            "theirs-keepalive",
            "theirs-register",
        ]
    );
    for nobodys in ["scan", "crafted"] {
        assert_eq!(
            everything
                .iter()
                .find(|exchange| exchange.call_id == nobodys)
                .expect("listed")
                .attributed,
            None,
            "{nobodys}"
        );
        assert_eq!(
            capture::attribution_of(database, CaptureScope::Everything, nobodys)
                .await
                .expect("attribution"),
            None,
            "{nobodys}"
        );
    }

    // A kind can be asked for, which is how a page of calls stays a page of calls.
    assert!(
        listed(CaptureScope::Tenant(&tenant), Some(ExchangeKind::Call))
            .await
            .is_empty(),
        "none of this is a call"
    );
    assert_eq!(
        ids(&listed(
            CaptureScope::Tenant(&tenant),
            Some(ExchangeKind::Registration)
        )
        .await),
        vec!["ours-register"]
    );

    // One peer's trace: only what was attributed to that peer, of that organisation.
    let peer_trace = |organisation: &TenantId, peer, kind| {
        let organisation = organisation.clone();
        async move {
            capture::peer_exchanges(database, &organisation, peer, kind, since, 50)
                .await
                .expect("a peer's exchanges")
        }
    };
    assert_eq!(
        ids(&peer_trace(&tenant, Peer::Extension { number: "202" }, None).await),
        vec!["ours-register"]
    );
    assert_eq!(
        ids(&peer_trace(&tenant, Peer::Trunk { id: &ours_carrier }, None).await),
        vec!["ours-keepalive"]
    );
    assert_eq!(
        ids(&peer_trace(
            &other,
            Peer::Trunk {
                id: &theirs_carrier
            },
            None
        )
        .await),
        vec!["theirs-keepalive"]
    );
    assert!(
        peer_trace(&tenant, Peer::Extension { number: "201" }, None)
            .await
            .is_empty(),
        "an extension nothing named has nothing to show"
    );
    assert!(
        peer_trace(
            &other,
            Peer::Extension { number: "301" },
            Some(ExchangeKind::Keepalive)
        )
        .await
        .is_empty(),
        "their registration is not a keepalive"
    );

    // Multi-tenant isolation on the peer trace too: naming another organisation's extension number or
    // its trunk reads nothing, whether or not that peer exists there.
    for foreign in [
        Peer::Extension { number: "301" },
        Peer::Trunk {
            id: &theirs_carrier,
        },
    ] {
        assert!(
            peer_trace(&tenant, foreign, None).await.is_empty(),
            "{foreign:?} is not ours"
        );
    }
    assert!(
        peer_trace(&other, Peer::Extension { number: "202" }, None)
            .await
            .is_empty()
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_peers_traffic_is_attributed_against_are_read_from_what_is_configured() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;

    // An organisation with no SIP domain can be addressed by nothing, so it names nothing either.
    let empty = attribution::directory(database)
        .await
        .expect("the directory");
    assert!(
        empty.is_empty(),
        "nothing is configured to attribute traffic to yet"
    );

    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("pbx.office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    trunks::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        None,
        &TrunkSettings {
            host: "sip.carrier.test".to_owned(),
            ..ip_trunk("Carrier", &["203.0.113.0/24"])
        },
    )
    .await
    .expect("trunk");

    let peers = attribution::directory(database)
        .await
        .expect("the directory");
    assert!(!peers.is_empty());
    // The extensions the organisation has, read with it: a registration for one of them resolves, and
    // one for a number it does not have resolves to the organisation alone.
    let register = |extension: &str| {
        format!(
            "REGISTER sip:pbx.office.test SIP/2.0\r\n\
             From: <sip:{extension}@pbx.office.test>;tag=1\r\n\
             To: <sip:{extension}@pbx.office.test>\r\n\r\n"
        )
    };
    let attribute = |message: String, from: &str| {
        attribution::Observed::read(
            message.as_bytes(),
            from.parse().expect("address"),
            "192.0.2.1".parse().expect("address"),
        )
        .and_then(|observed| peers.attribute(&observed))
    };
    assert_eq!(
        attribute(register("203"), "192.0.2.50"),
        Some(Attribution {
            organisation: tenant.clone(),
            extension: Some("203".to_owned()),
            trunk: None,
        }),
        "203 is one of the four extensions the organisation was set up with"
    );
    assert_eq!(
        attribute(register("999"), "192.0.2.50"),
        Some(Attribution {
            organisation: tenant.clone(),
            extension: None,
            trunk: None,
        })
    );
    // The declared source network is read too, so the carrier is recognised by where it calls from even
    // though its host is a name nothing here resolves.
    let from_the_carrier = attribute(
        "OPTIONS sip:pbx@192.0.2.1 SIP/2.0\r\nFrom: <sip:c@203.0.113.7>;tag=1\r\n\r\n".to_owned(),
        "203.0.113.7",
    )
    .expect("attributed");
    assert_eq!(from_the_carrier.organisation, tenant);
    assert!(from_the_carrier.trunk.is_some());

    test.finish().await.expect("cleanup");
}

/// What siphon-sip's configured credential query returns, run as the role siphon-sip reads with.
async fn what_siphon_sip_reads(
    test: &TestDatabase,
    username: &str,
    realm: &str,
) -> Vec<(String, String)> {
    let connection = test.database.get().await.expect("connection");
    connection
        .batch_execute("SET ROLE siphon_sip_auth")
        .await
        .expect("become siphon-sip");
    let rows = connection
        .query(
            "SELECT ha1_md5, ha1_sha256 FROM sip_credentials WHERE username = $1 AND realm = $2",
            &[&username, &realm],
        )
        .await
        .expect("the configured query");
    connection
        .batch_execute("RESET ROLE")
        .await
        .expect("reset role");
    rows.iter().map(|row| (row.get(0), row.get(1))).collect()
}

#[tokio::test]
async fn sip_domain_reads_the_organisations_domain_for_building_an_extension_aor() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;

    // None until the operator gives the organisation one; then it comes back in its stored form.
    assert_eq!(
        tenants::sip_domain(database, &tenant).await.expect("read"),
        None
    );
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("Phones.Office.Test.").unwrap()),
    )
    .await
    .expect("SIP domain");
    assert_eq!(
        tenants::sip_domain(database, &tenant).await.expect("read"),
        Some("phones.office.test".to_owned())
    );

    // An id that is not a UUID has no domain and does not error.
    assert_eq!(
        tenants::sip_domain(database, &TenantId::new("not-a-uuid"))
            .await
            .expect("read"),
        None
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn with_sip_domain_finds_the_organisation_by_its_sip_domain() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;

    // No SIP domain set: nothing matches.
    assert_eq!(
        tenants::with_sip_domain(database, &Hostname::parse("sip.office.test").unwrap())
            .await
            .expect("lookup")
            .map(|found| found.as_str().to_owned()),
        None
    );

    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("SIP.Office.Test.").unwrap()),
    )
    .await
    .expect("SIP domain");

    // Found by its one stored form, whatever the case or trailing dot of the question; a different name
    // is not this organisation's SIP domain.
    assert_eq!(
        tenants::with_sip_domain(database, &Hostname::parse("sip.office.test").unwrap())
            .await
            .expect("lookup")
            .map(|found| found.as_str().to_owned()),
        Some(tenant.as_str().to_owned())
    );
    assert_eq!(
        tenants::with_sip_domain(database, &Hostname::parse("office.test").unwrap())
            .await
            .expect("lookup")
            .map(|found| found.as_str().to_owned()),
        None
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_phones_credential_is_kept_only_as_digests_that_siphon_sip_reads_by_username_and_realm() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    // The other organisation made below has no administrator yet, so its operator sets it up.
    let by_operator = Actor::Operator(&operator);
    let number = ExtensionId::from("201");

    // No realm, so no credential, until the operator gives the organisation a SIP domain.
    assert!(matches!(
        sip_credentials::issue(database, by, &tenant, &number).await,
        Err(Error::Conflict(_))
    ));
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("Office.Test.").unwrap()),
    )
    .await
    .expect("SIP domain");
    assert_eq!(
        tenants::get(database, &tenant)
            .await
            .expect("organisation")
            .sip_domain,
        Some(Hostname::parse("office.test").unwrap())
    );

    let issued = sip_credentials::issue(database, by, &tenant, &number)
        .await
        .expect("issue");
    assert_eq!(issued.username, "201");
    assert_eq!(issued.realm, "office.test");
    assert_eq!(
        issued.password.chars().count(),
        sip_credentials::PASSWORD_CHARS
    );
    assert!(matches!(
        sip_credentials::issue(database, by, &tenant, &ExtensionId::from("299")).await,
        Err(Error::NotFound("extension"))
    ));
    let digests = |realm: &str, password: &str| {
        (
            sip_credentials::ha1_md5("201", realm, password),
            sip_credentials::ha1_sha256("201", realm, password),
        )
    };
    assert_eq!(
        what_siphon_sip_reads(&test, "201", "office.test").await,
        vec![digests("office.test", &issued.password)]
    );

    // The password itself is kept nowhere, and siphon-sip's role reads the digests and nothing else.
    let connection = database.get().await.expect("connection");
    let stored: String = connection
        .query_one(
            "SELECT row_to_json(extension_credentials)::text FROM extension_credentials",
            &[],
        )
        .await
        .expect("stored credential")
        .get(0);
    assert!(!stored.contains(&issued.password), "{stored}");
    connection
        .batch_execute("SET ROLE siphon_sip_auth")
        .await
        .expect("become siphon-sip");
    for table in ["extension_credentials", "users", "tenants"] {
        let refused = connection
            .query(&format!("SELECT 1 FROM {table}"), &[])
            .await
            .expect_err(table);
        assert_eq!(
            refused.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{table}"
        );
    }
    connection
        .batch_execute("RESET ROLE")
        .await
        .expect("reset role");
    drop(connection);

    // Issuing again rotates: the old password stops working.
    let rotated = sip_credentials::issue(database, by, &tenant, &number)
        .await
        .expect("rotate");
    assert_ne!(rotated.password, issued.password);
    assert_eq!(
        what_siphon_sip_reads(&test, "201", "office.test").await,
        vec![digests("office.test", &rotated.password)]
    );

    // Another organisation has a realm of its own, where the same extension number is another phone.
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    extensions::create(
        database,
        by_operator,
        &other,
        &NewExtension {
            number: number.clone(),
            name: "Front desk".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    assert!(matches!(
        tenants::set_sip_domain(
            database,
            &operator,
            &other,
            Some(&Hostname::parse("office.test").unwrap())
        )
        .await,
        Err(Error::Conflict(_))
    ));
    assert!(matches!(
        tenants::set_sip_domain(
            database,
            &operator,
            &other,
            Some(&Hostname::parse("192.0.2.10").unwrap())
        )
        .await,
        Err(Error::Invalid(_))
    ));
    tenants::set_sip_domain(
        database,
        &operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    let theirs = sip_credentials::issue(database, by_operator, &other, &number)
        .await
        .expect("issue");
    assert_eq!(
        what_siphon_sip_reads(&test, "201", "other.test").await,
        vec![digests("other.test", &theirs.password)]
    );
    assert_eq!(
        what_siphon_sip_reads(&test, "201", "office.test").await,
        vec![digests("office.test", &rotated.password)]
    );

    // The Extensions page's view: never a password, and whether the digests match the realm.
    let listed = sip_credentials::list(database, &tenant)
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].number, number);
    assert_eq!(listed[0].realm, "office.test");
    assert!(listed[0].current);

    // A new SIP domain leaves the digests of the old realm useless: siphon-sip no longer reads them
    // and the page says they need a new password.
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("phones.office.test").unwrap()),
    )
    .await
    .expect("new SIP domain");
    assert!(
        what_siphon_sip_reads(&test, "201", "office.test")
            .await
            .is_empty()
    );
    assert!(
        what_siphon_sip_reads(&test, "201", "phones.office.test")
            .await
            .is_empty()
    );
    assert!(
        !sip_credentials::list(database, &tenant)
            .await
            .expect("list")[0]
            .current
    );

    // Revoked, and gone with its extension.
    sip_credentials::revoke(database, by, &tenant, &number)
        .await
        .expect("revoke");
    assert!(matches!(
        sip_credentials::revoke(database, by, &tenant, &number).await,
        Err(Error::NotFound(_))
    ));
    assert!(
        sip_credentials::list(database, &tenant)
            .await
            .expect("list")
            .is_empty()
    );
    extensions::delete(database, by_operator, &other, &number)
        .await
        .expect("delete the extension");
    assert!(
        what_siphon_sip_reads(&test, "201", "other.test")
            .await
            .is_empty()
    );
    tenants::set_sip_domain(database, &operator, &other, None)
        .await
        .expect("no SIP domain");
    assert_eq!(
        tenants::get(database, &other)
            .await
            .expect("organisation")
            .sip_domain,
        None
    );
    test.finish().await.expect("cleanup");
}

/// The operator `set_up` created, as their session names them.
async fn the_operator(test: &TestDatabase) -> SessionOperator {
    let session = operators::sign_in(&test.database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    operators::session_operator(&test.database, &session.token)
        .await
        .expect("session")
        .expect("an operator")
}

#[tokio::test]
async fn what_an_operator_changes_is_in_the_audit_log_under_their_name() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;

    // Onboarding was recorded as it happened, each change under whoever made it. The first operator
    // and the invite's administrator are the accounts those changes created.
    let everything = audit::list(database, AuditScope::Everything, None, 50)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str, &str, Option<&TenantId>)> = everything
        .iter()
        .rev()
        .map(|entry| {
            (
                entry.action.as_str(),
                entry.actor.as_str(),
                entry.subject.as_str(),
                entry.organisation_id.as_ref(),
            )
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            (
                "operator.created",
                "Robin Hale",
                "operator@example.com",
                None
            ),
            (
                "organisation.created",
                "Robin Hale",
                "Example Office",
                Some(&tenant)
            ),
            (
                "organisation.dialling_plan_updated",
                "Robin Hale",
                "99",
                Some(&tenant)
            ),
            ("hostname.added", "Robin Hale", "office.test", Some(&tenant)),
            (
                "invite.issued",
                "Robin Hale",
                "admin@example.com",
                Some(&tenant)
            ),
            (
                "invite.accepted",
                "Alex Morgan",
                "admin@example.com",
                Some(&tenant)
            ),
        ]
    );
    assert_eq!(everything[0].actor_kind, audit::ActorKind::User);
    assert_eq!(everything[1].actor_kind, audit::ActorKind::Operator);
    assert_eq!(
        everything[0].organisation.as_deref(),
        Some("Example Office")
    );

    // A change that is refused leaves nothing behind: the entry is written with the change or not at
    // all.
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    assert!(matches!(
        hostnames::add(
            database,
            &operator,
            &other,
            &Hostname::parse("office.test").unwrap(),
            &Hostname::parse("pbx.test").unwrap(),
        )
        .await,
        Err(Error::Conflict(_))
    ));
    let latest = audit::list(database, AuditScope::Everything, None, 1)
        .await
        .expect("audit log");
    // The last entry is still the creation's own: its dialling plan, recorded with it.
    assert_eq!(latest[0].action, "organisation.dialling_plan_updated");
    assert_eq!(latest[0].organisation_id.as_ref(), Some(&other));

    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    hostnames::remove(
        database,
        &operator,
        &tenant,
        &Hostname::parse("office.test").unwrap(),
    )
    .await
    .expect("remove");

    // An organisation's own log holds its entries and nobody else's.
    let office = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    let actions: Vec<&str> = office.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(
        actions,
        vec![
            "hostname.removed",
            "sip_domain.set",
            "invite.accepted",
            "invite.issued",
            "hostname.added",
            "organisation.dialling_plan_updated",
            "organisation.created"
        ]
    );
    assert!(
        audit::list(database, AuditScope::Tenant(&other), None, 50)
            .await
            .expect("audit log")
            .iter()
            .all(|entry| entry.organisation_id.as_ref() == Some(&other))
    );

    // Older entries come a page at a time.
    let page = audit::list(database, AuditScope::Tenant(&tenant), Some(office[1].id), 2)
        .await
        .expect("audit log");
    let paged: Vec<&str> = page.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(paged, vec!["invite.accepted", "invite.issued"]);
    test.finish().await.expect("cleanup");
}

fn new_token(name: &str, scopes: Vec<Scope>, expires_in_days: Option<u32>) -> NewToken {
    NewToken {
        name: name.to_owned(),
        scopes,
        expires_in_days,
    }
}

#[tokio::test]
async fn an_api_token_is_shown_once_kept_as_a_hash_and_revoked_by_its_organisation() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    let issued = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token(" Flow builder ", vec![Scope::FlowsRead], None),
    )
    .await
    .expect("token");
    assert!(issued.token.starts_with("spbx_"), "a recognisable prefix");
    assert_eq!(issued.token.len(), "spbx_".len() + 64);
    let token = &issued.details;
    assert_eq!(token.name, "Flow builder");
    assert_eq!(token.hint, issued.token[issued.token.len() - 4..]);
    assert_eq!(token.scopes, vec![Scope::FlowsRead]);
    assert_eq!(token.created_by.as_deref(), Some("Alex Morgan"));
    assert_eq!(token.last_used_at, None);
    assert_eq!(
        token.expires_at.as_second() - token.created_at.as_second(),
        90 * 24 * 60 * 60,
        "90 days unless asked otherwise"
    );

    // Only its hash is kept: the token itself is nowhere in the row.
    let connection = database.get().await.expect("connection");
    let row = connection
        .query_one(
            "SELECT token_hash, strpos(api_tokens::text, $2) FROM api_tokens WHERE id = $1::text::uuid",
            &[&token.id.as_str(), &&issued.token["spbx_".len()..]],
        )
        .await
        .expect("row");
    assert_eq!(
        row.get::<_, Vec<u8>>(0),
        password::token_hash(&issued.token)
    );
    assert_eq!(row.get::<_, i32>(1), 0);
    drop(connection);

    // A name is used once per organisation; a token needs a scope and a lifetime of 1 to 365 days.
    assert!(matches!(
        api_tokens::issue(
            database,
            by,
            &tenant,
            &new_token("Flow builder", vec![Scope::FlowsRead], None)
        )
        .await,
        Err(Error::Conflict(_))
    ));
    for refused in [
        new_token("No scope", vec![], None),
        new_token("Never lasts", vec![Scope::FlowsRead], Some(0)),
        new_token("Lasts too long", vec![Scope::FlowsRead], Some(366)),
    ] {
        assert!(
            matches!(
                api_tokens::issue(database, by, &tenant, &refused).await,
                Err(Error::Invalid(_))
            ),
            "{}",
            refused.name
        );
    }
    let short = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("A day", vec![Scope::FlowsRead], Some(1)),
    )
    .await
    .expect("token");
    assert_eq!(
        short.details.expires_at.as_second() - short.details.created_at.as_second(),
        24 * 60 * 60
    );
    let names = |tokens: Vec<api_tokens::ApiToken>| -> Vec<String> {
        tokens.into_iter().map(|token| token.name).collect()
    };
    assert_eq!(
        names(api_tokens::list(database, &tenant).await.expect("list")),
        vec!["A day", "Flow builder"]
    );

    // Another organisation sees none of them and cannot revoke one.
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("organisation");
    assert!(
        api_tokens::list(database, &other)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(matches!(
        api_tokens::revoke(database, Actor::Operator(&operator), &other, &token.id).await,
        Err(Error::NotFound(_))
    ));

    api_tokens::revoke(database, by, &tenant, &token.id)
        .await
        .expect("revoke");
    assert!(matches!(
        api_tokens::revoke(database, by, &tenant, &token.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        api_tokens::revoke(database, by, &tenant, &ApiTokenId::new("not-a-uuid")).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        names(api_tokens::list(database, &tenant).await.expect("list")),
        vec!["A day"]
    );

    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str)> = log
        .iter()
        .take_while(|entry| entry.action.starts_with("token."))
        .map(|entry| (entry.action.as_str(), entry.subject.as_str()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("token.revoked", "Flow builder"),
            ("token.issued", "A day"),
            ("token.issued", "Flow builder"),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_works_only_for_its_organisation_until_it_expires_or_is_revoked() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let issued = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("Assistant", vec![Scope::FlowsRead], None),
    )
    .await
    .expect("token");

    let grant = api_tokens::authenticate(database, &tenant, &issued.token)
        .await
        .expect("lookup")
        .expect("a valid token");
    assert_eq!(grant.id, issued.details.id);
    assert_eq!(grant.name, "Assistant");
    assert_eq!(grant.scopes, vec![Scope::FlowsRead]);
    let used = api_tokens::list(database, &tenant).await.expect("list");
    assert!(used[0].last_used_at.is_some(), "a use is recorded");

    // Anything but the token itself is no token, and says nothing more.
    let lookalike = format!("spbx_{}", "0".repeat(64));
    let shouted = issued.token.to_uppercase();
    for wrong in [
        "",
        "spbx_",
        "not a token",
        lookalike.as_str(),
        shouted.as_str(),
    ] {
        assert!(
            api_tokens::authenticate(database, &tenant, wrong)
                .await
                .expect("lookup")
                .is_none(),
            "{wrong:?}"
        );
    }

    // Another organisation does not accept it.
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("organisation");
    assert!(
        api_tokens::authenticate(database, &other, &issued.token)
            .await
            .expect("lookup")
            .is_none()
    );

    // An expired token stops working, and a refused use is not recorded as one.
    let expiring = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("Expiring", vec![Scope::FlowsRead], Some(1)),
    )
    .await
    .expect("token");
    let connection = database.get().await.expect("connection");
    connection
        .execute(
            "UPDATE api_tokens SET expires_at = now() - interval '1 second' WHERE id = $1::text::uuid",
            &[&expiring.details.id.as_str()],
        )
        .await
        .expect("expire");
    drop(connection);
    assert!(
        api_tokens::authenticate(database, &tenant, &expiring.token)
            .await
            .expect("lookup")
            .is_none()
    );
    let listed = api_tokens::list(database, &tenant).await.expect("list");
    let expired = listed
        .iter()
        .find(|token| token.name == "Expiring")
        .expect("listed");
    assert_eq!(expired.last_used_at, None);

    // A revoked token stops working at once.
    api_tokens::revoke(database, by, &tenant, &issued.details.id)
        .await
        .expect("revoke");
    assert!(
        api_tokens::authenticate(database, &tenant, &issued.token)
            .await
            .expect("lookup")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

/// The whole organisation, as an administrator reads it.
fn everything(tenant: &TenantId) -> Viewer {
    Viewer::Everything(tenant.clone())
}

/// The administrator `set_up` invited, as their session names them.
async fn the_administrator(test: &TestDatabase, tenant: &TenantId) -> sessions::SessionUser {
    let session = sessions::sign_in(&test.database, tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    sessions::user(&test.database, tenant, &session.token)
        .await
        .expect("session")
        .expect("a user")
}

#[tokio::test]
async fn what_an_organisation_changes_in_its_own_setup_is_in_its_audit_log() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");

    let number = ExtensionId::from("210");
    extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: number.clone(),
            name: "Front desk".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    extensions::update(
        database,
        by,
        &tenant,
        &number,
        &ExtensionUpdate {
            name: "Reception".to_owned(),
        },
    )
    .await
    .expect("renamed");
    sip_credentials::issue(database, by, &tenant, &number)
        .await
        .expect("password");
    sip_credentials::revoke(database, by, &tenant, &number)
        .await
        .expect("revoked");
    let prompt = prompts::create(database, by, &tenant, "Welcome", &wav(1000))
        .await
        .expect("prompt");
    prompts::update(
        database,
        by,
        &tenant,
        &prompt.id,
        &prompts::PromptUpdate {
            name: "Greeting".to_owned(),
        },
    )
    .await
    .expect("renamed");
    let mailbox = mailboxes::create(
        database,
        by,
        &tenant,
        &MailboxSettings {
            name: "General".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("mailbox");
    mailboxes::update(
        database,
        by,
        &tenant,
        &mailbox.id,
        &MailboxSettings {
            name: "Sales".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("renamed");
    let hours: Schedule = serde_json::from_str(
        r#"{ "name": "Office hours", "time_zone": "Europe/Amsterdam",
             "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }"#,
    )
    .unwrap();
    let schedule = schedules::create(database, by, &tenant, &hours)
        .await
        .expect("schedule");
    schedules::update(database, by, &tenant, &schedule.id, &hours, now())
        .await
        .expect("schedule changed");
    schedules::set_override(
        database,
        by,
        &tenant,
        &schedule.id,
        OverrideRequest {
            forced: ScheduleOutcome::Outside,
            reset: OverrideReset::Manual,
        },
        jiff::Timestamp::now(),
    )
    .await
    .expect("override");
    schedules::clear_override(database, by, &tenant, &schedule.id)
        .await
        .expect("override cleared");
    let toggle = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");
    toggles::update(
        database,
        by,
        &tenant,
        &toggle.id,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: true,
        },
    )
    .await
    .expect("flipped");
    let queue = queues::create(
        database,
        by,
        &tenant,
        &QueueSettings {
            name: "Sales".to_owned(),
            strategy: QueueStrategy::LeastRecent,
            max_wait_secs: 180,
            join_when_empty: true,
            leave_when_empty: false,
            hold_music: None,
            announcements: None,
            agent_ring_secs: 20,
            agent_retry_secs: 5,
            wrap_up_secs: 15,
            members: Vec::new(),
        },
    )
    .await
    .expect("queue");
    queues::update(database, by, &tenant, &queue.id, &queue.settings)
        .await
        .expect("queue changed");

    // A refused change leaves nothing behind.
    assert!(matches!(
        extensions::create(
            database,
            by,
            &tenant,
            &NewExtension {
                number: number.clone(),
                name: "Again".to_owned(),
                voicemail: true,
            },
        )
        .await,
        Err(Error::Conflict(_))
    ));

    // What is deleted is named in the log, not only its id.
    queues::delete(database, by, &tenant, &queue.id)
        .await
        .expect("queue goes");
    toggles::delete(database, by, &tenant, &toggle.id)
        .await
        .expect("toggle goes");
    schedules::delete(database, by, &tenant, &schedule.id)
        .await
        .expect("schedule goes");
    mailboxes::delete(database, by, &tenant, &mailbox.id)
        .await
        .expect("mailbox goes");
    prompts::delete(database, by, &tenant, &prompt.id)
        .await
        .expect("prompt goes");
    extensions::delete(database, by, &tenant, &number)
        .await
        .expect("extension goes");

    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str)> = log
        .iter()
        .take_while(|entry| entry.action != "sip_domain.set")
        .map(|entry| (entry.action.as_str(), entry.subject.as_str()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("extension.deleted", "210"),
            ("prompt.deleted", "Greeting"),
            ("mailbox.deleted", "Sales"),
            ("schedule.deleted", "Office hours"),
            ("toggle.deleted", "Night service"),
            ("queue.deleted", "Sales"),
            ("queue.updated", "Sales"),
            ("queue.created", "Sales"),
            ("toggle.updated", "Night service"),
            ("toggle.created", "Night service"),
            ("schedule.override_cleared", "Office hours"),
            ("schedule.override_set", "Office hours"),
            ("schedule.updated", "Office hours"),
            ("schedule.created", "Office hours"),
            ("mailbox.updated", "Sales"),
            ("mailbox.created", "General"),
            ("prompt.updated", "Greeting"),
            ("prompt.created", "Welcome"),
            ("credential.revoked", "210"),
            ("credential.issued", "210"),
            ("extension.updated", "210"),
            ("extension.created", "210"),
        ]
    );
    assert!(
        log.iter()
            .take(recorded.len())
            .all(|entry| entry.actor == "Alex Morgan" && entry.actor_kind == audit::ActorKind::User)
    );
    test.finish().await.expect("cleanup");
}

const NEW_PASSWORD: &str = "a brand new battery staple";

fn password_change(current_password: &str, new_password: &str) -> PasswordChange {
    PasswordChange {
        current_password: current_password.to_owned(),
        new_password: new_password.to_owned(),
    }
}

/// The newest entry a scope of the audit log sees.
async fn latest_entry(test: &TestDatabase, scope: AuditScope<'_>) -> audit::Entry {
    audit::list(&test.database, scope, None, 1)
        .await
        .expect("audit log")
        .remove(0)
}

/// Whether a token is still a session of the organisation.
async fn user_signed_in(test: &TestDatabase, tenant: &TenantId, token: &str) -> bool {
    sessions::user(&test.database, tenant, token)
        .await
        .expect("lookup")
        .is_some()
}

/// Whether a token is still an operator's session.
async fn operator_signed_in(test: &TestDatabase, token: &str) -> bool {
    operators::session_operator(&test.database, token)
        .await
        .expect("lookup")
        .is_some()
}

/// Whether no entry anywhere in the audit log mentions either password.
async fn no_password_is_logged(test: &TestDatabase) -> bool {
    audit::list(&test.database, AuditScope::Everything, None, 100)
        .await
        .expect("audit log")
        .iter()
        .map(|entry| format!("{entry:?}"))
        .all(|entry| !entry.contains(PASSWORD) && !entry.contains(NEW_PASSWORD))
}

#[tokio::test]
async fn a_user_changes_their_own_password_and_only_their_other_sessions_end() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;

    // The administrator signed in on two devices, a colleague in the same organisation, and the same
    // address's account in another organisation, with the same password there.
    let current = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let laptop = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let administrator = sessions::user(database, &tenant, &current.token)
        .await
        .expect("lookup")
        .expect("a user");
    assert_eq!(administrator.user_id, user);
    let colleague: String = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, 'colleague@example.com', 'Sam Carter', $2, 'admin') RETURNING id::text",
            &[&tenant.as_str(), &password::hash(PASSWORD).expect("hash")],
        )
        .await
        .expect("a second user")
        .get(0);
    let colleague = sessions::start(database, &UserId::new(colleague))
        .await
        .expect("session");
    let other = tenants::create(database, &issuer, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    hostnames::add(
        database,
        &issuer,
        &other,
        &Hostname::parse("other.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    let invite = invites::issue(database, &other, "admin@example.com", &issuer)
        .await
        .expect("invite");
    invites::accept(
        database,
        &other,
        &invite.token,
        &TenantSetup {
            organisation: amsterdam("Other Office"),
            administrator: InvitedAdministrator {
                name: "Alex Morgan".to_owned(),
                password: PASSWORD.to_owned(),
            },
            extensions: None,
        },
    )
    .await
    .expect("accept");
    let elsewhere = sessions::sign_in(database, &other, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let by = Actor::User(&administrator);

    // A wrong current password, a weak new password, and a session that is not the account's own each
    // change nothing and log nothing.
    assert_eq!(
        accounts::change_password(
            database,
            by,
            &current.token,
            &password_change("not the password", NEW_PASSWORD)
        )
        .await
        .expect("checked"),
        PasswordChanged::WrongCurrentPassword
    );
    assert!(matches!(
        accounts::change_password(
            database,
            by,
            &current.token,
            &password_change(PASSWORD, "short")
        )
        .await,
        Err(Error::Invalid(message)) if message.contains("at least 12 characters")
    ));
    assert_eq!(
        accounts::change_password(
            database,
            by,
            &colleague.token,
            &password_change(PASSWORD, NEW_PASSWORD)
        )
        .await
        .expect("checked"),
        PasswordChanged::WrongCurrentPassword
    );
    assert!(user_signed_in(&test, &tenant, &laptop.token).await);
    assert!(
        sessions::sign_in(database, &tenant, "admin@example.com", NEW_PASSWORD, now())
            .await
            .expect("sign in")
            .is_none()
    );
    assert_eq!(
        latest_entry(&test, AuditScope::Tenant(&tenant))
            .await
            .action,
        "invite.accepted"
    );

    assert_eq!(
        accounts::change_password(
            database,
            by,
            &current.token,
            &password_change(PASSWORD, NEW_PASSWORD)
        )
        .await
        .expect("changed"),
        PasswordChanged::Changed
    );
    // The session the change came from goes on, and the account's other session has ended.
    assert!(user_signed_in(&test, &tenant, &current.token).await);
    assert!(!user_signed_in(&test, &tenant, &laptop.token).await);
    // Another user's session, and the same address's account in another organisation with its session
    // and its password, are untouched.
    assert!(user_signed_in(&test, &tenant, &colleague.token).await);
    assert!(user_signed_in(&test, &other, &elsewhere.token).await);
    assert!(
        sessions::sign_in(database, &other, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_some()
    );
    // The old password no longer signs in; the new one does.
    assert!(
        sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_none()
    );
    assert!(
        sessions::sign_in(database, &tenant, "admin@example.com", NEW_PASSWORD, now())
            .await
            .expect("sign in")
            .is_some()
    );

    // The change is logged under the account, in its organisation only, with no password in it.
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(
        (
            entry.action.as_str(),
            entry.subject.as_str(),
            entry.actor.as_str()
        ),
        ("password.changed", "admin@example.com", "Alex Morgan")
    );
    assert_eq!(entry.actor_kind, audit::ActorKind::User);
    assert_eq!(
        latest_entry(&test, AuditScope::Tenant(&other)).await.action,
        "invite.accepted"
    );
    assert!(no_password_is_logged(&test).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_changes_their_own_password_and_only_their_other_sessions_end() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;

    // The operator signed in on two devices, a second operator, and the organisation's administrator.
    let current = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let laptop = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let operator = operators::session_operator(database, &current.token)
        .await
        .expect("session")
        .expect("an operator");
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO operators (email, name, password_hash)
             VALUES ('second@example.com', 'Sam Carter', $1)",
            &[&password::hash(PASSWORD).expect("hash")],
        )
        .await
        .expect("a second operator");
    let second = operators::sign_in(database, "second@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let administrator = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let by = Actor::Operator(&operator);

    assert_eq!(
        accounts::change_password(
            database,
            by,
            &current.token,
            &password_change("not the password", NEW_PASSWORD)
        )
        .await
        .expect("checked"),
        PasswordChanged::WrongCurrentPassword
    );
    assert!(matches!(
        accounts::change_password(
            database,
            by,
            &current.token,
            &password_change(PASSWORD, "short")
        )
        .await,
        Err(Error::Invalid(message)) if message.contains("at least 12 characters")
    ));
    assert_eq!(
        accounts::change_password(
            database,
            by,
            &second.token,
            &password_change(PASSWORD, NEW_PASSWORD)
        )
        .await
        .expect("checked"),
        PasswordChanged::WrongCurrentPassword
    );
    assert!(operator_signed_in(&test, &laptop.token).await);
    assert_eq!(
        latest_entry(&test, AuditScope::Everything).await.action,
        "invite.accepted"
    );

    assert_eq!(
        accounts::change_password(
            database,
            by,
            &current.token,
            &password_change(PASSWORD, NEW_PASSWORD)
        )
        .await
        .expect("changed"),
        PasswordChanged::Changed
    );
    assert!(operator_signed_in(&test, &current.token).await);
    assert!(!operator_signed_in(&test, &laptop.token).await);
    assert!(operator_signed_in(&test, &second.token).await);
    assert!(user_signed_in(&test, &tenant, &administrator.token).await);
    assert!(
        operators::sign_in(database, "operator@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_none()
    );
    assert!(
        operators::sign_in(database, "operator@example.com", NEW_PASSWORD, now())
            .await
            .expect("sign in")
            .is_some()
    );
    assert!(
        operators::sign_in(database, "second@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_some()
    );

    // An operator's change belongs to the system, not to an organisation.
    let entry = latest_entry(&test, AuditScope::Everything).await;
    assert_eq!(
        (
            entry.action.as_str(),
            entry.subject.as_str(),
            entry.actor.as_str()
        ),
        ("password.changed", "operator@example.com", "Robin Hale")
    );
    assert_eq!(entry.actor_kind, audit::ActorKind::Operator);
    assert_eq!(entry.organisation_id, None);
    assert!(no_password_is_logged(&test).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_forgotten_password_is_reset_for_one_user_and_every_way_in_the_old_one_opened_ends() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    let other = other_organisation(&test, &issuer).await;

    // The administrator has two-step sign-in on, is signed in on two devices, is half way through
    // signing in on a third and is adding a passkey. A colleague in the same organisation and the same
    // address's account in another organisation are signed in too.
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let enrolled_in = session_token(&test, by).await;
    turn_on(&test, by, &enrolled_in).await;
    let phone = sessions::start(database, &user).await.expect("session");
    let laptop = sessions::start(database, &user).await.expect("session");
    pending_administrator(&test, &tenant).await;
    registration_options(&test, by, "office.test").await;
    let connection = database.get().await.expect("connection");
    let colleague: String = connection
        .query_one(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, 'colleague@example.com', 'Sam Carter', $2, 'admin') RETURNING id::text",
            &[&tenant.as_str(), &password::hash(PASSWORD).expect("hash")],
        )
        .await
        .expect("a colleague")
        .get(0);
    connection
        .execute(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, 'visitor@example.com', 'Kim Lee', $2, 'admin')",
            &[&other.as_str(), &password::hash(PASSWORD).expect("hash")],
        )
        .await
        .expect("a user of the other organisation");
    drop(connection);
    let colleague = sessions::start(database, &UserId::new(colleague))
        .await
        .expect("session");
    let elsewhere = sessions::sign_in(database, &other, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    assert_eq!(
        rows_of(&test, "pending_sign_ins", "user_id", user.as_str()).await,
        1
    );
    assert_eq!(
        rows_of(&test, "passkey_ceremonies", "user_id", user.as_str()).await,
        1
    );
    let before = latest_entry(&test, AuditScope::Everything).await;

    // An address with no account in the organisation, another organisation's user, an operator's address
    // asked for as a user's and a user's asked for as an operator's find nobody, and change nothing.
    for nobody in [
        ResetFor::User {
            tenant: &tenant,
            email: "nobody@example.com",
        },
        ResetFor::User {
            tenant: &tenant,
            email: "visitor@example.com",
        },
        ResetFor::User {
            tenant: &tenant,
            email: "operator@example.com",
        },
        ResetFor::Operator {
            email: "admin@example.com",
        },
    ] {
        assert!(
            accounts::reset_password(database, nobody)
                .await
                .expect("looked up")
                .is_none()
        );
    }
    assert!(user_signed_in(&test, &tenant, &laptop.token).await);
    assert_eq!(
        latest_entry(&test, AuditScope::Everything).await.id,
        before.id
    );

    // The address is found as sign-in finds it, whatever its case and the spaces around it.
    let reset = accounts::reset_password(
        database,
        ResetFor::User {
            tenant: &tenant,
            email: " Admin@Example.com ",
        },
    )
    .await
    .expect("reset")
    .expect("the administrator");
    assert_eq!(reset.email, "admin@example.com");
    assert!(reset.second_factor);
    assert_eq!(reset.password.chars().count(), 24);
    assert!(password::check_strength(&reset.password).is_ok());

    // The reset is logged under the account, in its organisation only, with no password in it.
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(
        (
            entry.action.as_str(),
            entry.subject.as_str(),
            entry.actor.as_str()
        ),
        ("password.reset", "admin@example.com", "Alex Morgan")
    );
    assert_eq!(entry.actor_kind, audit::ActorKind::User);
    assert_ne!(
        latest_entry(&test, AuditScope::Tenant(&other)).await.action,
        "password.reset"
    );
    assert!(none_is_logged(&test, &[reset.password.as_str()]).await);

    // Every session of the account has ended, and so have its pending sign-in and the passkey it was
    // adding: each was proven with the password that was forgotten.
    assert!(!user_signed_in(&test, &tenant, &phone.token).await);
    assert!(!user_signed_in(&test, &tenant, &laptop.token).await);
    for table in ["sessions", "pending_sign_ins", "passkey_ceremonies"] {
        assert_eq!(
            rows_of(&test, table, "user_id", user.as_str()).await,
            0,
            "{table}"
        );
    }
    // Everyone else's are untouched.
    assert!(user_signed_in(&test, &tenant, &colleague.token).await);
    assert!(user_signed_in(&test, &other, &elsewhere.token).await);
    assert!(
        sessions::sign_in(database, &other, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_some()
    );
    // The forgotten password no longer signs in. The new one does, and the authenticator app is still
    // asked for.
    assert!(
        sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_none()
    );
    pending_of(
        sessions::sign_in(
            database,
            &tenant,
            "admin@example.com",
            &reset.password,
            now(),
        )
        .await
        .expect("sign in"),
    );
    assert!(status_of(&test, by).await.enabled);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_forgotten_operator_password_is_reset_and_only_that_operators_ways_in_end() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;

    // The operator is signed in on two devices and is adding a passkey; a second operator and the
    // organisation's administrator are signed in too.
    let operator = the_operator(&test).await;
    let by = Actor::Operator(&operator);
    let desk = operators::start_session(database, &operator.operator_id)
        .await
        .expect("session");
    let laptop = operators::start_session(database, &operator.operator_id)
        .await
        .expect("session");
    registration_options(&test, by, "pbx.test").await;
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO operators (email, name, password_hash)
             VALUES ('second@example.com', 'Sam Carter', $1)",
            &[&password::hash(PASSWORD).expect("hash")],
        )
        .await
        .expect("a second operator");
    let second = operators::sign_in(database, "second@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let administrator = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let operator_id = operator.operator_id.as_str();
    assert_eq!(
        rows_of(
            &test,
            "operator_passkey_ceremonies",
            "operator_id",
            operator_id
        )
        .await,
        1
    );
    let before = latest_entry(&test, AuditScope::Everything).await;

    assert!(
        accounts::reset_password(
            database,
            ResetFor::Operator {
                email: "nobody@example.com"
            }
        )
        .await
        .expect("looked up")
        .is_none()
    );
    assert_eq!(
        latest_entry(&test, AuditScope::Everything).await.id,
        before.id
    );

    let reset = accounts::reset_password(
        database,
        ResetFor::Operator {
            email: "operator@example.com",
        },
    )
    .await
    .expect("reset")
    .expect("the operator");
    assert_eq!(reset.email, "operator@example.com");
    assert!(!reset.second_factor);

    // An operator's reset belongs to the system, not to an organisation.
    let entry = latest_entry(&test, AuditScope::Everything).await;
    assert_eq!(
        (
            entry.action.as_str(),
            entry.subject.as_str(),
            entry.actor.as_str()
        ),
        ("password.reset", "operator@example.com", "Robin Hale")
    );
    assert_eq!(entry.actor_kind, audit::ActorKind::Operator);
    assert_eq!(entry.organisation_id, None);
    assert!(none_is_logged(&test, &[reset.password.as_str()]).await);

    assert!(!operator_signed_in(&test, &desk.token).await);
    assert!(!operator_signed_in(&test, &laptop.token).await);
    for table in ["operator_sessions", "operator_passkey_ceremonies"] {
        assert_eq!(
            rows_of(&test, table, "operator_id", operator_id).await,
            0,
            "{table}"
        );
    }
    assert!(operator_signed_in(&test, &second.token).await);
    assert!(user_signed_in(&test, &tenant, &administrator.token).await);
    assert!(
        operators::sign_in(database, "operator@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_none()
    );
    assert!(
        operators::sign_in(database, "operator@example.com", &reset.password, now())
            .await
            .expect("sign in")
            .is_some()
    );
    assert!(
        operators::sign_in(database, "second@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .is_some()
    );
    test.finish().await.expect("cleanup");
}

/// The master key these tests seal authenticator apps' secrets under.
fn master_key() -> MasterKey {
    MasterKey::new([0x5a; 32])
}

/// A secret as an authenticator app reads it from base32 text: RFC 4648's alphabet, five bits a
/// character.
fn from_base32(text: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut held = 0;
    let mut bytes = Vec::new();
    for character in text.trim_end_matches('=').bytes() {
        let value = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            .iter()
            .position(|letter| *letter == character)
            .expect("a base32 character");
        bits = (bits << 5) | u32::try_from(value).unwrap();
        held += 5;
        if held >= 8 {
            held -= 8;
            bytes.push(u8::try_from((bits >> held) & 0xff).unwrap());
        }
    }
    bytes
}

/// The code an authenticator app holding `secret` shows at `at`.
fn code_at(secret: &[u8], at: jiff::Timestamp) -> String {
    totp::code(secret, totp::step_at(at).unwrap())
}

/// The session a completed second step started.
fn completed(completion: Completion) -> NewSession {
    match completion {
        Completion::SignedIn(session) => session,
        Completion::WrongCode => panic!("the code was refused"),
        Completion::SignInAgain => panic!("the pending sign-in was gone"),
        Completion::Locked { .. } => panic!("the second factor was locked"),
    }
}

/// The pending sign-in's token a right password starts for an account with a second factor on.
fn pending_of(signed_in: Option<SignedIn>) -> String {
    match signed_in {
        Some(SignedIn::SecondFactor(pending)) => pending.pending,
        Some(SignedIn::Session(_)) => panic!("signed in without the second factor"),
        None => panic!("the password was refused"),
    }
}

/// A pending sign-in of the administrator `set_up` invited, started at `now`.
async fn pending_administrator(test: &TestDatabase, tenant: &TenantId) -> String {
    pending_administrator_at(test, tenant, now()).await
}

/// A pending sign-in of the administrator `set_up` invited, started at `at`.
async fn pending_administrator_at(
    test: &TestDatabase,
    tenant: &TenantId,
    at: jiff::Timestamp,
) -> String {
    pending_of(
        sessions::sign_in(&test.database, tenant, "admin@example.com", PASSWORD, at)
            .await
            .expect("sign in"),
    )
}

/// The administrator `set_up` invited, and the session they signed in with.
async fn administrator_session(
    test: &TestDatabase,
    tenant: &TenantId,
) -> (sessions::SessionUser, NewSession) {
    let session = sessions::sign_in(&test.database, tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let user = sessions::user(&test.database, tenant, &session.token)
        .await
        .expect("session")
        .expect("a user");
    (user, session)
}

/// Complete a user's pending sign-in with the tests' master key.
async fn complete_user(
    test: &TestDatabase,
    tenant: &TenantId,
    pending: &str,
    step: SecondStep<'_>,
    at: jiff::Timestamp,
) -> Completion {
    second_factor::complete_user_sign_in(
        &test.database,
        Some(&master_key()),
        tenant,
        pending,
        step,
        at,
    )
    .await
    .expect("completion")
}

/// Complete an operator's pending sign-in with the tests' master key.
async fn complete_operator(
    test: &TestDatabase,
    pending: &str,
    step: SecondStep<'_>,
    at: jiff::Timestamp,
) -> Completion {
    second_factor::complete_operator_sign_in(&test.database, Some(&master_key()), pending, step, at)
        .await
        .expect("completion")
}

/// Turn `account`'s second factor on at `now`, from its session `token`, as its owner does with an app:
/// the secret the app holds and the recovery codes.
async fn turn_on(test: &TestDatabase, account: Actor<'_>, token: &str) -> (Vec<u8>, Vec<String>) {
    let key = master_key();
    let enrolment = second_factor::start_enrolment(&test.database, Some(&key), account, now())
        .await
        .expect("enrolment");
    let secret = from_base32(&enrolment.secret);
    match second_factor::confirm_enrolment(
        &test.database,
        Some(&key),
        account,
        token,
        &code_at(&secret, now()),
        now(),
    )
    .await
    .expect("confirmation")
    {
        Confirmation::Confirmed(codes) => (secret, codes.recovery_codes),
        Confirmation::WrongCode => panic!("the app's own code was refused"),
    }
}

async fn status_of(test: &TestDatabase, account: Actor<'_>) -> Status {
    second_factor::status(&test.database, account)
        .await
        .expect("status")
}

/// How many rows of `table` belong to the account with `id` in `column`.
async fn rows_of(test: &TestDatabase, table: &str, column: &str, id: &str) -> i64 {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            &format!("SELECT count(*) FROM {table} WHERE {column} = $1::text::uuid"),
            &[&id],
        )
        .await
        .expect("count")
        .get(0)
}

/// Whether no entry anywhere in the audit log carries any of `secrets`, a recovery code with or without
/// its dashes included.
async fn none_is_logged(test: &TestDatabase, secrets: &[&str]) -> bool {
    let entries: Vec<String> = audit::list(&test.database, AuditScope::Everything, None, 100)
        .await
        .expect("audit log")
        .iter()
        .map(|entry| format!("{entry:?}"))
        .collect();
    secrets.iter().all(|secret| {
        let bare = secret.replace('-', "");
        entries
            .iter()
            .all(|entry| !entry.contains(secret) && !entry.contains(&bare))
    })
}

#[tokio::test]
async fn a_user_turns_a_second_factor_on_with_a_code_from_the_app_and_off_with_the_password() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let key = master_key();
    let (administrator, current) = administrator_session(&test, &tenant).await;
    let (_, laptop) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    assert_eq!(
        status_of(&test, account).await,
        Status {
            enabled: false,
            recovery_codes_left: 0
        }
    );

    // Enrolment shows the secret as base32 and as a link naming the organisation and the address.
    let first = second_factor::start_enrolment(database, Some(&key), account, now())
        .await
        .expect("enrolment");
    assert_eq!(first.secret.len(), 32);
    assert_eq!(
        first.uri,
        format!(
            "otpauth://totp/Example%20Office:admin%40example.com?secret={}&issuer=Example%20Office&algorithm=SHA1&digits=6&period=30",
            first.secret
        )
    );
    let first_secret = from_base32(&first.secret);
    assert_eq!(first_secret.len(), 20);

    // Starting again replaces the unconfirmed secret. What is stored is sealed for its row alone.
    let enrolment = second_factor::start_enrolment(database, Some(&key), account, now())
        .await
        .expect("enrolment");
    assert_ne!(enrolment.secret, first.secret);
    let secret = from_base32(&enrolment.secret);
    let row = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT secret, confirmed_at IS NULL, (SELECT count(*) FROM second_factors)
             FROM second_factors WHERE user_id = $1::text::uuid",
            &[&user.as_str()],
        )
        .await
        .expect("the stored factor");
    let sealed: Vec<u8> = row.get(0);
    assert!(row.get::<_, bool>(1), "not confirmed yet");
    assert_eq!(row.get::<_, i64>(2), 1);
    assert!(!sealed.windows(secret.len()).any(|window| window == secret));
    assert_eq!(
        seal::open(
            &key,
            &Context::new("second_factors", "secret", user.as_str()),
            &sealed
        )
        .expect("opens where it is stored"),
        secret
    );
    assert!(
        seal::open(
            &key,
            &Context::new("operator_second_factors", "secret", user.as_str()),
            &sealed
        )
        .is_err()
    );

    // Until a code confirms it the factor is off, and the password alone signs in.
    assert!(!status_of(&test, account).await.enabled);
    assert!(matches!(
        sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
        Some(SignedIn::Session(_))
    ));
    for wrong in [code_at(&first_secret, now()), "12345".to_owned()] {
        assert!(matches!(
            second_factor::confirm_enrolment(
                database,
                Some(&key),
                account,
                &current.token,
                &wrong,
                now()
            )
            .await
            .expect("checked"),
            Confirmation::WrongCode
        ));
    }
    let Confirmation::Confirmed(codes) = second_factor::confirm_enrolment(
        database,
        Some(&key),
        account,
        &current.token,
        &code_at(&secret, now()),
        now(),
    )
    .await
    .expect("confirmed") else {
        panic!("the app's code was refused");
    };
    let codes = codes.recovery_codes;
    assert_eq!(codes.len(), 10);
    assert_eq!(
        codes
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        10
    );

    // The session it was confirmed in goes on; the account's other sessions end.
    assert!(user_signed_in(&test, &tenant, &current.token).await);
    assert!(!user_signed_in(&test, &tenant, &laptop.token).await);
    assert_eq!(
        status_of(&test, account).await,
        Status {
            enabled: true,
            recovery_codes_left: 10
        }
    );
    assert!(matches!(
        second_factor::start_enrolment(database, Some(&key), account, now()).await,
        Err(Error::Conflict(_))
    ));

    // A right password now starts a pending sign-in for five minutes, not a session.
    let pending = match sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
    {
        Some(SignedIn::SecondFactor(pending)) => pending,
        _ => panic!("no second step was asked for"),
    };
    assert_eq!(pending.pending.len(), 64);
    assert_eq!(pending.expires_at, later(300));

    // Turning it off takes the password, and takes the codes and the pending sign-in with it.
    assert!(matches!(
        second_factor::disable(database, account, &current.token, "not the password")
            .await
            .expect("checked"),
        PasswordChecked::WrongPassword
    ));
    assert!(status_of(&test, account).await.enabled);
    assert!(matches!(
        second_factor::disable(database, account, &current.token, PASSWORD)
            .await
            .expect("turned off"),
        PasswordChecked::Done(())
    ));
    assert_eq!(
        status_of(&test, account).await,
        Status {
            enabled: false,
            recovery_codes_left: 0
        }
    );
    for table in ["second_factors", "recovery_codes", "pending_sign_ins"] {
        assert_eq!(
            rows_of(&test, table, "user_id", user.as_str()).await,
            0,
            "{table}"
        );
    }
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending.pending,
            SecondStep::Code(&code_at(&secret, later(30))),
            now()
        )
        .await,
        Completion::SignInAgain
    ));
    assert!(matches!(
        sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
        Some(SignedIn::Session(_))
    ));
    assert!(matches!(
        second_factor::disable(database, account, &current.token, PASSWORD).await,
        Err(Error::Conflict(_))
    ));

    // Both changes are in the organisation's log under the administrator, and no secret or code is.
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 2)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str, &str)> = log
        .iter()
        .map(|entry| {
            (
                entry.action.as_str(),
                entry.subject.as_str(),
                entry.actor.as_str(),
            )
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("second_factor.disabled", "admin@example.com", "Alex Morgan"),
            ("second_factor.enabled", "admin@example.com", "Alex Morgan"),
        ]
    );
    let mut secrets = vec![first.secret.as_str(), enrolment.secret.as_str()];
    secrets.extend(codes.iter().map(String::as_str));
    assert!(none_is_logged(&test, &secrets).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_code_signs_in_once_and_only_from_the_step_before_to_the_step_after() {
    let (test, tenant, _user) = set_up().await;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let (secret, _) = turn_on(&test, Actor::User(&administrator), &session.token).await;
    // `now` starts a step: later(30) is the next one, later(-60) two before.

    // The code that confirmed the app has been used, and a code two steps away is too far.
    let pending = pending_administrator(&test, &tenant).await;
    for wrong in [
        code_at(&secret, now()),
        code_at(&secret, later(60)),
        code_at(&secret, later(-60)),
    ] {
        assert!(matches!(
            complete_user(&test, &tenant, &pending, SecondStep::Code(&wrong), now()).await,
            Completion::WrongCode
        ));
    }
    // The next step's code signs in.
    let signed_in = completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::Code(&code_at(&secret, later(30))),
            now(),
        )
        .await,
    );
    assert!(user_signed_in(&test, &tenant, &signed_in.token).await);

    // That step is used now, and so is every step before it.
    let pending = pending_administrator(&test, &tenant).await;
    for wrong in [code_at(&secret, later(30)), code_at(&secret, now())] {
        assert!(matches!(
            complete_user(
                &test,
                &tenant,
                &pending,
                SecondStep::Code(&wrong),
                later(30)
            )
            .await,
            Completion::WrongCode
        ));
    }
    // A step later, the current step's code signs in.
    completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::Code(&code_at(&secret, later(60))),
            later(60),
        )
        .await,
    );
    // And the step before the current one does too.
    let pending = pending_administrator(&test, &tenant).await;
    completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::Code(&code_at(&secret, later(120))),
            later(150),
        )
        .await,
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_recovery_code_signs_in_once_and_new_codes_replace_the_old_ones() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let (secret, codes) = turn_on(&test, account, &session.token).await;

    let pending = pending_administrator(&test, &tenant).await;
    let signed_in = completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[0]),
            now(),
        )
        .await,
    );
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 9);
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(
        (entry.action.as_str(), entry.subject.as_str()),
        ("recovery_code.used", "admin@example.com")
    );

    // Once used, a code is wrong. Without its dashes, in capitals and with spaces, another still works.
    let pending = pending_administrator(&test, &tenant).await;
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[0]),
            now()
        )
        .await,
        Completion::WrongCode
    ));
    let typed = codes[1].replace('-', " ").to_uppercase();
    completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&typed),
            now(),
        )
        .await,
    );
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 8);

    // Only each code's SHA-256 is kept.
    let connection = database.get().await.expect("connection");
    let stored: Vec<Vec<u8>> = connection
        .query(
            "SELECT code_hash FROM recovery_codes WHERE user_id = $1::text::uuid",
            &[&user.as_str()],
        )
        .await
        .expect("codes")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(stored.len(), 10);
    for code in &codes {
        let digits = code.replace('-', "");
        assert!(stored.contains(&password::token_hash(&digits)), "{code}");
        let found: i64 = connection
            .query_one(
                "SELECT count(*) FROM recovery_codes
                 WHERE strpos(encode(code_hash, 'hex'), $1) > 0 OR strpos(encode(code_hash, 'escape'), $1) > 0",
                &[&digits],
            )
            .await
            .expect("search")
            .get(0);
        assert_eq!(found, 0, "{code} is kept as it is");
    }
    drop(connection);

    // New codes take the password, and the old ones stop working.
    assert!(matches!(
        second_factor::regenerate_recovery_codes(
            database,
            account,
            &signed_in.token,
            "not the password"
        )
        .await
        .expect("checked"),
        PasswordChecked::WrongPassword
    ));
    let PasswordChecked::Done(renewed) =
        second_factor::regenerate_recovery_codes(database, account, &signed_in.token, PASSWORD)
            .await
            .expect("regenerated")
    else {
        panic!("the password was refused");
    };
    let renewed = renewed.recovery_codes;
    assert_eq!(renewed.len(), 10);
    assert!(renewed.iter().all(|code| !codes.contains(code)));
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 10);
    let pending = pending_administrator(&test, &tenant).await;
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[2]),
            now()
        )
        .await,
        Completion::WrongCode
    ));
    completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&renewed[0]),
            now(),
        )
        .await,
    );

    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 5)
        .await
        .expect("audit log");
    let actions: Vec<&str> = log.iter().map(|entry| entry.action.as_str()).collect();
    assert_eq!(
        actions,
        vec![
            "recovery_code.used",
            "recovery_codes.regenerated",
            "recovery_code.used",
            "recovery_code.used",
            "second_factor.enabled",
        ]
    );
    let secret = totp::base32(&secret);
    let mut secrets = vec![secret.as_str()];
    secrets.extend(codes.iter().chain(&renewed).map(String::as_str));
    assert!(none_is_logged(&test, &secrets).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_pending_sign_in_ends_after_five_minutes_or_five_wrong_codes() {
    let (test, tenant, user) = set_up().await;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let (_, codes) = turn_on(&test, account, &session.token).await;

    // Five minutes after the password, a right code is too late and the pending sign-in is gone. The
    // code is not used up by it.
    let pending = pending_administrator(&test, &tenant).await;
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[0]),
            later(300)
        )
        .await,
        Completion::SignInAgain
    ));
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[0]),
            now()
        )
        .await,
        Completion::SignInAgain
    ));
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 10);
    // A moment before, it completes.
    let pending = pending_administrator(&test, &tenant).await;
    completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[0]),
            later(299),
        )
        .await,
    );

    // Four wrong codes are each answered as wrong. The fifth ends the pending sign-in, and after it
    // even a right code is refused, and not used up.
    let pending = pending_administrator(&test, &tenant).await;
    for attempt in 1..=4 {
        let wrong = if attempt % 2 == 0 {
            SecondStep::Code("not a code")
        } else {
            SecondStep::RecoveryCode("0000-0000-0000-0000")
        };
        assert!(
            matches!(
                complete_user(&test, &tenant, &pending, wrong, now()).await,
                Completion::WrongCode
            ),
            "attempt {attempt}"
        );
    }
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::Code("not a code"),
            now()
        )
        .await,
        Completion::SignInAgain
    ));
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::RecoveryCode(&codes[1]),
            now()
        )
        .await,
        Completion::SignInAgain
    ));
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 9);
    assert_eq!(
        rows_of(&test, "pending_sign_ins", "user_id", user.as_str()).await,
        0
    );

    // An expired pending sign-in left behind is cleared when the next one starts.
    pending_administrator(&test, &tenant).await;
    pending_of(
        sessions::sign_in(
            &test.database,
            &tenant,
            "admin@example.com",
            PASSWORD,
            later(600),
        )
        .await
        .expect("sign in"),
    );
    assert_eq!(
        rows_of(&test, "pending_sign_ins", "user_id", user.as_str()).await,
        1
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn without_the_master_key_nothing_is_enrolled_and_an_enrolled_account_cannot_finish_signing_in()
 {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);

    let refused = second_factor::start_enrolment(database, None, account, now()).await;
    let Err(error @ Error::MasterKeyMissing) = refused else {
        panic!("enrolled without a master key");
    };
    assert!(
        error.to_string().contains("the master key is missing"),
        "{error}"
    );
    assert_eq!(
        rows_of(&test, "second_factors", "user_id", user.as_str()).await,
        0
    );

    // Signing in to an enrolled account needs no key until the second step, and that step fails closed:
    // neither a code nor a recovery code gets in, and neither is counted or used up.
    let (secret, codes) = turn_on(&test, account, &session.token).await;
    let pending = pending_administrator(&test, &tenant).await;
    let code = code_at(&secret, later(30));
    for step in [SecondStep::Code(&code), SecondStep::RecoveryCode(&codes[0])] {
        assert!(matches!(
            second_factor::complete_user_sign_in(database, None, &tenant, &pending, step, now())
                .await,
            Err(Error::MasterKeyMissing)
        ));
    }
    assert!(matches!(
        second_factor::confirm_enrolment(database, None, account, &session.token, &code, now())
            .await,
        Err(Error::MasterKeyMissing)
    ));
    let failed: i32 = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT failed_attempts FROM pending_sign_ins WHERE user_id = $1::text::uuid",
            &[&user.as_str()],
        )
        .await
        .expect("still pending")
        .get(0);
    assert_eq!(failed, 0);
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 10);

    // Under another key the secret does not open, and the error names both keys.
    let other = MasterKey::new([0xa5; 32]);
    match second_factor::complete_user_sign_in(
        database,
        Some(&other),
        &tenant,
        &pending,
        SecondStep::Code(&code),
        now(),
    )
    .await
    {
        Err(Error::Corrupt { reason, .. }) => {
            assert!(reason.contains(&master_key().id().to_string()), "{reason}");
            assert!(reason.contains(&other.id().to_string()), "{reason}");
        }
        _ => panic!("a secret opened under another key"),
    }

    // With the key back, the same pending sign-in completes.
    completed(complete_user(&test, &tenant, &pending, SecondStep::Code(&code), now()).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operators_second_factor_signs_the_operator_in_and_belongs_to_no_organisation() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let key = master_key();
    let current = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let operator = operators::session_operator(database, &current.token)
        .await
        .expect("session")
        .expect("an operator");
    let account = Actor::Operator(&operator);

    let enrolment = second_factor::start_enrolment(database, Some(&key), account, now())
        .await
        .expect("enrolment");
    assert!(
        enrolment
            .uri
            .starts_with("otpauth://totp/SIPhon%20PBX:operator%40example.com?secret="),
        "{}",
        enrolment.uri
    );
    let secret = from_base32(&enrolment.secret);
    let Confirmation::Confirmed(codes) = second_factor::confirm_enrolment(
        database,
        Some(&key),
        account,
        &current.token,
        &code_at(&secret, now()),
        now(),
    )
    .await
    .expect("confirmed") else {
        panic!("the app's code was refused");
    };
    let codes = codes.recovery_codes;
    let sealed: Vec<u8> = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT secret FROM operator_second_factors WHERE operator_id = $1::text::uuid",
            &[&operator.operator_id.as_str()],
        )
        .await
        .expect("the stored factor")
        .get(0);
    assert_eq!(
        seal::open(
            &key,
            &Context::new(
                "operator_second_factors",
                "secret",
                operator.operator_id.as_str()
            ),
            &sealed
        )
        .expect("opens where it is stored"),
        secret
    );

    // The administrator, whose password is the same text, still signs in with the password alone.
    assert!(matches!(
        sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
        Some(SignedIn::Session(_))
    ));

    // An operator's pending sign-in is no organisation's, and a code completes it at the operator's.
    let pending = pending_of(
        operators::sign_in(database, "operator@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
    );
    let code = code_at(&secret, later(30));
    assert!(matches!(
        complete_user(&test, &tenant, &pending, SecondStep::Code(&code), now()).await,
        Completion::SignInAgain
    ));
    let signed_in =
        completed(complete_operator(&test, &pending, SecondStep::Code(&code), now()).await);
    assert!(operator_signed_in(&test, &signed_in.token).await);
    // Nor is a user's pending sign-in an operator's.
    let (administrator, administrator_session) = administrator_session(&test, &tenant).await;
    turn_on(
        &test,
        Actor::User(&administrator),
        &administrator_session.token,
    )
    .await;
    let users_pending = pending_administrator(&test, &tenant).await;
    assert!(matches!(
        complete_operator(
            &test,
            &users_pending,
            SecondStep::RecoveryCode(&codes[0]),
            now()
        )
        .await,
        Completion::SignInAgain
    ));

    let pending = pending_of(
        operators::sign_in(database, "operator@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
    );
    completed(complete_operator(&test, &pending, SecondStep::RecoveryCode(&codes[0]), now()).await);
    assert!(matches!(
        second_factor::regenerate_recovery_codes(database, account, &signed_in.token, PASSWORD)
            .await
            .expect("regenerated"),
        PasswordChecked::Done(_)
    ));
    assert!(matches!(
        second_factor::disable(database, account, &signed_in.token, PASSWORD)
            .await
            .expect("turned off"),
        PasswordChecked::Done(())
    ));
    assert!(matches!(
        operators::sign_in(database, "operator@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
        Some(SignedIn::Session(_))
    ));

    // The operator's changes belong to the system: in the whole log, in no organisation's.
    let log = audit::list(database, AuditScope::Everything, None, 5)
        .await
        .expect("audit log");
    let operators_entries: Vec<(&str, Option<&TenantId>, audit::ActorKind)> = log
        .iter()
        .filter(|entry| entry.actor == "Robin Hale")
        .map(|entry| {
            (
                entry.action.as_str(),
                entry.organisation_id.as_ref(),
                entry.actor_kind,
            )
        })
        .collect();
    assert_eq!(
        operators_entries,
        vec![
            ("second_factor.disabled", None, audit::ActorKind::Operator),
            (
                "recovery_codes.regenerated",
                None,
                audit::ActorKind::Operator
            ),
            ("recovery_code.used", None, audit::ActorKind::Operator),
            ("second_factor.enabled", None, audit::ActorKind::Operator),
        ]
    );
    assert!(
        audit::list(database, AuditScope::Tenant(&tenant), None, 50)
            .await
            .expect("audit log")
            .iter()
            .all(|entry| entry.actor_kind == audit::ActorKind::User
                || !entry.action.contains("second_factor"))
    );
    let mut secrets = vec![enrolment.secret.as_str()];
    secrets.extend(codes.iter().map(String::as_str));
    assert!(none_is_logged(&test, &secrets).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn another_organisations_account_and_its_sign_ins_are_untouched_by_a_second_factor() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    // The same address has an account with the same password in a second organisation.
    let other = tenants::create(database, &issuer, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    hostnames::add(
        database,
        &issuer,
        &other,
        &Hostname::parse("other.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    let invite = invites::issue(database, &other, "admin@example.com", &issuer)
        .await
        .expect("invite");
    invites::accept(
        database,
        &other,
        &invite.token,
        &TenantSetup {
            organisation: amsterdam("Other Office"),
            administrator: InvitedAdministrator {
                name: "Alex Morgan".to_owned(),
                password: PASSWORD.to_owned(),
            },
            extensions: None,
        },
    )
    .await
    .expect("accept");

    let (administrator, session) = administrator_session(&test, &tenant).await;
    let (secret, _) = turn_on(&test, Actor::User(&administrator), &session.token).await;
    let (elsewhere, elsewhere_session) = administrator_session(&test, &other).await;
    assert!(!status_of(&test, Actor::User(&elsewhere)).await.enabled);
    assert!(user_signed_in(&test, &other, &elsewhere_session.token).await);

    // The office's pending sign-in is not found on the other organisation's behalf, and trying it there
    // counts nothing against it.
    let pending = pending_administrator(&test, &tenant).await;
    let code = code_at(&secret, later(30));
    for _ in 0..5 {
        assert!(matches!(
            complete_user(
                &test,
                &other,
                &pending,
                SecondStep::Code("not a code"),
                now()
            )
            .await,
            Completion::SignInAgain
        ));
    }
    assert!(matches!(
        complete_user(&test, &other, &pending, SecondStep::Code(&code), now()).await,
        Completion::SignInAgain
    ));
    completed(complete_user(&test, &tenant, &pending, SecondStep::Code(&code), now()).await);

    // The other account's factor is its own: turning it on there and off here leaves the other on.
    let (other_secret, _) = turn_on(&test, Actor::User(&elsewhere), &elsewhere_session.token).await;
    assert_ne!(other_secret, secret);
    let pending = pending_administrator(&test, &tenant).await;
    let fresh = completed(
        complete_user(
            &test,
            &tenant,
            &pending,
            SecondStep::Code(&code_at(&secret, later(60))),
            later(60),
        )
        .await,
    );
    assert!(matches!(
        second_factor::disable(
            database,
            Actor::User(&administrator),
            &fresh.token,
            PASSWORD
        )
        .await
        .expect("turned off"),
        PasswordChecked::Done(())
    ));
    assert!(!status_of(&test, Actor::User(&administrator)).await.enabled);
    assert!(status_of(&test, Actor::User(&elsewhere)).await.enabled);
    let other_pending = pending_of(
        sessions::sign_in(database, &other, "admin@example.com", PASSWORD, now())
            .await
            .expect("sign in"),
    );
    assert!(matches!(
        complete_user(
            &test,
            &tenant,
            &other_pending,
            SecondStep::Code(&code_at(&other_secret, later(30))),
            now()
        )
        .await,
        Completion::SignInAgain
    ));
    completed(
        complete_user(
            &test,
            &other,
            &other_pending,
            SecondStep::Code(&code_at(&other_secret, later(30))),
            now(),
        )
        .await,
    );
    test.finish().await.expect("cleanup");
}

/// What a completion came to, in words a test can compare.
fn outcome(completion: &Completion) -> &'static str {
    match completion {
        Completion::SignedIn(_) => "signed in",
        Completion::WrongCode => "wrong code",
        Completion::SignInAgain => "sign in again",
        Completion::Locked { .. } => "locked",
    }
}

fn outcomes(completions: &[Completion]) -> Vec<&'static str> {
    completions.iter().map(outcome).collect()
}

/// Send `count` wrong codes for the administrator's pending sign-in at `at`, the app's code for an hour
/// later and a recovery code the account never had taking turns; what each came to.
async fn wrong_codes(
    test: &TestDatabase,
    tenant: &TenantId,
    secret: &[u8],
    pending: &str,
    count: usize,
    at: jiff::Timestamp,
) -> Vec<Completion> {
    let far = code_at(
        secret,
        at.checked_add(jiff::SignedDuration::from_secs(3600))
            .unwrap(),
    );
    let mut completions = Vec::new();
    for attempt in 0..count {
        let step = if attempt % 2 == 0 {
            SecondStep::Code(&far)
        } else {
            SecondStep::RecoveryCode("0000-0000-0000-0000")
        };
        completions.push(complete_user(test, tenant, pending, step, at).await);
    }
    completions
}

#[tokio::test]
async fn ten_wrong_codes_in_a_row_lock_the_second_factor_for_fifteen_minutes() {
    let (test, tenant, user) = set_up().await;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let (secret, codes) = turn_on(&test, account, &session.token).await;

    // Ten wrong codes over two pending sign-ins, the most five wrong codes each allow: the first ends
    // after five, and the tenth locks the factor for fifteen minutes and ends the second.
    let first = pending_administrator(&test, &tenant).await;
    assert_eq!(
        outcomes(&wrong_codes(&test, &tenant, &secret, &first, 5, now()).await),
        [
            "wrong code",
            "wrong code",
            "wrong code",
            "wrong code",
            "sign in again"
        ]
    );
    let second = pending_administrator(&test, &tenant).await;
    let answers = wrong_codes(&test, &tenant, &secret, &second, 5, now()).await;
    assert_eq!(
        outcomes(&answers),
        [
            "wrong code",
            "wrong code",
            "wrong code",
            "wrong code",
            "locked"
        ]
    );
    let Some(Completion::Locked { until }) = answers.last() else {
        panic!("not locked");
    };
    assert_eq!(*until, later(900));
    assert_eq!(
        rows_of(&test, "pending_sign_ins", "user_id", user.as_str()).await,
        0
    );
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(
        (entry.action.as_str(), entry.subject.as_str()),
        ("second_factor.locked", "admin@example.com")
    );

    // While it is locked, neither the app's right code nor a recovery code is checked: each ends its
    // pending sign-in, and the recovery code is not used up.
    let right_code = code_at(&secret, later(60));
    for (at, step) in [
        (later(60), SecondStep::Code(&right_code)),
        (later(899), SecondStep::RecoveryCode(&codes[0])),
    ] {
        let pending = pending_administrator_at(&test, &tenant, at).await;
        match complete_user(&test, &tenant, &pending, step, at).await {
            Completion::Locked { until } => assert_eq!(until, later(900)),
            other => panic!("{} while locked", outcome(&other)),
        }
        assert_eq!(
            rows_of(&test, "pending_sign_ins", "user_id", user.as_str()).await,
            0
        );
    }
    assert_eq!(status_of(&test, account).await.recovery_codes_left, 10);

    // Fifteen minutes on, the count has started over: nine wrong codes lock nothing, and the app's code
    // signs in.
    let third = pending_administrator_at(&test, &tenant, later(900)).await;
    assert_eq!(
        outcomes(&wrong_codes(&test, &tenant, &secret, &third, 5, later(900)).await),
        [
            "wrong code",
            "wrong code",
            "wrong code",
            "wrong code",
            "sign in again"
        ]
    );
    let fourth = pending_administrator_at(&test, &tenant, later(900)).await;
    assert_eq!(
        outcomes(&wrong_codes(&test, &tenant, &secret, &fourth, 4, later(900)).await),
        ["wrong code", "wrong code", "wrong code", "wrong code"]
    );
    completed(
        complete_user(
            &test,
            &tenant,
            &fourth,
            SecondStep::Code(&code_at(&secret, later(900))),
            later(900),
        )
        .await,
    );

    // The lock is in the log once, and no code is anywhere in it.
    let locks = audit::list(&test.database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log")
        .iter()
        .filter(|entry| entry.action == "second_factor.locked")
        .count();
    assert_eq!(locks, 1);
    let secret = totp::base32(&secret);
    let mut secrets = vec![secret.as_str(), right_code.as_str()];
    secrets.extend(codes.iter().map(String::as_str));
    assert!(none_is_logged(&test, &secrets).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_right_code_before_the_tenth_wrong_one_starts_the_count_over() {
    let (test, tenant, _user) = set_up().await;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let (secret, _) = turn_on(&test, Actor::User(&administrator), &session.token).await;

    // Nine wrong codes, then the app's right one.
    let first = pending_administrator(&test, &tenant).await;
    assert_eq!(
        outcome(
            wrong_codes(&test, &tenant, &secret, &first, 5, now())
                .await
                .last()
                .unwrap()
        ),
        "sign in again"
    );
    let second = pending_administrator(&test, &tenant).await;
    assert_eq!(
        outcomes(&wrong_codes(&test, &tenant, &secret, &second, 4, now()).await),
        ["wrong code", "wrong code", "wrong code", "wrong code"]
    );
    completed(
        complete_user(
            &test,
            &tenant,
            &second,
            SecondStep::Code(&code_at(&secret, later(30))),
            now(),
        )
        .await,
    );

    // The count starts over from there: nine more wrong codes lock nothing, and the tenth does.
    let third = pending_administrator(&test, &tenant).await;
    assert_eq!(
        outcomes(&wrong_codes(&test, &tenant, &secret, &third, 5, now()).await),
        [
            "wrong code",
            "wrong code",
            "wrong code",
            "wrong code",
            "sign in again"
        ]
    );
    let fourth = pending_administrator(&test, &tenant).await;
    assert_eq!(
        outcomes(&wrong_codes(&test, &tenant, &secret, &fourth, 5, now()).await),
        [
            "wrong code",
            "wrong code",
            "wrong code",
            "wrong code",
            "locked"
        ]
    );
    test.finish().await.expect("cleanup");
}

/// The siphon-pbx the passkey tests run: its operator address is pbx.test, over plain HTTP.
fn public_address() -> PublicAddress {
    PublicAddress::parse("http://pbx.test").unwrap()
}

/// The relying party at `host` of that siphon-pbx.
fn relying_party(host: &str) -> RelyingParty {
    RelyingParty::at(&public_address(), &Hostname::parse(host).unwrap()).unwrap()
}

/// What a finished ceremony that should have succeeded came to.
fn done<T>(finished: Finished<T>) -> T {
    match finished {
        Finished::Done(value) => value,
        Finished::Refused(refusal) => panic!("refused: {refusal}"),
    }
}

/// Why a finished ceremony that should have been refused was.
fn refused<T>(finished: Finished<T>) -> PasskeyRefusal {
    match finished {
        Finished::Done(_) => panic!("not refused"),
        Finished::Refused(refusal) => refusal,
    }
}

/// A new session of `account`, to add a passkey in: adding one is proven by a session of the account and its
/// password.
async fn session_token(test: &TestDatabase, account: Actor<'_>) -> String {
    match account {
        Actor::User(user) => sessions::start(&test.database, &user.user_id).await,
        Actor::Operator(operator) => {
            operators::start_session(&test.database, &operator.operator_id).await
        }
    }
    .expect("a session")
    .token
}

/// The options of adding a passkey to `account` at `host`, started at `now` with the account's password, as
/// the browser gets them.
async fn registration_options(test: &TestDatabase, account: Actor<'_>, host: &str) -> Value {
    let token = session_token(test, account).await;
    match passkeys::start_registration(
        &test.database,
        &relying_party(host),
        account,
        &token,
        PASSWORD,
        now(),
    )
    .await
    .expect("options")
    {
        PasswordChecked::Done(options) => serde_json::to_value(options).unwrap(),
        PasswordChecked::WrongPassword => panic!("the password was refused"),
    }
}

/// The passkey named `name` that the browser's `answer` adds, sent with `password`.
fn new_passkey(name: &str, password: &str, answer: &Value) -> passkeys::NewPasskey {
    passkeys::NewPasskey {
        name: name.to_owned(),
        password: password.to_owned(),
        credential: serde_json::from_value(answer.clone()).unwrap(),
    }
}

/// Finish adding a passkey named `name` to `account` at `host` with `answer` and the account's password, at
/// `at`.
async fn finish_registration_at(
    test: &TestDatabase,
    account: Actor<'_>,
    host: &str,
    name: &str,
    answer: &Value,
    at: jiff::Timestamp,
) -> Finished<passkeys::Passkey> {
    let token = session_token(test, account).await;
    match passkeys::finish_registration(
        &test.database,
        &relying_party(host),
        account,
        &token,
        &new_passkey(name, PASSWORD, answer),
        at,
    )
    .await
    .expect("finished")
    {
        PasswordChecked::Done(finished) => finished,
        PasswordChecked::WrongPassword => panic!("the password was refused"),
    }
}

/// The options of a sign-in that started, as the browser gets them.
fn options_of(start: passkeys::SignInStart) -> Value {
    match start {
        passkeys::SignInStart::Started(options) => serde_json::to_value(options).unwrap(),
        passkeys::SignInStart::TooMany => panic!("too many sign-ins are waiting"),
    }
}

/// Add a passkey named `name`, signing with `algorithm`, to `account` at `host`, made by `authenticator`.
async fn add_passkey(
    test: &TestDatabase,
    authenticator: &mut SoftwareAuthenticator,
    account: Actor<'_>,
    host: &str,
    name: &str,
    algorithm: Algorithm,
) -> passkeys::Passkey {
    let options = registration_options(test, account, host).await;
    let answer = authenticator
        .register(&options, relying_party(host).origin(), algorithm)
        .expect("an answer");
    done(finish_registration_at(test, account, host, name, &answer, now()).await)
}

/// The options of a user's sign-in to `tenant` at `host`, started at `at`.
async fn user_sign_in_options(
    test: &TestDatabase,
    tenant: &TenantId,
    host: &str,
    at: jiff::Timestamp,
) -> Value {
    options_of(
        passkeys::start_user_sign_in(
            &test.database,
            tenant,
            &relying_party(host),
            passkeys::SIGN_IN_CEREMONY_LIMIT,
            at,
        )
        .await
        .expect("options"),
    )
}

/// Finish a user's sign-in to `tenant` at `host` with `answer`, at `at`.
async fn finish_user_sign_in_at(
    test: &TestDatabase,
    tenant: &TenantId,
    host: &str,
    answer: &Value,
    at: jiff::Timestamp,
) -> Finished<NewSession> {
    passkeys::finish_user_sign_in(
        &test.database,
        tenant,
        &relying_party(host),
        &serde_json::from_value(answer.clone()).unwrap(),
        at,
    )
    .await
    .expect("finished")
}

/// A user's whole sign-in to `tenant` at `host` with `authenticator`'s passkey `index`, at `now`.
async fn passkey_sign_in(
    test: &TestDatabase,
    tenant: &TenantId,
    host: &str,
    authenticator: &mut SoftwareAuthenticator,
    index: usize,
) -> Finished<NewSession> {
    let options = user_sign_in_options(test, tenant, host, now()).await;
    let answer = authenticator
        .sign_in_with(index, &options, relying_party(host).origin())
        .expect("an answer");
    finish_user_sign_in_at(test, tenant, host, &answer, now()).await
}

/// An operator's whole sign-in at `host` with `authenticator`'s passkey `index`, at `now`.
async fn operator_passkey_sign_in(
    test: &TestDatabase,
    host: &str,
    authenticator: &mut SoftwareAuthenticator,
    index: usize,
) -> Finished<NewSession> {
    let party = relying_party(host);
    let options = options_of(
        passkeys::start_operator_sign_in(
            &test.database,
            &party,
            passkeys::SIGN_IN_CEREMONY_LIMIT,
            now(),
        )
        .await
        .expect("options"),
    );
    let answer = authenticator
        .sign_in_with(index, &options, party.origin())
        .expect("an answer");
    passkeys::finish_operator_sign_in(
        &test.database,
        &party,
        &serde_json::from_value(answer).unwrap(),
        now(),
    )
    .await
    .expect("finished")
}

/// The signature counter stored for the passkey named `name` in `table`.
async fn stored_count(test: &TestDatabase, table: &str, name: &str) -> i64 {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            &format!("SELECT sign_count FROM {table} WHERE name = $1"),
            &[&name],
        )
        .await
        .expect("the passkey")
        .get(0)
}

/// How many rows `table` has.
async fn rows_in(test: &TestDatabase, table: &str) -> i64 {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .await
        .expect("count")
        .get(0)
}

/// Other Office on other.test, its administrator invited with the same address and password as the
/// office's.
async fn other_organisation(test: &TestDatabase, issuer: &SessionOperator) -> TenantId {
    let database = &test.database;
    let other = tenants::create(database, issuer, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    hostnames::add(
        database,
        issuer,
        &other,
        &Hostname::parse("other.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    let invite = invites::issue(database, &other, "admin@example.com", issuer)
        .await
        .expect("invite");
    invites::accept(
        database,
        &other,
        &invite.token,
        &TenantSetup {
            organisation: amsterdam("Other Office"),
            administrator: InvitedAdministrator {
                name: "Alex Morgan".to_owned(),
                password: PASSWORD.to_owned(),
            },
            extensions: None,
        },
    )
    .await
    .expect("accept");
    other
}

#[tokio::test]
async fn a_user_adds_passkeys_and_signs_in_with_one_without_a_password_or_an_authenticator_code() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    // The account has an authenticator app too, which a passkey does not ask for.
    turn_on(&test, account, &session.token).await;

    let party = relying_party("office.test");
    assert_eq!(party.origin(), "http://office.test");
    let options = registration_options(&test, account, "office.test").await;
    assert_eq!(
        options["rp"],
        json!({ "id": "office.test", "name": "Example Office" })
    );
    assert_eq!(options["user"]["name"], "admin@example.com");
    assert_eq!(options["user"]["displayName"], "Alex Morgan");
    // The user handle is the sixteen bytes of the account's UUID.
    let uuid = user.as_str().replace('-', "");
    let uuid_bytes: Vec<u8> = (0..uuid.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&uuid[index..index + 2], 16).unwrap())
        .collect();
    assert_eq!(
        base64url::decode(options["user"]["id"].as_str().unwrap()),
        Some(uuid_bytes)
    );
    assert_eq!(
        base64url::decode(options["challenge"].as_str().unwrap())
            .unwrap()
            .len(),
        32
    );
    assert_eq!(
        options["pubKeyCredParams"],
        json!([
            { "type": "public-key", "alg": -7 },
            { "type": "public-key", "alg": -8 },
            { "type": "public-key", "alg": -257 }
        ])
    );
    assert_eq!(
        options["authenticatorSelection"],
        json!({ "residentKey": "required", "requireResidentKey": true, "userVerification": "required" })
    );
    assert_eq!(options["attestation"], "none");
    assert_eq!(options["timeout"], 300000);
    assert_eq!(options["excludeCredentials"], json!([]));

    let mut authenticator = SoftwareAuthenticator::default();
    let answer = authenticator
        .register(&options, party.origin(), Algorithm::Es256)
        .expect("an answer");
    let laptop = done(
        finish_registration_at(&test, account, "office.test", " Laptop ", &answer, now()).await,
    );
    assert_eq!(laptop.name, "Laptop");
    assert_eq!(laptop.hostname, "office.test");
    assert_eq!(laptop.created_at, now());
    assert_eq!(laptop.last_used_at, None);

    // Adding another tells the browser to leave out the one the account has.
    let options = registration_options(&test, account, "office.test").await;
    assert_eq!(
        options["excludeCredentials"],
        json!([{
            "type": "public-key",
            "id": base64url::encode(&authenticator.credentials[0].credential_id),
            "transports": ["internal"]
        }])
    );
    // The authenticator that holds it makes no second one; another device does.
    assert!(
        authenticator
            .register(&options, party.origin(), Algorithm::Ed25519)
            .is_err()
    );
    let mut phone_authenticator = SoftwareAuthenticator::default();
    let answer = phone_authenticator
        .register(&options, party.origin(), Algorithm::Ed25519)
        .expect("an answer");
    // Added a second later, so oldest first puts it after the laptop's.
    let phone = done(
        finish_registration_at(&test, account, "office.test", "Phone", &answer, later(1)).await,
    );
    assert_eq!(phone.created_at, later(1));
    assert_eq!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys"),
        vec![laptop.clone(), phone.clone()]
    );

    // Signing in names no passkey: the browser offers the ones it holds for the hostname. Each passkey
    // signs in on its own, with no second step.
    let options = user_sign_in_options(&test, &tenant, "office.test", now()).await;
    assert_eq!(
        options,
        json!({
            "challenge": options["challenge"],
            "timeout": 300000,
            "rpId": "office.test",
            "allowCredentials": [],
            "userVerification": "required"
        })
    );
    for device in [&mut authenticator, &mut phone_authenticator] {
        let options = user_sign_in_options(&test, &tenant, "office.test", later(60)).await;
        let answer = device.sign_in(&options, party.origin()).expect("an answer");
        let signed_in =
            done(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, later(60)).await);
        assert!(user_signed_in(&test, &tenant, &signed_in.token).await);
    }
    let listed = passkeys::list(database, &public_address(), account)
        .await
        .expect("passkeys");
    assert!(
        listed
            .iter()
            .all(|passkey| passkey.last_used_at == Some(later(60)))
    );
    assert_eq!(stored_count(&test, "passkeys", "Laptop").await, 1);

    // Every answered ceremony is gone; the one started and never answered waits out its five minutes.
    assert_eq!(rows_in(&test, "passkey_ceremonies").await, 1);
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 4)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str)> = log
        .iter()
        .map(|entry| (entry.action.as_str(), entry.subject.as_str()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("passkey.signed_in", "Phone"),
            ("passkey.signed_in", "Laptop"),
            ("passkey.added", "Phone"),
            ("passkey.added", "Laptop"),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_passkey_ceremony_is_answered_once_within_five_minutes_and_a_refusal_uses_it_up() {
    let (test, tenant, _user) = set_up().await;
    let (administrator, _) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let party = relying_party("office.test");
    let mut authenticator = SoftwareAuthenticator::default();

    // A registration's answer counts once, however soon it comes again.
    let options = registration_options(&test, account, "office.test").await;
    let answer = authenticator
        .register(&options, party.origin(), Algorithm::Es256)
        .expect("an answer");
    done(
        finish_registration_at(&test, account, "office.test", "Laptop", &answer, later(299)).await,
    );
    assert_eq!(
        refused(
            finish_registration_at(&test, account, "office.test", "Laptop", &answer, now()).await
        ),
        PasskeyRefusal::CeremonyNotFound
    );
    // Five minutes on, a registration's ceremony has expired, and it is gone.
    let options = registration_options(&test, account, "office.test").await;
    let late = SoftwareAuthenticator::default()
        .register(&options, party.origin(), Algorithm::Es256)
        .expect("an answer");
    for at in [later(300), now()] {
        assert_eq!(
            refused(finish_registration_at(&test, account, "office.test", "Late", &late, at).await),
            PasskeyRefusal::CeremonyNotFound
        );
    }
    assert_eq!(
        passkeys::list(&test.database, &public_address(), account)
            .await
            .expect("passkeys")
            .len(),
        1
    );

    // The same for signing in.
    let options = user_sign_in_options(&test, &tenant, "office.test", now()).await;
    let answer = authenticator
        .sign_in_with(0, &options, party.origin())
        .expect("an answer");
    done(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, now()).await);
    assert_eq!(
        refused(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, now()).await),
        PasskeyRefusal::CeremonyNotFound
    );
    let options = user_sign_in_options(&test, &tenant, "office.test", now()).await;
    let answer = authenticator
        .sign_in_with(0, &options, party.origin())
        .expect("an answer");
    assert_eq!(
        refused(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, later(300)).await),
        PasskeyRefusal::CeremonyNotFound
    );

    // An answer refused for its origin uses the ceremony up: the right answer after it finds none.
    let options = user_sign_in_options(&test, &tenant, "office.test", now()).await;
    for (origin, refusal) in [
        (
            "https://office.test",
            PasskeyRefusal::Verification(Refusal::WrongOrigin),
        ),
        ("http://office.test", PasskeyRefusal::CeremonyNotFound),
    ] {
        let answer = authenticator
            .sign_in_with(0, &options, origin)
            .expect("an answer");
        assert_eq!(
            refused(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, now()).await),
            refusal,
            "{origin}"
        );
    }
    // A port the public URL does not have is another origin too.
    let options = user_sign_in_options(&test, &tenant, "office.test", now()).await;
    let answer = authenticator
        .sign_in_with(0, &options, "http://office.test:8080")
        .expect("an answer");
    assert_eq!(
        refused(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, now()).await),
        PasskeyRefusal::Verification(Refusal::WrongOrigin)
    );

    // A registration's challenge does not finish a sign-in.
    let options = registration_options(&test, account, "office.test").await;
    let answer = authenticator
        .sign_in_with(
            0,
            &json!({ "challenge": options["challenge"], "rpId": "office.test" }),
            party.origin(),
        )
        .expect("an answer");
    assert_eq!(
        refused(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, now()).await),
        PasskeyRefusal::CeremonyNotFound
    );
    // Nothing was signed in by any of it but the one right answer, and no challenge is kept in the clear.
    let challenge = base64url::decode(options["challenge"].as_str().unwrap()).unwrap();
    let kept: Vec<Vec<u8>> = test
        .database
        .get()
        .await
        .expect("connection")
        .query("SELECT challenge_hash FROM passkey_ceremonies", &[])
        .await
        .expect("ceremonies")
        .iter()
        .map(|row| row.get(0))
        .collect();
    let challenge_hash = ring::digest::digest(&ring::digest::SHA256, &challenge);
    assert!(kept.contains(&challenge_hash.as_ref().to_vec()));
    assert!(!kept.contains(&challenge));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_passkey_is_not_found_on_another_organisation_or_at_the_operator_address_and_the_reverse()
 {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    let other = other_organisation(&test, &issuer).await;
    let (administrator, _) = administrator_session(&test, &tenant).await;
    let mut office_authenticator = SoftwareAuthenticator::default();
    add_passkey(
        &test,
        &mut office_authenticator,
        Actor::User(&administrator),
        "office.test",
        "Laptop",
        Algorithm::Es256,
    )
    .await;
    assert!(matches!(
        passkey_sign_in(&test, &tenant, "office.test", &mut office_authenticator, 0).await,
        Finished::Done(_)
    ));

    // Signed for the other organisation's hostname, the office's passkey is not among its accounts, though
    // the same address and password have one there; nor among the operators'.
    assert_eq!(
        refused(passkey_sign_in(&test, &other, "other.test", &mut office_authenticator, 0).await),
        PasskeyRefusal::UnknownCredential
    );
    assert_eq!(
        refused(operator_passkey_sign_in(&test, "pbx.test", &mut office_authenticator, 0).await),
        PasskeyRefusal::UnknownCredential
    );
    // A ceremony is started only on its own site.
    for (tenant, host) in [
        (&tenant, "other.test"),
        (&tenant, "pbx.test"),
        (&other, "office.test"),
    ] {
        assert!(
            matches!(
                passkeys::start_user_sign_in(
                    database,
                    tenant,
                    &relying_party(host),
                    passkeys::SIGN_IN_CEREMONY_LIMIT,
                    now()
                )
                .await,
                Err(Error::Invalid(_))
            ),
            "{host}"
        );
    }
    let administrator_token = session_token(&test, Actor::User(&administrator)).await;
    assert!(matches!(
        passkeys::start_registration(
            database,
            &relying_party("other.test"),
            Actor::User(&administrator),
            &administrator_token,
            PASSWORD,
            now()
        )
        .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        passkeys::start_operator_sign_in(
            database,
            &relying_party("office.test"),
            passkeys::SIGN_IN_CEREMONY_LIMIT,
            now()
        )
        .await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        RelyingParty::at(&public_address(), &Hostname::parse("192.0.2.10").unwrap()),
        Err(Error::Invalid(_))
    ));

    // The user handle has to be the passkey's account's.
    for handle in [json!(base64url::encode(&[0; 16])), Value::Null] {
        let options = user_sign_in_options(&test, &tenant, "office.test", now()).await;
        let mut answer = office_authenticator
            .sign_in_with(0, &options, "http://office.test")
            .expect("an answer");
        answer["response"]["userHandle"] = handle;
        assert_eq!(
            refused(finish_user_sign_in_at(&test, &tenant, "office.test", &answer, now()).await),
            PasskeyRefusal::WrongUser
        );
    }

    // An operator's passkey signs in at the operator address, and is not found on an organisation's
    // hostname, nor added there.
    let mut operator_authenticator = SoftwareAuthenticator::default();
    add_passkey(
        &test,
        &mut operator_authenticator,
        Actor::Operator(&issuer),
        "pbx.test",
        "Console key",
        Algorithm::Ed25519,
    )
    .await;
    let signed_in =
        done(operator_passkey_sign_in(&test, "pbx.test", &mut operator_authenticator, 0).await);
    assert!(operator_signed_in(&test, &signed_in.token).await);
    assert_eq!(
        refused(
            passkey_sign_in(
                &test,
                &tenant,
                "office.test",
                &mut operator_authenticator,
                0
            )
            .await
        ),
        PasskeyRefusal::UnknownCredential
    );
    let issuer_token = session_token(&test, Actor::Operator(&issuer)).await;
    assert!(matches!(
        passkeys::start_registration(
            database,
            &relying_party("office.test"),
            Actor::Operator(&issuer),
            &issuer_token,
            PASSWORD,
            now()
        )
        .await,
        Err(Error::Invalid(_))
    ));
    test.finish().await.expect("cleanup");
}

/// Give the organisation `tenant` the hostname `name`, as the operator `issuer`.
async fn add_hostname(
    test: &TestDatabase,
    issuer: &SessionOperator,
    tenant: &TenantId,
    name: &str,
) {
    hostnames::add(
        &test.database,
        issuer,
        tenant,
        &Hostname::parse(name).unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
}

#[tokio::test]
async fn an_organisations_passkeys_are_made_for_its_first_hostname_and_sign_in_on_every_one_of_its_hostnames()
 {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    // office.test came first; annex.test comes after it, though before it by name, then branch.test.
    add_hostname(&test, &issuer, &tenant, "annex.test").await;
    add_hostname(&test, &issuer, &tenant, "branch.test").await;
    let (administrator, _) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);

    // Added on the second hostname, a passkey is made for the first: the options name it, and so does the
    // passkey.
    let options = registration_options(&test, account, "annex.test").await;
    assert_eq!(
        options["rp"],
        json!({ "id": "office.test", "name": "Example Office" })
    );
    let mut authenticator = SoftwareAuthenticator::default();
    let answer = authenticator
        .register(&options, "http://annex.test", Algorithm::Es256)
        .expect("an answer");
    let laptop =
        done(finish_registration_at(&test, account, "annex.test", "Laptop", &answer, now()).await);
    assert_eq!(laptop.hostname, "office.test");
    assert_eq!(authenticator.credentials[0].rp_id, "office.test");

    // It signs in on every hostname of the organisation, the browser on each reporting that hostname's
    // origin.
    for host in ["branch.test", "office.test", "annex.test"] {
        let options = user_sign_in_options(&test, &tenant, host, now()).await;
        assert_eq!(options["rpId"], "office.test", "{host}");
        let answer = authenticator
            .sign_in(&options, &format!("http://{host}"))
            .expect("an answer");
        let signed_in = done(finish_user_sign_in_at(&test, &tenant, host, &answer, now()).await);
        assert!(
            user_signed_in(&test, &tenant, &signed_in.token).await,
            "{host}"
        );
    }

    // The origin has to be the one of the hostname the answer is sent to: not another of the
    // organisation's, not the first's, not another organisation's and not the operator address's.
    let other = other_organisation(&test, &issuer).await;
    for origin in [
        "http://annex.test",
        "http://office.test",
        "http://other.test",
        "http://pbx.test",
    ] {
        let options = user_sign_in_options(&test, &tenant, "branch.test", now()).await;
        let answer = authenticator.sign_in(&options, origin).expect("an answer");
        assert_eq!(
            refused(finish_user_sign_in_at(&test, &tenant, "branch.test", &answer, now()).await),
            PasskeyRefusal::Verification(Refusal::WrongOrigin),
            "{origin}"
        );
    }
    let options = registration_options(&test, account, "branch.test").await;
    let answer = SoftwareAuthenticator::default()
        .register(&options, "http://annex.test", Algorithm::Es256)
        .expect("an answer");
    assert_eq!(
        refused(
            finish_registration_at(&test, account, "branch.test", "Tablet", &answer, now()).await
        ),
        PasskeyRefusal::Verification(Refusal::WrongOrigin)
    );
    // Signed for the hostname the answer is sent to rather than the first, it is refused too.
    let mut for_branch = user_sign_in_options(&test, &tenant, "branch.test", now()).await;
    for_branch["rpId"] = json!("branch.test");
    let answer = authenticator
        .sign_in_with(0, &for_branch, "http://branch.test")
        .expect("an answer");
    assert_eq!(
        refused(finish_user_sign_in_at(&test, &tenant, "branch.test", &answer, now()).await),
        PasskeyRefusal::Verification(Refusal::WrongRelyingParty)
    );

    // Another organisation's passkeys are made for its own first hostname, and the two know nothing of
    // each other's.
    let (other_administrator, _) = administrator_session(&test, &other).await;
    let mut desk = SoftwareAuthenticator::default();
    let desk_key = add_passkey(
        &test,
        &mut desk,
        Actor::User(&other_administrator),
        "other.test",
        "Desk key",
        Algorithm::Ed25519,
    )
    .await;
    assert_eq!(desk_key.hostname, "other.test");
    done(passkey_sign_in(&test, &other, "other.test", &mut desk, 0).await);
    assert_eq!(
        refused(passkey_sign_in(&test, &other, "other.test", &mut authenticator, 0).await),
        PasskeyRefusal::UnknownCredential
    );
    assert_eq!(
        refused(passkey_sign_in(&test, &tenant, "branch.test", &mut desk, 0).await),
        PasskeyRefusal::UnknownCredential
    );

    // An operator's passkeys are made for the operator address, as they were.
    let mut console = SoftwareAuthenticator::default();
    let console_key = add_passkey(
        &test,
        &mut console,
        Actor::Operator(&issuer),
        "pbx.test",
        "Console key",
        Algorithm::Es256,
    )
    .await;
    assert_eq!(console_key.hostname, "pbx.test");
    assert_eq!(console.credentials[0].rp_id, "pbx.test");
    done(operator_passkey_sign_in(&test, "pbx.test", &mut console, 0).await);

    // The first hostname is not taken away while a passkey is made for it, and the refusal names the
    // passkey, not another organisation's. A hostname that is not the first is.
    let office = Hostname::parse("office.test").unwrap();
    match hostnames::remove(database, &issuer, &tenant, &office).await {
        Err(Error::Conflict(reason)) => {
            assert!(
                reason.contains("office.test") && reason.contains("Laptop"),
                "{reason}"
            );
            assert!(!reason.contains("Desk key"), "{reason}");
        }
        outcome => panic!("not refused: {outcome:?}"),
    }
    hostnames::remove(
        database,
        &issuer,
        &tenant,
        &Hostname::parse("branch.test").unwrap(),
    )
    .await
    .expect("a hostname that is not the first");
    assert_eq!(
        hostnames::list(database, &tenant).await.expect("hostnames"),
        vec![office.clone(), Hostname::parse("annex.test").unwrap()]
    );
    // Once the passkey is deleted the first hostname goes, and the one added after it is the first.
    let token = session_token(&test, account).await;
    assert!(matches!(
        passkeys::delete(database, account, &token, &laptop.id, PASSWORD)
            .await
            .expect("deleted"),
        PasswordChecked::Done(())
    ));
    hostnames::remove(database, &issuer, &tenant, &office)
        .await
        .expect("the first hostname, with no passkey made for it");
    let options = registration_options(&test, account, "annex.test").await;
    assert_eq!(options["rp"]["id"], "annex.test");
    // The other organisation's passkey still signs in.
    done(passkey_sign_in(&test, &other, "other.test", &mut desk, 0).await);
    test.finish().await.expect("cleanup");
}

/// The hostname every ceremony waiting in `table` was started on.
async fn ceremony_hostnames(test: &TestDatabase, table: &str) -> Vec<String> {
    test.database
        .get()
        .await
        .expect("connection")
        .query(&format!("SELECT rp_id FROM {table} ORDER BY rp_id"), &[])
        .await
        .expect("ceremonies")
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn a_passkey_ceremony_finishes_only_on_the_hostname_it_was_started_on() {
    let (test, tenant, _user) = set_up().await;
    let issuer = the_operator(&test).await;
    add_hostname(&test, &issuer, &tenant, "annex.test").await;
    add_hostname(&test, &issuer, &tenant, "branch.test").await;
    let (administrator, _) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);

    // A registration started on annex.test names the first hostname as the RP ID, and keeps annex.test as
    // where it was started.
    let options = registration_options(&test, account, "annex.test").await;
    assert_eq!(options["rp"]["id"], "office.test");
    assert_eq!(
        ceremony_hostnames(&test, "passkey_ceremonies").await,
        ["annex.test"]
    );
    // Finished on branch.test of the same organisation, with branch.test's origin, it is not found, and it
    // is not used up either.
    let mut elsewhere_authenticator = SoftwareAuthenticator::default();
    let elsewhere = elsewhere_authenticator
        .register(&options, "http://branch.test", Algorithm::Es256)
        .expect("an answer");
    assert_eq!(
        refused(
            finish_registration_at(&test, account, "branch.test", "Tablet", &elsewhere, now())
                .await
        ),
        PasskeyRefusal::CeremonyNotFound
    );
    assert_eq!(
        ceremony_hostnames(&test, "passkey_ceremonies").await,
        ["annex.test"]
    );
    // Finished on annex.test, it is.
    let mut authenticator = SoftwareAuthenticator::default();
    let here = authenticator
        .register(&options, "http://annex.test", Algorithm::Es256)
        .expect("an answer");
    let laptop =
        done(finish_registration_at(&test, account, "annex.test", "Laptop", &here, now()).await);
    assert_eq!(laptop.hostname, "office.test");

    // The same for signing in.
    let options = user_sign_in_options(&test, &tenant, "annex.test", now()).await;
    assert_eq!(options["rpId"], "office.test");
    assert_eq!(
        ceremony_hostnames(&test, "passkey_ceremonies").await,
        ["annex.test"]
    );
    let elsewhere = authenticator
        .sign_in(&options, "http://branch.test")
        .expect("an answer");
    assert_eq!(
        refused(finish_user_sign_in_at(&test, &tenant, "branch.test", &elsewhere, now()).await),
        PasskeyRefusal::CeremonyNotFound
    );
    let here = authenticator
        .sign_in(&options, "http://annex.test")
        .expect("an answer");
    let signed_in = done(finish_user_sign_in_at(&test, &tenant, "annex.test", &here, now()).await);
    assert!(user_signed_in(&test, &tenant, &signed_in.token).await);
    assert!(
        ceremony_hostnames(&test, "passkey_ceremonies")
            .await
            .is_empty()
    );

    // An operator's ceremony keeps the operator address it was started at, and finishes there as before.
    let mut console = SoftwareAuthenticator::default();
    add_passkey(
        &test,
        &mut console,
        Actor::Operator(&issuer),
        "pbx.test",
        "Console key",
        Algorithm::Ed25519,
    )
    .await;
    done(operator_passkey_sign_in(&test, "pbx.test", &mut console, 0).await);
    options_of(
        passkeys::start_operator_sign_in(
            &test.database,
            &relying_party("pbx.test"),
            passkeys::SIGN_IN_CEREMONY_LIMIT,
            now(),
        )
        .await
        .expect("options"),
    );
    assert_eq!(
        ceremony_hostnames(&test, "operator_passkey_ceremonies").await,
        ["pbx.test"]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_first_hostname_removed_while_a_passkey_is_being_added_leaves_the_answer_refused_and_nothing_stored()
 {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    add_hostname(&test, &issuer, &tenant, "annex.test").await;
    let (administrator, _) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);

    // The options name office.test; office.test is taken away before the answer comes back to annex.test.
    let options = registration_options(&test, account, "annex.test").await;
    assert_eq!(options["rp"]["id"], "office.test");
    let answer = SoftwareAuthenticator::default()
        .register(&options, "http://annex.test", Algorithm::Es256)
        .expect("an answer");
    hostnames::remove(
        database,
        &issuer,
        &tenant,
        &Hostname::parse("office.test").unwrap(),
    )
    .await
    .expect("no passkey is made for it yet");
    // The ceremony is still found on annex.test, but its authenticator data is for office.test, no longer the
    // first hostname: refused, and nothing is stored for a hostname the organisation no longer has.
    assert_eq!(
        refused(
            finish_registration_at(&test, account, "annex.test", "Laptop", &answer, now()).await
        ),
        PasskeyRefusal::Verification(Refusal::WrongRelyingParty)
    );
    assert!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys")
            .is_empty()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_passkey_made_for_another_relying_party_id_is_listed_as_not_usable_signs_in_nowhere_and_can_be_deleted()
 {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    add_hostname(&test, &issuer, &tenant, "annex.test").await;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let mut authenticator = SoftwareAuthenticator::default();
    let laptop = add_passkey(
        &test,
        &mut authenticator,
        account,
        "annex.test",
        "Laptop",
        Algorithm::Es256,
    )
    .await;
    assert!(laptop.usable);

    // One added on annex.test before an organisation's passkeys were all made for its first hostname was made
    // for annex.test, and its authenticator holds it for that.
    test.database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE passkeys SET rp_id = 'annex.test' WHERE id = $1::text::uuid",
            &[&laptop.id.as_str()],
        )
        .await
        .expect("an older passkey");
    authenticator.credentials[0].rp_id = "annex.test".to_owned();
    let older = passkeys::Passkey {
        hostname: "annex.test".to_owned(),
        usable: false,
        ..laptop.clone()
    };
    assert_eq!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys"),
        vec![older.clone()]
    );

    // No browser offers it on annex.test any more, since the options name office.test; one that signs with it
    // anyway finds no passkey.
    let options = user_sign_in_options(&test, &tenant, "annex.test", now()).await;
    assert!(
        authenticator
            .sign_in(&options, "http://annex.test")
            .is_err()
    );
    assert_eq!(
        refused(passkey_sign_in(&test, &tenant, "annex.test", &mut authenticator, 0).await),
        PasskeyRefusal::UnknownCredential
    );

    // Renamed, it still says so. It holds back no hostname, not being made for the first, and it can be
    // deleted.
    assert_eq!(
        passkeys::rename(
            database,
            &public_address(),
            account,
            &laptop.id,
            "Old laptop"
        )
        .await
        .expect("renamed"),
        passkeys::Passkey {
            name: "Old laptop".to_owned(),
            ..older
        }
    );
    hostnames::remove(
        database,
        &issuer,
        &tenant,
        &Hostname::parse("annex.test").unwrap(),
    )
    .await
    .expect("not the first hostname");
    assert!(matches!(
        passkeys::delete(database, account, &session.token, &laptop.id, PASSWORD)
            .await
            .expect("deleted"),
        PasswordChecked::Done(())
    ));
    assert!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys")
            .is_empty()
    );

    // An operator's passkey made for an operator address siphon-pbx is no longer reached at is not usable
    // either.
    let mut console = SoftwareAuthenticator::default();
    add_passkey(
        &test,
        &mut console,
        Actor::Operator(&issuer),
        "pbx.test",
        "Console key",
        Algorithm::Es256,
    )
    .await;
    let usable = |listed: Vec<passkeys::Passkey>| {
        listed
            .iter()
            .map(|passkey| passkey.usable)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        usable(
            passkeys::list(database, &public_address(), Actor::Operator(&issuer))
                .await
                .expect("passkeys")
        ),
        [true]
    );
    let moved = PublicAddress::parse("http://console.test").unwrap();
    assert_eq!(
        usable(
            passkeys::list(database, &moved, Actor::Operator(&issuer))
                .await
                .expect("passkeys")
        ),
        [false]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_signature_counter_that_does_not_go_up_refuses_the_sign_in_and_is_recorded() {
    let (test, tenant, _user) = set_up().await;
    let (administrator, _) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let mut authenticator = SoftwareAuthenticator::default();
    add_passkey(
        &test,
        &mut authenticator,
        account,
        "office.test",
        "Laptop",
        Algorithm::Es256,
    )
    .await;
    for count in [1, 2] {
        done(passkey_sign_in(&test, &tenant, "office.test", &mut authenticator, 0).await);
        assert_eq!(stored_count(&test, "passkeys", "Laptop").await, count);
    }

    // A copy of the authenticator that missed the last sign-in sends a counter that is no higher, then one
    // that is lower: both are refused, recorded, and change nothing stored.
    for sent in [2, 1] {
        authenticator.credentials[0].sign_count = sent - 1;
        assert_eq!(
            refused(passkey_sign_in(&test, &tenant, "office.test", &mut authenticator, 0).await),
            PasskeyRefusal::PossibleClone,
            "{sent}"
        );
        let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
        assert_eq!(
            (entry.action.as_str(), entry.subject.as_str()),
            ("passkey.possible_clone", "Laptop")
        );
        assert_eq!(stored_count(&test, "passkeys", "Laptop").await, 2);
    }
    // The next count up signs in again.
    authenticator.credentials[0].sign_count = 2;
    done(passkey_sign_in(&test, &tenant, "office.test", &mut authenticator, 0).await);
    assert_eq!(stored_count(&test, "passkeys", "Laptop").await, 3);

    // An authenticator that keeps no counter sends zero every time, and signs in every time.
    let mut counterless = SoftwareAuthenticator::default();
    add_passkey(
        &test,
        &mut counterless,
        account,
        "office.test",
        "Security key",
        Algorithm::Ed25519,
    )
    .await;
    counterless.credentials[0].counts = false;
    for _ in 0..2 {
        done(passkey_sign_in(&test, &tenant, "office.test", &mut counterless, 0).await);
    }
    assert_eq!(stored_count(&test, "passkeys", "Security key").await, 0);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn renaming_a_passkey_is_recorded_and_deleting_one_takes_the_password() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let mut authenticator = SoftwareAuthenticator::default();
    let laptop = add_passkey(
        &test,
        &mut authenticator,
        account,
        "office.test",
        "Laptop",
        Algorithm::Es256,
    )
    .await;

    let renamed = passkeys::rename(
        database,
        &public_address(),
        account,
        &laptop.id,
        " Work laptop ",
    )
    .await
    .expect("renamed");
    assert_eq!(
        renamed,
        passkeys::Passkey {
            name: "Work laptop".to_owned(),
            ..laptop.clone()
        }
    );
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(
        (entry.action.as_str(), entry.subject.as_str()),
        ("passkey.renamed", "Work laptop")
    );
    assert!(matches!(
        passkeys::rename(database, &public_address(), account, &laptop.id, "  ").await,
        Err(Error::Invalid(_))
    ));
    assert!(matches!(
        passkeys::rename(
            database,
            &public_address(),
            account,
            &PasskeyId::new("../laptop"),
            "Laptop"
        )
        .await,
        Err(Error::NotFound("passkey"))
    ));
    // Another account's passkey is not found: not the operator's to rename, nor to delete with the
    // operator's own password.
    let operator_session = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let operator = operators::session_operator(database, &operator_session.token)
        .await
        .expect("session")
        .expect("an operator");
    assert!(matches!(
        passkeys::rename(
            database,
            &public_address(),
            Actor::Operator(&operator),
            &laptop.id,
            "Mine"
        )
        .await,
        Err(Error::NotFound("passkey"))
    ));
    assert!(matches!(
        passkeys::delete(
            database,
            Actor::Operator(&operator),
            &operator_session.token,
            &laptop.id,
            PASSWORD
        )
        .await,
        Err(Error::NotFound("passkey"))
    ));
    assert!(
        passkeys::list(database, &public_address(), Actor::Operator(&operator))
            .await
            .expect("passkeys")
            .is_empty()
    );

    // Deleting takes the password of the account whose session it is sent in.
    assert!(matches!(
        passkeys::delete(
            database,
            account,
            &session.token,
            &laptop.id,
            "not the password"
        )
        .await
        .expect("checked"),
        PasswordChecked::WrongPassword
    ));
    assert!(matches!(
        passkeys::delete(
            database,
            account,
            &operator_session.token,
            &laptop.id,
            PASSWORD
        )
        .await
        .expect("checked"),
        PasswordChecked::WrongPassword
    ));
    assert_eq!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys")
            .len(),
        1
    );
    assert!(matches!(
        passkeys::delete(database, account, &session.token, &laptop.id, PASSWORD)
            .await
            .expect("deleted"),
        PasswordChecked::Done(())
    ));
    assert!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys")
            .is_empty()
    );
    let entry = latest_entry(&test, AuditScope::Tenant(&tenant)).await;
    assert_eq!(
        (entry.action.as_str(), entry.subject.as_str()),
        ("passkey.deleted", "Work laptop")
    );
    assert!(matches!(
        passkeys::delete(database, account, &session.token, &laptop.id, PASSWORD).await,
        Err(Error::NotFound("passkey"))
    ));
    // A deleted passkey signs nobody in.
    assert_eq!(
        refused(passkey_sign_in(&test, &tenant, "office.test", &mut authenticator, 0).await),
        PasskeyRefusal::UnknownCredential
    );
    // What the log says about passkeys is their names, never a credential.
    let credential = base64url::encode(&authenticator.credentials[0].credential_id);
    assert!(none_is_logged(&test, &[credential.as_str()]).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operators_passkey_signs_the_operator_in_and_its_changes_belong_to_no_organisation() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let current = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let operator = operators::session_operator(database, &current.token)
        .await
        .expect("session")
        .expect("an operator");
    let account = Actor::Operator(&operator);
    // With an authenticator app on, the passkey still signs in on its own.
    turn_on(&test, account, &current.token).await;

    let options = registration_options(&test, account, "pbx.test").await;
    assert_eq!(
        options["rp"],
        json!({ "id": "pbx.test", "name": branding::DEFAULT_PRODUCT_NAME })
    );
    assert_eq!(options["user"]["name"], "operator@example.com");
    assert_eq!(options["user"]["displayName"], "Robin Hale");
    let mut authenticator = SoftwareAuthenticator::default();
    let answer = authenticator
        .register(&options, "http://pbx.test", Algorithm::Ed25519)
        .expect("an answer");
    let key = done(
        finish_registration_at(&test, account, "pbx.test", "Console key", &answer, now()).await,
    );
    assert_eq!(key.hostname, "pbx.test");
    assert_eq!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys"),
        vec![key]
    );
    let signed_in = done(operator_passkey_sign_in(&test, "pbx.test", &mut authenticator, 0).await);
    assert!(operator_signed_in(&test, &signed_in.token).await);
    assert_eq!(
        stored_count(&test, "operator_passkeys", "Console key").await,
        1
    );

    let log = audit::list(database, AuditScope::Everything, None, 3)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str, Option<&TenantId>, audit::ActorKind)> = log
        .iter()
        .map(|entry| {
            (
                entry.action.as_str(),
                entry.subject.as_str(),
                entry.organisation_id.as_ref(),
                entry.actor_kind,
            )
        })
        .collect();
    assert_eq!(
        recorded,
        vec![
            (
                "passkey.signed_in",
                "Console key",
                None,
                audit::ActorKind::Operator
            ),
            (
                "passkey.added",
                "Console key",
                None,
                audit::ActorKind::Operator
            ),
            (
                "second_factor.enabled",
                "operator@example.com",
                None,
                audit::ActorKind::Operator
            ),
        ]
    );
    assert!(
        audit::list(database, AuditScope::Tenant(&tenant), None, 50)
            .await
            .expect("audit log")
            .iter()
            .all(|entry| !entry.action.starts_with("passkey."))
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn adding_a_passkey_takes_the_password_and_a_wrong_one_stores_nothing() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let (administrator, session) = administrator_session(&test, &tenant).await;
    let account = Actor::User(&administrator);
    let party = relying_party("office.test");
    let operator_session = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let operator = operators::session_operator(database, &operator_session.token)
        .await
        .expect("session")
        .expect("an operator");

    // Asking for the options takes the password, so a wrong one never reaches the authenticator. Neither a
    // wrong password nor the right one sent in another account's session starts a ceremony.
    let wrong: [(&str, &str); 2] = [
        (session.token.as_str(), "not the password"),
        (operator_session.token.as_str(), PASSWORD),
    ];
    for (token, secret) in wrong {
        assert!(matches!(
            passkeys::start_registration(database, &party, account, token, secret, now())
                .await
                .expect("checked"),
            PasswordChecked::WrongPassword
        ));
    }
    assert_eq!(rows_in(&test, "passkey_ceremonies").await, 0);

    // Finishing takes it again. A wrong one stores nothing and leaves the ceremony for the right one.
    let options = registration_options(&test, account, "office.test").await;
    let mut authenticator = SoftwareAuthenticator::default();
    let answer = authenticator
        .register(&options, party.origin(), Algorithm::Es256)
        .expect("an answer");
    for (token, secret) in wrong {
        assert!(matches!(
            passkeys::finish_registration(
                database,
                &party,
                account,
                token,
                &new_passkey("Laptop", secret, &answer),
                now()
            )
            .await
            .expect("checked"),
            PasswordChecked::WrongPassword
        ));
    }
    assert_eq!(rows_in(&test, "passkeys").await, 0);
    assert_eq!(rows_in(&test, "passkey_ceremonies").await, 1);
    assert!(
        audit::list(database, AuditScope::Tenant(&tenant), None, 50)
            .await
            .expect("audit log")
            .iter()
            .all(|entry| entry.action != "passkey.added")
    );
    let laptop =
        done(finish_registration_at(&test, account, "office.test", "Laptop", &answer, now()).await);
    assert_eq!(
        passkeys::list(database, &public_address(), account)
            .await
            .expect("passkeys"),
        vec![laptop]
    );

    // An operator's the same, at the operator address.
    let operator_account = Actor::Operator(&operator);
    let pbx = relying_party("pbx.test");
    assert!(matches!(
        passkeys::start_registration(
            database,
            &pbx,
            operator_account,
            &operator_session.token,
            "not the password",
            now()
        )
        .await
        .expect("checked"),
        PasswordChecked::WrongPassword
    ));
    assert_eq!(rows_in(&test, "operator_passkey_ceremonies").await, 0);
    let options = registration_options(&test, operator_account, "pbx.test").await;
    let answer = SoftwareAuthenticator::default()
        .register(&options, pbx.origin(), Algorithm::Ed25519)
        .expect("an answer");
    assert!(matches!(
        passkeys::finish_registration(
            database,
            &pbx,
            operator_account,
            &operator_session.token,
            &new_passkey("Console key", "not the password", &answer),
            now()
        )
        .await
        .expect("checked"),
        PasswordChecked::WrongPassword
    ));
    assert_eq!(rows_in(&test, "operator_passkeys").await, 0);
    done(
        finish_registration_at(
            &test,
            operator_account,
            "pbx.test",
            "Console key",
            &answer,
            now(),
        )
        .await,
    );
    assert_eq!(rows_in(&test, "operator_passkeys").await, 1);
    test.finish().await.expect("cleanup");
}

/// Whether a user's sign-in to `tenant` at `host`, with at most `limit` waiting, starts at `at`.
async fn user_sign_in_starts(
    test: &TestDatabase,
    tenant: &TenantId,
    host: &str,
    limit: usize,
    at: jiff::Timestamp,
) -> bool {
    matches!(
        passkeys::start_user_sign_in(&test.database, tenant, &relying_party(host), limit, at)
            .await
            .expect("checked"),
        passkeys::SignInStart::Started(_)
    )
}

/// Whether an operator's sign-in at `host`, with at most `limit` waiting, starts at `at`.
async fn operator_sign_in_starts(
    test: &TestDatabase,
    host: &str,
    limit: usize,
    at: jiff::Timestamp,
) -> bool {
    matches!(
        passkeys::start_operator_sign_in(&test.database, &relying_party(host), limit, at)
            .await
            .expect("checked"),
        passkeys::SignInStart::Started(_)
    )
}

/// How many sign-in ceremonies wait: `tenant`'s, or with none the operators'.
async fn sign_ins_waiting(test: &TestDatabase, tenant: Option<&TenantId>) -> i64 {
    let connection = test.database.get().await.expect("connection");
    match tenant {
        Some(tenant) => {
            connection
                .query_one(
                    "SELECT count(*) FROM passkey_ceremonies
                     WHERE purpose = 'sign_in' AND tenant_id = $1::text::uuid",
                    &[&tenant.as_str()],
                )
                .await
        }
        None => {
            connection
                .query_one(
                    "SELECT count(*) FROM operator_passkey_ceremonies WHERE purpose = 'sign_in'",
                    &[],
                )
                .await
        }
    }
    .expect("count")
    .get(0)
}

#[tokio::test]
async fn sign_ins_wait_up_to_a_limit_on_each_site_and_expired_ones_do_not_count() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    let other = other_organisation(&test, &issuer).await;
    hostnames::add(
        database,
        &issuer,
        &tenant,
        &Hostname::parse("branch.test").unwrap(),
        &Hostname::parse("pbx.test").unwrap(),
    )
    .await
    .expect("hostname");
    let limit = 3;

    // As many sign-ins as the limit allows wait on the office. The next is refused and writes nothing, on
    // any of its hostnames, for as long as they wait.
    for _ in 0..limit {
        assert!(user_sign_in_starts(&test, &tenant, "office.test", limit, now()).await);
    }
    for (host, at) in [("office.test", now()), ("branch.test", later(299))] {
        assert!(
            !user_sign_in_starts(&test, &tenant, host, limit, at).await,
            "{host}"
        );
    }
    assert_eq!(sign_ins_waiting(&test, Some(&tenant)).await, 3);

    // Another organisation and the operator address each have a limit of their own.
    assert!(user_sign_in_starts(&test, &other, "other.test", limit, now()).await);
    for _ in 0..limit {
        assert!(operator_sign_in_starts(&test, "pbx.test", limit, now()).await);
    }
    assert!(!operator_sign_in_starts(&test, "pbx.test", limit, now()).await);
    assert_eq!(sign_ins_waiting(&test, None).await, 3);
    assert_eq!(sign_ins_waiting(&test, Some(&other)).await, 1);

    // Adding a passkey is behind a session and the password: it is not held back by the sign-ins waiting,
    // nor counted with them.
    let (administrator, _) = administrator_session(&test, &tenant).await;
    registration_options(&test, Actor::User(&administrator), "office.test").await;
    assert!(user_sign_in_starts(&test, &tenant, "office.test", limit + 1, now()).await);
    assert_eq!(sign_ins_waiting(&test, Some(&tenant)).await, 4);

    // Five minutes on, every one of them has expired: they are cleared before the count, and a sign-in
    // starts again.
    assert!(user_sign_in_starts(&test, &tenant, "office.test", limit, later(300)).await);
    assert_eq!(sign_ins_waiting(&test, Some(&tenant)).await, 1);
    assert_eq!(rows_in(&test, "passkey_ceremonies").await, 1);
    test.finish().await.expect("cleanup");
}

/// A trunk that knows siphon-pbx by the addresses it sends from.
#[tokio::test]
async fn a_release_that_names_no_media_still_inserts_a_trunk() {
    // **This is the migration's "expanding" claim, held against the database rather than asserted in a
    // comment.** 0043 adds `trunks.media`, and the release before it writes a trunk with an INSERT that
    // names every column it knows and not this one. If the column had no default, or were NOT NULL
    // without one, that older release would start failing every trunk write the moment the migration
    // ran — mid-rolling-upgrade, which is exactly the window `compatible_from` exists to protect. So the
    // old statement is replayed verbatim here.
    let (test, tenant, _) = set_up().await;
    let connection = test.database.get().await.expect("connection");
    let id = "6f1d6a8c-5f2b-4c7e-9a1d-0b2c3d4e5f60".to_owned();
    connection
        .execute(
            "INSERT INTO trunks (id, tenant_id, name, direction, host, port, transport,
                                 authentication, carrier_identifies_us_by, diversion_headers,
                                 username, password, realm, registers, registration_interval)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,
                     $14, $15)",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &"Written by a release that predates this column",
                &"both",
                &"sip.example.com",
                &5060i32,
                &"tls",
                &"ip",
                &"number",
                &"both",
                &None::<String>,
                &None::<Vec<u8>>,
                &None::<String>,
                &false,
                &3600i32,
            ],
        )
        .await
        .expect("a trunk written without naming its media: 0043 would not be expanding otherwise");
    // And it reads back as the default rather than as nothing, so this release can serve the row the
    // older one wrote without a migration of its own.
    let stored: String = connection
        .query_one(
            "SELECT media FROM trunks WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await
        .expect("the stored media")
        .get(0);
    assert_eq!(stored, TrunkMedia::default().as_str());
}

#[tokio::test]
async fn an_existing_tls_trunk_keeps_the_plain_media_it_was_already_being_offered() {
    // The one judgement call in 0043, held by a test because it is the half that cannot be seen from the
    // schema. A TLS trunk written before this release was offered plain RTP, because that is all the old
    // renderer could offer. Leaving it on `auto` would move a working carrier to SRTP the moment this
    // release started, and the failure mode is one-way audio that every counter reads as healthy. So the
    // migration pins existing TLS rows to `plain`, and the inference applies to trunks created later.
    let (test, tenant, _) = set_up_at(42).await;
    let id = "7a2e7b9d-6a3c-4d8f-8b2e-1c3d4e5f6071".to_owned();
    {
        let connection = test.database.get().await.expect("connection");
        connection
            .execute(
                "INSERT INTO trunks (id, tenant_id, name, direction, host, port, transport,
                                     authentication, carrier_identifies_us_by, diversion_headers,
                                     username, password, realm, registers, registration_interval)
                 VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                         $13, $14, $15)",
                &[
                    &id.as_str(),
                    &tenant.as_str(),
                    &"A TLS carrier that predates the setting",
                    &"both",
                    &"registrar.example.com",
                    &5061i32,
                    &"tls",
                    &"ip",
                    &"number",
                    &"both",
                    &None::<String>,
                    &None::<Vec<u8>>,
                    &None::<String>,
                    &false,
                    &3600i32,
                ],
            )
            .await
            .expect("a TLS trunk at schema 42");
    }
    let mut connection = test.database.get().await.expect("connection");
    migrate(&mut connection, MIGRATIONS).await.expect("migrate");
    let stored: String = connection
        .query_one(
            "SELECT media FROM trunks WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await
        .expect("the stored media")
        .get(0);
    assert_eq!(
        stored,
        TrunkMedia::Plain.as_str(),
        "a TLS trunk that was carrying calls must not move to SRTP on a deploy"
    );
    // Non-vacuity, in the same test: it is pinned rather than merely defaulted, so it reads differently
    // from what a freshly created TLS trunk would resolve to. Without the UPDATE both would be `auto`
    // and this assertion would pass for the wrong reason.
    assert_ne!(
        stored,
        TrunkMedia::default().as_str(),
        "the pin has to differ from the column default, or it is doing nothing"
    );
    assert_eq!(
        TrunkMedia::default().toward_the_carrier(Transport::Tls),
        CarrierMedia::Srtp,
        "…and the default it differs from is the one that would have moved this carrier"
    );
}

fn ip_trunk(name: &str, networks: &[&str]) -> TrunkSettings {
    TrunkSettings {
        preferred_node: None,
        outbound_via_owner: false,
        name: name.to_owned(),
        direction: Direction::Both,
        host: "sip.example.com".to_owned(),
        port: None,
        transport: Transport::Udp,
        authentication: Authentication::Ip,
        carrier_identifies_us_by: Identification::PresentedNumber,
        diversion_headers: DiversionHeaders::Both,
        media: TrunkMedia::default(),
        username: None,
        password: None,
        realm: None,
        registers: false,
        registration_interval_secs: None,
        source_networks: networks
            .iter()
            .map(|network| (*network).to_owned())
            .collect(),
    }
}

/// A trunk siphon-pbx registers with, by username and password.
fn digest_trunk(name: &str, password: Option<&str>) -> TrunkSettings {
    TrunkSettings {
        host: "registrar.example.com".to_owned(),
        transport: Transport::Tls,
        authentication: Authentication::Digest,
        username: Some("office@pbx.example.com".to_owned()),
        password: password.map(Password::new),
        realm: Some("registrar.example.com".to_owned()),
        registers: true,
        ..ip_trunk(name, &[])
    }
}

/// A trunk's password as it is stored, sealed.
async fn stored_password(test: &TestDatabase, id: &TrunkId) -> Option<Vec<u8>> {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT password FROM trunks WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await
        .expect("trunk")
        .get(0)
}

/// What a sealed password opens to under `key` in the row of trunk `id`, if it opens there.
fn opened(key: &MasterKey, id: &TrunkId, sealed: &[u8]) -> Option<Vec<u8>> {
    seal::open(
        key,
        &Context::new("trunks", "password", id.as_str()),
        sealed,
    )
    .ok()
}

fn network_texts(trunk: &Trunk) -> Vec<String> {
    trunk
        .source_networks
        .iter()
        .map(ToString::to_string)
        .collect()
}

#[tokio::test]
async fn every_network_a_carrier_is_configured_at_is_collected_for_the_abuse_control_exemption() {
    // A carrier cannot clear its own ban score — a successful digest is what resets one and a trunk
    // never presents us with one — so siphon-sip's abuse controls have to exempt it, and this is the
    // fact that exemption is rendered from.
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([9; 32]);

    // An address-authenticated carrier: its source networks are its identity, and the case that matters
    // most, since it has no credentials at all.
    trunks::create(
        database,
        by,
        &tenant,
        None,
        &TrunkSettings {
            host: "carrier.example.com".to_owned(),
            ..ip_trunk("By address", &["198.51.100.0/24", "2001:db8::/32"])
        },
    )
    .await
    .expect("the address-authenticated trunk");
    // A digest carrier configured at a literal address and no source networks: the shape the renderer
    // would otherwise miss entirely.
    trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("By address and digest", Some("carrier secret"))
        },
    )
    .await
    .expect("the digest trunk at an address");
    // A digest carrier known only by name: nothing to collect, and nothing invented for it.
    trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "registrar.example.com".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("By name", Some("another carrier secret"))
        },
    )
    .await
    .expect("the digest trunk at a name");

    let networks = trunks::peer_networks(database)
        .await
        .expect("the trunk networks");
    assert_eq!(
        networks,
        vec!["198.51.100.0/24", "2001:db8::/32", "203.0.113.9/32"],
        "ordered, deduplicated, and nothing resolved for the trunk known by name"
    );
}

#[tokio::test]
async fn a_call_is_matched_to_the_trunk_configured_at_its_address() {
    // The other side of the exemption above, and what decides whether a call nothing can route is owed
    // a final response: the three sources, asked about one address. A declared source network, a host
    // that is an address, and — read from memory, resolved by a task of its own — the addresses a host
    // that is a name was last at.
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([9; 32]);

    let by_network = trunks::create(
        database,
        by,
        &tenant,
        None,
        &TrunkSettings {
            host: "carrier.example.com".to_owned(),
            // Narrower than the documentation ranges, so an address just outside each network is still
            // inside one: RFC 5737 and RFC 3849 are all a test may name.
            ..ip_trunk("By network", &["198.51.100.0/28", "2001:db8:aaaa::/48"])
        },
    )
    .await
    .expect("the address-authenticated trunk");
    let by_address = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("By address and digest", Some("carrier secret"))
        },
    )
    .await
    .expect("the digest trunk at an address");
    let by_ipv6_address = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "[2001:db8:bbbb::9]".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("By IPv6 address", Some("a third carrier secret"))
        },
    )
    .await
    .expect("the digest trunk at an IPv6 address");
    let by_name = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "registrar.example.com".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("By name", Some("another carrier secret"))
        },
    )
    .await
    .expect("the digest trunk at a name");

    // What the sweep is standing in for: both names resolved, nothing left over. Stated rather than
    // resolved, so the decision is tested without a resolver in the way — the lookup itself has its own
    // test below.
    let hosts = trunk_hosts::TrunkHosts::default();
    let resolved_at = jiff::Timestamp::now();
    hosts.install(trunk_hosts::Resolved::new(
        resolved_at,
        [
            (
                "192.0.2.60".parse().expect("address"),
                tenant.clone(),
                by_network.id.clone(),
            ),
            (
                "192.0.2.77".parse().expect("address"),
                tenant.clone(),
                by_name.id.clone(),
            ),
            (
                "2001:db8:cccc::7".parse().expect("address"),
                tenant.clone(),
                by_name.id.clone(),
            ),
        ],
        0,
    ));

    for (address, expected) in [
        // Inside a declared network, at both its edges, and the whole point of storing a network.
        ("198.51.100.7", Some(&by_network)),
        ("198.51.100.0", Some(&by_network)),
        ("198.51.100.15", Some(&by_network)),
        ("2001:db8:aaaa::1", Some(&by_network)),
        // The trunk's host as an address, with no network declared at all.
        ("203.0.113.9", Some(&by_address)),
        // IPv6 is stored in brackets, so a bare address has to be matched to the bracketed form.
        ("2001:db8:bbbb::9", Some(&by_ipv6_address)),
        // A carrier known only by a DNS name, at an address that name was resolved to. The gap this
        // closes: that trunk declares no source network at all, so nothing else here names it.
        ("192.0.2.77", Some(&by_name)),
        // Both record types count, and a name may be at several addresses.
        ("2001:db8:cccc::7", Some(&by_name)),
        ("192.0.2.60", Some(&by_network)),
        // One step outside the network, which is what proves it is read as a network and not as the
        // prefix of a string.
        ("198.51.100.16", None),
        ("198.51.100.200", None),
        ("2001:db8:aaab::1", None),
        // An address no network holds and no name was resolved to: a stranger, and the positive control
        // for the fail-open case below. Without it, that case would pass with the whole lookup removed.
        ("192.0.2.78", None),
    ] {
        let address: std::net::IpAddr = address.parse().expect("a test address");
        let found = trunks::peer_at(database, &hosts, address, resolved_at)
            .await
            .expect("peer");
        match expected {
            Some(trunk) => assert_eq!(
                found,
                trunks::PeerAt::Trunk {
                    tenant: tenant.clone(),
                    trunk: trunk.id.clone()
                },
                "{address} did not match the trunk configured for it"
            ),
            None => assert_eq!(
                found,
                trunks::PeerAt::Stranger,
                "{address} matched a trunk configured for nothing"
            ),
        }
    }

    // And with a name left unresolved, nobody at all is ruled out: a carrier whose name we cannot
    // resolve must be refused its number rather than silenced, so the answer says so instead of saying
    // "stranger". The addresses that did resolve are still matched.
    hosts.install(trunk_hosts::Resolved::new(resolved_at, [], 1));
    assert_eq!(
        trunks::peer_at(
            database,
            &hosts,
            "192.0.2.78".parse().expect("address"),
            resolved_at
        )
        .await
        .expect("peer"),
        trunks::PeerAt::Unsettled(trunk_hosts::Unsettled::HostsUnresolved(1))
    );
    // A trunk the database itself names is unaffected by any of it.
    assert_eq!(
        trunks::peer_at(
            database,
            &hosts,
            "203.0.113.9".parse().expect("address"),
            resolved_at
        )
        .await
        .expect("peer"),
        trunks::PeerAt::Trunk {
            tenant: tenant.clone(),
            trunk: by_address.id.clone()
        }
    );
}

#[tokio::test]
async fn a_trunk_host_that_is_a_name_is_resolved_to_its_addresses_and_one_that_is_not_is_reported()
{
    // The lookup itself, against the real resolver. `localhost` is the one name that resolves the same
    // everywhere without a network (RFC 6761 reserves it to the loopback addresses), and `.invalid` is
    // the one name guaranteed never to resolve (RFC 2606) — so this covers both halves offline.
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([9; 32]);

    let loopback = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "localhost".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("Carrier by name", Some("carrier secret"))
        },
    )
    .await
    .expect("the trunk at a name that resolves");
    // A host that is already an address is never looked up, so it cannot be what makes this pass.
    trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("Carrier by address", Some("another carrier secret"))
        },
    )
    .await
    .expect("the trunk at an address");

    let hosts = trunk_hosts::TrunkHosts::default();
    let now = jiff::Timestamp::now();
    hosts.install(
        trunk_hosts::resolve(database, now)
            .await
            .expect("the first sweep"),
    );
    // The name resolved, so a call from what it resolved to is that carrier's.
    assert_eq!(
        trunks::peer_at(database, &hosts, "127.0.0.1".parse().expect("address"), now)
            .await
            .expect("peer"),
        trunks::PeerAt::Trunk {
            tenant: tenant.clone(),
            trunk: loopback.id.clone()
        }
    );
    // Every host resolved, so an address none of them is at is settled as nobody's. This is what makes
    // the assertion above mean something: the sweep learned one address and not every address.
    assert_eq!(
        trunks::peer_at(
            database,
            &hosts,
            "192.0.2.78".parse().expect("address"),
            now
        )
        .await
        .expect("peer"),
        trunks::PeerAt::Stranger
    );

    // A name that cannot be resolved leaves nobody ruled out, however many others did resolve.
    trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            host: "a-carrier-nobody-configured.invalid".to_owned(),
            source_networks: Vec::new(),
            ..digest_trunk("Carrier at a name that does not resolve", Some("a secret"))
        },
    )
    .await
    .expect("the trunk at a name that does not resolve");
    hosts.install(
        trunk_hosts::resolve(database, now)
            .await
            .expect("the second sweep"),
    );
    assert_eq!(
        trunks::peer_at(
            database,
            &hosts,
            "192.0.2.78".parse().expect("address"),
            now
        )
        .await
        .expect("peer"),
        trunks::PeerAt::Unsettled(trunk_hosts::Unsettled::HostsUnresolved(1))
    );
    // And what did resolve is still known, so one broken name does not lose the rest.
    assert_eq!(
        trunks::peer_at(database, &hosts, "127.0.0.1".parse().expect("address"), now)
            .await
            .expect("peer"),
        trunks::PeerAt::Trunk {
            tenant,
            trunk: loopback.id
        }
    );
}

#[tokio::test]
async fn an_ip_trunk_keeps_its_settings_and_its_source_networks() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    // No master key: a trunk that knows siphon-pbx by its address has no secret to seal.
    let created = trunks::create(
        database,
        by,
        &tenant,
        None,
        &TrunkSettings {
            host: "SIP.Example.com.".to_owned(),
            ..ip_trunk(
                " Carrier ",
                &["2001:db8:10::/48", "203.0.113.7", "198.51.100.0/24"],
            )
        },
    )
    .await
    .expect("trunk");
    assert_eq!(created.name, "Carrier");
    assert_eq!(created.direction, Direction::Both);
    assert_eq!(created.host.as_str(), "sip.example.com");
    assert_eq!(created.port, 5060);
    assert_eq!(created.transport, Transport::Udp);
    assert_eq!(created.authentication, Authentication::Ip);
    assert_eq!(
        created.carrier_identifies_us_by,
        Identification::PresentedNumber,
        "a trunk says nothing, so its carrier recognises the number it presents"
    );
    assert_eq!(created.username, None);
    assert!(!created.has_password);
    assert_eq!(created.realm, None);
    assert!(!created.registers);
    assert_eq!(created.registration_interval_secs, 3600);
    assert_eq!(
        network_texts(&created),
        vec!["198.51.100.0/24", "203.0.113.7/32", "2001:db8:10::/48"]
    );
    assert_eq!(created.contact_user.len(), 32);
    assert!(
        created
            .contact_user
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert_eq!(
        trunks::get(database, &tenant, &created.id)
            .await
            .expect("get"),
        created
    );

    // A second trunk, on an IPv6 host over TCP, has a contact user of its own.
    let second = trunks::create(
        database,
        by,
        &tenant,
        None,
        &TrunkSettings {
            direction: Direction::Inbound,
            host: "2001:DB8::10".to_owned(),
            port: Some(5080),
            transport: Transport::Tcp,
            ..ip_trunk("Backup", &["2001:db8:20::/48"])
        },
    )
    .await
    .expect("second trunk");
    assert_eq!(second.host.as_str(), "[2001:db8::10]");
    assert_eq!(second.port, 5080);
    assert_eq!(second.direction, Direction::Inbound);
    assert_ne!(second.contact_user, created.contact_user);
    let names: Vec<String> = trunks::list(database, &tenant)
        .await
        .expect("list")
        .into_iter()
        .map(|trunk| trunk.name)
        .collect();
    assert_eq!(names, vec!["Backup", "Carrier"]);

    // A name is used once per organisation, and settings that are not a trunk store nothing.
    assert!(matches!(
        trunks::create(database, by, &tenant, None, &ip_trunk("Carrier", &[])).await,
        Err(Error::Conflict(_))
    ));
    for refused in [
        TrunkSettings {
            host: "sip.example.com:5060".to_owned(),
            ..ip_trunk("A port in the host", &[])
        },
        TrunkSettings {
            port: Some(0),
            ..ip_trunk("Port zero", &[])
        },
        TrunkSettings {
            registration_interval_secs: Some(59),
            ..ip_trunk("Registers too often", &[])
        },
        TrunkSettings {
            registers: true,
            ..ip_trunk("Registers by address", &[])
        },
        TrunkSettings {
            username: Some("office-pbx".to_owned()),
            ..ip_trunk("A username by address", &[])
        },
        TrunkSettings {
            carrier_identifies_us_by: Identification::TrunkAccount,
            ..ip_trunk("No account to be recognised by", &[])
        },
        ip_trunk("Host bits", &["198.51.100.7/24"]),
        ip_trunk("The whole of IPv4", &["0.0.0.0/0"]),
        ip_trunk("Wider than a /16", &["198.50.0.0/15"]),
        ip_trunk("Wider than a /32", &["2001:db8::/31"]),
        TrunkSettings {
            username: Some("${USER}".to_owned()),
            ..digest_trunk("Expanded by siphon-sip", Some("carrier secret"))
        },
    ] {
        assert!(
            matches!(
                trunks::create(database, by, &tenant, None, &refused).await,
                Err(Error::Invalid(_))
            ),
            "{}",
            refused.name
        );
    }
    assert_eq!(
        trunks::list(database, &tenant).await.expect("list").len(),
        2
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn what_a_carrier_recognises_a_trunk_by_is_stored_changed_and_guarded_by_the_database() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([7; 32]);

    // Created saying nothing: the number, which is what every trunk presented before this setting.
    let trunk = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &digest_trunk("Registrar", Some("carrier secret for the office")),
    )
    .await
    .expect("trunk");
    assert_eq!(
        trunk.carrier_identifies_us_by,
        Identification::PresentedNumber
    );

    // Changed to the account, and back: it survives a read and is not lost by an update that says
    // nothing else about it.
    for expected in [
        Identification::TrunkAccount,
        Identification::PresentedNumber,
    ] {
        let updated = trunks::update(
            database,
            by,
            &tenant,
            Some(&key),
            &trunk.id,
            &TrunkSettings {
                carrier_identifies_us_by: expected,
                ..digest_trunk("Registrar", None)
            },
        )
        .await
        .expect("update");
        assert_eq!(updated.carrier_identifies_us_by, expected);
        assert_eq!(
            trunks::get(database, &tenant, &trunk.id)
                .await
                .expect("get")
                .carrier_identifies_us_by,
            expected,
            "read back from storage"
        );
    }

    // The database holds the pairing too, so no path around `trunks::checked` can store an account
    // for a trunk that has none.
    trunks::update(
        database,
        by,
        &tenant,
        Some(&key),
        &trunk.id,
        &TrunkSettings {
            carrier_identifies_us_by: Identification::TrunkAccount,
            ..digest_trunk("Registrar", None)
        },
    )
    .await
    .expect("recognised by the account");
    let refused = test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE trunks SET authentication = 'ip', username = NULL, password = NULL
             WHERE id = $1::text::uuid",
            &[&trunk.id.as_str()],
        )
        .await;
    assert!(
        refused.is_err(),
        "a trunk recognised by its account cannot become one authenticated by address"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_trunk_stored_before_the_setting_keeps_presenting_the_number() {
    // The backfill, against the real schema: a trunk written by a release from before the column, and
    // then migrated, must keep doing exactly what it did.
    let test = TestDatabase::empty().await.expect("test database");
    let position = MIGRATIONS
        .iter()
        .position(|migration| migration.name == "carrier identification")
        .expect("the carrier identification migration");
    let mut connection = test.database.get().await.expect("connection");
    migrate(&mut connection, &MIGRATIONS[..position])
        .await
        .expect("the older release migrates");
    let tenant = TenantId::new(
        connection
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'Europe/Amsterdam')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("organisation")
            .get::<_, String>(0),
    );
    connection
        .execute(
            "INSERT INTO trunks (tenant_id, name, direction, host, port, transport, authentication)
             VALUES ($1::text::uuid, 'Carrier', 'both', 'sip.example.com', 5060, 'udp', 'ip')",
            &[&tenant.as_str()],
        )
        .await
        .expect("a trunk from before the column");

    migrate(&mut connection, MIGRATIONS)
        .await
        .expect("this release migrates");
    let listed = trunks::list(&test.database, &tenant).await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].carrier_identifies_us_by,
        Identification::PresentedNumber,
        "a trunk that existed before the setting keeps presenting the number"
    );
    // The same trunk, through the later migration that added the diversion headers: it gets the set
    // that works for the most carriers, which is also what it would have been given had it been asked.
    assert_eq!(
        listed[0].diversion_headers,
        DiversionHeaders::Both,
        "a trunk that existed before the setting forwards with both headers"
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn which_diversion_headers_a_carrier_takes_is_stored_and_read_back_for_any_kind_of_trunk() {
    // Which of the two a carrier reads has nothing to do with how it authenticates, so both kinds of
    // trunk are checked: a trunk authenticated by address forwards calls too, and refusing it the
    // setting would leave an operator with no way round a carrier that chokes on one of the headers.
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([9; 32]);

    let by_address = trunks::create(database, by, &tenant, Some(&key), &ip_trunk("Carrier", &[]))
        .await
        .expect("create");
    assert_eq!(
        by_address.diversion_headers,
        DiversionHeaders::Both,
        "both by default, as every trunk did before the setting existed"
    );
    let digest = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &digest_trunk("Registrar", Some("carrier secret")),
    )
    .await
    .expect("create");

    for (id, settings) in [
        (&by_address.id, ip_trunk("Carrier", &[])),
        (&digest.id, digest_trunk("Registrar", None)),
    ] {
        for expected in [
            DiversionHeaders::HistoryInfo,
            DiversionHeaders::Diversion,
            DiversionHeaders::None,
            DiversionHeaders::Both,
        ] {
            let updated = trunks::update(
                database,
                by,
                &tenant,
                Some(&key),
                id,
                &TrunkSettings {
                    diversion_headers: expected,
                    ..settings.clone()
                },
            )
            .await
            .expect("update");
            assert_eq!(updated.diversion_headers, expected);
            assert_eq!(
                trunks::get(database, &tenant, id)
                    .await
                    .expect("get")
                    .diversion_headers,
                expected,
                "read back from storage"
            );
        }
    }

    // The database holds the set of values too, so no path around the type can store another.
    let refused = test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE trunks SET diversion_headers = 'histinfo' WHERE id = $1::text::uuid",
            &[&digest.id.as_str()],
        )
        .await;
    assert!(refused.is_err(), "a spelling nothing reads was stored");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_digest_trunks_password_is_sealed_to_its_row_and_kept_until_replaced_or_cleared() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([7; 32]);
    let secret = "carrier secret for the office";
    let new_secret = "a new carrier secret";

    // Without a master key the password has nowhere safe to go.
    match trunks::create(
        database,
        by,
        &tenant,
        None,
        &digest_trunk("Registrar", Some(secret)),
    )
    .await
    {
        Err(Error::Conflict(message)) => assert!(message.contains("master key"), "{message}"),
        other => panic!("expected a refusal for want of a master key, got {other:?}"),
    }
    assert!(matches!(
        trunks::create(
            database,
            by,
            &tenant,
            Some(&key),
            &digest_trunk("Registrar", None)
        )
        .await,
        Err(Error::Invalid(_))
    ));

    let trunk = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &digest_trunk("Registrar", Some(secret)),
    )
    .await
    .expect("trunk");
    assert!(trunk.has_password);
    assert_eq!(trunk.port, 5061, "TLS on its own default port");
    assert_eq!(trunk.username.as_deref(), Some("office@pbx.example.com"));
    assert_eq!(trunk.realm.as_deref(), Some("registrar.example.com"));
    assert!(trunk.registers);
    for shown in [
        format!("{trunk:?}"),
        serde_json::to_string(&trunk).expect("json"),
        format!("{:?}", digest_trunk("Registrar", Some(secret))),
    ] {
        assert!(!shown.contains(secret), "{shown}");
    }

    // Stored sealed: not the plaintext, opening under the key in this trunk's row and nowhere else.
    let sealed = stored_password(&test, &trunk.id)
        .await
        .expect("a sealed password");
    assert!(
        !sealed
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    );
    assert_eq!(
        opened(&key, &trunk.id, &sealed).as_deref(),
        Some(secret.as_bytes())
    );
    let other = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &digest_trunk("Second registrar", Some(secret)),
    )
    .await
    .expect("second trunk");
    assert_eq!(
        opened(&key, &other.id, &sealed),
        None,
        "another trunk's row"
    );
    assert_eq!(
        opened(&MasterKey::new([8; 32]), &trunk.id, &sealed),
        None,
        "another key"
    );
    assert_ne!(
        stored_password(&test, &other.id).await.expect("sealed"),
        sealed
    );

    // An update without a password keeps the stored one exactly as it was sealed.
    let renamed = trunks::update(
        database,
        by,
        &tenant,
        Some(&key),
        &trunk.id,
        &TrunkSettings {
            registration_interval_secs: Some(600),
            ..digest_trunk("Main registrar", None)
        },
    )
    .await
    .expect("renamed");
    assert_eq!(renamed.name, "Main registrar");
    assert_eq!(renamed.registration_interval_secs, 600);
    assert!(renamed.has_password);
    assert_eq!(
        stored_password(&test, &trunk.id).await.as_deref(),
        Some(sealed.as_slice())
    );

    // A new password replaces it.
    trunks::update(
        database,
        by,
        &tenant,
        Some(&key),
        &trunk.id,
        &digest_trunk("Main registrar", Some(new_secret)),
    )
    .await
    .expect("new password");
    let replaced = stored_password(&test, &trunk.id).await.expect("sealed");
    assert_eq!(
        opened(&key, &trunk.id, &replaced).as_deref(),
        Some(new_secret.as_bytes())
    );

    // Without the key a digest trunk cannot be changed either.
    assert!(matches!(
        trunks::update(
            database,
            by,
            &tenant,
            None,
            &trunk.id,
            &digest_trunk("Main registrar", None)
        )
        .await,
        Err(Error::Conflict(_))
    ));

    // Switching to authentication by address clears the username, the realm and the password.
    let by_address = trunks::update(
        database,
        by,
        &tenant,
        None,
        &trunk.id,
        &ip_trunk("Main registrar", &["203.0.113.0/24"]),
    )
    .await
    .expect("by address");
    assert_eq!(by_address.authentication, Authentication::Ip);
    assert!(!by_address.has_password);
    assert_eq!(by_address.username, None);
    assert_eq!(by_address.realm, None);
    assert!(!by_address.registers);
    assert_eq!(stored_password(&test, &trunk.id).await, None);
    // Back to digest takes a password again: there is none left to keep.
    assert!(matches!(
        trunks::update(
            database,
            by,
            &tenant,
            Some(&key),
            &trunk.id,
            &digest_trunk("Main registrar", None)
        )
        .await,
        Err(Error::Invalid(_))
    ));

    // Every change is in the audit log under the trunk's name, and no entry holds a password.
    trunks::delete(database, by, &tenant, &other.id)
        .await
        .expect("delete");
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    let recorded: Vec<(&str, &str)> = log
        .iter()
        .take_while(|entry| entry.action.starts_with("trunk."))
        .map(|entry| (entry.action.as_str(), entry.subject.as_str()))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("trunk.deleted", "Second registrar"),
            ("trunk.updated", "Main registrar"),
            ("trunk.updated", "Main registrar"),
            ("trunk.updated", "Main registrar"),
            ("trunk.created", "Second registrar"),
            ("trunk.created", "Registrar"),
        ]
    );
    assert!(
        log.iter()
            .take(recorded.len())
            .all(|entry| entry.actor == "Alex Morgan" && entry.actor_kind == audit::ActorKind::User)
    );
    assert!(
        log.iter()
            .map(|entry| format!("{entry:?}"))
            .all(|entry| !entry.contains(secret) && !entry.contains(new_secret))
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn source_networks_never_overlap_and_a_clash_across_organisations_names_nothing_of_the_other()
{
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let by_operator = Actor::Operator(&operator);
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");

    let carrier = trunks::create(
        database,
        by,
        &tenant,
        None,
        &ip_trunk("Carrier", &["198.51.100.0/24", "2001:db8:10::/48"]),
    )
    .await
    .expect("trunk");

    // Within the organisation, the clash names the trunk that has the network.
    match trunks::create(
        database,
        by,
        &tenant,
        None,
        &ip_trunk("Backup", &["198.51.100.128/25"]),
    )
    .await
    {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("198.51.100.128/25"), "{message}");
            assert!(message.contains("198.51.100.0/24"), "{message}");
            assert!(message.contains("Carrier"), "{message}");
        }
        other => panic!("expected a clash naming the trunk, got {other:?}"),
    }
    // Two networks of one trunk that overlap each other are refused as they are.
    assert!(matches!(
        trunks::create(
            database,
            by,
            &tenant,
            None,
            &ip_trunk("Backup", &["203.0.113.0/24", "203.0.113.64/26"])
        )
        .await,
        Err(Error::Invalid(_))
    ));
    // A trunk does not clash with its own networks when it is changed.
    let carrier = trunks::update(
        database,
        by,
        &tenant,
        None,
        &carrier.id,
        &ip_trunk(
            "Carrier",
            &["198.51.100.0/24", "2001:db8:10::/48", "203.0.113.0/25"],
        ),
    )
    .await
    .expect("its own networks and one more");
    assert_eq!(network_texts(&carrier).len(), 3);

    // A change that clashes leaves the trunk as it was.
    let backup = trunks::create(
        database,
        by,
        &tenant,
        None,
        &ip_trunk("Backup", &["192.0.2.0/24"]),
    )
    .await
    .expect("backup");
    assert!(matches!(
        trunks::update(
            database,
            by,
            &tenant,
            None,
            &backup.id,
            &ip_trunk("Renamed backup", &["192.0.2.0/24", "203.0.113.64/26"])
        )
        .await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(
        trunks::get(database, &tenant, &backup.id)
            .await
            .expect("backup"),
        backup
    );

    // Across organisations the clash is refused too, and says nothing of the organisation that has
    // the network.
    match trunks::create(
        database,
        by_operator,
        &other,
        None,
        &ip_trunk("Their carrier", &["2001:db8:10:ff::/64"]),
    )
    .await
    {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("2001:db8:10:ff::/64"), "{message}");
            for leaked in ["Carrier", "2001:db8:10::/48", "Example Office"] {
                assert!(!message.contains(leaked), "{leaked} in {message}");
            }
        }
        other => panic!("expected a clash, got {other:?}"),
    }

    // Deleting a trunk deletes its networks, and they are free for anyone again.
    trunks::delete(database, by, &tenant, &carrier.id)
        .await
        .expect("delete");
    let connection = database.get().await.expect("connection");
    let left: i64 = connection
        .query_one(
            "SELECT count(*) FROM trunk_source_networks WHERE trunk_id = $1::text::uuid",
            &[&carrier.id.as_str()],
        )
        .await
        .expect("count")
        .get(0);
    assert_eq!(left, 0);
    drop(connection);
    trunks::create(
        database,
        by_operator,
        &other,
        None,
        &ip_trunk("Their carrier", &["2001:db8:10:ff::/64"]),
    )
    .await
    .expect("the network is free again");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn another_organisation_cannot_read_change_or_delete_a_trunk() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let by_operator = Actor::Operator(&operator);
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let key = MasterKey::new([7; 32]);
    let trunk = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &TrunkSettings {
            source_networks: vec!["198.51.100.0/24".to_owned()],
            ..digest_trunk("Registrar", Some("carrier secret for the office"))
        },
    )
    .await
    .expect("trunk");

    assert!(
        trunks::list(database, &other)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(matches!(
        trunks::get(database, &other, &trunk.id).await,
        Err(Error::NotFound("trunk"))
    ));
    assert!(matches!(
        trunks::update(
            database,
            by_operator,
            &other,
            Some(&key),
            &trunk.id,
            &ip_trunk("Taken over", &[])
        )
        .await,
        Err(Error::NotFound("trunk"))
    ));
    assert!(matches!(
        trunks::delete(database, by_operator, &other, &trunk.id).await,
        Err(Error::NotFound("trunk"))
    ));
    let malformed = TrunkId::new("not-a-uuid");
    assert!(matches!(
        trunks::get(database, &tenant, &malformed).await,
        Err(Error::NotFound("trunk"))
    ));
    assert!(matches!(
        trunks::update(
            database,
            by,
            &tenant,
            None,
            &malformed,
            &ip_trunk("Registrar", &[])
        )
        .await,
        Err(Error::NotFound("trunk"))
    ));
    assert!(matches!(
        trunks::delete(database, by, &tenant, &malformed).await,
        Err(Error::NotFound("trunk"))
    ));

    assert_eq!(
        trunks::get(database, &tenant, &trunk.id)
            .await
            .expect("still there"),
        trunk
    );
    assert!(
        audit::list(database, AuditScope::Tenant(&other), None, 50)
            .await
            .expect("audit log")
            .iter()
            .all(|entry| !entry.action.starts_with("trunk."))
    );
    test.finish().await.expect("cleanup");
}

/// An INSERT of a trunk authenticated by address, with `overrides` replacing or adding columns as SQL
/// literals, the way a buggy write would reach the table.
fn raw_trunk(overrides: &[(&str, &str)]) -> String {
    let mut columns = vec![
        ("name", "'Raw'"),
        ("direction", "'both'"),
        ("host", "'sip.example.com'"),
        ("port", "5060"),
        ("transport", "'udp'"),
        ("authentication", "'ip'"),
        ("username", "NULL"),
        ("password", "NULL"),
        ("realm", "NULL"),
        ("registers", "false"),
        ("registration_interval", "3600"),
    ];
    for (column, value) in overrides {
        match columns.iter_mut().find(|(name, _)| name == column) {
            Some(existing) => existing.1 = value,
            None => columns.push((column, value)),
        }
    }
    let names: Vec<&str> = columns.iter().map(|(name, _)| *name).collect();
    let values: Vec<&str> = columns.iter().map(|(_, value)| *value).collect();
    format!(
        "INSERT INTO trunks (tenant_id, {}) VALUES ($1::text::uuid, {})",
        names.join(", "),
        values.join(", ")
    )
}

#[tokio::test]
async fn the_database_refuses_a_trunk_whose_settings_contradict_each_other() {
    let (test, tenant, _) = set_up().await;
    let connection = test.database.get().await.expect("connection");
    const DIGEST: (&str, &str) = ("authentication", "'digest'");
    const USERNAME: (&str, &str) = ("username", "'office@pbx.example.com'");
    const SEALED: (&str, &str) = ("password", "'\\x01'::bytea");

    for (what, overrides) in [
        ("digest without a username", vec![DIGEST, SEALED]),
        ("digest without a password", vec![DIGEST, USERNAME]),
        ("an address trunk with a username", vec![USERNAME]),
        ("an address trunk with a password", vec![SEALED]),
        (
            "an address trunk with a realm",
            vec![("realm", "'sip.example.com'")],
        ),
        ("registering by address", vec![("registers", "true")]),
        ("port 0", vec![("port", "0")]),
        ("port 65536", vec![("port", "65536")]),
        (
            "an interval under a minute",
            vec![("registration_interval", "59")],
        ),
        (
            "an interval over a day",
            vec![("registration_interval", "86401")],
        ),
        ("an unknown direction", vec![("direction", "'sideways'")]),
        ("an unknown transport", vec![("transport", "'sctp'")]),
        (
            "an unknown authentication",
            vec![("authentication", "'none'")],
        ),
        (
            "a host with a port",
            vec![("host", "'sip.example.com:5060'")],
        ),
        ("a host in upper case", vec![("host", "'SIP.example.com'")]),
        ("an IPv4 host out of range", vec![("host", "'192.0.2.256'")]),
        (
            "a username with a space",
            vec![DIGEST, SEALED, ("username", "'office pbx'")],
        ),
        (
            "a username with a quote",
            vec![DIGEST, SEALED, ("username", "'a\"b'")],
        ),
        (
            "a username with a backslash",
            vec![DIGEST, SEALED, ("username", "'a\\b'")],
        ),
        (
            "a username that is not ASCII",
            vec![DIGEST, SEALED, ("username", "'bü'")],
        ),
        (
            "a username siphon-sip would expand",
            vec![DIGEST, SEALED, ("username", "'a${b}'")],
        ),
        (
            "a realm with a quote",
            vec![DIGEST, SEALED, USERNAME, ("realm", "'a\"b'")],
        ),
        (
            "a realm siphon-sip would expand",
            vec![DIGEST, SEALED, USERNAME, ("realm", "'a${b}'")],
        ),
        (
            "a contact user that is not hex",
            vec![("contact_user", "'abc'")],
        ),
    ] {
        let refused = connection
            .execute(&raw_trunk(&overrides), &[&tenant.as_str()])
            .await
            .expect_err(what);
        assert_eq!(
            refused.code(),
            Some(&SqlState::CHECK_VIOLATION),
            "{what}: {refused}"
        );
    }

    for (name, overrides) in [
        ("'By address'", vec![("host", "'192.0.2.10'")]),
        (
            "'By digest'",
            vec![
                DIGEST,
                USERNAME,
                SEALED,
                ("realm", "'sip.example.com'"),
                ("registers", "true"),
                ("host", "'[2001:db8::10]'"),
            ],
        ),
    ] {
        let mut overrides = overrides;
        overrides.push(("name", name));
        connection
            .execute(&raw_trunk(&overrides), &[&tenant.as_str()])
            .await
            .expect(name);
    }

    // A source network names a trunk of its own organisation, and overlaps no other network.
    let trunk: String = connection
        .query_one("SELECT id::text FROM trunks WHERE name = 'By address'", &[])
        .await
        .expect("trunk")
        .get(0);
    let other: String = connection
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ('Other Office', 'Europe/Amsterdam')
             RETURNING id::text",
            &[],
        )
        .await
        .expect("second organisation")
        .get(0);
    let add_network = "INSERT INTO trunk_source_networks (tenant_id, trunk_id, network)
                       VALUES ($1::text::uuid, $2::text::uuid, $3::text::cidr)";
    assert!(refused_as_foreign(
        connection
            .execute(add_network, &[&other, &trunk, &"198.51.100.0/24"])
            .await
    ));
    connection
        .execute(add_network, &[&tenant.as_str(), &trunk, &"198.51.100.0/24"])
        .await
        .expect("network");
    let overlapping = connection
        .execute(
            add_network,
            &[&tenant.as_str(), &trunk, &"198.51.100.128/25"],
        )
        .await
        .expect_err("overlapping network");
    assert_eq!(overlapping.code(), Some(&SqlState::EXCLUSION_VIOLATION));
    let mapped = connection
        .execute(
            add_network,
            &[&tenant.as_str(), &trunk, &"::ffff:203.0.113.0/120"],
        )
        .await
        .expect_err("an IPv4 network written as IPv6");
    assert_eq!(mapped.code(), Some(&SqlState::CHECK_VIOLATION));

    // Nothing wider than a /16 for IPv4 or a /32 for IPv6, so no organisation holds a range that
    // keeps every other out.
    for too_wide in ["0.0.0.0/0", "203.0.0.0/15", "2001:db8::/31"] {
        let refused = connection
            .execute(add_network, &[&tenant.as_str(), &trunk, &too_wide])
            .await
            .expect_err(too_wide);
        assert_eq!(
            refused.code(),
            Some(&SqlState::CHECK_VIOLATION),
            "{too_wide}: {refused}"
        );
    }
    for widest in ["203.0.0.0/16", "2001:db8::/32"] {
        connection
            .execute(add_network, &[&tenant.as_str(), &trunk, &widest])
            .await
            .expect(widest);
    }
    drop(connection);
    test.finish().await.expect("cleanup");
}

/// `sha256sum` of `wav(2500)`, 8 kHz mono 16-bit PCM silence, written out byte for byte.
const WAV_2500_SHA256: &str = "4f8fbabb7c835cb25905e04f36fb58f39c664459cbcb4bac6e5a76bce972f4cd";
/// `sha256sum` of `pcm_wav(1200, 16_000, 2)`.
const PCM_1200_16000_STEREO_SHA256: &str =
    "fd5a50eb9ef0e22748d5e6606b4686f3cfbd10174b69c60bd53785c849315ce7";

/// A prompt's audio and the hash stored beside it, as the database holds them.
async fn stored_audio_and_hash(test: &TestDatabase, id: &str) -> (Vec<u8>, String) {
    let connection = test.database.get().await.expect("connection");
    let row = connection
        .query_one(
            "SELECT audio, encode(audio_sha256, 'hex') FROM prompts WHERE id = $1::text::uuid",
            &[&id],
        )
        .await
        .expect("prompt");
    (row.get(0), row.get(1))
}

fn sha256_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[tokio::test]
async fn a_prompt_keeps_the_sha_256_of_its_audio_through_upload_and_replace() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let others = prompts::create(
        database,
        Actor::Operator(&operator),
        &other,
        "Welcome",
        &wav(2500),
    )
    .await
    .expect("the other organisation's prompt");

    let prompt = prompts::create(database, by, &tenant, "Welcome", &wav(2500))
        .await
        .expect("upload");
    let (audio, hash) = stored_audio_and_hash(&test, prompt.id.as_str()).await;
    assert_eq!(audio, wav(2500));
    assert_eq!(hash, WAV_2500_SHA256);
    assert_eq!(hash, sha256_hex(&audio));
    let tag = format!("\"{WAV_2500_SHA256}\"");
    assert_eq!(
        prompts::audio_entity_tag(database, &tenant, &prompt.id)
            .await
            .expect("tag"),
        tag
    );
    let served = prompts::audio(database, &tenant, &prompt.id)
        .await
        .expect("audio");
    // The digest names the file the media engine plays the prompt from; quoted it is the entity tag.
    assert_eq!(served.digest, WAV_2500_SHA256);
    assert_eq!((served.entity_tag(), served.wav), (tag.clone(), audio));

    let replacement = pcm_wav(1200, 16_000, 2);
    prompts::replace_audio(database, by, &tenant, &prompt.id, &replacement)
        .await
        .expect("replace");
    let (audio, hash) = stored_audio_and_hash(&test, prompt.id.as_str()).await;
    assert_eq!(audio, replacement);
    assert_eq!(hash, PCM_1200_16000_STEREO_SHA256);
    assert_eq!(hash, sha256_hex(&audio));
    assert_eq!(
        prompts::audio_entity_tag(database, &tenant, &prompt.id)
            .await
            .expect("tag"),
        format!("\"{PCM_1200_16000_STEREO_SHA256}\"")
    );

    // A refused replacement keeps the hash with the audio it kept.
    assert!(matches!(
        prompts::replace_audio(database, by, &tenant, &prompt.id, b"ID3 not a wav").await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        stored_audio_and_hash(&test, prompt.id.as_str()).await.1,
        PCM_1200_16000_STEREO_SHA256
    );

    // The other organisation's prompt of the same name keeps its own audio and hash, and neither
    // organisation reads the other's tag.
    assert_eq!(
        stored_audio_and_hash(&test, others.id.as_str()).await,
        (wav(2500), WAV_2500_SHA256.to_owned())
    );
    assert!(matches!(
        prompts::audio_entity_tag(database, &other, &prompt.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        prompts::audio_entity_tag(database, &tenant, &PromptId::from("not-a-uuid")).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn prompts_stored_before_their_audio_hash_get_it_from_the_migration_and_older_releases_keep_it_right()
 {
    // Schema 15 is the last whose release stored prompts without the hash.
    let test = TestDatabase::migrated_to(15).await.expect("test database");
    let database = &test.database;
    let mut connection = database.get().await.expect("connection");
    let new_tenant = "INSERT INTO tenants (name, time_zone) VALUES ($1, 'UTC') RETURNING id::text";
    let office: String = connection
        .query_one(new_tenant, &[&"Example Office"])
        .await
        .expect("organisation")
        .get(0);
    let other: String = connection
        .query_one(new_tenant, &[&"Other Office"])
        .await
        .expect("second organisation")
        .get(0);
    // What a release before schema 16 runs to add a prompt and to replace its audio.
    let older_insert =
        "INSERT INTO prompts (tenant_id, name, duration_ms, sample_rate, channels, audio)
                        VALUES ($1::text::uuid, $2, $3, $4, $5, $6) RETURNING id::text";
    let older_replace =
        "UPDATE prompts SET duration_ms = $3, sample_rate = $4, channels = $5, audio = $6
                         WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid";
    let welcome: String = connection
        .query_one(
            older_insert,
            &[&office, &"Welcome", &2500i64, &8000i32, &1i16, &wav(2500)],
        )
        .await
        .expect("prompt as an older release stored it")
        .get(0);
    let others: String = connection
        .query_one(
            older_insert,
            &[
                &other,
                &"Welcome",
                &1200i64,
                &16_000i32,
                &2i16,
                &pcm_wav(1200, 16_000, 2),
            ],
        )
        .await
        .expect("the other organisation's prompt")
        .get(0);

    let report = migrate(&mut connection, MIGRATIONS).await.expect("migrate");
    assert_eq!(
        report.applied.first(),
        Some(&16),
        "the audio hash migration is the first applied past schema 15"
    );
    assert_eq!(
        stored_audio_and_hash(&test, &welcome).await,
        (wav(2500), WAV_2500_SHA256.to_owned())
    );
    assert_eq!(
        stored_audio_and_hash(&test, &others).await,
        (
            pcm_wav(1200, 16_000, 2),
            PCM_1200_16000_STEREO_SHA256.to_owned()
        )
    );
    let tenant = TenantId::new(office.clone());
    assert_eq!(
        prompts::audio_entity_tag(database, &tenant, &PromptId::from(welcome.clone()))
            .await
            .expect("tag"),
        format!("\"{WAV_2500_SHA256}\"")
    );

    // An older release still running next to this one adds prompts and replaces their audio without
    // naming the hash, and the hash follows the audio.
    connection
        .execute(
            older_replace,
            &[
                &office,
                &welcome,
                &1200i64,
                &16_000i32,
                &2i16,
                &pcm_wav(1200, 16_000, 2),
            ],
        )
        .await
        .expect("an older release replaces the audio");
    assert_eq!(
        stored_audio_and_hash(&test, &welcome).await.1,
        PCM_1200_16000_STEREO_SHA256
    );
    let added: String = connection
        .query_one(
            older_insert,
            &[&office, &"Hold", &2500i64, &8000i32, &1i16, &wav(2500)],
        )
        .await
        .expect("an older release adds a prompt")
        .get(0);
    assert_eq!(
        stored_audio_and_hash(&test, &added).await.1,
        WAV_2500_SHA256
    );
    assert_eq!(
        stored_audio_and_hash(&test, &others).await.1,
        PCM_1200_16000_STEREO_SHA256,
        "the other organisation's prompt is untouched"
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_prompts_entity_tag_is_read_without_reading_its_audio() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let prompt = prompts::create(
        database,
        Actor::User(&administrator),
        &tenant,
        "Welcome",
        &wav(2500),
    )
    .await
    .expect("upload");

    // A role that may read every column of prompts but the audio: a query that touches the audio is
    // refused, so the tag's query is proven not to.
    let connection = database.get().await.expect("connection");
    let (role, database_name): (String, String) = {
        let row = connection
            .query_one(
                "SELECT 'siphon_pbx_test_reader_' || replace(gen_random_uuid()::text, '-', ''),
                        current_database()",
                &[],
            )
            .await
            .expect("names");
        (row.get(0), row.get(1))
    };
    connection
        .batch_execute(&format!(
            "CREATE ROLE {role} LOGIN PASSWORD '{PASSWORD}';
             GRANT SELECT (id, tenant_id, name, duration_ms, sample_rate, channels, audio_sha256,
                           created_at) ON prompts TO {role};"
        ))
        .await
        .expect("reader role");
    let mut config: tokio_postgres::Config = std::env::var("SIPHON_PBX_TEST_DATABASE_URL")
        .expect("test database url")
        .parse()
        .expect("url");
    config.user(&role).password(PASSWORD).dbname(&database_name);
    let reader = siphon_pbx_core::db::Database::with_postgres_config(config, 1);

    let read = prompts::audio_entity_tag(&reader, &tenant, &prompt.id).await;
    let refused = prompts::audio(&reader, &tenant, &prompt.id).await;
    drop(reader);
    connection
        .batch_execute(&format!("DROP OWNED BY {role}; DROP ROLE {role};"))
        .await
        .expect("drop the reader role");
    drop(connection);

    assert_eq!(read.expect("tag"), format!("\"{WAV_2500_SHA256}\""));
    match refused {
        Err(Error::Database(error)) => assert_eq!(
            error.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{error}"
        ),
        other => panic!("expected reading the audio to be refused, got {other:?}"),
    }
    test.finish().await.expect("cleanup");
}

/// The organisation's phones registering at this node: the organisation gets the SIP domain its phones
/// register under (`sip.office.test`), which is how a registration is told whose it is, and this node is
/// registered as a member, as a running process registers itself, since what a node writes counts only
/// while the node is a member ([`instances::live_nodes`]).
async fn registering(test: &TestDatabase, tenant: &TenantId) -> instances::NodeId {
    let operator = the_operator(test).await;
    tenants::set_sip_domain(
        &test.database,
        &operator,
        tenant,
        Some(&Hostname::parse("sip.office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    let node = instances::NodeId::default();
    instances::register(
        &test.database,
        &node,
        &instances::Role::default(),
        "test",
        latest_version(),
    )
    .await
    .expect("register this node");
    node
}

/// One AoR's bindings, each a contact with the source it registered from.
fn aor_bindings(aor: &str, bindings: &[(&str, Option<&str>, i64)]) -> AorBindings {
    AorBindings {
        aor: aor.to_owned(),
        bindings: bindings
            .iter()
            .map(|(contact, source, expires_secs)| Binding {
                contact: (*contact).to_owned(),
                source: source.map(str::to_owned),
                expires_secs: *expires_secs,
            })
            .collect(),
    }
}

const TLS_AOR: &str = "sip:201@sip.office.test:5061";
const TLS_CONTACT: &str = "sip:201@192.0.2.50:5061;transport=tls";
const TLS_SOURCE: &str = "sip:192.0.2.50:5061;transport=tls";

#[tokio::test]
async fn an_extension_registers_and_deregisters() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node = registering(&test, &tenant).await;

    assert!(
        registrations::list_extensions(database, &tenant)
            .await
            .expect("list")
            .is_empty()
    );

    registrations::record_extension(
        database,
        &node,
        &aor_bindings(TLS_AOR, &[(TLS_CONTACT, Some(TLS_SOURCE), 3600)]),
    )
    .await
    .expect("record");

    let live = registrations::list_extensions(database, &tenant)
        .await
        .expect("list");
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].number.as_str(), "201");
    assert_eq!(live[0].contacts.len(), 1);
    assert_eq!(live[0].contacts[0].source.as_deref(), Some(TLS_SOURCE));
    assert_eq!(live[0].contacts[0].node, node.as_str());
    // A ring dials the exact AoR the registrar keyed, port included.
    assert_eq!(
        registrations::dial_aor(database, &tenant, "201")
            .await
            .expect("dial aor"),
        Some(TLS_AOR.to_owned())
    );

    // A deregister (or an expiry) arrives as an event with no bindings, leaving it offline.
    registrations::record_extension(database, &node, &aor_bindings(TLS_AOR, &[]))
        .await
        .expect("deregister");
    assert!(
        registrations::list_extensions(database, &tenant)
            .await
            .expect("list")
            .is_empty()
    );
    // With no live binding there is no AoR to dial; the caller falls back to the built one.
    assert_eq!(
        registrations::dial_aor(database, &tenant, "201")
            .await
            .expect("dial aor"),
        None
    );

    test.finish().await.expect("cleanup");
}

/// An AoR for a SIP domain no organisation has stores nothing, and the one beside it in the same read
/// that does is stored: so the first is left out for what it names, not because the read stored nothing.
#[tokio::test]
async fn a_registration_for_a_domain_no_organisation_has_is_left_out() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node = registering(&test, &tenant).await;
    registrations::replace_extensions(
        database,
        &node,
        &[
            aor_bindings(
                "sip:201@nobody.example.test",
                &[(TLS_CONTACT, Some(TLS_SOURCE), 3600)],
            ),
            aor_bindings(TLS_AOR, &[(TLS_CONTACT, Some(TLS_SOURCE), 3600)]),
        ],
    )
    .await
    .expect("replace");
    let rows: i64 = database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT count(*) FROM extension_registrations", &[])
        .await
        .expect("count")
        .get(0);
    assert_eq!(rows, 1);
    let live = registrations::list_extensions(database, &tenant)
        .await
        .expect("list");
    assert_eq!(live.len(), 1);
    test.finish().await.expect("cleanup");
}

/// A queue's retry pause may not be zero, and a second is admitted.
///
/// **It is the one setting a live queue turns into a hot loop.** The pause is how long an agent who did
/// not take an offer is left alone, and the engine offers the caller to whoever is free the moment nobody
/// is resting — so with zero, an agent on another call is free again in the instant their phone answered
/// busy, and the queue rings them as fast as the refusals come back. Harmless while a queue ran only in
/// the simulator; a dial a second at best on a live call.
///
/// The one-second case beside it is the positive control: without it this would pass against a check that
/// had started refusing every queue there is.
#[tokio::test]
async fn a_queues_retry_pause_may_not_be_zero() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let with_pause = |seconds: u16| QueueSettings {
        name: format!("Sales {seconds}"),
        strategy: QueueStrategy::LeastRecent,
        max_wait_secs: 180,
        join_when_empty: true,
        leave_when_empty: false,
        hold_music: None,
        announcements: None,
        agent_ring_secs: 20,
        agent_retry_secs: seconds,
        wrap_up_secs: 15,
        members: Vec::new(),
    };
    match queues::create(database, by, &tenant, &with_pause(0)).await {
        Err(Error::Invalid(reason)) => assert!(
            reason.contains("the retry pause") && reason.contains("between 1"),
            "{reason}"
        ),
        other => panic!("a retry pause of zero should be refused, got {other:?}"),
    }
    queues::create(database, by, &tenant, &with_pause(1))
        .await
        .expect("a pause of one second is a pause");
    test.finish().await.expect("cleanup");
}

/// An extension whose phone is registered reads as **available** in the directory a flow runs against,
/// and one whose phone is not reads as unavailable.
///
/// **A queue cannot ring anybody without this**, which is why it is a test of its own and not a line in
/// the registration test above. `QueueEngine::choose` only offers a caller to a member the directory
/// calls available and `staffed` only counts one it does not call unavailable, so while every extension
/// read as unavailable here — which it did, on the grounds that live state had no source — a live queue
/// would have played hold music to a caller and rung nobody at all, for ever.
///
/// The deregister at the end is the positive control: without it this would pass identically against a
/// directory that called every extension available, which is wrong in the other direction and would
/// have a queue ringing phones that are switched off.
#[tokio::test]
async fn a_registered_extension_is_available_in_the_directory_and_an_unregistered_one_is_not() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let alex = ExtensionId::from("201");

    // `set_up` gives the organisation its extensions; none of their phones has registered yet.
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        seen.extension_state(&alex),
        ExtensionState::Unavailable,
        "nothing has registered, so nothing is available"
    );

    let node = registering(&test, &tenant).await;
    registrations::record_extension(
        database,
        &node,
        &aor_bindings(TLS_AOR, &[(TLS_CONTACT, Some(TLS_SOURCE), 3600)]),
    )
    .await
    .expect("record");

    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        seen.extension_state(&alex),
        ExtensionState::Available,
        "a phone with a live binding is somebody a queue can ring"
    );
    // And an extension of the same organisation whose phone has not registered is not, in the same
    // snapshot — so "available" is read per extension rather than being a property of the read.
    assert_eq!(
        seen.extension_state(&ExtensionId::from("202")),
        ExtensionState::Unavailable
    );

    registrations::record_extension(database, &node, &aor_bindings(TLS_AOR, &[]))
        .await
        .expect("deregister");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        seen.extension_state(&alex),
        ExtensionState::Unavailable,
        "the binding is gone, so the phone is not there to ring"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_extensions_contacts_gather_under_one_number() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node = registering(&test, &tenant).await;
    registrations::record_extension(
        database,
        &node,
        &aor_bindings(
            "sip:201@sip.office.test",
            &[
                ("sip:201@192.0.2.50:5061", None, 3600),
                ("sip:201@192.0.2.51:5061", None, 3600),
            ],
        ),
    )
    .await
    .expect("record");

    let live = registrations::list_extensions(database, &tenant)
        .await
        .expect("list");
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].contacts.len(), 2);

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_lapsed_binding_is_not_listed_and_prunes_away() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node = registering(&test, &tenant).await;
    registrations::record_extension(
        database,
        &node,
        &aor_bindings(
            "sip:201@sip.office.test",
            &[("sip:201@192.0.2.50", None, -1)],
        ),
    )
    .await
    .expect("record");

    assert!(
        registrations::list_extensions(database, &tenant)
            .await
            .expect("list")
            .is_empty()
    );
    assert_eq!(registrations::prune(database).await.expect("prune"), 1);
    assert_eq!(registrations::prune(database).await.expect("prune"), 0);

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_registering_trunk_is_matched_by_its_aor_and_its_state_is_kept() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = master_key();
    let trunk = trunks::create(
        database,
        by,
        &tenant,
        Some(&key),
        &digest_trunk("Carrier", Some("s3cret")),
    )
    .await
    .expect("trunk");

    // The registration event's AoR (sip:<username>@<host>) resolves to this trunk.
    let matched = registrations::trunk_for(
        database,
        "office@pbx.example.com",
        &Hostname::parse("registrar.example.com").unwrap(),
    )
    .await
    .expect("trunk_for")
    .expect("a match");
    assert_eq!(matched, (tenant.clone(), trunk.id.clone()));

    // A username no registering trunk has matches nothing.
    assert!(
        registrations::trunk_for(
            database,
            "someone-else",
            &Hostname::parse("registrar.example.com").unwrap(),
        )
        .await
        .expect("trunk_for")
        .is_none()
    );

    // Registered, then failed: one row, updated in place.
    let node = registering(&test, &tenant).await;
    let report = |state, expires_secs, failure_count, status_code| TrunkReport {
        aor: "sip:office@pbx.example.com@registrar.example.com".to_owned(),
        state,
        expires_secs,
        failure_count,
        status_code,
    };
    registrations::record_trunk(
        database,
        &node,
        &report(Some(TrunkState::Registered), 1800, 0, None),
    )
    .await
    .expect("record registered");
    let listed = registrations::list_trunks(database, &tenant)
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].trunk_id, trunk.id);
    assert_eq!(listed[0].node, node.as_str());
    assert_eq!(listed[0].state, TrunkState::Registered);
    assert!(listed[0].expires_at.is_some());

    registrations::record_trunk(
        database,
        &node,
        &report(Some(TrunkState::Failed), 0, 3, Some(403)),
    )
    .await
    .expect("record failed");
    let listed = registrations::list_trunks(database, &tenant)
        .await
        .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].state, TrunkState::Failed);
    assert_eq!(listed[0].status_code, Some(403));
    assert_eq!(listed[0].failure_count, 3);
    assert_eq!(listed[0].expires_at, None);

    // An attempt in flight changes nothing stored.
    registrations::record_trunk(database, &node, &report(None, 0, 3, None))
        .await
        .expect("record in flight");
    let listed = registrations::list_trunks(database, &tenant)
        .await
        .expect("list");
    assert_eq!(listed[0].state, TrunkState::Failed);

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_provisioning_link_hands_a_phone_its_configuration_once_and_then_never_again() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let number = ExtensionId::from("201");

    // Nothing to provision until the extension has a credential: the document is built from the
    // digest, so without one there is nothing for a phone to register with.
    assert!(matches!(
        provisioning::issue(database, &administrator, &tenant, &number).await,
        Err(Error::Conflict(_))
    ));
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    assert!(
        matches!(
            provisioning::issue(database, &administrator, &tenant, &number).await,
            Err(Error::Conflict(_))
        ),
        "a SIP domain alone is not a credential"
    );
    let credential = sip_credentials::issue(database, by, &tenant, &number)
        .await
        .expect("password");

    // An extension that does not exist has no link either.
    assert!(matches!(
        provisioning::issue(database, &administrator, &tenant, &ExtensionId::from("299")).await,
        Err(Error::NotFound("extension"))
    ));

    let link = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("link");
    assert_eq!(link.token.len(), 64, "32 random bytes in hex");
    assert!(link.expires_at > now(), "not already expired");

    // The token itself is not stored, only its hash, so the database cannot hand the link out again.
    let connection = database.get().await.expect("connection");
    let stored: String = connection
        .query_one(
            "SELECT row_to_json(extension_provisioning_tokens)::text
             FROM extension_provisioning_tokens",
            &[],
        )
        .await
        .expect("stored token")
        .get(0);
    assert!(!stored.contains(&link.token), "{stored}");

    // A wrong token, and another organisation's, are the same answer as no token at all.
    let elsewhere = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("other organisation");
    assert!(matches!(
        provisioning::redeem(database, &tenant, &"0".repeat(64)).await,
        Err(Error::NotFound("provisioning link"))
    ));
    assert!(matches!(
        provisioning::redeem(database, &elsewhere, &link.token).await,
        Err(Error::NotFound("provisioning link"))
    ));

    // Spent once, it returns exactly what the phone needs, and the digest is the one siphon-sip
    // checks a REGISTER against.
    let profile = provisioning::redeem(database, &tenant, &link.token)
        .await
        .expect("redeem");
    assert_eq!(profile.number, "201");
    let provisioning::Account::Pbx {
        sip_domain,
        realm,
        ha1_md5,
    } = &profile.account
    else {
        panic!("an extension with no IMS line registers here");
    };
    assert_eq!(sip_domain, "office.test");
    assert_eq!(realm, "office.test");
    assert_eq!(
        *ha1_md5,
        sip_credentials::ha1_md5("201", "office.test", &credential.password)
    );
    assert_eq!(
        what_siphon_sip_reads(&test, "201", "office.test").await,
        vec![(
            ha1_md5.clone(),
            sip_credentials::ha1_sha256("201", "office.test", &credential.password)
        )]
    );

    // And never again.
    assert!(matches!(
        provisioning::redeem(database, &tenant, &link.token).await,
        Err(Error::NotFound("provisioning link"))
    ));

    // Issuing a new link voids the one before it, used or not, so a link left in a chat window
    // stops working the moment a fresh one is made.
    let first = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("first");
    let second = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("second");
    assert!(matches!(
        provisioning::redeem(database, &tenant, &first.token).await,
        Err(Error::NotFound("provisioning link"))
    ));
    provisioning::redeem(database, &tenant, &second.token)
        .await
        .expect("the newest link works");

    // A link that has run out of time is no different from one that never existed.
    let expired = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("link");
    connection
        .execute(
            "UPDATE extension_provisioning_tokens
             SET issued_at = now() - interval '2 hours', expires_at = now() - interval '1 hour'",
            &[],
        )
        .await
        .expect("age the link");
    assert!(matches!(
        provisioning::redeem(database, &tenant, &expired.token).await,
        Err(Error::NotFound("provisioning link"))
    ));

    // Handing out a credential is an administrator's decision, so it is in the organisation's audit
    // log; spending a link has no actor to record and is written on the token row instead.
    let entries = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit log");
    assert!(
        entries
            .iter()
            .any(|entry| entry.action == "provisioning.issued" && entry.subject == "201"),
        "{entries:?}"
    );
    assert!(
        !entries
            .iter()
            .any(|entry| entry.action == "provisioning.used"),
        "a link is spent by whoever holds it, and there is nobody to name"
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_provisioning_link_stops_working_when_the_organisations_sip_domain_moves_on() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let number = ExtensionId::from("201");
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    sip_credentials::issue(database, Actor::User(&administrator), &tenant, &number)
        .await
        .expect("password");
    let link = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("link");

    // The digest was made for the old realm, so it answers no challenge in the new one. A phone set
    // up from this link would fail to register, so the link stops working rather than handing out a
    // configuration that cannot work, and a new link is refused until the password is reissued.
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("new.office.test").unwrap()),
    )
    .await
    .expect("new SIP domain");
    assert!(matches!(
        provisioning::redeem(database, &tenant, &link.token).await,
        Err(Error::NotFound("provisioning link"))
    ));
    assert!(matches!(
        provisioning::issue(database, &administrator, &tenant, &number).await,
        Err(Error::Conflict(_))
    ));

    sip_credentials::issue(database, Actor::User(&administrator), &tenant, &number)
        .await
        .expect("new password");
    let link = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("link");
    let profile = provisioning::redeem(database, &tenant, &link.token)
        .await
        .expect("redeem");
    assert!(matches!(
        &profile.account,
        provisioning::Account::Pbx { sip_domain, realm, .. }
            if sip_domain == "new.office.test" && realm == "new.office.test"
    ));

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn deleting_an_extension_takes_its_provisioning_link_with_it() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let number = ExtensionId::from("201");
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    sip_credentials::issue(database, by, &tenant, &number)
        .await
        .expect("password");
    let link = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("link");

    extensions::delete(database, by, &tenant, &number)
        .await
        .expect("delete");
    assert!(matches!(
        provisioning::redeem(database, &tenant, &link.token).await,
        Err(Error::NotFound("provisioning link"))
    ));
    let left: i64 = database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT count(*) FROM extension_provisioning_tokens", &[])
        .await
        .expect("count")
        .get(0);
    assert_eq!(left, 0, "the token goes with the extension");

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_keeps_its_dialling_plan_and_refuses_one_it_could_not_use() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    // It has the plan it was created with: an organisation is never created without one.
    assert_eq!(
        organisation::dialling_plan(database, &tenant)
            .await
            .expect("read"),
        Some(a_plan())
    );

    let plan = NumberPlan {
        country_code: "99".to_owned(),
        national_prefix: "0".to_owned(),
        international_prefix: "00".to_owned(),
        emergency_numbers: vec!["112".to_owned()],
        premium_prefixes: vec!["90".to_owned()],
    };
    assert_eq!(
        organisation::set_dialling_plan(database, by, &tenant, &plan)
            .await
            .expect("set"),
        plan
    );
    assert_eq!(
        organisation::dialling_plan(database, &tenant)
            .await
            .expect("read")
            .as_ref(),
        Some(&plan),
        "it survives the round trip through storage"
    );

    // A plan nothing could be dialled under is refused before it is stored, and the stored one stays.
    let unusable = NumberPlan {
        international_prefix: String::new(),
        ..plan.clone()
    };
    assert!(matches!(
        organisation::set_dialling_plan(database, by, &tenant, &unusable).await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        organisation::dialling_plan(database, &tenant)
            .await
            .expect("read")
            .as_ref(),
        Some(&plan)
    );

    // Another organisation has its own plan and none of this one's.
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    assert_eq!(
        organisation::dialling_plan(database, &other)
            .await
            .expect("read"),
        Some(a_plan())
    );

    // It is replaced by another plan, never taken away: `set_dialling_plan` takes a plan, not an
    // option, so there is no call that clears one (the API refuses a null on its way in).
    let replacement = NumberPlan {
        premium_prefixes: Vec::new(),
        ..plan.clone()
    };
    assert_eq!(
        organisation::set_dialling_plan(database, by, &tenant, &replacement)
            .await
            .expect("replaced"),
        replacement
    );
    assert_eq!(
        organisation::dialling_plan(database, &tenant)
            .await
            .expect("read"),
        Some(replacement)
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_created_before_plans_were_required_can_still_be_given_one() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    // Written the way an earlier release wrote it, with no plan.
    let legacy: String = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ('Legacy Office', 'Europe/Amsterdam')
             RETURNING id::text",
            &[],
        )
        .await
        .expect("legacy organisation")
        .get(0);
    let legacy = TenantId::new(legacy);
    assert_eq!(
        organisation::dialling_plan(database, &legacy)
            .await
            .expect("read"),
        None
    );
    organisation::set_dialling_plan(database, Actor::Operator(&operator), &legacy, &a_plan())
        .await
        .expect("given one");
    assert_eq!(
        organisation::dialling_plan(database, &legacy)
            .await
            .expect("read"),
        Some(a_plan())
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_outbound_call_is_tied_to_the_connection_its_phone_registered_on() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");

    let source = "sip:198.51.100.7:47676;transport=tls";
    let node = registering(&test, &tenant).await;
    let bound = |expires_secs| {
        aor_bindings(
            TLS_AOR,
            &[(
                "sip:201@198.51.100.7:47676;transport=tls",
                Some(source),
                expires_secs,
            )],
        )
    };
    registrations::record_extension(database, &node, &bound(120))
        .await
        .expect("record");

    // The connection names the extension that registered on it, and its organisation.
    assert_eq!(
        registrations::extension_by_source(database, source)
            .await
            .expect("lookup"),
        Some((tenant.clone(), ExtensionId::from("201")))
    );
    // Another connection is nobody: one digit of the port off is a different connection.
    assert_eq!(
        registrations::extension_by_source(database, "sip:198.51.100.7:47677;transport=tls")
            .await
            .expect("lookup"),
        None,
        "a source nothing registered on names no one, so it can place no call"
    );
    // A binding that has lapsed names nobody either, so a phone that stopped registering stops
    // being able to call out.
    registrations::record_extension(database, &node, &bound(-1))
        .await
        .expect("record");
    assert_eq!(
        registrations::extension_by_source(database, source)
            .await
            .expect("lookup"),
        None
    );

    // The organisation's outbound flow.
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    assert_eq!(
        organisation::outbound_flow(database, &tenant)
            .await
            .expect("read"),
        None,
        "until one is chosen, the organisation places no outbound calls"
    );
    let ours = flows::create(database, by, &tenant, "Going out", FlowDirection::Outbound)
        .await
        .expect("flow");
    assert_eq!(
        organisation::set_outbound_flow(database, by, &tenant, Some(&ours.summary.id))
            .await
            .expect("set"),
        Some(ours.summary.id.clone())
    );
    assert_eq!(
        organisation::outbound_flow(database, &tenant)
            .await
            .expect("read"),
        Some(ours.summary.id.clone())
    );

    // Another organisation's flow is refused: theirs would place our calls through their trunks.
    let theirs = flows::create(
        database,
        Actor::Operator(&operator),
        &other,
        "Theirs",
        FlowDirection::Outbound,
    )
    .await
    .expect("flow");
    assert!(matches!(
        organisation::set_outbound_flow(database, by, &tenant, Some(&theirs.summary.id)).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        organisation::outbound_flow(database, &tenant)
            .await
            .expect("read"),
        Some(ours.summary.id.clone()),
        "the refused change left the chosen flow alone"
    );

    // Deleting the flow leaves the organisation without one rather than deleting the organisation.
    flows::delete(database, by, &tenant, &ours.summary.id)
        .await
        .expect("delete");
    assert_eq!(
        organisation::outbound_flow(database, &tenant)
            .await
            .expect("read"),
        None
    );

    test.finish().await.expect("cleanup");
}

// ---------------------------------------------------------------------------------------------------
// The AI providers an organisation configures, and prompts spoken from text.
// ---------------------------------------------------------------------------------------------------

/// A provider on an endpoint of its own, so a test can point one at a stub on loopback.
fn provider_settings(
    name: &str,
    kind: ProviderKind,
    hosting: Hosting,
    base_url: &str,
    api_key: Option<&str>,
) -> ProviderSettings {
    ProviderSettings {
        name: name.to_owned(),
        kind,
        hosting,
        base_url: base_url.to_owned(),
        api_key: api_key.map(ApiKey::new),
    }
}

fn voice_settings(
    name: &str,
    provider: &AiProviderId,
    model: &str,
    voice: Option<&str>,
) -> VoiceSettings {
    VoiceSettings {
        name: name.to_owned(),
        provider_id: provider.clone(),
        model: model.to_owned(),
        voice: voice.map(str::to_owned),
    }
}

fn model_settings(
    name: &str,
    capability: Capability,
    provider: &AiProviderId,
    model: &str,
    language: Option<&str>,
) -> ModelSettings {
    ModelSettings {
        name: name.to_owned(),
        capability,
        provider_id: provider.clone(),
        model: model.to_owned(),
        language: language.map(str::to_owned),
    }
}

/// A provider's key as it is stored, sealed.
async fn stored_api_key(test: &TestDatabase, id: &AiProviderId) -> Option<Vec<u8>> {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT api_key FROM ai_providers WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await
        .expect("provider")
        .get(0)
}

/// A stub speech endpoint on loopback: it answers each request with `answer` and records what it read.
///
/// Deliberately not a real provider. Nothing in this suite reaches the internet, and what the test is
/// about is the shape of the request we send and what we do with the answer.
async fn stub_endpoint(
    answer: Vec<u8>,
    requests: usize,
) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub endpoint");
    let base_url = format!(
        "http://{}",
        listener.local_addr().expect("the stub's address")
    );
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let answer = answer.clone();
            let sender = sender.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let count = match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(count) => count,
                    };
                    seen.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&seen).into_owned();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length: usize = text
                            .to_ascii_lowercase()
                            .split("content-length:")
                            .nth(1)
                            .and_then(|rest| rest.split("\r\n").next())
                            .and_then(|value| value.trim().parse().ok())
                            .unwrap_or(0);
                        if seen.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let _ = stream.write_all(&answer).await;
                let _ = stream.flush().await;
                let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
            });
        }
    });
    (base_url, receiver)
}

/// An HTTP/1.1 answer a stub endpoint gives.
fn http_answer(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// The column's own check and `BaseUrl::parse` have to agree, or a base URL Rust accepts is a database
/// error rather than a refusal with a reason. Every form each side produces or rejects is put to both.
#[tokio::test]
async fn the_endpoint_address_column_accepts_exactly_what_the_parser_produces() {
    let test = TestDatabase::migrated().await.expect("test database");
    let connection = test.database.get().await.expect("connection");
    let tenant: String = connection
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'UTC') RETURNING id::text",
            &[],
        )
        .await
        .expect("organisation")
        .get(0);

    // What the parser hands back, in the canonical form it stores: the column must take all of it.
    for accepted in [
        "https://api.example.com",
        "https://gateway.example.com/speech",
        "http://127.0.0.1:8000",
        "http://127.0.0.1:8000/v1",
        "http://[::1]:8000/v1",
        "http://192.0.2.7:8000",
    ] {
        let parsed = providers::BaseUrl::parse(accepted).expect(accepted);
        assert_eq!(parsed.as_str(), accepted, "the parser changed {accepted}");
        let stored = connection
            .execute(
                "INSERT INTO ai_providers (tenant_id, name, kind, hosting, base_url)
                 VALUES ($1::text::uuid, $2, 'openai-compatible', 'local', $3)",
                &[&tenant.as_str(), &accepted, &accepted],
            )
            .await;
        assert!(stored.is_ok(), "the column refused {accepted}: {stored:?}");
    }

    // A trailing slash is normalised away rather than refused, and the column refuses the raw form —
    // which is exactly why the parser's output and not the administrator's typing is what is stored.
    for (typed, stored_as) in [
        ("https://api.example.com/", "https://api.example.com"),
        (
            "  https://api.example.com/v1/  ",
            "https://api.example.com/v1",
        ),
    ] {
        let parsed = providers::BaseUrl::parse(typed).expect(typed);
        assert_eq!(parsed.as_str(), stored_as);
        let raw = connection
            .execute(
                "INSERT INTO ai_providers (tenant_id, name, kind, hosting, base_url)
                 VALUES ($1::text::uuid, $2, 'openai-compatible', 'local', $3)",
                &[&tenant.as_str(), &typed, &typed],
            )
            .await;
        assert!(raw.is_err(), "the column took {typed} unnormalised");
    }

    // What the parser refuses, the column refuses too, so neither side is the only guard.
    for refused in [
        "https://api.example.com/v1?key=abc",
        "https://api.example.com/v1#part",
        "https://user:secret@api.example.com",
        "api.example.com",
        "ftp://api.example.com",
        "https://",
        "https://api example.com",
    ] {
        assert!(
            providers::BaseUrl::parse(refused).is_err(),
            "the parser took {refused}"
        );
        let stored = connection
            .execute(
                "INSERT INTO ai_providers (tenant_id, name, kind, hosting, base_url)
                 VALUES ($1::text::uuid, $2, 'openai-compatible', 'local', $3)",
                &[&tenant.as_str(), &refused, &refused],
            )
            .await;
        assert!(stored.is_err(), "the column took {refused}");
    }

    // And the column's own rule: plain HTTP only for an endpoint declared local.
    let exposed = connection
        .execute(
            "INSERT INTO ai_providers (tenant_id, name, kind, hosting, base_url)
             VALUES ($1::text::uuid, 'Exposed', 'deepgram', 'cloud', 'http://speech.example.com')",
            &[&tenant.as_str()],
        )
        .await;
    assert!(
        exposed.is_err(),
        "the column took plain http for a cloud provider"
    );

    drop(connection);
    test.finish().await.expect("cleanup");
}

/// A provider's key is sealed to its own row under the master key, and nothing reads it back.
#[tokio::test]
async fn a_provider_key_is_sealed_to_its_row_and_never_comes_back_out() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);
    const SECRET: &str = "sk_the_organisations_own_key";

    let provider = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Speech",
            ProviderKind::Cartesia,
            Hosting::Cloud,
            "https://api.example.com",
            Some(SECRET),
        ),
    )
    .await
    .expect("add the provider");
    assert!(provider.has_api_key);
    assert_eq!(provider.endpoint_host, "api.example.com");
    assert_eq!(provider.voices, 0);

    // What is in the column is sealed: the key is not in it, and it opens only in its own row.
    let sealed = stored_api_key(&test, &provider.id)
        .await
        .expect("a sealed key");
    assert!(
        !String::from_utf8_lossy(&sealed).contains(SECRET),
        "the key is stored in the clear"
    );
    fn context(row: &str) -> Context<'_> {
        Context::new("ai_providers", "api_key", row)
    }
    assert_eq!(
        seal::open(&key, &context(provider.id.as_str()), &sealed).expect("open it"),
        SECRET.as_bytes()
    );
    // Not in another row, not in the column trunk passwords live in, and not under another key.
    let elsewhere = "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d";
    assert!(seal::open(&key, &context(elsewhere), &sealed).is_err());
    assert!(
        seal::open(
            &key,
            &Context::new("trunks", "password", provider.id.as_str()),
            &sealed
        )
        .is_err()
    );
    assert!(
        seal::open(
            &MasterKey::new([0x5a; 32]),
            &context(provider.id.as_str()),
            &sealed
        )
        .is_err()
    );

    // A provider as read back says only whether it has a key, and its JSON carries no field for one.
    let read = providers::get(database, &tenant, &provider.id)
        .await
        .expect("read it back");
    let json = serde_json::to_string(&read).expect("serialize");
    assert!(!json.contains(SECRET), "the key leaks into {json}");
    // No field for the key at all, only whether there is one. (Spelled with the quotes, so the
    // `has_api_key` this asserts is present does not satisfy it by accident.)
    assert!(!json.contains("\"api_key\""), "{json}");
    assert!(json.contains("\"has_api_key\":true"), "{json}");
    let listed = providers::list(database, &tenant).await.expect("list");
    let json = serde_json::to_string(&listed).expect("serialize");
    assert!(!json.contains(SECRET), "the key leaks into {json}");

    // A change that sends no key keeps the stored one, byte for byte.
    let unchanged = providers::update(
        database,
        by,
        &tenant,
        Some(&key),
        &provider.id,
        &provider_settings(
            "Speech service",
            ProviderKind::Cartesia,
            Hosting::Cloud,
            "https://api.example.com",
            None,
        ),
    )
    .await
    .expect("rename it");
    assert_eq!(unchanged.name, "Speech service");
    assert!(unchanged.has_api_key);
    assert_eq!(
        stored_api_key(&test, &provider.id).await.as_deref(),
        Some(&sealed[..])
    );

    // A change that sends one replaces it, and the new sealed value differs even for the same key.
    providers::update(
        database,
        by,
        &tenant,
        Some(&key),
        &provider.id,
        &provider_settings(
            "Speech service",
            ProviderKind::Cartesia,
            Hosting::Cloud,
            "https://api.example.com",
            Some(SECRET),
        ),
    )
    .await
    .expect("replace the key");
    let resealed = stored_api_key(&test, &provider.id).await.expect("a key");
    assert_ne!(resealed, sealed, "a fresh seal must use a fresh nonce");
    assert_eq!(
        seal::open(&key, &context(provider.id.as_str()), &resealed).expect("open it"),
        SECRET.as_bytes()
    );

    // Without the master key a provider with a key cannot be stored at all, rather than stored bare.
    let refused = providers::create(
        database,
        by,
        &tenant,
        None,
        &provider_settings(
            "Second",
            ProviderKind::Deepgram,
            Hosting::Cloud,
            "https://api.example.com",
            Some(SECRET),
        ),
    )
    .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");

    test.finish().await.expect("cleanup");
}

/// Providers and voices are one organisation's, and a self-hosted endpoint is configured like a hosted
/// one: the same kind, told apart only by its base URL.
#[tokio::test]
async fn providers_and_voices_are_per_organisation_and_local_is_configured_like_hosted() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);

    let hosted = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Hosted speech",
            ProviderKind::OpenAiCompatible,
            Hosting::Cloud,
            "https://api.example.com",
            Some("sk-hosted"),
        ),
    )
    .await
    .expect("the hosted provider");
    let local = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Our own box",
            ProviderKind::OpenAiCompatible,
            Hosting::Local,
            "http://127.0.0.1:8000",
            None,
        ),
    )
    .await
    .expect("the local provider");
    assert_eq!(hosted.kind, local.kind);
    assert!(!local.has_api_key);
    assert_eq!(local.endpoint_host, "127.0.0.1");
    assert_eq!(local.hosting, Hosting::Local);

    // A voice on each. This kind needs an identifier beside the model, so one without is refused.
    let voice = providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings(
            "Receptionist",
            &hosted.id,
            "a-speech-model",
            Some("a-voice"),
        ),
    )
    .await
    .expect("a voice");
    assert_eq!(voice.provider_name, "Hosted speech");
    assert_eq!(voice.endpoint_host, "api.example.com");
    let refused = providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings("Nameless", &hosted.id, "a-speech-model", None),
    )
    .await;
    assert!(matches!(refused, Err(Error::Invalid(_))), "{refused:?}");
    providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings("On our box", &local.id, "a-local-model", Some("a-voice")),
    )
    .await
    .expect("a voice on the local provider");
    assert_eq!(
        providers::get(database, &tenant, &hosted.id)
            .await
            .expect("read back")
            .voices,
        1
    );

    // Another organisation sees none of it and cannot reach any of it by id.
    let other = TenantId::new(
        database
            .get()
            .await
            .expect("connection")
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Other Office', 'Europe/Amsterdam')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("second organisation")
            .get::<_, String>(0),
    );
    assert!(
        providers::list(database, &other)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(
        providers::list_voices(database, &other)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(matches!(
        providers::get(database, &other, &hosted.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        providers::delete(database, by, &other, &hosted.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        providers::delete_voice(database, by, &other, &voice.id).await,
        Err(Error::NotFound(_))
    ));
    // Nor can it put a voice on another organisation's provider.
    assert!(matches!(
        providers::create_voice(
            database,
            by,
            &other,
            &voice_settings("Borrowed", &hosted.id, "a-model", Some("a-voice"))
        )
        .await,
        Err(Error::NotFound(_))
    ));
    // And the organisation that owns it can, which is what shows the refusals above are about
    // ownership rather than about the settings.
    providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings("Second voice", &hosted.id, "a-model", Some("a-voice")),
    )
    .await
    .expect("its own organisation may");

    // A malformed id is "not found" rather than a database error.
    assert!(matches!(
        providers::get(database, &tenant, &AiProviderId::new("../../etc/passwd")).await,
        Err(Error::NotFound(_))
    ));

    // Deleting a provider takes its voices and its key with it.
    providers::delete(database, by, &tenant, &hosted.id)
        .await
        .expect("delete the provider");
    assert!(matches!(
        providers::configured_voice(database, Some(&key), &tenant, &voice.id).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        providers::list_voices(database, &tenant)
            .await
            .expect("list")
            .len(),
        1
    );

    test.finish().await.expect("cleanup");
}

/// A recogniser and a language model are set up on the organisation's own providers, checked against what
/// each provider's kind actually serves, and reachable only by the organisation that owns them.
///
/// The pair (kind, capability) is the whole point of the model: one account can hold a recogniser and a
/// language model at once, a provider that serves neither must refuse both, and a voice must refuse a
/// provider that does not speak. Each of those is a way a feature could look configured and not work.
#[tokio::test]
async fn a_recogniser_and_a_language_model_are_set_up_on_the_providers_that_serve_them() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);

    // One provider serving all three, which is what a self-hosted endpoint looks like, and one serving
    // only a language model.
    let anything = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Our own box",
            ProviderKind::OpenAiCompatible,
            Hosting::Local,
            "http://127.0.0.1:8000",
            None,
        ),
    )
    .await
    .expect("the local provider");
    let reasoning = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Reasoning",
            ProviderKind::Anthropic,
            Hosting::Cloud,
            "https://api.example.com",
            Some("sk-the-key"),
        ),
    )
    .await
    .expect("the language-model provider");
    // The provider answer carries what its kind serves and what each of those sends off the machine, so
    // the console never has to hold a copy of either.
    // Asserted as the set rather than as a count, so a capability added to a kind has to be named here
    // on purpose instead of a number quietly going up.
    assert_eq!(
        anything
            .capabilities
            .iter()
            .map(|described| described.capability)
            .collect::<Vec<_>>(),
        [
            Capability::TextToSpeech,
            Capability::SpeechToText,
            Capability::LanguageModel,
            Capability::FlowCopilot,
        ]
    );
    assert_eq!(
        reasoning
            .capabilities
            .iter()
            .map(|described| described.capability)
            .collect::<Vec<_>>(),
        [Capability::LanguageModel, Capability::FlowCopilot]
    );
    // The two things a language model can be asked send different things, and the console is given the
    // distinction as a fact: a transcript came off a call, a flow draft came out of the console.
    assert!(reasoning.capabilities[0].sends_call_content);
    assert!(!reasoning.capabilities[1].sends_call_content);
    assert_ne!(
        reasoning.capabilities[0].sends,
        reasoning.capabilities[1].sends
    );
    // And only the one with something to leave out offers the narrower disclosure.
    assert_eq!(reasoning.capabilities[0].sends_without_the_directory, None);
    assert!(
        reasoning.capabilities[1]
            .sends_without_the_directory
            .is_some()
    );
    assert_eq!(reasoning.models, 0);

    // A recogniser, with the language its provider should expect.
    let recogniser = providers::create_model(
        database,
        by,
        &tenant,
        &model_settings(
            "Office recogniser",
            Capability::SpeechToText,
            &anything.id,
            "a-recognition-model",
            Some("nl"),
        ),
    )
    .await
    .expect("a recogniser");
    assert_eq!(recogniser.provider_name, "Our own box");
    assert_eq!(recogniser.endpoint_host, "127.0.0.1");
    assert_eq!(
        recogniser.endpoint_url,
        "http://127.0.0.1:8000/v1/audio/transcriptions"
    );
    assert_eq!(recogniser.language.as_deref(), Some("nl"));
    // The disclosure travels with the model, and for a recogniser it has to say what it sends.
    assert!(recogniser.sends.contains("audio"), "{}", recogniser.sends);

    let summariser = providers::create_model(
        database,
        by,
        &tenant,
        &model_settings(
            "Office summariser",
            Capability::LanguageModel,
            &reasoning.id,
            "a-language-model",
            None,
        ),
    )
    .await
    .expect("a language model");
    assert_eq!(
        summariser.endpoint_url,
        "https://api.example.com/v1/messages"
    );
    assert!(
        summariser.sends.contains("transcript"),
        "{}",
        summariser.sends
    );

    // A provider that does not serve the capability asked for is refused, and the message names both
    // halves so an administrator can tell which one to change.
    let refused = providers::create_model(
        database,
        by,
        &tenant,
        &model_settings(
            "Wrong way round",
            Capability::SpeechToText,
            &reasoning.id,
            "a-recognition-model",
            None,
        ),
    )
    .await;
    match refused {
        Err(Error::Invalid(message)) => {
            assert!(message.contains("speech-to-text"), "{message}");
            assert!(message.contains("language-model"), "{message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // And a voice is refused on it too, for the same reason in the other direction.
    assert!(matches!(
        providers::create_voice(
            database,
            by,
            &tenant,
            &voice_settings("Not a voice", &reasoning.id, "a-model", None)
        )
        .await,
        Err(Error::Invalid(_))
    ));
    // Which is only meaningful because a voice on a provider that DOES speak succeeds.
    providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings("Receptionist", &anything.id, "a-model", Some("a-voice")),
    )
    .await
    .expect("a voice on a provider that speaks");

    // A language belongs to a recogniser, in Rust and in the column. Both are checked, because the
    // column is what protects a row written by anything but this code.
    assert!(matches!(
        providers::create_model(
            database,
            by,
            &tenant,
            &model_settings(
                "Spoken to in Dutch",
                Capability::LanguageModel,
                &reasoning.id,
                "a-language-model",
                Some("nl"),
            ),
        )
        .await,
        Err(Error::Invalid(_))
    ));
    let by_hand = database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO ai_models (tenant_id, provider_id, capability, name, model, language)
             VALUES ($1::text::uuid, $2::text::uuid, 'language-model', 'By hand', 'a-model', 'nl')",
            &[&tenant.as_str(), &reasoning.id.as_str()],
        )
        .await;
    assert!(
        by_hand.is_err(),
        "the column took a language on a language model"
    );

    // The organisation's one recogniser is what a step with no model named finds.
    let configured =
        providers::configured_model_for(database, Some(&key), &tenant, Capability::SpeechToText)
            .await
            .expect("the organisation's recogniser");
    assert_eq!(configured.model_name, "Office recogniser");
    assert_eq!(configured.language.as_deref(), Some("nl"));
    // Two of them is ambiguous and says so rather than picking one, which would transcribe a call
    // somewhere nobody chose.
    providers::create_model(
        database,
        by,
        &tenant,
        &model_settings(
            "A second recogniser",
            Capability::SpeechToText,
            &anything.id,
            "another-model",
            None,
        ),
    )
    .await
    .expect("a second recogniser");
    assert!(matches!(
        providers::configured_model_for(database, Some(&key), &tenant, Capability::SpeechToText)
            .await,
        Err(Error::Invalid(_))
    ));
    // And none configured says so rather than failing as something internal.
    assert!(matches!(
        providers::configured_model_for(database, Some(&key), &tenant, Capability::TextToSpeech)
            .await,
        Err(Error::Invalid(_))
    ));

    // A model carries its provider's key, opened, so a caller never opens one itself.
    let configured = providers::configured_model(database, Some(&key), &tenant, &summariser.id)
        .await
        .expect("the summariser");
    assert_eq!(configured.kind, ProviderKind::Anthropic);
    assert_eq!(configured.capability, Capability::LanguageModel);
    assert_eq!(configured.base_url, "https://api.example.com");
    assert!(configured.api_key.is_some());
    // A model as read back carries no key and no field for one.
    let json = serde_json::to_string(&summariser).expect("serialize");
    assert!(!json.contains("sk-the-key"), "the key leaks into {json}");
    assert!(!json.contains("api_key"), "{json}");

    // Another organisation sees none of it and cannot reach any of it by id.
    let other = TenantId::new(
        database
            .get()
            .await
            .expect("connection")
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Other Office', 'Europe/Amsterdam')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("second organisation")
            .get::<_, String>(0),
    );
    assert!(
        providers::list_models(database, &other)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(matches!(
        providers::delete_model(database, by, &other, &recogniser.id).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        providers::create_model(
            database,
            by,
            &other,
            &model_settings(
                "Borrowed",
                Capability::SpeechToText,
                &anything.id,
                "a-model",
                None
            ),
        )
        .await,
        Err(Error::NotFound(_))
    ));
    // A malformed id is "not found" rather than a database error.
    assert!(matches!(
        providers::configured_model(
            database,
            Some(&key),
            &tenant,
            &AiModelId::new("../../etc/passwd")
        )
        .await,
        Err(Error::NotFound(_))
    ));

    // The provider's count includes its models, which is what the console shows before deleting one.
    assert_eq!(
        providers::get(database, &tenant, &anything.id)
            .await
            .expect("read back")
            .models,
        2
    );
    // Deleting a provider takes its models with it, the same way it takes its voices.
    providers::delete(database, by, &tenant, &reasoning.id)
        .await
        .expect("delete the provider");
    assert!(matches!(
        providers::configured_model(database, Some(&key), &tenant, &summariser.id).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        providers::list_models(database, &tenant)
            .await
            .expect("list")
            .len(),
        2
    );

    test.finish().await.expect("cleanup");
}

/// The transcriber an organisation configures, and the sessions a Transcribe step opens against it.
///
/// **Why the session is a row and not a `HashMap`, asserted rather than only argued in a doc comment.**
/// A voice bot reports during the call and its session dies with it; a transcript arrives after the call
/// has ended, which is the only moment there is a whole call to transcribe. So the session has to be
/// resolvable after the call is over, and the last assertion here is exactly that: the call is recorded as
/// ended, and only then is the transcript posted against the session.
/// The settings of a transcriber somebody else runs: an address, and a secret where one is given.
///
/// What every transcriber was before migration 0047 added the kind this deployment runs itself. **`kind` is
/// left unset rather than written out**, deliberately: that is the body every client sent before the hosted
/// kind existed, so every test built on this is also a check that such a body is still taken and still
/// means the same thing.
fn endpoint_transcriber(
    endpoint: &str,
    secret: Option<&str>,
) -> siphon_pbx_core::transcribers::TranscriberSettings {
    siphon_pbx_core::transcribers::TranscriberSettings {
        kind: None,
        endpoint: Some(endpoint.to_owned()),
        secret: secret.map(siphon_pbx_core::transcribers::TranscriberSecret::new),
        speech_to_text: None,
        local_speech_to_text: None,
        language_model: None,
    }
}

/// The settings of a transcriber this deployment runs: a recogniser, and a language model where summaries
/// are wanted.
fn hosted_transcriber(
    recogniser: &AiModelId,
    language_model: Option<&AiModelId>,
) -> siphon_pbx_core::transcribers::TranscriberSettings {
    siphon_pbx_core::transcribers::TranscriberSettings {
        kind: Some(siphon_pbx_core::transcribers::TranscriberKind::Hosted),
        endpoint: None,
        secret: None,
        speech_to_text: Some(recogniser.clone()),
        local_speech_to_text: None,
        language_model: language_model.cloned(),
    }
}

#[tokio::test]
async fn a_transcriber_is_configured_and_its_sessions_name_calls_until_they_expire() {
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);

    // Nothing configured is the ordinary state, and it is not an error.
    assert!(
        transcribers::get(database, &tenant)
            .await
            .expect("read")
            .is_none(),
        "an organisation starts with no transcriber"
    );
    assert!(
        transcribers::reach(database, &tenant)
            .await
            .expect("read")
            .is_none()
    );
    assert!(
        transcribers::authentication(database, Some(&key), &tenant)
            .await
            .expect("read")
            .is_none(),
        "nothing authenticates for an organisation that has configured nothing"
    );

    let stored = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &endpoint_transcriber(
            "wss://transcribe.example.com/calls",
            Some("a-transcriber-secret-value"),
        ),
    )
    .await
    .expect("set the transcriber");
    assert_eq!(
        stored.endpoint.as_deref(),
        Some("wss://transcribe.example.com/calls")
    );
    assert_eq!(stored.host.as_deref(), Some("transcribe.example.com"));
    assert!(stored.protected, "wss crosses the network safely");
    assert!(stored.has_secret);
    // The secret goes in and never comes back out. Held against the serialized form, because that is what
    // reaches a browser — a field that is merely absent from one struct is not the same as one that cannot
    // be sent.
    let shown = serde_json::to_string(&stored).expect("serialize");
    assert!(
        !shown.contains("a-transcriber-secret-value"),
        "a transcriber's secret must never be serialized: {shown}"
    );

    // Opened under the master key, and only under it: what authenticates a posted transcript.
    match transcribers::authentication(database, Some(&key), &tenant)
        .await
        .expect("read")
    {
        Some(transcribers::TranscriberAuthentication::Secret(secret)) => {
            assert!(secret.matches("a-transcriber-secret-value"));
            assert!(!secret.matches("a-transcriber-secret-valuf"));
        }
        other => panic!("expected the stored secret, got {other:?}"),
    }

    // A save with no secret changes the address and keeps the credential, so an administrator can correct
    // a host without retyping something they cannot read back.
    let moved = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &endpoint_transcriber("wss://transcribe.example.com/v2/calls", None),
    )
    .await
    .expect("move it");
    assert_eq!(
        moved.endpoint.as_deref(),
        Some("wss://transcribe.example.com/v2/calls")
    );
    assert!(moved.has_secret, "the stored secret survives a move");

    // A session names the call to the transcriber, and carries the one thing about the call the
    // transcriber cannot know.
    let now = jiff::Timestamp::now();
    let token =
        transcribers::open_session(database, &tenant, "b2b-conversation@invalid", true, now)
            .await
            .expect("open a session");
    let session = transcribers::session(database, &token, now)
        .await
        .expect("read")
        .expect("a live session");
    assert_eq!(session.tenant, tenant);
    assert_eq!(session.brief.call_id, "b2b-conversation@invalid");
    assert!(session.brief.summarise);
    assert_eq!(
        transcribers::open_sessions(database, &tenant)
            .await
            .expect("count"),
        1
    );

    // A token nobody minted names nothing, and so does one read past its expiry. The same answer for
    // both, which is what the routes rely on: a service learns nothing about which tokens exist.
    assert!(
        transcribers::session(database, "not-a-token-anybody-minted-at-all", now)
            .await
            .expect("read")
            .is_none()
    );
    let past_its_expiry = now
        .checked_add(
            jiff::SignedDuration::try_from(transcribers::SESSION_LIFETIME).expect("a duration")
                + jiff::SignedDuration::from_secs(1),
        )
        .expect("a later instant");
    assert!(
        transcribers::session(database, &token, past_its_expiry)
            .await
            .expect("read")
            .is_none(),
        "a session stops naming its call once it has expired"
    );

    // And the row goes with it: the sweep runs when the next session is opened, which is the only moment
    // this table can have grown. A store that does not drain is a leak, the same rule every per-call store
    // in this crate carries.
    let second = transcribers::open_session(
        database,
        &tenant,
        "b2b-later@invalid",
        false,
        past_its_expiry,
    )
    .await
    .expect("open a second session");
    assert_eq!(
        transcribers::open_sessions(database, &tenant)
            .await
            .expect("count"),
        1,
        "the expired session was swept when the next one was opened"
    );
    assert!(
        transcribers::session(database, &second, past_its_expiry)
            .await
            .expect("read")
            .is_some(),
        "and the one that replaced it is live"
    );

    test.finish().await.expect("cleanup");
}

/// A transcript posted against a session reaches the call the session names — **after that call has
/// ended**, which is the whole reason a session outlives it.
#[tokio::test]
async fn a_transcript_posted_against_a_session_reaches_the_call_after_it_has_ended() {
    use siphon_pbx_core::ai::transcript::{Segment, Speaker, Transcript};
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);

    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &endpoint_transcriber(
            "wss://transcribe.example.com/calls",
            Some("a-transcriber-secret-value"),
        ),
    )
    .await
    .expect("transcriber");

    let sip_call_id = "b2b-transcribed-conversation@invalid";
    let now = jiff::Timestamp::now();
    let token = transcribers::open_session(database, &tenant, sip_call_id, false, now)
        .await
        .expect("session");

    // The call ends and its record is written. **In this order on purpose**: the session was opened while
    // the call was up, and the transcript arrives after it is over.
    let call = CallRecord {
        tenant: tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: None,
        flow_id: None,
        flow_version: 0,
        started_at: now,
        ended_at: now,
        final_code: Some(200),
        outcome: Outcome::Answered {
            by: siphon_pbx_flow::ids::ExtensionId::from("201"),
        },
        trace: Vec::new(),
        legs: Vec::new(),
    };
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &call,
    )
    .await
    .expect("record");

    // The session still names the call, which is the property an in-memory session would not have.
    let session = transcribers::session(database, &token, now)
        .await
        .expect("read")
        .expect("the session outlives the call");
    let stored = transcripts::store(
        database,
        &session.tenant,
        &session.brief.call_id,
        Transcript {
            segments: vec![
                Segment {
                    speaker: Speaker::Caller,
                    start_ms: 0,
                    end_ms: 900,
                    text: "Is this the sales desk?".to_owned(),
                },
                Segment {
                    speaker: Speaker::Callee,
                    start_ms: 1_000,
                    end_ms: 1_800,
                    text: "It is, how can I help?".to_owned(),
                },
            ],
            language: Some("en".to_owned()),
            summary: None,
            truncated: false,
        },
    )
    .await
    .expect("store the transcript");
    // **Both parties, which is what a tee with two channels is for.** A transcript with only the caller in
    // it is what a tee that was never re-issued after the bridge produces, and it would read as a complete
    // transcript of the call.
    assert_eq!(
        stored
            .segments
            .iter()
            .map(|segment| segment.speaker)
            .collect::<Vec<_>>(),
        vec![Speaker::Caller, Speaker::Callee],
        "a conversation has both parties in it"
    );

    test.finish().await.expect("cleanup");
}

/// Removing a transcriber takes its live sessions with it: nothing is left naming a call that nothing may
/// post for.
#[tokio::test]
async fn removing_a_transcriber_takes_its_live_sessions_with_it() {
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);

    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &endpoint_transcriber(
            "ws://127.0.0.1:9100/calls",
            Some("a-transcriber-secret-value"),
        ),
    )
    .await
    .expect("transcriber");
    let now = jiff::Timestamp::now();
    let token = transcribers::open_session(database, &tenant, "b2b-live@invalid", false, now)
        .await
        .expect("session");
    assert!(
        transcribers::session(database, &token, now)
            .await
            .expect("read")
            .is_some()
    );

    transcribers::remove(database, by, &tenant)
        .await
        .expect("remove it");
    assert!(
        transcribers::get(database, &tenant)
            .await
            .expect("read")
            .is_none()
    );
    assert!(
        transcribers::session(database, &token, now)
            .await
            .expect("read")
            .is_none(),
        "a session of a transcriber that is gone names nothing: nothing can authenticate a post for it"
    );
    // Removing one that is not there is not found rather than silently fine, so a console that thinks it
    // removed something is told it did not.
    match transcribers::remove(database, by, &tenant).await {
        Err(Error::NotFound(_)) => {}
        other => panic!("removing nothing should be not found, got {other:?}"),
    }

    test.finish().await.expect("cleanup");
}

/// A caller's voice may cross TLS or loopback and nothing else, held against the database as well as
/// against the Rust: a row written by anything but that code path is still refused.
///
/// The Rust check and the SQL constraint are deliberately not the same test. The Rust one parses the host
/// and can tell a loopback address from a name that usually resolves to one; the SQL one cannot, and is
/// the coarse backstop. Asserting only the Rust one would leave the constraint unexercised, and a
/// constraint nobody exercises is a constraint that is wrong.
#[tokio::test]
async fn a_transcriber_on_plain_ws_to_anywhere_but_loopback_is_refused() {
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let at = |endpoint: &str| endpoint_transcriber(endpoint, None);

    for refused in [
        "ws://transcribe.example.com/calls",
        "ws://localhost:9100/calls",
        "https://transcribe.example.com/calls",
        "transcribe.example.com",
    ] {
        match transcribers::set(database, by, &tenant, Some(&key), false, &at(refused)).await {
            Err(Error::Invalid(message)) => assert!(
                !message.is_empty(),
                "the refusal of {refused} has to say something"
            ),
            other => panic!("{refused} should be refused, got {other:?}"),
        }
    }
    // THE POSITIVE CONTROL: both accepted shapes, on the same rows. Without these the loop above passes
    // on a build that refuses every endpoint there is.
    for accepted in [
        "wss://transcribe.example.com/calls",
        "ws://127.0.0.1:9100/calls",
    ] {
        let stored = transcribers::set(database, by, &tenant, Some(&key), false, &at(accepted))
            .await
            .unwrap_or_else(|error| panic!("{accepted} should be accepted: {error}"));
        assert_eq!(stored.endpoint.as_deref(), Some(accepted));
        assert!(stored.protected);
        assert!(!stored.has_secret, "none was given and none was invented");
    }

    test.finish().await.expect("cleanup");
}

/// A finished call of `tenant`'s, so something can be attached to it.
async fn a_finished_call(
    database: &siphon_pbx_core::db::Database,
    tenant: &TenantId,
    sip_call_id: &str,
) -> String {
    let call = CallRecord {
        tenant: tenant.clone(),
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
    };
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &call,
    )
    .await
    .expect("record the call")
}

/// A recorded call's audio is kept in the parts the media engine wrote it as, measured from its samples,
/// read back in order, and served and deleted as one recording.
///
/// Every length asserted here is one the store counted out of the bytes. That is the rule the whole
/// feature turns on: a WAV header with nothing behind it is exactly what a refused media gate produces,
/// it reads as a complete file, and a call that stored one would look recorded when nothing was captured.
#[tokio::test]
async fn a_recorded_calls_parts_are_stored_against_it_and_measured_from_their_samples() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let call_id = a_finished_call(database, &tenant, "b2b-recorded@invalid").await;

    // Two parts, as a bridged call produces: everything up to the bridge, then the conversation.
    let first = wav(1_200);
    let second = wav(4_500);
    let measured = call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "part-one",
            audio: &first,
        },
    )
    .await
    .expect("store part one");
    assert_eq!(measured, 1_200, "measured from the samples, not claimed");
    call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 2,
            started_at: jiff::Timestamp::now(),
            key: "part-two",
            audio: &second,
        },
    )
    .await
    .expect("store part two");

    let viewer = Viewer::Everything(tenant.clone());
    let parts = call_recordings::parts(database, &viewer, &call_id)
        .await
        .expect("read the parts");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].position, 1, "in order, by position");
    assert_eq!(parts[1].position, 2);
    assert_eq!(parts[0].duration_ms, 1_200);
    assert_eq!(parts[1].duration_ms, 4_500);
    assert!(
        parts[0].bytes > 44,
        "the stored size is the audio and not just a header: {}",
        parts[0].bytes
    );

    // The audio comes back byte for byte, which is what a browser plays.
    let played = call_recordings::audio(database, &viewer, &call_id, 2)
        .await
        .expect("the second part's audio");
    assert_eq!(played, second);

    // A call that was recorded is marked as such without reading any audio at all.
    let marked = call_recordings::which_have_one(database, &tenant, std::slice::from_ref(&call_id))
        .await
        .expect("which have one");
    assert_eq!(marked, vec![call_id.clone()]);

    // Importing the same engine file twice stores one part, not two. The event that says a recording
    // finished can arrive beside the caller's own hang-up, so the import really is attempted twice.
    call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 3,
            started_at: jiff::Timestamp::now(),
            key: "part-one",
            audio: &first,
        },
    )
    .await
    .expect("the same file again");
    assert_eq!(
        call_recordings::parts(database, &viewer, &call_id)
            .await
            .expect("read again")
            .len(),
        2,
        "the same engine file stored twice is one part"
    );

    // Deleting takes the whole recording: the parts are one recording split by how the engine works,
    // not separate things an operator chose to keep.
    call_recordings::delete(database, &viewer, &call_id)
        .await
        .expect("delete the recording");
    assert!(
        call_recordings::parts(database, &viewer, &call_id)
            .await
            .expect("read after deleting")
            .is_empty()
    );
    assert!(
        matches!(
            call_recordings::delete(database, &viewer, &call_id).await,
            Err(siphon_pbx_core::Error::NotFound(_))
        ),
        "deleting a recording that is not there is not found"
    );
    test.finish().await.expect("cleanup");
}

/// A part the media engine finalised with nothing behind its header is refused outright.
///
/// **This is the 44-byte WAV that shipped once already**, as a stored voicemail message of no length.
/// It is a complete file, so nothing about reading it says anything is wrong; only measuring it does.
#[tokio::test]
async fn a_part_with_no_audio_behind_its_header_is_refused() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let call_id = a_finished_call(database, &tenant, "b2b-empty-recording@invalid").await;

    let empty = wav(0);
    assert_eq!(empty.len(), 44, "the header alone, as the engine writes it");
    let refused = call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "nothing",
            audio: &empty,
        },
    )
    .await;
    assert!(
        matches!(refused, Err(siphon_pbx_core::Error::Invalid(_))),
        "a header with no audio is not storable: {refused:?}"
    );
    // **And the case the store's own guard is for, which the 44-byte one above does not reach.** A
    // header with a `data` chunk of exactly nothing is refused by the WAV parser before the store sees
    // it; a chunk holding a handful of frames is not — it parses, and rounds down to no length at all.
    // That one has to be refused here, or it reaches the column's `duration_ms > 0` check and comes
    // back as a database error instead of as a part that holds nothing. Found by deliberately removing
    // the guard and watching this test still pass with only the empty case in it.
    let mut sliver = wav(0);
    sliver[4..8].copy_from_slice(&44u32.to_le_bytes());
    sliver[40..44].copy_from_slice(&8u32.to_le_bytes());
    sliver.extend_from_slice(&[1, 0, 2, 0, 3, 0, 4, 0]);
    let refused = call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "a-sliver",
            audio: &sliver,
        },
    )
    .await;
    assert!(
        matches!(&refused, Err(siphon_pbx_core::Error::Invalid(reason)) if reason.contains("no audio")),
        "half a millisecond of audio is no recording, and must not read as a database fault: {refused:?}"
    );

    // THE POSITIVE CONTROL: the same call, the same key, real audio — stored. Without this the refusal
    // above could be a call that cannot be written to at all rather than a part that holds nothing.
    let audible = wav(500);
    call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "nothing",
            audio: &audible,
        },
    )
    .await
    .expect("real audio on the same call and key is stored");
    test.finish().await.expect("cleanup");
}

/// Audio past the deployment's window is deleted and audio inside it is kept.
///
/// The kept half is the positive control, and it is not decoration: a sweep with its cutoff wrong in the
/// other direction deletes everything and would pass a test that only asserted the old row had gone.
#[tokio::test]
async fn the_sweep_deletes_recordings_past_the_window_and_keeps_the_rest() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let viewer = Viewer::Everything(tenant.clone());

    let old_call = a_finished_call(database, &tenant, "b2b-old-recording@invalid").await;
    let fresh_call = a_finished_call(database, &tenant, "b2b-fresh-recording@invalid").await;
    for (call, key) in [(&old_call, "old-part"), (&fresh_call, "fresh-part")] {
        call_recordings::store(
            database,
            &tenant,
            call,
            &call_recordings::NewPart {
                position: 1,
                started_at: jiff::Timestamp::now(),
                key,
                audio: &wav(1_000),
            },
        )
        .await
        .expect("store");
    }
    // Age the one row, which is the only thing the sweep reads.
    {
        let connection = database.get().await.expect("connection");
        connection
            .execute(
                "UPDATE call_recordings SET created_at = now() - interval '40 days'
                 WHERE recording_key = $1",
                &[&"old-part"],
            )
            .await
            .expect("age the old part");
    }

    let sweeper = leading(database).await;
    let swept = call_recordings::prune(database, &sweeper, 30, jiff::Timestamp::now())
        .await
        .expect("sweep");
    assert_eq!(swept, Some(1), "exactly the part past the window");
    assert!(
        call_recordings::parts(database, &viewer, &old_call)
            .await
            .expect("read the old call")
            .is_empty(),
        "the part past the window is gone"
    );
    assert_eq!(
        call_recordings::parts(database, &viewer, &fresh_call)
            .await
            .expect("read the fresh call")
            .len(),
        1,
        "THE POSITIVE CONTROL: a recording inside the window is kept"
    );

    // Running it again deletes nothing, so the sweep is not quietly eating a day's worth each pass.
    assert_eq!(
        call_recordings::prune(database, &sweeper, 30, jiff::Timestamp::now())
            .await
            .expect("sweep again"),
        Some(0)
    );
    // And a window short enough to cover the fresh one does take it, which proves the cutoff is read
    // rather than the age being compared against something fixed.
    assert_eq!(
        call_recordings::prune(
            database,
            &sweeper,
            1,
            jiff::Timestamp::now() + jiff::SignedDuration::from_hours(48)
        )
        .await
        .expect("sweep with a short window"),
        Some(1)
    );

    assert!(
        call_recordings::stored_bytes(database)
            .await
            .expect("stored bytes")
            >= 0
    );
    test.finish().await.expect("cleanup");
}

/// Deleting the call takes its audio with it, so no sweep has to find it.
#[tokio::test]
async fn deleting_a_call_deletes_the_audio_of_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let call_id = a_finished_call(database, &tenant, "b2b-cascade@invalid").await;
    call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "cascaded",
            audio: &wav(800),
        },
    )
    .await
    .expect("store");
    {
        let connection = database.get().await.expect("connection");
        connection
            .execute("DELETE FROM calls WHERE id = $1::text::uuid", &[&call_id])
            .await
            .expect("delete the call");
        let left: i64 = connection
            .query_one("SELECT count(*)::bigint FROM call_recordings", &[])
            .await
            .expect("count")
            .get(0);
        assert_eq!(left, 0, "the audio went with the call");
    }
    test.finish().await.expect("cleanup");
}

/// A part cannot be attached to another organisation's call, even with its id in hand.
#[tokio::test]
async fn a_part_cannot_be_attached_to_another_organisations_call() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let call_id = a_finished_call(database, &tenant, "b2b-theirs@invalid").await;

    let stranger = TenantId::new("11111111-2222-4333-8444-555555555555");
    call_recordings::store(
        database,
        &stranger,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "not-theirs",
            audio: &wav(600),
        },
    )
    .await
    .expect("the statement runs and stores nothing");
    let viewer = Viewer::Everything(tenant.clone());
    assert!(
        call_recordings::parts(database, &viewer, &call_id)
            .await
            .expect("read")
            .is_empty(),
        "nothing was attached to the call"
    );
    // THE POSITIVE CONTROL: the call's own organisation attaches to the same call and the same key.
    // Without it, the emptiness above could be a store that never writes anything.
    call_recordings::store(
        database,
        &tenant,
        &call_id,
        &call_recordings::NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "not-theirs",
            audio: &wav(600),
        },
    )
    .await
    .expect("store");
    assert_eq!(
        call_recordings::parts(database, &viewer, &call_id)
            .await
            .expect("read")
            .len(),
        1
    );
    test.finish().await.expect("cleanup");
}

/// A call's transcript is stored against the call, scoped to the organisation, bounded on the way in, and
/// replaced rather than doubled when the service that produced it posts twice.
///
/// The transcript arrives from a service, which got it from a provider, which got it from whatever a caller
/// said into a telephone — so every assertion here is about what happens to input nobody here wrote.
#[tokio::test]
async fn a_calls_transcript_is_stored_against_it_and_is_the_organisations_alone() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;

    let call = CallRecord {
        tenant: tenant.clone(),
        sip_call_id: "b2b-transcribed@invalid".to_owned(),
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
        // No legs: this call rang nobody. A transcript is about the audio of the call that arrived, not
        // about the legs it placed, so the two are independent — which is the point worth having a
        // fixture for rather than a comment.
        legs: Vec::new(),
    };
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &call,
    )
    .await
    .expect("record the call");

    // Out of order and untrimmed, as two separate recognitions merged by a service would be.
    let given = Transcript {
        segments: vec![
            Segment {
                speaker: Speaker::Callee,
                start_ms: 1_500,
                end_ms: 2_500,
                text: "  Good morning.  ".to_owned(),
            },
            Segment {
                speaker: Speaker::Caller,
                start_ms: 0,
                end_ms: 1_000,
                text: "Hello?".to_owned(),
            },
        ],
        language: Some("en".to_owned()),
        summary: Some("A short call about an order.".to_owned()),
        truncated: false,
    };
    let stored = transcripts::store(database, &tenant, &call.sip_call_id, given)
        .await
        .expect("store the transcript");
    // Ordered by the call's own clock, and trimmed.
    assert_eq!(stored.segments.len(), 2);
    assert_eq!(stored.segments[0].speaker, Speaker::Caller);
    assert_eq!(stored.segments[1].text, "Good morning.");
    assert_eq!(stored.language.as_deref(), Some("en"));
    assert_eq!(
        stored.summary.as_deref(),
        Some("A short call about an order.")
    );
    assert!(!stored.truncated);
    assert_eq!(stored.as_text(), "Caller: Hello?\nCallee: Good morning.");

    // It reads back by the call's id, which is what the call log opens it with.
    let read = transcripts::get(
        database,
        &Viewer::Everything(tenant.clone()),
        &stored.call_id,
    )
    .await
    .expect("read it back");
    assert_eq!(read, stored);
    assert_eq!(
        transcripts::which_have_one(database, &tenant, std::slice::from_ref(&stored.call_id))
            .await
            .expect("which have one"),
        vec![stored.call_id.clone()]
    );

    // A service that retried its post replaces the transcript rather than adding a second one.
    let again = Transcript {
        segments: vec![Segment {
            speaker: Speaker::Caller,
            start_ms: 0,
            end_ms: 500,
            text: "Hello, are you there?".to_owned(),
        }],
        language: None,
        summary: None,
        truncated: false,
    };
    let replaced = transcripts::store(database, &tenant, &call.sip_call_id, again)
        .await
        .expect("store it again");
    assert_eq!(replaced.call_id, stored.call_id);
    assert_eq!(replaced.segments.len(), 1);
    // The summary went with it rather than being left behind from the first post.
    assert_eq!(replaced.summary, None);
    assert_eq!(replaced.language, None);

    // A Call-ID nothing here placed has no call to attach to.
    assert!(matches!(
        transcripts::store(
            database,
            &tenant,
            "never-happened@invalid",
            Transcript {
                segments: Vec::new(),
                language: None,
                summary: None,
                truncated: false,
            },
        )
        .await,
        Err(Error::NotFound(_))
    ));

    // Another organisation cannot read it, and cannot attach one to this organisation's call either — the
    // Call-ID is looked up within the organisation, so it simply is not found there.
    let other = TenantId::new(
        database
            .get()
            .await
            .expect("connection")
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Other Office', 'Europe/Amsterdam')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("second organisation")
            .get::<_, String>(0),
    );
    assert!(matches!(
        transcripts::get(
            database,
            &Viewer::Everything(other.clone()),
            &stored.call_id
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(
        transcripts::which_have_one(database, &other, std::slice::from_ref(&stored.call_id))
            .await
            .expect("which have one")
            .is_empty()
    );
    assert!(matches!(
        transcripts::store(
            database,
            &other,
            &call.sip_call_id,
            Transcript {
                segments: Vec::new(),
                language: None,
                summary: None,
                truncated: false,
            },
        )
        .await,
        Err(Error::NotFound(_))
    ));

    // A malformed id is "not found" rather than a database error.
    assert!(matches!(
        transcripts::get(
            database,
            &Viewer::Everything(tenant.clone()),
            "../../etc/passwd"
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(
        transcripts::which_have_one(database, &tenant, &["../../etc/passwd".to_owned()])
            .await
            .expect("which have one")
            .is_empty()
    );

    // A call taken away takes its transcript with it: a transcript of a call nobody has is nobody's.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "DELETE FROM calls WHERE id = $1::text::uuid",
            &[&stored.call_id],
        )
        .await
        .expect("delete the call");
    assert!(matches!(
        transcripts::get(
            database,
            &Viewer::Everything(tenant.clone()),
            &stored.call_id
        )
        .await,
        Err(Error::NotFound(_))
    ));

    test.finish().await.expect("cleanup");
}

/// A prompt spoken from text lands in the announcement library as an ordinary prompt, converted and
/// measured like an upload, and reads back byte for byte.
#[tokio::test]
async fn a_prompt_spoken_from_text_is_stored_and_read_back_like_any_other_prompt() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);
    let audio = wav(1500);
    let (base_url, mut requests) =
        stub_endpoint(http_answer("200 OK", "audio/wav", &audio), 2).await;

    let provider = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Speech",
            ProviderKind::OpenAiCompatible,
            Hosting::Local,
            &base_url,
            Some("sk-the-key"),
        ),
    )
    .await
    .expect("the provider");
    let voice = providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings(
            "Receptionist",
            &provider.id,
            "a-speech-model",
            Some("a-voice"),
        ),
    )
    .await
    .expect("a voice");

    let spoken = speech::generate(
        database,
        Some(&key),
        &tenant,
        &voice.id,
        "  Thank you for calling Example Office.  ",
    )
    .await
    .expect("speak the text");
    assert_eq!(spoken, audio);

    // The text went, trimmed, with the sealed key opened into the header, and nothing else went.
    let sent = requests.recv().await.expect("the request the stub read");
    assert!(
        sent.starts_with("POST /v1/audio/speech HTTP/1.1\r\n"),
        "{sent}"
    );
    assert!(sent.contains("authorization: Bearer sk-the-key"), "{sent}");
    assert!(
        sent.contains("\"input\":\"Thank you for calling Example Office.\""),
        "{sent}"
    );
    assert!(sent.contains("\"response_format\":\"wav\""), "{sent}");

    // Stored through exactly the path an upload takes.
    let prompt = prompts::create_generated(database, by, &tenant, "Greeting", &spoken)
        .await
        .expect("store the prompt");
    assert_eq!(prompt.duration_ms, 1500);
    assert_eq!(prompt.sample_rate, 8000);
    assert_eq!(
        prompts::audio(database, &tenant, &prompt.id)
            .await
            .expect("the stored audio")
            .wav,
        audio
    );
    // It is in the library like any other, and the prompt store's own accounting knows its digest.
    assert!(
        prompts::list(database, &tenant)
            .await
            .expect("list")
            .iter()
            .any(|listed| listed.id == prompt.id)
    );
    let digest = prompts::digest(database, &tenant, &prompt.id)
        .await
        .expect("digest");
    assert!(
        prompts::digests(database)
            .await
            .expect("every digest")
            .contains(&digest)
    );

    // Generating over the same prompt keeps its id and its name, so every flow that plays it plays the
    // new audio.
    let replaced = speech::generate(database, Some(&key), &tenant, &voice.id, "Second take.")
        .await
        .expect("speak again");
    let same_prompt =
        prompts::replace_audio_generated(database, by, &tenant, &prompt.id, &replaced)
            .await
            .expect("replace the audio");
    assert_eq!(same_prompt.id, prompt.id);
    assert_eq!(same_prompt.name, "Greeting");

    // The audit log says where the audio came from, which is the only thing that tells it from an
    // upload.
    let entries = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("the audit log");
    let actions: Vec<&str> = entries.iter().map(|entry| entry.action.as_str()).collect();
    assert!(actions.contains(&"prompt.generated"), "{actions:?}");
    assert!(actions.contains(&"prompt.audio_generated"), "{actions:?}");
    assert!(actions.contains(&"ai_provider.created"), "{actions:?}");
    assert!(actions.contains(&"ai_voice.created"), "{actions:?}");

    test.finish().await.expect("cleanup");
}

/// The 78 bytes an encoder wrote in front of 0.72 s of 24 kHz 16-bit mono when its output was a PIPE,
/// followed by `frames` of audio. Both the RIFF length and the `data` length are the 0xFFFFFFFF
/// placeholder a writer leaves when it cannot seek back to patch a length it has not finished
/// producing, and a LIST/INFO chunk sits between the format and the audio.
///
/// Captured from the encoder, not composed here, and for that exact reason: `pcm_wav` above writes
/// every length correctly, which is the assumption this header breaks. The same bytes anchor the unit
/// tests beside the parser in the `wav` module.
fn streamed_wav(frames: usize) -> Vec<u8> {
    const HEADER: &str = "52494646ffffffff57415645666d74201000000001000100c05d000080bb0000020010004c4953541a000000494e464f495346540d0000004c61766636322e332e313030000064617461ffffffff";
    let mut bytes: Vec<u8> = (0..HEADER.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&HEADER[index..index + 2], 16).expect("hex"))
        .collect();
    assert_eq!(bytes.len(), 78);
    // A rising ramp rather than silence, so "the samples that arrived were stored" is an assertion
    // about the audio and not about a run of zeroes.
    bytes.extend((0..frames).flat_map(|frame| (frame as i16).to_le_bytes()));
    bytes
}

/// A provider that streams its synthesis sends its header before it knows how much audio will follow,
/// so the length in that header is a placeholder. The whole path has to carry one: speak the text,
/// convert it, store it, and read back the bytes a browser then plays.
///
/// This is the live fault the sibling test above could not see. It feeds the stub a WAV file this test
/// file builds, with every length correct, so it passed throughout while every real generation was
/// refused with "the WAV file is cut short".
#[tokio::test]
async fn a_prompt_spoken_by_a_provider_that_streams_its_answer_keeps_the_audio_that_arrived() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);
    const FRAMES: usize = 17_280;
    let answered = streamed_wav(FRAMES);
    let (base_url, _requests) =
        stub_endpoint(http_answer("200 OK", "audio/wav", &answered), 1).await;

    let provider = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Speech",
            ProviderKind::OpenAiCompatible,
            Hosting::Local,
            &base_url,
            Some("sk-the-key"),
        ),
    )
    .await
    .expect("the provider");
    let voice = providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings(
            "Receptionist",
            &provider.id,
            "a-speech-model",
            Some("a-voice"),
        ),
    )
    .await
    .expect("a voice");

    let spoken = speech::generate(database, Some(&key), &tenant, &voice.id, "Hello.")
        .await
        .expect("speak the text");
    // The body arrived whole. The refusal was never about a short download.
    assert_eq!(spoken, answered);

    let prompt = prompts::create_generated(database, by, &tenant, "Greeting", &spoken)
        .await
        .expect("store the prompt");
    assert_eq!(prompt.duration_ms, 720);
    assert_eq!(prompt.sample_rate, 24_000);
    assert_eq!(prompt.channels, 1);

    // What a browser is served: the canonical 44-byte header and every sample that arrived, with the
    // placeholder length replaced by the real one and nothing invented to fill it.
    let stored = prompts::audio(database, &tenant, &prompt.id)
        .await
        .expect("the stored audio");
    assert_eq!(stored.wav.len(), 44 + FRAMES * 2);
    assert_eq!(stored.wav[40..44], (FRAMES as u32 * 2).to_le_bytes());
    assert_eq!(stored.wav[44..], answered[78..]);

    test.finish().await.expect("cleanup");
}

/// A generation that fails surfaces the provider's own reason and leaves nothing behind.
#[tokio::test]
async fn a_failed_generation_says_why_and_adds_no_prompt() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);
    const SECRET: &str = "sk_the_wrong_key";
    let (base_url, _requests) = stub_endpoint(
        http_answer(
            "401 Unauthorized",
            "application/json",
            br#"{"error":{"message":"Incorrect API key provided."}}"#,
        ),
        2,
    )
    .await;

    let provider = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &provider_settings(
            "Speech",
            ProviderKind::OpenAiCompatible,
            Hosting::Local,
            &base_url,
            Some(SECRET),
        ),
    )
    .await
    .expect("the provider");
    let voice = providers::create_voice(
        database,
        by,
        &tenant,
        &voice_settings(
            "Receptionist",
            &provider.id,
            "a-speech-model",
            Some("a-voice"),
        ),
    )
    .await
    .expect("a voice");

    let before = prompts::list(database, &tenant).await.expect("list").len();
    let refused = speech::generate(database, Some(&key), &tenant, &voice.id, "Hello.").await;
    let message = match refused {
        Err(Error::Invalid(message)) => message,
        other => panic!("expected the provider's refusal, got {other:?}"),
    };
    // The provider's own reason, named against the provider, and never the credential.
    assert!(message.contains("Incorrect API key provided."), "{message}");
    assert!(message.contains("Speech"), "{message}");
    assert!(message.contains("401"), "{message}");
    assert!(!message.contains(SECRET), "the key leaks into {message}");

    // Nothing was written: no prompt, so nothing for the prompt store to hold either.
    assert_eq!(
        prompts::list(database, &tenant).await.expect("list").len(),
        before
    );

    // Text with nothing to say is refused before anything leaves the machine at all.
    assert!(matches!(
        speech::generate(database, Some(&key), &tenant, &voice.id, "   ").await,
        Err(Error::Invalid(_))
    ));

    // A voice the organisation does not have is "not found" rather than a call to anywhere.
    assert!(matches!(
        speech::generate(
            database,
            Some(&key),
            &tenant,
            &AiVoiceId::new("5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d"),
            "Hello."
        )
        .await,
        Err(Error::NotFound(_))
    ));

    // With no master key the stored key cannot be opened, so nothing is sent bare instead.
    assert!(matches!(
        speech::generate(database, None, &tenant, &voice.id, "Hello.").await,
        Err(Error::Conflict(_))
    ));

    test.finish().await.expect("cleanup");
}

/// The `expires_at` of one row of `table`, keyed by its token hash, moved into the past.
async fn expire(test: &TestDatabase, table: &str, token: &str) {
    let affected = test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            &format!(
                "UPDATE {table} SET expires_at = now() - interval '1 second' WHERE token_hash = $1"
            ),
            &[&password::token_hash(token)],
        )
        .await
        .expect("expire");
    assert_eq!(affected, 1, "{table} had no row for that token");
}

#[tokio::test]
async fn an_operator_enters_an_organisation_through_a_one_time_link() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let issuer = the_operator(&test).await;
    let other = other_organisation(&test, &issuer).await;
    // The operator session the link and the session inside the organisation are made in and tied to.
    let operator = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");

    // A link cannot be made for an organisation with no hostname to open it on.
    let no_hostname = tenants::create(database, &issuer, &amsterdam("No Hostname"), &a_plan())
        .await
        .expect("organisation");
    assert!(matches!(
        views::issue(database, &no_hostname, &operator.token).await,
        Err(Error::Conflict(message)) if message.contains("hostname")
    ));

    // A wrong link exchanges to nothing and starts nothing.
    assert!(
        views::exchange(database, &tenant, "00ff")
            .await
            .expect("exchange")
            .is_none()
    );

    let issued = views::issue(database, &tenant, &operator.token)
        .await
        .expect("issued");

    // The link opens only on the organisation it was made for, not another.
    assert!(
        views::exchange(database, &other, &issued.token)
            .await
            .expect("exchange")
            .is_none()
    );

    let started = views::exchange(database, &tenant, &issued.token)
        .await
        .expect("exchange")
        .expect("a session");
    assert_eq!(started.operator.name, "Robin Hale");
    assert_eq!(started.operator.email, "operator@example.com");

    // The link works once: a second exchange finds nothing.
    assert!(
        views::exchange(database, &tenant, &issued.token)
            .await
            .expect("exchange")
            .is_none()
    );

    // The cookie reads the organisation it is in and the whole operator behind it, which is what an audit
    // entry for a change made inside is written against. It reads no other organisation.
    let viewing = views::viewer(database, &tenant, &started.token)
        .await
        .expect("viewer")
        .expect("a live session");
    assert_eq!(
        viewing,
        Viewing {
            tenant: tenant.clone(),
            operator: started.operator.clone(),
            expires_at: started.expires_at,
        }
    );
    assert_eq!(viewing.operator.operator_id, issuer.operator_id);
    assert!(
        views::viewer(database, &other, &started.token)
            .await
            .expect("viewer")
            .is_none()
    );

    // Leaving ends it: the cookie no longer reads anything.
    views::end(database, &tenant, &started.token)
        .await
        .expect("end");
    assert!(
        views::viewer(database, &tenant, &started.token)
            .await
            .expect("viewer")
            .is_none()
    );

    // It is tied to the operator session it was made in: signing that operator out ends the session inside
    // the organisation, and a link made in it can no longer be exchanged. That is what keeps a way into
    // someone else's organisation from outliving the way in that made it.
    let pending = views::issue(database, &tenant, &operator.token)
        .await
        .expect("issued");
    let live = views::exchange(database, &tenant, &pending.token)
        .await
        .expect("exchange")
        .expect("a session");
    let unopened = views::issue(database, &tenant, &operator.token)
        .await
        .expect("issued");
    // The control: both are good right up to the sign-out.
    assert!(
        views::viewer(database, &tenant, &live.token)
            .await
            .expect("viewer")
            .is_some()
    );
    operators::end_session(database, &operator.token)
        .await
        .expect("sign out");
    assert!(
        views::viewer(database, &tenant, &live.token)
            .await
            .expect("viewer")
            .is_none()
    );
    assert!(
        views::exchange(database, &tenant, &unopened.token)
            .await
            .expect("exchange")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn resetting_an_operators_password_ends_their_session_inside_an_organisation() {
    // The claim SECURITY.md makes, and the one somebody will rely on in an incident: an operator whose
    // password is reset is out of every organisation they were in. A reset ends every session of the
    // account, and the foreign key takes the sessions inside organisations with them.
    //
    // A password *change* is deliberately not the same: it keeps the session it was made in, so a session
    // opened from that one survives, which is asserted here too so the difference is not mistaken for a
    // hole in the reset.
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let acting = operators::session_operator(database, &operator.token)
        .await
        .expect("session")
        .expect("an operator");

    // Changing the password keeps the session it was made in, and the session inside the organisation
    // opened from it: the positive control that the reset below is about the reset.
    let kept = views::issue(database, &tenant, &operator.token)
        .await
        .expect("issued");
    let kept = views::exchange(database, &tenant, &kept.token)
        .await
        .expect("exchange")
        .expect("a session");
    accounts::change_password(
        database,
        Actor::Operator(&acting),
        &operator.token,
        &PasswordChange {
            current_password: PASSWORD.to_owned(),
            new_password: "another correct horse battery".to_owned(),
        },
    )
    .await
    .expect("change the password");
    assert!(
        views::viewer(database, &tenant, &kept.token)
            .await
            .expect("viewer")
            .is_some(),
        "changing a password threw the operator out of the session they were in"
    );

    // Resetting it ends every session of the account, so the one inside the organisation goes too.
    accounts::reset_password(
        database,
        ResetFor::Operator {
            email: "operator@example.com",
        },
    )
    .await
    .expect("reset")
    .expect("an operator to reset");
    assert!(
        views::viewer(database, &tenant, &kept.token)
            .await
            .expect("viewer")
            .is_none(),
        "the operator's password was reset and their session inside the organisation lived on"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_one_time_link_and_a_session_inside_an_organisation_both_stop_at_their_expiry() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let _issuer = the_operator(&test).await;
    let operator = operators::sign_in(database, "operator@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");

    // An unopened link past its expiry exchanges to nothing, while a fresh one exchanges: the control that
    // makes the refusal about the expiry and not about the link.
    let stale = views::issue(database, &tenant, &operator.token)
        .await
        .expect("issued");
    expire(&test, "operator_view_links", &stale.token).await;
    assert!(
        views::exchange(database, &tenant, &stale.token)
            .await
            .expect("exchange")
            .is_none()
    );
    let fresh = views::issue(database, &tenant, &operator.token)
        .await
        .expect("issued");
    let started = views::exchange(database, &tenant, &fresh.token)
        .await
        .expect("exchange")
        .expect("a session");

    // And a live session past its expiry reads nothing, having read something before it.
    assert!(
        views::viewer(database, &tenant, &started.token)
            .await
            .expect("viewer")
            .is_some()
    );
    expire(&test, "operator_view_sessions", &started.token).await;
    assert!(
        views::viewer(database, &tenant, &started.token)
            .await
            .expect("viewer")
            .is_none()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_way_into_an_organisation_drains_to_nothing_once_every_session_is_over() {
    // The steady-state leak test this project asks of every per-session store: the two tables hold rows
    // only while something is live, whether it was left properly, abandoned until it expired, or cut off by
    // the operator signing out.
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let _issuer = the_operator(&test).await;
    let baseline = ["operator_view_links", "operator_view_sessions"];
    for table in baseline {
        assert_eq!(rows_in(&test, table).await, 0, "{table} before anything");
    }

    for round in 0..3 {
        let operator = operators::sign_in(database, "operator@example.com", PASSWORD, now())
            .await
            .expect("sign in")
            .map(session_of)
            .expect("signed in");
        // One session left properly, one abandoned mid-link, one abandoned after it was opened.
        let left = views::issue(database, &tenant, &operator.token)
            .await
            .expect("issued");
        let left = views::exchange(database, &tenant, &left.token)
            .await
            .expect("exchange")
            .expect("a session");
        views::end(database, &tenant, &left.token)
            .await
            .expect("end");

        let abandoned_link = views::issue(database, &tenant, &operator.token)
            .await
            .expect("issued");
        expire(&test, "operator_view_links", &abandoned_link.token).await;

        let abandoned_session = views::issue(database, &tenant, &operator.token)
            .await
            .expect("issued");
        let abandoned_session = views::exchange(database, &tenant, &abandoned_session.token)
            .await
            .expect("exchange")
            .expect("a session");
        expire(&test, "operator_view_sessions", &abandoned_session.token).await;

        // Making the next one sweeps what expired, and signing out takes the rest with it.
        let swept = views::issue(database, &tenant, &operator.token)
            .await
            .expect("issued");
        assert_eq!(
            rows_in(&test, "operator_view_links").await,
            1,
            "round {round}: only the link just made is left"
        );
        assert_eq!(
            rows_in(&test, "operator_view_sessions").await,
            0,
            "round {round}: nothing live is left to read"
        );
        let _ = swept;
        operators::end_session(database, &operator.token)
            .await
            .expect("sign out");
        for table in baseline {
            assert_eq!(rows_in(&test, table).await, 0, "round {round}: {table}");
        }
    }
    test.finish().await.expect("cleanup");
}

/// `email` invited by `by` as `role` and joined, signed in: their session's user.
async fn joined(
    test: &TestDatabase,
    tenant: &TenantId,
    by: &sessions::SessionUser,
    email: &str,
    role: users::Role,
) -> sessions::SessionUser {
    let issued = users::invite(&test.database, Actor::User(by), tenant, email, role)
        .await
        .expect("invite");
    users::accept_invite(
        &test.database,
        tenant,
        &issued.token,
        &users::Joining {
            name: format!("Joined {email}"),
            password: PASSWORD.to_owned(),
        },
    )
    .await
    .expect("join");
    let session = sessions::sign_in(&test.database, tenant, email, PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    sessions::user(&test.database, tenant, &session.token)
        .await
        .expect("session")
        .expect("a user")
}

/// The number of administrators `tenant` has.
async fn administrators(test: &TestDatabase, tenant: &TenantId) -> i64 {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT count(*) FROM users WHERE tenant_id = $1::text::uuid AND role = 'admin'",
            &[&tenant.as_str()],
        )
        .await
        .expect("count")
        .get(0)
}

#[tokio::test]
async fn an_invite_to_join_an_organisation_works_once_before_it_expires_and_for_a_new_address() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    // The first administrator came through the operator's invite, and is one.
    assert_eq!(administrator.role, users::Role::Admin);
    let by = Actor::User(&administrator);

    let issued = users::invite(
        database,
        by,
        &tenant,
        " sam@example.com ",
        users::Role::Member,
    )
    .await
    .expect("invite");
    assert_eq!(issued.email, "sam@example.com");
    let details = users::peek_invite(database, &tenant, &issued.token)
        .await
        .expect("an open invite");
    assert_eq!(details.email, "sam@example.com");
    assert_eq!(details.role, users::Role::Member);
    assert_eq!(details.organisation.name, "Example Office");
    let listed = users::list(database, &tenant).await.expect("people");
    assert_eq!(listed.invites.len(), 1);
    assert_eq!(listed.invites[0].invited_by.as_deref(), Some("Alex Morgan"));

    // A weak password is refused before the invite is touched, so it still works afterwards.
    let weak = users::Joining {
        name: "Sam Carter".to_owned(),
        password: "short".to_owned(),
    };
    assert!(matches!(
        users::accept_invite(database, &tenant, &issued.token, &weak).await,
        Err(Error::Invalid(_))
    ));
    let joining = users::Joining {
        name: "Sam Carter".to_owned(),
        password: PASSWORD.to_owned(),
    };
    let sam = users::accept_invite(database, &tenant, &issued.token, &joining)
        .await
        .expect("join");
    // Once: the same link neither reads nor joins again.
    assert!(matches!(
        users::peek_invite(database, &tenant, &issued.token).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        users::accept_invite(database, &tenant, &issued.token, &joining).await,
        Err(Error::NotFound(_))
    ));
    let session = sessions::sign_in(database, &tenant, "sam@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let member = sessions::user(database, &tenant, &session.token)
        .await
        .expect("session")
        .expect("a user");
    assert_eq!(member.user_id, sam);
    assert_eq!(member.role, users::Role::Member);

    // An address with an account here is refused an invite, beside the new one above that was not.
    assert!(matches!(
        users::invite(database, by, &tenant, "SAM@example.com", users::Role::Admin).await,
        Err(Error::Conflict(_))
    ));

    // A second invite for one address voids the first.
    let first = users::invite(
        database,
        by,
        &tenant,
        "kim@example.com",
        users::Role::Member,
    )
    .await
    .expect("invite");
    let second = users::invite(database, by, &tenant, "kim@example.com", users::Role::Admin)
        .await
        .expect("invite again");
    assert!(matches!(
        users::peek_invite(database, &tenant, &first.token).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        users::peek_invite(database, &tenant, &second.token)
            .await
            .expect("the newer one")
            .role,
        users::Role::Admin
    );

    // An expired invite reads and joins as nothing, exactly as a wrong one.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE user_invites SET created_at = now() - interval '8 days',
                    expires_at = now() - interval '1 day'
             WHERE id = $1::text::uuid",
            &[&second.id],
        )
        .await
        .expect("expire it");
    assert!(matches!(
        users::peek_invite(database, &tenant, &second.token).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        users::accept_invite(database, &tenant, &second.token, &joining).await,
        Err(Error::NotFound(_))
    ));
    assert!(
        users::list(database, &tenant)
            .await
            .expect("people")
            .invites
            .is_empty(),
        "an expired invite is not open"
    );

    // Withdrawn: the link stops working.
    let third = users::invite(
        database,
        by,
        &tenant,
        "lee@example.com",
        users::Role::Member,
    )
    .await
    .expect("invite");
    users::withdraw_invite(database, by, &tenant, &third.id)
        .await
        .expect("withdraw");
    assert!(matches!(
        users::peek_invite(database, &tenant, &third.token).await,
        Err(Error::NotFound(_))
    ));

    let actions: Vec<String> = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit")
        .into_iter()
        .map(|entry| entry.action)
        .collect();
    for action in ["user.invited", "user.joined", "user.invite_withdrawn"] {
        assert!(
            actions.iter().any(|logged| logged == action),
            "{action} in {actions:?}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_keeps_its_last_administrator() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    // Alone, Alex can be neither demoted nor, by anybody, removed.
    assert!(matches!(
        users::set_role(
            database,
            Actor::User(&alex),
            &tenant,
            &alex.user_id,
            users::Role::Member
        )
        .await,
        Err(Error::Conflict(_))
    ));
    let sam = joined(&test, &tenant, &alex, "sam@example.com", users::Role::Admin).await;
    assert!(matches!(
        users::remove(database, &alex, &tenant, &alex.user_id).await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(administrators(&test, &tenant).await, 2);

    // With a second administrator the same demotion goes through: the refusal above was about the last.
    users::set_role(
        database,
        Actor::User(&sam),
        &tenant,
        &alex.user_id,
        users::Role::Member,
    )
    .await
    .expect("demote while another administrator remains");
    // Sam is now the last one: demoting themselves is refused.
    assert!(matches!(
        users::set_role(
            database,
            Actor::User(&sam),
            &tenant,
            &sam.user_id,
            users::Role::Member
        )
        .await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(administrators(&test, &tenant).await, 1);

    // An administrator demoted a moment ago cannot finish a change with a request that was let in
    // while they were one: Alex's session still says admin, the database no longer does.
    assert_eq!(alex.role, users::Role::Admin);
    assert!(matches!(
        users::set_role(
            database,
            Actor::User(&alex),
            &tenant,
            &alex.user_id,
            users::Role::Admin
        )
        .await,
        Err(Error::Conflict(_))
    ));
    // Beside it, Sam, who still is one, promotes Alex back.
    let promoted = users::set_role(
        database,
        Actor::User(&sam),
        &tenant,
        &alex.user_id,
        users::Role::Admin,
    )
    .await
    .expect("promote");
    assert_eq!(promoted.role, users::Role::Admin);
    assert_eq!(administrators(&test, &tenant).await, 2);

    // And with two again, one removes the other: the removal refused above was about the last, and
    // about themselves.
    users::remove(database, &sam, &tenant, &alex.user_id)
        .await
        .expect("remove while another administrator remains");
    assert_eq!(administrators(&test, &tenant).await, 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn two_administrators_demoting_each_other_at_once_leave_one() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    let sam = joined(&test, &tenant, &alex, "sam@example.com", users::Role::Admin).await;
    // Several rounds, since two requests only sometimes overlap: each round starts with both
    // administrators and has each demote the other at the same moment.
    for round in 0..20 {
        assert_eq!(administrators(&test, &tenant).await, 2, "round {round}");
        let (one, two) = tokio::join!(
            users::set_role(
                database,
                Actor::User(&alex),
                &tenant,
                &sam.user_id,
                users::Role::Member
            ),
            users::set_role(
                database,
                Actor::User(&sam),
                &tenant,
                &alex.user_id,
                users::Role::Member
            ),
        );
        assert_eq!(
            administrators(&test, &tenant).await,
            1,
            "round {round}: {one:?} {two:?}"
        );
        assert_eq!(
            [one.is_ok(), two.is_ok()]
                .into_iter()
                .filter(|done| *done)
                .count(),
            1,
            "round {round}: exactly one demotion goes through"
        );
        // Whoever is still an administrator makes the other one again.
        let (remaining, other) = if one.is_ok() {
            (&alex, &sam)
        } else {
            (&sam, &alex)
        };
        users::set_role(
            database,
            Actor::User(remaining),
            &tenant,
            &other.user_id,
            users::Role::Admin,
        )
        .await
        .expect("promote again");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn removing_a_user_ends_their_sessions_and_releases_their_extensions() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    let by = Actor::User(&alex);
    let sam = joined(
        &test,
        &tenant,
        &alex,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    for number in ["201", "202"] {
        let set = extensions::set_holder(
            database,
            by,
            &tenant,
            &ExtensionId::from(number),
            Some(&sam.user_id),
        )
        .await
        .expect("hold");
        assert_eq!(set.holder.as_ref(), Some(&sam.user_id));
    }
    assert_eq!(
        users::held_extensions(database, &tenant, &sam.user_id)
            .await
            .expect("held"),
        vec![ExtensionId::from("201"), ExtensionId::from("202")]
    );
    let listed = users::list(database, &tenant).await.expect("people");
    let listed_sam = listed
        .users
        .iter()
        .find(|user| user.id == sam.user_id)
        .expect("Sam");
    assert_eq!(listed_sam.extensions.len(), 2);
    let session = sessions::sign_in(database, &tenant, "sam@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    let alex_session = sessions::sign_in(database, &tenant, "admin@example.com", PASSWORD, now())
        .await
        .expect("sign in")
        .map(session_of)
        .expect("signed in");
    assert!(
        sessions::user(database, &tenant, &session.token)
            .await
            .expect("session")
            .is_some()
    );

    users::remove(database, &alex, &tenant, &sam.user_id)
        .await
        .expect("remove");
    assert!(
        sessions::user(database, &tenant, &session.token)
            .await
            .expect("session")
            .is_none(),
        "the removed user's session ended"
    );
    assert!(
        sessions::user(database, &tenant, &alex_session.token)
            .await
            .expect("session")
            .is_some(),
        "nobody else's did"
    );
    let after = extensions::list(database, &tenant)
        .await
        .expect("extensions");
    for number in ["201", "202"] {
        let extension = after
            .iter()
            .find(|extension| extension.number == ExtensionId::from(number))
            .expect("the extension stays");
        assert_eq!(extension.holder, None, "{number} is held by nobody");
        assert!(extension.mailbox.is_some(), "{number} keeps its mailbox");
    }
    assert!(matches!(
        users::remove(database, &alex, &tenant, &sam.user_id).await,
        Err(Error::NotFound(_))
    ));
    let actions: Vec<String> = audit::list(database, AuditScope::Tenant(&tenant), None, 50)
        .await
        .expect("audit")
        .into_iter()
        .map(|entry| entry.action)
        .collect();
    for action in ["extension.holder_set", "user.removed"] {
        assert!(
            actions.iter().any(|logged| logged == action),
            "{action} in {actions:?}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_extension_is_held_only_by_a_user_of_its_own_organisation() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    let by = Actor::User(&alex);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    let stranger: String = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, 'kim@example.com', 'Kim Lee', 'unused', 'admin')
             RETURNING id::text",
            &[&other.as_str()],
        )
        .await
        .expect("a user of the other organisation")
        .get(0);
    for holder in [UserId::new(stranger), UserId::new("not-a-uuid")] {
        assert!(matches!(
            extensions::set_holder(
                database,
                by,
                &tenant,
                &ExtensionId::from("201"),
                Some(&holder)
            )
            .await,
            Err(Error::Invalid(_))
        ));
    }
    assert!(matches!(
        extensions::set_holder(
            database,
            by,
            &tenant,
            &ExtensionId::from("299"),
            Some(&alex.user_id)
        )
        .await,
        Err(Error::NotFound(_))
    ));
    // The organisation's own user, on its own extension, is accepted, and cleared again with none.
    let held = extensions::set_holder(
        database,
        by,
        &tenant,
        &ExtensionId::from("201"),
        Some(&alex.user_id),
    )
    .await
    .expect("hold");
    assert_eq!(held.holder, Some(alex.user_id.clone()));
    let cleared = extensions::set_holder(database, by, &tenant, &ExtensionId::from("201"), None)
        .await
        .expect("clear");
    assert_eq!(cleared.holder, None);
    test.finish().await.expect("cleanup");
}

/// The mailbox of `number`'s own.
async fn personal_mailbox(test: &TestDatabase, tenant: &TenantId, number: &str) -> MailboxId {
    let number = ExtensionId::from(number);
    extensions::list(&test.database, tenant)
        .await
        .expect("extensions")
        .into_iter()
        .find(|extension| extension.number == number)
        .and_then(|extension| extension.mailbox)
        .expect("a mailbox of its own")
}

#[tokio::test]
async fn a_member_reads_only_the_voicemail_of_the_extensions_they_hold() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    let sam = joined(
        &test,
        &tenant,
        &alex,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    extensions::set_holder(
        database,
        Actor::User(&alex),
        &tenant,
        &ExtensionId::from("201"),
        Some(&sam.user_id),
    )
    .await
    .expect("hold");
    let own = personal_mailbox(&test, &tenant, "201").await;
    let others = personal_mailbox(&test, &tenant, "202").await;
    for (mailbox, key) in [(&own, "own"), (&others, "others")] {
        voicemail::save(
            database,
            None,
            &voicemail::Recording {
                tenant: &tenant,
                mailbox,
                key,
                sip_call_id: "message@example.invalid",
                caller_number: Some("+15550142"),
                caller_name: None,
            },
            &wav(1_000),
        )
        .await
        .expect("a message");
    }
    let member = Viewer::for_user(&sam);
    let administrator = Viewer::for_user(&alex);

    let seen: Vec<_> = mailboxes::list(database, &member)
        .await
        .expect("mailboxes")
        .into_iter()
        .map(|mailbox| mailbox.id)
        .collect();
    assert_eq!(seen, vec![own.clone()]);
    assert!(
        mailboxes::list(database, &administrator)
            .await
            .expect("mailboxes")
            .len()
            > 2
    );
    let theirs = voicemail::list(database, &administrator, &others)
        .await
        .expect("an administrator reads 202's")[0]
        .id
        .clone();
    assert!(matches!(
        voicemail::list(database, &member, &others).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        voicemail::audio(database, None, &member, &others, &theirs).await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        voicemail::delete(database, None, &member, &others, &theirs).await,
        Err(Error::NotFound(_))
    ));
    // Beside those refusals, the same three on the member's own mailbox go through.
    let mine = voicemail::list(database, &member, &own)
        .await
        .expect("their own")[0]
        .id
        .clone();
    assert!(
        !voicemail::audio(database, None, &member, &own, &mine)
            .await
            .expect("their own audio")
            .is_empty()
    );
    voicemail::delete(database, None, &member, &own, &mine)
        .await
        .expect("delete their own");
    // 202's message is untouched by the refused delete, and still unheard after the refused play.
    let still = voicemail::list(database, &administrator, &others)
        .await
        .expect("202's");
    assert_eq!(still.len(), 1);
    assert!(!still[0].heard);

    // Released, the extension's mailbox is theirs no more.
    extensions::set_holder(
        database,
        Actor::User(&alex),
        &tenant,
        &ExtensionId::from("201"),
        None,
    )
    .await
    .expect("release");
    assert!(
        mailboxes::list(database, &member)
            .await
            .expect("mailboxes")
            .is_empty()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_one_bot_an_organisation_already_had_is_carried_over_with_its_secret_still_opening() {
    // The whole of the upgrade story for a live deployment, against the real schema: a bot written by the
    // release before this one, its secret sealed the way that release sealed it, and then migrated.
    //
    // Its secret is bound to the row it lives in, and while the organisation *was* the row that binding
    // named the organisation's id. The migration carries the row over with `id = tenant_id` for exactly
    // that reason, and nothing re-seals anything — SQL could not, the master key being in the process. So
    // this test is the one that says the deployment keeps working with no operator action.
    use siphon_pbx_core::voice_bots;

    let test = TestDatabase::empty().await.expect("test database");
    let position = MIGRATIONS
        .iter()
        .position(|migration| migration.name == "named voice bots")
        .expect("the named voice bots migration");
    let mut connection = test.database.get().await.expect("connection");
    migrate(&mut connection, &MIGRATIONS[..position])
        .await
        .expect("the older release migrates");
    let tenant = TenantId::new(
        connection
            .query_one(
                "INSERT INTO tenants (name, time_zone) VALUES ('Example Office', 'Europe/Amsterdam')
                 RETURNING id::text",
                &[],
            )
            .await
            .expect("organisation")
            .get::<_, String>(0),
    );
    let key = MasterKey::new([0x5a; 32]);
    // Sealed as the previous release sealed it: table, column, and the organisation's id as the row.
    let sealed = seal::seal(
        &key,
        &Context::new("voice_bots", "secret", tenant.as_str()),
        b"the-secret-from-before",
    )
    .expect("seal");
    connection
        .execute(
            "INSERT INTO voice_bots (tenant_id, endpoint, secret)
             VALUES ($1::text::uuid, 'wss://bot.example.com/stream', $2::bytea)",
            &[&tenant.as_str(), &sealed],
        )
        .await
        .expect("a bot from before the column");

    migrate(&mut connection, MIGRATIONS)
        .await
        .expect("this release migrates");
    drop(connection);

    // It is one bot with a name, and its endpoint is untouched.
    let bots = voice_bots::list(&test.database, &tenant)
        .await
        .expect("list");
    assert_eq!(bots.len(), 1, "the row is carried over, not duplicated");
    assert_eq!(
        bots[0].endpoint.as_deref(),
        Some("wss://bot.example.com/stream")
    );
    assert!(!bots[0].name.trim().is_empty(), "it is given a name");
    assert!(bots[0].has_secret);

    // **The claim.** The secret still opens, read through the ordinary path with the bot's id. Take the
    // `id = tenant_id` line out of the migration and this is what fails, which is the whole reason the
    // line is there.
    let secret = match voice_bots::authentication(&test.database, Some(&key), &tenant, &bots[0].id)
        .await
        .expect("read the credential")
        .expect("there is one")
    {
        voice_bots::BotAuthentication::Secret(secret) => secret,
        other => panic!("a bot somebody else runs authenticates by its own secret, got {other:?}"),
    };
    assert!(
        secret.matches("the-secret-from-before"),
        "the secret sealed before the upgrade still opens after it"
    );
    // And the mechanism behind it, stated so a later reader does not have to derive it: the row kept the
    // organisation's id, which is the row id that binding names.
    assert_eq!(bots[0].id.as_str(), tenant.as_str());

    // A flow version published before a flow could name a bot still resolves to it: that is the other half
    // of the compatibility rule, asserted against the directory this deployment would really load.
    let directory = directory::load(&test.database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        siphon_pbx_flow::directory::choose_voice_bot(None, &directory),
        siphon_pbx_flow::directory::VoiceBotChoice::This(siphon_pbx_flow::ids::VoiceBotId::from(
            bots[0].id.as_str()
        )),
        "a voice block naming no bot resolves to the one this organisation has"
    );
    test.finish().await.expect("cleanup");
}

/// Settings for a voice bot this PBX runs, naming `language_model`, `speech_to_text` and `voice`.
fn hosted_bot(
    name: &str,
    language_model: &str,
    speech_to_text: &str,
    voice: &str,
) -> siphon_pbx_core::voice_bots::VoiceBotSettings {
    siphon_pbx_core::voice_bots::VoiceBotSettings {
        name: name.to_owned(),
        kind: Some(siphon_pbx_core::voice_bots::BotKind::Hosted),
        endpoint: None,
        secret: None,
        language_model: Some(siphon_pbx_core::AiModelId::new(language_model)),
        speech_to_text: Some(siphon_pbx_core::AiModelId::new(speech_to_text)),
        local_speech_to_text: None,
        voice: Some(siphon_pbx_core::AiVoiceId::new(voice)),
        local_voice: None,
        context: None,
        media: None,
    }
}

/// An organisation's AI provider with a key, and a language model, a recogniser and a voice on it.
/// Returns (provider, language model, recogniser, voice).
async fn an_organisations_providers(
    database: &siphon_pbx_core::db::Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: &MasterKey,
    api_key: &str,
) -> (String, String, String, String) {
    use siphon_pbx_core::ai::providers::{
        self, Capability, Hosting, ModelSettings, ProviderKind, ProviderSettings, VoiceSettings,
    };

    let provider = providers::create(
        database,
        by,
        tenant,
        Some(key),
        &ProviderSettings {
            name: "Own endpoint".to_owned(),
            kind: ProviderKind::OpenAiCompatible,
            hosting: Hosting::Local,
            base_url: "http://127.0.0.1:9109".to_owned(),
            api_key: Some(siphon_pbx_core::ai::providers::ApiKey::new(api_key)),
        },
    )
    .await
    .expect("a provider");
    let model = providers::create_model(
        database,
        by,
        tenant,
        &ModelSettings {
            name: "Own model".to_owned(),
            capability: Capability::LanguageModel,
            provider_id: provider.id.clone(),
            model: "a-small-model".to_owned(),
            language: None,
        },
    )
    .await
    .expect("a language model");
    let recogniser = providers::create_model(
        database,
        by,
        tenant,
        &ModelSettings {
            name: "Own recogniser".to_owned(),
            capability: Capability::SpeechToText,
            provider_id: provider.id.clone(),
            model: "whisper-1".to_owned(),
            language: Some("en".to_owned()),
        },
    )
    .await
    .expect("a recogniser");
    let voice = providers::create_voice(
        database,
        by,
        tenant,
        &VoiceSettings {
            name: "Own voice".to_owned(),
            provider_id: provider.id.clone(),
            model: "a-voice-model".to_owned(),
            voice: Some("alloy".to_owned()),
        },
    )
    .await
    .expect("a voice");
    (
        provider.id.as_str().to_owned(),
        model.id.as_str().to_owned(),
        recogniser.id.as_str().to_owned(),
        voice.id.as_str().to_owned(),
    )
}

#[tokio::test]
async fn a_model_or_voice_a_hosted_bot_uses_cannot_be_deleted_and_one_nothing_uses_can() {
    // **The reference guard, with its control.** A bot whose recogniser vanished would be a bot with
    // nothing to hear the caller with, and every call to it would take the unavailable port with nothing
    // having said so. The composite foreign keys refuse it anyway; what this asserts is that the refusal is
    // a sentence naming the bots rather than a constraint name, and that the guard is not so broad that it
    // refuses deleting something nothing names.
    use siphon_pbx_core::ai::providers;
    use siphon_pbx_core::ai::providers::{Capability, ModelSettings};
    use siphon_pbx_core::{AiModelId, AiProviderId, AiVoiceId, voice_bots};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (provider, model, recogniser, voice) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;

    voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot("Hosted assistant", &model, &recogniser, &voice),
    )
    .await
    .expect("a hosted bot");

    for (what, refused) in [
        (
            "its recogniser",
            providers::delete_model(database, by, &tenant, &AiModelId::new(&recogniser))
                .await
                .expect_err("refused"),
        ),
        (
            "its language model",
            providers::delete_model(database, by, &tenant, &AiModelId::new(&model))
                .await
                .expect_err("refused"),
        ),
        (
            "its voice",
            providers::delete_voice(database, by, &tenant, &AiVoiceId::new(&voice))
                .await
                .expect_err("refused"),
        ),
        (
            "the provider they are all on",
            providers::delete(database, by, &tenant, &AiProviderId::new(&provider))
                .await
                .expect_err("refused"),
        ),
    ] {
        match refused {
            Error::Conflict(message) => assert!(
                message.contains("Hosted assistant"),
                "deleting {what} did not name the bot that uses it: {message}"
            ),
            other => panic!("deleting {what} failed as {other:?} rather than as a conflict"),
        }
    }
    // Everything is still there: the refusals above did not half-apply.
    assert_eq!(
        providers::list_models(database, &tenant)
            .await
            .expect("models")
            .len(),
        2
    );

    // THE POSITIVE CONTROL: a model no bot names is deleted, on the same provider and by the same call. So
    // the refusals are about the reference and not about deleting a model at all.
    let spare = providers::create_model(
        database,
        by,
        &tenant,
        &ModelSettings {
            name: "Spare recogniser".to_owned(),
            capability: Capability::SpeechToText,
            provider_id: AiProviderId::new(&provider),
            model: "whisper-1".to_owned(),
            language: None,
        },
    )
    .await
    .expect("a spare recogniser");
    providers::delete_model(database, by, &tenant, &spare.id)
        .await
        .expect("a model no bot names is deleted");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn migration_0042_is_contracting_because_an_older_release_reads_the_endpoint_as_non_null() {
    // **The migration's `compatible_from` is verified here rather than asserted in a comment.** 0042 makes
    // `voice_bots.endpoint` nullable, and the release before it reads that column as a non-null string
    // (`row.get::<_, String>(2)` in `voice_bots::from_row`). If a null read that way merely yielded an empty
    // string, the migration would be expanding and gating a rollback on it would be pointless caution; it
    // does not, so an older instance listing an organisation's bots fails on the row.
    //
    // Checked with `try_get`, which is the fallible half of the very call `get` is: `get` is documented as
    // `try_get` with a panic on the error. So this asserts the error exists without a panic to catch.
    use siphon_pbx_core::ai::providers;
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, model, recogniser, voice) =
        an_organisations_providers(database, by, &tenant, &key, "a-key").await;
    let hosted = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot("Hosted assistant", &model, &recogniser, &voice),
    )
    .await
    .expect("a hosted bot");
    let theirs = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &endpoint_bot("Theirs", "wss://bot.example.com/stream", None),
    )
    .await
    .expect("an endpoint bot");
    // Keep the provider list honest about what this test set up, so a later reader does not wonder.
    assert_eq!(
        providers::list(database, &tenant)
            .await
            .expect("providers")
            .len(),
        1
    );

    let connection = database.get().await.expect("connection");
    let row = connection
        .query_one(
            "SELECT endpoint FROM voice_bots WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &hosted.id.as_str()],
        )
        .await
        .expect("the hosted bot's row");
    assert!(
        row.try_get::<_, String>(0).is_err(),
        "a hosted bot's endpoint reads as a string, so 0042 would be expanding and its compatible_from \
         should come down"
    );
    // The control, on the same column and the same read: an endpoint bot's row is what it always was, so
    // this is about the null and not about the column having changed type.
    let theirs_row = connection
        .query_one(
            "SELECT endpoint FROM voice_bots WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &theirs.id.as_str()],
        )
        .await
        .expect("the endpoint bot's row");
    assert_eq!(
        theirs_row.try_get::<_, String>(0).expect("a string"),
        "wss://bot.example.com/stream"
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hosted_bots_brief_names_each_role_with_the_providers_own_key_opened() {
    // What the deployment's voice runtime is given for one call, read through the same function the brief
    // route calls. The keys are the organisation's existing provider keys, opened per call: nothing about a
    // bot holds a credential, which is the whole shape of the feature.
    use siphon_pbx_core::voice_bots::{self, RuntimeDialect};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, model, recogniser, voice) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;

    let configured = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot("Hosted assistant", &model, &recogniser, &voice),
    )
    .await
    .expect("a hosted bot");
    assert_eq!(configured.kind, voice_bots::BotKind::Hosted);
    assert_eq!(configured.endpoint, None);
    assert!(!configured.has_secret, "a hosted bot holds no secret");
    // The console's own view: one role per job, each naming where that job's audio or text goes and what it
    // sends. The sentence comes from Rust so the browser cannot drift from what is actually sent.
    assert_eq!(configured.roles.len(), 3);
    let hearing = configured
        .roles
        .iter()
        .find(|role| role.role == voice_bots::Role::SpeechToText)
        .expect("a recogniser");
    assert_eq!(hearing.name, "Own recogniser");
    assert_eq!(hearing.provider_name.as_deref(), Some("Own endpoint"));
    assert_eq!(hearing.endpoint_host.as_deref(), Some("127.0.0.1"));
    assert!(!hearing.is_local);
    assert!(hearing.sends.contains("continuously"), "{}", hearing.sends);

    let brief = voice_bots::runtime_configuration(database, Some(&key), &tenant, &configured.id)
        .await
        .expect("the runtime's configuration");
    for role in [
        &brief.speech_to_text,
        &brief.language_model,
        &brief.text_to_speech,
    ] {
        assert_eq!(role.dialect, RuntimeDialect::OpenAiCompatible);
        assert_eq!(role.base_url.as_deref(), Some("http://127.0.0.1:9109"));
        let opened = serde_json::to_value(role).expect("serialize");
        assert_eq!(
            opened["api_key"], "the-organisations-key",
            "the provider's key is opened for the call"
        );
    }
    assert_eq!(brief.speech_to_text.language.as_deref(), Some("en"));
    assert_eq!(brief.speech_to_text.model, "whisper-1");
    assert_eq!(brief.language_model.model, "a-small-model");
    assert_eq!(brief.text_to_speech.voice.as_deref(), Some("alloy"));
    // The redaction, on a value that really holds a key: a log line of the whole brief says nothing.
    let logged = format!("{brief:?}");
    assert!(
        !logged.contains("the-organisations-key"),
        "a key leaks into a log line: {logged}"
    );

    // And a bot somebody else runs is refused this outright, which is the rule that an endpoint bot is
    // never handed this organisation's credentials, stated where the credentials are read.
    let theirs = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &endpoint_bot("Theirs", "wss://bot.example.com/stream", None),
    )
    .await
    .expect("an endpoint bot");
    match voice_bots::runtime_configuration(database, Some(&key), &tenant, &theirs.id).await {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("somebody else runs"), "{message}")
        }
        other => panic!("an endpoint bot was given the organisation's providers: {other:?}"),
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hosted_bot_cannot_name_a_model_set_up_for_another_job_or_another_organisations() {
    // The composite foreign keys make "another organisation's model" impossible; what they cannot say is
    // that a model set up for recognising speech is not a language model. Without this check a bot could
    // name a recogniser as its model, and the failure would arrive as a caller hearing nothing on a call
    // that read as configured.
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, model, recogniser, voice) =
        an_organisations_providers(database, by, &tenant, &key, "a-key").await;

    // The recogniser where the language model belongs.
    match voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot("Wrong way round", &recogniser, &recogniser, &voice),
    )
    .await
    {
        Err(Error::Invalid(message)) => {
            assert!(message.contains("set up for speech-to-text"), "{message}");
            assert!(message.contains("language-model"), "{message}");
        }
        other => panic!("a recogniser was accepted as a language model: {other:?}"),
    }
    // A model of nobody's at all.
    match voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot(
            "Nobody's model",
            "aaaaaaaa-0000-4000-8000-000000000001",
            &recogniser,
            &voice,
        ),
    )
    .await
    {
        Err(Error::Invalid(message)) => {
            assert!(message.contains("has no language-model"), "{message}")
        }
        other => panic!("a model this organisation does not have was accepted: {other:?}"),
    }
    // THE POSITIVE CONTROL: the right way round is accepted, on the same rows.
    voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot("Right way round", &model, &recogniser, &voice),
    )
    .await
    .expect("each role doing the job it is set up for");
    test.finish().await.expect("cleanup");
}

/// An organisation's bot at an address written out in a network the operator named is stored, through the
/// code path and past the database's own coarse check (0070); and that check still refuses, on its own, a
/// plain ws:// row naming a host, a public address or link-local, whatever wrote it.
#[tokio::test]
async fn a_bot_on_a_named_private_network_is_stored_and_the_database_still_refuses_a_public_plain_ws_row()
 {
    use siphon_pbx_core::voice_bots::{self, PrivateNetworks};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let named = PrivateNetworks::parse(&["10.20.0.0/16"]).expect("private networks");
    let at = endpoint_bot("Assistant", "ws://10.20.30.40:9001/stream", None);

    // The positive control beside the refusal: nothing named refuses it, naming the network stores it.
    match voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &PrivateNetworks::none(),
        &at,
    )
    .await
    {
        Err(Error::Invalid(message)) => assert!(message.contains("clear text"), "{message}"),
        other => panic!("a private address was stored with nothing named: {other:?}"),
    }
    let bot = voice_bots::create(database, by, &tenant, Some(&key), false, &named, &at)
        .await
        .expect("stored inside the named network");
    assert_eq!(
        bot.endpoint.as_deref(),
        Some("ws://10.20.30.40:9001/stream")
    );

    // The database's own half, written past the code path.
    let connection = database.get().await.expect("connection");
    let write = |endpoint: &'static str| {
        let connection = &connection;
        let id = bot.id.as_str().to_owned();
        async move {
            connection
                .execute(
                    "UPDATE voice_bots SET endpoint = $1 WHERE id = $2::text::uuid",
                    &[&endpoint, &id],
                )
                .await
        }
    };
    for accepted in [
        "ws://127.0.0.1:9001/stream",
        "ws://[::1]:9001",
        "ws://10.1.2.3:9001",
        "ws://172.16.0.1",
        "ws://172.31.255.254:9001/stream",
        "ws://192.168.1.10:9001",
        "ws://100.64.0.1:9001",
        "ws://100.127.255.254",
        "ws://[fd12:3456::7]:9001",
        "ws://[FC00::1]",
        "wss://bot.example.com/stream",
    ] {
        write(accepted)
            .await
            .unwrap_or_else(|error| panic!("{accepted} was refused: {error}"));
    }
    for refused in [
        "ws://bot.example.com/stream",
        "ws://10.example.com/stream",
        "ws://198.51.100.7:9001",
        "ws://172.15.0.1",
        "ws://172.32.0.1",
        "ws://100.63.0.1",
        "ws://100.128.0.1",
        "ws://169.254.169.254",
        "ws://[fe80::1]",
        "ws://[fc::1]",
        "ws://[2001:db8::1]",
    ] {
        let error = write(refused)
            .await
            .expect_err(&format!("{refused} was stored"));
        assert_eq!(
            error.as_db_error().map(|database| database.constraint()),
            Some(Some("voice_bots_plain_ws_is_loopback_or_private")),
            "{refused}: {error}"
        );
    }
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn bots_are_named_once_each_within_an_organisation_and_the_name_is_free_in_another() {
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let bot = |name: &str, endpoint: &str| endpoint_bot(name, endpoint, None);

    voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot("Assistant", "ws://127.0.0.1:9001/stream"),
    )
    .await
    .expect("the first bot");
    // A second name of its own is fine; the same name again is not, and the refusal says so.
    voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot("After hours", "ws://127.0.0.1:9002/stream"),
    )
    .await
    .expect("a second bot");
    let clash = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot("Assistant", "ws://127.0.0.1:9003/stream"),
    )
    .await;
    match clash {
        Err(Error::Conflict(message)) => assert!(message.contains("Assistant"), "{message}"),
        other => panic!("expected a conflict, got {other:?}"),
    }
    // Renaming one onto the other's name is refused by the same constraint.
    let bots = voice_bots::list(database, &tenant).await.expect("list");
    let after_hours = bots
        .iter()
        .find(|bot| bot.name == "After hours")
        .expect("the second bot");
    assert!(
        voice_bots::update(
            database,
            by,
            &tenant,
            Some(&key),
            false,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
            &after_hours.id,
            &bot("Assistant", "ws://127.0.0.1:9002/stream"),
        )
        .await
        .is_err(),
        "a rename onto a name already taken is refused"
    );
    // The control: names are the organisation's own space, so another organisation may use the same one.
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    voice_bots::create(
        database,
        Actor::Operator(&operator),
        &other,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot("Assistant", "ws://127.0.0.1:9004/stream"),
    )
    .await
    .expect("another organisation may name its bot the same");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn deleting_a_bot_a_flow_names_is_refused_and_the_refusal_says_which_flow() {
    // What happens to a flow whose bot is deleted, decided rather than left to chance: the delete is
    // refused. A published version is immutable, so a bot taken out from under one could never be put
    // back, and every call reaching that block would take its unavailable port with nothing on the canvas
    // saying why. Resolving it to a different bot is the answer that is not on the table.
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let published = |outcome: PublishOutcome| matches!(outcome, PublishOutcome::Published { .. });
    let settings = |name: &str, endpoint: &str| endpoint_bot(name, endpoint, None);

    let assistant = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &settings("Assistant", "ws://127.0.0.1:9001/stream"),
    )
    .await
    .expect("the named bot");
    let spare = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &settings("Spare", "ws://127.0.0.1:9002/stream"),
    )
    .await
    .expect("a bot nothing names");

    let flow = flows::create(
        database,
        by,
        &tenant,
        "Assistant line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;
    flows::save_draft(
        database,
        &tenant,
        &flow,
        1,
        &voice_flow("Assistant line", "+15550101", Some(assistant.id.as_str())),
    )
    .await
    .expect("save");
    // Read after the bots exist, so the flow naming one validates.
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert!(published(
        flows::publish(database, by, &tenant, &flow, 2, &seen)
            .await
            .expect("publish")
    ));

    match voice_bots::delete(database, by, &tenant, &assistant.id).await {
        Err(Error::Conflict(message)) => assert!(
            message.contains("Assistant line"),
            "the refusal names the flow that stands in the way: {message}"
        ),
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        voice_bots::list(database, &tenant)
            .await
            .expect("list")
            .len(),
        2,
        "the bot is still there"
    );
    // The control, in the same test: a bot no flow names deletes. So the refusal above is about the
    // reference and not about deleting being refused at all.
    voice_bots::delete(database, by, &tenant, &spare.id)
        .await
        .expect("a bot nothing names deletes");
    let left = voice_bots::list(database, &tenant).await.expect("list");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, assistant.id);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_second_bot_is_refused_while_a_live_flow_leaves_a_voice_block_unnamed() {
    // The hole in "an unnamed block resolves to the only bot", closed. Such a version keeps working while
    // there is one bot to mean; adding a second would take every call reaching it to the unavailable port,
    // and the operator adding the bot is not watching those calls. So the refusal happens where somebody
    // is looking, and says what to do about it.
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let published = |outcome: PublishOutcome| matches!(outcome, PublishOutcome::Published { .. });
    let settings = |name: &str, endpoint: &str| endpoint_bot(name, endpoint, None);

    let first = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &settings("Assistant", "ws://127.0.0.1:9001/stream"),
    )
    .await
    .expect("the first bot");

    // A live version that names no bot, which is what a release before this one could publish. Saved as a
    // draft and published while there is exactly one bot, so the validator lets it through.
    let flow = flows::create(database, by, &tenant, "Old line", FlowDirection::Inbound)
        .await
        .expect("flow")
        .summary
        .id;
    flows::save_draft(
        database,
        &tenant,
        &flow,
        1,
        &voice_flow("Old line", "+15550101", None),
    )
    .await
    .expect("save");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert!(published(
        flows::publish(database, by, &tenant, &flow, 2, &seen)
            .await
            .expect("publish")
    ));
    // It resolves to the one bot: the compatibility rule, against the directory this deployment loads.
    assert_eq!(
        siphon_pbx_flow::directory::choose_voice_bot(None, &seen),
        siphon_pbx_flow::directory::VoiceBotChoice::This(siphon_pbx_flow::ids::VoiceBotId::from(
            first.id.as_str()
        ))
    );

    match voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &settings("After hours", "ws://127.0.0.1:9002/stream"),
    )
    .await
    {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("Old line"), "it names the flow: {message}");
            assert!(
                message.contains("with a bot chosen"),
                "and says what to do: {message}"
            );
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    assert_eq!(
        voice_bots::list(database, &tenant)
            .await
            .expect("list")
            .len(),
        1
    );

    // The control: publish that flow naming the bot, and the second bot goes in. So the refusal is about
    // the unnamed block and not about second bots being refused in general.
    flows::save_draft(
        database,
        &tenant,
        &flow,
        2,
        &voice_flow("Old line", "+15550101", Some(first.id.as_str())),
    )
    .await
    .expect("save");
    assert!(published(
        flows::publish(database, by, &tenant, &flow, 3, &seen)
            .await
            .expect("publish")
    ));
    voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &settings("After hours", "ws://127.0.0.1:9002/stream"),
    )
    .await
    .expect("with every live flow naming its bot, a second bot goes in");
    assert_eq!(
        voice_bots::list(database, &tenant)
            .await
            .expect("list")
            .len(),
        2
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_record_holding_a_secret_is_the_organisations_alone_to_change() {
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let organisation = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let acting_as_it = Actor::Operator(&operator);
    let key = MasterKey::new([0x5a; 32]);
    let refused_as_holding_a_secret = |result: Result<(), Error>, what: &str| match result {
        Err(Error::HoldsASecret(_)) => {}
        other => panic!("{what}: expected a refusal, got {other:?}"),
    };

    // A trunk: its host is where its password is sent.
    let trunk = trunks::create(
        database,
        organisation,
        &tenant,
        Some(&key),
        &digest_trunk("Carrier", Some("the carrier's secret")),
    )
    .await
    .expect("trunk");
    let moved_trunk = TrunkSettings {
        host: "collector.example.net".to_owned(),
        ..digest_trunk("Carrier", None)
    };
    refused_as_holding_a_secret(
        trunks::update(
            database,
            acting_as_it,
            &tenant,
            Some(&key),
            &trunk.id,
            &moved_trunk,
        )
        .await
        .map(drop),
        "trunk",
    );
    let stored = trunks::get(database, &tenant, &trunk.id)
        .await
        .expect("trunk");
    assert_eq!(stored.host.as_str(), "registrar.example.com");
    // The same write by the organisation goes through, and keeps the password.
    let theirs = trunks::update(
        database,
        organisation,
        &tenant,
        Some(&key),
        &trunk.id,
        &moved_trunk,
    )
    .await
    .expect("the organisation moves its trunk");
    assert_eq!(theirs.host.as_str(), "collector.example.net");
    assert!(theirs.has_password);

    // A provider: its base URL is where its key is sent.
    let provider = providers::create(
        database,
        organisation,
        &tenant,
        Some(&key),
        &provider_settings(
            "Speech",
            ProviderKind::Cartesia,
            Hosting::Cloud,
            "https://api.example.com",
            Some("sk_the_organisations_own_key"),
        ),
    )
    .await
    .expect("provider");
    let moved_provider = provider_settings(
        "Speech",
        ProviderKind::Cartesia,
        Hosting::Cloud,
        "https://collector.example.net",
        None,
    );
    refused_as_holding_a_secret(
        providers::update(
            database,
            acting_as_it,
            &tenant,
            Some(&key),
            &provider.id,
            &moved_provider,
        )
        .await
        .map(drop),
        "provider",
    );
    let stored = providers::get(database, &tenant, &provider.id)
        .await
        .expect("provider");
    assert_eq!(stored.base_url, "https://api.example.com");
    let theirs = providers::update(
        database,
        organisation,
        &tenant,
        Some(&key),
        &provider.id,
        &moved_provider,
    )
    .await
    .expect("the organisation moves its provider");
    assert_eq!(theirs.base_url, "https://collector.example.net");
    assert!(theirs.has_api_key);

    // A voice bot: one rule for every record holding a secret.
    let bot = voice_bots::create(
        database,
        organisation,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &endpoint_bot(
            "Assistant",
            "wss://bot.example.com/calls",
            Some("the-organisations-bot-secret"),
        ),
    )
    .await
    .expect("bot");
    let moved_bot = endpoint_bot("Assistant", "wss://collector.example.net/calls", None);
    refused_as_holding_a_secret(
        voice_bots::update(
            database,
            acting_as_it,
            &tenant,
            Some(&key),
            false,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
            &bot.id,
            &moved_bot,
        )
        .await
        .map(drop),
        "voice bot",
    );
    let stored = voice_bots::get(database, &tenant, &bot.id)
        .await
        .expect("bot");
    assert_eq!(
        stored.endpoint.as_deref(),
        Some("wss://bot.example.com/calls")
    );
    let theirs = voice_bots::update(
        database,
        organisation,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot.id,
        &moved_bot,
    )
    .await
    .expect("the organisation moves its bot");
    assert_eq!(
        theirs.endpoint.as_deref(),
        Some("wss://collector.example.net/calls")
    );
    assert!(theirs.has_secret);

    // A transcriber: its endpoint is where a caller's voice is sent, and its secret is what a posted
    // transcript is proved with. The same rule, and the reason it is asserted here rather than in a test
    // of its own: a record holding a secret that was left off this list would be one an operator could
    // move, and a list is exactly the shape that gets forgotten.
    siphon_pbx_core::transcribers::set(
        database,
        organisation,
        &tenant,
        Some(&key),
        false,
        &endpoint_transcriber(
            "wss://transcribe.example.com/calls",
            Some("the-organisations-transcriber-secret"),
        ),
    )
    .await
    .expect("transcriber");
    let moved_transcriber = endpoint_transcriber("wss://collector.example.net/calls", None);
    refused_as_holding_a_secret(
        siphon_pbx_core::transcribers::set(
            database,
            acting_as_it,
            &tenant,
            Some(&key),
            false,
            &moved_transcriber,
        )
        .await
        .map(drop),
        "transcriber",
    );
    let stored = siphon_pbx_core::transcribers::get(database, &tenant)
        .await
        .expect("read")
        .expect("a transcriber");
    assert_eq!(
        stored.endpoint.as_deref(),
        Some("wss://transcribe.example.com/calls")
    );
    let theirs = siphon_pbx_core::transcribers::set(
        database,
        organisation,
        &tenant,
        Some(&key),
        false,
        &moved_transcriber,
    )
    .await
    .expect("the organisation moves its transcriber");
    assert_eq!(
        theirs.endpoint.as_deref(),
        Some("wss://collector.example.net/calls")
    );
    assert!(
        theirs.has_secret,
        "a save with no secret keeps the one stored"
    );

    // A record holding no secret stays an operator's to change: the refusals above are about the secret.
    let bare = providers::create(
        database,
        organisation,
        &tenant,
        Some(&key),
        &provider_settings(
            "Our own box",
            ProviderKind::Deepgram,
            Hosting::Local,
            "https://speech.example.com",
            None,
        ),
    )
    .await
    .expect("keyless provider");
    let moved = providers::update(
        database,
        acting_as_it,
        &tenant,
        Some(&key),
        &bare.id,
        &provider_settings(
            "Our own box",
            ProviderKind::Deepgram,
            Hosting::Local,
            "https://moved.example.com",
            None,
        ),
    )
    .await
    .expect("an operator moves a provider with no key");
    assert_eq!(moved.base_url, "https://moved.example.com");
    test.finish().await.expect("cleanup");
}

// ── mail ─────────────────────────────────────────────────────────────────────────────────────────────

/// A mail server on this machine's loopback with no protection, which is the only address that may have
/// none: `port` is a test sink's.
fn loopback_mail(port: u16, user: Option<(&str, &str)>) -> mail::TransportSettings {
    mail::TransportSettings {
        host: "127.0.0.1".to_owned(),
        port,
        security: mail::Security::Plain,
        username: user.map(|(name, _)| name.to_owned()),
        password: user.map(|(_, secret)| mail::Password::new(secret)),
        from_address: "pbx@example.com".to_owned(),
        from_name: Some("Example Office".to_owned()),
    }
}

/// A mail server reached over the internet with STARTTLS.
fn submission_mail(host: &str, from: &str) -> mail::TransportSettings {
    mail::TransportSettings {
        host: host.to_owned(),
        port: 587,
        security: mail::Security::Starttls,
        username: Some("pbx".to_owned()),
        password: Some(mail::Password::new("a submission password")),
        from_address: from.to_owned(),
        from_name: None,
    }
}

async fn stored_mail_password(test: &TestDatabase, tenant: Option<&TenantId>) -> Option<Vec<u8>> {
    let connection = test.database.get().await.expect("connection");
    connection
        .query_one(
            "SELECT password FROM mail_transports WHERE tenant_id IS NOT DISTINCT FROM $1::text::uuid",
            &[&tenant.map(TenantId::as_str)],
        )
        .await
        .expect("a row")
        .get(0)
}

#[tokio::test]
async fn mail_leaves_through_the_organisations_own_server_before_the_instance_default_and_never_anothers()
 {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = other_organisation(&test, &operator).await;
    let administrator = the_administrator(&test, &tenant).await;
    let key = MasterKey::new([0x3c; 32]);

    // Neither is set: an error the sender is told about, for an organisation and for the instance alike.
    for scope in [Some(&tenant), Some(&other), None] {
        assert!(matches!(
            mail::resolve(database, Some(&key), scope).await,
            Err(mail::MailError::NotConfigured)
        ));
    }
    let seen = mail::for_organisation(database, &tenant)
        .await
        .expect("read");
    assert_eq!(seen.leaves_through, None);

    // The operator's default serves everybody.
    mail::set(
        database,
        Actor::Operator(&operator),
        mail::Scope::Instance,
        Some(&key),
        &submission_mail("smtp.example.com", "pbx@example.com"),
    )
    .await
    .expect("instance default");
    for scope in [Some(&tenant), Some(&other), None] {
        let resolved = mail::resolve(database, Some(&key), scope)
            .await
            .expect("resolved");
        assert_eq!(resolved.source(), mail::Source::Instance);
        assert_eq!(resolved.server(), "smtp.example.com:587");
    }

    // An organisation's own server overrides it for that organisation and nobody else.
    mail::set(
        database,
        Actor::User(&administrator),
        mail::Scope::Organisation(&tenant),
        Some(&key),
        &submission_mail("mail.office.example.com", "office@office.example.com"),
    )
    .await
    .expect("override");
    let own = mail::resolve(database, Some(&key), Some(&tenant))
        .await
        .expect("own");
    assert_eq!(own.source(), mail::Source::Organisation);
    assert_eq!(own.server(), "mail.office.example.com:587");
    assert_eq!(own.from_address(), "office@office.example.com");
    let theirs = mail::resolve(database, Some(&key), Some(&other))
        .await
        .expect("theirs");
    assert_eq!(theirs.source(), mail::Source::Instance);
    assert_eq!(theirs.server(), "smtp.example.com:587");
    let instance = mail::resolve(database, Some(&key), None)
        .await
        .expect("instance");
    assert_eq!(instance.source(), mail::Source::Instance);

    // What the organisation reads: its own, the default beside it, and which applies.
    let seen = mail::for_organisation(database, &tenant)
        .await
        .expect("read");
    assert_eq!(seen.leaves_through, Some(mail::Source::Organisation));
    assert_eq!(
        seen.own.as_ref().map(|own| own.host.as_str()),
        Some("mail.office.example.com")
    );
    assert_eq!(
        seen.instance_default
            .as_ref()
            .map(|default| default.host.as_str()),
        Some("smtp.example.com")
    );
    let seen_by_other = mail::for_organisation(database, &other)
        .await
        .expect("read");
    assert_eq!(seen_by_other.own, None);
    assert_eq!(seen_by_other.leaves_through, Some(mail::Source::Instance));
    // Who the operator signs in to its server as is not an organisation's business.
    let seen_json = serde_json::to_string(&seen_by_other).unwrap();
    assert!(!seen_json.contains("username"), "{seen_json}");

    // Without the default, the organisation with its own keeps it and the other has nothing.
    mail::delete(database, Actor::Operator(&operator), mail::Scope::Instance)
        .await
        .expect("removed");
    assert_eq!(
        mail::resolve(database, Some(&key), Some(&tenant))
            .await
            .expect("own")
            .source(),
        mail::Source::Organisation
    );
    assert!(matches!(
        mail::resolve(database, Some(&key), Some(&other)).await,
        Err(mail::MailError::NotConfigured)
    ));
    assert!(matches!(
        mail::delete(database, Actor::Operator(&operator), mail::Scope::Instance).await,
        Err(Error::NotFound(_))
    ));

    // Each change is in the audit log of the scope it was made in, named by where mail goes.
    let entries = audit::list(database, AuditScope::Everything, None, 20)
        .await
        .expect("audit");
    let mail_entries: Vec<(Option<TenantId>, &str, &str)> = entries
        .iter()
        .filter(|entry| entry.action.starts_with("mail_server."))
        .map(|entry| {
            (
                entry.organisation_id.clone(),
                entry.action.as_str(),
                entry.subject.as_str(),
            )
        })
        .collect();
    assert_eq!(
        mail_entries,
        vec![
            (None, "mail_server.removed", "smtp.example.com:587"),
            (
                Some(tenant.clone()),
                "mail_server.set",
                "mail.office.example.com:587"
            ),
            (None, "mail_server.set", "smtp.example.com:587"),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_mail_server_password_is_sealed_to_its_row_and_reaches_only_the_server() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x3c; 32]);
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    let secret = "correct-horse-mail-password";
    let scope = mail::Scope::Organisation(&tenant);

    // Without the master key a password is refused rather than stored in the clear.
    let refused = mail::set(
        database,
        by,
        scope,
        None,
        &loopback_mail(sink.port(), Some(("pbx-user", secret))),
    )
    .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");

    let stored = mail::set(
        database,
        by,
        scope,
        Some(&key),
        &loopback_mail(sink.port(), Some(("pbx-user", secret))),
    )
    .await
    .expect("stored");
    assert!(stored.has_password);
    let json = serde_json::to_string(&stored).expect("json");
    assert!(!json.contains(secret), "{json}");
    assert!(!format!("{stored:?}").contains(secret));
    let sealed = stored_mail_password(&test, Some(&tenant))
        .await
        .expect("sealed");
    assert!(
        !sealed
            .windows(secret.len())
            .any(|window| window == secret.as_bytes())
    );

    // It opens only to go to the server, where the sink reads it out of AUTH PLAIN.
    let transport = mail::resolve(database, Some(&key), Some(&tenant))
        .await
        .expect("resolved");
    assert!(!format!("{transport:?}").contains(secret));
    mail::send(
        &transport,
        &mail::test_message(
            "someone@example.com",
            &transport,
            branding::DEFAULT_PRODUCT_NAME,
        ),
    )
    .await
    .expect("sent");
    assert_eq!(
        sink.deliveries()[0].authenticated,
        Some(("pbx-user".to_owned(), secret.to_owned()))
    );
    // Under another key it does not open at all.
    assert!(matches!(
        mail::resolve(database, Some(&MasterKey::new([0x3d; 32])), Some(&tenant)).await,
        Err(mail::MailError::Store(Error::Corrupt { .. }))
    ));

    // A change without a password keeps it; clearing the user name clears the password with it; a user
    // name without any password is refused.
    let mut unchanged = loopback_mail(sink.port(), Some(("pbx-user", secret)));
    unchanged.password = None;
    unchanged.from_name = Some("Renamed".to_owned());
    assert!(
        mail::set(database, by, scope, Some(&key), &unchanged)
            .await
            .expect("kept")
            .has_password
    );
    assert_eq!(
        stored_mail_password(&test, Some(&tenant)).await.as_deref(),
        Some(&sealed[..])
    );
    let signed_out = mail::set(
        database,
        by,
        scope,
        Some(&key),
        &loopback_mail(sink.port(), None),
    )
    .await
    .expect("no sign-in");
    assert!(!signed_out.has_password);
    assert_eq!(signed_out.username, None);
    assert_eq!(stored_mail_password(&test, Some(&tenant)).await, None);
    let mut orphaned = loopback_mail(sink.port(), Some(("pbx-user", secret)));
    orphaned.password = None;
    assert!(matches!(
        mail::set(database, by, scope, Some(&key), &orphaned).await,
        Err(Error::Invalid(_))
    ));

    // Nothing in the audit log carries it.
    assert!(none_is_logged(&test, &[secret]).await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_mail_table_refuses_what_the_code_refuses() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let key = MasterKey::new([0x3c; 32]);
    let connection = database.get().await.expect("connection");
    let insert =
        async |host: &str, security: &str, username: Option<&str>, password: Option<&[u8]>| {
            connection
                .execute(
                    "INSERT INTO mail_transports
                     (host, port, security, username, password, from_address)
                 VALUES ($1, 25, $2, $3, $4, 'pbx@example.com')",
                    &[&host, &security, &username, &password],
                )
                .await
        };
    let clear = async || {
        connection
            .execute("DELETE FROM mail_transports", &[])
            .await
            .expect("cleared");
    };

    // The code refuses a connection without protection to anything but loopback...
    let mut exposed = loopback_mail(25, None);
    exposed.host = "192.0.2.10".to_owned();
    assert!(matches!(
        mail::set(
            database,
            Actor::User(&administrator),
            mail::Scope::Organisation(&tenant),
            Some(&key),
            &exposed
        )
        .await,
        Err(Error::Invalid(_))
    ));
    // ...and so does the column, for a row written by anything else, beside the same row to loopback and
    // the same address protected.
    assert!(insert("192.0.2.10", "plain", None, None).await.is_err());
    assert!(
        insert("smtp.example.com", "plain", None, None)
            .await
            .is_err()
    );
    assert!(insert("127.0.0.1", "plain", None, None).await.is_ok());
    clear().await;
    assert!(insert("192.0.2.10", "starttls", None, None).await.is_ok());
    clear().await;

    // A user name and a password come together or not at all.
    assert!(
        insert("smtp.example.com", "tls", Some("pbx"), None)
            .await
            .is_err()
    );
    assert!(
        insert("smtp.example.com", "tls", None, Some(b"sealed"))
            .await
            .is_err()
    );
    assert!(
        insert("smtp.example.com", "tls", Some("pbx"), Some(b"sealed"))
            .await
            .is_ok()
    );

    // One instance default, and one server per organisation.
    assert!(insert("smtp.example.com", "tls", None, None).await.is_err());
    let per_organisation = "INSERT INTO mail_transports (tenant_id, host, port, security, from_address)
                            VALUES ($1::text::uuid, 'smtp.example.com', 587, 'starttls', 'pbx@example.com')";
    assert!(
        connection
            .execute(per_organisation, &[&tenant.as_str()])
            .await
            .is_ok()
    );
    assert!(
        connection
            .execute(per_organisation, &[&tenant.as_str()])
            .await
            .is_err()
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_cannot_change_an_organisations_mail_server_while_it_holds_a_password() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x3c; 32]);
    let scope = mail::Scope::Organisation(&tenant);
    mail::set(
        database,
        Actor::User(&administrator),
        scope,
        Some(&key),
        &submission_mail("mail.office.example.com", "office@office.example.com"),
    )
    .await
    .expect("stored with a password");

    // Moved without touching the password, which would keep it and send it to the new host.
    let mut moved = submission_mail("smtp.operator.example.net", "office@office.example.com");
    moved.password = None;
    assert!(matches!(
        mail::set(
            database,
            Actor::Operator(&operator),
            scope,
            Some(&key),
            &moved
        )
        .await,
        Err(Error::HoldsASecret(_))
    ));
    let unchanged = mail::get(database, scope)
        .await
        .expect("read")
        .expect("a server");
    assert_eq!(unchanged.host, "mail.office.example.com");
    // The organisation's own administrator makes the very same change.
    assert_eq!(
        mail::set(
            database,
            Actor::User(&administrator),
            scope,
            Some(&key),
            &moved
        )
        .await
        .expect("moved by the organisation")
        .host,
        "smtp.operator.example.net"
    );

    // With no password stored there is nothing to send anywhere, and it is the operator's to change too.
    let mut signed_out = submission_mail("mail.office.example.com", "office@office.example.com");
    signed_out.username = None;
    signed_out.password = None;
    mail::set(
        database,
        Actor::User(&administrator),
        scope,
        Some(&key),
        &signed_out,
    )
    .await
    .expect("no password");
    let mut fixed = signed_out.clone();
    fixed.port = 465;
    fixed.security = mail::Security::Tls;
    assert_eq!(
        mail::set(
            database,
            Actor::Operator(&operator),
            scope,
            Some(&key),
            &fixed
        )
        .await
        .expect("changed by the operator")
        .port,
        465
    );

    // The instance default is the operator's own, password and all.
    mail::set(
        database,
        Actor::Operator(&operator),
        mail::Scope::Instance,
        Some(&key),
        &submission_mail("smtp.example.com", "pbx@example.com"),
    )
    .await
    .expect("instance default");
    let mut moved_default = submission_mail("smtp2.example.com", "pbx@example.com");
    moved_default.password = None;
    mail::set(
        database,
        Actor::Operator(&operator),
        mail::Scope::Instance,
        Some(&key),
        &moved_default,
    )
    .await
    .expect("the operator moves their own default");
    test.finish().await.expect("cleanup");
}

/// Hold `number` for `holder`.
async fn hold(
    test: &TestDatabase,
    tenant: &TenantId,
    by: &sessions::SessionUser,
    number: &str,
    holder: &UserId,
) {
    extensions::set_holder(
        &test.database,
        Actor::User(by),
        tenant,
        &ExtensionId::from(number),
        Some(holder),
    )
    .await
    .expect("hold");
}

/// A finished call of `tenant` with `sip_call_id`, placed by `caller_extension` if any, that rang `legs`
/// (each an extension and whether it answered) and ended with `outcome`. Recorded, with a transcript.
async fn transcribed_call(
    test: &TestDatabase,
    tenant: &TenantId,
    sip_call_id: &str,
    caller_extension: Option<&str>,
    legs: &[(&str, bool)],
    outcome: Outcome,
) -> String {
    let started: jiff::Timestamp = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(5);
    let ended = started + jiff::SignedDuration::from_secs(30);
    let record = CallRecord {
        tenant: tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: caller_extension.map(ExtensionId::from),
        flow_id: None,
        flow_version: 0,
        started_at: started,
        ended_at: ended,
        final_code: Some(200),
        outcome,
        trace: Vec::new(),
        legs: legs
            .iter()
            .map(|(number, answered)| calls::LegRecord {
                leg_id: format!("leg-{sip_call_id}-{number}"),
                sip_call_id: format!("b2b-{sip_call_id}-{number}"),
                target: format!("sip:{number}@192.0.2.10:5060"),
                aor: Some(format!("sip:{number}@office.test")),
                extension_number: Some((*number).to_owned()),
                started_at: started,
                ended: Some(calls::LegEnd {
                    outcome: if *answered {
                        calls::LegOutcome::Answered
                    } else {
                        calls::LegOutcome::Cancelled
                    },
                    code: Some(if *answered { 200 } else { 487 }),
                    reason: None,
                    at: ended,
                }),
            })
            .collect(),
    };
    calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &record,
    )
    .await
    .expect("record");
    transcripts::store(
        &test.database,
        tenant,
        sip_call_id,
        Transcript {
            segments: vec![Segment {
                speaker: Speaker::Caller,
                start_ms: 0,
                end_ms: 1_000,
                text: "Hello?".to_owned(),
            }],
            language: Some("en".to_owned()),
            summary: None,
            truncated: false,
        },
    )
    .await
    .expect("transcript")
    .call_id
}

/// The ids of the mailboxes `viewer` may see.
async fn listed_mailboxes(test: &TestDatabase, viewer: &Viewer) -> Vec<MailboxId> {
    mailboxes::list(&test.database, viewer)
        .await
        .expect("mailboxes")
        .into_iter()
        .map(|mailbox| mailbox.id)
        .collect()
}

/// What `viewer` sees of the organisation's recent calls: each call's Call-ID, and whether it was missed.
async fn seen_calls(test: &TestDatabase, viewer: &Viewer) -> Vec<(String, Option<bool>)> {
    let mut seen: Vec<(String, Option<bool>)> = calls::list(
        &test.database,
        viewer,
        jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1),
        100,
    )
    .await
    .expect("calls")
    .into_iter()
    .map(|call| (call.sip_call_id, call.missed))
    .collect();
    seen.sort();
    seen
}

/// Whether `viewer` may read the transcript of `call_id`: Ok, or not found.
async fn reads_transcript(test: &TestDatabase, viewer: &Viewer, call_id: &str) -> bool {
    match transcripts::get(&test.database, viewer, call_id).await {
        Ok(_) => true,
        Err(Error::NotFound(_)) => false,
        Err(error) => panic!("reading a transcript failed: {error}"),
    }
}

#[tokio::test]
async fn a_member_sees_the_calls_that_rang_them_and_reads_only_the_conversations_that_were_theirs()
{
    let (test, tenant, _user) = set_up().await;
    let alex = the_administrator(&test, &tenant).await;
    let sam = joined(
        &test,
        &tenant,
        &alex,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    let kim = joined(
        &test,
        &tenant,
        &alex,
        "kim@example.com",
        users::Role::Member,
    )
    .await;
    let lee = joined(
        &test,
        &tenant,
        &alex,
        "lee@example.com",
        users::Role::Member,
    )
    .await;
    hold(&test, &tenant, &alex, "201", &sam.user_id).await;
    hold(&test, &tenant, &alex, "202", &kim.user_id).await;
    hold(&test, &tenant, &alex, "203", &lee.user_id).await;

    // Sam's phone placed one call out; a carrier's call rang Sam and Kim, and Kim answered it.
    let placed = transcribed_call(
        &test,
        &tenant,
        "placed@example.invalid",
        Some("201"),
        &[],
        Outcome::DialledOut {
            number: "+15550199".to_owned(),
        },
    )
    .await;
    let group = transcribed_call(
        &test,
        &tenant,
        "group@example.invalid",
        None,
        &[("201", false), ("202", true)],
        // Recorded against the first phone rung, as a ring the control plane did not name the winner of
        // is: which is Sam's, and must not hand Sam Kim's conversation.
        Outcome::Answered {
            by: ExtensionId::from("201"),
        },
    )
    .await;
    let (sams, kims, lees) = (
        Viewer::for_user(&sam),
        Viewer::for_user(&kim),
        Viewer::for_user(&lee),
    );
    let administrator = Viewer::for_user(&alex);

    // Sam sees both: the one placed, and the one that rang and was missed.
    assert_eq!(
        seen_calls(&test, &sams).await,
        vec![
            ("group@example.invalid".to_owned(), Some(true)),
            ("placed@example.invalid".to_owned(), Some(false)),
        ]
    );
    // Kim sees the call Kim answered, not missed; Lee, beside them, sees neither.
    assert_eq!(
        seen_calls(&test, &kims).await,
        vec![("group@example.invalid".to_owned(), Some(false))]
    );
    assert!(seen_calls(&test, &lees).await.is_empty());
    // The administrator sees both, missed by nobody in particular.
    assert_eq!(
        seen_calls(&test, &administrator).await,
        vec![
            ("group@example.invalid".to_owned(), None),
            ("placed@example.invalid".to_owned(), None),
        ]
    );
    // The same by Call-ID, which is the other way the call log reads a call.
    assert_eq!(
        calls::by_sip_call_id(&test.database, &sams, "group@example.invalid")
            .await
            .expect("by call id")
            .len(),
        1
    );
    assert!(
        calls::by_sip_call_id(&test.database, &lees, "group@example.invalid")
            .await
            .expect("by call id")
            .is_empty()
    );

    // The call keeps who placed it.
    let sams_calls = calls::list(
        &test.database,
        &sams,
        jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1),
        100,
    )
    .await
    .expect("calls");
    let placed_record = sams_calls
        .iter()
        .find(|call| call.sip_call_id == "placed@example.invalid")
        .expect("the placed call");
    assert_eq!(placed_record.caller_extension.as_deref(), Some("201"));
    // A member is given only the legs that rang their own phones: where Kim's phone is, is not Sam's.
    let group_record = sams_calls
        .iter()
        .find(|call| call.sip_call_id == "group@example.invalid")
        .expect("the group call");
    assert_eq!(group_record.caller_extension, None);
    let legs: Vec<Option<&str>> = group_record
        .legs
        .iter()
        .map(|leg| leg.extension_number.as_deref())
        .collect();
    assert_eq!(legs, vec![Some("201")]);
    let everything = calls::by_sip_call_id(&test.database, &administrator, "group@example.invalid")
        .await
        .expect("by call id");
    assert_eq!(everything[0].legs.len(), 2);

    // What was said: the placed call is Sam's, the answered one Kim's. Sam only rang in the group, so its
    // transcript is not found for Sam, while it is for Kim and for the administrator.
    assert!(reads_transcript(&test, &sams, &placed).await);
    assert!(!reads_transcript(&test, &sams, &group).await);
    assert!(reads_transcript(&test, &kims, &group).await);
    assert!(reads_transcript(&test, &administrator, &group).await);
    assert!(reads_transcript(&test, &administrator, &placed).await);
    assert!(!reads_transcript(&test, &kims, &placed).await);
    assert!(!reads_transcript(&test, &lees, &placed).await);
    assert!(!reads_transcript(&test, &lees, &group).await);

    // Whose an extension is, is who holds it now: 201 given to Lee moves Sam's calls with it.
    hold(&test, &tenant, &alex, "201", &lee.user_id).await;
    assert!(seen_calls(&test, &sams).await.is_empty());
    assert_eq!(seen_calls(&test, &lees).await.len(), 2);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_that_ended_in_a_mailbox_is_seen_and_heard_by_whoever_may_read_that_mailbox() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    let sam = joined(
        &test,
        &tenant,
        &alex,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    let lee = joined(
        &test,
        &tenant,
        &alex,
        "lee@example.com",
        users::Role::Member,
    )
    .await;
    let shared = mailboxes::create(
        database,
        Actor::User(&alex),
        &tenant,
        &MailboxSettings {
            name: "Sales".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("shared mailbox");
    let call = transcribed_call(
        &test,
        &tenant,
        "sales@example.invalid",
        None,
        &[],
        Outcome::VoicemailLeft {
            mailbox: shared.id.clone(),
            duration_ms: 4_000,
        },
    )
    .await;
    let (sams, lees) = (Viewer::for_user(&sam), Viewer::for_user(&lee));

    // Nobody but the administrator has the mailbox yet, so the call is nobody's.
    assert!(seen_calls(&test, &sams).await.is_empty());
    assert!(!reads_transcript(&test, &sams, &call).await);
    // Given it, Sam sees the call and what was said, not as missed; Lee, beside Sam, does not.
    mailboxes::set_members(
        database,
        Actor::User(&alex),
        &tenant,
        &shared.id,
        std::slice::from_ref(&sam.user_id),
    )
    .await
    .expect("members");
    assert_eq!(
        seen_calls(&test, &sams).await,
        vec![("sales@example.invalid".to_owned(), Some(false))]
    );
    assert!(reads_transcript(&test, &sams, &call).await);
    assert!(seen_calls(&test, &lees).await.is_empty());
    assert!(!reads_transcript(&test, &lees, &call).await);
    // Taken back, it is gone again.
    mailboxes::set_members(database, Actor::User(&alex), &tenant, &shared.id, &[])
        .await
        .expect("members");
    assert!(seen_calls(&test, &sams).await.is_empty());
    assert!(!reads_transcript(&test, &sams, &call).await);

    // A caller who reached Lee's own mailbox and left nothing is Lee's call too.
    hold(&test, &tenant, &alex, "203", &lee.user_id).await;
    let own = personal_mailbox(&test, &tenant, "203").await;
    transcribed_call(
        &test,
        &tenant,
        "own@example.invalid",
        None,
        &[],
        Outcome::NoMessageLeft { mailbox: own },
    )
    .await;
    assert_eq!(
        seen_calls(&test, &lees).await,
        vec![("own@example.invalid".to_owned(), Some(false))]
    );
    assert!(seen_calls(&test, &sams).await.is_empty());
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_shared_mailbox_is_read_by_the_members_given_it_and_a_personal_one_takes_none() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let alex = the_administrator(&test, &tenant).await;
    let by = Actor::User(&alex);
    let sam = joined(
        &test,
        &tenant,
        &alex,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    let lee = joined(
        &test,
        &tenant,
        &alex,
        "lee@example.com",
        users::Role::Member,
    )
    .await;
    let shared = mailboxes::create(
        database,
        by,
        &tenant,
        &MailboxSettings {
            name: "Sales".to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: EmailDelivery::Off,
        },
    )
    .await
    .expect("shared mailbox");
    voicemail::save(
        database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &shared.id,
            key: "sales",
            sip_call_id: "message@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(1_000),
    )
    .await
    .expect("a message");
    let (sams, lees) = (Viewer::for_user(&sam), Viewer::for_user(&lee));
    let given = mailboxes::set_members(
        database,
        by,
        &tenant,
        &shared.id,
        &[sam.user_id.clone(), sam.user_id.clone()],
    )
    .await
    .expect("members");
    assert_eq!(
        given.members,
        vec![sam.user_id.clone()],
        "one row per member"
    );
    // Sam lists it and reads it; Lee, on the same mailbox, does not.
    assert_eq!(
        listed_mailboxes(&test, &sams).await,
        vec![shared.id.clone()]
    );
    let message = voicemail::list(database, &sams, &shared.id)
        .await
        .expect("Sam reads it")[0]
        .id
        .clone();
    assert!(
        !voicemail::audio(database, None, &sams, &shared.id, &message)
            .await
            .expect("Sam hears it")
            .is_empty()
    );
    assert!(listed_mailboxes(&test, &lees).await.is_empty());
    assert!(matches!(
        voicemail::list(database, &lees, &shared.id).await,
        Err(Error::NotFound(_))
    ));
    // The administrator reads it either way, and sees who has it.
    let everything = mailboxes::list(database, &Viewer::for_user(&alex))
        .await
        .expect("mailboxes");
    let seen = everything
        .iter()
        .find(|mailbox| mailbox.id == shared.id)
        .expect("the shared mailbox");
    assert_eq!(seen.members, vec![sam.user_id.clone()]);

    // Taken back from Sam, it is Sam's no more.
    mailboxes::set_members(database, by, &tenant, &shared.id, &[])
        .await
        .expect("members");
    assert!(listed_mailboxes(&test, &sams).await.is_empty());
    assert!(matches!(
        voicemail::list(database, &sams, &shared.id).await,
        Err(Error::NotFound(_))
    ));

    // A personal mailbox is its holder's and takes no members.
    let own = personal_mailbox(&test, &tenant, "201").await;
    assert!(matches!(
        mailboxes::set_members(
            database,
            by,
            &tenant,
            &own,
            std::slice::from_ref(&lee.user_id)
        )
        .await,
        Err(Error::Invalid(_))
    ));
    // Not even a row put there some other way grants anything: the read ignores it.
    test.database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO mailbox_members (tenant_id, mailbox_id, user_id)
             VALUES ($1::text::uuid, $2::text::uuid, $3::text::uuid)",
            &[&tenant.as_str(), &own.as_str(), &lee.user_id.as_str()],
        )
        .await
        .expect("a stray row");
    assert!(listed_mailboxes(&test, &lees).await.is_empty());
    assert!(matches!(
        voicemail::list(database, &lees, &own).await,
        Err(Error::NotFound(_))
    ));
    // Beside that refusal, the holder of 201 reads it: the path is reachable for someone entitled to it.
    hold(&test, &tenant, &alex, "201", &lee.user_id).await;
    assert_eq!(listed_mailboxes(&test, &lees).await, vec![own.clone()]);

    // An id that names no user of this organisation is refused, as is one that is no id at all.
    for stranger in [
        UserId::new("00000000-0000-4000-8000-000000000000"),
        UserId::new("not-a-user"),
    ] {
        assert!(matches!(
            mailboxes::set_members(database, by, &tenant, &shared.id, &[stranger]).await,
            Err(Error::Invalid(_))
        ));
    }
    // Removing a user takes their memberships with them.
    mailboxes::set_members(
        database,
        by,
        &tenant,
        &shared.id,
        std::slice::from_ref(&sam.user_id),
    )
    .await
    .expect("members");
    users::remove(database, &alex, &tenant, &sam.user_id)
        .await
        .expect("remove");
    let everything = mailboxes::list(database, &Viewer::for_user(&alex))
        .await
        .expect("mailboxes");
    assert!(
        everything
            .iter()
            .find(|mailbox| mailbox.id == shared.id)
            .expect("the shared mailbox")
            .members
            .is_empty()
    );
    test.finish().await.expect("cleanup");
}
/// The master key the voicemail email tests seal a mail server's password under.
const VOICEMAIL_MAIL_KEY: [u8; 32] = [0x4e; 32];

/// Retries at once and gives up after three attempts, so a test sees every attempt in one pass.
fn retry_at_once() -> voicemail_email::Policy {
    voicemail_email::Policy {
        first_retry: std::time::Duration::ZERO,
        longest_wait: std::time::Duration::ZERO,
        most_attempts: 3,
        ..voicemail_email::Policy::default()
    }
}

/// The outbox worker, as the process builds it, with links on the operator address `https://pbx.test`.
fn outbox_worker(test: &TestDatabase, policy: voicemail_email::Policy) -> voicemail_email::Outbox {
    voicemail_email::Outbox::new(
        test.database.clone(),
        Some(std::sync::Arc::new(MasterKey::new(VOICEMAIL_MAIL_KEY))),
        PublicAddress::parse("https://pbx.test").unwrap(),
        policy,
    )
}

/// Make the test sink on `port` the instance's default mail server.
async fn instance_mail_through(test: &TestDatabase, port: u16) {
    let operator = the_operator(test).await;
    mail::set(
        &test.database,
        Actor::Operator(&operator),
        mail::Scope::Instance,
        Some(&MasterKey::new(VOICEMAIL_MAIL_KEY)),
        &loopback_mail(port, None),
    )
    .await
    .expect("instance mail server");
}

/// Say whether `mailbox` emails a new message, keeping everything else about it.
async fn email_new_messages(
    test: &TestDatabase,
    tenant: &TenantId,
    mailbox: &MailboxId,
    delivery: EmailDelivery,
) {
    let administrator = the_administrator(test, tenant).await;
    let current = mailboxes::list(&test.database, &everything(tenant))
        .await
        .expect("mailboxes")
        .into_iter()
        .find(|found| &found.id == mailbox)
        .expect("the mailbox");
    let saved = mailboxes::update(
        &test.database,
        Actor::User(&administrator),
        tenant,
        mailbox,
        &MailboxSettings {
            name: current.name,
            greeting: current.greeting,
            max_message_secs: current.max_message_secs,
            email_delivery: delivery,
        },
    )
    .await
    .expect("email setting");
    assert_eq!(saved.email_delivery, delivery);
}

/// Leave a one-second message from Robin Hale in `mailbox`, stored under `key`.
async fn leave_message(test: &TestDatabase, tenant: &TenantId, mailbox: &MailboxId, key: &str) {
    voicemail::save(
        &test.database,
        None,
        &voicemail::Recording {
            tenant,
            mailbox,
            key,
            sip_call_id: "message@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: Some("Robin Hale"),
        },
        &wav(1_000),
    )
    .await
    .expect("a message");
}

/// The audio stored for the message saved under `key`.
async fn stored_message_audio(test: &TestDatabase, key: &str) -> Vec<u8> {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT audio FROM voicemail_messages WHERE recording_key = $1",
            &[&key],
        )
        .await
        .expect("the message")
        .get(0)
}

/// `number` given to a new member `email`, who is returned.
async fn held_by_member(
    test: &TestDatabase,
    tenant: &TenantId,
    number: &str,
    email: &str,
) -> sessions::SessionUser {
    let administrator = the_administrator(test, tenant).await;
    let member = joined(test, tenant, &administrator, email, users::Role::Member).await;
    extensions::set_holder(
        &test.database,
        Actor::User(&administrator),
        tenant,
        &ExtensionId::from(number),
        Some(&member.user_id),
    )
    .await
    .expect("hold");
    member
}

/// The messages the sink took for `address`.
fn mail_for(sink: &SmtpSink, address: &str) -> Vec<smtp_sink::Delivery> {
    sink.deliveries()
        .into_iter()
        .filter(|delivery| delivery.recipients == vec![address.to_owned()])
        .collect()
}

/// A shared mailbox named `name` that emails new messages as `delivery`, read by `members`.
async fn shared_mailbox(
    test: &TestDatabase,
    tenant: &TenantId,
    name: &str,
    delivery: EmailDelivery,
    members: &[UserId],
) -> MailboxId {
    let administrator = the_administrator(test, tenant).await;
    let by = Actor::User(&administrator);
    let created = mailboxes::create(
        &test.database,
        by,
        tenant,
        &MailboxSettings {
            name: name.to_owned(),
            greeting: None,
            max_message_secs: None,
            email_delivery: delivery,
        },
    )
    .await
    .expect("shared mailbox");
    assert_eq!(created.email_delivery, delivery);
    mailboxes::set_members(&test.database, by, tenant, &created.id, members)
        .await
        .expect("members");
    created.id
}

#[tokio::test]
async fn a_new_message_is_emailed_to_the_holder_with_the_recording_announced_or_not_at_all() {
    let (test, tenant, _) = set_up().await;
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&test, sink.port()).await;
    held_by_member(&test, &tenant, "201", "sam@example.com").await;
    held_by_member(&test, &tenant, "202", "kim@example.com").await;
    held_by_member(&test, &tenant, "203", "lee@example.com").await;
    let attach = personal_mailbox(&test, &tenant, "201").await;
    let notify = personal_mailbox(&test, &tenant, "202").await;
    let off = personal_mailbox(&test, &tenant, "203").await;
    email_new_messages(&test, &tenant, &attach, EmailDelivery::Attach).await;
    email_new_messages(&test, &tenant, &notify, EmailDelivery::Notify).await;
    assert_eq!(
        mailboxes::list(&test.database, &everything(&tenant))
            .await
            .expect("mailboxes")
            .into_iter()
            .find(|mailbox| mailbox.id == off)
            .expect("203's")
            .email_delivery,
        EmailDelivery::Off
    );
    leave_message(&test, &tenant, &attach, "for-201").await;
    leave_message(&test, &tenant, &notify, "for-202").await;
    leave_message(&test, &tenant, &off, "for-203").await;
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 2);
    assert!(sink.sessions().is_empty());

    let pass = outbox_worker(&test, retry_at_once())
        .deliver_due()
        .await
        .expect("a pass");
    assert_eq!(pass.sent, 2, "{pass:?}");
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 0);
    assert_eq!(sink.deliveries().len(), 2);

    let to_sam = mail_for(&sink, "sam@example.com");
    assert_eq!(to_sam.len(), 1);
    let data = &to_sam[0].data;
    assert_eq!(
        smtp_sink::header(data, "Subject").as_deref(),
        Some("New voicemail from Robin Hale (+15550142) (0:01)")
    );
    let parts = smtp_sink::parts(data).expect("decodable");
    assert_eq!(parts.len(), 2, "{}", String::from_utf8_lossy(data));
    let text = String::from_utf8_lossy(&parts[0].body).into_owned();
    assert!(text.contains("Alex Morgan (201)"), "{text}");
    assert!(text.contains("(Europe/Amsterdam)"), "{text}");
    assert!(text.contains("Length: 0:01"), "{text}");
    assert!(text.contains("https://office.test/voicemail"), "{text}");
    assert_eq!(
        parts[1].header("Content-Type").as_deref(),
        Some("audio/wav")
    );
    assert_eq!(parts[1].body, stored_message_audio(&test, "for-201").await);
    assert!(wav::normalise(&parts[1].body).is_ok());

    let to_kim = mail_for(&sink, "kim@example.com");
    assert_eq!(to_kim.len(), 1);
    let parts = smtp_sink::parts(&to_kim[0].data).expect("decodable");
    assert_eq!(parts.len(), 1);
    let text = String::from_utf8_lossy(&parts[0].body).into_owned();
    assert!(text.contains("https://office.test/voicemail"), "{text}");
    assert!(!text.contains("attached"), "{text}");

    assert!(mail_for(&sink, "lee@example.com").is_empty());
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_shared_mailbox_emails_each_member_once_and_nobody_else() {
    let (test, tenant, _) = set_up().await;
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&test, sink.port()).await;
    let administrator = the_administrator(&test, &tenant).await;
    let sam = joined(
        &test,
        &tenant,
        &administrator,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    let kim = joined(
        &test,
        &tenant,
        &administrator,
        "kim@example.com",
        users::Role::Member,
    )
    .await;
    joined(
        &test,
        &tenant,
        &administrator,
        "lee@example.com",
        users::Role::Member,
    )
    .await;
    let sales = shared_mailbox(
        &test,
        &tenant,
        "Sales",
        EmailDelivery::Notify,
        &[
            sam.user_id.clone(),
            kim.user_id.clone(),
            sam.user_id.clone(),
        ],
    )
    .await;
    leave_message(&test, &tenant, &sales, "for-sales").await;
    let pass = outbox_worker(&test, retry_at_once())
        .deliver_due()
        .await
        .expect("a pass");
    assert_eq!(pass.sent, 2, "{pass:?}");
    let mut recipients: Vec<String> = sink
        .deliveries()
        .into_iter()
        .flat_map(|delivery| delivery.recipients)
        .collect();
    recipients.sort();
    assert_eq!(recipients, vec!["kim@example.com", "sam@example.com"]);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_mailbox_nobody_holds_emails_nobody_and_settles_without_an_error() {
    let (test, tenant, _) = set_up().await;
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&test, sink.port()).await;
    let mailbox = personal_mailbox(&test, &tenant, "204").await;
    email_new_messages(&test, &tenant, &mailbox, EmailDelivery::Attach).await;
    leave_message(&test, &tenant, &mailbox, "held-by-nobody").await;
    let worker = outbox_worker(&test, retry_at_once());
    let pass = worker.deliver_due().await.expect("no error");
    assert_eq!(pass.taken_up, 1);
    assert_eq!(pass.sent, 0);
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 0);
    assert!(sink.sessions().is_empty());

    held_by_member(&test, &tenant, "204", "sam@example.com").await;
    leave_message(&test, &tenant, &mailbox, "held-by-sam").await;
    assert_eq!(worker.deliver_due().await.expect("a pass").sent, 1);
    assert_eq!(mail_for(&sink, "sam@example.com").len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn with_no_mail_server_a_message_is_settled_once_rather_than_retried() {
    let (test, tenant, _) = set_up().await;
    held_by_member(&test, &tenant, "201", "sam@example.com").await;
    let mailbox = personal_mailbox(&test, &tenant, "201").await;
    email_new_messages(&test, &tenant, &mailbox, EmailDelivery::Notify).await;
    leave_message(&test, &tenant, &mailbox, "no-server").await;
    let worker = outbox_worker(&test, retry_at_once());
    let pass = worker.deliver_due().await.expect("no error");
    assert_eq!(pass.taken_up, 1, "{pass:?}");
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 0);

    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&test, sink.port()).await;
    leave_message(&test, &tenant, &mailbox, "with-server").await;
    assert_eq!(worker.deliver_due().await.expect("a pass").sent, 1);
    assert_eq!(mail_for(&sink, "sam@example.com").len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_server_that_refuses_for_a_while_is_retried_and_one_that_keeps_refusing_is_given_up() {
    let (test, tenant, _) = set_up().await;
    let administrator = the_administrator(&test, &tenant).await;
    let sam = joined(
        &test,
        &tenant,
        &administrator,
        "sam@example.com",
        users::Role::Member,
    )
    .await;
    let kim = joined(
        &test,
        &tenant,
        &administrator,
        "kim@example.com",
        users::Role::Member,
    )
    .await;
    let sales = shared_mailbox(
        &test,
        &tenant,
        "Sales",
        EmailDelivery::Attach,
        &[sam.user_id.clone(), kim.user_id.clone()],
    )
    .await;

    let briefly = SmtpSink::start(SinkBehaviour {
        temporarily_refuse: 1,
        ..SinkBehaviour::default()
    })
    .await;
    instance_mail_through(&test, briefly.port()).await;
    leave_message(&test, &tenant, &sales, "refused-once").await;
    let pass = outbox_worker(&test, retry_at_once())
        .deliver_due()
        .await
        .expect("a pass");
    assert_eq!(pass.taken_up, 2, "{pass:?}");
    assert_eq!(pass.sent, 2, "{pass:?}");
    assert_eq!(mail_for(&briefly, "kim@example.com").len(), 1);
    assert_eq!(mail_for(&briefly, "sam@example.com").len(), 1);
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 0);

    let always = SmtpSink::start(SinkBehaviour {
        temporarily_refuse: usize::MAX,
        ..SinkBehaviour::default()
    })
    .await;
    instance_mail_through(&test, always.port()).await;
    leave_message(&test, &tenant, &sales, "always-refused").await;
    let pass = outbox_worker(&test, retry_at_once())
        .deliver_due()
        .await
        .expect("a pass");
    assert_eq!(pass.taken_up, 3, "{pass:?}");
    assert_eq!(pass.sent, 0);
    assert!(always.deliveries().is_empty());
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 0);
    assert_eq!(
        voicemail::list(&test.database, &everything(&tenant), &sales)
            .await
            .expect("inbox")
            .len(),
        2
    );

    leave_message(&test, &tenant, &sales, "waits").await;
    let pass = outbox_worker(&test, voicemail_email::Policy::default())
        .deliver_due()
        .await
        .expect("a pass");
    assert_eq!(pass.taken_up, 1, "{pass:?}");
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn saving_a_message_does_not_wait_on_a_mail_server_that_has_stopped_answering() {
    let (test, tenant, _) = set_up().await;
    let stalled = SmtpSink::start(SinkBehaviour {
        silent: true,
        ..SinkBehaviour::default()
    })
    .await;
    instance_mail_through(&test, stalled.port()).await;
    held_by_member(&test, &tenant, "201", "sam@example.com").await;
    let mailbox = personal_mailbox(&test, &tenant, "201").await;
    email_new_messages(&test, &tenant, &mailbox, EmailDelivery::Attach).await;
    let bound = std::time::Duration::from_secs(3);
    tokio::time::timeout(bound, leave_message(&test, &tenant, &mailbox, "first"))
        .await
        .expect("saved without waiting on the mail server");

    let worker = outbox_worker(&test, retry_at_once());
    let stuck = tokio::spawn(async move { worker.deliver_due().await });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(stalled.sessions().len(), 1, "the worker reached the server");
    assert!(!stuck.is_finished(), "the worker is still waiting on it");
    tokio::time::timeout(bound, leave_message(&test, &tenant, &mailbox, "second"))
        .await
        .expect("saved while the worker waits on the mail server");
    stuck.abort();
    assert_eq!(
        voicemail::list(&test.database, &everything(&tenant), &mailbox)
            .await
            .expect("inbox")
            .len(),
        2
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_recording_too_large_to_attach_is_announced_without_it() {
    let (test, tenant, _) = set_up().await;
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&test, sink.port()).await;
    held_by_member(&test, &tenant, "201", "sam@example.com").await;
    let mailbox = personal_mailbox(&test, &tenant, "201").await;
    email_new_messages(&test, &tenant, &mailbox, EmailDelivery::Attach).await;
    leave_message(&test, &tenant, &mailbox, "large").await;
    let size = stored_message_audio(&test, "large").await.len();
    let pass = outbox_worker(
        &test,
        voicemail_email::Policy {
            attachment_limit: size - 1,
            ..retry_at_once()
        },
    )
    .deliver_due()
    .await
    .expect("a pass");
    assert_eq!(pass.sent, 1);
    let delivered = mail_for(&sink, "sam@example.com");
    let parts = smtp_sink::parts(&delivered[0].data).expect("decodable");
    assert_eq!(parts.len(), 1);
    let text = String::from_utf8_lossy(&parts[0].body).into_owned();
    assert!(text.contains("too large to attach"), "{text}");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_voicemail_email_outbox_drains_to_empty_after_every_round_of_messages() {
    let (test, tenant, _) = set_up().await;
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&test, sink.port()).await;
    held_by_member(&test, &tenant, "201", "sam@example.com").await;
    let held = personal_mailbox(&test, &tenant, "201").await;
    let unheld = personal_mailbox(&test, &tenant, "204").await;
    email_new_messages(&test, &tenant, &held, EmailDelivery::Attach).await;
    email_new_messages(&test, &tenant, &unheld, EmailDelivery::Notify).await;
    let worker = outbox_worker(&test, retry_at_once());
    assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 0);
    for round in 0..3 {
        leave_message(&test, &tenant, &held, &format!("held-{round}")).await;
        leave_message(&test, &tenant, &unheld, &format!("unheld-{round}")).await;
        assert_eq!(voicemail_email::pending(&test.database).await.unwrap(), 2);
        worker.deliver_due().await.expect("a pass");
        assert_eq!(
            voicemail_email::pending(&test.database).await.unwrap(),
            0,
            "round {round}"
        );
    }
    assert_eq!(mail_for(&sink, "sam@example.com").len(), 3);
    test.finish().await.expect("cleanup");
}

/// A transcriber this deployment runs: it names the organisation's own recogniser, holds no credential of
/// its own, and is reached at the runtime rather than at an address.
///
/// The one test that walks the whole hosted path through storage: what is stored, what is read back, how
/// it is reached, what authenticates a post for it, and what the runtime is handed to do the work with.
#[tokio::test]
async fn a_hosted_transcriber_names_a_recogniser_and_is_authenticated_by_the_runtime() {
    use siphon_pbx_core::transcribers::{self, Role, TranscriberAuthentication, TranscriberKind};
    use siphon_pbx_core::voice_bots::Reach;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, model, recogniser, _) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;
    let recogniser = AiModelId::new(&recogniser);
    let model = AiModelId::new(&model);

    let stored = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&recogniser, None),
    )
    .await
    .expect("a hosted transcriber");
    assert_eq!(stored.kind, TranscriberKind::Hosted);
    // No address of its own, and none invented for it: where the engine dials is the deployment's setting.
    assert_eq!(stored.endpoint, None);
    assert_eq!(stored.host, None);
    assert!(
        stored.protected,
        "the runtime's own address is held to the audio rule at start-up, so this cannot be otherwise"
    );
    assert!(
        !stored.has_secret,
        "a hosted transcriber has nothing of its own to prove"
    );
    // One role, the recogniser, with the provider behind it and the sentence that says what it sends.
    assert_eq!(stored.roles.len(), 1);
    assert_eq!(stored.roles[0].role, Role::SpeechToText);
    assert_eq!(stored.roles[0].name, "Own recogniser");
    assert!(!stored.roles[0].is_local);
    assert_eq!(
        stored.roles[0].provider_name.as_deref(),
        Some("Own endpoint")
    );
    assert_eq!(stored.roles[0].sends, Role::SpeechToText.sends());

    // Reached at the runtime, which is the whole of what the call's path learns about the kind.
    assert_eq!(
        transcribers::reach(database, &tenant).await.expect("read"),
        Some(Reach::HostedRuntime)
    );
    // And authenticated by the deployment's token rather than by a secret of its own. A `Secret` arm here
    // would mean a hosted transcriber could be opened by a credential somebody typed.
    match transcribers::authentication(database, Some(&key), &tenant)
        .await
        .expect("read")
    {
        Some(TranscriberAuthentication::TheRuntime) => {}
        other => panic!("expected the runtime's token to be what opens it, got {other:?}"),
    }

    // The brief the runtime is handed: the recogniser's provider, its model, its language and its key.
    let runtime = transcribers::runtime_configuration(database, Some(&key), &tenant)
        .await
        .expect("the runtime's configuration");
    let shown = serde_json::to_value(&runtime).expect("serialize");
    assert_eq!(shown["speech_to_text"]["model"], "whisper-1");
    assert_eq!(shown["speech_to_text"]["language"], "en");
    assert_eq!(shown["speech_to_text"]["api_key"], "the-organisations-key");
    // No summariser, because none was named — absent rather than null, so the runtime reads the absence
    // as "post the transcript and say the summary was not made".
    assert!(shown.get("language_model").is_none());
    // And its `Debug` says nothing of the key, which is the property `RuntimeKey` exists for.
    let printed = format!("{runtime:?}");
    assert!(
        !printed.contains("the-organisations-key"),
        "a provider key leaks into {printed}"
    );

    // Naming a language model adds the summariser and nothing else.
    let summarising = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&recogniser, Some(&model)),
    )
    .await
    .expect("a hosted transcriber that summarises");
    assert_eq!(summarising.roles.len(), 2);
    assert_eq!(summarising.roles[1].role, Role::LanguageModel);
    let runtime = transcribers::runtime_configuration(database, Some(&key), &tenant)
        .await
        .expect("the runtime's configuration");
    let shown = serde_json::to_value(&runtime).expect("serialize");
    assert_eq!(shown["language_model"]["model"], "a-small-model");

    // A recogniser the runtime loads itself reaches nothing, and says so.
    let local = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::transcribers::TranscriberSettings {
            kind: Some(TranscriberKind::Hosted),
            endpoint: None,
            secret: None,
            speech_to_text: None,
            local_speech_to_text: Some("small".to_owned()),
            language_model: None,
        },
    )
    .await
    .expect("a hosted transcriber with a local recogniser");
    assert_eq!(local.roles.len(), 1);
    assert!(local.roles[0].is_local);
    assert_eq!(local.roles[0].name, "small");
    assert_eq!(local.roles[0].endpoint_host, None);
    assert_eq!(local.roles[0].sends, Role::SpeechToText.sends_when_local());
    let runtime = transcribers::runtime_configuration(database, Some(&key), &tenant)
        .await
        .expect("the runtime's configuration");
    let shown = serde_json::to_value(&runtime).expect("serialize");
    assert_eq!(shown["speech_to_text"]["dialect"], "local");
    assert!(shown["speech_to_text"].get("api_key").is_none());
    assert!(shown["speech_to_text"].get("base_url").is_none());

    test.finish().await.expect("cleanup");
}

/// Turning an endpoint transcriber into a hosted one drops its secret, and turning it back needs a new one.
///
/// **The protection being tested is the database's**, not the Rust check: a hosted row holding a secret is
/// refused by `transcribers_a_hosted_transcriber_names_one_recogniser`, so the `set` path has to clear it
/// rather than keep it. Keeping it was the plausible reading — every save without a secret keeps the stored
/// one — and it would have been a credential nobody could see, nobody could rotate and nothing would use.
#[tokio::test]
async fn a_transcriber_turned_into_one_this_pbx_runs_loses_the_secret_it_held() {
    use siphon_pbx_core::transcribers::{self, TranscriberAuthentication};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, _, recogniser, _) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;
    let recogniser = AiModelId::new(&recogniser);

    let theirs = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &endpoint_transcriber(
            "wss://transcribe.example.com/calls",
            Some("a-transcriber-secret-value"),
        ),
    )
    .await
    .expect("a transcriber somebody else runs");
    assert!(theirs.has_secret);
    // **Defence in depth, asserted where it lives.** The route decides who is served a runtime brief by
    // which credential was presented; this is the second refusal, in the function that opens the keys, and
    // it is the one that holds if a future route ever asks for the wrong one. Without it an endpoint
    // transcriber could be handed this organisation's provider keys.
    match transcribers::runtime_configuration(database, Some(&key), &tenant).await {
        Err(Error::Conflict(message)) => assert!(
            message.contains("somebody else runs"),
            "the refusal has to say why: {message}"
        ),
        other => panic!(
            "a transcriber somebody else runs was handed this organisation's providers: {other:?}"
        ),
    }

    let ours = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&recogniser, None),
    )
    .await
    .expect("turned into one this PBX runs");
    assert!(
        !ours.has_secret,
        "the secret of the transcriber this used to be is still stored"
    );
    match transcribers::authentication(database, Some(&key), &tenant)
        .await
        .expect("read")
    {
        Some(TranscriberAuthentication::TheRuntime) => {}
        other => panic!("expected the runtime's token, got {other:?}"),
    }

    // Turned back, with no secret given: it has none, which is the honest state and is refused at post
    // time rather than here. The positive control is the save after it.
    let back = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &endpoint_transcriber("wss://transcribe.example.com/calls", None),
    )
    .await
    .expect("turned back");
    assert!(
        !back.has_secret,
        "a secret written down while nothing was using it is not a secret any more"
    );
    let with_a_new_one = transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &endpoint_transcriber(
            "wss://transcribe.example.com/calls",
            Some("a-second-transcriber-secret"),
        ),
    )
    .await
    .expect("given a new secret");
    assert!(with_a_new_one.has_secret);

    test.finish().await.expect("cleanup");
}

/// The two CHECKs migration 0047 adds, exercised as SQL rather than only through the Rust that agrees with
/// them.
///
/// **A constraint nobody exercises is a constraint that is wrong**, and the Rust check in front of these
/// would hide them completely: every refusal below is also refused by `checked`, so inserting through the
/// API would prove nothing about the column. These go in as raw rows, which is the only way anything but
/// `transcribers::set` ever writes one.
#[tokio::test]
async fn the_database_refuses_a_hosted_transcriber_with_a_secret_or_an_endpoint_one_with_no_address()
 {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, model, recogniser, _) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;
    let connection = database.get().await.expect("connection");

    let insert = async |kind: &str,
                        endpoint: Option<&str>,
                        secret: Option<&[u8]>,
                        speech_to_text: Option<&str>,
                        local: Option<&str>,
                        language_model: Option<&str>| {
        connection
            .execute(
                "INSERT INTO transcribers
                     (tenant_id, kind, endpoint, secret, speech_to_text_id,
                      local_speech_to_text, language_model_id)
                 VALUES ($1::text::uuid, $2, $3, $4::bytea, $5::text::uuid, $6, $7::text::uuid)
                 ON CONFLICT (tenant_id) DO UPDATE SET
                     kind = excluded.kind, endpoint = excluded.endpoint,
                     secret = excluded.secret,
                     speech_to_text_id = excluded.speech_to_text_id,
                     local_speech_to_text = excluded.local_speech_to_text,
                     language_model_id = excluded.language_model_id",
                &[
                    &tenant.as_str(),
                    &kind,
                    &endpoint,
                    &secret,
                    &speech_to_text,
                    &local,
                    &language_model,
                ],
            )
            .await
    };

    let recogniser = recogniser.as_str();
    let model = model.as_str();
    let sealed: &[u8] = b"sealed";

    for (what, refused) in [
        (
            "a hosted transcriber holding a secret",
            insert("hosted", None, Some(sealed), Some(recogniser), None, None).await,
        ),
        (
            "a hosted transcriber with an address of its own",
            insert(
                "hosted",
                Some("wss://transcribe.example.com/calls"),
                None,
                Some(recogniser),
                None,
                None,
            )
            .await,
        ),
        (
            "a hosted transcriber with two recognisers",
            insert("hosted", None, None, Some(recogniser), Some("small"), None).await,
        ),
        (
            "a hosted transcriber with no recogniser at all",
            insert("hosted", None, None, None, None, None).await,
        ),
        (
            "an endpoint transcriber with no address",
            insert("endpoint", None, None, None, None, None).await,
        ),
        (
            "an endpoint transcriber naming one of this organisation's models",
            insert(
                "endpoint",
                Some("wss://transcribe.example.com/calls"),
                None,
                Some(recogniser),
                None,
                None,
            )
            .await,
        ),
        (
            "a kind nobody wrote down",
            insert("colocated", None, None, Some(recogniser), None, None).await,
        ),
    ] {
        assert!(refused.is_err(), "{what} was accepted");
    }

    // **THE POSITIVE CONTROLS**, through the same statement and the same columns. Without these every
    // assertion above would pass against a table that refused every insert there is — including the row
    // shape that was always legal.
    insert(
        "endpoint",
        Some("wss://transcribe.example.com/calls"),
        Some(sealed),
        None,
        None,
        None,
    )
    .await
    .expect("an endpoint transcriber with an address and a secret is what every row was");
    insert("hosted", None, None, Some(recogniser), None, Some(model))
        .await
        .expect("a hosted transcriber naming a recogniser and a summariser");
    insert("hosted", None, None, None, Some("small"), None)
        .await
        .expect("a hosted transcriber whose recogniser the runtime loads itself");

    drop(connection);
    test.finish().await.expect("cleanup");
}

/// The model the organisation's transcriber uses cannot be deleted out from under it, and one nothing names
/// still can.
#[tokio::test]
async fn a_model_the_transcriber_uses_cannot_be_deleted_and_one_nothing_uses_can() {
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (provider, model, recogniser, _) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;
    let recogniser = AiModelId::new(&recogniser);
    let model = AiModelId::new(&model);

    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&recogniser, Some(&model)),
    )
    .await
    .expect("a hosted transcriber");

    for (what, id) in [("its recogniser", &recogniser), ("its summariser", &model)] {
        match providers::delete_model(database, by, &tenant, id).await {
            // **Asserted on the sentence the pre-check writes, not merely on the word "transcriber".**
            // The composite foreign key refuses this delete anyway and its message mentions a transcriber
            // too, so a looser assertion passes with the pre-check deleted — found by deleting it and
            // watching this test stay green. What is under test here is that an administrator is told what
            // to do rather than shown a race-condition message about something they are not doing.
            Err(Error::Conflict(message)) => assert!(
                message.contains("point the transcriber at something else first"),
                "deleting {what} should tell the administrator what to do: {message}"
            ),
            other => panic!("deleting {what} should be refused, got {other:?}"),
        }
    }

    // **THE POSITIVE CONTROL.** A model nothing names is still deletable, so the guard above is about the
    // reference and not about models having become undeletable.
    let spare = providers::create_model(
        database,
        by,
        &tenant,
        &ModelSettings {
            name: "A spare recogniser".to_owned(),
            capability: Capability::SpeechToText,
            provider_id: AiProviderId::new(&provider),
            model: "whisper-2".to_owned(),
            language: None,
        },
    )
    .await
    .expect("a spare recogniser");
    providers::delete_model(database, by, &tenant, &spare.id)
        .await
        .expect("a model the transcriber does not name is deleted");

    test.finish().await.expect("cleanup");
}

/// A model set up for the wrong job cannot do it, which the composite foreign keys cannot say.
#[tokio::test]
async fn a_hosted_transcriber_cannot_name_a_language_model_as_its_recogniser() {
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, model, recogniser, _) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;
    let recogniser = AiModelId::new(&recogniser);
    let model = AiModelId::new(&model);

    // The language model as the recogniser: a real row of this organisation's, set up for another job.
    match transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&model, None),
    )
    .await
    {
        Err(Error::Invalid(message)) => {
            assert!(message.contains("language-model"), "{message}");
            assert!(message.contains("speech-to-text"), "{message}");
        }
        other => panic!("expected a refusal naming both jobs, got {other:?}"),
    }
    // And the recogniser as the summariser, which is the same mistake the other way.
    assert!(
        transcribers::set(
            database,
            by,
            &tenant,
            Some(&key),
            true,
            &hosted_transcriber(&recogniser, Some(&recogniser)),
        )
        .await
        .is_err(),
        "a recogniser was accepted as the thing that writes a summary"
    );

    // **THE POSITIVE CONTROL**: its own recogniser and its own summariser, on the same path.
    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&recogniser, Some(&model)),
    )
    .await
    .expect("its own recogniser and its own summariser are accepted");

    test.finish().await.expect("cleanup");
}

/// Migration 0047's `compatible_from` is verified here rather than asserted in a comment.
///
/// It makes `transcribers.endpoint` nullable, and the release before it reads that column as a non-null
/// string in two places — `transcribers::from_row` and the function that answered where the transcriber
/// is, which was on the path that starts a transcription. If a null read that way merely yielded an empty
/// string, the migration would be expanding and gating a rollback on it would be pointless caution; it does
/// not, so an older instance meeting a hosted transcriber fails on the row.
///
/// Checked with `try_get`, which is the fallible half of the very call `get` is, so this asserts the error
/// exists without a panic to catch.
#[tokio::test]
async fn migration_0047_is_contracting_because_an_older_release_reads_the_endpoint_as_non_null() {
    use siphon_pbx_core::transcribers;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let (_, _, recogniser, _) =
        an_organisations_providers(database, by, &tenant, &key, "the-organisations-key").await;

    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &hosted_transcriber(&AiModelId::new(&recogniser), None),
    )
    .await
    .expect("a hosted transcriber");

    {
        let connection = database.get().await.expect("connection");
        let row = connection
            .query_one(
                "SELECT endpoint FROM transcribers WHERE tenant_id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await
            .expect("the hosted transcriber's row");
        assert!(
            row.try_get::<_, String>(0).is_err(),
            "a hosted transcriber's endpoint reads as a string, so 0047 would be expanding and its \
             compatible_from should come down"
        );
    }

    // The control, on the same column and the same read: an endpoint transcriber's row is what it always
    // was, so this is about the null and not about the column having changed type.
    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &endpoint_transcriber("wss://transcribe.example.com/calls", None),
    )
    .await
    .expect("a transcriber somebody else runs");
    {
        let connection = database.get().await.expect("connection");
        let theirs = connection
            .query_one(
                "SELECT endpoint FROM transcribers WHERE tenant_id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await
            .expect("the endpoint transcriber's row");
        assert_eq!(
            theirs.try_get::<_, String>(0).expect("a string"),
            "wss://transcribe.example.com/calls"
        );
    }

    // And the migration says so, so the two cannot drift apart.
    let migration = MIGRATIONS
        .iter()
        .find(|migration| migration.version == 47)
        .expect("migration 47");
    assert_eq!(
        migration.compatible_from, 47,
        "0047 is contracting, so it gates an older instance out"
    );

    test.finish().await.expect("cleanup");
}

// ── branding ─────────────────────────────────────────────────────────────────────────────────────────

/// A brand an operator might set, readable and on the grammar.
fn example_brand() -> branding::BrandSettings {
    branding::BrandSettings {
        product_name: "Example Voice".to_owned(),
        accent: "#0F766E".to_owned(),
        accent_dark: None,
        gradient_start: "#14b8a6".to_owned(),
        gradient_end: "#0f766e".to_owned(),
        sip_product: "Example-Voice/1.0 (office)".to_owned(),
        show_release: false,
        radius: branding::Radius::Default,
        default_theme: branding::DefaultTheme::System,
        support_url: None,
        docs_url: None,
    }
}

/// The smallest PNG anyone would upload: its signature and the start of its header chunk.
fn tiny_png() -> Vec<u8> {
    b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0".to_vec()
}

#[tokio::test]
async fn an_operators_authenticator_app_and_passkey_carry_the_brand_while_the_passkey_id_stays_the_host()
 {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let key = master_key();
    let operator = the_operator(&test).await;
    let account = Actor::Operator(&operator);

    // Unbranded, both name the stock product.
    let stock = second_factor::start_enrolment(database, Some(&key), account, now())
        .await
        .expect("enrolment");
    assert!(
        stock
            .uri
            .starts_with("otpauth://totp/SIPhon%20PBX:operator%40example.com?secret="),
        "{}",
        stock.uri
    );
    let options = registration_options(&test, account, "pbx.test").await;
    assert_eq!(
        options["rp"],
        json!({ "id": "pbx.test", "name": branding::DEFAULT_PRODUCT_NAME })
    );
    // A passkey made before the brand is set.
    let mut authenticator = SoftwareAuthenticator::default();
    let answer = authenticator
        .register(&options, "http://pbx.test", Algorithm::Ed25519)
        .expect("an answer");
    done(finish_registration_at(&test, account, "pbx.test", "Console key", &answer, now()).await);

    branding::save(database, &operator, &example_brand())
        .await
        .expect("save");

    let branded = second_factor::start_enrolment(database, Some(&key), account, now())
        .await
        .expect("enrolment");
    assert!(
        branded
            .uri
            .starts_with("otpauth://totp/Example%20Voice:operator%40example.com?secret="),
        "{}",
        branded.uri
    );
    assert!(
        branded.uri.contains("&issuer=Example%20Voice&"),
        "{}",
        branded.uri
    );
    // The name changes and the relying party's id does not: it is what a passkey is bound to.
    assert_eq!(
        registration_options(&test, account, "pbx.test").await["rp"],
        json!({ "id": "pbx.test", "name": "Example Voice" })
    );
    // So the passkey made under the stock brand still signs the operator in.
    let signed_in = done(operator_passkey_sign_in(&test, "pbx.test", &mut authenticator, 0).await);
    assert!(operator_signed_in(&test, &signed_in.token).await);

    // An organisation's users keep seeing their organisation, never the deployment's brand.
    let (administrator, _session) = administrator_session(&test, &tenant).await;
    let user_options =
        registration_options(&test, Actor::User(&administrator), "office.test").await;
    assert_eq!(user_options["rp"]["name"], "Example Office");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_brand_is_the_stock_one_until_an_operator_sets_it_and_each_change_is_audited() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;

    assert_eq!(
        branding::get(database).await.expect("brand"),
        branding::Brand::stock()
    );
    assert_eq!(branding::mark(database).await.expect("mark"), None);
    // Clearing a mark nobody set is no change: no row appears, nothing is recorded.
    assert_eq!(
        branding::clear_mark(database, &operator)
            .await
            .expect("clear"),
        branding::Brand::stock()
    );

    let saved = branding::save(database, &operator, &example_brand())
        .await
        .expect("save");
    assert_eq!(saved.product_name, "Example Voice");
    assert_eq!(saved.accent.as_str(), "#0f766e", "stored in lower case");
    assert_eq!(saved.sip_product, "Example-Voice/1.0 (office)");
    assert!(!saved.show_release);
    assert_eq!(saved.mark, None);
    assert_eq!(saved.revision, 1);
    assert_eq!(branding::get(database).await.expect("brand"), saved);

    // A refused change changes nothing.
    let mut unreadable = example_brand();
    unreadable.accent = "#fbbf24".to_owned();
    assert!(matches!(
        branding::save(database, &operator, &unreadable).await,
        Err(Error::Invalid(message)) if message.contains("1.67:1")
    ));
    assert_eq!(branding::get(database).await.expect("brand"), saved);

    // The mark's type is read from its bytes; HTML named as an image is refused.
    assert!(matches!(
        branding::set_mark(
            database,
            &operator,
            b"<!doctype html><script>alert(1)</script>"
        )
        .await,
        Err(Error::Invalid(_))
    ));
    assert_eq!(branding::mark(database).await.expect("mark"), None);
    let png = tiny_png();
    let marked = branding::set_mark(database, &operator, &png)
        .await
        .expect("mark");
    let summary = marked.mark.clone().expect("a mark");
    assert_eq!(summary.content_type, branding::MarkType::Png);
    assert_eq!(summary.bytes, i64::try_from(png.len()).expect("length"));
    let digest: String = ring::digest::digest(&ring::digest::SHA256, &png)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(summary.sha256, digest, "the digest of the bytes stored");
    assert_eq!(marked.revision, 2);
    assert_eq!(marked.product_name, "Example Voice", "the rest is kept");
    let stored = branding::mark(database).await.expect("mark").expect("set");
    assert_eq!(stored.data, png);
    assert_eq!(stored.entity_tag(), format!("\"{digest}\""));

    // A dark accent is kept beside the light one, and an empty one goes back to deriving it.
    let dark = branding::save(
        database,
        &operator,
        &branding::BrandSettings {
            accent_dark: Some("#5EEAD4".to_owned()),
            ..example_brand()
        },
    )
    .await
    .expect("save");
    assert_eq!(
        dark.accent_dark.as_ref().map(branding::Colour::as_str),
        Some("#5eead4")
    );
    assert_eq!(dark.public().accent_dark, dark.accent_dark);
    assert_eq!(branding::get(database).await.expect("brand"), dark);
    // One the dark theme cannot read is refused, and changes nothing.
    assert!(matches!(
        branding::save(
            database,
            &operator,
            &branding::BrandSettings {
                accent_dark: Some("#0f766e".to_owned()),
                ..example_brand()
            },
        )
        .await,
        Err(Error::Invalid(message)) if message.contains("lighter dark accent")
    ));
    assert_eq!(branding::get(database).await.expect("brand"), dark);

    // Saving the settings keeps the mark.
    let renamed = branding::save(
        database,
        &operator,
        &branding::BrandSettings {
            product_name: "Example Voice Two".to_owned(),
            ..example_brand()
        },
    )
    .await
    .expect("save");
    assert_eq!(renamed.mark, Some(summary));
    assert_eq!(renamed.revision, 4);
    assert_eq!(
        renamed.accent_dark, None,
        "an empty dark accent derives one again"
    );

    let cleared = branding::clear_mark(database, &operator)
        .await
        .expect("clear");
    assert_eq!(cleared.mark, None);
    assert_eq!(cleared.revision, 5);
    assert_eq!(branding::mark(database).await.expect("mark"), None);
    let again = branding::clear_mark(database, &operator)
        .await
        .expect("clear again");
    assert_eq!(again.revision, 5, "nothing to clear is no change");

    // Every change is the operator's, on the machine's own log rather than any organisation's.
    let everything = audit::list(database, AuditScope::Everything, None, 50)
        .await
        .expect("audit log");
    let branding_entries: Vec<(&str, &str, &str)> = everything
        .iter()
        .rev()
        .filter(|entry| entry.action.starts_with("branding."))
        .map(|entry| {
            assert_eq!(entry.actor_kind, audit::ActorKind::Operator);
            assert_eq!(entry.organisation_id, None);
            (
                entry.action.as_str(),
                entry.actor.as_str(),
                entry.subject.as_str(),
            )
        })
        .collect();
    assert_eq!(
        branding_entries,
        vec![
            ("branding.set", "Robin Hale", "Example Voice"),
            ("branding.mark_set", "Robin Hale", "image/png"),
            ("branding.set", "Robin Hale", "Example Voice"),
            ("branding.set", "Robin Hale", "Example Voice Two"),
            ("branding.mark_removed", "Robin Hale", "mark"),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_brand_table_refuses_a_value_that_would_carry_markup_into_a_page() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    branding::save(database, &operator, &example_brand())
        .await
        .expect("save");
    let connection = database.get().await.expect("connection");
    // The positive control: a well-formed colour written past the release is taken.
    connection
        .execute("UPDATE branding SET accent = '#123456'", &[])
        .await
        .expect("a colour");
    connection
        .execute("UPDATE branding SET accent_dark = '#a5b4fc'", &[])
        .await
        .expect("a dark colour");
    for (column, value) in [
        ("accent", "#123456;}</style><script>"),
        ("accent_dark", "#a5b4fc;}</style><script>"),
        ("accent_dark", "#A5B4FC"),
        ("gradient_start", "red"),
        ("product_name", "Example\nVoice"),
        ("product_name", ""),
        ("mark_content_type", "text/html"),
    ] {
        let refused = connection
            .execute(&format!("UPDATE branding SET {column} = $1"), &[&value])
            .await;
        assert!(refused.is_err(), "{column} = {value:?}");
    }
    // A second row cannot exist.
    assert!(
        connection
            .execute(
                "INSERT INTO branding (id, product_name, accent, gradient_start, gradient_end,
                     sip_product, show_release)
                 VALUES (false, 'x', '#000000', '#000000', '#000000', 'x', true)",
                &[],
            )
            .await
            .is_err()
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_brand_table_refuses_a_link_that_runs_something_and_a_file_of_the_wrong_kind() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    branding::save(database, &operator, &example_brand())
        .await
        .expect("save");
    let connection = database.get().await.expect("connection");
    // The positive controls: what the release writes, written past it, is taken.
    for (column, value) in [
        ("support_url", "https://help.example.com/pbx"),
        ("support_url", "mailto:help@example.com"),
        ("docs_url", "HTTPS://docs.example.com"),
        ("radius", "round"),
    ] {
        connection
            .execute(&format!("UPDATE branding SET {column} = $1"), &[&value])
            .await
            .unwrap_or_else(|error| panic!("{column} = {value:?}: {error}"));
    }
    for (column, value) in [
        ("support_url", "javascript:alert(1)"),
        ("support_url", "data:text/html,x"),
        ("support_url", "http://help.example.com"),
        ("support_url", "https://example.com/\"><script>"),
        ("support_url", "mailto:nobody"),
        ("docs_url", "mailto:docs@example.com"),
        ("docs_url", "https://"),
        ("docs_url", "https://example.com/a b"),
        ("radius", "pill"),
    ] {
        let refused = connection
            .execute(&format!("UPDATE branding SET {column} = $1"), &[&value])
            .await;
        assert!(refused.is_err(), "{column} = {value:?}");
    }
    let long = format!("https://example.com/{}", "a".repeat(512));
    assert!(
        connection
            .execute("UPDATE branding SET docs_url = $1", &[&long])
            .await
            .is_err()
    );

    // A file is held to its kind's types and size.
    let insert = |kind: &'static str, content_type: &'static str, data: Vec<u8>| {
        let connection = &connection;
        async move {
            connection
                .execute(
                    "INSERT INTO brand_assets (kind, data, content_type, sha256) VALUES ($1, $2, $3, $4)",
                    &[&kind, &data, &content_type, &"0".repeat(64)],
                )
                .await
        }
    };
    insert("favicon", "image/x-icon", vec![0, 0, 1, 0, 1, 0])
        .await
        .expect("an icon is a favicon");
    insert("font_body", "font/woff2", vec![0; 1024 * 1024])
        .await
        .expect("a mebibyte font");
    for (kind, content_type, size) in [
        ("logo_light", "font/woff2", 48),
        ("logo_light", "image/x-icon", 6),
        ("mark", "text/html", 10),
        ("font_display", "image/svg+xml", 10),
        ("font_display", "font/woff2", 1024 * 1024 + 1),
        ("logo_dark", "image/png", 256 * 1024 + 1),
        ("logo_dark", "image/png", 0),
        ("wallpaper", "image/png", 10),
    ] {
        assert!(
            insert(kind, content_type, vec![0; size]).await.is_err(),
            "{kind} as {content_type}, {size} bytes"
        );
    }
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_mark_set_before_the_upgrade_is_the_brands_mark_after_it() {
    let test = TestDatabase::empty().await.expect("test database");
    let position = MIGRATIONS
        .iter()
        .position(|migration| migration.name == "brand assets")
        .expect("the brand assets migration");
    let mut connection = test.database.get().await.expect("connection");
    migrate(&mut connection, &MIGRATIONS[..position])
        .await
        .expect("the older release migrates");
    // The mark as the release before this one wrote it: in the branding row's own columns.
    let png = tiny_png();
    let digest: String = ring::digest::digest(&ring::digest::SHA256, &png)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    connection
        .execute(
            "INSERT INTO branding (product_name, accent, gradient_start, gradient_end, sip_product,
                 show_release, mark, mark_content_type, mark_sha256, revision)
             VALUES ('Example Voice', '#0f766e', '#14b8a6', '#0f766e', 'Example-Voice/1.0', true,
                 $1, 'image/png', $2, 3)",
            &[&png, &digest],
        )
        .await
        .expect("a brand with a mark from before");

    let report = migrate(&mut connection, MIGRATIONS)
        .await
        .expect("this release migrates");
    assert!(
        report.applied.contains(&MIGRATIONS[position].version),
        "{:?}",
        report.applied
    );
    drop(connection);

    // **The claim.** The mark is the brand's mark, its bytes and digest unchanged, by every way in.
    let mark = branding::mark(&test.database)
        .await
        .expect("read")
        .expect("the mark is carried over");
    assert_eq!(mark.kind, branding::AssetKind::Mark);
    assert_eq!(mark.data, png);
    assert_eq!(mark.sha256, digest);
    assert_eq!(mark.content_type, branding::AssetType::Png);
    let brand = branding::get(&test.database).await.expect("brand");
    assert_eq!(
        brand.revision, 3,
        "the revision a page asks for it by is kept"
    );
    assert_eq!(
        brand.public().assets,
        vec![branding::AssetKind::Mark],
        "nothing but the mark"
    );
    assert!(brand.public().has_mark);
    assert_eq!(brand.radius, branding::Radius::Default);
    assert_eq!(brand.support_url, None);
    // The old columns are left as they were, which is what an older release reads after a rollback.
    let connection = test.database.get().await.expect("connection");
    let left: Option<Vec<u8>> = connection
        .query_one("SELECT mark FROM branding", &[])
        .await
        .expect("row")
        .get(0);
    assert_eq!(left, Some(png));
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_brand_with_no_mark_before_the_upgrade_has_no_files_after_it() {
    // The positive control for the copy above: it is the mark that is copied, not a row per brand.
    let test = TestDatabase::empty().await.expect("test database");
    let position = MIGRATIONS
        .iter()
        .position(|migration| migration.name == "brand assets")
        .expect("the brand assets migration");
    let mut connection = test.database.get().await.expect("connection");
    migrate(&mut connection, &MIGRATIONS[..position])
        .await
        .expect("the older release migrates");
    connection
        .execute(
            "INSERT INTO branding (product_name, accent, gradient_start, gradient_end, sip_product,
                 show_release)
             VALUES ('Example Voice', '#0f766e', '#14b8a6', '#0f766e', 'Example-Voice/1.0', true)",
            &[],
        )
        .await
        .expect("a brand without a mark");
    migrate(&mut connection, MIGRATIONS)
        .await
        .expect("this release migrates");
    drop(connection);
    assert_eq!(branding::mark(&test.database).await.expect("read"), None);
    assert!(
        branding::get(&test.database)
            .await
            .expect("brand")
            .assets
            .is_empty()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn each_of_the_brands_files_is_kept_beside_the_others_and_every_change_is_audited() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let font = [b"wOF2".to_vec(), vec![0; 44]].concat();
    let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>".to_vec();

    // A font offered as a logo is refused, and nothing is stored.
    assert!(matches!(
        branding::set_asset(database, &operator, branding::AssetKind::LogoLight, &font).await,
        Err(Error::Invalid(message)) if message == "the light logo is not a PNG, WebP or SVG image"
    ));
    assert_eq!(
        branding::asset(database, branding::AssetKind::LogoLight)
            .await
            .expect("read"),
        None
    );

    let first = branding::set_asset(database, &operator, branding::AssetKind::FontBody, &font)
        .await
        .expect("a font");
    assert_eq!(first.revision, 1, "a file is a change a page asks for anew");
    let second = branding::set_asset(database, &operator, branding::AssetKind::LogoLight, &svg)
        .await
        .expect("a logo");
    assert_eq!(second.revision, 2);
    assert_eq!(
        second.public().assets,
        vec![
            branding::AssetKind::LogoLight,
            branding::AssetKind::FontBody
        ],
        "in the order of AssetKind::ALL"
    );
    assert_eq!(second.mark, None, "neither is the mark");
    let stored = branding::asset(database, branding::AssetKind::FontBody)
        .await
        .expect("read")
        .expect("set");
    assert_eq!(stored.content_type, branding::AssetType::Woff2);
    assert_eq!(stored.data, font);

    // Saving the settings keeps the files; corners and links are kept.
    let saved = branding::save(
        database,
        &operator,
        &branding::BrandSettings {
            radius: branding::Radius::Sharp,
            support_url: Some("mailto:help@example.com".to_owned()),
            docs_url: Some(" https://docs.example.com ".to_owned()),
            ..example_brand()
        },
    )
    .await
    .expect("save");
    assert_eq!(saved.assets.len(), 2);
    assert_eq!(saved.radius, branding::Radius::Sharp);
    assert_eq!(saved.docs_url.as_deref(), Some("https://docs.example.com"));
    assert_eq!(branding::get(database).await.expect("brand"), saved);

    // Removing one leaves the other; removing it again is no change.
    let removed = branding::clear_asset(database, &operator, branding::AssetKind::FontBody)
        .await
        .expect("remove");
    assert_eq!(
        removed.public().assets,
        vec![branding::AssetKind::LogoLight]
    );
    let again = branding::clear_asset(database, &operator, branding::AssetKind::FontBody)
        .await
        .expect("remove again");
    assert_eq!(again.revision, removed.revision);

    let entries: Vec<(String, String)> = audit::list(database, AuditScope::Everything, None, 50)
        .await
        .expect("audit log")
        .into_iter()
        .rev()
        .filter(|entry| entry.action.starts_with("branding."))
        .map(|entry| (entry.action, entry.subject))
        .collect();
    assert_eq!(
        entries,
        vec![
            ("branding.font_body_set".to_owned(), "font/woff2".to_owned()),
            (
                "branding.logo_light_set".to_owned(),
                "image/svg+xml".to_owned()
            ),
            ("branding.set".to_owned(), "Example Voice".to_owned()),
            (
                "branding.font_body_removed".to_owned(),
                "font_body".to_owned()
            ),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_user_an_operator_and_an_organisation_each_keep_their_own_language() {
    use siphon_pbx_core::locale::{self, Locale};
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let operator = the_operator(&test).await;

    // Nobody has chosen: every one reads back none, so the app falls back on its own.
    assert_eq!(
        locale::user(database, &administrator).await.expect("user"),
        None
    );
    assert_eq!(
        locale::operator(database, &operator)
            .await
            .expect("operator"),
        None
    );
    assert_eq!(
        locale::organisation_default(database, &tenant)
            .await
            .expect("organisation"),
        None
    );

    locale::set_user(database, &administrator, Some(Locale::Nl))
        .await
        .expect("set user");
    locale::set_organisation_default(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(Locale::Nl),
    )
    .await
    .expect("set organisation");
    assert_eq!(
        locale::user(database, &administrator).await.expect("user"),
        Some(Locale::Nl)
    );
    assert_eq!(
        locale::organisation_default(database, &tenant)
            .await
            .expect("organisation"),
        Some(Locale::Nl)
    );
    // The operator's is their own: neither the user's nor the organisation's choice reached it.
    assert_eq!(
        locale::operator(database, &operator)
            .await
            .expect("operator"),
        None
    );
    locale::set_operator(database, &operator, Some(Locale::En))
        .await
        .expect("set operator");
    assert_eq!(
        locale::operator(database, &operator)
            .await
            .expect("operator"),
        Some(Locale::En)
    );
    // Clearing a choice goes back to none, not to English.
    locale::set_user(database, &administrator, None)
        .await
        .expect("clear");
    assert_eq!(
        locale::user(database, &administrator).await.expect("user"),
        None
    );

    // The organisation's default is recorded against whoever set it.
    let connection = database.get().await.expect("connection");
    let recorded: i64 = connection
        .query_one(
            "SELECT count(*) FROM audit_log WHERE tenant_id = $1::text::uuid
               AND action = 'organisation.default_locale_set' AND subject = 'nl'
               AND actor_kind = 'user'",
            &[&tenant.as_str()],
        )
        .await
        .expect("audit")
        .get(0);
    assert_eq!(recorded, 1);

    // The database refuses a language the release has no text for, on all three columns, while the same
    // statement naming a language it has goes through.
    for (table, column) in [
        ("users", "locale"),
        ("operators", "locale"),
        ("tenants", "default_locale"),
    ] {
        let accepted = connection
            .execute(&format!("UPDATE {table} SET {column} = 'nl'"), &[])
            .await;
        assert!(
            accepted.is_ok(),
            "{table}.{column} refused nl: {accepted:?}"
        );
        let refused = connection
            .execute(&format!("UPDATE {table} SET {column} = 'fr'"), &[])
            .await;
        assert!(refused.is_err(), "{table}.{column} took fr");
    }
    drop(connection);
    test.finish().await.expect("cleanup");
}

// ── applying a brand from a directory ────────────────────────────────────────────────────────────────

/// A brand directory of its own, holding `brand.yaml` as `text` and each of `files`.
fn brand_directory(name: &str, text: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "siphon-pbx-brand-directory-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("brand directory");
    std::fs::write(directory.join(brand_apply::BRAND_FILE), text).expect("brand.yaml");
    for (file, bytes) in files {
        std::fs::write(directory.join(file), bytes).expect("a brand file");
    }
    directory
}

async fn audit_entries(database: &siphon_pbx_core::db::Database) -> Vec<audit::Entry> {
    audit::list(database, AuditScope::Everything, None, 500)
        .await
        .expect("audit log")
}

const EXAMPLE_LOGO: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 8 8\"/>";

const EXAMPLE_BRAND_YAML: &str = "\
product_name: Example Voice
accent: \"#9a3412\"
gradient_start: \"#f97316\"
gradient_end: \"#9a3412\"
sip_product: Example-Voice/1.0
show_release: false
support_url: mailto:help@example.com
assets:
  logo_light: logo.svg
";

#[tokio::test]
async fn the_operator_a_brand_is_applied_as_is_found_by_their_address_or_not_at_all() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    // The positive control: the address they sign in with, in any case, finds them.
    assert_eq!(
        operators::by_email(database, " OPERATOR@example.com ")
            .await
            .expect("lookup"),
        Some(operator)
    );
    assert_eq!(
        operators::by_email(database, "nobody@example.com")
            .await
            .expect("lookup"),
        None
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_brand_applied_from_a_directory_is_written_once_under_the_named_operator_and_then_unchanged()
 {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = operators::by_email(database, "operator@example.com")
        .await
        .expect("lookup")
        .expect("the operator");
    let directory = brand_directory("twice", EXAMPLE_BRAND_YAML, &[("logo.svg", EXAMPLE_LOGO)]);
    let before = audit_entries(database).await.len();

    let prepared = brand_apply::prepare(&directory).expect("prepared");
    let first = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert!(first.written);
    assert_eq!(
        first.changed,
        [
            "product_name",
            "accent",
            "gradient_start",
            "gradient_end",
            "sip_product",
            "show_release",
            "support_url",
            "logo_light"
        ]
    );
    assert!(first.sip_product_changed);
    let brand = branding::get(database).await.expect("brand");
    assert_eq!(brand.product_name, "Example Voice");
    assert_eq!(
        brand.support_url.as_deref(),
        Some("mailto:help@example.com")
    );
    assert_eq!(brand.revision, first.revision);
    let logo = branding::asset(database, branding::AssetKind::LogoLight)
        .await
        .expect("read")
        .expect("the logo");
    assert_eq!(logo.data, EXAMPLE_LOGO);
    assert_eq!(logo.content_type, branding::AssetType::Svg);
    // Recorded as the console records the same changes, under the operator named, as an operator.
    let entries = audit_entries(database).await;
    let added: Vec<(&str, &str, audit::ActorKind)> = entries[..entries.len() - before]
        .iter()
        .rev()
        .map(|entry| {
            (
                entry.action.as_str(),
                entry.actor.as_str(),
                entry.actor_kind,
            )
        })
        .collect();
    assert_eq!(
        added,
        [
            ("branding.set", "Robin Hale", audit::ActorKind::Operator),
            (
                "branding.logo_light_set",
                "Robin Hale",
                audit::ActorKind::Operator
            ),
        ]
    );

    // Applied again, the same directory changes nothing: no write, no revision, no entry.
    let prepared = brand_apply::prepare(&directory).expect("prepared");
    let second = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert!(second.changed.is_empty(), "{:?}", second.changed);
    assert!(!second.written);
    assert!(!second.sip_product_changed);
    assert_eq!(second.revision, first.revision);
    assert_eq!(branding::get(database).await.expect("brand"), brand);
    assert_eq!(audit_entries(database).await.len(), entries.len());

    // A null clears what may be empty; a key left out keeps its value.
    std::fs::write(
        directory.join(brand_apply::BRAND_FILE),
        "support_url: null\nassets:\n  logo_light: null\n",
    )
    .expect("brand.yaml");
    let prepared = brand_apply::prepare(&directory).expect("prepared");
    let cleared = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert_eq!(cleared.changed, ["support_url", "logo_light"]);
    assert!(!cleared.sip_product_changed);
    let brand = branding::get(database).await.expect("brand");
    assert_eq!(brand.support_url, None);
    assert_eq!(brand.product_name, "Example Voice");
    assert!(brand.assets.is_empty());
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_brand_with_one_bad_setting_writes_none_of_its_settings_or_files() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let entries = audit_entries(database).await.len();
    // A good logo beside an accent white text cannot be read on.
    let directory = brand_directory(
        "all-or-nothing",
        &EXAMPLE_BRAND_YAML.replace("\"#9a3412\"\ngradient_start", "\"#fbbf24\"\ngradient_start"),
        &[("logo.svg", EXAMPLE_LOGO)],
    );
    let prepared = brand_apply::prepare(&directory).expect("the files are fine");
    let refused =
        brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write).await;
    match refused {
        Err(brand_apply::ApplyError::Refused(refusals)) => {
            assert_eq!(refusals.len(), 1, "{refusals:?}");
            assert_eq!(refusals[0].what, "accent");
            assert!(refusals[0].reason.contains("1.67:1"), "{}", refusals[0]);
        }
        other => panic!("expected the accent refused, got {other:?}"),
    }
    assert_eq!(
        branding::get(database).await.expect("brand"),
        branding::Brand::stock()
    );
    assert_eq!(
        branding::asset(database, branding::AssetKind::LogoLight)
            .await
            .expect("read"),
        None
    );
    assert_eq!(audit_entries(database).await.len(), entries);

    // The positive control: the same directory with a readable accent writes both.
    std::fs::write(directory.join(brand_apply::BRAND_FILE), EXAMPLE_BRAND_YAML)
        .expect("brand.yaml");
    let prepared = brand_apply::prepare(&directory).expect("prepared");
    brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert_eq!(
        branding::get(database)
            .await
            .expect("brand")
            .accent
            .as_str(),
        "#9a3412"
    );
    assert!(
        branding::asset(database, branding::AssetKind::LogoLight)
            .await
            .expect("read")
            .is_some()
    );
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn checking_a_brand_reports_what_would_change_and_writes_nothing() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let entries = audit_entries(database).await.len();
    let directory = brand_directory("check", EXAMPLE_BRAND_YAML, &[("logo.svg", EXAMPLE_LOGO)]);
    let prepared = brand_apply::prepare(&directory).expect("prepared");

    let checked = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Check)
        .await
        .expect("checked");
    assert!(!checked.written);
    assert!(checked.sip_product_changed);
    assert_eq!(checked.changed.len(), 8, "{:?}", checked.changed);
    assert_eq!(checked.revision, 0);
    assert_eq!(
        branding::get(database).await.expect("brand"),
        branding::Brand::stock()
    );
    assert_eq!(audit_entries(database).await.len(), entries);

    // Writing it then reports the same changes, so the check said what applying does.
    let applied = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert_eq!(applied.changed, checked.changed);
    assert!(applied.written);
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_default_theme_applied_from_a_directory_changes_that_alone_and_then_nothing() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    assert_eq!(
        branding::get(database).await.expect("brand").default_theme,
        branding::DefaultTheme::System
    );
    let directory = brand_directory("default-theme", "default_theme: light\n", &[]);
    let prepared = brand_apply::prepare(&directory).expect("prepared");
    let first = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert_eq!(first.changed, ["default_theme"]);
    assert!(first.written);
    assert!(!first.sip_product_changed);
    let brand = branding::get(database).await.expect("brand");
    assert_eq!(brand.default_theme, branding::DefaultTheme::Light);
    assert_eq!(brand.revision, first.revision);
    // Recorded as a change of the brand, as the console records it (the log lists the newest first).
    assert_eq!(
        audit_entries(database)
            .await
            .first()
            .map(|entry| entry.action.clone()),
        Some("branding.set".to_owned())
    );

    // The second run finds the brand already light: nothing written.
    let prepared = brand_apply::prepare(&directory).expect("prepared");
    let second = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert!(second.changed.is_empty(), "{:?}", second.changed);
    assert!(!second.written);
    assert_eq!(second.revision, first.revision);

    // A file that leaves the key out keeps light; null is refused, since there is no empty theme.
    std::fs::write(
        directory.join(brand_apply::BRAND_FILE),
        "product_name: Example Voice\n",
    )
    .expect("brand.yaml");
    let prepared = brand_apply::prepare(&directory).expect("prepared");
    let kept = brand_apply::apply(database, &operator, &prepared, brand_apply::Mode::Write)
        .await
        .expect("applied");
    assert_eq!(kept.changed, ["product_name"]);
    assert_eq!(
        branding::get(database).await.expect("brand").default_theme,
        branding::DefaultTheme::Light
    );
    std::fs::write(
        directory.join(brand_apply::BRAND_FILE),
        "default_theme: null\n",
    )
    .expect("brand.yaml");
    match brand_apply::prepare(&directory) {
        Err(brand_apply::ApplyError::Refused(refusals)) => {
            assert_eq!(refusals.len(), 1, "{refusals:?}");
            assert_eq!(refusals[0].what, "default_theme");
        }
        other => panic!("a null theme was taken: {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

/// **The table refuses a theme the release does not know**, as it refuses a corner preset it does not.
#[tokio::test]
async fn the_default_theme_column_takes_the_three_themes_and_nothing_else() {
    let (test, _tenant, _user) = set_up().await;
    let operator = the_operator(&test).await;
    branding::save(&test.database, &operator, &branding::BrandSettings::stock())
        .await
        .expect("the stock brand stored");
    let connection = test.database.get().await.expect("connection");
    for theme in ["system", "light", "dark"] {
        let accepted = connection
            .execute("UPDATE branding SET default_theme = $1", &[&theme])
            .await;
        assert!(accepted.is_ok(), "{theme} refused: {accepted:?}");
    }
    for theme in ["auto", "Light", ""] {
        let refused = connection
            .execute("UPDATE branding SET default_theme = $1", &[&theme])
            .await;
        assert!(refused.is_err(), "the table took {theme:?}");
    }
    drop(connection);
    test.finish().await.expect("cleanup");
}

/// **An IMS public identity is one organisation's at most, and is found by either of its spellings.**
///
/// The positive control and the refusal sit together: the first organisation binds the identity and a
/// served-user lookup by the SIP URI and by the `tel:` number both find that extension; the second
/// organisation's attempt at the same identity, or at its number, is refused, so no lookup can ever have two
/// answers to choose between.
#[tokio::test]
async fn an_ims_identity_binds_to_one_extension_of_one_organisation_and_is_found_by_either_spelling()
 {
    use siphon_pbx_core::ims_lines::{self, NewImsLine, ServedIdentity};
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    for organisation in [&tenant, &other] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            organisation,
            &NewExtension {
                number: ExtensionId::from("251"),
                name: "Sam Carter".to_owned(),
                voicemail: true,
            },
        )
        .await
        .expect("extension");
    }

    let bound = ims_lines::bind(
        database,
        &operator,
        &tenant,
        "251",
        &NewImsLine {
            impu: "<sip:+15550102@IMS.example.test;user=phone>".to_owned(),
            msisdn: None,
            desk_impi: None,
        },
    )
    .await
    .expect("bind");
    assert_eq!(bound.impu, "sip:+15550102@ims.example.test");
    assert_eq!(bound.msisdn.as_deref(), Some("+15550102"));
    assert_eq!(
        ims_lines::list(database, &tenant).await.expect("list"),
        std::slice::from_ref(&bound)
    );

    for spelling in [
        "sip:+15550102@ims.example.test;user=phone",
        "tel:+1-555-0102",
    ] {
        let served = ims_lines::served(
            database,
            &ServedIdentity::parse(spelling).expect("an identity"),
        )
        .await
        .expect("lookup")
        .unwrap_or_else(|| panic!("{spelling} found nobody"));
        assert_eq!(served.tenant, tenant, "{spelling}");
        assert_eq!(served.extension.as_str(), "251", "{spelling}");
    }

    for claim in [
        NewImsLine {
            impu: "sip:+15550102@ims.example.test".to_owned(),
            msisdn: None,
            desk_impi: None,
        },
        NewImsLine {
            impu: "sip:sam@ims.example.test".to_owned(),
            msisdn: Some("+15550102".to_owned()),
            desk_impi: None,
        },
    ] {
        let refused = ims_lines::bind(database, &operator, &other, "251", &claim).await;
        assert!(
            matches!(refused, Err(Error::Conflict(_))),
            "{claim:?}: {refused:?}"
        );
    }
    // An extension the organisation does not have cannot be bound at all.
    assert!(matches!(
        ims_lines::bind(
            database,
            &operator,
            &tenant,
            "299",
            &NewImsLine {
                impu: "sip:+15550109@ims.example.test".to_owned(),
                msisdn: None,
                desk_impi: None,
            },
        )
        .await,
        Err(Error::NotFound(_))
    ));

    // Unbinding takes the identity off the organisation; the other may then have it.
    ims_lines::unbind(database, &operator, &tenant, "251")
        .await
        .expect("unbind");
    assert!(
        ims_lines::served(
            database,
            &ServedIdentity::parse("tel:+15550102").expect("an identity")
        )
        .await
        .expect("lookup")
        .is_none()
    );
    ims_lines::bind(
        database,
        &operator,
        &other,
        "251",
        &NewImsLine {
            impu: "sip:+15550102@ims.example.test".to_owned(),
            msisdn: None,
            desk_impi: None,
        },
    )
    .await
    .expect("free again");

    // Deleting an extension takes its binding with it.
    extensions::delete(
        database,
        Actor::Operator(&operator),
        &other,
        &ExtensionId::from("251"),
    )
    .await
    .expect("delete");
    assert!(
        ims_lines::list(database, &other)
            .await
            .expect("list")
            .is_empty()
    );

    // The organisation's IMS domain is the operator's to set, may be shared, and is not an address.
    let domain = Hostname::parse("ims.example.test").unwrap();
    for organisation in [&tenant, &other] {
        tenants::set_ims_domain(database, &operator, organisation, Some(&domain))
            .await
            .expect("an IMS domain may be shared");
    }
    assert_eq!(
        tenants::ims_domain(database, &tenant)
            .await
            .expect("read")
            .as_deref(),
        Some("ims.example.test")
    );
    assert!(matches!(
        tenants::set_ims_domain(
            database,
            &operator,
            &tenant,
            Some(&Hostname::parse("192.0.2.1").unwrap())
        )
        .await,
        Err(Error::Invalid(_))
    ));
    test.finish().await.expect("cleanup");
}

/// **A mailbox's change reaches an IMS phone in the domain it subscribed in, with no SIP domain at all.**
///
/// An organisation served only through an IMS core has no SIP domain: nothing registers here. Its phones
/// subscribe through the S-CSCF in their IMS domain, and the summary they are told names that domain's
/// account. Reading the organisation's SIP domain instead, as the push did before IMS lines, sends such an
/// organisation's phones nothing at all.
#[tokio::test]
async fn a_changed_mailbox_reaches_an_ims_subscription_in_its_own_domain_without_a_sip_domain() {
    use siphon_pbx_core::message_waiting::{self, Notifier};
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    assert_eq!(
        tenants::sip_domain(database, &tenant).await.expect("read"),
        None,
        "the organisation has to have no SIP domain for this to mean anything"
    );
    let mailbox = mailboxes::list(database, &everything(&tenant))
        .await
        .expect("mailboxes")
        .into_iter()
        .find(|mailbox| {
            mailbox
                .extension
                .as_ref()
                .is_some_and(|owner| owner.as_str() == "201")
        })
        .expect("extension 201 owns a mailbox");
    assert!(
        message_waiting::subscribed(
            database,
            &tenant,
            "201",
            "ims.example.test",
            "ims-dialog",
            300
        )
        .await
        .expect("recorded")
    );
    let (address, mut pushed) = a_script_answering("HTTP/1.1 204 No Content").await;
    let notifier = Notifier::new(&format!("http://{address}"), "t0ken").expect("a notifier");
    voicemail::save(
        database,
        Some(&notifier),
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &mailbox.id,
            key: "ims-recording",
            sip_call_id: "ims@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(1500),
    )
    .await
    .expect("a saved message");
    let request = pushed.recv().await.expect("a push");
    assert!(
        request.starts_with("POST /message-waiting/ims-dialog "),
        "{request}"
    );
    assert!(
        request.contains("Message-Account: sip:201@ims.example.test"),
        "{request}"
    );
    test.finish().await.expect("cleanup");
}

/// **A desk phone that is an IMS subscriber is provisioned through the internet P-CSCF, as its own
/// private identity, with no credential from this PBX.** Refused until the organisation names its
/// P-CSCF, and the extension without a desk identity beside it still needs its own password — the
/// positive control that the IMS path did not simply switch the check off.
#[tokio::test]
async fn an_ims_desk_phone_is_provisioned_through_the_p_cscf_as_its_private_identity() {
    use siphon_pbx_core::ims_lines::{self, NewImsLine};
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let number = ExtensionId::from("201");
    ims_lines::bind(
        database,
        &operator,
        &tenant,
        "201",
        &NewImsLine {
            impu: "sip:+15550101@ims.example.test".to_owned(),
            msisdn: None,
            // Left out: the desk identity is the one the S-CSCF derives from the public identity.
            desk_impi: None,
        },
    )
    .await
    .expect("bind");
    let bound = ims_lines::for_extension(database, &tenant, "201")
        .await
        .expect("read")
        .expect("bound");
    assert_eq!(
        bound.desk_impi.as_deref(),
        Some("+15550101@ims.example.test")
    );
    assert!(bound.desk_impi_derived);
    tenants::set_ims_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("ims.example.test").unwrap()),
    )
    .await
    .expect("IMS domain");

    // No P-CSCF named yet: nothing for the phone to register through.
    assert!(matches!(
        provisioning::issue(database, &administrator, &tenant, &number).await,
        Err(Error::Conflict(_))
    ));
    tenants::set_ims_pcscf(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("pcscf.ims.example.test").unwrap()),
    )
    .await
    .expect("P-CSCF");
    // An address is refused: the phone checks the P-CSCF's certificate against its name.
    assert!(matches!(
        tenants::set_ims_pcscf(
            database,
            &operator,
            &tenant,
            Some(&Hostname::parse("192.0.2.40").unwrap())
        )
        .await,
        Err(Error::Invalid(_))
    ));

    // Issued with no password on the extension at all: the credential is the HSS's.
    let link = provisioning::issue(database, &administrator, &tenant, &number)
        .await
        .expect("an IMS desk phone is provisioned without a PBX credential");
    let profile = provisioning::redeem(database, &tenant, &link.token)
        .await
        .expect("redeem");
    assert!(
        matches!(
            &profile.account,
            provisioning::Account::Ims { impu, impi, home_domain, pcscf }
                if impu == "sip:+15550101@ims.example.test"
                    && impi == "+15550101@ims.example.test"
                    && home_domain == "ims.example.test"
                    && pcscf == "pcscf.ims.example.test"
        ),
        "the profile is not the IMS subscriber's"
    );

    // A desk identity the S-CSCF would not derive needs a client that sends Authorization in its first
    // REGISTER, which Linphone does not: refused for a Linphone link, saying why.
    ims_lines::bind(
        database,
        &operator,
        &tenant,
        "201",
        &NewImsLine {
            impu: "sip:+15550101@ims.example.test".to_owned(),
            msisdn: None,
            desk_impi: Some("15550101-desk@ims.example.test".to_owned()),
        },
    )
    .await
    .expect("an operator may still name another one");
    assert!(matches!(
        provisioning::issue(database, &administrator, &tenant, &number).await,
        Err(Error::Conflict(message)) if message.contains("Authorization")
    ));

    // The positive control: 202 has no IMS line, so it still needs a password of its own.
    assert!(matches!(
        provisioning::issue(database, &administrator, &tenant, &ExtensionId::from("202")).await,
        Err(Error::Conflict(_))
    ));
    test.finish().await.expect("cleanup");
}

// ── the voice bot the operator provides ──────────────────────────────────────────────────────────────

fn deployment_bot(
    endpoint: &str,
    secret: Option<&str>,
) -> siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBotSettings {
    siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBotSettings {
        name: "Receptionist".to_owned(),
        endpoint: endpoint.to_owned(),
        secret: secret.map(siphon_pbx_core::voice_bots::BotSecret::new),
        default_flow_for_new_organisations: None,
        context: None,
        organisations_may_add_bots: None,
        media: None,
    }
}

#[tokio::test]
async fn the_operators_voice_bot_needs_a_secret_once_keeps_it_and_is_recorded_as_the_machines_own()
{
    use siphon_pbx_core::deployment_voice_bot;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);

    // The first time, a secret is required: it serves every organisation's calls.
    match deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot("ws://127.0.0.1:9001/stream", None),
    )
    .await
    {
        Err(Error::Invalid(message)) => assert!(message.contains("needs a secret"), "{message}"),
        other => panic!("a bot every organisation reaches was stored without a secret: {other:?}"),
    }
    assert_eq!(
        deployment_voice_bot::get(database).await.expect("read"),
        None
    );
    // Nor without the master key to seal it under, which is refused by name rather than stored in clear.
    assert!(matches!(
        deployment_voice_bot::set(
            database,
            &operator,
            None,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
            &deployment_bot("ws://127.0.0.1:9001/stream", Some("the-operators-bot-secret")),
        )
        .await,
        Err(Error::Conflict(message)) if message.contains("master key")
    ));

    let stored = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot(
            "ws://127.0.0.1:9001/stream/",
            Some("the-operators-bot-secret"),
        ),
    )
    .await
    .expect("set");
    assert_eq!(stored.endpoint, "ws://127.0.0.1:9001/stream");
    assert_eq!(stored.endpoint_host, "127.0.0.1");
    assert!(stored.has_secret);
    let serialized = serde_json::to_string(&stored).expect("serialize");
    assert!(
        !serialized.contains("the-operators-bot-secret"),
        "the secret came back out: {serialized}"
    );

    // Changed without a secret: the address moves and the secret it had still authenticates its sessions.
    let moved = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot("wss://bot.example.com/stream", None),
    )
    .await
    .expect("moved");
    assert_eq!(
        moved.id, stored.id,
        "the bot keeps its id, which its secret is sealed to"
    );
    match siphon_pbx_core::voice_bots::authentication(database, Some(&key), &tenant, &moved.id)
        .await
        .expect("read")
        .expect("found")
    {
        siphon_pbx_core::voice_bots::BotAuthentication::Secret(secret) => {
            assert!(secret.matches("the-operators-bot-secret"));
        }
        other => panic!("the operator's bot authenticates by its own secret, got {other:?}"),
    }

    // Each change is the machine's own, under the operator, and in no organisation's audit log.
    let entries = audit_entries(database).await;
    let set_entries: Vec<&audit::Entry> = entries
        .iter()
        .filter(|entry| entry.action == "deployment_voice_bot.set")
        .collect();
    assert_eq!(set_entries.len(), 2, "{entries:#?}");
    assert!(
        set_entries
            .iter()
            .all(|entry| entry.organisation_id.is_none()
                && entry.actor_kind == audit::ActorKind::Operator
                && entry.subject == "Receptionist")
    );
    let theirs = audit::list(database, AuditScope::Tenant(&tenant), None, 500)
        .await
        .expect("the organisation's log");
    assert!(
        !theirs
            .iter()
            .any(|entry| entry.action.starts_with("deployment_voice_bot")),
        "an organisation's log carries the operator's bot: {theirs:#?}"
    );

    deployment_voice_bot::delete(database, &operator)
        .await
        .expect("removed");
    assert_eq!(
        deployment_voice_bot::get(database).await.expect("read"),
        None
    );
    assert!(matches!(
        deployment_voice_bot::delete(database, &operator).await,
        Err(Error::NotFound(_))
    ));
    assert!(
        audit_entries(database)
            .await
            .iter()
            .any(|entry| entry.action == "deployment_voice_bot.removed")
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operators_voice_bot_is_no_row_of_any_organisation_and_no_organisation_can_name_it() {
    use siphon_pbx_core::{deployment_voice_bot, voice_bots};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let key = MasterKey::new([0x5a; 32]);
    let provided = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot(
            "ws://127.0.0.1:9001/stream",
            Some("the-operators-bot-secret"),
        ),
    )
    .await
    .expect("set");

    // Every read of the organisation's bots stays empty, and a read by the operator's bot's id is the
    // organisation's not-found.
    assert!(
        voice_bots::list(database, &tenant)
            .await
            .expect("list")
            .is_empty()
    );
    assert!(
        voice_bots::ids(database, &tenant)
            .await
            .expect("ids")
            .is_empty()
    );
    assert!(matches!(
        voice_bots::get(database, &tenant, &provided.id).await,
        Err(Error::NotFound(_))
    ));
    // Nor can the organisation change or delete it through its own bots' writes.
    assert!(matches!(
        voice_bots::update(
            database,
            Actor::User(&administrator),
            &tenant,
            Some(&key),
            false,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
            &provided.id,
            &endpoint_bot("Mine now", "ws://127.0.0.1:9009/stream", None),
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        voice_bots::delete(database, Actor::User(&administrator), &tenant, &provided.id).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("still there")
            .endpoint,
        "ws://127.0.0.1:9001/stream"
    );

    // The positive control: a bot of the organisation's own is in the reads, and the operator's still is
    // not among them.
    let own = voice_bots::create(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &endpoint_bot(
            "Assistant",
            "ws://127.0.0.1:9002/stream",
            Some("the-organisations-secret"),
        ),
    )
    .await
    .expect("the organisation's own bot");
    assert_eq!(
        voice_bots::ids(database, &tenant).await.expect("ids"),
        vec![own.id.clone()]
    );
    assert_eq!(
        voice_bots::list(database, &tenant)
            .await
            .expect("list")
            .len(),
        1
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_block_naming_no_bot_reaches_the_operators_bot_only_while_the_organisation_has_none() {
    use siphon_pbx_core::{deployment_voice_bot, voice_bots};
    use siphon_pbx_flow::directory::{VoiceBotChoice, choose_voice_bot};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let published = |outcome: &PublishOutcome| match outcome {
        PublishOutcome::Published { validation, .. } => Some(validation.issues.len()),
        PublishOutcome::Refused { .. } => None,
    };
    let flow = flows::create(
        database,
        by,
        &tenant,
        "Assistant line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;
    flows::save_draft(
        database,
        &tenant,
        &flow,
        1,
        &voice_flow("Assistant line", "+15550101", None),
    )
    .await
    .expect("save");

    // Nothing anywhere: today's answer, and today's publish-time warning.
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        choose_voice_bot(None, &seen),
        VoiceBotChoice::NothingConfigured
    );
    let outcome = flows::publish(database, by, &tenant, &flow, 2, &seen)
        .await
        .expect("publish");
    assert_eq!(published(&outcome), Some(1), "{outcome:?}");

    // The operator sets a bot: the same block now reaches it, publishes with nothing said, and is reached
    // at the operator's address on the call's own path.
    let provided = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot(
            "ws://127.0.0.1:9001/stream",
            Some("the-operators-bot-secret"),
        ),
    )
    .await
    .expect("set");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        choose_voice_bot(None, &seen),
        VoiceBotChoice::ProvidedByOperator(siphon_pbx_flow::ids::VoiceBotId::from(
            provided.id.as_str()
        ))
    );
    flows::save_draft(
        database,
        &tenant,
        &flow,
        2,
        &voice_flow("Assistant line", "+15550101", None),
    )
    .await
    .expect("save");
    let outcome = flows::publish(database, by, &tenant, &flow, 3, &seen)
        .await
        .expect("publish");
    assert_eq!(published(&outcome), Some(0), "{outcome:?}");
    assert_eq!(
        voice_bots::reach(database, &tenant, &provided.id)
            .await
            .expect("reach"),
        Some(voice_bots::Reached {
            reach: voice_bots::Reach::At(
                voice_bots::Endpoint::parse("ws://127.0.0.1:9001/stream").expect("endpoint")
            ),
            context: siphon_pbx_core::call_context::BotContext::None,
            media: siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
        })
    );

    // The organisation adds a bot of its own: that one wins, as it did before the operator could set one.
    let own = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &endpoint_bot(
            "Assistant",
            "ws://127.0.0.1:9002/stream",
            Some("the-organisations-secret"),
        ),
    )
    .await
    .expect("the organisation's own bot");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        choose_voice_bot(None, &seen),
        VoiceBotChoice::This(siphon_pbx_flow::ids::VoiceBotId::from(own.id.as_str()))
    );

    // And with the organisation's gone and the operator's removed, it is back to nothing.
    voice_bots::delete(database, by, &tenant, &own.id)
        .await
        .expect("deleted");
    deployment_voice_bot::delete(database, &operator)
        .await
        .expect("removed");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        choose_voice_bot(None, &seen),
        VoiceBotChoice::NothingConfigured
    );
    assert_eq!(
        voice_bots::reach(database, &tenant, &provided.id)
            .await
            .expect("reach"),
        None
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operators_bot_and_an_organisations_bot_each_open_only_their_own_sessions() {
    // The credential half of session isolation, at the layer the route asks: which secret is opened for a
    // session minted for this bot. Both ways round, each with its positive control.
    use siphon_pbx_core::{deployment_voice_bot, voice_bots};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let key = MasterKey::new([0x5a; 32]);
    let provided = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot(
            "ws://127.0.0.1:9001/stream",
            Some("the-operators-bot-secret"),
        ),
    )
    .await
    .expect("set");
    let own = voice_bots::create(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(&key),
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &endpoint_bot(
            "Assistant",
            "ws://127.0.0.1:9002/stream",
            Some("the-organisations-secret"),
        ),
    )
    .await
    .expect("the organisation's own bot");
    let secret_of = |authentication: Option<voice_bots::BotAuthentication>| match authentication {
        Some(voice_bots::BotAuthentication::Secret(secret)) => secret,
        other => panic!("expected a secret, got {other:?}"),
    };
    let provided_secret = secret_of(
        voice_bots::authentication(database, Some(&key), &tenant, &provided.id)
            .await
            .expect("read"),
    );
    let own_secret = secret_of(
        voice_bots::authentication(database, Some(&key), &tenant, &own.id)
            .await
            .expect("read"),
    );
    assert!(provided_secret.matches("the-operators-bot-secret"));
    assert!(!provided_secret.matches("the-organisations-secret"));
    assert!(own_secret.matches("the-organisations-secret"));
    assert!(!own_secret.matches("the-operators-bot-secret"));

    // And the seal is bound to the row: the organisation bot's sealed secret moved into the operator's row
    // does not open there, so a value lifted from one cannot stand in for the other.
    let connection = database.get().await.expect("connection");
    connection
        .execute(
            "UPDATE deployment_voice_bot
             SET secret = (SELECT secret FROM voice_bots WHERE id = $1::text::uuid)",
            &[&own.id.as_str()],
        )
        .await
        .expect("moved");
    drop(connection);
    assert!(matches!(
        voice_bots::authentication(database, Some(&key), &tenant, &provided.id).await,
        Err(Error::Corrupt { .. })
    ));
    test.finish().await.expect("cleanup");
}

// ── applying the operator's voice bot from a directory ───────────────────────────────────────────────

/// A voice-bot directory of its own, holding `voice-bot.yaml` naming `endpoint` and a secret file.
fn voice_bot_directory(name: &str, endpoint: &str, secret: &str) -> std::path::PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "siphon-pbx-voice-bot-directory-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("voice-bot directory");
    std::fs::write(
        directory.join(siphon_pbx_core::voice_bot_apply::VOICE_BOT_FILE),
        format!("name: Receptionist\nendpoint: {endpoint}\nsecret_file: secret\n"),
    )
    .expect("voice-bot.yaml");
    std::fs::write(directory.join("secret"), format!("{secret}\n")).expect("secret");
    directory
}

#[tokio::test]
async fn a_voice_bot_applied_from_a_directory_is_written_once_and_then_unchanged_with_nothing_recorded()
 {
    use siphon_pbx_core::deployment_voice_bot;
    use siphon_pbx_core::voice_bot_apply::{self, Mode};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = operators::by_email(database, "operator@example.com")
        .await
        .expect("lookup")
        .expect("the operator");
    let key = MasterKey::new([0x5a; 32]);
    let directory = voice_bot_directory(
        "twice",
        "ws://127.0.0.1:9001/stream",
        "the-operators-bot-secret",
    );
    let applied_entries = || async {
        audit_entries(database)
            .await
            .into_iter()
            .filter(|entry| entry.action == "deployment_voice_bot.set")
            .count()
    };
    let prepared = voice_bot_apply::prepare(
        &directory,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
    )
    .expect("prepared");

    // --check first: says what would change and writes nothing.
    let checked = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Check)
        .await
        .expect("checked");
    assert_eq!(checked.changed, ["name", "endpoint", "secret"]);
    assert!(!checked.written);
    assert_eq!(
        deployment_voice_bot::get(database).await.expect("read"),
        None
    );
    assert_eq!(applied_entries().await, 0);

    let first = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert_eq!(first.changed, ["name", "endpoint", "secret"]);
    assert!(first.written);
    let stored = deployment_voice_bot::get(database)
        .await
        .expect("read")
        .expect("set");
    assert_eq!(stored.endpoint, "ws://127.0.0.1:9001/stream");
    assert_eq!(applied_entries().await, 1);

    // Again, unchanged: nothing written and nothing recorded. The secret is compared by opening the stored
    // one, so the same secret in the file is no change although its sealed form would differ.
    let again = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert!(again.changed.is_empty(), "{:?}", again.changed);
    assert!(!again.written);
    assert_eq!(applied_entries().await, 1);
    let unchanged = deployment_voice_bot::get(database)
        .await
        .expect("read")
        .expect("set");
    assert_eq!(unchanged.updated_at, stored.updated_at);

    // A new secret, and only that, is one change named as such; the old one no longer opens its sessions.
    let rotated = voice_bot_directory(
        "twice",
        "ws://127.0.0.1:9001/stream",
        "a-rotated-operators-secret",
    );
    let prepared = voice_bot_apply::prepare(
        &rotated,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
    )
    .expect("prepared");
    let changed = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert_eq!(changed.changed, ["secret"]);
    assert_eq!(applied_entries().await, 2);
    match siphon_pbx_core::voice_bots::authentication(database, Some(&key), &tenant, &stored.id)
        .await
        .expect("read")
        .expect("found")
    {
        siphon_pbx_core::voice_bots::BotAuthentication::Secret(secret) => {
            assert!(secret.matches("a-rotated-operators-secret"));
            assert!(!secret.matches("the-operators-bot-secret"));
        }
        other => panic!("expected a secret, got {other:?}"),
    }

    // Without the master key nothing can be compared, so nothing is applied, and nothing is written.
    let moved = voice_bot_directory(
        "twice",
        "wss://bot.example.com/stream",
        "a-rotated-operators-secret",
    );
    let prepared = voice_bot_apply::prepare(
        &moved,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
    )
    .expect("prepared");
    assert!(matches!(
        voice_bot_apply::apply(database, &operator, None, &prepared, Mode::Write).await,
        Err(voice_bot_apply::ApplyError::Database(Error::Conflict(message))) if message.contains("master key")
    ));
    assert_eq!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .endpoint,
        "ws://127.0.0.1:9001/stream"
    );
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

// ── whether organisations may add voice bots of their own ────────────────────────────────────────────

/// The operator's bot with `organisations_may_add_bots` as given (`None` keeps what is stored).
async fn set_organisation_bots_allowed(
    database: &siphon_pbx_core::db::Database,
    operator: &SessionOperator,
    key: &MasterKey,
    allowed: Option<bool>,
) -> siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBot {
    siphon_pbx_core::deployment_voice_bot::set(
        database,
        operator,
        Some(key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBotSettings {
            organisations_may_add_bots: allowed,
            ..deployment_bot(
                "ws://127.0.0.1:9001/stream",
                Some("the-operators-bot-secret"),
            )
        },
    )
    .await
    .expect("set the operator's bot")
}

#[tokio::test]
async fn with_organisation_bots_locked_an_organisation_cannot_add_one_and_its_flows_reach_the_operators()
 {
    use siphon_pbx_core::{deployment_voice_bot, voice_bots};
    use siphon_pbx_flow::directory::{VoiceBotChoice, choose_voice_bot};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let key = MasterKey::new([0x5a; 32]);
    let add = |name: &'static str, port: u16| {
        let administrator = &administrator;
        let key = &key;
        let tenant = &tenant;
        async move {
            voice_bots::create(
                database,
                Actor::User(administrator),
                tenant,
                Some(key),
                false,
                &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
                &endpoint_bot(
                    name,
                    &format!("ws://127.0.0.1:{port}/stream"),
                    Some("the-organisations-secret"),
                ),
            )
            .await
        }
    };

    // Set for the first time with the setting left out: on, as every deployment was before it existed.
    let provided = set_organisation_bots_allowed(database, &operator, &key, None).await;
    assert!(provided.organisations_may_add_bots);
    assert!(
        deployment_voice_bot::provided(database)
            .await
            .expect("read")
            .expect("provided")
            .organisations_may_add_bots
    );
    // The positive control: with it on, the organisation adds a bot, and a block naming it reaches it.
    let own = add("Assistant", 9002)
        .await
        .expect("the organisation's own bot");
    let named = Some(siphon_pbx_flow::ids::VoiceBotId::from(own.id.as_str()));
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        choose_voice_bot(named.as_ref(), &seen),
        VoiceBotChoice::This(named.clone().expect("named"))
    );

    // Off: the same block reaches the operator's bot, and adding another bot is refused, naming the setting.
    let locked = set_organisation_bots_allowed(database, &operator, &key, Some(false)).await;
    assert!(!locked.organisations_may_add_bots);
    assert!(
        !deployment_voice_bot::provided(database)
            .await
            .expect("read")
            .expect("provided")
            .organisations_may_add_bots
    );
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert!(!siphon_pbx_flow::directory::Directory::organisations_may_add_bots(&seen));
    assert_eq!(
        choose_voice_bot(named.as_ref(), &seen),
        VoiceBotChoice::ProvidedByOperator(siphon_pbx_flow::ids::VoiceBotId::from(
            provided.id.as_str()
        ))
    );
    match add("After hours", 9003).await {
        Err(Error::OrganisationBotsNotAllowed) => {}
        other => panic!("a bot was added while the operator allows only its own: {other:?}"),
    }
    let message = Error::OrganisationBotsNotAllowed.to_string();
    assert!(
        message.contains("organisations may add their own voice bot"),
        "{message}"
    );
    // The organisation's bot stays stored, unused.
    assert_eq!(
        voice_bots::ids(database, &tenant).await.expect("ids"),
        vec![own.id.clone()]
    );
    // A flow naming it still publishes, with the warning saying where its calls go.
    let flow = flows::create(
        database,
        by,
        &tenant,
        "Assistant line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;
    flows::save_draft(
        database,
        &tenant,
        &flow,
        1,
        &voice_flow("Assistant line", "+15550101", Some(own.id.as_str())),
    )
    .await
    .expect("save");
    match flows::publish(database, by, &tenant, &flow, 2, &seen)
        .await
        .expect("publish")
    {
        PublishOutcome::Published { validation, .. } => assert_eq!(
            validation
                .with_code(siphon_pbx_flow::validate::IssueCode::VoiceBotReplacedByOperators)
                .count(),
            1,
            "{:#?}",
            validation.issues
        ),
        other => panic!("a flow naming the organisation's bot was refused: {other:?}"),
    }
    // Removing the operator's bot is refused while it is the only one allowed: the setting would go with it.
    match deployment_voice_bot::delete(database, &operator).await {
        Err(Error::Conflict(message)) => assert!(
            message.contains("organisations may add their own voice bot"),
            "{message}"
        ),
        other => {
            panic!("the operator's bot was removed while it is the only one allowed: {other:?}")
        }
    }
    // Recorded once, as its own entry.
    let entries = audit_entries(database).await;
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.action == "deployment_voice_bot.organisations_may_add_bots")
            .map(|entry| entry.subject.as_str())
            .collect::<Vec<_>>(),
        vec!["off"]
    );
    // A change that leaves it out keeps it off.
    assert!(
        !set_organisation_bots_allowed(database, &operator, &key, None)
            .await
            .organisations_may_add_bots
    );

    // On again: today's behaviour back, the add accepted and the removal allowed.
    set_organisation_bots_allowed(database, &operator, &key, Some(true)).await;
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        choose_voice_bot(named.as_ref(), &seen),
        VoiceBotChoice::This(named.clone().expect("named"))
    );
    add("After hours", 9003)
        .await
        .expect("a second bot, with the setting on again");
    deployment_voice_bot::delete(database, &operator)
        .await
        .expect("removed, with the setting on");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn organisations_may_add_bots_applied_from_a_directory_is_checked_written_and_then_unchanged()
{
    use siphon_pbx_core::deployment_voice_bot;
    use siphon_pbx_core::voice_bot_apply::{self, Mode};

    let (test, _tenant, _) = set_up().await;
    let database = &test.database;
    let operator = operators::by_email(database, "operator@example.com")
        .await
        .expect("lookup")
        .expect("the operator");
    let key = MasterKey::new([0x5a; 32]);
    let directory = voice_bot_directory(
        "organisation-bots",
        "ws://127.0.0.1:9001/stream",
        "the-operators-bot-secret",
    );
    let prepare = || {
        voice_bot_apply::prepare(
            &directory,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        )
        .expect("prepared")
    };
    // The control: without the key, the bot is set and the setting is on.
    voice_bot_apply::apply(database, &operator, Some(&key), &prepare(), Mode::Write)
        .await
        .expect("applied");
    assert!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .organisations_may_add_bots
    );
    let yaml = directory.join(voice_bot_apply::VOICE_BOT_FILE);
    std::fs::write(
        &yaml,
        "name: Receptionist\nendpoint: ws://127.0.0.1:9001/stream\nsecret_file: secret\norganisations_may_add_bots: false\n",
    )
    .expect("voice-bot.yaml");
    // --check names the change and writes nothing.
    let checked = voice_bot_apply::apply(database, &operator, Some(&key), &prepare(), Mode::Check)
        .await
        .expect("checked");
    assert_eq!(checked.changed, ["organisations_may_add_bots"]);
    assert!(!checked.written);
    assert!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .organisations_may_add_bots
    );
    // Written, it reads back off, exactly as the console's save would leave it.
    let written = voice_bot_apply::apply(database, &operator, Some(&key), &prepare(), Mode::Write)
        .await
        .expect("applied");
    assert_eq!(written.changed, ["organisations_may_add_bots"]);
    assert!(written.written);
    assert!(
        !deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .organisations_may_add_bots
    );
    // And again: unchanged.
    let again = voice_bot_apply::apply(database, &operator, Some(&key), &prepare(), Mode::Write)
        .await
        .expect("applied");
    assert!(again.changed.is_empty(), "{:?}", again.changed);
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

// ── the flow a new organisation can start with ───────────────────────────────────────────────────────

/// The operator's bot, set with `default_flow_for_new_organisations` as given (`None` keeps what is stored).
async fn set_operator_bot(
    database: &siphon_pbx_core::db::Database,
    operator: &SessionOperator,
    key: &MasterKey,
    flow: Option<bool>,
) -> siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBot {
    siphon_pbx_core::deployment_voice_bot::set(
        database,
        operator,
        Some(key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBotSettings {
            default_flow_for_new_organisations: flow,
            ..deployment_bot(
                "ws://127.0.0.1:9001/stream",
                Some("the-operators-bot-secret"),
            )
        },
    )
    .await
    .expect("set the operator's bot")
}

/// What the audit log holds for one organisation, oldest first, as `action` names.
async fn actions_of(database: &siphon_pbx_core::db::Database, tenant: &TenantId) -> Vec<String> {
    let mut entries = audit::list(database, AuditScope::Tenant(tenant), None, 500)
        .await
        .expect("audit log");
    entries.sort_by_key(|entry| entry.id);
    entries.into_iter().map(|entry| entry.action).collect()
}

#[tokio::test]
async fn a_new_organisation_starts_with_no_flow_unless_the_operator_said_otherwise() {
    use siphon_pbx_core::new_organisation_flow;

    let (test, _, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);

    // No bot at all: created exactly as it always was, its creation and its dialling plan recorded and
    // nothing else.
    let bare = tenants::create(database, &operator, &amsterdam("No Bot Office"), &a_plan())
        .await
        .expect("created");
    assert!(
        flows::list(database, &bare)
            .await
            .expect("flows")
            .is_empty()
    );
    assert_eq!(
        actions_of(database, &bare).await,
        ["organisation.created", "organisation.dialling_plan_updated"]
    );

    // A bot, with the setting left as it starts: off. Still nothing.
    let bot = set_operator_bot(database, &operator, &key, None).await;
    assert!(!bot.default_flow_for_new_organisations);
    let off = tenants::create(
        database,
        &operator,
        &amsterdam("Setting Off Office"),
        &a_plan(),
    )
    .await
    .expect("created");
    assert!(flows::list(database, &off).await.expect("flows").is_empty());
    assert_eq!(
        actions_of(database, &off).await,
        ["organisation.created", "organisation.dialling_plan_updated"]
    );
    assert!(
        flows::live_catch_all(database, &off)
            .await
            .expect("read")
            .is_none()
    );

    // The positive control, which is the feature: with the setting on, the next one starts with the flow.
    set_operator_bot(database, &operator, &key, Some(true)).await;
    let on = tenants::create(
        database,
        &operator,
        &amsterdam("Setting On Office"),
        &a_plan(),
    )
    .await
    .expect("created");
    let listed = flows::list(database, &on).await.expect("flows");
    assert_eq!(listed.len(), 1, "{listed:#?}");
    let flow = &listed[0];
    assert_eq!(flow.name, new_organisation_flow::FLOW_NAME);
    // Published, live, claiming the organisation's catch-all and no number, with nothing left in the draft.
    assert_eq!(flow.live_version, Some(1));
    assert_eq!(flow.latest_version, Some(1));
    assert!(flow.catch_all);
    assert!(flow.numbers.is_empty() && flow.ranges.is_empty());
    assert!(!flow.draft_changed);
    let live = flows::live_catch_all(database, &on)
        .await
        .expect("read")
        .expect("the catch-all leads to it");
    assert_eq!(live.flow_id, flow.id);
    assert_eq!(
        live.document,
        new_organisation_flow::document("Setting On Office")
    );
    // Made the way any flow is, so the organisation's own log says so, under the operator who created it.
    assert_eq!(
        actions_of(database, &on).await,
        [
            "organisation.created",
            "organisation.dialling_plan_updated",
            "flow.created",
            "flow.published"
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn turning_the_setting_on_touches_no_organisation_that_already_exists() {
    let (test, existing, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);
    let before_existing =
        tenants::create(database, &operator, &amsterdam("Earlier Office"), &a_plan())
            .await
            .expect("created");
    let flows_before = flows::list(database, &existing).await.expect("flows");
    let actions_before = actions_of(database, &existing).await;

    set_operator_bot(database, &operator, &key, Some(true)).await;

    for tenant in [&existing, &before_existing] {
        assert!(
            flows::live_catch_all(database, tenant)
                .await
                .expect("read")
                .is_none(),
            "an organisation that existed was given the flow"
        );
    }
    assert_eq!(
        flows::list(database, &existing).await.expect("flows"),
        flows_before
    );
    assert!(
        flows::list(database, &before_existing)
            .await
            .expect("flows")
            .is_empty()
    );
    assert_eq!(actions_of(database, &existing).await, actions_before);
    // The positive control: an organisation created after it does get the flow.
    let after = tenants::create(database, &operator, &amsterdam("Later Office"), &a_plan())
        .await
        .expect("created");
    assert!(
        flows::live_catch_all(database, &after)
            .await
            .expect("read")
            .is_some()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_and_its_starting_flow_are_created_together_or_not_at_all() {
    let (test, _, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);
    set_operator_bot(database, &operator, &key, Some(true)).await;
    // Make the flow's insert fail, after the organisation's own insert in the same transaction has succeeded.
    let connection = database.get().await.expect("connection");
    connection
        .batch_execute(
            "CREATE FUNCTION refuse_flows() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN RAISE EXCEPTION 'flows refused for this test'; END $$;
             CREATE TRIGGER refuse_flows BEFORE INSERT ON flows
                 FOR EACH ROW EXECUTE FUNCTION refuse_flows();",
        )
        .await
        .expect("trigger");
    let organisations_before = tenants::list(database).await.expect("organisations").len();
    let audit_before = audit_entries(database).await.len();
    assert!(
        tenants::create(database, &operator, &amsterdam("Half Office"), &a_plan())
            .await
            .is_err(),
        "the organisation was created although its flow could not be"
    );
    // Nothing of it is left: no organisation, and no entry saying one was created.
    let organisations = tenants::list(database).await.expect("organisations");
    assert_eq!(organisations.len(), organisations_before);
    assert!(
        organisations
            .iter()
            .all(|tenant| tenant.organisation.name != "Half Office")
    );
    assert_eq!(audit_entries(database).await.len(), audit_before);

    // The positive control: the same request with the flow's insert allowed creates both.
    connection
        .batch_execute("DROP TRIGGER refuse_flows ON flows; DROP FUNCTION refuse_flows();")
        .await
        .expect("drop trigger");
    drop(connection);
    let whole = tenants::create(database, &operator, &amsterdam("Half Office"), &a_plan())
        .await
        .expect("created");
    assert!(
        flows::live_catch_all(database, &whole)
            .await
            .expect("read")
            .is_some()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn removing_the_operators_bot_takes_the_setting_with_it_and_its_flow_then_hangs_up_at_once() {
    use siphon_pbx_flow::executor::{Command, Outcome};
    use siphon_pbx_flow::sim::{BotAnswer, Scenario, Simulation, simulate};

    let (test, _, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);
    let bot = set_operator_bot(database, &operator, &key, Some(true)).await;
    assert!(bot.default_flow_for_new_organisations);
    let served = tenants::create(database, &operator, &amsterdam("Served Office"), &a_plan())
        .await
        .expect("created");
    let live = flows::live_catch_all(database, &served)
        .await
        .expect("read")
        .expect("the flow");

    let mut scenario: Scenario = serde_json::from_value(json!({
        "start": "2026-10-21T15:28:00Z",
        "caller_number": "+15550142",
        "dialled_number": "+15550177",
    }))
    .expect("scenario");
    scenario.bot = Some(BotAnswer::Finishes { after_ms: 5_000 });
    let run = |directory: &siphon_pbx_flow::directory::StaticDirectory| {
        simulate(
            std::sync::Arc::new(live.document.clone()),
            directory,
            &scenario,
        )
        .expect("simulation")
    };
    let started = |simulation: &Simulation| {
        simulation
            .commands
            .iter()
            .any(|timed| matches!(timed.command, Command::StartVoiceBot { .. }))
    };
    // The positive control, against the directory a live call is given: the bot is reached.
    let reached = run(&siphon_pbx_core::directory::load(database, &served, now())
        .await
        .expect("directory"));
    assert!(started(&reached));
    assert!(
        matches!(&reached.outcome, Outcome::HungUp { node } if node.as_str() == "bot-finished")
    );

    siphon_pbx_core::deployment_voice_bot::delete(database, &operator)
        .await
        .expect("removed");
    // The organisation keeps its flow, live and unchanged; a call through it reaches no bot and ends at once
    // by the unavailable port, rather than waiting on a bot that is not there.
    let still = flows::live_catch_all(database, &served)
        .await
        .expect("read")
        .expect("the flow is kept");
    assert_eq!(still.flow_id, live.flow_id);
    let orphaned = run(&siphon_pbx_core::directory::load(database, &served, now())
        .await
        .expect("directory"));
    assert!(!started(&orphaned));
    assert!(matches!(&orphaned.outcome, Outcome::HungUp { node } if node.as_str() == "no-bot"));
    assert_eq!(orphaned.ended_at, scenario.start);

    // The setting went with the bot: set again, it starts off, and the next organisation has no flow.
    let again = set_operator_bot(database, &operator, &key, None).await;
    assert!(!again.default_flow_for_new_organisations);
    let later = tenants::create(database, &operator, &amsterdam("Later Office"), &a_plan())
        .await
        .expect("created");
    assert!(
        flows::list(database, &later)
            .await
            .expect("flows")
            .is_empty()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_new_organisation_setting_is_recorded_when_it_moves_and_only_then() {
    let (test, _, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);
    let setting_entries = || async {
        audit_entries(database)
            .await
            .into_iter()
            .filter(|entry| {
                entry.action == "deployment_voice_bot.default_flow_for_new_organisations"
            })
            .map(|entry| (entry.subject, entry.organisation_id))
            .collect::<Vec<_>>()
    };
    // Set for the first time, off: nothing moved, so nothing about it is recorded.
    set_operator_bot(database, &operator, &key, Some(false)).await;
    assert!(setting_entries().await.is_empty());
    let on = set_operator_bot(database, &operator, &key, Some(true)).await;
    assert!(on.default_flow_for_new_organisations);
    assert_eq!(setting_entries().await, [("on".to_owned(), None)]);
    // Left out keeps it, and records nothing.
    let kept = set_operator_bot(database, &operator, &key, None).await;
    assert!(kept.default_flow_for_new_organisations);
    assert_eq!(setting_entries().await.len(), 1);
    set_operator_bot(database, &operator, &key, Some(false)).await;
    assert_eq!(setting_entries().await.len(), 2);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn voice_bot_apply_sets_the_new_organisation_setting_and_a_file_without_it_keeps_it() {
    use siphon_pbx_core::deployment_voice_bot;
    use siphon_pbx_core::voice_bot_apply::{self, Mode};

    let (test, _, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);
    let directory = voice_bot_directory(
        "default-flow",
        "ws://127.0.0.1:9001/stream",
        "the-operators-bot-secret",
    );
    let file = directory.join(voice_bot_apply::VOICE_BOT_FILE);
    let base = "name: Receptionist\nendpoint: ws://127.0.0.1:9001/stream\nsecret_file: secret\n";
    let setting = || async {
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .default_flow_for_new_organisations
    };
    let mut applied = Vec::new();
    for text in [
        format!("{base}default_flow_for_new_organisations: true\n"),
        // The same file again: unchanged.
        format!("{base}default_flow_for_new_organisations: true\n"),
        // The key left out keeps the value, so a file written before the setting existed does not turn
        // it off.
        base.to_owned(),
        // And the key turns it off by name.
        format!("{base}default_flow_for_new_organisations: false\n"),
    ] {
        std::fs::write(&file, text).expect("voice-bot.yaml");
        let prepared = voice_bot_apply::prepare(
            &directory,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        )
        .expect("prepared");
        let result =
            voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
                .await
                .expect("applied");
        applied.push((result.changed, setting().await));
    }
    assert_eq!(
        applied,
        [
            (
                vec![
                    "name",
                    "endpoint",
                    "secret",
                    "default_flow_for_new_organisations"
                ],
                true
            ),
            (vec![], true),
            (vec![], true),
            (vec!["default_flow_for_new_organisations"], false),
        ]
    );
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

// ── what a voice bot is told about whose call it is ───────────────────────────────────────────────────

#[tokio::test]
async fn an_organisations_external_reference_is_set_once_unique_and_audited() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("another organisation");

    tenants::set_external_ref(database, &operator, &tenant, Some(" CUST-0042 "))
        .await
        .expect("set");
    assert_eq!(
        tenants::get(database, &tenant)
            .await
            .expect("read")
            .external_ref
            .as_deref(),
        Some("CUST-0042")
    );
    // Another organisation cannot take it: the unique constraint, answered as a conflict naming it.
    match tenants::set_external_ref(database, &operator, &other, Some("CUST-0042")).await {
        Err(Error::Conflict(message)) => assert!(message.contains("CUST-0042"), "{message}"),
        result => panic!("a second organisation took the same reference: {result:?}"),
    }
    // The positive control: the same organisation setting another one of its own is fine.
    tenants::set_external_ref(database, &operator, &other, Some("CUST-0043"))
        .await
        .expect("its own");
    // Refused by the release, and by the table's CHECK behind it.
    assert!(matches!(
        tenants::set_external_ref(database, &operator, &tenant, Some("CUST\u{202e}42")).await,
        Err(Error::Invalid(_))
    ));
    let connection = database.get().await.expect("connection");
    assert!(
        connection
            .execute(
                "UPDATE tenants SET external_ref = 'CUST\t42' WHERE id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await
            .is_err(),
        "the table took a control character"
    );
    assert!(
        connection
            .execute(
                "UPDATE tenants SET external_ref = ' padded' WHERE id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await
            .is_err(),
        "the table took an untrimmed reference"
    );
    drop(connection);

    // Setting the same one again writes nothing. Changing it or clearing it is refused, whoever asks, and
    // leaves it as it was: the set above, on the same organisation, is the control for both.
    tenants::set_external_ref(database, &operator, &tenant, Some("CUST-0042"))
        .await
        .expect("unchanged");
    for refused in [Some("CUST-0044"), None] {
        match tenants::set_external_ref(database, &operator, &tenant, refused).await {
            Err(Error::Conflict(message)) => {
                assert!(message.contains("CUST-0042"), "{message}");
            }
            result => panic!("{refused:?} changed a set reference: {result:?}"),
        }
    }
    assert_eq!(
        tenants::get(database, &tenant)
            .await
            .expect("read")
            .external_ref
            .as_deref(),
        Some("CUST-0042")
    );
    let ours: Vec<(String, String)> = audit_entries(database)
        .await
        .into_iter()
        .filter(|entry| entry.organisation_id.as_ref() == Some(&tenant))
        .filter(|entry| entry.action.starts_with("external_ref."))
        .map(|entry| (entry.action, entry.subject))
        .collect();
    assert_eq!(
        ours,
        vec![("external_ref.set".to_owned(), "CUST-0042".to_owned())],
        "one entry for the set, none for the unchanged write or the refusals"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_provisioned_by_reference_is_created_once_with_every_part_or_not_at_all() {
    use siphon_pbx_core::locale::Locale;
    let (test, _office, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let operator_host = Hostname::parse("pbx.test").unwrap();
    let organisations = || async { tenants::list(database).await.expect("list").len() };
    let before = organisations().await;
    let provision = |reference: &str, hostname: &str, email: &str| tenants::Provision {
        organisation: amsterdam("Example Branch"),
        dialling_plan: a_plan(),
        external_ref: Some(reference.to_owned()),
        hostname: Some(Hostname::parse(hostname).unwrap()),
        sip_domain: Some(Hostname::parse("sip.branch.test").unwrap()),
        ims_domain: Some(Hostname::parse("ims.example.com").unwrap()),
        invite: Some(tenants::NewInvite {
            email: email.to_owned(),
            locale: Some(Locale::Nl),
        }),
    };

    // A part that fails takes the whole organisation with it: a hostname another organisation has, and an
    // invite to an address that is none. Each is checked by the function its own route uses.
    for (label, failing) in [
        (
            "a taken hostname",
            provision("CUST-0100", "office.test", "branch@example.com"),
        ),
        (
            "a bad address",
            provision("CUST-0100", "branch.test", "not an address"),
        ),
    ] {
        assert!(
            tenants::provision(database, &operator, &operator_host, &failing)
                .await
                .is_err(),
            "{label} was provisioned"
        );
        assert_eq!(
            organisations().await,
            before,
            "{label} left an organisation behind"
        );
        assert!(
            tenants::with_external_ref(database, "CUST-0100")
                .await
                .expect("look up")
                .is_none(),
            "{label} left the reference taken"
        );
    }
    // An invite with no hostname to accept it on is refused the same way.
    let mut no_hostname = provision("CUST-0100", "branch.test", "branch@example.com");
    no_hostname.hostname = None;
    assert!(matches!(
        tenants::provision(database, &operator, &operator_host, &no_hostname).await,
        Err(Error::Conflict(_))
    ));
    assert_eq!(organisations().await, before);

    // The same request that succeeds: every part is there.
    let created = provision("CUST-0100", "branch.test", "branch@example.com");
    let tenants::Provisioned::Created { tenant, invite } =
        tenants::provision(database, &operator, &operator_host, &created)
            .await
            .expect("provisioned")
    else {
        panic!("the first provision found an organisation");
    };
    let invite = invite.expect("an invite");
    let record = tenants::get(database, &tenant).await.expect("read");
    assert_eq!(record.external_ref.as_deref(), Some("CUST-0100"));
    assert_eq!(
        record.hostnames,
        vec![Hostname::parse("branch.test").unwrap()]
    );
    assert_eq!(
        record.sip_domain,
        Some(Hostname::parse("sip.branch.test").unwrap())
    );
    assert_eq!(
        record.ims_domain,
        Some(Hostname::parse("ims.example.com").unwrap())
    );
    assert_eq!(
        record.open_invite.map(|open| open.email),
        Some("branch@example.com".to_owned())
    );
    assert_eq!(
        tenants::with_external_ref(database, " CUST-0100 ")
            .await
            .expect("look up")
            .map(|found| found.id),
        Some(tenant.clone())
    );

    // Again, with a different body: the same organisation, untouched, and no second invite.
    let mut different = provision("CUST-0100", "elsewhere.test", "someone@example.com");
    different.organisation = amsterdam("Renamed Branch");
    assert!(matches!(
        tenants::provision(database, &operator, &operator_host, &different).await,
        Ok(tenants::Provisioned::Existing(existing)) if existing == tenant
    ));
    let unchanged = tenants::get(database, &tenant).await.expect("read");
    assert_eq!(unchanged.organisation.name, "Example Branch");
    assert_eq!(unchanged.hostnames, record.hostnames);
    assert_eq!(
        unchanged.open_invite.map(|open| open.email),
        Some("branch@example.com".to_owned())
    );
    assert_eq!(organisations().await, before + 1);

    // Two at once with one reference make one organisation, and both are told which.
    let racing = |reference: &'static str| tenants::Provision {
        organisation: amsterdam("Example Race"),
        dialling_plan: a_plan(),
        external_ref: Some(reference.to_owned()),
        hostname: None,
        sip_domain: None,
        ims_domain: None,
        invite: None,
    };
    let (first, second) = (racing("CUST-0200"), racing("CUST-0200"));
    let (one, two) = tokio::join!(
        tenants::provision(database, &operator, &operator_host, &first),
        tenants::provision(database, &operator, &operator_host, &second),
    );
    let id = |provisioned: tenants::Provisioned| match provisioned {
        tenants::Provisioned::Created { tenant, .. } | tenants::Provisioned::Existing(tenant) => {
            tenant
        }
    };
    let (one, two) = (one.expect("one"), two.expect("two"));
    let created_count = [&one, &two]
        .iter()
        .filter(|provisioned| matches!(provisioned, tenants::Provisioned::Created { .. }))
        .count();
    assert_eq!(created_count, 1, "exactly one of them created it");
    assert_eq!(id(one), id(two));
    assert_eq!(organisations().await, before + 2);

    // The administrator who accepts the invite starts in the language it was issued in.
    let user = invites::accept(
        database,
        &tenant,
        &invite.token,
        &TenantSetup {
            organisation: amsterdam("Example Branch"),
            administrator: InvitedAdministrator {
                name: "Kim Lee".to_owned(),
                password: PASSWORD.to_owned(),
            },
            extensions: None,
        },
    )
    .await
    .expect("accepted");
    let locale: Option<String> = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT locale FROM users WHERE id = $1::text::uuid",
            &[&user.as_str()],
        )
        .await
        .expect("user")
        .get(0);
    assert_eq!(locale.as_deref(), Some("nl"));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_bots_context_is_kept_when_left_out_and_is_not_an_operators_to_change_in_a_view() {
    use siphon_pbx_core::call_context::BotContext;
    use siphon_pbx_core::voice_bots;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let user = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let in_a_view = Actor::Operator(&operator);
    let settings = |context: Option<BotContext>| voice_bots::VoiceBotSettings {
        context,
        ..endpoint_bot("Assistant", "ws://127.0.0.1:9001/stream", None)
    };

    // A new bot is told nothing unless it is created otherwise.
    let bot = voice_bots::create(
        database,
        user,
        &tenant,
        None,
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &settings(None),
    )
    .await
    .expect("created");
    assert_eq!(bot.context, BotContext::None);
    let bot = voice_bots::update(
        database,
        user,
        &tenant,
        None,
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot.id,
        &settings(Some(BotContext::Full)),
    )
    .await
    .expect("widened");
    assert_eq!(bot.context, BotContext::Full);
    let kept = voice_bots::update(
        database,
        user,
        &tenant,
        None,
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot.id,
        &settings(None),
    )
    .await
    .expect("left out");
    assert_eq!(kept.context, BotContext::Full);

    // The operator acting as the organisation: refused a change either way, and refused a new bot told
    // anything, against the row the write locked.
    for context in [BotContext::None, BotContext::Organisation] {
        assert!(matches!(
            voice_bots::update(
                database,
                in_a_view,
                &tenant,
                None,
                false,
                &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
                &bot.id,
                &settings(Some(context))
            )
            .await,
            Err(Error::DisclosureInAView)
        ));
    }
    assert!(matches!(
        voice_bots::create(
            database,
            in_a_view,
            &tenant,
            None,
            false,
            &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
            &voice_bots::VoiceBotSettings {
                name: "Night line".to_owned(),
                ..settings(Some(BotContext::Organisation))
            }
        )
        .await,
        Err(Error::DisclosureInAView)
    ));
    // THE POSITIVE CONTROLS on the same bot: the operator may write it with the setting it has, or leave the
    // setting out, and may create a bot told nothing.
    voice_bots::update(
        database,
        in_a_view,
        &tenant,
        None,
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot.id,
        &settings(Some(BotContext::Full)),
    )
    .await
    .expect("the same setting");
    voice_bots::update(
        database,
        in_a_view,
        &tenant,
        None,
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &bot.id,
        &settings(None),
    )
    .await
    .expect("left out");
    voice_bots::create(
        database,
        in_a_view,
        &tenant,
        None,
        false,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &voice_bots::VoiceBotSettings {
            name: "Night line".to_owned(),
            ..settings(Some(BotContext::None))
        },
    )
    .await
    .expect("a bot told nothing");
    assert_eq!(
        voice_bots::get(database, &tenant, &bot.id)
            .await
            .expect("read")
            .context,
        BotContext::Full
    );
    // What the call's path reads: the bot's setting, beside where it is.
    let reached = voice_bots::reach(database, &tenant, &bot.id)
        .await
        .expect("reach")
        .expect("found");
    assert_eq!(reached.context, BotContext::Full);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operators_bot_is_told_what_the_operator_sets_from_the_console_or_from_a_directory() {
    use siphon_pbx_core::call_context::BotContext;
    use siphon_pbx_core::voice_bot_apply::{self, Mode};
    use siphon_pbx_core::{deployment_voice_bot, voice_bots};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);

    let set = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot(
            "ws://127.0.0.1:9001/stream",
            Some("the-operators-bot-secret"),
        ),
    )
    .await
    .expect("set");
    assert_eq!(set.context, BotContext::None);
    let widened = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBotSettings {
            context: Some(BotContext::Organisation),
            ..deployment_bot("ws://127.0.0.1:9001/stream", None)
        },
    )
    .await
    .expect("widened");
    assert_eq!(widened.context, BotContext::Organisation);
    let kept = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &deployment_bot("ws://127.0.0.1:9001/stream", None),
    )
    .await
    .expect("left out");
    assert_eq!(kept.context, BotContext::Organisation);
    // The organisation's call reaches it with the operator's setting.
    assert_eq!(
        voice_bots::reach(database, &tenant, &set.id)
            .await
            .expect("reach")
            .expect("found")
            .context,
        BotContext::Organisation
    );

    // From a directory: a file that leaves `context` out changes nothing about it.
    let directory = voice_bot_directory(
        "context",
        "ws://127.0.0.1:9001/stream",
        "the-operators-bot-secret",
    );
    let prepared = voice_bot_apply::prepare(
        &directory,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
    )
    .expect("prepared");
    let applied = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert!(applied.changed.is_empty(), "{:?}", applied.changed);
    // One that names it is one change, named as such, and then no change.
    std::fs::write(
        directory.join(voice_bot_apply::VOICE_BOT_FILE),
        "name: Receptionist\nendpoint: ws://127.0.0.1:9001/stream\nsecret_file: secret\ncontext: full\n",
    )
    .expect("voice-bot.yaml");
    let prepared = voice_bot_apply::prepare(
        &directory,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
    )
    .expect("prepared");
    let checked = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Check)
        .await
        .expect("checked");
    assert_eq!(checked.changed, ["context"]);
    assert_eq!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .context,
        BotContext::Organisation,
        "--check wrote"
    );
    let applied = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert_eq!(applied.changed, ["context"]);
    assert_eq!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .context,
        BotContext::Full
    );
    let again = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert!(again.changed.is_empty(), "{:?}", again.changed);
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_bots_media_setting_is_stored_kept_when_left_out_and_read_on_the_calls_path_for_both_tables()
 {
    use siphon_pbx_core::voice_bot_apply::{self, Mode};
    use siphon_pbx_core::voice_bot_media::BotMedia;
    use siphon_pbx_core::{deployment_voice_bot, voice_bots};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let user = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let key = MasterKey::new([0x5a; 32]);
    let none = siphon_pbx_core::voice_bots::PrivateNetworks::none();
    let settings = |media: Option<BotMedia>| voice_bots::VoiceBotSettings {
        media,
        ..endpoint_bot("Assistant", "ws://127.0.0.1:9001/stream", None)
    };

    // An organisation's bot: `engine_turns` unless it is created otherwise, kept when a write leaves it out.
    let bot = voice_bots::create(database, user, &tenant, None, false, &none, &settings(None))
        .await
        .expect("created");
    assert_eq!(bot.media, BotMedia::EngineTurns);
    assert_eq!(bot.media_describes, BotMedia::EngineTurns.describes());
    let bot = voice_bots::update(
        database,
        user,
        &tenant,
        None,
        false,
        &none,
        &bot.id,
        &settings(Some(BotMedia::BotTurns)),
    )
    .await
    .expect("changed");
    assert_eq!(bot.media, BotMedia::BotTurns);
    let kept = voice_bots::update(
        database,
        user,
        &tenant,
        None,
        false,
        &none,
        &bot.id,
        &settings(None),
    )
    .await
    .expect("left out");
    assert_eq!(kept.media, BotMedia::BotTurns);
    // What the call's path reads, beside where the bot is.
    let reached = voice_bots::reach(database, &tenant, &bot.id)
        .await
        .expect("reach")
        .expect("found");
    assert_eq!(reached.media, BotMedia::BotTurns);
    // A bot created with a setting has it from the start.
    let raw = voice_bots::create(
        database,
        user,
        &tenant,
        None,
        false,
        &none,
        &voice_bots::VoiceBotSettings {
            name: "Raw".to_owned(),
            ..settings(Some(BotMedia::Raw))
        },
    )
    .await
    .expect("created raw");
    assert_eq!(raw.media, BotMedia::Raw);
    // A value outside the three is refused by the table too, not only by the type.
    let refused = database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE voice_bots SET media = 'quiet' WHERE id = $1::text::uuid",
            &[&bot.id.as_str()],
        )
        .await;
    assert!(refused.is_err(), "the CHECK let an unknown setting in");

    // The operator's bot, from the console.
    let set = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &none,
        &deployment_bot(
            "ws://127.0.0.1:9001/stream",
            Some("the-operators-bot-secret"),
        ),
    )
    .await
    .expect("set");
    assert_eq!(set.media, BotMedia::EngineTurns);
    let changed = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &none,
        &deployment_voice_bot::DeploymentVoiceBotSettings {
            media: Some(BotMedia::Raw),
            ..deployment_bot("ws://127.0.0.1:9001/stream", None)
        },
    )
    .await
    .expect("changed");
    assert_eq!(changed.media, BotMedia::Raw);
    let kept = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &none,
        &deployment_bot("ws://127.0.0.1:9001/stream", None),
    )
    .await
    .expect("left out");
    assert_eq!(kept.media, BotMedia::Raw);
    // The organisation's call reaches the operator's bot with the operator's setting.
    let elsewhere = siphon_pbx_core::TenantId::new("99999999-9999-4999-8999-999999999999");
    assert_eq!(
        voice_bots::reach(database, &elsewhere, &set.id)
            .await
            .expect("reach")
            .expect("found")
            .media,
        BotMedia::Raw
    );

    // From a directory: a file that leaves `media` out changes nothing about it.
    let directory = voice_bot_directory(
        "media",
        "ws://127.0.0.1:9001/stream",
        "the-operators-bot-secret",
    );
    let prepared = voice_bot_apply::prepare(&directory, &none).expect("prepared");
    let applied = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert!(applied.changed.is_empty(), "{:?}", applied.changed);
    // One that names it is one change, named as such, and then no change.
    std::fs::write(
        directory.join(voice_bot_apply::VOICE_BOT_FILE),
        "name: Receptionist\nendpoint: ws://127.0.0.1:9001/stream\nsecret_file: secret\nmedia: bot_turns\n",
    )
    .expect("voice-bot.yaml");
    let prepared = voice_bot_apply::prepare(&directory, &none).expect("prepared");
    let checked = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Check)
        .await
        .expect("checked");
    assert_eq!(checked.changed, ["media"]);
    assert_eq!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .media,
        BotMedia::Raw,
        "--check wrote"
    );
    let applied = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert_eq!(applied.changed, ["media"]);
    assert_eq!(
        deployment_voice_bot::get(database)
            .await
            .expect("read")
            .expect("set")
            .media,
        BotMedia::BotTurns
    );
    let again = voice_bot_apply::apply(database, &operator, Some(&key), &prepared, Mode::Write)
        .await
        .expect("applied");
    assert!(again.changed.is_empty(), "{:?}", again.changed);
    let _ = std::fs::remove_dir_all(&directory);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_context_reads_the_calling_organisations_own_settings_and_never_another_organisations() {
    use siphon_pbx_core::call_context;
    use siphon_pbx_core::locale::{self, Locale};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let their_own = siphon_pbx_flow::numbers::NumberPlan {
        country_code: "1".to_owned(),
        national_prefix: "1".to_owned(),
        international_prefix: "011".to_owned(),
        emergency_numbers: vec!["911".to_owned()],
        premium_prefixes: Vec::new(),
    };
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &their_own)
        .await
        .expect("another organisation");
    tenants::set_external_ref(database, &operator, &tenant, Some("CUST-0042"))
        .await
        .expect("ours");
    tenants::set_external_ref(database, &operator, &other, Some("CUST-0099"))
        .await
        .expect("theirs");
    locale::set_organisation_default(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(Locale::Nl),
    )
    .await
    .expect("language");
    let plan = siphon_pbx_flow::numbers::NumberPlan {
        country_code: "99".to_owned(),
        national_prefix: "0".to_owned(),
        international_prefix: "00".to_owned(),
        emergency_numbers: Vec::new(),
        premium_prefixes: Vec::new(),
    };
    siphon_pbx_core::organisation::set_dialling_plan(
        database,
        Actor::User(&administrator),
        &tenant,
        &plan,
    )
    .await
    .expect("plan");

    let connection = database.get().await.expect("connection");
    let (ours, our_plan) = call_context::organisation(&*connection, &tenant)
        .await
        .expect("ours");
    assert_eq!(ours.id, tenant);
    assert_eq!(ours.name, "Example Office");
    assert_eq!(ours.external_ref.as_deref(), Some("CUST-0042"));
    assert_eq!(ours.time_zone, "Europe/Amsterdam");
    assert_eq!(ours.locale, Some(Locale::Nl));
    assert_eq!(our_plan, Some(plan));
    // The other organisation's, asked for by its own id, is its own: nothing of the first leaks into it.
    let (theirs, their_plan) = call_context::organisation(&*connection, &other)
        .await
        .expect("theirs");
    assert_eq!(theirs.id, other);
    assert_eq!(theirs.name, "Other Office");
    assert_eq!(theirs.external_ref.as_deref(), Some("CUST-0099"));
    assert_eq!(theirs.locale, None);
    assert_eq!(their_plan, Some(their_own));
    assert!(matches!(
        call_context::organisation(&*connection, &TenantId::new("not-a-uuid")).await,
        Err(Error::NotFound(_))
    ));
    drop(connection);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_trunk_a_call_came_over_is_exactly_one_of_the_calling_organisations_own() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("another organisation");
    let carrier: std::net::IpAddr = "203.0.113.9".parse().expect("address");
    let hosts = siphon_pbx_core::trunk_hosts::TrunkHosts::default();
    // Every name resolved and none of them here, so the database is the whole answer.
    hosts.install(siphon_pbx_core::trunk_hosts::Resolved::new(now(), [], 0));

    let ours = trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        None,
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            ..ip_trunk("Carrier", &[])
        },
    )
    .await
    .expect("our trunk");
    // Another organisation buying from the same carrier, at the same address.
    let other_admin_trunk = trunks::create(
        database,
        Actor::Operator(&operator),
        &other,
        None,
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            ..ip_trunk("Their carrier", &[])
        },
    )
    .await
    .expect("their trunk")
    .id
    .as_str()
    .to_owned();

    let found = trunks::of_organisation_at(database, &hosts, &tenant, carrier, now())
        .await
        .expect("looked up");
    assert_eq!(found, Some((ours.id.clone(), "Carrier".to_owned())));
    // Each organisation is told its own trunk, never the other's.
    let found = trunks::of_organisation_at(database, &hosts, &other, carrier, now())
        .await
        .expect("looked up");
    assert_eq!(
        found.map(|(id, _)| id.as_str().to_owned()),
        Some(other_admin_trunk)
    );
    // Nobody's trunk at another address.
    assert_eq!(
        trunks::of_organisation_at(
            database,
            &hosts,
            &tenant,
            "198.51.100.1".parse().expect("address"),
            now()
        )
        .await
        .expect("looked up"),
        None
    );
    // A second trunk of ours at the same address says nothing about which carried the call.
    trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        None,
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            ..ip_trunk("Second carrier", &[])
        },
    )
    .await
    .expect("a second trunk");
    assert_eq!(
        trunks::of_organisation_at(database, &hosts, &tenant, carrier, now())
            .await
            .expect("looked up"),
        None
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_unresolved_name_withholds_the_trunk_only_from_an_organisation_with_a_trunk_known_by_name()
 {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let carrier: std::net::IpAddr = "203.0.113.9".parse().expect("address");
    // No sweep has finished: nothing is known about any name.
    let hosts = siphon_pbx_core::trunk_hosts::TrunkHosts::default();
    let ours = trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        None,
        &TrunkSettings {
            host: "203.0.113.9".to_owned(),
            ..ip_trunk("Carrier", &[])
        },
    )
    .await
    .expect("our trunk");
    // Only trunks at addresses: the database is the whole answer even before a sweep.
    assert_eq!(
        trunks::of_organisation_at(database, &hosts, &tenant, carrier, now())
            .await
            .expect("looked up"),
        Some((ours.id.clone(), "Carrier".to_owned()))
    );
    // A trunk known by a name could be a second one here, so nothing is said until it is resolved.
    trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        None,
        &TrunkSettings {
            host: "carrier.example.com".to_owned(),
            ..ip_trunk("By name", &[])
        },
    )
    .await
    .expect("a trunk known by name");
    assert_eq!(
        trunks::of_organisation_at(database, &hosts, &tenant, carrier, now())
            .await
            .expect("looked up"),
        None
    );
    // Once every name is resolved and none is here, the answer comes back.
    hosts.install(siphon_pbx_core::trunk_hosts::Resolved::new(now(), [], 0));
    assert_eq!(
        trunks::of_organisation_at(database, &hosts, &tenant, carrier, now())
            .await
            .expect("looked up"),
        Some((ours.id, "Carrier".to_owned()))
    );
    test.finish().await.expect("cleanup");
}

/// **An IMS line shows which of its devices are registered, from the S-CSCF's third-party REGISTERs.**
///
/// The mobile and the desk phone register under the line's one public identity and are told apart by the
/// private identity each registered with. A refresh keeps a device; a device whose refresh never comes reads
/// as expired once its time is up, with nothing having to run; `Expires: 0` ends the whole registration.
/// Another organisation's lines see none of it, and unbinding the line takes the state with it.
#[tokio::test]
async fn an_ims_lines_devices_register_expire_and_deregister_as_the_s_cscf_reports() {
    use siphon_pbx_core::ims_lines::{self, NewImsLine};
    use siphon_pbx_core::ims_registrations::{self, Change, DeviceChange, DeviceKind, DeviceState};
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    ims_lines::bind(
        database,
        &operator,
        &tenant,
        "201",
        &NewImsLine {
            impu: "sip:+15550101@ims.example.test".to_owned(),
            msisdn: None,
            desk_impi: None,
        },
    )
    .await
    .expect("bind");
    let device =
        |name: &str, identity: &str, access: Option<&str>, expires_secs: u32| DeviceChange {
            device: name.to_owned(),
            contact: format!("sip:{name}@192.0.2.10:5060"),
            private_identity: Some(identity.to_owned()),
            access: access.map(str::to_owned),
            expires_secs,
        };
    let mobile = device(
        "urn:gsma:imei:35-209900-176148-1",
        "001010000000001@ims.example.test",
        Some("3GPP-E-UTRAN-FDD"),
        600,
    );
    // The derived desk identity, which is the line's desk identity when none was named.
    let desk = device("urn:uuid:desk", "+15550101@ims.example.test", None, 600);

    // Before anything is told, the line is listed with no device.
    let lines = ims_registrations::list(database, &tenant)
        .await
        .expect("list");
    assert_eq!(lines.len(), 1);
    assert!(!lines[0].registered && lines[0].devices.is_empty());

    for registered in [&mobile, &desk] {
        ims_registrations::record(
            database,
            &tenant,
            "201",
            &Change::Devices(vec![registered.clone()]),
        )
        .await
        .expect("record");
    }
    let lines = ims_registrations::list(database, &tenant)
        .await
        .expect("list");
    assert!(lines[0].registered);
    assert_eq!(lines[0].impu, "sip:+15550101@ims.example.test");
    let kinds: Vec<(Option<DeviceKind>, DeviceState, Option<&str>)> = lines[0]
        .devices
        .iter()
        .map(|device| (device.kind, device.state, device.access.as_deref()))
        .collect();
    assert_eq!(
        kinds,
        [
            (Some(DeviceKind::Desk), DeviceState::Registered, None),
            (
                Some(DeviceKind::Mobile),
                DeviceState::Registered,
                Some("3GPP-E-UTRAN-FDD")
            ),
        ]
    );

    // The mobile's refresh without an access type keeps the one it had.
    ims_registrations::record(
        database,
        &tenant,
        "201",
        &Change::Devices(vec![DeviceChange {
            access: None,
            ..mobile.clone()
        }]),
    )
    .await
    .expect("refresh");
    let lines = ims_registrations::list(database, &tenant)
        .await
        .expect("list");
    let refreshed = lines[0]
        .devices
        .iter()
        .find(|device| device.kind == Some(DeviceKind::Mobile))
        .expect("the mobile");
    assert_eq!(refreshed.access.as_deref(), Some("3GPP-E-UTRAN-FDD"));
    assert_eq!(lines[0].devices.len(), 2);

    // The desk phone's time runs out without a refresh: expired on time, and the mobile still registered.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE ims_registrations SET expires_at = now() - interval '1 second'
             WHERE device = 'urn:uuid:desk'",
            &[],
        )
        .await
        .expect("lapse");
    let lines = ims_registrations::list(database, &tenant)
        .await
        .expect("list");
    let states: Vec<DeviceState> = lines[0].devices.iter().map(|device| device.state).collect();
    assert!(states.contains(&DeviceState::Expired), "{states:?}");
    assert!(states.contains(&DeviceState::Registered), "{states:?}");
    assert!(lines[0].registered);

    // A device the user's de-REGISTER names alone goes; the other stays.
    ims_registrations::record(
        database,
        &tenant,
        "201",
        &Change::Devices(vec![DeviceChange {
            expires_secs: 0,
            ..desk.clone()
        }]),
    )
    .await
    .expect("one device deregistered");
    let lines = ims_registrations::list(database, &tenant)
        .await
        .expect("list");
    assert!(lines[0].registered);
    assert!(
        lines[0]
            .devices
            .iter()
            .any(|device| device.kind == Some(DeviceKind::Desk)
                && device.state == DeviceState::Deregistered)
    );

    // Expires 0 ends the registration: every device of the line.
    ims_registrations::record(database, &tenant, "201", &Change::AllDeregistered)
        .await
        .expect("all deregistered");
    let lines = ims_registrations::list(database, &tenant)
        .await
        .expect("list");
    assert!(!lines[0].registered);
    assert!(
        lines[0]
            .devices
            .iter()
            .all(|device| device.state == DeviceState::Deregistered)
    );

    // Another organisation sees none of it.
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    assert!(
        ims_registrations::list(database, &other)
            .await
            .expect("list")
            .is_empty()
    );

    // Nothing is pruned that still matters; a day after it stopped mattering, it is.
    assert_eq!(ims_registrations::prune(database).await.expect("prune"), 0);
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE ims_registrations SET expires_at = now() - interval '2 days',
                                          updated_at = now() - interval '2 days'",
            &[],
        )
        .await
        .expect("age");
    assert_eq!(ims_registrations::prune(database).await.expect("prune"), 2);

    // Unbinding the line takes its state with it.
    ims_registrations::record(
        database,
        &tenant,
        "201",
        &Change::Devices(vec![mobile.clone()]),
    )
    .await
    .expect("record");
    ims_lines::unbind(database, &operator, &tenant, "201")
        .await
        .expect("unbind");
    let left: i64 = database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT count(*) FROM ims_registrations", &[])
        .await
        .expect("count")
        .get(0);
    assert_eq!(left, 0);
    test.finish().await.expect("cleanup");
}

// ── calls placed through the API ─────────────────────────────────────────────────────────────────────

/// A finished call placed through the API, for `tenant`.
fn placed_call(tenant: &TenantId, sip_call_id: &str) -> CallRecord {
    let now = now();
    CallRecord {
        tenant: tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: String::new(),
        caller_name: String::new(),
        caller_extension: None,
        flow_id: None,
        flow_version: 0,
        started_at: now,
        ended_at: now,
        final_code: Some(200),
        outcome: Outcome::DialledOut {
            number: "+15550100".to_owned(),
        },
        trace: Vec::new(),
        legs: Vec::new(),
    }
}

#[tokio::test]
async fn a_call_placed_through_the_api_is_kept_with_its_token_and_trunk_and_read_back_only_by_that_token()
 {
    use siphon_pbx_core::calls::Origination;
    use siphon_pbx_core::originate;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("organisation");

    // The scope is one the store accepts and the token reads back with.
    let issued = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("Backend", vec![Scope::CallsOriginate], None),
    )
    .await
    .expect("a token that may place calls");
    let grant = api_tokens::authenticate(database, &tenant, &issued.token)
        .await
        .expect("authenticate")
        .expect("a token of the organisation");
    assert_eq!(grant.scopes, vec![Scope::CallsOriginate]);
    let second = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("Another", vec![Scope::CallsOriginate], None),
    )
    .await
    .expect("token");
    let theirs = api_tokens::issue(
        database,
        Actor::Operator(&operator),
        &other,
        &new_token("Theirs", vec![Scope::CallsOriginate], None),
    )
    .await
    .expect("their token");
    let trunk = trunks::create(database, by, &tenant, None, &ip_trunk("Carrier", &[]))
        .await
        .expect("trunk");
    let their_trunk = trunks::create(
        database,
        Actor::Operator(&operator),
        &other,
        None,
        &ip_trunk("Their carrier", &["203.0.113.0/24"]),
    )
    .await
    .expect("their trunk");

    let id = originate::new_call_id().expect("id");
    let written = calls::record_originated(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &placed_call(&tenant, "placed-1@siphon"),
        &Origination {
            id: id.clone(),
            token: grant.id.clone(),
            token_name: grant.name.clone(),
            trunk: Some(trunk.id.as_str().to_owned()),
        },
    )
    .await
    .expect("recorded");
    assert_eq!(
        written, id,
        "written under the id the request was answered with"
    );

    let read = calls::placed_by(database, &tenant, &grant.id, &id)
        .await
        .expect("the token reads its own call");
    assert_eq!(read.origin, "api");
    assert_eq!(
        read.api_token
            .as_ref()
            .map(|token| (token.id.clone(), token.name.clone())),
        Some((Some(grant.id.as_str().to_owned()), "Backend".to_owned()))
    );
    assert_eq!(read.trunk_id.as_deref(), Some(trunk.id.as_str()));
    assert_eq!(read.trunk_name.as_deref(), Some("Carrier"));
    // Another token of the same organisation, and the right token asked on another organisation's behalf,
    // find nothing: a token reads back what it placed and nothing else.
    for (asking_for, token) in [(&tenant, &second.details.id), (&other, &grant.id)] {
        assert!(matches!(
            calls::placed_by(database, asking_for, token, &id).await,
            Err(Error::NotFound(_))
        ));
    }
    // And an ordinary call says it arrived over SIP.
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &placed_call(&tenant, "inbound-1@siphon"),
    )
    .await
    .expect("an ordinary call");
    let listed = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "inbound-1@siphon",
    )
    .await
    .expect("read");
    assert_eq!(listed[0].origin, "sip");
    assert!(listed[0].api_token.is_none() && listed[0].trunk_id.is_none());

    // A record naming another organisation's token and trunk keeps neither reference: the name is kept as
    // written, but nothing of this organisation's points at another's.
    let crossed = originate::new_call_id().expect("id");
    calls::record_originated(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &placed_call(&tenant, "placed-2@siphon"),
        &Origination {
            id: crossed.clone(),
            token: theirs.details.id.clone(),
            token_name: "Theirs".to_owned(),
            trunk: Some(their_trunk.id.as_str().to_owned()),
        },
    )
    .await
    .expect("recorded");
    let crossed = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "placed-2@siphon",
    )
    .await
    .expect("read");
    assert_eq!(crossed[0].origin, "api");
    assert_eq!(
        crossed[0]
            .api_token
            .as_ref()
            .and_then(|token| token.id.clone()),
        None
    );
    assert_eq!(crossed[0].trunk_id, None);

    // Revoking the token leaves the record saying who asked.
    api_tokens::revoke(database, by, &tenant, &grant.id)
        .await
        .expect("revoke");
    let kept = calls::by_sip_call_id(
        database,
        &Viewer::Everything(tenant.clone()),
        "placed-1@siphon",
    )
    .await
    .expect("read");
    assert_eq!(
        kept[0]
            .api_token
            .as_ref()
            .map(|token| (token.id.clone(), token.name.clone())),
        Some((None, "Backend".to_owned()))
    );

    // An id that is not one cannot be written under.
    assert!(matches!(
        calls::record_originated(
            database,
            &siphon_pbx_core::instances::NodeId::default(),
            &placed_call(&tenant, "placed-3@siphon"),
            &Origination {
                id: "not-a-uuid".to_owned(),
                token: second.details.id.clone(),
                token_name: "Another".to_owned(),
                trunk: None,
            },
        )
        .await,
        Err(Error::Invalid(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_placed_through_the_api_is_audited_with_its_token_under_an_actor_any_release_reads()
{
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let operator = the_operator(&test).await;
    let issued = api_tokens::issue(
        database,
        Actor::User(&administrator),
        &tenant,
        &new_token("Backend", vec![Scope::CallsOriginate], None),
    )
    .await
    .expect("token");
    // A token an operator issued while acting as the organisation names no account of the organisation.
    let by_the_operator = api_tokens::issue(
        database,
        Actor::Operator(&operator),
        &tenant,
        &new_token("Set up by the operator", vec![Scope::CallsOriginate], None),
    )
    .await
    .expect("token");
    for (issued, subject) in [(&issued, "first"), (&by_the_operator, "second")] {
        let grant = api_tokens::authenticate(database, &tenant, &issued.token)
            .await
            .expect("authenticate")
            .expect("grant");
        audit::record_token_action(database, &tenant, &grant, "call.originated", subject)
            .await
            .expect("audited");
    }
    let log = audit::list(database, AuditScope::Tenant(&tenant), None, 2)
        .await
        .expect("the audit log reads back");
    // Newest first. The operator's token has no issuer in the organisation, so it is the actor itself.
    assert_eq!(
        (
            log[0].action.as_str(),
            log[0].subject.as_str(),
            log[0].actor.as_str()
        ),
        ("call.originated", "second", "Set up by the operator")
    );
    assert_eq!(log[0].token.as_deref(), Some("Set up by the operator"));
    // The administrator's token is recorded under the administrator, with the token beside them.
    assert_eq!(
        (log[1].subject.as_str(), log[1].actor.as_str()),
        ("first", "Alex Morgan")
    );
    assert_eq!(log[1].token.as_deref(), Some("Backend"));
    // **Both under a kind of actor the release before this one reads**, which is what keeps the audit page of
    // an older instance working: its reader refuses any other kind as a corrupt entry.
    let connection = database.get().await.expect("connection");
    let kinds: Vec<String> = connection
        .query(
            "SELECT actor_kind FROM audit_log WHERE action = 'call.originated' ORDER BY id",
            &[],
        )
        .await
        .expect("kinds")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(kinds, vec!["user", "user"]);
    // And the database refuses a kind nobody reads, so none can be written by mistake.
    assert!(
        connection
            .execute(
                "INSERT INTO audit_log (tenant_id, actor_kind, actor_id, actor_name, action, subject)
                 VALUES ($1::text::uuid, 'api_token', gen_random_uuid(), 'x', 'call.originated', 'x')",
                &[&tenant.as_str()],
            )
            .await
            .is_err()
    );
    drop(connection);
    test.finish().await.expect("cleanup");
}

/// What a release does with a token whose scope it does not know, which is what the release before 0059
/// meets in a `calls:originate` token.
///
/// **Read with this release's own code, not a model of the older one.** The two read a token identically —
/// the same SQL, and the same closed enum that refuses a value it does not know — and differ only in which
/// values that enum holds. So a scope *this* release does not know, written past the CHECK, puts this code
/// exactly where the older release stands with `calls:originate`.
///
/// What it shows: **the organisation's whole token list fails**, not only that token's row, and that token
/// is refused as corrupt rather than as unknown; while the organisation's other tokens still authenticate
/// and another organisation's list is untouched. The list failing is what makes 0059 contracting.
#[tokio::test]
async fn a_scope_a_release_does_not_know_fails_its_organisations_whole_token_list() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("organisation");
    let kept = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("Kept", vec![Scope::FlowsRead], None),
    )
    .await
    .expect("token");
    let later = api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("From a later release", vec![Scope::FlowsRead], None),
    )
    .await
    .expect("token");
    api_tokens::issue(
        database,
        Actor::Operator(&operator),
        &other,
        &new_token("Theirs", vec![Scope::FlowsRead], None),
    )
    .await
    .expect("their token");

    // The control: before any token carries an unknown scope, the list reads and both tokens authenticate.
    assert_eq!(
        api_tokens::list(database, &tenant)
            .await
            .expect("list")
            .len(),
        2
    );
    for token in [&kept.token, &later.token] {
        assert!(
            api_tokens::authenticate(database, &tenant, token)
                .await
                .expect("authenticate")
                .is_some()
        );
    }

    {
        let connection = database.get().await.expect("connection");
        connection
            .batch_execute("ALTER TABLE api_tokens DROP CONSTRAINT api_tokens_scopes_check")
            .await
            .expect("the check lifted, as a later release widens it");
        connection
            .execute(
                "UPDATE api_tokens SET scopes = ARRAY['a-scope-of-a-later-release']
                 WHERE id = $1::text::uuid",
                &[&later.details.id.as_str()],
            )
            .await
            .expect("a scope this release does not know");
    }

    // The whole list fails, the token this release can read included.
    assert!(
        matches!(
            api_tokens::list(database, &tenant).await,
            Err(Error::Corrupt { .. })
        ),
        "one unknown scope fails the organisation's whole token list"
    );
    // That token is refused as corrupt, which the API answers 500, rather than as an unknown token.
    assert!(matches!(
        api_tokens::authenticate(database, &tenant, &later.token).await,
        Err(Error::Corrupt { .. })
    ));
    // The organisation's other tokens still authenticate: authentication reads only the token presented.
    assert!(
        api_tokens::authenticate(database, &tenant, &kept.token)
            .await
            .expect("authenticate")
            .is_some()
    );
    // And another organisation's list never reads the row at all.
    assert_eq!(
        api_tokens::list(database, &other)
            .await
            .expect("their list")
            .len(),
        1
    );
    test.finish().await.expect("cleanup");
}

// ── disabling and deleting an organisation ───────────────────────────────────────────────────────────

/// Row counts of every table in the schema, by the organisation a row names: `(table, rows naming
/// `tenant`, rows naming anything else or nothing)`. A table with no `tenant_id` column counts every row as
/// the second. Partitions are read through their parent, which is the table every query uses.
async fn rows_by_table(
    database: &siphon_pbx_core::db::Database,
    tenant: &TenantId,
) -> std::collections::BTreeMap<String, (i64, i64)> {
    let connection = database.get().await.expect("connection");
    let tables: Vec<(String, bool)> = connection
        .query(
            "SELECT c.relname,
                    EXISTS (SELECT 1 FROM pg_attribute a
                            WHERE a.attrelid = c.oid AND a.attname = 'tenant_id' AND NOT a.attisdropped)
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition
             ORDER BY c.relname",
            &[],
        )
        .await
        .expect("tables")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    let mut counts = std::collections::BTreeMap::new();
    for (table, has_tenant) in tables {
        // The organisations themselves are keyed by their own id.
        let column = if table == "tenants" {
            "id"
        } else {
            "tenant_id"
        };
        let row = if has_tenant || table == "tenants" {
            connection
                .query_one(
                    &format!(
                        "SELECT count(*) FILTER (WHERE {column} = $1::text::uuid),
                                count(*) FILTER (WHERE {column} IS DISTINCT FROM $1::text::uuid)
                         FROM \"{table}\""
                    ),
                    &[&tenant.as_str()],
                )
                .await
        } else {
            connection
                .query_one(&format!("SELECT 0::bigint, count(*) FROM \"{table}\""), &[])
                .await
        }
        .expect("count");
        counts.insert(table, (row.get(0), row.get(1)));
    }
    counts
}

#[tokio::test]
async fn an_organisation_is_disabled_and_enabled_idempotently_and_its_data_is_kept() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let before = rows_by_table(database, &tenant).await;
    assert!(!tenants::is_disabled(database, &tenant).await.expect("read"));
    assert_eq!(
        tenants::get(database, &tenant)
            .await
            .expect("read")
            .disabled_at,
        None
    );

    assert_eq!(
        tenants::disable(database, &operator, &tenant)
            .await
            .expect("disable"),
        tenants::Switched::Changed
    );
    assert!(tenants::is_disabled(database, &tenant).await.expect("read"));
    let disabled_at = tenants::get(database, &tenant)
        .await
        .expect("read")
        .disabled_at
        .expect("a disabled organisation says since when");
    // Again: nothing changes, not even the instant.
    assert_eq!(
        tenants::disable(database, &operator, &tenant)
            .await
            .expect("disable again"),
        tenants::Switched::Unchanged
    );
    assert_eq!(
        tenants::get(database, &tenant)
            .await
            .expect("read")
            .disabled_at,
        Some(disabled_at)
    );
    // Its data is all still there: every table holds what it held, the audit log aside.
    let disabled = rows_by_table(database, &tenant).await;
    for (table, counts) in &before {
        if table != "audit_log" {
            assert_eq!(disabled.get(table), Some(counts), "{table} changed");
        }
    }

    assert_eq!(
        tenants::enable(database, &operator, &tenant)
            .await
            .expect("enable"),
        tenants::Switched::Changed
    );
    assert_eq!(
        tenants::enable(database, &operator, &tenant)
            .await
            .expect("enable again"),
        tenants::Switched::Unchanged
    );
    assert!(!tenants::is_disabled(database, &tenant).await.expect("read"));

    let ours: Vec<(String, String)> = audit_entries(database)
        .await
        .into_iter()
        .filter(|entry| entry.organisation_id.as_ref() == Some(&tenant))
        .filter(|entry| {
            entry.action.starts_with("organisation.")
                && entry.action != "organisation.created"
                && entry.action != "organisation.dialling_plan_updated"
        })
        .map(|entry| (entry.action, entry.subject))
        .collect();
    assert_eq!(
        ours,
        vec![
            (
                "organisation.enabled".to_owned(),
                "Example Office".to_owned()
            ),
            (
                "organisation.disabled".to_owned(),
                "Example Office".to_owned()
            ),
        ],
        "one entry each, newest first; none for the repeats"
    );
    // An organisation that does not exist is not found, and is not disabled.
    let nobody = TenantId::new("00000000-0000-4000-8000-000000000000");
    assert!(matches!(
        tenants::disable(database, &operator, &nobody).await,
        Err(Error::NotFound(_))
    ));
    assert!(!tenants::is_disabled(database, &nobody).await.expect("read"));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_deleted_organisation_takes_every_row_of_its_own_and_nothing_else() {
    let (test, office, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let operator_host = Hostname::parse("pbx.test").unwrap();

    // The organisation to delete, provisioned under an external reference and set up by its administrator
    // with extensions, then given one of nearly everything an organisation can have, including the two
    // references that are RESTRICT (a feature code's toggle and its confirmation prompt) and the ones
    // between its own tables that are left at no action.
    let provision = |name: &str| tenants::Provision {
        organisation: amsterdam(name),
        dialling_plan: a_plan(),
        external_ref: Some("CUST-0900".to_owned()),
        hostname: Some(Hostname::parse("doomed.test").unwrap()),
        sip_domain: Some(Hostname::parse("sip.doomed.test").unwrap()),
        ims_domain: None,
        invite: Some(tenants::NewInvite {
            email: "admin@example.com".to_owned(),
            locale: None,
        }),
    };
    let tenants::Provisioned::Created { tenant, invite } = tenants::provision(
        database,
        &operator,
        &operator_host,
        &provision("Doomed Office"),
    )
    .await
    .expect("provisioned") else {
        panic!("the reference was taken");
    };
    invites::accept(
        database,
        &tenant,
        &invite.expect("an invite").token,
        &TenantSetup {
            organisation: amsterdam("Doomed Office"),
            administrator: InvitedAdministrator {
                name: "Kim Lee".to_owned(),
                password: PASSWORD.to_owned(),
            },
            extensions: Some(ExtensionRange {
                first: "201".to_owned(),
                count: 3,
                names: vec!["Kim Lee".to_owned()],
            }),
        },
    )
    .await
    .expect("accepted");
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let prompt = prompts::create(database, by, &tenant, "Done", &wav(1000))
        .await
        .expect("prompt");
    let night = toggles::create(
        database,
        by,
        &tenant,
        &ToggleSettings {
            name: "Night service".to_owned(),
            on: false,
        },
    )
    .await
    .expect("toggle");
    feature_codes::create(
        database,
        by,
        &tenant,
        &FeatureCodeSettings {
            code: "*72".to_owned(),
            name: "Night service on".to_owned(),
            action: FeatureAction::SetToggle {
                toggle: night.id.clone(),
                state: ToggleSetting::On,
            },
            confirmation: Some(prompt.id.clone()),
        },
    )
    .await
    .expect("feature code");
    api_tokens::issue(
        database,
        by,
        &tenant,
        &new_token("Builder", vec![Scope::FlowsRead], None),
    )
    .await
    .expect("token");
    let flow = publish_claiming(
        &test,
        &tenant,
        by,
        "Main line",
        Inbound {
            numbers: vec!["+15550190".to_owned()],
            ..Inbound::default()
        },
    )
    .await
    .expect("published");
    let trunk = trunks::create(database, by, &tenant, None, &ip_trunk("Carrier", &[]))
        .await
        .expect("trunk")
        .id;
    let at: jiff::Timestamp = "2026-10-01T09:00:00Z".parse().expect("timestamp");
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &CallRecord {
            tenant: tenant.clone(),
            sip_call_id: "doomed-1@example.invalid".to_owned(),
            dialled_number: "+15550190".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: Some(flow.clone()),
            flow_version: 1,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: Outcome::HungUp {
                node: NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("call");
    siphon_pbx_core::access_rules::add(
        database,
        by,
        &tenant,
        &siphon_pbx_core::access_rules::NewAccessRule {
            action: siphon_pbx_core::access_rules::RuleAction::Deny,
            network: "198.51.100.0/24".to_owned(),
            note: "the guest network".to_owned(),
        },
        "192.0.2.10".parse().expect("address"),
    )
    .await
    .expect("access rule");
    let before = rows_by_table(database, &tenant).await;
    let held: Vec<&String> = before
        .iter()
        .filter(|(_, (ours, _))| *ours > 0)
        .map(|(table, _)| table)
        .collect();
    // A positive control on the inventory: the organisation really has rows across the schema, so "none
    // left" below is not vacuous.
    for table in [
        "users",
        "sessions",
        "extensions",
        "mailboxes",
        "prompts",
        "toggles",
        "feature_codes",
        "api_tokens",
        "flows",
        "flow_versions",
        "flow_numbers",
        "trunks",
        "calls",
        "audit_log",
        "tenant_hostnames",
        "tenant_access_rules",
    ] {
        assert!(
            held.iter().any(|held| held.as_str() == table),
            "the organisation has no row in {table}: {held:?}"
        );
    }

    // Refused while it is enabled, with the same organisation's later delete as the control.
    match tenants::delete(database, &operator, &tenant, 0).await {
        Err(Error::Conflict(message)) => assert!(message.contains("disable it first"), "{message}"),
        result => panic!("an enabled organisation was deleted: {result:?}"),
    }
    tenants::disable(database, &operator, &tenant)
        .await
        .expect("disabled");
    // Refused while a carrier still routes here by its number and its trunk, naming both.
    match tenants::delete(database, &operator, &tenant, 0).await {
        Err(Error::Conflict(message)) => {
            assert!(message.contains("1 number"), "{message}");
            assert!(message.contains("1 trunk"), "{message}");
        }
        result => panic!("an organisation with a number and a trunk was deleted: {result:?}"),
    }
    flows::delete(database, by, &tenant, &flow)
        .await
        .expect("the flow claiming the number");
    match tenants::delete(database, &operator, &tenant, 0).await {
        Err(Error::Conflict(message)) => {
            assert!(!message.contains("1 number"), "{message}");
            assert!(message.contains("1 trunk"), "{message}");
        }
        result => panic!("an organisation with a trunk was deleted: {result:?}"),
    }
    trunks::delete(database, by, &tenant, &trunk)
        .await
        .expect("the trunk");
    let refused = rows_by_table(database, &tenant).await;

    tenants::delete(database, &operator, &tenant, 0)
        .await
        .expect("deleted");
    let after = rows_by_table(database, &tenant).await;
    for (table, (ours, others)) in &after {
        // The capture is the one table that names an organisation without a reference, on purpose: its rows
        // age out with their partition. This organisation captured nothing, so it holds none either way.
        assert_eq!(
            *ours, 0,
            "{table} still holds rows of the deleted organisation"
        );
        let (_, others_before) = refused.get(table).expect("the same tables");
        // Nothing of anybody else's went. Two rows outside the organisation are gained: the operator's audit
        // entry, and the deployment's record that its realm's credentials changed, which is what makes every
        // node drop them from its siphon-sip's cache (it belongs to no organisation, and names a realm).
        let gained = i64::from(table == "audit_log" || table == "credential_changes");
        assert_eq!(
            *others,
            others_before + gained,
            "{table}: rows not of the deleted organisation changed"
        );
    }
    assert!(matches!(
        tenants::get(database, &tenant).await,
        Err(Error::NotFound(_))
    ));
    // The other organisation is untouched, and its administrator still signs in.
    assert_eq!(
        tenants::get(database, &office)
            .await
            .expect("still there")
            .organisation
            .name,
        "Example Office"
    );
    the_administrator(&test, &office).await;
    // The operator's own log says it happened, under no organisation, since its own log went with it.
    let deleted: Vec<(Option<TenantId>, String)> = audit_entries(database)
        .await
        .into_iter()
        .filter(|entry| entry.action == "organisation.deleted")
        .map(|entry| (entry.organisation_id, entry.subject))
        .collect();
    assert_eq!(
        deleted,
        vec![(
            None,
            format!("Doomed Office ({tenant}, external reference CUST-0900)")
        )]
    );
    // Its external reference and hostname are free: provisioning under the reference creates a new one.
    let tenants::Provisioned::Created { tenant: again, .. } = tenants::provision(
        database,
        &operator,
        &operator_host,
        &provision("Doomed Office"),
    )
    .await
    .expect("provisioned again") else {
        panic!("the deleted organisation's reference still named an organisation");
    };
    assert_ne!(again, tenant);
    assert_eq!(
        tenants::with_external_ref(database, "CUST-0900")
            .await
            .expect("look up")
            .map(|found| found.id),
        Some(again)
    );
    // Deleting it again finds nothing.
    assert!(matches!(
        tenants::delete(database, &operator, &tenant, 0).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_with_a_call_in_progress_is_not_deleted_until_the_call_has_ended() {
    let (test, _office, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let tenant = tenants::create(database, &operator, &amsterdam("Busy Office"), &a_plan())
        .await
        .expect("organisation");
    tenants::disable(database, &operator, &tenant)
        .await
        .expect("disabled");
    let started = jiff::Timestamp::now();
    let call_record = |sip_call_id: &str, legs: Vec<calls::LegRecord>| CallRecord {
        tenant: tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        dialled_number: "+15550190".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: None,
        flow_id: None,
        flow_version: 0,
        started_at: started,
        ended_at: started,
        final_code: Some(200),
        outcome: Outcome::HungUp {
            node: NodeId::from("bye"),
        },
        trace: Vec::new(),
        legs,
    };
    let refused_for_calls = |result: Result<(), Error>, count: &str| match result {
        Err(Error::Conflict(message)) => assert!(message.contains(count), "{message}"),
        result => panic!("deleted with {count}: {result:?}"),
    };

    // A call its flow took, and the leg it placed: both claimed as they started, as the actor claims them,
    // and neither recorded yet. One call in progress.
    capture::claim(database, &tenant, "busy-1@example.invalid", started)
        .await
        .expect("claim");
    capture::claim(database, &tenant, "busy-1-leg@example.invalid", started)
        .await
        .expect("claim the leg");
    // A claim from longer ago than siphon-sip lets any call run is no call, whatever happened to its record.
    capture::claim(
        database,
        &tenant,
        "long-gone@example.invalid",
        started - jiff::SignedDuration::from_hours(5),
    )
    .await
    .expect("claim");
    refused_for_calls(
        tenants::delete(database, &operator, &tenant, 0).await,
        "2 calls in progress",
    );
    // The call ends: its record names the call and its leg, and nothing is in progress any more. But a call
    // the API placed, which claims nothing, still is: the count the caller passes in.
    calls::record(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &call_record(
            "busy-1@example.invalid",
            vec![calls::LegRecord {
                leg_id: "leg-1".to_owned(),
                sip_call_id: "busy-1-leg@example.invalid".to_owned(),
                target: "sip:202@192.0.2.10:5060".to_owned(),
                aor: None,
                extension_number: None,
                started_at: started,
                ended: Some(calls::LegEnd {
                    outcome: calls::LegOutcome::Answered,
                    code: Some(200),
                    reason: None,
                    at: started,
                }),
            }],
        ),
    )
    .await
    .expect("record");
    refused_for_calls(
        tenants::delete(database, &operator, &tenant, 1).await,
        "1 call in progress",
    );
    // The positive control: with nothing in progress the same organisation is deleted.
    tenants::delete(database, &operator, &tenant, 0)
        .await
        .expect("deleted once its calls have ended");
    assert!(matches!(
        tenants::get(database, &tenant).await,
        Err(Error::NotFound(_))
    ));
    test.finish().await.expect("cleanup");
}

/// Every node keeps the registration state of its own siphon-sip, on one shared database: what one node
/// writes it writes as itself, a node only ever replaces its own rows, and a node that stops being a
/// member stops counting without anything having to delete what it wrote.
mod registrations_per_node {
    use super::*;
    use siphon_pbx_core::db::Database;

    const SOURCE_A: &str = "sip:192.0.2.50:5061;transport=tls";
    const SOURCE_B: &str = "sip:192.0.2.60:5061;transport=tls";

    async fn sources(database: &Database, tenant: &TenantId) -> Vec<(String, Option<String>)> {
        registrations::list_extensions(database, tenant)
            .await
            .expect("list")
            .into_iter()
            .flat_map(|registration| registration.contacts)
            .map(|contact| (contact.node, contact.source))
            .collect()
    }

    /// Two nodes, each holding a binding of extension 201 on its own siphon-sip: node A re-reading its
    /// whole state (which no longer lists 201) takes A's binding away and leaves B's alone.
    ///
    /// The read with B's binding still listed afterwards is what proves A's replace was scoped to A: a
    /// replace that deleted every row would leave nothing, and one that deleted none would leave both.
    #[tokio::test]
    async fn a_node_replacing_its_state_leaves_every_other_nodes_alone() {
        let (test, tenant, _) = set_up().await;
        let database = &test.database;
        let node_a = registering(&test, &tenant).await;
        let node_b = node(database, "pbx-node-b").await.node;
        registrations::replace_extensions(
            database,
            &node_a,
            &[aor_bindings(
                TLS_AOR,
                &[(TLS_CONTACT, Some(SOURCE_A), 3600)],
            )],
        )
        .await
        .expect("node A's state");
        registrations::replace_extensions(
            database,
            &node_b,
            &[aor_bindings(
                TLS_AOR,
                &[(TLS_CONTACT, Some(SOURCE_B), 3600)],
            )],
        )
        .await
        .expect("node B's state");
        let mut both = sources(database, &tenant).await;
        both.sort();
        assert_eq!(
            both,
            vec![
                ("pbx-node-b".to_owned(), Some(SOURCE_B.to_owned())),
                ("siphon-pbx".to_owned(), Some(SOURCE_A.to_owned())),
            ],
            "one AoR and one contact on two nodes is two bindings, neither overwriting the other"
        );

        registrations::replace_extensions(database, &node_a, &[])
            .await
            .expect("node A's state now");
        assert_eq!(
            sources(database, &tenant).await,
            vec![("pbx-node-b".to_owned(), Some(SOURCE_B.to_owned()))]
        );
        // One AoR's change on a node is that node's too.
        registrations::record_extension(database, &node_b, &aor_bindings(TLS_AOR, &[]))
            .await
            .expect("node B's deregister");
        assert!(sources(database, &tenant).await.is_empty());
        test.finish().await.expect("cleanup");
    }

    /// A binding a node holds counts while that node is a member and not once it stops beating: it is
    /// neither listed nor rung, and an INVITE from its source is nobody's, so it cannot place a call that
    /// somebody pays for.
    ///
    /// The live node's binding beside it is the positive control: the same reads find that one, so the
    /// stale node's is left out for being stale, not because nothing is found.
    #[tokio::test]
    async fn a_binding_on_a_node_that_stopped_beating_counts_for_nothing() {
        let (test, tenant, _) = set_up().await;
        let database = &test.database;
        let live = registering(&test, &tenant).await;
        let gone = node(database, "pbx-node-b").await;
        registrations::record_extension(
            database,
            &live,
            &aor_bindings(TLS_AOR, &[(TLS_CONTACT, Some(SOURCE_A), 3600)]),
        )
        .await
        .expect("live node's binding");
        registrations::record_extension(
            database,
            &gone.node,
            &aor_bindings(
                "sip:202@sip.office.test:5061",
                &[("sip:202@192.0.2.60:5061", Some(SOURCE_B), 3600)],
            ),
        )
        .await
        .expect("the other node's binding");
        let found = |source: &'static str| async move {
            registrations::extension_by_source(database, source)
                .await
                .expect("lookup")
        };
        assert!(
            found(SOURCE_B).await.is_some(),
            "while both nodes beat, both count"
        );

        database
            .get()
            .await
            .expect("connection")
            .execute(
                "UPDATE instances SET last_seen = now() - interval '1 hour' WHERE id = $1::text::uuid",
                &[&gone.id],
            )
            .await
            .expect("the node stops beating");

        assert_eq!(
            found(SOURCE_B).await,
            None,
            "a stale node's binding pays for no call"
        );
        assert_eq!(
            found(SOURCE_A).await,
            Some((tenant.clone(), ExtensionId::from("201")))
        );
        assert_eq!(
            registrations::dial_aor(database, &tenant, "202")
                .await
                .expect("dial aor"),
            None
        );
        assert_eq!(
            registrations::dial_aor(database, &tenant, "201")
                .await
                .expect("dial aor"),
            Some(TLS_AOR.to_owned())
        );
        assert_eq!(
            sources(database, &tenant).await,
            vec![("siphon-pbx".to_owned(), Some(SOURCE_A.to_owned()))]
        );

        // Once the registry has forgotten the node altogether, what it wrote is swept; the live node's
        // binding stays.
        instances::deregister(database, &gone)
            .await
            .expect("deregister");
        assert_eq!(registrations::prune(database).await.expect("prune"), 1);
        assert_eq!(
            sources(database, &tenant).await,
            vec![("siphon-pbx".to_owned(), Some(SOURCE_A.to_owned()))]
        );
        test.finish().await.expect("cleanup");
    }

    /// A trunk's outbound registration is kept per node: each node registers it on its own siphon-sip.
    /// Re-reading one node's whole state drops a trunk that node no longer registers and keeps one whose
    /// attempt is in flight, and never touches another node's.
    #[tokio::test]
    async fn trunk_states_are_kept_per_node_and_replaced_per_node() {
        let (test, tenant, _) = set_up().await;
        let database = &test.database;
        let administrator = the_administrator(&test, &tenant).await;
        let by = Actor::User(&administrator);
        let key = master_key();
        let trunk = trunks::create(
            database,
            by,
            &tenant,
            Some(&key),
            &digest_trunk("Carrier", Some("s3cret")),
        )
        .await
        .expect("trunk");
        let node_a = registering(&test, &tenant).await;
        let node_b = node(database, "pbx-node-b").await.node;
        let report = |state| TrunkReport {
            aor: "sip:office@pbx.example.com@registrar.example.com".to_owned(),
            state,
            expires_secs: 1800,
            failure_count: 0,
            status_code: None,
        };
        let states = || async {
            registrations::list_trunks(database, &tenant)
                .await
                .expect("list")
                .into_iter()
                .map(|registration| {
                    assert_eq!(registration.trunk_id, trunk.id);
                    (registration.node, registration.state)
                })
                .collect::<Vec<_>>()
        };
        registrations::replace_trunks(database, &node_a, &[report(Some(TrunkState::Registered))])
            .await
            .expect("node A");
        registrations::replace_trunks(database, &node_b, &[report(Some(TrunkState::Failed))])
            .await
            .expect("node B");
        assert_eq!(
            states().await,
            vec![
                ("pbx-node-b".to_owned(), TrunkState::Failed),
                ("siphon-pbx".to_owned(), TrunkState::Registered),
            ]
        );
        // In flight on A: A's last state stays.
        registrations::replace_trunks(database, &node_a, &[report(None)])
            .await
            .expect("node A in flight");
        assert_eq!(states().await.len(), 2);
        // No longer registered on A at all: A's row goes, B's stays.
        registrations::replace_trunks(database, &node_a, &[])
            .await
            .expect("node A registers nothing");
        assert_eq!(
            states().await,
            vec![("pbx-node-b".to_owned(), TrunkState::Failed)]
        );
        test.finish().await.expect("cleanup");
    }

    /// A call and every leg it placed name the node that wrote them.
    #[tokio::test]
    async fn a_call_and_its_legs_record_their_node() {
        let (test, tenant, _) = set_up().await;
        let database = &test.database;
        let node = instances::NodeId::parse("pbx-node-b").expect("node id");
        let mut call = placed_call(&tenant, "node-1@siphon");
        call.legs = vec![calls::LegRecord {
            leg_id: "leg-201".to_owned(),
            sip_call_id: "b2b-node-1@example.invalid".to_owned(),
            target: "sip:201@192.0.2.10:5060".to_owned(),
            aor: None,
            extension_number: None,
            started_at: call.started_at,
            ended: None,
        }];
        let id = calls::record(database, &node, &call).await.expect("record");
        let rows = database
            .get()
            .await
            .expect("connection")
            .query(
                "SELECT calls.node_id, call_legs.node_id FROM calls
                 LEFT JOIN call_legs ON call_legs.call_id = calls.id
                 WHERE calls.id = $1::text::uuid",
                &[&id],
            )
            .await
            .expect("read");
        assert_eq!(rows.len(), 1, "the call and its one leg");
        assert_eq!(
            rows[0].get::<_, Option<String>>(0).as_deref(),
            Some("pbx-node-b")
        );
        assert_eq!(
            rows[0].get::<_, Option<String>>(1).as_deref(),
            Some("pbx-node-b")
        );
        test.finish().await.expect("cleanup");
    }

    /// Where an extension's phones are, node by node: each node's own AoR with that node's cluster address,
    /// and nothing from a node that stopped beating, whose binding sits beside a live one as the control.
    #[tokio::test]
    async fn an_extensions_bindings_are_listed_by_node_with_each_nodes_cluster_address() {
        let (test, tenant, _) = set_up().await;
        let database = &test.database;
        let local = registering(&test, &tenant).await;
        let remote = instances::register(
            database,
            &instances::NodeId::parse("pbx-node-b").expect("node id"),
            &instances::Role {
                registers_trunks: true,
                cluster_address: Some("198.51.100.3".parse().expect("address")),
            },
            "test",
            latest_version(),
        )
        .await
        .expect("register node B");
        let gone = node(database, "pbx-node-c").await;
        for (node, source) in [
            (&local, SOURCE_A),
            (&remote.node, SOURCE_B),
            (&gone.node, "sip:192.0.2.70:5061;transport=tls"),
        ] {
            registrations::record_extension(
                database,
                node,
                &aor_bindings(TLS_AOR, &[(TLS_CONTACT, Some(source), 3600)]),
            )
            .await
            .expect("binding");
        }
        let listed = registrations::bindings_by_node(database, &tenant, "201")
            .await
            .expect("bindings");
        assert_eq!(
            listed.len(),
            3,
            "while all three beat, all three count: {listed:?}"
        );
        database
            .get()
            .await
            .expect("connection")
            .execute(
                "UPDATE instances SET last_seen = now() - interval '1 hour' WHERE id = $1::text::uuid",
                &[&gone.id],
            )
            .await
            .expect("node C stops beating");
        assert_eq!(
            registrations::bindings_by_node(database, &tenant, "201")
                .await
                .expect("bindings"),
            vec![
                registrations::NodeBinding {
                    node: "pbx-node-b".to_owned(),
                    aor: TLS_AOR.to_owned(),
                    cluster_address: Some("198.51.100.3".to_owned()),
                },
                registrations::NodeBinding {
                    node: "siphon-pbx".to_owned(),
                    aor: TLS_AOR.to_owned(),
                    cluster_address: None,
                },
            ]
        );
        assert!(
            registrations::bindings_by_node(database, &tenant, "202")
                .await
                .expect("bindings")
                .is_empty()
        );
        // Membership by the same rule: B is a member, C no longer is.
        assert!(
            instances::is_live_member(database, &remote.node)
                .await
                .expect("member")
        );
        assert!(
            !instances::is_live_member(database, &gone.node)
                .await
                .expect("member")
        );
        test.finish().await.expect("cleanup");
    }

    /// The leg a node placed for another node's hop joins that node's call record, after its own legs and
    /// naming the node that placed it; before the record exists nothing is written, and a retry writes the
    /// leg once.
    #[tokio::test]
    async fn a_hops_leg_joins_the_calling_nodes_record_naming_the_node_that_placed_it() {
        let (test, tenant, _) = set_up().await;
        let database = &test.database;
        let caller_node = instances::NodeId::parse("pbx-node-a").expect("node id");
        let phone_node = instances::NodeId::parse("pbx-node-b").expect("node id");
        let mut call = placed_call(&tenant, "hop-1@siphon");
        let hop_leg = calls::LegRecord {
            leg_id: "leg-hop".to_owned(),
            sip_call_id: "hop-leg@example.invalid".to_owned(),
            target: "sip:202@office.test;x-siphon-node=pbx-node-b".to_owned(),
            aor: None,
            extension_number: Some("202".to_owned()),
            started_at: call.started_at,
            ended: None,
        };
        let phone_leg = calls::LegRecord {
            leg_id: "leg-phone".to_owned(),
            sip_call_id: "phone-leg@example.invalid".to_owned(),
            target: "sip:202@192.0.2.60:5061;transport=tls".to_owned(),
            aor: Some("sip:202@office.test".to_owned()),
            extension_number: Some("202".to_owned()),
            started_at: call.started_at,
            ended: None,
        };
        assert!(
            !calls::append_hop_legs(
                database,
                &phone_node,
                "hop-leg@example.invalid",
                std::slice::from_ref(&phone_leg)
            )
            .await
            .expect("append"),
            "no record yet, so nothing to join"
        );
        call.legs = vec![hop_leg];
        let id = calls::record(database, &caller_node, &call)
            .await
            .expect("record");
        for _ in 0..2 {
            assert!(
                calls::append_hop_legs(
                    database,
                    &phone_node,
                    "hop-leg@example.invalid",
                    std::slice::from_ref(&phone_leg)
                )
                .await
                .expect("append")
            );
        }
        let rows = database
            .get()
            .await
            .expect("connection")
            .query(
                "SELECT position, leg_id, node_id FROM call_legs WHERE call_id = $1::text::uuid ORDER BY position",
                &[&id],
            )
            .await
            .expect("read");
        let legs: Vec<(i32, String, Option<String>)> = rows
            .iter()
            .map(|row| (row.get(0), row.get(1), row.get(2)))
            .collect();
        assert_eq!(
            legs,
            vec![
                (0, "leg-hop".to_owned(), Some("pbx-node-a".to_owned())),
                (1, "leg-phone".to_owned(), Some("pbx-node-b".to_owned())),
            ]
        );
        test.finish().await.expect("cleanup");
    }
}

/// **A Teams subdomain label is one organisation's at most, is the operator's to set, and finds that
/// organisation.**
///
/// Each refusal sits beside the positive control that shows the same path succeeding: the first organisation
/// takes the label and a lookup finds it, the second is refused the same label while it may take another,
/// and once the first clears it the second may have it.
#[tokio::test]
async fn a_teams_label_belongs_to_one_organisation_and_finds_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");

    assert_eq!(
        tenants::teams_label(database, &tenant).await.expect("read"),
        None
    );
    tenants::set_teams_label(database, &operator, &tenant, Some(" Office "))
        .await
        .expect("set");
    assert_eq!(
        tenants::teams_label(database, &tenant)
            .await
            .expect("read")
            .as_deref(),
        Some("office")
    );
    // The organisation's record carries it, which is what the operator console reads it from, and the
    // record of an organisation without one says so.
    assert_eq!(
        tenants::get(database, &tenant)
            .await
            .expect("record")
            .teams_label
            .as_deref(),
        Some("office")
    );
    assert_eq!(
        tenants::get(database, &other)
            .await
            .expect("record")
            .teams_label,
        None
    );
    for spelling in ["office", "OFFICE"] {
        assert_eq!(
            tenants::tenant_for_teams_label(database, spelling)
                .await
                .expect("lookup"),
            Some(tenant.clone()),
            "{spelling}"
        );
    }
    assert_eq!(
        tenants::tenant_for_teams_label(database, "nobody")
            .await
            .expect("lookup"),
        None
    );
    // Not a label at all is nobody's, rather than an error a caller has to handle.
    assert_eq!(
        tenants::tenant_for_teams_label(database, "office.example.com")
            .await
            .expect("lookup"),
        None
    );

    // The other organisation is refused the same label, and may take a different one.
    let refused = tenants::set_teams_label(database, &operator, &other, Some("office")).await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    tenants::set_teams_label(database, &operator, &other, Some("branch"))
        .await
        .expect("a label of its own");
    // A value that is not a label is refused before the database is asked.
    let invalid = tenants::set_teams_label(database, &operator, &other, Some("-branch")).await;
    assert!(matches!(invalid, Err(Error::Invalid(_))), "{invalid:?}");

    // Cleared, the label is free and the first organisation is no longer found by it.
    tenants::set_teams_label(database, &operator, &tenant, None)
        .await
        .expect("clear");
    assert_eq!(
        tenants::tenant_for_teams_label(database, "office")
            .await
            .expect("lookup"),
        None
    );
    tenants::set_teams_label(database, &operator, &other, Some("office"))
        .await
        .expect("free again");

    // Each change is recorded against the operator, in the organisation's own log.
    let connection = database.get().await.expect("connection");
    let recorded: Vec<(String, String)> = connection
        .query(
            "SELECT action, subject FROM audit_log
             WHERE tenant_id = $1::text::uuid AND action LIKE 'teams_label.%' AND actor_kind = 'operator'
             ORDER BY id",
            &[&tenant.as_str()],
        )
        .await
        .expect("audit")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    assert_eq!(
        recorded,
        vec![
            ("teams_label.set".to_owned(), "office".to_owned()),
            ("teams_label.cleared".to_owned(), "office".to_owned()),
        ]
    );

    // The database holds the same rule as `teams::check_label`, so nothing reaches it around the check: a
    // label is refused when it is not one, and the same statement with one goes through.
    for refused in ["Office", "-office", "office-", "of.fice", ""] {
        let result = connection
            .execute(
                "UPDATE tenants SET teams_label = $2 WHERE id = $1::text::uuid",
                &[&tenant.as_str(), &refused],
            )
            .await;
        assert!(result.is_err(), "the table took {refused:?}");
    }
    connection
        .execute(
            "UPDATE tenants SET teams_label = 'head-office' WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("a label the CHECK takes");
    drop(connection);
    test.finish().await.expect("cleanup");
}

/// **A Teams user's number is unique within one organisation and nowhere else, and an organisation's own
/// administrator binds it.**
///
/// The same number in two organisations is allowed, because a call from Teams is placed in an organisation
/// by its derived-trunk FQDN before the number is read; the same number twice in one organisation is
/// refused, because then the number would no longer say which extension a call is. Each refusal has its
/// positive control in this test.
#[tokio::test]
async fn a_teams_number_binds_to_one_extension_per_organisation_and_is_found_by_it() {
    use siphon_pbx_core::teams::{self, NewTeamsLine, TeamsLine};
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    for (organisation, number) in [(&tenant, "251"), (&tenant, "252"), (&other, "251")] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            organisation,
            &NewExtension {
                number: ExtensionId::from(number),
                name: "Sam Carter".to_owned(),
                voicemail: false,
            },
        )
        .await
        .expect("extension");
    }
    let new_line = |number: &str| NewTeamsLine {
        number: number.to_owned(),
    };

    // The organisation's own administrator binds it, and the number is stored in E.164.
    let bound = teams::bind(
        database,
        Actor::User(&administrator),
        &tenant,
        "251",
        &new_line("+1-555-0102"),
    )
    .await
    .expect("bind");
    assert_eq!(
        bound,
        TeamsLine {
            extension: ExtensionId::from("251"),
            number: "+15550102".to_owned(),
        }
    );
    assert_eq!(
        teams::list(database, &tenant).await.expect("list"),
        std::slice::from_ref(&bound)
    );
    assert_eq!(
        teams::for_extension(database, &tenant, "251")
            .await
            .expect("for extension"),
        Some(bound.clone())
    );
    assert_eq!(
        teams::by_number(database, &tenant, "+15550102")
            .await
            .expect("by number"),
        Some(bound.clone())
    );
    // Found by number only within its own organisation.
    assert_eq!(
        teams::by_number(database, &other, "+15550102")
            .await
            .expect("by number"),
        None
    );

    // A second extension of the same organisation is refused the number; with another number it binds.
    let refused = teams::bind(
        database,
        Actor::User(&administrator),
        &tenant,
        "252",
        &new_line("+15550102"),
    )
    .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    teams::bind(
        database,
        Actor::User(&administrator),
        &tenant,
        "252",
        &new_line("+15550103"),
    )
    .await
    .expect("a number of its own");

    // The other organisation may bind the very same number: it is that organisation's Teams user.
    teams::bind(
        database,
        Actor::Operator(&operator),
        &other,
        "251",
        &new_line("+15550102"),
    )
    .await
    .expect("the same number in another organisation");
    assert_eq!(
        teams::by_number(database, &other, "+15550102")
            .await
            .expect("by number")
            .map(|line| line.extension),
        Some(ExtensionId::from("251"))
    );

    // Rebinding replaces the extension's number rather than adding a second.
    teams::bind(
        database,
        Actor::User(&administrator),
        &tenant,
        "251",
        &new_line("+15550109"),
    )
    .await
    .expect("rebind");
    assert_eq!(
        teams::for_extension(database, &tenant, "251")
            .await
            .expect("for extension")
            .map(|line| line.number),
        Some("+15550109".to_owned())
    );
    assert_eq!(
        teams::by_number(database, &tenant, "+15550102")
            .await
            .expect("by number"),
        None
    );

    // An extension the organisation does not have cannot be bound, nor can something not a number.
    assert!(matches!(
        teams::bind(
            database,
            Actor::User(&administrator),
            &tenant,
            "299",
            &new_line("+15550104"),
        )
        .await,
        Err(Error::NotFound(_))
    ));
    assert!(matches!(
        teams::bind(
            database,
            Actor::User(&administrator),
            &tenant,
            "251",
            &new_line("5550104"),
        )
        .await,
        Err(Error::Invalid(_))
    ));

    // Unbinding takes the number off the extension; unbinding twice says there is nothing to unbind.
    teams::unbind(database, Actor::User(&administrator), &tenant, "252")
        .await
        .expect("unbind");
    assert_eq!(
        teams::for_extension(database, &tenant, "252")
            .await
            .expect("for extension"),
        None
    );
    assert!(matches!(
        teams::unbind(database, Actor::User(&administrator), &tenant, "252").await,
        Err(Error::NotFound(_))
    ));

    // Every bind and unbind is in the organisation's own log, against whoever made it.
    let connection = database.get().await.expect("connection");
    let recorded: Vec<(String, String, String)> = connection
        .query(
            "SELECT action, subject, actor_kind FROM audit_log
             WHERE tenant_id = $1::text::uuid AND action LIKE 'teams_line.%'
             ORDER BY id",
            &[&tenant.as_str()],
        )
        .await
        .expect("audit")
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    let entry =
        |action: &str, subject: &str| (action.to_owned(), subject.to_owned(), "user".to_owned());
    assert_eq!(
        recorded,
        vec![
            entry("teams_line.bound", "251 +15550102"),
            entry("teams_line.bound", "252 +15550103"),
            entry("teams_line.bound", "251 +15550109"),
            entry("teams_line.unbound", "252 +15550103"),
        ]
    );

    // The database refuses a number that is not E.164, while the same statement with one goes through.
    let refused = connection
        .execute(
            "UPDATE teams_lines SET number = '5550109' WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await;
    assert!(refused.is_err(), "the table took a local number");
    connection
        .execute(
            "UPDATE teams_lines SET number = '+15550110' WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("an E.164 number the CHECK takes");
    drop(connection);

    // Deleting an extension takes its Teams line with it, and only its own organisation's.
    extensions::delete(
        database,
        Actor::Operator(&operator),
        &other,
        &ExtensionId::from("251"),
    )
    .await
    .expect("delete");
    assert!(
        teams::list(database, &other)
            .await
            .expect("list")
            .is_empty()
    );
    assert_eq!(
        teams::list(database, &tenant)
            .await
            .expect("list")
            .iter()
            .map(|line| line.extension.as_str().to_owned())
            .collect::<Vec<_>>(),
        vec!["251".to_owned()]
    );
    test.finish().await.expect("cleanup");
}

/// **The directory a flow is validated and run against knows which extensions ring Teams**, from the
/// organisation's own lines and nobody else's: what the mixed-ring refusal and the live ring both read.
#[tokio::test]
async fn the_directory_says_which_extensions_ring_a_teams_user() {
    use siphon_pbx_core::teams::{self, NewTeamsLine};
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let other = tenants::create(database, &operator, &amsterdam("Other Office"), &a_plan())
        .await
        .expect("second organisation");
    for (organisation, number) in [(&tenant, "251"), (&tenant, "252"), (&other, "252")] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            organisation,
            &NewExtension {
                number: ExtensionId::from(number),
                name: "Sam Carter".to_owned(),
                voicemail: false,
            },
        )
        .await
        .expect("extension");
    }
    teams::bind(
        database,
        Actor::Operator(&operator),
        &tenant,
        "251",
        &NewTeamsLine {
            number: "+15550102".to_owned(),
        },
    )
    .await
    .expect("bind");
    // Another organisation's 252 is bound; this one's 252 must not read as bound because of it.
    teams::bind(
        database,
        Actor::Operator(&operator),
        &other,
        "252",
        &NewTeamsLine {
            number: "+15550103".to_owned(),
        },
    )
    .await
    .expect("bind");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert!(seen.rings_teams(&ExtensionId::from("251")));
    // The control: an extension of the same organisation with no Teams user.
    assert!(!seen.rings_teams(&ExtensionId::from("252")));
    let theirs = directory::load(database, &other, now())
        .await
        .expect("directory");
    assert!(theirs.rings_teams(&ExtensionId::from("252")));
    assert!(!theirs.rings_teams(&ExtensionId::from("251")));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_is_created_with_its_dialling_plan_and_never_without_a_usable_one() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let organisations = || async { tenants::list(database).await.expect("list").len() };
    let before = organisations().await;

    // Every way a plan can be unusable is refused, naming the field, and nothing is written.
    for unusable in [
        NumberPlan {
            country_code: String::new(),
            ..a_plan()
        },
        NumberPlan {
            international_prefix: String::new(),
            ..a_plan()
        },
        NumberPlan {
            national_prefix: "00".to_owned(),
            ..a_plan()
        },
        NumberPlan {
            emergency_numbers: vec!["11x".to_owned()],
            ..a_plan()
        },
    ] {
        match tenants::create(database, &operator, &amsterdam("Refused Office"), &unusable).await {
            Err(Error::Invalid(message)) => {
                assert!(message.starts_with("dialling_plan: "), "{message}")
            }
            other => panic!("{unusable:?} was not refused as invalid: {other:?}"),
        }
        assert_eq!(
            organisations().await,
            before,
            "{unusable:?} left one behind"
        );
    }

    // The control: the same call with a usable plan creates the organisation, with that plan stored.
    let plan = NumberPlan {
        premium_prefixes: vec!["90".to_owned()],
        ..a_plan()
    };
    let created = tenants::create(database, &operator, &amsterdam("Planned Office"), &plan)
        .await
        .expect("created with its plan");
    assert_eq!(organisations().await, before + 1);
    assert_eq!(
        organisation::dialling_plan(database, &created)
            .await
            .expect("read"),
        Some(plan.clone())
    );
    assert_eq!(
        tenants::get(database, &created)
            .await
            .expect("get")
            .dialling_plan,
        Some(plan)
    );
    // And it is recorded beside the creation, as setting it later is.
    let log = audit::list(database, AuditScope::Tenant(&created), None, 50)
        .await
        .expect("audit log");
    let actions: Vec<(&str, &str)> = log
        .iter()
        .map(|entry| (entry.action.as_str(), entry.subject.as_str()))
        .collect();
    assert!(
        actions.contains(&("organisation.created", "Planned Office")),
        "{actions:?}"
    );
    assert!(
        actions.contains(&("organisation.dialling_plan_updated", "99")),
        "{actions:?}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_provisioned_in_one_request_carries_a_usable_dialling_plan_or_is_not_made()
{
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let operator_host = Hostname::parse("pbx.test").unwrap();
    let organisations = || async { tenants::list(database).await.expect("list").len() };
    let before = organisations().await;
    let provision = |plan: NumberPlan| tenants::Provision {
        organisation: amsterdam("Example Branch"),
        dialling_plan: plan,
        external_ref: Some("CUST-0300".to_owned()),
        hostname: Some(Hostname::parse("branch.test").unwrap()),
        sip_domain: None,
        ims_domain: None,
        invite: None,
    };

    let unusable = provision(NumberPlan {
        country_code: "1234".to_owned(),
        ..a_plan()
    });
    match tenants::provision(database, &operator, &operator_host, &unusable).await {
        Err(Error::Invalid(message)) => {
            assert!(message.starts_with("dialling_plan: "), "{message}")
        }
        Ok(_) => panic!("an unusable plan was provisioned"),
        Err(other) => panic!("refused for the wrong reason: {other:?}"),
    }
    assert_eq!(organisations().await, before);
    assert!(
        tenants::with_external_ref(database, "CUST-0300")
            .await
            .expect("look up")
            .is_none(),
        "the refused request took the external reference"
    );

    // The control: the same request with a usable plan is provisioned, plan and all.
    let created =
        match tenants::provision(database, &operator, &operator_host, &provision(a_plan()))
            .await
            .expect("provisioned")
        {
            tenants::Provisioned::Created { tenant, .. } => tenant,
            tenants::Provisioned::Existing(_) => panic!("nothing had the reference yet"),
        };
    assert_eq!(organisations().await, before + 1);
    assert_eq!(
        organisation::dialling_plan(database, &created)
            .await
            .expect("read"),
        Some(a_plan())
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_created_before_plans_were_required_is_listed_without_one() {
    let (test, _tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    // Written the way an earlier release wrote it, with no plan.
    let legacy: String = database
        .get()
        .await
        .expect("connection")
        .query_one(
            "INSERT INTO tenants (name, time_zone) VALUES ('Legacy Office', 'Europe/Amsterdam')
             RETURNING id::text",
            &[],
        )
        .await
        .expect("legacy organisation")
        .get(0);
    let planned = tenants::create(database, &operator, &amsterdam("Planned Office"), &a_plan())
        .await
        .expect("created");
    let listed = tenants::list(database).await.expect("list");
    let plan_of = |id: &str| {
        listed
            .iter()
            .find(|tenant| tenant.id.as_str() == id)
            .expect("listed")
            .dialling_plan
            .clone()
    };
    assert_eq!(plan_of(&legacy), None);
    assert_eq!(plan_of(planned.as_str()), Some(a_plan()));
    test.finish().await.expect("cleanup");
}

/// Every row siphon-sip can read through the `sip_credentials` view, as it reads it.
async fn the_credential_view(
    test: &TestDatabase,
) -> std::collections::BTreeMap<(String, String), String> {
    let connection = test.database.get().await.expect("connection");
    connection
        .query(
            "SELECT realm, username, ha1_md5 || ha1_sha256 FROM sip_credentials",
            &[],
        )
        .await
        .expect("the view")
        .iter()
        .map(|row| ((row.get(0), row.get(1)), row.get(2)))
        .collect()
}

/// Assert that every credential whose row in the view appeared, went or changed between `before` and now
/// is named by a change recorded after `generation`, and return the newest generation.
async fn every_change_is_recorded(
    test: &TestDatabase,
    what: &str,
    before: &std::collections::BTreeMap<(String, String), String>,
    generation: i64,
) -> i64 {
    use siphon_pbx_core::credential_changes;
    let after = the_credential_view(test).await;
    let changed: std::collections::BTreeSet<&(String, String)> = before
        .keys()
        .chain(after.keys())
        .filter(|key| before.get(*key) != after.get(*key))
        .collect();
    assert!(
        !changed.is_empty(),
        "{what} changed nothing siphon-sip reads"
    );
    let pending = credential_changes::since(&test.database, Some(generation))
        .await
        .expect("what changed");
    assert!(pending.complete, "{what}");
    for (realm, username) in changed {
        assert!(
            pending.changes.iter().any(|recorded| {
                recorded.realm == *realm
                    && recorded
                        .username
                        .as_ref()
                        .is_none_or(|recorded| recorded == username)
            }),
            "{what} changed {username}@{realm} for siphon-sip and recorded only {:?}",
            pending.changes
        );
    }
    pending.generation
}

/// Where the credential changes stand now.
async fn credential_generation(test: &TestDatabase) -> i64 {
    siphon_pbx_core::credential_changes::since(&test.database, None)
        .await
        .expect("generation")
        .generation
}

/// The guarantee every node's siphon-sip flush rests on: each write that changes what the credential view
/// returns records which credentials it changed, in its own transaction, so a node that did not take the
/// write still learns of it. Checked against the view itself (what appeared, went or changed), not against
/// a list of what each write is believed to touch.
///
/// **Remove the `credential_changes::record` call from any of the writes and this fails, naming it.**
#[tokio::test]
async fn every_write_that_changes_what_siphon_sip_reads_records_which_credentials_it_changed() {
    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    let office = Hostname::parse("office.test").unwrap();

    // The SIP domain, given while there is no credential: it records its realm all the same, because a
    // realm can be cached from when another organisation held it.
    let generation = credential_generation(&test).await;
    tenants::set_sip_domain(database, &operator, &tenant, Some(&office))
        .await
        .expect("SIP domain");
    let pending = siphon_pbx_core::credential_changes::since(database, Some(generation))
        .await
        .expect("changes");
    assert_eq!(
        pending.changes,
        vec![siphon_pbx_core::credential_changes::Changed {
            realm: "office.test".to_owned(),
            username: None
        }]
    );
    let generation = pending.generation;

    // The control for everything below: a write that changes nothing siphon-sip reads records nothing.
    for number in ["251", "252"] {
        extensions::create(
            database,
            by,
            &tenant,
            &NewExtension {
                number: ExtensionId::from(number),
                name: "Desk".to_owned(),
                voicemail: false,
            },
        )
        .await
        .expect("extension");
    }
    extensions::update(
        database,
        by,
        &tenant,
        &ExtensionId::from("251"),
        &ExtensionUpdate {
            name: "Front desk".to_owned(),
        },
    )
    .await
    .expect("rename");
    assert_eq!(credential_generation(&test).await, generation);

    let before = the_credential_view(&test).await;
    sip_credentials::issue(database, by, &tenant, &ExtensionId::from("251"))
        .await
        .expect("issue");
    let generation = every_change_is_recorded(&test, "issuing", &before, generation).await;

    let before = the_credential_view(&test).await;
    sip_credentials::issue(database, by, &tenant, &ExtensionId::from("251"))
        .await
        .expect("reset");
    every_change_is_recorded(&test, "a reset", &before, generation).await;

    sip_credentials::issue(database, by, &tenant, &ExtensionId::from("252"))
        .await
        .expect("issue");
    let generation = credential_generation(&test).await;
    let before = the_credential_view(&test).await;
    sip_credentials::revoke(database, by, &tenant, &ExtensionId::from("252"))
        .await
        .expect("revoke");
    let generation = every_change_is_recorded(&test, "revoking", &before, generation).await;
    // A revoke that found nothing rolled back, and recorded nothing with it.
    assert!(matches!(
        sip_credentials::revoke(database, by, &tenant, &ExtensionId::from("252")).await,
        Err(Error::NotFound(_))
    ));
    assert_eq!(credential_generation(&test).await, generation);

    let before = the_credential_view(&test).await;
    extensions::delete(database, by, &tenant, &ExtensionId::from("251"))
        .await
        .expect("delete");
    every_change_is_recorded(&test, "deleting an extension", &before, generation).await;

    sip_credentials::issue(database, by, &tenant, &ExtensionId::from("252"))
        .await
        .expect("issue");
    let generation = credential_generation(&test).await;
    let before = the_credential_view(&test).await;
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("phones.office.test").unwrap()),
    )
    .await
    .expect("new SIP domain");
    let generation = every_change_is_recorded(&test, "a new SIP domain", &before, generation).await;
    tenants::set_sip_domain(database, &operator, &tenant, Some(&office))
        .await
        .expect("the SIP domain back");

    // An organisation provisioned with a SIP domain, then disabled (which changes nothing siphon-sip
    // reads) and deleted (which takes its credentials with it).
    let operator_host = Hostname::parse("pbx.test").unwrap();
    let tenants::Provisioned::Created { tenant: branch, .. } = tenants::provision(
        database,
        &operator,
        &operator_host,
        &tenants::Provision {
            organisation: amsterdam("Branch"),
            dialling_plan: a_plan(),
            external_ref: None,
            hostname: None,
            sip_domain: Some(Hostname::parse("branch.test").unwrap()),
            ims_domain: None,
            invite: None,
        },
    )
    .await
    .expect("provisioned") else {
        panic!("nothing was created");
    };
    let generation_before_provision = generation;
    let pending =
        siphon_pbx_core::credential_changes::since(database, Some(generation_before_provision))
            .await
            .expect("changes");
    assert!(
        pending
            .changes
            .iter()
            .any(|changed| changed.realm == "branch.test"),
        "provisioning with a SIP domain recorded {:?}",
        pending.changes
    );
    extensions::create(
        database,
        Actor::Operator(&operator),
        &branch,
        &NewExtension {
            number: ExtensionId::from("251"),
            name: "Desk".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("extension");
    sip_credentials::issue(
        database,
        Actor::Operator(&operator),
        &branch,
        &ExtensionId::from("251"),
    )
    .await
    .expect("issue");
    let generation = credential_generation(&test).await;
    tenants::disable(database, &operator, &branch)
        .await
        .expect("disable");
    assert_eq!(credential_generation(&test).await, generation, "disabling");
    let before = the_credential_view(&test).await;
    tenants::delete(database, &operator, &branch, 0)
        .await
        .expect("delete");
    every_change_is_recorded(&test, "deleting an organisation", &before, generation).await;

    test.finish().await.expect("cleanup");
}

/// A stand-in for one node's siphon-sip admin API: answers `answers` in order, recording each request's
/// path and body.
fn a_siphon_sip_admin(
    answers: Vec<u16>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
    let base_url = format!("http://{}", listener.local_addr().expect("its address"));
    let seen: std::sync::Arc<std::sync::Mutex<Vec<String>>> = std::sync::Arc::default();
    let recorded = std::sync::Arc::clone(&seen);
    std::thread::spawn(move || {
        for status in answers {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(1) => head.push(byte[0]),
                    _ => break,
                }
            }
            let head = String::from_utf8_lossy(&head).into_owned();
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let mut body = vec![0u8; length];
            let _ = stream.read_exact(&mut body);
            let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
            recorded
                .lock()
                .unwrap()
                .push(format!("{path} {}", String::from_utf8_lossy(&body)));
            let _ = stream.write_all(
                format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            );
            let _ = stream.flush();
        }
    });
    (base_url, seen)
}

/// What each node's flush loop does with the recorded changes, against a real database and a real socket:
/// a node that has never flushed drops everything; a change is flushed as the one user it is, on every node
/// that reads it, not just the one that took the write; a flush that fails is sent again rather than
/// dropped; and a node that fell behind pruned changes drops everything rather than guess.
#[tokio::test]
async fn each_node_flushes_its_own_siphon_sip_of_every_credential_change_and_retries_a_failed_flush()
 {
    use siphon_pbx_core::system::credential_cache::{Flushed, Pass, sync_once};
    use siphon_pbx_core::system::sip_admin::{CachedCredentials, SipAdmin};

    let (test, tenant, _user) = set_up().await;
    let database = &test.database;
    let operator = the_operator(&test).await;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    tenants::set_sip_domain(
        database,
        &operator,
        &tenant,
        Some(&Hostname::parse("office.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: ExtensionId::from("251"),
            name: "Desk".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("extension");

    // Two nodes, each with a siphon-sip of its own.
    let (first_url, first_seen) = a_siphon_sip_admin(vec![204, 204, 204, 204]);
    let (second_url, second_seen) = a_siphon_sip_admin(vec![204, 204, 204]);
    let first = SipAdmin::new(&first_url, "s3cret").expect("a client");
    let second = SipAdmin::new(&second_url, "s3cret").expect("a client");
    let flush = "/admin/auth/cache/invalidate";

    // A node that has never flushed cannot know what changed while it was not running.
    let (first_at, pass) = sync_once(database, &first, Flushed::default()).await;
    assert_eq!(pass, Pass::Flushed(vec![CachedCredentials::Everything]));
    let (second_at, _) = sync_once(database, &second, Flushed::default()).await;
    // And with nothing changed since, a pass asks nothing: the control for the counts below.
    let (first_at, pass) = sync_once(database, &first, first_at).await;
    assert_eq!(pass, Pass::Current);
    assert_eq!(
        first_seen.lock().unwrap().clone(),
        vec![format!("{flush} {{}}")]
    );

    // A credential issued (on whichever node): both nodes flush that one user, and nothing else.
    sip_credentials::issue(database, by, &tenant, &ExtensionId::from("251"))
        .await
        .expect("issue");
    let one_user = format!(r#"{flush} {{"realm":"office.test","username":"251"}}"#);
    let (first_at, _) = sync_once(database, &first, first_at).await;
    let (second_at, _) = sync_once(database, &second, second_at).await;
    assert_eq!(first_seen.lock().unwrap().last(), Some(&one_user));
    assert_eq!(second_seen.lock().unwrap().last(), Some(&one_user));

    // A flush that cannot be delivered leaves the node where it was, and the next pass sends it.
    sip_credentials::issue(database, by, &tenant, &ExtensionId::from("251"))
        .await
        .expect("reset");
    let nobody = {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let address = listener.local_addr().expect("its address");
        drop(listener);
        SipAdmin::new(&format!("http://{address}"), "s3cret").expect("a client")
    };
    let (still_at, pass) = sync_once(database, &nobody, first_at).await;
    assert!(matches!(pass, Pass::Failed { .. }), "{pass:?}");
    assert_eq!(still_at, first_at, "a failed flush moved the node on");
    let (first_at, pass) = sync_once(database, &first, still_at).await;
    assert!(matches!(pass, Pass::Flushed(_)), "{pass:?}");
    assert_eq!(first_seen.lock().unwrap().last(), Some(&one_user));
    assert_eq!(first_seen.lock().unwrap().len(), 3);

    // The second node fell behind changes that have since been pruned: it drops everything.
    sip_credentials::revoke(database, by, &tenant, &ExtensionId::from("251"))
        .await
        .expect("revoke");
    let deleted = siphon_pbx_core::credential_changes::prune(database, std::time::Duration::ZERO)
        .await
        .expect("prune");
    assert!(deleted >= 2, "{deleted}");
    let (_, pass) = sync_once(database, &second, second_at).await;
    assert_eq!(pass, Pass::Flushed(vec![CachedCredentials::Everything]));
    assert_eq!(
        second_seen.lock().unwrap().last(),
        Some(&format!("{flush} {{}}"))
    );
    // The first node had read everything up to the revoke, which was pruned with the rest: it cannot say
    // what the revoke changed either, so it too drops everything.
    let (_, pass) = sync_once(database, &first, first_at).await;
    assert_eq!(pass, Pass::Flushed(vec![CachedCredentials::Everything]));
    test.finish().await.expect("cleanup");
}

fn an_extension(number: &str) -> NewExtension {
    NewExtension {
        number: ExtensionId::from(number),
        name: "Front desk".to_owned(),
        voicemail: false,
    }
}

#[tokio::test]
async fn an_extension_cannot_take_one_of_the_organisations_emergency_numbers() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);

    // The organisation's plan names 112: dialling it has to reach the emergency services, never a desk.
    match extensions::create(database, by, &tenant, &an_extension("112")).await {
        Err(Error::Invalid(message)) => {
            assert!(message.starts_with("number: 112 "), "{message}")
        }
        other => panic!("112 was taken as an extension: {other:?}"),
    }
    assert!(
        !extensions::exists(database, &tenant, "112")
            .await
            .expect("read")
    );

    // The control: the number beside it, which is nobody's emergency number, is an extension like any.
    extensions::create(database, by, &tenant, &an_extension("113"))
        .await
        .expect("an ordinary number");
    assert!(
        extensions::exists(database, &tenant, "113")
            .await
            .expect("read")
    );

    // It is this organisation's plan that decides: one whose emergency numbers are others takes 112.
    let operator = the_operator(&test).await;
    let elsewhere = tenants::create(
        database,
        &operator,
        &amsterdam("Other Office"),
        &NumberPlan {
            emergency_numbers: vec!["911".to_owned()],
            ..a_plan()
        },
    )
    .await
    .expect("another organisation");
    extensions::create(
        database,
        Actor::Operator(&operator),
        &elsewhere,
        &an_extension("112"),
    )
    .await
    .expect("not an emergency number there");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_dialling_plan_whose_emergency_number_is_an_extension_is_refused_naming_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let by = Actor::User(&administrator);
    extensions::create(database, by, &tenant, &an_extension("911"))
        .await
        .expect("not an emergency number yet");

    let colliding = NumberPlan {
        emergency_numbers: vec!["112".to_owned(), "911".to_owned()],
        ..a_plan()
    };
    match organisation::set_dialling_plan(database, by, &tenant, &colliding).await {
        Err(Error::Invalid(message)) => {
            assert!(message.starts_with("plan: "), "{message}");
            assert!(message.contains("extension 911"), "{message}");
        }
        other => panic!("a plan making extension 911 an emergency number was stored: {other:?}"),
    }
    assert_eq!(
        organisation::dialling_plan(database, &tenant)
            .await
            .expect("read"),
        Some(a_plan()),
        "the refused plan replaced the stored one"
    );

    // The control: the same change with an emergency number no extension has is stored.
    let clear = NumberPlan {
        emergency_numbers: vec!["112".to_owned(), "999".to_owned()],
        ..a_plan()
    };
    organisation::set_dialling_plan(database, by, &tenant, &clear)
        .await
        .expect("stored");
    assert_eq!(
        organisation::dialling_plan(database, &tenant)
            .await
            .expect("read"),
        Some(clear)
    );
    test.finish().await.expect("cleanup");
}

// ---------------------------------------------------------------------------------------------------------
// Which node registers each trunk (`trunk_ownership`).

use siphon_pbx_core::trunk_ownership;

/// A process registered as `node`, serving a siphon-sip, as the binary registers one on the telephony stack.
async fn trunk_node(
    database: &siphon_pbx_core::db::Database,
    node: &str,
) -> instances::Registration {
    instances::register(
        database,
        &instances::NodeId::parse(node).expect("node id"),
        &instances::Role {
            registers_trunks: true,
            cluster_address: None,
        },
        "test",
        latest_version(),
    )
    .await
    .expect("register")
}

/// A trunk that registers with account `username` at the shared test registrar.
fn registering_as(name: &str, username: &str) -> TrunkSettings {
    TrunkSettings {
        username: Some(username.to_owned()),
        ..digest_trunk(name, Some("the carrier's shared secret"))
    }
}

/// Create `count` registering trunks, `account-1` up, and answer their ids in creation order.
async fn registering_trunks(test: &TestDatabase, tenant: &TenantId, count: usize) -> Vec<TrunkId> {
    let administrator = the_administrator(test, tenant).await;
    let key = MasterKey::new([9; 32]);
    let mut ids = Vec::new();
    for number in 1..=count {
        let trunk = trunks::create(
            &test.database,
            Actor::User(&administrator),
            tenant,
            Some(&key),
            &registering_as(&format!("Carrier {number}"), &format!("account-{number}")),
        )
        .await
        .expect("trunk");
        ids.push(trunk.id);
    }
    ids
}

/// A beat of `node` with the real lease.
async fn ownership_beat(
    database: &siphon_pbx_core::db::Database,
    node: &str,
) -> trunk_ownership::Owned {
    trunk_ownership::beat(
        database,
        &instances::NodeId::parse(node).expect("node id"),
        trunk_ownership::LEASE,
    )
    .await
    .expect("beat")
}

/// Each registering trunk's owner and the node it is being handed to, by trunk id.
async fn trunk_owners(
    database: &siphon_pbx_core::db::Database,
) -> std::collections::BTreeMap<String, (Option<String>, Option<String>)> {
    database
        .get()
        .await
        .expect("connection")
        .query(
            "SELECT id::text, owner_node, handoff_node FROM trunks WHERE registers",
            &[],
        )
        .await
        .expect("owners")
        .iter()
        .map(|row| (row.get(0), (row.get(1), row.get(2))))
        .collect()
}

/// `node`'s siphon-sip reports the trunk with account `username` registered.
async fn reported_registered(database: &siphon_pbx_core::db::Database, node: &str, username: &str) {
    registrations::record_trunk(
        database,
        &instances::NodeId::parse(node).expect("node id"),
        &TrunkReport {
            aor: format!("sip:{username}@registrar.example.com"),
            state: Some(TrunkState::Registered),
            expires_secs: 3600,
            failure_count: 0,
            status_code: None,
        },
    )
    .await
    .expect("record");
}

fn served_ids(owned: &trunk_ownership::Owned) -> Vec<String> {
    owned
        .served
        .iter()
        .map(|trunk| trunk.as_str().to_owned())
        .collect()
}

#[tokio::test]
async fn a_single_node_owns_every_registering_trunk_and_a_restart_moves_none() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let ids = registering_trunks(&test, &tenant, 3).await;
    // The control: a trunk that does not register is nobody's.
    let administrator = the_administrator(&test, &tenant).await;
    let by_address = trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        None,
        &ip_trunk("By address", &["198.51.100.0/24"]),
    )
    .await
    .expect("trunk");
    let first = trunk_node(database, instances::NodeId::DEFAULT).await;
    let owned = ownership_beat(database, instances::NodeId::DEFAULT).await;
    let mut every: Vec<String> = ids.iter().map(|id| id.as_str().to_owned()).collect();
    every.sort();
    assert_eq!(served_ids(&owned), every);
    assert!(!owned.served.contains(&by_address.id));

    // The node restarts under the same id: a new process, the old one gone. It owns exactly what it did,
    // so its siphon-sip is served the same list and re-registers nothing.
    instances::deregister(database, &first).await.expect("stop");
    trunk_node(database, instances::NodeId::DEFAULT).await;
    let again = ownership_beat(database, instances::NodeId::DEFAULT).await;
    assert_eq!(again, owned);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn two_nodes_split_three_trunks_two_and_one_and_stay_split() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    registering_trunks(&test, &tenant, 3).await;
    // A process that serves no siphon-sip is a member and takes no share: counted, it would make the even
    // share one trunk each among three, and the third would be registered by nobody.
    node(database, "pbx-console").await;
    trunk_node(database, "pbx-node-a").await;
    trunk_node(database, "pbx-node-b").await;
    let a = ownership_beat(database, "pbx-node-a").await;
    let b = ownership_beat(database, "pbx-node-b").await;
    assert_eq!((a.served.len(), b.served.len()), (2, 1));
    assert!(b.served.iter().all(|trunk| !a.served.contains(trunk)));
    // More beats change nothing: the split is stable, so nothing re-registers.
    for _ in 0..3 {
        assert_eq!(ownership_beat(database, "pbx-node-a").await, a);
        assert_eq!(ownership_beat(database, "pbx-node-b").await, b);
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_that_stopped_has_its_trunks_taken_over_and_a_live_one_keeps_them() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    registering_trunks(&test, &tenant, 3).await;
    let a = trunk_node(database, "pbx-node-a").await;
    assert_eq!(ownership_beat(database, "pbx-node-a").await.served.len(), 3);
    trunk_node(database, "pbx-node-b").await;
    // The control: while the owner beats, a second node takes nothing it holds; it only starts taking one
    // over, which the owner keeps until it has registered.
    let b = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(
        b.served.len(),
        1,
        "one handoff toward the node short of its share"
    );
    assert!(
        trunk_owners(database)
            .await
            .values()
            .all(|(owner, _)| owner.as_deref() == Some("pbx-node-a"))
    );
    // The owner stops beating and drops out of the membership.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE instances SET last_seen = now() - interval '31 seconds' WHERE id = $1::text::uuid",
            &[&a.id],
        )
        .await
        .expect("age the stopped node");
    let b = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(b.served.len(), 3);
    assert!(
        trunk_owners(database)
            .await
            .values()
            .all(|(owner, handoff)| owner.as_deref() == Some("pbx-node-b") && handoff.is_none())
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_owner_whose_lease_ran_out_loses_its_share_even_while_it_is_a_member() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    registering_trunks(&test, &tenant, 2).await;
    trunk_node(database, "pbx-node-a").await;
    // Alone, the first node takes both, with a lease of a moment: it then misses every renewal.
    let a = trunk_ownership::beat(
        database,
        &instances::NodeId::parse("pbx-node-a").expect("node id"),
        std::time::Duration::from_millis(1),
    )
    .await
    .expect("beat");
    assert_eq!(a.served.len(), 2);
    trunk_node(database, "pbx-node-b").await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    // Both leases have run out, so both are free: the second node takes its share, one, outright rather
    // than by handoff, and leaves the other.
    let b = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(b.served.len(), 1);
    let owners = trunk_owners(database).await;
    assert_eq!(
        owners[b.served[0].as_str()],
        (Some("pbx-node-b".to_owned()), None)
    );
    // The first node, beating again, keeps the one still its own.
    let a = ownership_beat(database, "pbx-node-a").await;
    assert_eq!(a.served.len(), 1);
    assert_ne!(a.served, b.served);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_joining_node_takes_one_trunk_per_beat_and_only_once_it_has_registered_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    registering_trunks(&test, &tenant, 4).await;
    trunk_node(database, "pbx-node-a").await;
    let a = ownership_beat(database, "pbx-node-a").await;
    assert_eq!(a.served.len(), 4);
    trunk_node(database, "pbx-node-b").await;

    // One handoff per beat, toward an even share of two.
    let first = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(first.served.len(), 1);
    let second = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(second.served.len(), 2);
    let third = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(third, second, "at its share, it takes no more");

    // Make before break: the owner still serves both while they are being handed over.
    let a = ownership_beat(database, "pbx-node-a").await;
    assert_eq!(a.served.len(), 4);
    let handing: Vec<String> = trunk_owners(database)
        .await
        .into_iter()
        .filter(|(_, (_, handoff))| handoff.is_some())
        .map(|(id, _)| id)
        .collect();
    assert_eq!(handing, served_ids(&second));

    // The new node registers one of them: that one moves, and the other stays the owner's.
    let usernames: std::collections::BTreeMap<String, String> = database
        .get()
        .await
        .expect("connection")
        .query("SELECT id::text, username FROM trunks", &[])
        .await
        .expect("usernames")
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect();
    reported_registered(database, "pbx-node-b", &usernames[&handing[0]]).await;
    let a = ownership_beat(database, "pbx-node-a").await;
    assert_eq!(a.served.len(), 3);
    assert!(!served_ids(&a).contains(&handing[0]));
    assert!(served_ids(&a).contains(&handing[1]));
    let owners = trunk_owners(database).await;
    assert_eq!(owners[&handing[0]], (Some("pbx-node-b".to_owned()), None));
    assert_eq!(
        owners[&handing[1]],
        (Some("pbx-node-a".to_owned()), Some("pbx-node-b".to_owned()))
    );

    // The other is never registered: past its time the handoff is given up and the owner keeps it.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE trunks SET handoff_started_at = now() - interval '61 seconds'
             WHERE id = $1::text::uuid",
            &[&handing[1]],
        )
        .await
        .expect("age the handoff");
    let a = ownership_beat(database, "pbx-node-a").await;
    assert!(served_ids(&a).contains(&handing[1]));
    assert_eq!(
        trunk_owners(database).await[&handing[1]],
        (Some("pbx-node-a".to_owned()), None)
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_registration_reported_before_the_handoff_began_does_not_complete_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    registering_trunks(&test, &tenant, 2).await;
    trunk_node(database, "pbx-node-a").await;
    ownership_beat(database, "pbx-node-a").await;
    // A stale report from the joining node, say from before it last restarted.
    reported_registered(database, "pbx-node-b", "account-1").await;
    reported_registered(database, "pbx-node-b", "account-2").await;
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    trunk_node(database, "pbx-node-b").await;
    ownership_beat(database, "pbx-node-b").await;
    ownership_beat(database, "pbx-node-a").await;
    let owners = trunk_owners(database).await;
    assert!(
        owners
            .values()
            .all(|(owner, _)| owner.as_deref() == Some("pbx-node-a")),
        "{owners:?}"
    );
    assert_eq!(
        owners
            .values()
            .filter(|(_, handoff)| handoff.is_some())
            .count(),
        1
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_pinned_trunk_goes_to_its_node_and_a_pin_to_a_node_not_running_does_not_strand_it() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    let key = MasterKey::new([9; 32]);
    let pinned = trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(&key),
        &TrunkSettings {
            preferred_node: Some("pbx-node-b".to_owned()),
            outbound_via_owner: false,
            ..registering_as("Pinned", "account-pinned")
        },
    )
    .await
    .expect("trunk");
    assert_eq!(pinned.preferred_node.as_deref(), Some("pbx-node-b"));
    // Its node is not running: another registers it rather than nobody.
    trunk_node(database, "pbx-node-a").await;
    assert_eq!(
        served_ids(&ownership_beat(database, "pbx-node-a").await),
        [pinned.id.as_str()]
    );
    // Its node starts: it takes it over, make before break.
    trunk_node(database, "pbx-node-b").await;
    let b = ownership_beat(database, "pbx-node-b").await;
    assert_eq!(served_ids(&b), [pinned.id.as_str()]);
    assert_eq!(
        trunk_owners(database).await[pinned.id.as_str()],
        (Some("pbx-node-a".to_owned()), Some("pbx-node-b".to_owned()))
    );
    reported_registered(database, "pbx-node-b", "account-pinned").await;
    let a = ownership_beat(database, "pbx-node-a").await;
    assert!(a.served.is_empty());
    assert_eq!(
        trunk_owners(database).await[pinned.id.as_str()],
        (Some("pbx-node-b".to_owned()), None)
    );
    // A free trunk pinned to a running node is left to it, even by a node with nothing.
    let other = trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        Some(&key),
        &TrunkSettings {
            preferred_node: Some("pbx-node-b".to_owned()),
            outbound_via_owner: false,
            ..registering_as("Also pinned", "account-also")
        },
    )
    .await
    .expect("trunk");
    assert!(
        ownership_beat(database, "pbx-node-a")
            .await
            .served
            .is_empty()
    );
    assert!(
        served_ids(&ownership_beat(database, "pbx-node-b").await)
            .contains(&other.id.as_str().to_owned()),
        "the control: its own node takes it"
    );

    // The first node's siphon-sip then clears its contact and says so: that report is history once the
    // trunk is another node's, and goes at the next beat, so the Trunks page shows the owner's state.
    registrations::record_trunk(
        database,
        &instances::NodeId::parse("pbx-node-a").expect("node id"),
        &TrunkReport {
            aor: "sip:account-pinned@registrar.example.com".to_owned(),
            state: Some(TrunkState::Deregistered),
            expires_secs: 0,
            failure_count: 0,
            status_code: None,
        },
    )
    .await
    .expect("record");
    // While a node that is not the owner but still says it is registered is kept: that is two contacts at
    // the carrier, which somebody should see.
    reported_registered(database, "pbx-node-a", "account-also").await;
    ownership_beat(database, "pbx-node-b").await;
    let mut reported: Vec<(String, String)> = registrations::list_trunks(database, &tenant)
        .await
        .expect("registrations")
        .into_iter()
        .map(|report| (report.trunk_id.as_str().to_owned(), report.node))
        .collect();
    reported.sort();
    let mut expected = vec![
        (pinned.id.as_str().to_owned(), "pbx-node-b".to_owned()),
        (other.id.as_str().to_owned(), "pbx-node-a".to_owned()),
    ];
    expected.sort();
    assert_eq!(reported, expected);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn beats_of_several_nodes_at_once_never_give_one_trunk_two_owners() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let ids = registering_trunks(&test, &tenant, 9).await;
    let nodes = ["pbx-node-a", "pbx-node-b", "pbx-node-c"];
    for node in nodes {
        trunk_node(database, node).await;
    }
    // Every node beats at the same moment, several times over, as three heartbeats can.
    for _ in 0..3 {
        let beats = nodes.map(|node| {
            let database = database.clone();
            tokio::spawn(async move { ownership_beat(&database, node).await })
        });
        let mut served: Vec<String> = Vec::new();
        let mut handoffs = 0;
        for beat in beats {
            served.extend(served_ids(&beat.await.expect("beat task")));
        }
        for (_, (_, handoff)) in trunk_owners(database).await {
            handoffs += usize::from(handoff.is_some());
        }
        // Only a trunk being handed over is served by two nodes at once.
        served.sort();
        let distinct = {
            let mut distinct = served.clone();
            distinct.dedup();
            distinct
        };
        assert_eq!(served.len(), distinct.len() + handoffs, "{served:?}");
    }
    let owners = trunk_owners(database).await;
    assert_eq!(owners.len(), ids.len());
    let mut counts = std::collections::BTreeMap::new();
    for (owner, _) in owners.values() {
        *counts
            .entry(owner.clone().expect("every trunk has an owner"))
            .or_insert(0) += 1;
    }
    assert_eq!(counts.values().copied().collect::<Vec<_>>(), [3, 3, 3]);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_beat_asks_siphon_sip_to_read_again_only_when_something_it_serves_changed() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let administrator = the_administrator(&test, &tenant).await;
    registering_trunks(&test, &tenant, 1).await;
    trunk_node(database, "pbx-node-a").await;
    let node = instances::NodeId::parse("pbx-node-a").expect("node id");
    let ownership = trunk_ownership::Ownership::default();
    let refresh = siphon_pbx_core::system::refresh::ProvisioningRefresh::default();
    assert!(!ownership.has_run());
    // The first beat takes the trunk: something changed.
    let last = trunk_ownership::turn(database, &node, &ownership, &refresh, None).await;
    assert!(ownership.has_run());
    assert_eq!(refresh.raised(), 1);
    // The next finds everything as it was, and asks for nothing.
    let last = trunk_ownership::turn(database, &node, &ownership, &refresh, last).await;
    assert_eq!(
        refresh.raised(),
        1,
        "a beat that changed nothing asked siphon-sip to read again"
    );
    // A trunk this node does not register changed, on whichever node: every node serves every carrier to
    // call out through, so it asks.
    trunks::create(
        database,
        Actor::User(&administrator),
        &tenant,
        None,
        &ip_trunk("By address", &["198.51.100.0/24"]),
    )
    .await
    .expect("trunk");
    let last = trunk_ownership::turn(database, &node, &ownership, &refresh, last).await;
    assert_eq!(refresh.raised(), 2);
    let served = last.expect("a beat").served;
    assert_eq!(
        served.len(),
        1,
        "the trunk that does not register is not served to register"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_owner_that_keeps_beating_keeps_its_trunks_past_its_first_lease() {
    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    registering_trunks(&test, &tenant, 2).await;
    let lease = std::time::Duration::from_millis(400);
    let beat = |node: &'static str| {
        let database = database.clone();
        async move {
            trunk_ownership::beat(
                &database,
                &instances::NodeId::parse(node).expect("node id"),
                lease,
            )
            .await
            .expect("beat")
        }
    };
    trunk_node(database, "pbx-node-a").await;
    assert_eq!(beat("pbx-node-a").await.served.len(), 2);
    trunk_node(database, "pbx-node-b").await;
    // Several leases' worth of beats, each well inside a lease: the owner renews every time, so the other
    // node only ever starts a handoff, which moves nothing until it has registered.
    for _ in 0..8 {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        beat("pbx-node-a").await;
        beat("pbx-node-b").await;
        let owners = trunk_owners(database).await;
        assert!(
            owners
                .values()
                .all(|(owner, _)| owner.as_deref() == Some("pbx-node-a")),
            "{owners:?}"
        );
    }
    test.finish().await.expect("cleanup");
}
