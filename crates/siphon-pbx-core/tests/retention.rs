//! The retention policy and its sweep against a real Postgres: what each window deletes, for which
//! organisation, what a legal hold keeps, and what the writes refuse. Every deletion has a positive control
//! beside it: a row that must survive next to one that must go, and a second organisation left alone.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::call_recordings::{self, Format, NewPart};
use siphon_pbx_core::calls::{self, CallDetails, CallRecord, LegRecord};
use siphon_pbx_core::capture::{self, TracePolicy};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::extensions::{self, NewExtension};
use siphon_pbx_core::message_waiting::{self, Notifier};
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::retention::{self, Fallbacks, Kind, Limits, Policy, Retention, Rule};
use siphon_pbx_core::retention_sweep::{self, Swept};
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::voicemail;
use siphon_pbx_core::{TenantId, instances, leader, tenants};
use siphon_pbx_flow::executor::Outcome;
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, NodeId};
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;

const STEREO: &[u8] = include_bytes!("fixtures/ogg_opus/stereo_48k.opus");

const FALLBACKS: Fallbacks = Fallbacks {
    recording_days: 30,
    capture_days: 7,
};

struct World {
    test: TestDatabase,
    operator: SessionOperator,
    first: TenantId,
    second: TenantId,
    node: instances::Registration,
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
    let node = instances::register(
        &test.database,
        &instances::NodeId::parse("pbx-node-a").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
    assert_eq!(
        leader::claim(&test.database, &node, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Held
    );
    World {
        test,
        operator,
        first,
        second,
        node,
    }
}

fn rule(default_days: i32, min_days: i32, max_days: i32, organisations_may_change: bool) -> Rule {
    Rule {
        default_days,
        min_days,
        max_days,
        organisations_may_change,
    }
}

async fn apply(world: &World, rules: &[(Kind, Rule)], limits: Limits) {
    let policy = Policy {
        rules: rules.iter().copied().collect::<BTreeMap<_, _>>(),
        limits,
    };
    retention::apply_policy(&world.test.database, &world.operator, &policy, true)
        .await
        .expect("apply the policy");
}

/// A recorded call of `tenant`'s with one stored part whose row is `age_days` old.
async fn recorded(world: &World, tenant: &TenantId, name: &str, age_days: i32) -> String {
    let database = &world.test.database;
    let call_id = calls::record(
        database,
        &instances::NodeId::default(),
        &CallRecord {
            details: CallDetails {
                recorded_parts: 1,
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
    .expect("record the call");
    call_recordings::store(
        database,
        tenant,
        &call_id,
        &NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: &format!("part-{name}"),
            format: Format::OggOpus,
            source: call_recordings::Source::Own,
            audio: STEREO,
        },
    )
    .await
    .expect("store the part");
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE call_recordings SET created_at = now() - make_interval(days => $2)
             WHERE call_id = $1::text::uuid",
            &[&call_id, &age_days],
        )
        .await
        .expect("age the part");
    call_id
}

async fn parts_of(world: &World, tenant: &TenantId) -> Vec<String> {
    let rows = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query(
            "SELECT recording_key FROM call_recordings WHERE tenant_id = $1::text::uuid ORDER BY recording_key",
            &[&tenant.as_str()],
        )
        .await
        .expect("parts");
    rows.iter().map(|row| row.get(0)).collect()
}

async fn sweep(world: &World) -> Vec<Swept> {
    sweep_telling(world, None).await
}

async fn sweep_telling(world: &World, notifier: Option<&Notifier>) -> Vec<Swept> {
    // The call history's sweep leaves a call whose CDR is still queued (the tests of that are in cdr.rs), so
    // what these tests are about is not hidden behind the settle window: freeze every queued record first.
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute("UPDATE cdr_outbox SET due_at = now()", &[])
        .await
        .expect("make the records due");
    siphon_pbx_core::cdr_freeze::Worker::new(world.test.database.clone())
        .freeze_due()
        .await
        .expect("freeze the records");
    retention_sweep::run(
        &world.test.database,
        &world.node,
        FALLBACKS,
        notifier,
        jiff::Timestamp::now(),
    )
    .await
    .expect("sweep")
    .expect("the leader sweeps")
}

fn rows_of(swept: &[Swept], kind: Kind) -> u64 {
    swept
        .iter()
        .filter(|step| step.kind == kind)
        .map(|step| step.rows)
        .sum()
}

#[tokio::test]
async fn with_no_policy_the_configured_window_still_decides_for_every_organisation() {
    let world = set_up().await;
    recorded(&world, &world.first, "old-a", 40).await;
    recorded(&world, &world.first, "new-a", 5).await;
    recorded(&world, &world.second, "old-b", 40).await;
    recorded(&world, &world.second, "new-b", 5).await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::Recordings), 2);
    assert_eq!(parts_of(&world, &world.first).await, ["part-new-a"]);
    assert_eq!(parts_of(&world, &world.second).await, ["part-new-b"]);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_own_window_applies_to_it_alone() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::Recordings, rule(10, 1, 365, true))],
        Limits::default(),
    )
    .await;
    retention::set_choice(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.first,
        Kind::Recordings,
        3,
    )
    .await
    .expect("the operator sets one organisation's value");
    recorded(&world, &world.first, "a-5-days", 5).await;
    recorded(&world, &world.first, "a-1-day", 1).await;
    recorded(&world, &world.second, "b-5-days", 5).await;
    recorded(&world, &world.second, "b-20-days", 20).await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::Recordings), 2);
    assert_eq!(parts_of(&world, &world.first).await, ["part-a-1-day"]);
    assert_eq!(
        parts_of(&world, &world.second).await,
        ["part-b-5-days"],
        "the other organisation keeps the operator's default, not its neighbour's value"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_held_call_keeps_its_recording_and_the_one_beside_it_goes() {
    let world = set_up().await;
    let held = recorded(&world, &world.first, "held", 40).await;
    recorded(&world, &world.first, "not-held", 40).await;
    recorded(&world, &world.second, "other-organisation", 40).await;
    retention::hold_call(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.first,
        &held,
    )
    .await
    .expect("hold the call");

    sweep(&world).await;

    assert_eq!(parts_of(&world, &world.first).await, ["part-held"]);
    assert!(parts_of(&world, &world.second).await.is_empty());

    retention::release_call(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.first,
        &held,
    )
    .await
    .expect("lift it");
    sweep(&world).await;
    assert!(
        parts_of(&world, &world.first).await.is_empty(),
        "once released the window applies again"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_held_organisation_keeps_everything_and_its_neighbour_does_not() {
    let world = set_up().await;
    recorded(&world, &world.first, "held-old", 40).await;
    recorded(&world, &world.second, "free-old", 40).await;
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.first, true)
        .await
        .expect("hold");

    sweep(&world).await;
    assert_eq!(parts_of(&world, &world.first).await, ["part-held-old"]);
    assert!(parts_of(&world, &world.second).await.is_empty());

    retention::set_organisation_hold(&world.test.database, &world.operator, &world.first, false)
        .await
        .expect("release");
    sweep(&world).await;
    assert!(parts_of(&world, &world.first).await.is_empty());
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_legacy_whole_deployment_functions_honour_holds_too() {
    let world = set_up().await;
    recorded(&world, &world.first, "held-old", 40).await;
    recorded(&world, &world.second, "free-old", 40).await;
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.first, true)
        .await
        .expect("hold");

    let swept = call_recordings::prune(
        &world.test.database,
        &world.node,
        30,
        jiff::Timestamp::now(),
    )
    .await
    .expect("prune");

    assert_eq!(swept, Some(1));
    assert_eq!(parts_of(&world, &world.first).await, ["part-held-old"]);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_that_does_not_lead_sweeps_nothing() {
    let world = set_up().await;
    recorded(&world, &world.first, "old", 40).await;
    let follower = instances::register(
        &world.test.database,
        &instances::NodeId::parse("pbx-node-b").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");

    let followed = retention_sweep::run(
        &world.test.database,
        &follower,
        FALLBACKS,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .expect("sweep");
    assert!(followed.is_none());
    assert_eq!(parts_of(&world, &world.first).await, ["part-old"]);

    // The positive control: the leader's sweep with the same data deletes it.
    sweep(&world).await;
    assert!(parts_of(&world, &world.first).await.is_empty());
    world.test.finish().await.expect("cleanup");
}

async fn an_upload(world: &World, tenant: &TenantId, name: &str, state: &str, age_days: i32) {
    let call = recorded(world, tenant, name, 0).await;
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO recording_upload_outbox (call_id, tenant_id, state, expected_parts, created_at, delivered_at)
             VALUES ($1::text::uuid, $2::text::uuid, $3, 1,
                     now() - make_interval(days => $4), now() - make_interval(days => $4))",
            &[&call, &tenant.as_str(), &state, &age_days],
        )
        .await
        .expect("an upload");
}

async fn uploads(world: &World, tenant: &TenantId) -> i64 {
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT count(*) FROM recording_upload_outbox WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("count")
        .get(0)
}

#[tokio::test]
async fn finished_uploads_go_by_the_old_rule_until_a_policy_names_them() {
    let world = set_up().await;
    an_upload(&world, &world.first, "delivered-old", "delivered", 10).await;
    an_upload(&world, &world.first, "delivered-new", "delivered", 2).await;
    an_upload(&world, &world.first, "due-old", "due", 100).await;
    an_upload(&world, &world.second, "delivered-old-b", "delivered", 10).await;

    let swept = sweep(&world).await;
    assert_eq!(rows_of(&swept, Kind::DeliveryOutboxes), 2);
    assert_eq!(
        uploads(&world, &world.first).await,
        2,
        "new and still queued"
    );
    assert_eq!(uploads(&world, &world.second).await, 0);

    // With a policy of its own the window is the policy's, for both states.
    apply(
        &world,
        &[(Kind::DeliveryOutboxes, rule(1, 1, 30, false))],
        Limits::default(),
    )
    .await;
    let swept = sweep(&world).await;
    assert_eq!(rows_of(&swept, Kind::DeliveryOutboxes), 1);
    assert_eq!(
        uploads(&world, &world.first).await,
        1,
        "the queued one is never swept, whatever its age"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_held_organisation_keeps_its_finished_uploads() {
    let world = set_up().await;
    an_upload(&world, &world.first, "held-delivered", "delivered", 10).await;
    an_upload(&world, &world.second, "free-delivered", "delivered", 10).await;
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.first, true)
        .await
        .expect("hold");
    sweep(&world).await;
    assert_eq!(uploads(&world, &world.first).await, 1);
    assert_eq!(uploads(&world, &world.second).await, 0);
    world.test.finish().await.expect("cleanup");
}

async fn packet_partition(database: &Database, day: &str, next: &str, packets: u32) -> String {
    let name = format!("capture_packets_{}", day.replace('-', "_"));
    let connection = database.get().await.expect("connection");
    connection
        .batch_execute(&format!(
            "CREATE TABLE IF NOT EXISTS {name} PARTITION OF capture_packets
             FOR VALUES FROM ('{day} 00:00:00+00') TO ('{next} 00:00:00+00')"
        ))
        .await
        .expect("partition");
    for index in 0..packets {
        connection
            .execute(
                &format!(
                    "INSERT INTO capture_packets (captured_at, call_id, protocol, transport,
                         source_address, source_port, destination_address, destination_port, payload)
                     VALUES ('{day}T12:00:00Z', 'call-{index}@192.0.2.10', 1, 17,
                         '192.0.2.10', 5060, '192.0.2.20', 5060, repeat('x', 2000)::bytea)"
                ),
                &[],
            )
            .await
            .expect("packet");
    }
    name
}

async fn partitions(database: &Database) -> Vec<String> {
    let rows = database
        .get()
        .await
        .expect("connection")
        .query(
            "SELECT child.relname::text FROM pg_inherits
             JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
             JOIN pg_class child ON child.oid = pg_inherits.inhrelid
             WHERE parent.oid = 'capture_packets'::regclass ORDER BY 1",
            &[],
        )
        .await
        .expect("partitions");
    rows.iter().map(|row| row.get(0)).collect()
}

#[tokio::test]
async fn the_size_limit_drops_the_oldest_whole_days_and_never_today() {
    let world = set_up().await;
    let database = &world.test.database;
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("today");
    let day = |back: i64| {
        (now - jiff::SignedDuration::from_hours(24 * back))
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date()
            .to_string()
    };
    // Far back, where the migration made nothing, so what is dropped is exactly what these made.
    let three = packet_partition(database, &day(400), &day(399), 40).await;
    let two = packet_partition(database, &day(399), &day(398), 40).await;
    let one = packet_partition(database, &day(398), &day(397), 40).await;

    // Over the limit: the oldest day goes, then the next, until what is left fits or only today remains.
    let sizes: Vec<i64> = {
        let connection = database.get().await.expect("connection");
        let mut sizes = Vec::new();
        for name in [&three, &two, &one] {
            sizes.push(
                connection
                    .query_one(
                        &format!("SELECT pg_total_relation_size('{name}')::bigint"),
                        &[],
                    )
                    .await
                    .expect("size")
                    .get(0),
            );
        }
        sizes
    };
    let total: i64 = {
        let connection = database.get().await.expect("connection");
        connection
            .query_one(
                "SELECT sum(pg_total_relation_size(child.oid))::bigint FROM pg_inherits
                 JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
                 JOIN pg_class child ON child.oid = pg_inherits.inhrelid
                 WHERE parent.oid = 'capture_packets'::regclass",
                &[],
            )
            .await
            .expect("total")
            .get(0)
    };
    // Dropping the oldest day alone is not enough, the two oldest are: the newest of the three is the control.
    let limit = total - sizes[0] - sizes[1] + 1;
    let pruned = capture::prune_with(
        database,
        &world.node,
        TracePolicy {
            retention_days: 3650,
            max_bytes: Some(limit),
        },
        now,
    )
    .await
    .expect("prune")
    .expect("the leader");
    let kept = partitions(database).await;
    assert!(!kept.contains(&three) && !kept.contains(&two), "{kept:?}");
    assert!(
        kept.contains(&one),
        "the newest old day is the control and stays"
    );
    assert!(pruned.freed_bytes >= u64::try_from(sizes[0]).unwrap());
    let today = format!(
        "capture_packets_{}",
        now.to_zoned(jiff::tz::TimeZone::UTC)
            .date()
            .to_string()
            .replace('-', "_")
    );
    assert!(kept.contains(&today), "today is never dropped");

    // A limit of one byte drops every day that is over, and still not today.
    capture::prune_with(
        database,
        &world.node,
        TracePolicy {
            retention_days: 3650,
            max_bytes: Some(1),
        },
        now,
    )
    .await
    .expect("prune")
    .expect("the leader");
    let kept = partitions(database).await;
    assert!(!kept.contains(&one) && !kept.contains(&two));
    assert!(kept.contains(&today), "{kept:?}");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_sweep_applies_the_traces_policy_and_limit_from_the_stored_policy() {
    let world = set_up().await;
    let database = &world.test.database;
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("today");
    let day = |back: i64| {
        (now - jiff::SignedDuration::from_hours(24 * back))
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date()
            .to_string()
    };
    let old = packet_partition(database, &day(20), &day(19), 3).await;
    let recent = packet_partition(database, &day(3), &day(2), 3).await;
    // No rule: the configured window is 7 days, so the 20 day old one goes and the 3 day old stays.
    let swept = sweep(&world).await;
    let kept = partitions(database).await;
    assert!(!kept.contains(&old) && kept.contains(&recent), "{kept:?}");
    assert!(rows_of(&swept, Kind::SipTraces) >= 1);

    // A rule of 1 day takes the recent one too.
    apply(
        &world,
        &[(Kind::SipTraces, rule(1, 1, 30, false))],
        Limits::default(),
    )
    .await;
    sweep(&world).await;
    assert!(!partitions(database).await.contains(&recent));
    world.test.finish().await.expect("cleanup");
}

// ── the writes ───────────────────────────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn an_organisation_may_change_only_what_the_operator_lets_it_and_only_within_the_range() {
    let world = set_up().await;
    let database = &world.test.database;

    // No policy for the kind: nothing to choose within.
    let nothing = retention::set_choice(
        database,
        Actor::Operator(&world.operator),
        &world.first,
        Kind::Recordings,
        10,
    )
    .await;
    assert!(matches!(nothing, Err(Error::Conflict(_))), "{nothing:?}");

    apply(
        &world,
        &[(Kind::Recordings, rule(30, 7, 90, false))],
        Limits::default(),
    )
    .await;
    // The operator's value must lie within the range (the refusal) and one that does is stored (the control).
    let outside = retention::set_choice(
        database,
        Actor::Operator(&world.operator),
        &world.first,
        Kind::Recordings,
        200,
    )
    .await;
    assert!(matches!(outside, Err(Error::Invalid(_))), "{outside:?}");
    retention::set_choice(
        database,
        Actor::Operator(&world.operator),
        &world.first,
        Kind::Recordings,
        14,
    )
    .await
    .expect("within the range");
    let view = retention::organisation(&*database.get().await.unwrap(), &world.first, FALLBACKS)
        .await
        .expect("view");
    assert_eq!(
        view.kinds[0].effective,
        Retention::Days {
            days: 14,
            clamped: false
        },
        "an operator's value applies though organisations may not change the kind"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn traces_for_an_organisation_are_refused_and_every_swept_kind_is_accepted() {
    let world = set_up().await;
    let database = &world.test.database;
    let traces = retention::set_choice(
        database,
        Actor::Operator(&world.operator),
        &world.first,
        Kind::SipTraces,
        30,
    )
    .await;
    assert!(matches!(traces, Err(Error::Invalid(_))), "{traces:?}");
    // The control: kinds that are swept are accepted.
    let accepted = Policy {
        rules: [
            (Kind::Recordings, rule(30, 1, 90, false)),
            (Kind::CallHistory, rule(30, 1, 90, false)),
            (Kind::Transcripts, rule(30, 1, 90, false)),
            (Kind::AuditLog, rule(30, 1, 90, false)),
            (Kind::VoicemailHeard, rule(30, 1, 90, false)),
            (Kind::VoicemailUnheard, rule(30, 1, 90, false)),
        ]
        .into(),
        limits: Limits {
            voicemail_max_messages: Some(50),
            sip_traces_max_bytes: None,
        },
    };
    retention::apply_policy(database, &world.operator, &accepted, true)
        .await
        .expect("accepted");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn applying_the_same_policy_again_changes_and_records_nothing_and_a_dropped_kind_is_cleared()
{
    let world = set_up().await;
    let database = &world.test.database;
    let policy = Policy {
        rules: [
            (Kind::Recordings, rule(30, 1, 90, true)),
            (Kind::SipTraces, rule(7, 1, 30, false)),
        ]
        .into(),
        limits: Limits {
            voicemail_max_messages: None,
            sip_traces_max_bytes: Some(1 << 30),
        },
    };
    let first = retention::apply_policy(database, &world.operator, &policy, true)
        .await
        .expect("apply");
    assert_eq!(first.changed, ["recordings", "sip_traces", "limits"]);
    let audited = |action: &'static str| async move {
        database
            .get()
            .await
            .unwrap()
            .query_one(
                "SELECT count(*) FROM audit_log WHERE action = $1",
                &[&action],
            )
            .await
            .unwrap()
            .get::<_, i64>(0)
    };
    assert_eq!(audited("deployment_retention.set").await, 3);

    let again = retention::apply_policy(database, &world.operator, &policy, true)
        .await
        .expect("again");
    assert!(again.changed.is_empty() && !again.written);
    assert_eq!(audited("deployment_retention.set").await, 3);

    // A check writes nothing and says what would change.
    let smaller = Policy {
        rules: [(Kind::Recordings, rule(30, 1, 90, true))].into(),
        limits: policy.limits,
    };
    let checked = retention::apply_policy(database, &world.operator, &smaller, false)
        .await
        .expect("check");
    assert_eq!(checked.changed, ["sip_traces"]);
    assert!(!checked.written);
    assert!(
        retention::load_policy(&*database.get().await.unwrap())
            .await
            .unwrap()
            .rules
            .contains_key(&Kind::SipTraces)
    );

    retention::apply_policy(database, &world.operator, &smaller, true)
        .await
        .expect("drop it");
    assert_eq!(audited("deployment_retention.cleared").await, 1);
    assert!(
        !retention::load_policy(&*database.get().await.unwrap())
            .await
            .unwrap()
            .rules
            .contains_key(&Kind::SipTraces)
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_write_is_refused_while_a_node_below_the_schema_is_live_and_accepted_once_it_is_gone() {
    let world = set_up().await;
    let database = &world.test.database;
    let old = instances::register(
        database,
        &instances::NodeId::parse("pbx-node-old").unwrap(),
        &instances::Role::default(),
        "test",
        108,
    )
    .await
    .expect("an older node");
    let policy = Policy {
        rules: [(Kind::Recordings, rule(30, 1, 90, false))].into(),
        limits: Limits::default(),
    };
    let refused = retention::apply_policy(database, &world.operator, &policy, true).await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    let hold =
        retention::set_organisation_hold(database, &world.operator, &world.first, true).await;
    assert!(matches!(hold, Err(Error::Conflict(_))), "{hold:?}");

    instances::deregister(database, &old)
        .await
        .expect("it left");
    retention::apply_policy(database, &world.operator, &policy, true)
        .await
        .expect("accepted without it");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_cannot_lift_the_operators_call_hold_and_the_operator_can() {
    let world = set_up().await;
    let database = &world.test.database;
    let call = recorded(&world, &world.first, "held-by-operator", 0).await;
    retention::hold_call(
        database,
        Actor::Operator(&world.operator),
        &world.first,
        &call,
    )
    .await
    .expect("hold");
    let user = organisation_user(&world).await;
    let refused = retention::release_call(database, Actor::User(&user), &world.first, &call).await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    assert!(is_held(&world, &call).await);

    retention::release_call(
        database,
        Actor::Operator(&world.operator),
        &world.first,
        &call,
    )
    .await
    .expect("the operator lifts it");
    assert!(!is_held(&world, &call).await);

    // The positive control: the organisation lifts a hold it placed itself.
    retention::hold_call(database, Actor::User(&user), &world.first, &call)
        .await
        .expect("the organisation holds");
    retention::release_call(database, Actor::User(&user), &world.first, &call)
        .await
        .expect("and lifts its own");
    assert!(!is_held(&world, &call).await);

    // A call of the other organisation is not found through this one.
    let other = recorded(&world, &world.second, "other", 0).await;
    let missing = retention::hold_call(database, Actor::User(&user), &world.first, &other).await;
    assert!(matches!(missing, Err(Error::NotFound(_))), "{missing:?}");
    world.test.finish().await.expect("cleanup");
}

async fn is_held(world: &World, call: &str) -> bool {
    world
        .test
        .database
        .get()
        .await
        .unwrap()
        .query_one(
            "SELECT legal_hold_at IS NOT NULL FROM calls WHERE id = $1::text::uuid",
            &[&call],
        )
        .await
        .unwrap()
        .get(0)
}

/// An administrator of the first organisation, as a session names them. The audit log keeps no foreign key to
/// the account, so the identity need not exist as a row.
async fn organisation_user(world: &World) -> siphon_pbx_core::sessions::SessionUser {
    siphon_pbx_core::sessions::SessionUser {
        user_id: siphon_pbx_core::UserId::new("00000000-0000-4000-8000-000000000001"),
        tenant_id: world.first.clone(),
        name: "Alex Admin".to_owned(),
        email: "admin@example.com".to_owned(),
        role: siphon_pbx_core::users::Role::Admin,
    }
}

/// A finished call of `tenant`'s that ended `age_days` ago, with no recording.
async fn a_call(world: &World, tenant: &TenantId, name: &str, age_days: i64) -> String {
    let ended = jiff::Timestamp::now() - jiff::SignedDuration::from_hours(24 * age_days);
    calls::record(
        &world.test.database,
        &instances::NodeId::default(),
        &CallRecord {
            details: CallDetails::default(),
            tenant: tenant.clone(),
            sip_call_id: format!("{name}@example.invalid"),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: ended,
            ended_at: ended,
            final_code: Some(200),
            outcome: Outcome::HungUp {
                node: NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: vec![LegRecord {
                leg_id: format!("leg-{name}"),
                sip_call_id: format!("leg-{name}@example.invalid"),
                target: "sip:203.0.113.7".to_owned(),
                aor: None,
                extension_number: None,
                started_at: ended,
                ended: None,
                kind: siphon_pbx_core::calls::LegKind::Branch,
                presented_caller: None,
            }],
        },
    )
    .await
    .expect("record the call")
}

async fn a_transcript(world: &World, tenant: &TenantId, call: &str, age_days: i32) {
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO call_transcripts (call_id, tenant_id, segments, created_at)
             VALUES ($1::text::uuid, $2::text::uuid, '[]'::jsonb, now() - make_interval(days => $3))",
            &[&call, &tenant.as_str(), &age_days],
        )
        .await
        .expect("a transcript");
}

async fn transcribed_calls(world: &World, tenant: &TenantId) -> Vec<String> {
    names(
        world,
        "SELECT calls.sip_call_id FROM call_transcripts JOIN calls ON calls.id = call_transcripts.call_id
         WHERE call_transcripts.tenant_id = $1::text::uuid ORDER BY 1",
        tenant,
    )
    .await
}

async fn kept_calls(world: &World, tenant: &TenantId) -> Vec<String> {
    names(
        world,
        "SELECT sip_call_id FROM calls WHERE tenant_id = $1::text::uuid ORDER BY 1",
        tenant,
    )
    .await
}

async fn names(world: &World, statement: &str, tenant: &TenantId) -> Vec<String> {
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query(statement, &[&tenant.as_str()])
        .await
        .expect("names")
        .iter()
        .map(|row| row.get::<_, String>(0).replace("@example.invalid", ""))
        .collect()
}

async fn count_of(world: &World, statement: &str, call: &str) -> i64 {
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(statement, &[&call])
        .await
        .expect("count")
        .get(0)
}

async fn hold(world: &World, tenant: &TenantId, call: &str) {
    retention::hold_call(
        &world.test.database,
        Actor::Operator(&world.operator),
        tenant,
        call,
    )
    .await
    .expect("hold the call");
}

#[tokio::test]
async fn transcripts_past_the_window_go_and_a_held_call_an_in_window_one_and_the_neighbour_stay() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::CallHistory, rule(365, 1, 3650, false)),
            (Kind::Transcripts, rule(10, 1, 365, true)),
        ],
        Limits::default(),
    )
    .await;
    retention::set_choice(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.second,
        Kind::Transcripts,
        90,
    )
    .await
    .expect("the neighbour keeps them longer");
    let old = a_call(&world, &world.first, "old", 40).await;
    let fresh = a_call(&world, &world.first, "fresh", 40).await;
    let held = a_call(&world, &world.first, "held", 40).await;
    let neighbour = a_call(&world, &world.second, "neighbour", 40).await;
    a_transcript(&world, &world.first, &old, 40).await;
    a_transcript(&world, &world.first, &fresh, 2).await;
    a_transcript(&world, &world.first, &held, 40).await;
    a_transcript(&world, &world.second, &neighbour, 40).await;
    hold(&world, &world.first, &held).await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::Transcripts), 1);
    assert_eq!(
        transcribed_calls(&world, &world.first).await,
        ["fresh", "held"]
    );
    assert_eq!(
        transcribed_calls(&world, &world.second).await,
        ["neighbour"]
    );
    assert_eq!(
        kept_calls(&world, &world.first).await,
        ["fresh", "held", "old"],
        "only the transcript goes; the call's own record is the call history's"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_held_organisation_keeps_its_transcripts_calls_and_audit_rows() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::CallHistory, rule(10, 1, 365, false)),
            (Kind::Transcripts, rule(10, 1, 365, false)),
            (Kind::AuditLog, rule(10, 1, 365, false)),
        ],
        Limits::default(),
    )
    .await;
    for tenant in [&world.first, &world.second] {
        let call = a_call(&world, tenant, "old", 40).await;
        a_transcript(&world, tenant, &call, 40).await;
        an_audit_row(&world, Some(tenant), "test.old", 40).await;
    }
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.first, true)
        .await
        .expect("hold");

    sweep(&world).await;

    assert_eq!(kept_calls(&world, &world.first).await, ["old"]);
    assert_eq!(transcribed_calls(&world, &world.first).await, ["old"]);
    assert_eq!(audit_rows(&world, Some(&world.first), "test.old").await, 1);
    assert!(kept_calls(&world, &world.second).await.is_empty());
    assert!(transcribed_calls(&world, &world.second).await.is_empty());
    assert_eq!(audit_rows(&world, Some(&world.second), "test.old").await, 0);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn call_history_deletes_ended_calls_past_the_window_with_their_legs_and_transcripts() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::CallHistory, rule(30, 1, 365, false))],
        Limits::default(),
    )
    .await;
    let old = a_call(&world, &world.first, "old", 40).await;
    assert_eq!(
        count_of(
            &world,
            "SELECT count(*) FROM call_legs WHERE call_id = $1::text::uuid",
            &old
        )
        .await,
        1,
        "the call has a leg to cascade"
    );
    a_call(&world, &world.first, "recent", 5).await;
    a_call(&world, &world.second, "neighbour-recent", 5).await;
    let neighbour_old = a_call(&world, &world.second, "neighbour-old", 40).await;
    let held = a_call(&world, &world.first, "held", 40).await;
    a_transcript(&world, &world.first, &old, 1).await;
    a_transcript(&world, &world.first, &held, 1).await;
    hold(&world, &world.first, &held).await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::CallHistory), 2);
    assert_eq!(
        kept_calls(&world, &world.first).await,
        ["held", "recent"],
        "the held call and the one inside the window stay beside the one that went"
    );
    assert_eq!(
        kept_calls(&world, &world.second).await,
        ["neighbour-recent"]
    );
    assert_eq!(
        count_of(
            &world,
            "SELECT count(*) FROM call_transcripts WHERE call_id = $1::text::uuid",
            &old
        )
        .await,
        0,
        "the transcript goes with its call"
    );
    assert_eq!(
        count_of(
            &world,
            "SELECT count(*) FROM call_transcripts WHERE call_id = $1::text::uuid",
            &held
        )
        .await,
        1
    );
    assert_eq!(
        count_of(
            &world,
            "SELECT count(*) FROM call_legs WHERE call_id = $1::text::uuid",
            &old
        )
        .await,
        0,
        "and the leg goes with it"
    );
    assert_eq!(
        count_of(
            &world,
            "SELECT count(*) FROM calls WHERE id = $1::text::uuid",
            &neighbour_old
        )
        .await,
        0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_still_holding_recorded_audio_or_a_queued_upload_is_left_for_the_next_sweep() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::CallHistory, rule(30, 1, 365, false))],
        Limits::default(),
    )
    .await;
    // Its audio is inside the window although the call itself ended before it, as when a batch left parts behind.
    let recorded_call = recorded(&world, &world.first, "recorded", 1).await;
    // A finished upload, and one still queued, of calls past the window.
    let delivered = a_call(&world, &world.first, "delivered", 40).await;
    let queued = a_call(&world, &world.first, "queued", 40).await;
    a_call(&world, &world.first, "plain", 40).await;
    for (call, state) in [(&delivered, "delivered"), (&queued, "due")] {
        world
            .test
            .database
            .get()
            .await
            .expect("connection")
            .execute(
                "INSERT INTO recording_upload_outbox (call_id, tenant_id, state, expected_parts)
                 VALUES ($1::text::uuid, $2::text::uuid, $3, 1)",
                &[call, &world.first.as_str(), &state],
            )
            .await
            .expect("an upload");
    }
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE calls SET started_at = now() - interval '40 days', ended_at = now() - interval '40 days'
             WHERE id = $1::text::uuid",
            &[&recorded_call],
        )
        .await
        .expect("age the call");

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::CallHistory), 2, "plain and delivered");
    assert_eq!(
        kept_calls(&world, &world.first).await,
        ["queued", "recorded"]
    );
    assert_eq!(
        parts_of(&world, &world.first).await,
        ["part-recorded"],
        "the audio was not deleted with a call that could still be asked for it"
    );

    // Once the audio is past its window the recordings step removes it and the next sweep, the call.
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE call_recordings SET created_at = now() - interval '40 days'",
            &[],
        )
        .await
        .expect("age the audio");
    sweep(&world).await;
    assert!(parts_of(&world, &world.first).await.is_empty());
    assert_eq!(kept_calls(&world, &world.first).await, ["queued"]);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_recordings_step_runs_before_call_history_so_one_sweep_clears_both() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::CallHistory, rule(30, 1, 365, false))],
        Limits::default(),
    )
    .await;
    let call = recorded(&world, &world.first, "both", 40).await;
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE calls SET started_at = now() - interval '40 days', ended_at = now() - interval '40 days'
             WHERE id = $1::text::uuid",
            &[&call],
        )
        .await
        .expect("age the call");

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::Recordings), 1);
    assert_eq!(rows_of(&swept, Kind::CallHistory), 1);
    assert!(kept_calls(&world, &world.first).await.is_empty());
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_that_has_not_ended_a_window_ago_is_never_deleted() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::CallHistory, rule(1, 1, 365, false))],
        Limits::default(),
    )
    .await;
    // Started long ago and only just over: the window runs from the end, not the start.
    let long = a_call(&world, &world.first, "long-call", 0).await;
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE calls SET started_at = now() - interval '3 days' WHERE id = $1::text::uuid",
            &[&long],
        )
        .await
        .expect("a long call");
    a_call(&world, &world.first, "gone", 3).await;

    sweep(&world).await;

    assert_eq!(kept_calls(&world, &world.first).await, ["long-call"]);
    world.test.finish().await.expect("cleanup");
}

