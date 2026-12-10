//! The call detail records against a real Postgres: queued in the transaction that writes the call, frozen
//! exactly once by the worker, read back in an order no late commit can land behind, and kept by their own
//! retention.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::time::Duration;

use siphon_pbx_core::call_recordings::{self, Format, NewPart};
use siphon_pbx_core::calls::{
    self, CallDetails, CallRecord, EndedBy, LegEnd, LegKind, LegOutcome, LegRecord,
};
use siphon_pbx_core::cdr::{self, Scope};
use siphon_pbx_core::cdr_freeze::{self, Worker};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::retention::{self, Fallbacks, Kind, Limits, Policy, Rule};
use siphon_pbx_core::retention_sweep;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::{TenantId, instances, leader, tenants};
use siphon_pbx_flow::executor::Outcome;
use siphon_pbx_flow::ids::ExtensionId;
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

/// A call of `tenant` that ended `age` ago, answered by extension 101, with one answered leg.
async fn a_call(world: &World, tenant: &TenantId, name: &str, age: Duration) -> String {
    let ended = jiff::Timestamp::now() - jiff::SignedDuration::try_from(age).unwrap();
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
            legs: vec![LegRecord {
                leg_id: format!("leg-{name}"),
                sip_call_id: format!("leg-{name}@example.invalid"),
                target: "sip:101@192.0.2.10:5060".to_owned(),
                aor: Some("sip:101@example.com".to_owned()),
                extension_number: Some("101".to_owned()),
                started_at: started + jiff::SignedDuration::from_secs(1),
                ended: Some(LegEnd {
                    outcome: LegOutcome::Answered,
                    code: Some(200),
                    reason: None,
                    at: started + jiff::SignedDuration::from_secs(2),
                }),
                kind: LegKind::Branch,
                presented_caller: None,
            }],
        },
    )
    .await
    .expect("record the call")
}