async fn an_audit_row(world: &World, tenant: Option<&TenantId>, action: &str, age_days: i32) {
    let tenant = tenant.map(|tenant| tenant.as_str().to_owned());
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO audit_log (tenant_id, at, actor_kind, actor_id, actor_name, action, subject)
             VALUES ($1::text::uuid, now() - make_interval(days => $3), 'operator', gen_random_uuid(),
                     'Robin Hale', $2, 'subject')",
            &[&tenant, &action, &age_days],
        )
        .await
        .expect("an audit row");
}

async fn audit_rows(world: &World, tenant: Option<&TenantId>, action: &str) -> i64 {
    let tenant = tenant.map(|tenant| tenant.as_str().to_owned());
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT count(*) FROM audit_log
             WHERE tenant_id IS NOT DISTINCT FROM $1::text::uuid AND action = $2",
            &[&tenant, &action],
        )
        .await
        .expect("count")
        .get(0)
}

#[tokio::test]
async fn audit_rows_go_by_their_organisations_window_and_system_rows_by_the_deployment_default() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::AuditLog, rule(30, 1, 365, true))],
        Limits::default(),
    )
    .await;
    retention::set_choice(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.second,
        Kind::AuditLog,
        90,
    )
    .await
    .expect("the neighbour keeps its log longer");
    for tenant in [Some(&world.first), Some(&world.second), None] {
        an_audit_row(&world, tenant, "test.old", 60).await;
        an_audit_row(&world, tenant, "test.recent", 5).await;
    }

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::AuditLog), 2);
    assert_eq!(audit_rows(&world, Some(&world.first), "test.old").await, 0);
    assert_eq!(
        audit_rows(&world, Some(&world.first), "test.recent").await,
        1
    );
    assert_eq!(
        audit_rows(&world, Some(&world.second), "test.old").await,
        1,
        "sixty days is inside the neighbour's ninety"
    );
    assert_eq!(
        audit_rows(&world, None, "test.old").await,
        0,
        "a row of no organisation follows the deployment default"
    );
    assert_eq!(audit_rows(&world, None, "test.recent").await, 1);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn with_no_policy_for_the_new_kinds_nothing_of_them_is_deleted() {
    let world = set_up().await;
    let call = a_call(&world, &world.first, "ancient", 2000).await;
    a_transcript(&world, &world.first, &call, 2000).await;
    an_audit_row(&world, Some(&world.first), "test.old", 2000).await;
    an_audit_row(&world, None, "test.old", 2000).await;

    let swept = sweep(&world).await;

    for kind in [Kind::CallHistory, Kind::Transcripts, Kind::AuditLog] {
        assert_eq!(rows_of(&swept, kind), 0, "{kind:?}");
    }
    assert_eq!(kept_calls(&world, &world.first).await, ["ancient"]);
    assert_eq!(transcribed_calls(&world, &world.first).await, ["ancient"]);
    assert_eq!(audit_rows(&world, Some(&world.first), "test.old").await, 1);
    assert_eq!(audit_rows(&world, None, "test.old").await, 1);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_that_does_not_lead_deletes_no_history_transcript_or_audit_row() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::CallHistory, rule(10, 1, 365, false)),
            (Kind::Transcripts, rule(10, 1, 365, false)),
            (Kind::AuditLog, rule(10, 1, 365, false)),
        ],
        Limits::default(),
    )
    .await;
    let call = a_call(&world, &world.first, "old", 40).await;
    a_transcript(&world, &world.first, &call, 40).await;
    an_audit_row(&world, Some(&world.first), "test.old", 40).await;
    an_audit_row(&world, None, "test.old", 40).await;
    let follower = instances::register(
        &world.test.database,
        &instances::NodeId::parse("pbx-node-b").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");

    let followed = retention_sweep::run(
        &world.test.database,
        &follower,
        FALLBACKS,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .expect("sweep");

    assert!(followed.is_none());
    assert_eq!(kept_calls(&world, &world.first).await, ["old"]);
    assert_eq!(transcribed_calls(&world, &world.first).await, ["old"]);
    assert_eq!(audit_rows(&world, Some(&world.first), "test.old").await, 1);
    assert_eq!(audit_rows(&world, None, "test.old").await, 1);

    // The positive control: the leader sweeps the same data away.
    sweep(&world).await;
    assert!(kept_calls(&world, &world.first).await.is_empty());
    assert_eq!(audit_rows(&world, None, "test.old").await, 0);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_batch_limits_leave_nothing_behind_across_several_batches() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::AuditLog, rule(10, 1, 365, false))],
        Limits::default(),
    )
    .await;
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO audit_log (tenant_id, at, actor_kind, actor_id, actor_name, action, subject)
             SELECT $1::text::uuid, now() - interval '40 days', 'operator', gen_random_uuid(), 'Robin Hale',
                    'test.bulk', 'subject'
             FROM generate_series(1, 5200)",
            &[&world.first.as_str()],
        )
        .await
        .expect("a backlog");

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::AuditLog), 5200);
    assert_eq!(audit_rows(&world, Some(&world.first), "test.bulk").await, 0);
    world.test.finish().await.expect("cleanup");
}

// ---------------------------------------------------------------------------------------------------------------
// Voicemail
// ---------------------------------------------------------------------------------------------------------------

/// A mailbox of an extension's own, which is the one its phone's light follows.
async fn a_mailbox(world: &World, tenant: &TenantId, extension: &str) -> MailboxId {
    extensions::create(
        &world.test.database,
        Actor::Operator(&world.operator),
        tenant,
        &NewExtension {
            number: ExtensionId::from(extension),
            name: format!("Extension {extension}"),
            voicemail: true,
        },
    )
    .await
    .expect("extension")
    .mailbox
    .expect("a mailbox of its own")
}

/// How a stored message stands: heard `heard_days_ago` days ago, heard before heard_at existed, or not.
#[derive(Clone, Copy)]
enum Standing {
    Unheard,
    Heard(i32),
    HeardBeforeUpgrade,
}

/// A message received `age_days` ago. Its key is the Call-ID's local part, so a call recorded under the same
/// name is the call it came in on.
async fn a_message(
    world: &World,
    tenant: &TenantId,
    mailbox: &MailboxId,
    name: &str,
    age_days: i32,
    standing: Standing,
) {
    let (heard, heard_days_ago) = match standing {
        Standing::Unheard => (false, None),
        Standing::Heard(days) => (true, Some(days)),
        Standing::HeardBeforeUpgrade => (true, None),
    };
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO voicemail_messages
               (tenant_id, mailbox_id, recording_key, sip_call_id, duration_ms, audio, received_at, heard, heard_at)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, 1500, '\\x0102030405'::bytea,
                     now() - make_interval(days => $5), $6,
                     CASE WHEN $7::int IS NULL THEN NULL ELSE now() - make_interval(days => $7::int) END)",
            &[
                &tenant.as_str(),
                &mailbox.as_str(),
                &name,
                &format!("{name}@example.invalid"),
                &age_days,
                &heard,
                &heard_days_ago,
            ],
        )
        .await
        .expect("a message");
}