async fn count(world: &World, sql: &str) -> i64 {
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

async fn freeze(world: &World) -> cdr_freeze::Pass {
    Worker::new(world.test.database.clone())
        .freeze_due()
        .await
        .expect("freeze")
}

/// The records in one read from the start, straight after the freeze that committed them: no waiting, since
/// nothing on the server but the inserts into `cdrs` decides what a read can see.
async fn read(world: &World, scope: Scope<'_>) -> Vec<cdr::Stored> {
    cdr::page(&world.test.database, scope, None, 100)
        .await
        .expect("page")
        .records
}

#[tokio::test]
async fn a_call_queues_its_record_in_the_transaction_that_writes_it() {
    let world = set_up().await;
    let call = a_call(&world, &world.first, "queued", Duration::ZERO).await;
    let row = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT tenant_id::text, attempts,
                    due_at - (SELECT ended_at FROM calls WHERE id = $1::text::uuid)
                      = interval '15 seconds'
             FROM cdr_outbox WHERE call_id = $1::text::uuid",
            &[&call],
        )
        .await
        .expect("queued with the call");
    assert_eq!(row.get::<_, String>(0), world.first.as_str());
    assert_eq!(row.get::<_, i32>(1), 0);
    assert!(row.get::<_, bool>(2), "due the settle window after the end");

    // The control: a call that is refused leaves nothing queued, so the queue follows the call and not
    // the attempt.
    let queued = count(&world, "SELECT count(*) FROM cdr_outbox").await;
    let refused = calls::record(
        &world.test.database,
        &instances::NodeId::default(),
        &CallRecord {
            details: CallDetails::default(),
            tenant: world.first.clone(),
            sip_call_id: "refused@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: String::new(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: jiff::Timestamp::now(),
            ended_at: jiff::Timestamp::now() - jiff::SignedDuration::from_secs(5),
            final_code: None,
            outcome: Outcome::CallerHungUp { node: None },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await;
    assert!(refused.is_err());
    assert_eq!(
        count(&world, "SELECT count(*) FROM cdr_outbox").await,
        queued
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_due_call_is_frozen_once_and_a_call_not_yet_due_waits() {
    let world = set_up().await;
    let due = a_call(&world, &world.first, "due", Duration::from_secs(60)).await;
    let waiting = a_call(&world, &world.first, "waiting", Duration::ZERO).await;
    // A recording and a leg another node appended after the call was written both belong to the record.
    call_recordings::store(
        &world.test.database,
        &world.first,
        &due,
        &NewPart {
            position: 1,
            started_at: jiff::Timestamp::now(),
            key: "part-due",
            format: Format::OggOpus,
            source: call_recordings::Source::Own,
            audio: STEREO,
        },
    )
    .await
    .expect("store the part");
    let appended = calls::append_hop_legs(
        &world.test.database,
        &instances::NodeId::default(),
        "leg-due@example.invalid",
        &[LegRecord {
            leg_id: "hop-leg".to_owned(),
            sip_call_id: "hop-leg@example.invalid".to_owned(),
            target: "sip:102@192.0.2.11:5060".to_owned(),
            aor: Some("sip:102@example.com".to_owned()),
            extension_number: Some("102".to_owned()),
            started_at: jiff::Timestamp::now() - jiff::SignedDuration::from_secs(80),
            ended: None,
            kind: LegKind::Branch,
            presented_caller: None,
        }],
    )
    .await
    .expect("append");
    assert!(appended);

    let pass = freeze(&world).await;
    assert_eq!(pass.frozen, 1);
    assert_eq!(count(&world, "SELECT count(*) FROM cdrs").await, 1);
    assert_eq!(
        count(&world, "SELECT count(*) FROM cdr_outbox").await,
        1,
        "only the call that is not due yet is still queued"
    );
    let row = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT call_id::text, record::text FROM cdrs", &[])
        .await
        .expect("the record");
    assert_eq!(row.get::<_, String>(0), due);
    let record: serde_json::Value = serde_json::from_str(&row.get::<_, String>(1)).unwrap();
    assert_eq!(record["version"], 1);
    assert_eq!(record["call_id"], due.as_str());
    assert_eq!(record["organisation"]["id"], world.first.as_str());
    assert_eq!(record["organisation"]["name"], "Example Office");
    assert_eq!(record["disposition"], "answered");
    assert_eq!(record["billable_ms"], 28000);
    assert_eq!(record["handled_by"]["kind"], "extension");
    assert_eq!(record["handled_by"]["id"], "101");
    assert_eq!(record["legs"].as_array().unwrap().len(), 2);
    assert_eq!(record["legs"][1]["to"], "102");
    assert_eq!(record["recordings"].as_array().unwrap().len(), 1);
    assert_ne!(record["call_id"], waiting.as_str());

    // Frozen twice is frozen once: the same call queued again changes nothing, and the queue drains.
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO cdr_outbox (call_id, tenant_id, due_at)
             VALUES ($1::text::uuid, $2::text::uuid, now())",
            &[&due, &world.first.as_str()],
        )
        .await
        .expect("queue it again");
    let again = freeze(&world).await;
    assert_eq!(again.frozen, 1);
    assert_eq!(count(&world, "SELECT count(*) FROM cdrs").await, 1);
    let after: String = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT record::text FROM cdrs", &[])
        .await
        .expect("the record")
        .get(0);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&after).unwrap(),
        record,
        "a second freeze does not rewrite the record"
    );
    assert_eq!(count(&world, "SELECT count(*) FROM cdr_outbox").await, 1);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_queue_entry_whose_call_is_gone_is_dropped_and_counted() {
    let world = set_up().await;
    let before = cdr_freeze::counters().dropped;
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO cdr_outbox (call_id, tenant_id, due_at)
             VALUES (gen_random_uuid(), $1::text::uuid, now())",
            &[&world.first.as_str()],
        )
        .await
        .expect("queue a call that does not exist");
    // The control: a real call due at the same time is frozen beside it.
    a_call(&world, &world.first, "real", Duration::from_secs(60)).await;

    let pass = freeze(&world).await;
    assert_eq!((pass.dropped, pass.frozen), (1, 1));
    assert!(cdr_freeze::counters().dropped > before);
    assert_eq!(count(&world, "SELECT count(*) FROM cdr_outbox").await, 0);
    assert_eq!(count(&world, "SELECT count(*) FROM cdrs").await, 1);
    let depth = cdr_freeze::depth(&world.test.database)
        .await
        .expect("depth");
    assert_eq!((depth.queued, depth.due), (0, 0));
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_cursor_returns_every_record_once_in_order_and_a_scope_only_its_own() {
    let world = set_up().await;
    for name in ["a", "b", "c"] {
        a_call(&world, &world.first, name, Duration::from_secs(60)).await;
    }
    a_call(&world, &world.second, "other", Duration::from_secs(60)).await;
    assert_eq!(freeze(&world).await.frozen, 4);

    let everything = read(&world, Scope::All).await;
    assert_eq!(everything.len(), 4);
    let mine = read(&world, Scope::Tenant(&world.first)).await;
    assert_eq!(mine.len(), 3, "the other organisation's record is not here");
    assert!(mine.iter().all(|stored| stored.tenant == world.first));

    // Two at a time: the pages tile the list, with no repeat and no gap, in the order of a single read.
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = cdr::page(&world.test.database, Scope::All, cursor.as_ref(), 2)
            .await
            .expect("page");
        pages += 1;
        seen.extend(
            page.records
                .iter()
                .map(|stored| stored.record["call_id"].clone()),
        );
        cursor = page.records.last().map(|stored| stored.cursor);
        if !page.more {
            break;
        }
        assert!(pages < 10);
    }
    assert_eq!(pages, 2);
    let in_one_read: Vec<_> = everything
        .iter()
        .map(|stored| stored.record["call_id"].clone())
        .collect();
    assert_eq!(seen, in_one_read);

    // Caught up is an empty page that still takes the cursor, and a cursor survives its encoding.
    let cursor = cdr::Cursor::decode(&cursor.unwrap().encode()).expect("a cursor");
    let empty = cdr::page(&world.test.database, Scope::All, Some(&cursor), 2)
        .await
        .expect("page");
    assert!(empty.records.is_empty() && !empty.more);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn reading_newest_first_tiles_the_same_records_in_reverse_and_ends_at_the_first() {
    let world = set_up().await;
    for name in ["a", "b", "c", "d", "e"] {
        a_call(&world, &world.first, name, Duration::from_secs(60)).await;
    }
    assert_eq!(freeze(&world).await.frozen, 5);
    let oldest_first = cdr::page(&world.test.database, Scope::All, None, 100)
        .await
        .expect("page")
        .records;
    let expected: Vec<_> = oldest_first
        .iter()
        .rev()
        .map(|stored| stored.record["call_id"].clone())
        .collect();

    // Two at a time from the newest: no repeat, no gap, the whole list backwards, and the last page says so.
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = cdr::page_in(
            &world.test.database,
            Scope::All,
            cdr::Order::Newest,
            cursor.as_ref(),
            2,
        )
        .await
        .expect("page");
        pages += 1;
        seen.extend(
            page.records
                .iter()
                .map(|stored| stored.record["call_id"].clone()),
        );
        cursor = page.records.last().map(|stored| stored.cursor);
        if !page.more {
            break;
        }
        assert!(pages < 10);
    }
    assert_eq!(pages, 3);
    assert_eq!(seen, expected);

    // Past the first record there is nothing, and the positive control: oldest first from that cursor still
    // reads the others, so the emptiness is the direction and not a broken cursor.
    let past = cdr::page_in(
        &world.test.database,
        Scope::All,
        cdr::Order::Newest,
        cursor.as_ref(),
        2,
    )
    .await
    .expect("page");
    assert!(past.records.is_empty() && !past.more);
    let forward = cdr::page(&world.test.database, Scope::All, cursor.as_ref(), 10)
        .await
        .expect("page");
    assert_eq!(forward.records.len(), 4);
    assert!(cdr::Order::parse("sideways").is_err());
    world.test.finish().await.expect("cleanup");
}

/// Two freezes at once: the second cannot take its `seq` until the first has committed, so `seq` order is commit
/// order and a cursor on the highest `seq` read can never have an open transaction behind it. The control is
/// that the second goes through the moment the first commits, and a read straight after a freeze commit holds
/// its record with no waiting.
#[tokio::test]
async fn an_insert_waits_for_the_one_before_it_to_commit_so_a_cursor_never_skips_a_record() {
    let world = set_up().await;
    let database = world.test.database.clone();
    let tenant = world.first.clone();
    let now = jiff::Timestamp::now();
    let first_call = "00000000-0000-4000-8000-0000000000a1";
    let second_call = "00000000-0000-4000-8000-0000000000a2";

    // A takes its position first and stays open.
    let mut open = database.get().await.expect("connection");
    let transaction_a = open.transaction().await.expect("begin A");
    let seq_a = cdr::insert(
        &transaction_a,
        first_call,
        &tenant,
        now,
        now,
        "{\"marker\": \"A\"}",
    )
    .await
    .expect("A")
    .expect("A is new");

    // B starts while A is open and cannot get past the lock.
    let second = tokio::spawn({
        let database = database.clone();
        let tenant = tenant.clone();
        async move {
            let mut connection = database.get().await.expect("connection");
            let transaction = connection.transaction().await.expect("begin B");
            let seq = cdr::insert(
                &transaction,
                second_call,
                &tenant,
                now,
                now,
                "{\"marker\": \"B\"}",
            )
            .await
            .expect("B")
            .expect("B is new");
            transaction.commit().await.expect("commit B");
            seq
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!second.is_finished(), "B went ahead of an open A");
    assert_eq!(
        read(&world, Scope::All).await.len(),
        0,
        "neither is visible while A is open"
    );

    // A commits, B goes through, and B's position is after A's.
    transaction_a.commit().await.expect("commit A");
    drop(open);
    let seq_b = second.await.expect("B finished");
    assert!(seq_b > seq_a, "B took a position before A: {seq_b} {seq_a}");

    // Straight after: both are there, in order, and a cursor on the first returns the second.
    let both = read(&world, Scope::All).await;
    let markers: Vec<_> = both
        .iter()
        .map(|stored| stored.record["marker"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(markers, ["A", "B"]);
    let after_a = cdr::page(&database, Scope::All, Some(&both[0].cursor), 100)
        .await
        .expect("page");
    assert_eq!(after_a.records.len(), 1);
    assert_eq!(after_a.records[0].record["marker"], "B");

    // A second insert of the same call is no new row.
    let mut connection = database.get().await.expect("connection");
    let transaction = connection.transaction().await.expect("begin");
    assert_eq!(
        cdr::insert(&transaction, first_call, &tenant, now, now, "{}")
            .await
            .expect("again"),
        None
    );
    transaction.commit().await.expect("commit");
    world.test.finish().await.expect("cleanup");
}

fn rule(default_days: i32) -> Rule {
    Rule {
        default_days,
        min_days: 1,
        max_days: 365,
        organisations_may_change: false,
    }
}

#[tokio::test]
async fn the_retention_sweep_keeps_records_until_a_rule_bounds_them() {
    let world = set_up().await;
    let node = instances::register(
        &world.test.database,
        &instances::NodeId::parse("pbx-node-a").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
    assert_eq!(
        leader::claim(&world.test.database, &node, leader::LEASE)
            .await
            .expect("claim"),
        leader::Lease::Held
    );
    let day = Duration::from_secs(24 * 3600);
    a_call(&world, &world.first, "old", day * 40).await;
    a_call(&world, &world.first, "recent", day * 5).await;
    a_call(&world, &world.second, "other-old", day * 40).await;
    assert_eq!(freeze(&world).await.frozen, 3);
    let sweep = || async {
        retention_sweep::run(
            &world.test.database,
            &node,
            FALLBACKS,
            None,
            jiff::Timestamp::now(),
        )
        .await
        .expect("sweep")
        .expect("the leader sweeps")
    };

    // No rule: every record stays, however old.
    let swept = sweep().await;
    assert!(swept.iter().all(|step| step.kind != Kind::Cdrs));
    assert_eq!(count(&world, "SELECT count(*) FROM cdrs").await, 3);

    // With a rule, the records past the window go, the one inside it and the other organisation's (which is
    // past it too, so it goes as well, by the same window) are decided by their own end time.
    retention::apply_policy(
        &world.test.database,
        &world.operator,
        &Policy {
            rules: BTreeMap::from([(Kind::Cdrs, rule(30))]),
            limits: Limits::default(),
        },
        true,
    )
    .await
    .expect("apply the policy");
    let swept = sweep().await;
    let removed: u64 = swept
        .iter()
        .filter(|step| step.kind == Kind::Cdrs)
        .map(|step| step.rows)
        .sum();
    assert_eq!(removed, 2);
    let left = read(&world, Scope::All).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].record["sip_call_id"], "recent@example.invalid");

    // A held call keeps its record past the window.
    a_call(&world, &world.first, "held-old", day * 40).await;
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE calls SET legal_hold_at = now(), legal_hold_by = 'organisation'
             WHERE sip_call_id = 'held-old@example.invalid'",
            &[],
        )
        .await
        .expect("hold");
    freeze(&world).await;
    sweep().await;
    assert_eq!(count(&world, "SELECT count(*) FROM cdrs").await, 2);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_call_history_sweep_leaves_a_call_whose_record_is_still_queued_and_a_frozen_one_needs_no_call()
 {
    let world = set_up().await;
    let node = instances::register(
        &world.test.database,
        &instances::NodeId::parse("pbx-node-a").unwrap(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
    leader::claim(&world.test.database, &node, leader::LEASE)
        .await
        .expect("claim");
    let day = Duration::from_secs(24 * 3600);
    a_call(&world, &world.first, "unfrozen", day * 40).await;
    a_call(&world, &world.first, "frozen", day * 40).await;
    // Freeze only the second: the first has its row taken out of reach by a later due time.
    world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE cdr_outbox SET due_at = now() + interval '1 hour'
             WHERE call_id = (SELECT id FROM calls WHERE sip_call_id = 'unfrozen@example.invalid')",
            &[],
        )
        .await
        .expect("push it back");
    assert_eq!(freeze(&world).await.frozen, 1);
    retention::apply_policy(
        &world.test.database,
        &world.operator,
        &Policy {
            rules: BTreeMap::from([(Kind::CallHistory, rule(30))]),
            limits: Limits::default(),
        },
        true,
    )
    .await
    .expect("apply the policy");
    retention_sweep::run(
        &world.test.database,
        &node,
        FALLBACKS,
        None,
        jiff::Timestamp::now(),
    )
    .await
    .expect("sweep");
    let kept: Vec<String> = world
        .test
        .database
        .get()
        .await
        .expect("connection")
        .query("SELECT sip_call_id FROM calls ORDER BY sip_call_id", &[])
        .await
        .expect("calls")
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(kept, ["unfrozen@example.invalid"]);
    assert_eq!(
        count(&world, "SELECT count(*) FROM cdrs").await,
        1,
        "the frozen record outlived its call"
    );
    world.test.finish().await.expect("cleanup");
}