async fn messages_of(world: &World, mailbox: &MailboxId) -> Vec<String> {
    let rows = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query(
            "SELECT recording_key FROM voicemail_messages WHERE mailbox_id = $1::text::uuid ORDER BY recording_key",
            &[&mailbox.as_str()],
        )
        .await
        .expect("messages");
    rows.iter().map(|row| row.get(0)).collect()
}

#[tokio::test]
async fn with_no_voicemail_policy_nothing_is_deleted_however_old() {
    let world = set_up().await;
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "ancient-heard",
        3000,
        Standing::Heard(2990),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "ancient-unheard",
        3000,
        Standing::Unheard,
    )
    .await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::VoicemailHeard), 0);
    assert_eq!(rows_of(&swept, Kind::VoicemailUnheard), 0);
    assert_eq!(
        messages_of(&world, &mailbox).await,
        ["ancient-heard", "ancient-unheard"]
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_heard_message_ages_from_when_it_was_heard_and_an_old_one_from_when_it_arrived() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::VoicemailHeard, rule(10, 1, 365, true))],
        Limits::default(),
    )
    .await;
    // The second organisation chose a longer window, so the same ages leave its messages alone.
    retention::set_choice(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.second,
        Kind::VoicemailHeard,
        100,
    )
    .await
    .expect("a longer window");
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    let other = a_mailbox(&world, &world.second, "2001").await;
    // Heard 15 days ago, received long before: goes. Heard 5 days ago, received 30 days ago: stays, because
    // it is the hearing that starts the clock.
    a_message(
        &world,
        &world.first,
        &mailbox,
        "heard-15-days-ago",
        20,
        Standing::Heard(15),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "heard-5-days-ago",
        30,
        Standing::Heard(5),
    )
    .await;
    // Heard before heard_at existed: it ages from its arrival.
    a_message(
        &world,
        &world.first,
        &mailbox,
        "old-heard-arrived-15-days-ago",
        15,
        Standing::HeardBeforeUpgrade,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "old-heard-arrived-5-days-ago",
        5,
        Standing::HeardBeforeUpgrade,
    )
    .await;
    // No policy for unheard: kept for ever, however old.
    a_message(
        &world,
        &world.first,
        &mailbox,
        "unheard-ancient",
        400,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.second,
        &other,
        "other-heard-15-days-ago",
        20,
        Standing::Heard(15),
    )
    .await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::VoicemailHeard), 2);
    assert_eq!(
        messages_of(&world, &mailbox).await,
        [
            "heard-5-days-ago",
            "old-heard-arrived-5-days-ago",
            "unheard-ancient"
        ]
    );
    assert_eq!(
        messages_of(&world, &other).await,
        ["other-heard-15-days-ago"]
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_unheard_message_goes_by_its_own_window_and_never_before_a_heard_one() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::VoicemailHeard, rule(30, 1, 365, false)),
            (Kind::VoicemailUnheard, rule(60, 1, 365, false)),
        ],
        Limits::default(),
    )
    .await;
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "unheard-70-days",
        70,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "unheard-50-days",
        50,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "heard-40-days",
        45,
        Standing::Heard(40),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "heard-20-days",
        45,
        Standing::Heard(20),
    )
    .await;

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::VoicemailUnheard), 1);
    assert_eq!(rows_of(&swept, Kind::VoicemailHeard), 1);
    assert_eq!(
        messages_of(&world, &mailbox).await,
        ["heard-20-days", "unheard-50-days"]
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_held_organisation_and_a_message_of_a_held_call_keep_their_voicemail() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::VoicemailHeard, rule(10, 1, 365, false)),
            (Kind::VoicemailUnheard, rule(10, 1, 365, false)),
        ],
        Limits::default(),
    )
    .await;
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    let held_mailbox = a_mailbox(&world, &world.second, "2001").await;
    let call = a_call(&world, &world.first, "held-caller", 40).await;
    retention::hold_call(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.first,
        &call,
    )
    .await
    .expect("hold the call");
    a_message(
        &world,
        &world.first,
        &mailbox,
        "held-caller",
        40,
        Standing::Heard(30),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "held-caller-unheard-sibling",
        40,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "not-held",
        40,
        Standing::Heard(30),
    )
    .await;
    a_message(
        &world,
        &world.second,
        &held_mailbox,
        "in-held-organisation",
        40,
        Standing::Heard(30),
    )
    .await;
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.second, true)
        .await
        .expect("hold the organisation");

    sweep(&world).await;

    // The message that came in on the held call stays; the one beside it, on another call, goes. The
    // unheard message names a call that was never recorded, so it is not held either.
    assert_eq!(messages_of(&world, &mailbox).await, ["held-caller"]);
    assert_eq!(
        messages_of(&world, &held_mailbox).await,
        ["in-held-organisation"]
    );
    // The positive control: lifting the organisation's hold lets the same row go.
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.second, false)
        .await
        .expect("lift");
    sweep(&world).await;
    assert!(messages_of(&world, &held_mailbox).await.is_empty());
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_mailbox_over_its_cap_loses_its_oldest_heard_messages_first_and_never_an_unheard_one() {
    let world = set_up().await;
    apply(
        &world,
        &[],
        Limits {
            voicemail_max_messages: Some(3),
            sip_traces_max_bytes: None,
        },
    )
    .await;
    let over = a_mailbox(&world, &world.first, "2001").await;
    let under = a_mailbox(&world, &world.first, "2002").await;
    let unheard_only = a_mailbox(&world, &world.first, "2003").await;
    let held_organisation = a_mailbox(&world, &world.second, "2001").await;
    // Five messages, a cap of three: the two oldest heard ones go. Arrival order, not hearing order.
    a_message(
        &world,
        &world.first,
        &over,
        "heard-oldest",
        50,
        Standing::Heard(1),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &over,
        "heard-second-oldest",
        40,
        Standing::HeardBeforeUpgrade,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &over,
        "heard-newest",
        30,
        Standing::Heard(25),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &over,
        "unheard-old",
        45,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &over,
        "unheard-new",
        5,
        Standing::Unheard,
    )
    .await;
    // At or under the cap: untouched, however old.
    a_message(
        &world,
        &world.first,
        &under,
        "under-a",
        900,
        Standing::Heard(800),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &under,
        "under-b",
        800,
        Standing::Heard(700),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &under,
        "under-c",
        700,
        Standing::Unheard,
    )
    .await;
    // Over the cap with nothing heard: an unheard message is never deleted to make room.
    for name in ["u1", "u2", "u3", "u4", "u5"] {
        a_message(
            &world,
            &world.first,
            &unheard_only,
            name,
            10,
            Standing::Unheard,
        )
        .await;
    }
    for name in ["h1", "h2", "h3", "h4"] {
        a_message(
            &world,
            &world.second,
            &held_organisation,
            name,
            10,
            Standing::Heard(5),
        )
        .await;
    }
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.second, true)
        .await
        .expect("hold");

    let swept = sweep(&world).await;

    assert_eq!(rows_of(&swept, Kind::VoicemailHeard), 2);
    assert_eq!(
        messages_of(&world, &over).await,
        ["heard-newest", "unheard-new", "unheard-old"]
    );
    assert_eq!(
        messages_of(&world, &under).await,
        ["under-a", "under-b", "under-c"]
    );
    assert_eq!(messages_of(&world, &unheard_only).await.len(), 5);
    assert_eq!(messages_of(&world, &held_organisation).await.len(), 4);
    // The positive control: with the hold lifted the same cap trims that mailbox to three.
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.second, false)
        .await
        .expect("lift");
    sweep(&world).await;
    assert_eq!(
        messages_of(&world, &held_organisation).await,
        ["h2", "h3", "h4"]
    );
    world.test.finish().await.expect("cleanup");
}

/// A stand-in for siphon-sip's script: answers every push 204 and reports each, head and body together.
async fn a_script() -> (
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
            let _ = stream
                .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                .await;
            let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
        }
    });
    (address, receiver)
}

#[tokio::test]
async fn the_phones_of_exactly_the_mailboxes_that_lost_messages_are_told() {
    let world = set_up().await;
    apply(
        &world,
        &[(Kind::VoicemailHeard, rule(10, 1, 365, false))],
        Limits {
            voicemail_max_messages: Some(4),
            sip_traces_max_bytes: None,
        },
    )
    .await;
    let changed = a_mailbox(&world, &world.first, "2001").await;
    let untouched = a_mailbox(&world, &world.first, "2002").await;
    // Three of the first mailbox's messages go by age and one more by the cap: one push, not four.
    for name in ["old-a", "old-b", "old-c"] {
        a_message(
            &world,
            &world.first,
            &changed,
            name,
            30,
            Standing::Heard(20),
        )
        .await;
    }
    for name in ["recent-a", "recent-b", "recent-c", "recent-d", "recent-e"] {
        a_message(&world, &world.first, &changed, name, 3, Standing::Heard(1)).await;
    }
    a_message(
        &world,
        &world.first,
        &changed,
        "waiting",
        3,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &untouched,
        "fresh",
        3,
        Standing::Unheard,
    )
    .await;
    for (number, dialog) in [("2001", "phone-2001"), ("2002", "phone-2002")] {
        assert!(
            message_waiting::subscribed(
                &world.test.database,
                &world.first,
                number,
                "office.test",
                dialog,
                300
            )
            .await
            .expect("subscribed")
        );
    }
    let (address, mut pushed) = a_script().await;
    let notifier = Notifier::new(&format!("http://{address}"), "t0ken").expect("a notifier");

    sweep_telling(&world, Some(&notifier)).await;

    // Three go by age, which leaves six against a cap of four: the two oldest heard go too.
    assert_eq!(messages_of(&world, &changed).await.len(), 4);
    let request = tokio::time::timeout(std::time::Duration::from_secs(5), pushed.recv())
        .await
        .expect("a push in time")
        .expect("a push");
    assert!(
        request.starts_with("POST /message-waiting/phone-2001 HTTP/1.1"),
        "{request}"
    );
    assert!(
        request.contains("Voice-Message: 1/3 (0/0)"),
        "the push carries what the mailbox holds now: {request}"
    );
    let nothing_more =
        tokio::time::timeout(std::time::Duration::from_millis(300), pushed.recv()).await;
    assert!(
        nothing_more.is_err(),
        "one push for the mailbox that changed and none for the one that did not: {nothing_more:?}"
    );
    assert_eq!(messages_of(&world, &untouched).await, ["fresh"]);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_message_deleted_by_retention_takes_its_audio_and_its_pending_email_with_it() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::VoicemailHeard, rule(10, 1, 365, false)),
            (Kind::VoicemailUnheard, rule(10, 1, 365, false)),
        ],
        Limits::default(),
    )
    .await;
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "doomed",
        30,
        Standing::Unheard,
    )
    .await;
    a_message(&world, &world.first, &mailbox, "kept", 3, Standing::Unheard).await;
    let connection = world.test.database.get().await.expect("connection");
    connection
        .execute(
            "INSERT INTO voicemail_email_outbox (message_id, tenant_id)
             SELECT id, tenant_id FROM voicemail_messages",
            &[],
        )
        .await
        .expect("pending emails");
    drop(connection);

    sweep(&world).await;

    let connection = world.test.database.get().await.expect("connection");
    let remaining: Vec<String> = connection
        .query(
            "SELECT m.recording_key FROM voicemail_email_outbox o JOIN voicemail_messages m ON m.id = o.message_id",
            &[],
        )
        .await
        .expect("outbox")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(remaining, ["kept"]);
    let rows: i64 = connection
        .query_one("SELECT count(*) FROM voicemail_email_outbox", &[])
        .await
        .expect("count")
        .get(0);
    assert_eq!(rows, 1, "no outbox row is left naming a deleted message");
    drop(connection);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_that_does_not_lead_deletes_no_voicemail() {
    let world = set_up().await;
    apply(
        &world,
        &[
            (Kind::VoicemailHeard, rule(10, 1, 365, false)),
            (Kind::VoicemailUnheard, rule(10, 1, 365, false)),
        ],
        Limits {
            voicemail_max_messages: Some(1),
            sip_traces_max_bytes: None,
        },
    )
    .await;
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    a_message(&world, &world.first, &mailbox, "old", 30, Standing::Unheard).await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "heard-a",
        3,
        Standing::Heard(2),
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "heard-b",
        2,
        Standing::Heard(1),
    )
    .await;
    let follower = instances::register(
        &world.test.database,
        &instances::NodeId::parse("pbx-node-b").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");

    let followed = retention_sweep::run(
        &world.test.database,
        &follower,
        FALLBACKS,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .expect("sweep");

    assert!(followed.is_none());
    assert_eq!(messages_of(&world, &mailbox).await.len(), 3);
    // The positive control: the leader deletes the aged message and, to reach the cap, the oldest heard one.
    sweep(&world).await;
    assert_eq!(messages_of(&world, &mailbox).await, ["heard-b"]);
    world.test.finish().await.expect("cleanup");
}

async fn heard_at_of(world: &World, mailbox: &MailboxId, name: &str) -> Option<jiff::Timestamp> {
    let row = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT heard_at FROM voicemail_messages WHERE mailbox_id = $1::text::uuid AND recording_key = $2",
            &[&mailbox.as_str(), &name],
        )
        .await
        .expect("message");
    row.get::<_, Option<std::time::SystemTime>>(0)
        .map(|time| jiff::Timestamp::try_from(time).expect("a timestamp"))
}

#[tokio::test]
async fn hearing_a_message_records_when_once_and_a_second_playback_does_not_move_it() {
    let world = set_up().await;
    let mailbox = a_mailbox(&world, &world.first, "2001").await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "fresh",
        3,
        Standing::Unheard,
    )
    .await;
    a_message(
        &world,
        &world.first,
        &mailbox,
        "from-before",
        30,
        Standing::HeardBeforeUpgrade,
    )
    .await;
    let viewer = Viewer::Everything(world.first.clone());
    let id_of = |name: &'static str| {
        let database = world.test.database.clone();
        let mailbox = mailbox.clone();
        async move {
            let row = database
                .get()
                .await
                .expect("connection")
                .query_one(
                    "SELECT id::text FROM voicemail_messages WHERE mailbox_id = $1::text::uuid AND recording_key = $2",
                    &[&mailbox.as_str(), &name],
                )
                .await
                .expect("id");
            row.get::<_, String>(0)
        }
    };
    assert_eq!(heard_at_of(&world, &mailbox, "fresh").await, None);

    voicemail::audio(
        &world.test.database,
        None,
        &viewer,
        &mailbox,
        &id_of("fresh").await,
    )
    .await
    .expect("first playback");
    let first = heard_at_of(&world, &mailbox, "fresh")
        .await
        .expect("heard_at is set when the message is first heard");
    assert!(
        jiff::Timestamp::now().duration_since(first).as_secs() < 60,
        "{first}"
    );
    // Move it back, so a reset would be visible, then play it again.
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE voicemail_messages SET heard_at = now() - interval '5 days' WHERE recording_key = 'fresh'",
            &[],
        )
        .await
        .expect("age the hearing");
    let aged = heard_at_of(&world, &mailbox, "fresh").await;
    voicemail::audio(
        &world.test.database,
        None,
        &viewer,
        &mailbox,
        &id_of("fresh").await,
    )
    .await
    .expect("second playback");
    assert_eq!(heard_at_of(&world, &mailbox, "fresh").await, aged);

    // A message heard before the column existed keeps falling back to its arrival: hearing it again does not
    // start its clock afresh.
    voicemail::audio(
        &world.test.database,
        None,
        &viewer,
        &mailbox,
        &id_of("from-before").await,
    )
    .await
    .expect("playback of an old heard message");
    assert_eq!(heard_at_of(&world, &mailbox, "from-before").await, None);
    world.test.finish().await.expect("cleanup");
}

// ── what is stored ───────────────────────────────────────────────────────────────────────────────────

use siphon_pbx_core::storage::{self, Measured};

fn measured(
    snapshot: &storage::Snapshot,
    tenant: Option<&TenantId>,
    kind: storage::Kind,
) -> Measured {
    snapshot
        .entries
        .iter()
        .find(|entry| entry.tenant.as_ref() == tenant && entry.kind == kind)
        .cloned()
        .unwrap_or_else(|| panic!("no measurement of {kind:?} for {tenant:?}"))
}

async fn refreshed(world: &World) -> storage::Snapshot {
    storage::refresh(&world.test.database, &world.node, jiff::Timestamp::now())
        .await
        .expect("measure")
        .expect("the leader measures")
}

/// Fill both organisations with known, different amounts of every kind.
async fn fill_both(world: &World) {
    // First: two recordings, one old; one voicemail message (5 bytes of audio); a call with a transcript; two
    // audit rows.
    recorded(world, &world.first, "first-old", 40).await;
    recorded(world, &world.first, "first-new", 5).await;
    let mailbox = a_mailbox(world, &world.first, "201").await;
    a_message(
        world,
        &world.first,
        &mailbox,
        "first-message",
        3,
        Standing::Unheard,
    )
    .await;
    let call = a_call(world, &world.first, "first-call", 2).await;
    a_transcript(world, &world.first, &call, 2).await;
    an_audit_row(world, Some(&world.first), "first.one", 9).await;
    an_audit_row(world, Some(&world.first), "first.two", 1).await;
    // Second: one recording and nothing else.
    recorded(world, &world.second, "second-only", 10).await;
}

#[tokio::test]
async fn each_organisation_is_measured_for_its_own_data_and_never_for_a_neighbours() {
    let world = set_up().await;
    fill_both(&world).await;
    let snapshot = refreshed(&world).await;

    let first_recordings = measured(&snapshot, Some(&world.first), storage::Kind::Recordings);
    assert_eq!(first_recordings.rows, 2);
    assert_eq!(first_recordings.bytes, 2 * STEREO.len() as u64);
    let oldest = first_recordings.oldest_at.expect("the oldest part");
    let age = jiff::Timestamp::now().duration_since(oldest);
    assert!(
        age > jiff::SignedDuration::from_hours(24 * 39)
            && age < jiff::SignedDuration::from_hours(24 * 41),
        "{age:?}"
    );

    let second_recordings = measured(&snapshot, Some(&world.second), storage::Kind::Recordings);
    assert_eq!(second_recordings.rows, 1);
    assert_eq!(second_recordings.bytes, STEREO.len() as u64);

    // The voicemail, transcript, call and audit rows are the first's alone: the second reports zero of them,
    // with nothing oldest, rather than nothing at all.
    let voicemail = measured(&snapshot, Some(&world.first), storage::Kind::Voicemail);
    assert_eq!((voicemail.rows, voicemail.bytes), (1, 5));
    assert_eq!(
        measured(&snapshot, Some(&world.first), storage::Kind::Transcripts).rows,
        1
    );
    assert!(measured(&snapshot, Some(&world.first), storage::Kind::Transcripts).bytes > 0);
    assert!(measured(&snapshot, Some(&world.first), storage::Kind::CallHistory).rows >= 3);
    let first_audit = measured(&snapshot, Some(&world.first), storage::Kind::AuditLog);
    assert!(
        first_audit.rows >= 2 && first_audit.bytes > 0,
        "{first_audit:?}"
    );
    for kind in [storage::Kind::Voicemail, storage::Kind::Transcripts] {
        let none = measured(&snapshot, Some(&world.second), kind);
        assert_eq!(
            (none.rows, none.bytes, none.oldest_at),
            (0, 0, None),
            "{kind:?}"
        );
    }
    // Every organisation has an entry for every per-organisation kind, and the deployment has the traces.
    for tenant in [&world.first, &world.second] {
        for kind in storage::Kind::PER_ORGANISATION {
            measured(&snapshot, Some(tenant), kind);
        }
    }
    measured(&snapshot, None, storage::Kind::SipTraces);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_new_measurement_replaces_the_last_instead_of_adding_to_it() {
    let world = set_up().await;
    fill_both(&world).await;
    assert_eq!(
        measured(
            &refreshed(&world).await,
            Some(&world.first),
            storage::Kind::Recordings
        )
        .rows,
        2
    );
    // The window deletes the old part; the next measurement says so.
    apply(
        &world,
        &[(Kind::Recordings, rule(30, 7, 60, false))],
        Limits::default(),
    )
    .await;
    sweep(&world).await;
    let after = refreshed(&world).await;
    assert_eq!(
        measured(&after, Some(&world.first), storage::Kind::Recordings).rows,
        1
    );
    assert_eq!(
        after
            .entries
            .iter()
            .filter(|entry| entry.tenant.as_ref() == Some(&world.first)
                && entry.kind == storage::Kind::Recordings)
            .count(),
        1,
        "one row per organisation and kind"
    );
    // What was read back from the database is what was returned.
    let loaded = storage::load(&*world.test.database.get().await.expect("connection"))
        .await
        .expect("load")
        .expect("a snapshot");
    assert_eq!(loaded.entries.len(), after.entries.len());
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_node_that_does_not_lead_measures_and_stores_nothing() {
    let world = set_up().await;
    fill_both(&world).await;
    let follower = instances::register(
        &world.test.database,
        &instances::NodeId::parse("pbx-node-b").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
    let followed = storage::refresh(&world.test.database, &follower, jiff::Timestamp::now())
        .await
        .expect("measure");
    assert!(followed.is_none());
    assert!(
        storage::load(&*world.test.database.get().await.expect("connection"))
            .await
            .expect("load")
            .is_none(),
        "a follower wrote a snapshot"
    );
    // The positive control: the leader measures the same data.
    assert!(
        measured(
            &refreshed(&world).await,
            Some(&world.first),
            storage::Kind::Recordings
        )
        .rows
            > 0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn captured_sip_belongs_to_no_organisation_and_is_measured_by_its_partitions() {
    let world = set_up().await;
    let day = packet_partition(&world.test.database, "2026-03-04", "2026-03-05", 3).await;
    packet_partition(&world.test.database, "2026-03-05", "2026-03-06", 2).await;
    let snapshot = refreshed(&world).await;
    let traces = measured(&snapshot, None, storage::Kind::SipTraces);
    assert_eq!(traces.rows, 5);
    let size: i64 = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT sum(pg_total_relation_size(child.oid))::bigint FROM pg_inherits
             JOIN pg_class child ON child.oid = pg_inherits.inhrelid
             WHERE pg_inherits.inhparent = 'capture_packets'::regclass",
            &[],
        )
        .await
        .expect("size")
        .get(0);
    assert_eq!(traces.bytes, u64::try_from(size).unwrap());
    assert_eq!(
        traces.oldest_at.expect("oldest").to_string(),
        "2026-03-04T12:00:00Z",
        "{day}"
    );
    // No organisation reports any of it.
    assert!(
        snapshot
            .entries
            .iter()
            .filter(|entry| entry.kind == storage::Kind::SipTraces)
            .all(|entry| entry.tenant.is_none())
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_view_sets_each_value_beside_what_the_policy_keeps_it_for() {
    let world = set_up().await;
    fill_both(&world).await;
    // Before the first measurement there is no snapshot, and the view says so rather than showing zeros.
    let empty = storage::view(
        &*world.test.database.get().await.expect("connection"),
        FALLBACKS,
    )
    .await
    .expect("view");
    assert!(empty.measured_at.is_none());
    assert_eq!(empty.organisations.len(), 2);
    assert!(
        empty
            .organisations
            .iter()
            .all(|entry| entry.kinds.is_empty())
    );

    apply(
        &world,
        &[
            (Kind::Recordings, rule(30, 7, 60, false)),
            (Kind::VoicemailHeard, rule(14, 7, 60, false)),
            (Kind::VoicemailUnheard, rule(60, 7, 90, false)),
        ],
        Limits::default(),
    )
    .await;
    retention::set_choice(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.second,
        Kind::Recordings,
        10,
    )
    .await
    .expect("the operator sets one organisation");
    refreshed(&world).await;
    let view = storage::view(
        &*world.test.database.get().await.expect("connection"),
        FALLBACKS,
    )
    .await
    .expect("view");
    assert!(view.measured_at.is_some());
    let entry = |name: &str| {
        view.organisations
            .iter()
            .find(|entry| entry.name == name)
            .expect("organisation")
    };
    let kind_of = |entry: &storage::OrganisationStorage, kind: storage::Kind| {
        entry
            .kinds
            .iter()
            .find(|candidate| candidate.kind == kind)
            .expect("kind")
            .clone()
    };
    let office = entry("Example Office");
    let workshop = entry("Example Workshop");
    let office_recordings = kind_of(office, storage::Kind::Recordings);
    assert_eq!(office_recordings.rows, 2);
    assert_eq!(
        office_recordings.retention[0].effective,
        Retention::Days {
            days: 30,
            clamped: false
        }
    );
    let workshop_recordings = kind_of(workshop, storage::Kind::Recordings);
    assert_eq!(workshop_recordings.rows, 1);
    assert_eq!(
        workshop_recordings.retention[0].effective,
        Retention::Days {
            days: 10,
            clamped: false
        }
    );
    // Voicemail has two windows, heard and unheard, and shows both.
    let voicemail = kind_of(office, storage::Kind::Voicemail);
    let windows: Vec<_> = voicemail
        .retention
        .iter()
        .map(|window| (window.kind, window.effective))
        .collect();
    assert_eq!(
        windows,
        [
            (
                Kind::VoicemailHeard,
                Retention::Days {
                    days: 14,
                    clamped: false
                }
            ),
            (
                Kind::VoicemailUnheard,
                Retention::Days {
                    days: 60,
                    clamped: false
                }
            ),
        ]
    );
    // No policy for call history: kept for ever, and it says so.
    assert_eq!(
        kind_of(office, storage::Kind::CallHistory).retention[0].effective,
        Retention::Forever
    );
    // The totals are the organisations' sum, and the traces are the deployment's.
    let total = |kind: storage::Kind| {
        view.totals
            .iter()
            .find(|candidate| candidate.kind == kind)
            .expect("total")
            .clone()
    };
    assert_eq!(total(storage::Kind::Recordings).rows, 3);
    assert_eq!(
        total(storage::Kind::Recordings).bytes,
        office_recordings.bytes + workshop_recordings.bytes
    );
    assert_eq!(total(storage::Kind::SipTraces).rows, 0);
    assert_eq!(
        office.total_bytes,
        office.kinds.iter().map(|kind| kind.bytes).sum::<u64>()
    );
    // An organisation under hold shows that nothing is deleted by age.
    retention::set_organisation_hold(&world.test.database, &world.operator, &world.second, true)
        .await
        .expect("hold");
    let held = storage::view(
        &*world.test.database.get().await.expect("connection"),
        FALLBACKS,
    )
    .await
    .expect("view");
    let workshop = held
        .organisations
        .iter()
        .find(|entry| entry.name == "Example Workshop")
        .expect("organisation");
    assert!(workshop.held);
    assert_eq!(
        kind_of(workshop, storage::Kind::Recordings).retention[0].effective,
        Retention::Held
    );
    world.test.finish().await.expect("cleanup");
}
