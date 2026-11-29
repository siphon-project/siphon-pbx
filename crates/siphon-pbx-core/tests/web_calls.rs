//! Web-call tokens against a real Postgres: issuing under the per-minute limit, the atomic consume (one
//! winner among concurrent presenters, no token spent on a refusal), the cross-node concurrency limit, the
//! sweep, the restart reconcile and retention. Every refusal has its positive control beside it.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::instances::{self, NodeId};
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::web_calls::{
    self, Consumption, Issuance, Limits, NewWebCall, Release, State, Target,
};
use siphon_pbx_core::{FlowId, TenantId, directory, flows, leader, tenants};
use siphon_pbx_flow::model::{Block, Edge, Flow, FlowDirection, Inbound, Node, Position, port};
use siphon_pbx_flow::schedule::ZoneName;

fn at(seconds: i64) -> jiff::Timestamp {
    "2026-11-28T09:00:00Z".parse::<jiff::Timestamp>().unwrap()
        + jiff::SignedDuration::from_secs(seconds)
}

struct World {
    test: TestDatabase,
    operator: SessionOperator,
    office: TenantId,
    workshop: TenantId,
    /// A published flow of the office.
    flow: FlowId,
}

async fn organisation(database: &Database, operator: &SessionOperator, name: &str) -> TenantId {
    tenants::create(
        database,
        operator,
        &Organisation {
            name: name.to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").unwrap(),
        },
        &siphon_pbx_flow::numbers::NumberPlan {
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

/// Publish a flow of `tenant` that hangs up and claims `numbers`; its id.
async fn publish(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    name: &str,
    numbers: &[&str],
) -> FlowId {
    let by = Actor::Operator(operator);
    // A flow may claim only a number its organisation owns.
    for number in numbers {
        siphon_pbx_core::numbers::add(
            database,
            by,
            tenant,
            &siphon_pbx_core::numbers::NumberEntry {
                from: (*number).to_owned(),
                to: None,
                label: None,
                trunk: None,
            },
        )
        .await
        .expect("an owned number");
    }
    let created = flows::create(database, by, tenant, name, FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    let flow = Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: "inbound".into(),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: numbers.iter().map(|number| (*number).to_owned()).collect(),
                    ..Inbound::default()
                }),
            },
            Node {
                id: "bye".into(),
                position: Position::default(),
                label: None,
                block: Block::HangUp,
            },
        ],
        edges: vec![Edge {
            from: "inbound".into(),
            port: port::NEXT.into(),
            to: "bye".into(),
        }],
    };
    flows::save_draft(database, tenant, &id, 1, &flow)
        .await
        .expect("save");
    let seen = directory::load(database, tenant, at(0))
        .await
        .expect("directory");
    let published = flows::publish(database, by, tenant, &id, 2, &seen)
        .await
        .expect("publish");
    assert!(
        matches!(published, flows::PublishOutcome::Published { .. }),
        "the flow {name} was not published: {published:?}"
    );
    id
}

async fn set_up() -> World {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let operator = SessionOperator {
        operator_id: operators::create_first(
            database,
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
    let office = organisation(database, &operator, "Example Office").await;
    let workshop = organisation(database, &operator, "Example Workshop").await;
    let flow = publish(database, &operator, &office, "Web line", &["+15550100"]).await;
    World {
        test,
        operator,
        office,
        workshop,
        flow,
    }
}

fn node(name: &str) -> NodeId {
    NodeId::parse(name).unwrap()
}

fn for_flow(flow: &FlowId) -> NewWebCall {
    NewWebCall {
        target: Target::Flow(flow.clone()),
        marker: Some("order-77".to_owned()),
        caller_name: Some("Ada".to_owned()),
        ttl_secs: None,
    }
}

async fn issued(
    world: &World,
    tenant: &TenantId,
    new: &NewWebCall,
    now: jiff::Timestamp,
) -> web_calls::Issued {
    match web_calls::issue(&world.test.database, tenant, new, now)
        .await
        .expect("issue")
    {
        Issuance::Issued(issued) => issued,
        other => panic!("expected a token, got {other:?}"),
    }
}

async fn present(
    world: &World,
    token: &str,
    domain: &TenantId,
    node_name: &str,
    sip_call_id: &str,
    now: jiff::Timestamp,
) -> Consumption {
    web_calls::consume(
        &world.test.database,
        token,
        Some(domain),
        "web-call",
        &node(node_name),
        None,
        sip_call_id,
        now,
    )
    .await
    .expect("consume")
}

fn admitted(consumption: &Consumption) -> &web_calls::Admitted {
    match consumption {
        Consumption::Admitted(admitted) => admitted,
        other => panic!("expected the call to be admitted, got {other:?}"),
    }
}

#[tokio::test]
async fn a_token_has_the_planned_shape_and_only_its_hash_is_stored() {
    let world = set_up().await;
    let token = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    assert!(token.token.starts_with("swc_"), "{}", token.token);
    assert_eq!(token.token.len(), 4 + 64);
    assert!(
        token.token[4..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    );
    assert_eq!(token.expires_at, at(30));
    // The plaintext is nowhere in the table.
    let connection = world.test.database.get().await.unwrap();
    let hits: i64 = connection
        .query_one(
            "SELECT count(*) FROM web_call_tokens WHERE position($1 in token_hash::text) > 0",
            &[&token.token],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(hits, 0);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn exactly_one_of_two_concurrent_presenters_of_one_token_is_admitted() {
    let world = set_up().await;
    let database = &world.test.database;
    let token = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let (node_a, node_b) = (node("a"), node("b"));
    let first = web_calls::consume(
        database,
        &token.token,
        Some(&world.office),
        "web-call",
        &node_a,
        None,
        "call-1",
        at(1),
    );
    let second = web_calls::consume(
        database,
        &token.token,
        Some(&world.office),
        "web-call",
        &node_b,
        None,
        "call-2",
        at(1),
    );
    let (first, second) = tokio::join!(first, second);
    let results = [first.expect("first"), second.expect("second")];
    let winners = results
        .iter()
        .filter(|result| matches!(result, Consumption::Admitted(_)))
        .count();
    let losers = results
        .iter()
        .filter(|result| matches!(result, Consumption::Used))
        .count();
    assert_eq!((winners, losers), (1, 1), "{results:?}");
    // Positive control: the winner carries what the token was bound to.
    let winner = results
        .iter()
        .map(admitted_or_none)
        .find_map(|winner| winner)
        .expect("a winner");
    assert_eq!(winner.marker.as_deref(), Some("order-77"));
    assert_eq!(winner.caller_name.as_deref(), Some("Ada"));
    assert_eq!(winner.number, "web-call");
    assert_eq!(winner.flow.flow_id, world.flow);
    assert_eq!(
        web_calls::live_count(database, &world.office)
            .await
            .unwrap(),
        1
    );
    // And a later presenter is refused too: single use.
    let again = present(&world, &token.token, &world.office, "a", "call-3", at(2)).await;
    assert!(matches!(again, Consumption::Used), "{again:?}");
    world.test.finish().await.expect("cleanup");
}

fn admitted_or_none(consumption: &Consumption) -> Option<&web_calls::Admitted> {
    match consumption {
        Consumption::Admitted(admitted) => Some(admitted),
        _ => None,
    }
}

#[tokio::test]
async fn an_expired_token_is_refused_and_one_inside_its_lifetime_is_admitted() {
    let world = set_up().await;
    let old = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let fresh = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    // The same instant past the first's expiry, on a token that was valid a second earlier.
    let late = present(&world, &old.token, &world.office, "a", "call-1", at(31)).await;
    assert!(matches!(late, Consumption::Expired), "{late:?}");
    let in_time = present(&world, &fresh.token, &world.office, "a", "call-2", at(29)).await;
    admitted(&in_time);
    let unknown = present(&world, "swc_nothing", &world.office, "a", "call-3", at(1)).await;
    assert!(matches!(unknown, Consumption::Unknown), "{unknown:?}");
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_presented_to_another_organisations_domain_is_refused_and_not_spent() {
    let world = set_up().await;
    let token = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let wrong = present(&world, &token.token, &world.workshop, "a", "call-1", at(1)).await;
    assert!(matches!(wrong, Consumption::WrongOrganisation), "{wrong:?}");
    let nobody = web_calls::consume(
        &world.test.database,
        &token.token,
        None,
        "web-call",
        &node("a"),
        None,
        "call-2",
        at(1),
    )
    .await
    .unwrap();
    assert!(
        matches!(nobody, Consumption::WrongOrganisation),
        "{nobody:?}"
    );
    // Not spent: the right organisation still gets its call.
    let right = present(&world, &token.token, &world.office, "a", "call-3", at(2)).await;
    admitted(&right);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn over_the_concurrent_limit_a_token_is_refused_and_not_consumed_until_a_call_ends() {
    let world = set_up().await;
    let database = &world.test.database;
    web_calls::set_limits(
        database,
        &world.office,
        Limits {
            concurrent: 1,
            per_minute: 20,
        },
    )
    .await
    .unwrap();
    let first = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let second = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let up = present(&world, &first.token, &world.office, "a", "call-1", at(1)).await;
    let id = admitted(&up).id.clone();
    let refused = present(&world, &second.token, &world.office, "b", "call-2", at(2)).await;
    assert!(
        matches!(refused, Consumption::OverLimit { limit: 1 }),
        "{refused:?}"
    );
    // Not consumed: it is still `issued`.
    let read = web_calls::read(database, &world.office, &second.id, at(3))
        .await
        .unwrap();
    assert_eq!(read.state, State::Issued);
    // Control: once the first call has ended, the very same token is admitted.
    assert!(
        web_calls::release(database, &id, Release::Ended, at(4))
            .await
            .unwrap()
    );
    let later = present(&world, &second.token, &world.office, "b", "call-2", at(5)).await;
    admitted(&later);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_concurrent_limit_holds_across_nodes_taking_calls_at_the_same_moment() {
    let world = set_up().await;
    let database = &world.test.database;
    web_calls::set_limits(
        database,
        &world.office,
        Limits {
            concurrent: 2,
            per_minute: 100,
        },
    )
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for _ in 0..6 {
        tokens.push(issued(&world, &world.office, &for_flow(&world.flow), at(0)).await);
    }
    // Spawned, so the transactions really overlap.
    let mut attempts = tokio::task::JoinSet::new();
    for (index, token) in tokens.iter().enumerate() {
        let (database, token, office) =
            (database.clone(), token.token.clone(), world.office.clone());
        let name = if index % 2 == 0 { "node-a" } else { "node-b" };
        attempts.spawn(async move {
            web_calls::consume(
                &database,
                &token,
                Some(&office),
                "web-call",
                &node(name),
                None,
                &format!("call-{index}"),
                at(1),
            )
            .await
            .expect("consume")
        });
    }
    let mut results = Vec::new();
    while let Some(result) = attempts.join_next().await {
        results.push(result.expect("task"));
    }
    let admitted_count = results
        .iter()
        .filter(|result| matches!(result, Consumption::Admitted(_)))
        .count();
    let over = results
        .iter()
        .filter(|result| matches!(result, Consumption::OverLimit { .. }))
        .count();
    assert_eq!((admitted_count, over), (2, 4), "{results:?}");
    assert_eq!(
        web_calls::live_count(database, &world.office)
            .await
            .unwrap(),
        2
    );
    // Another organisation's count is its own: the workshop still has its full allowance.
    let workshop_flow = publish(
        database,
        &world.operator,
        &world.workshop,
        "Workshop line",
        &["+15550200"],
    )
    .await;
    let theirs = issued(&world, &world.workshop, &for_flow(&workshop_flow), at(0)).await;
    let admitted_there = present(
        &world,
        &theirs.token,
        &world.workshop,
        "node-a",
        "call-w",
        at(1),
    )
    .await;
    admitted(&admitted_there);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_unpublished_or_deleted_flow_refuses_the_call_without_spending_the_token() {
    let world = set_up().await;
    let database = &world.test.database;
    // Not published: asking for a token for it is refused up front, with the published one as the control.
    let draft = flows::create(
        database,
        Actor::Operator(&world.operator),
        &world.office,
        "Draft",
        FlowDirection::Inbound,
    )
    .await
    .unwrap()
    .summary
    .id;
    let refusal = web_calls::issue(database, &world.office, &for_flow(&draft), at(0)).await;
    assert!(
        matches!(refusal, Err(siphon_pbx_core::error::Error::Conflict(_))),
        "{refusal:?}"
    );
    issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    // A flow that is deleted after the token was issued: 404-shaped, and the token stays unspent.
    let doomed = publish(database, &world.operator, &world.office, "Doomed", &[]).await;
    let token = issued(&world, &world.office, &for_flow(&doomed), at(0)).await;
    flows::delete(
        database,
        Actor::Operator(&world.operator),
        &world.office,
        &doomed,
    )
    .await
    .unwrap();
    let gone = present(&world, &token.token, &world.office, "a", "call-1", at(1)).await;
    assert!(matches!(gone, Consumption::FlowDeleted), "{gone:?}");
    let read = web_calls::read(database, &world.office, &token.id, at(2))
        .await
        .unwrap();
    assert_eq!(read.state, State::Issued);
    // Another organisation's flow cannot be targeted, and one that does not exist is not found.
    let foreign = web_calls::issue(database, &world.workshop, &for_flow(&world.flow), at(0)).await;
    assert!(
        matches!(foreign, Err(siphon_pbx_core::error::Error::NotFound(_))),
        "{foreign:?}"
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_number_target_enters_the_flow_that_claims_the_number_and_only_for_its_own_organisation()
{
    let world = set_up().await;
    let database = &world.test.database;
    let by_number = NewWebCall {
        target: Target::Number("+15550100".to_owned()),
        marker: None,
        caller_name: None,
        ttl_secs: Some(60),
    };
    let token = issued(&world, &world.office, &by_number, at(0)).await;
    assert_eq!(token.expires_at, at(60));
    let call = present(&world, &token.token, &world.office, "a", "call-1", at(1)).await;
    let call = admitted(&call);
    assert_eq!(call.number, "+15550100");
    assert_eq!(call.flow.flow_id, world.flow);
    // A number nobody claims is not found, and the workshop cannot ask for the office's number.
    let nobody = NewWebCall {
        target: Target::Number("+15559999".to_owned()),
        ..by_number.clone()
    };
    assert!(matches!(
        web_calls::issue(database, &world.office, &nobody, at(0)).await,
        Err(siphon_pbx_core::error::Error::NotFound(_))
    ));
    assert!(matches!(
        web_calls::issue(database, &world.workshop, &by_number, at(0)).await,
        Err(siphon_pbx_core::error::Error::NotFound(_))
    ));
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_per_minute_limit_refuses_the_next_token_with_a_wait_and_frees_after_the_window() {
    let world = set_up().await;
    let database = &world.test.database;
    web_calls::set_limits(
        database,
        &world.office,
        Limits {
            concurrent: 5,
            per_minute: 2,
        },
    )
    .await
    .unwrap();
    issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    issued(&world, &world.office, &for_flow(&world.flow), at(10)).await;
    match web_calls::issue(database, &world.office, &for_flow(&world.flow), at(20))
        .await
        .unwrap()
    {
        Issuance::TooMany { limit, retry_after } => {
            assert_eq!(limit, 2);
            assert_eq!(
                retry_after.as_secs(),
                40,
                "the oldest leaves the window at 60 s"
            );
        }
        other => panic!("expected the limit, got {other:?}"),
    }
    // Control: after the window the same ask succeeds, and the workshop was never held to the office's count.
    issued(&world, &world.office, &for_flow(&world.flow), at(61)).await;
    let workshop_flow = publish(
        database,
        &world.operator,
        &world.workshop,
        "Workshop line",
        &["+15550200"],
    )
    .await;
    for _ in 0..3 {
        issued(&world, &world.workshop, &for_flow(&workshop_flow), at(20)).await;
    }
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn limits_default_to_five_and_twenty_and_are_bounded_when_set() {
    let world = set_up().await;
    let database = &world.test.database;
    assert_eq!(
        web_calls::limits(database, &world.office).await.unwrap(),
        Limits {
            concurrent: 5,
            per_minute: 20
        }
    );
    web_calls::set_limits(
        database,
        &world.office,
        Limits {
            concurrent: 7,
            per_minute: 9,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        web_calls::limits(database, &world.office).await.unwrap(),
        Limits {
            concurrent: 7,
            per_minute: 9
        }
    );
    // The workshop keeps the defaults.
    assert_eq!(
        web_calls::limits(database, &world.workshop).await.unwrap(),
        Limits::default()
    );
    for bad in [
        Limits {
            concurrent: 0,
            per_minute: 9,
        },
        Limits {
            concurrent: 7,
            per_minute: 0,
        },
        Limits {
            concurrent: 1001,
            per_minute: 9,
        },
        Limits {
            concurrent: 7,
            per_minute: 6001,
        },
    ] {
        assert!(
            web_calls::set_limits(database, &world.office, bad)
                .await
                .is_err(),
            "{bad:?}"
        );
    }
    let nobody = TenantId::new("00000000-0000-4000-8000-000000000000");
    assert!(matches!(
        web_calls::set_limits(database, &nobody, Limits::default()).await,
        Err(siphon_pbx_core::error::Error::NotFound(_))
    ));
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn read_back_reports_each_state_and_never_another_organisations_token() {
    let world = set_up().await;
    let database = &world.test.database;
    let token = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let state = |now| web_calls::read(database, &world.office, &token.id, now);
    assert_eq!(state(at(1)).await.unwrap().state, State::Issued);
    assert_eq!(state(at(31)).await.unwrap().state, State::Expired);
    let fresh = issued(&world, &world.office, &for_flow(&world.flow), at(100)).await;
    let up = present(
        &world,
        &fresh.token,
        &world.office,
        "a",
        "browser-call-id",
        at(101),
    )
    .await;
    let id = admitted(&up).id.clone();
    let running = web_calls::read(database, &world.office, &id, at(102))
        .await
        .unwrap();
    assert_eq!(running.state, State::InProgress);
    assert_eq!(running.sip_call_id.as_deref(), Some("browser-call-id"));
    assert_eq!(running.marker.as_deref(), Some("order-77"));
    web_calls::release(database, &id, Release::Ended, at(110))
        .await
        .unwrap();
    assert_eq!(
        web_calls::read(database, &world.office, &id, at(111))
            .await
            .unwrap()
            .state,
        State::Ended
    );
    assert!(matches!(
        web_calls::read(database, &world.workshop, &id, at(111)).await,
        Err(siphon_pbx_core::error::Error::NotFound(_))
    ));
    world.test.finish().await.expect("cleanup");
}

async fn a_live_leader(world: &World, name: &str) -> instances::Registration {
    let registration = instances::register(
        &world.test.database,
        &node(name),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
    assert_eq!(
        leader::claim(&world.test.database, &registration, leader::LEASE)
            .await
            .unwrap(),
        leader::Lease::Held
    );
    registration
}

#[tokio::test]
async fn the_sweep_releases_the_calls_of_a_node_that_stopped_beating_and_leaves_a_live_nodes() {
    let world = set_up().await;
    let database = &world.test.database;
    let leading = a_live_leader(&world, "node-live").await;
    let lost = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let kept = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let lost_call = present(
        &world,
        &lost.token,
        &world.office,
        "node-gone",
        "call-1",
        at(1),
    )
    .await;
    let kept_call = present(
        &world,
        &kept.token,
        &world.office,
        "node-live",
        "call-2",
        at(1),
    )
    .await;
    let (lost_id, kept_id) = (
        admitted(&lost_call).id.clone(),
        admitted(&kept_call).id.clone(),
    );
    let swept = web_calls::sweep(database, &leading, at(5))
        .await
        .unwrap()
        .expect("the leader sweeps");
    assert_eq!(swept.released, 1);
    assert_eq!(
        web_calls::read(database, &world.office, &lost_id, at(6))
            .await
            .unwrap()
            .state,
        State::Ended
    );
    assert_eq!(
        web_calls::read(database, &world.office, &kept_id, at(6))
            .await
            .unwrap()
            .state,
        State::InProgress
    );
    assert_eq!(
        web_calls::live_count(database, &world.office)
            .await
            .unwrap(),
        1
    );
    // A process that does not lead sweeps nothing.
    let follower = instances::register(
        database,
        &node("node-follower"),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .unwrap();
    assert!(
        web_calls::sweep(database, &follower, at(7))
            .await
            .unwrap()
            .is_none()
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn retention_deletes_old_finished_and_expired_rows_and_keeps_recent_and_running_ones() {
    let world = set_up().await;
    let database = &world.test.database;
    let leading = a_live_leader(&world, "node-live").await;
    let day = 24 * 60 * 60;
    let old_ended = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let old_unused = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let recent_ended = issued(&world, &world.office, &for_flow(&world.flow), at(8 * day)).await;
    let running = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let ended_call = present(
        &world,
        &old_ended.token,
        &world.office,
        "node-live",
        "call-1",
        at(1),
    )
    .await;
    web_calls::release(database, &admitted(&ended_call).id, Release::Ended, at(5))
        .await
        .unwrap();
    let recent_call = present(
        &world,
        &recent_ended.token,
        &world.office,
        "node-live",
        "call-2",
        at(8 * day + 1),
    )
    .await;
    web_calls::release(
        database,
        &admitted(&recent_call).id,
        Release::Ended,
        at(8 * day + 5),
    )
    .await
    .unwrap();
    present(
        &world,
        &running.token,
        &world.office,
        "node-live",
        "call-3",
        at(2),
    )
    .await;
    let swept = web_calls::sweep(database, &leading, at(8 * day + 10))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(swept.deleted, 2, "{swept:?}");
    let office = world.office.clone();
    let exists = |id: String| {
        let office = office.clone();
        async move {
            web_calls::read(database, &office, &id, at(8 * day + 11))
                .await
                .is_ok()
        }
    };
    assert!(!exists(old_ended.id.clone()).await);
    assert!(!exists(old_unused.id.clone()).await);
    assert!(exists(recent_ended.id.clone()).await);
    assert!(exists(running.id.clone()).await);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn repeated_cycles_leave_no_call_counted_as_up() {
    let world = set_up().await;
    let database = &world.test.database;
    web_calls::set_limits(
        database,
        &world.office,
        Limits {
            concurrent: 5,
            per_minute: 6000,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        web_calls::live_count(database, &world.office)
            .await
            .unwrap(),
        0
    );
    for cycle in 0..40 {
        let token = issued(&world, &world.office, &for_flow(&world.flow), at(cycle)).await;
        let call = present(
            &world,
            &token.token,
            &world.office,
            "node-a",
            &format!("call-{cycle}"),
            at(cycle),
        )
        .await;
        assert_eq!(
            web_calls::live_count(database, &world.office)
                .await
                .unwrap(),
            1
        );
        assert!(
            web_calls::release(database, &admitted(&call).id, Release::Ended, at(cycle))
                .await
                .unwrap()
        );
        // A second release is a no-op, so an actor ending after a sweep releases nothing twice.
        assert!(
            !web_calls::release(database, &admitted(&call).id, Release::Ended, at(cycle))
                .await
                .unwrap()
        );
    }
    assert_eq!(
        web_calls::live_count(database, &world.office)
            .await
            .unwrap(),
        0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_web_calls_record_names_its_token_and_the_token_reads_back_the_record() {
    use siphon_pbx_core::access::Viewer;
    use siphon_pbx_core::calls::{self, CallDetails, CallRecord, WebCallRef};
    use siphon_pbx_flow::executor::Outcome;

    let world = set_up().await;
    let database = &world.test.database;
    let token = issued(&world, &world.office, &for_flow(&world.flow), at(0)).await;
    let up = present(
        &world,
        &token.token,
        &world.office,
        "node-a",
        "browser-call-id",
        at(1),
    )
    .await;
    let id = admitted(&up).id.clone();
    let record = |tenant: &TenantId, sip_call_id: &str, web_call: Option<WebCallRef>| CallRecord {
        tenant: tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        dialled_number: "web-call".to_owned(),
        caller_number: String::new(),
        caller_name: "Ada".to_owned(),
        caller_extension: None,
        flow_id: Some(world.flow.clone()),
        flow_version: 2,
        started_at: at(1),
        ended_at: at(9),
        final_code: Some(200),
        outcome: Outcome::HungUp { node: "bye".into() },
        trace: Vec::new(),
        legs: Vec::new(),
        details: CallDetails {
            web_call,
            ..CallDetails::default()
        },
    };
    // A call that came in on no token, beside it, so the read-back picks the token's own call.
    calls::record(
        database,
        &NodeId::default(),
        &record(&world.office, "ordinary-call-id", None),
    )
    .await
    .expect("record");
    let call_id = calls::record(
        database,
        &NodeId::default(),
        &record(
            &world.office,
            "browser-call-id",
            Some(WebCallRef {
                id: id.clone(),
                marker: Some("order-77".to_owned()),
            }),
        ),
    )
    .await
    .expect("record");
    web_calls::release(database, &id, Release::Ended, at(10))
        .await
        .unwrap();
    let read = web_calls::read(database, &world.office, &id, at(11))
        .await
        .unwrap();
    assert_eq!(read.state, State::Ended);
    assert_eq!(read.call_id.as_deref(), Some(call_id.as_str()));
    assert_eq!(read.sip_call_id.as_deref(), Some("browser-call-id"));
    // The call's own record names the token and the marker; the ordinary call names none.
    let viewer = Viewer::Everything(world.office.clone());
    let found = calls::by_sip_call_id(database, &viewer, "browser-call-id")
        .await
        .unwrap();
    let [call] = found.as_slice() else {
        panic!("one call, got {found:?}");
    };
    assert_eq!(
        call.web_call,
        Some(WebCallRef {
            id,
            marker: Some("order-77".to_owned())
        })
    );
    let ordinary = calls::by_sip_call_id(database, &viewer, "ordinary-call-id")
        .await
        .unwrap();
    assert_eq!(ordinary[0].web_call, None);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_resolved_to_the_default_flow_keeps_it_when_the_default_changes_later() {
    let world = set_up().await;
    let database = &world.test.database;
    let connection = database.get().await.unwrap();
    let stamp =
        "UPDATE flows SET default_flow_version = 'plain/1', default_flow_sha256 = '\\x00'::bytea
                 WHERE id = $1::text::uuid";
    let unstamp = "UPDATE flows SET default_flow_version = NULL, default_flow_sha256 = NULL
                   WHERE id = $1::text::uuid";
    // Before the organisation has a default, there is none to resolve to.
    assert_eq!(
        web_calls::default_flow(database, &world.office)
            .await
            .unwrap(),
        web_calls::DefaultFlow::Missing
    );
    connection
        .execute(stamp, &[&world.flow.as_str()])
        .await
        .unwrap();
    let resolved = match web_calls::default_flow(database, &world.office)
        .await
        .unwrap()
    {
        web_calls::DefaultFlow::Found(flow) => flow,
        other => panic!("expected the default flow, got {other:?}"),
    };
    assert_eq!(resolved, world.flow);
    let token = issued(&world, &world.office, &for_flow(&resolved), at(0)).await;
    // The default moves to another flow after the token was issued.
    let other = publish(database, &world.operator, &world.office, "Other line", &[]).await;
    connection
        .execute(unstamp, &[&world.flow.as_str()])
        .await
        .unwrap();
    connection.execute(stamp, &[&other.as_str()]).await.unwrap();
    assert_eq!(
        web_calls::default_flow(database, &world.office)
            .await
            .unwrap(),
        web_calls::DefaultFlow::Found(other.clone())
    );
    // The positive control: a token asked for now would run the new default, and the earlier one still runs
    // the flow it was issued for.
    let later = issued(&world, &world.office, &for_flow(&other), at(1)).await;
    let first = present(&world, &token.token, &world.office, "a", "call-1", at(2)).await;
    assert_eq!(admitted(&first).flow.flow_id, world.flow);
    let second = present(&world, &later.token, &world.office, "a", "call-2", at(2)).await;
    assert_eq!(admitted(&second).flow.flow_id, other);
    world.test.finish().await.expect("cleanup");
}

/// Spend a token of the office on `node_name`, as process `instance` when given, as call `sip_call_id` at
/// `now`; its id.
async fn up(
    world: &World,
    node_name: &str,
    instance: Option<&str>,
    sip_call_id: &str,
    now: jiff::Timestamp,
) -> String {
    let token = issued(world, &world.office, &for_flow(&world.flow), now).await;
    let consumption = web_calls::consume(
        &world.test.database,
        &token.token,
        Some(&world.office),
        "web-call",
        &node(node_name),
        instance,
        sip_call_id,
        now,
    )
    .await
    .expect("consume");
    assert_eq!(admitted(&consumption).id, token.id);
    token.id
}

async fn state_of(world: &World, id: &str, now: jiff::Timestamp) -> State {
    web_calls::read(&world.test.database, &world.office, id, now)
        .await
        .unwrap()
        .state
}

async fn registered(world: &World, name: &str) -> instances::Registration {
    instances::register(
        &world.test.database,
        &node(name),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register")
}

/// Make `registration` look like a process that stopped beating a while ago.
async fn stopped_beating(world: &World, registration: &instances::Registration) {
    let connection = world.test.database.get().await.unwrap();
    connection
        .execute(
            "UPDATE instances SET last_seen = now() - interval '5 minutes' WHERE id = $1::text::uuid",
            &[&registration.id],
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn the_reconcile_releases_a_stale_row_of_this_process_and_leaves_a_live_one_another_processes_and_a_fresh_one()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let this = registered(&world, "node-a").await;
    let other = registered(&world, "node-a").await;
    let stale = up(&world, "node-a", Some(&this.id), "call-stale", at(1)).await;
    let live = up(&world, "node-a", Some(&this.id), "call-live", at(1)).await;
    // Another process on the SAME node id, as in a rolling upgrade: its call is not in this one's registry.
    let elsewhere = up(&world, "node-a", Some(&other.id), "call-elsewhere", at(1)).await;
    // Spent 30 s before the reconcile: inside the grace, its call may not have reached the registry yet.
    let fresh = up(&world, "node-a", Some(&this.id), "call-fresh", at(70)).await;
    let attended = |sip_call_id: &str| sip_call_id == "call-live";

    let released = web_calls::reconcile_unattended(
        database,
        &this.id,
        attended,
        at(100),
        web_calls::RECONCILE_GRACE,
    )
    .await
    .unwrap();

    // The positive control: the stale row is released, as lost, and says which call it was.
    assert_eq!(released.len(), 1, "{released:?}");
    assert_eq!(released[0].id, stale);
    assert_eq!(released[0].sip_call_id.as_deref(), Some("call-stale"));
    assert_eq!(state_of(&world, &stale, at(101)).await, State::Ended);
    // The negatives, each beside it.
    assert_eq!(state_of(&world, &live, at(101)).await, State::InProgress);
    assert_eq!(
        state_of(&world, &elsewhere, at(101)).await,
        State::InProgress
    );
    assert_eq!(state_of(&world, &fresh, at(101)).await, State::InProgress);
    assert_eq!(
        web_calls::live_count(database, &world.office)
            .await
            .unwrap(),
        3
    );
    // Run again: nothing left to find.
    assert!(
        web_calls::reconcile_unattended(
            database,
            &this.id,
            attended,
            at(100),
            web_calls::RECONCILE_GRACE
        )
        .await
        .unwrap()
        .is_empty()
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_row_is_judged_only_once_its_grace_has_passed_and_then_it_is_released() {
    let world = set_up().await;
    let database = &world.test.database;
    let this = registered(&world, "node-a").await;
    let spent = up(&world, "node-a", Some(&this.id), "call-new", at(100)).await;
    let nobody = |_: &str| false;
    // One second short of the grace: left alone, however plainly nothing attends it.
    let early = web_calls::reconcile_unattended(
        database,
        &this.id,
        nobody,
        at(159),
        web_calls::RECONCILE_GRACE,
    )
    .await
    .unwrap();
    assert!(early.is_empty(), "{early:?}");
    assert_eq!(state_of(&world, &spent, at(159)).await, State::InProgress);
    // Exactly the grace after it was spent: judged, and released.
    let due = web_calls::reconcile_unattended(
        database,
        &this.id,
        nobody,
        at(160),
        web_calls::RECONCILE_GRACE,
    )
    .await
    .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(state_of(&world, &spent, at(160)).await, State::Ended);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_released_slot_lets_the_organisation_take_a_call_it_was_refused() {
    let world = set_up().await;
    let database = &world.test.database;
    let this = registered(&world, "node-a").await;
    web_calls::set_limits(
        database,
        &world.office,
        Limits {
            concurrent: 1,
            per_minute: 20,
        },
    )
    .await
    .unwrap();
    up(&world, "node-a", Some(&this.id), "call-held", at(1)).await;
    let waiting = issued(&world, &world.office, &for_flow(&world.flow), at(2)).await;
    assert!(matches!(
        present(
            &world,
            &waiting.token,
            &world.office,
            "node-a",
            "call-2",
            at(3)
        )
        .await,
        Consumption::OverLimit { .. }
    ));
    web_calls::reconcile_unattended(
        database,
        &this.id,
        |_: &str| false,
        at(100),
        web_calls::RECONCILE_GRACE,
    )
    .await
    .unwrap();
    let again = issued(&world, &world.office, &for_flow(&world.flow), at(101)).await;
    assert!(matches!(
        present(
            &world,
            &again.token,
            &world.office,
            "node-a",
            "call-3",
            at(102)
        )
        .await,
        Consumption::Admitted(_)
    ));
    world.test.finish().await.expect("cleanup");
}

/// **A rolling upgrade: the old and the new release run on one node id.** The new process's startup reconcile
/// and its periodic reconcile must leave the old process's live call alone, however long it has been up.
#[tokio::test]
async fn a_new_process_on_the_same_node_id_never_releases_the_old_ones_live_call() {
    let world = set_up().await;
    let database = &world.test.database;
    let old = registered(&world, "node-a").await;
    let old_call = up(&world, "node-a", Some(&old.id), "old-call", at(1)).await;
    // A row from a release that recorded no process, on the same live node, is the old release's too.
    let legacy_call = up(&world, "node-a", None, "legacy-call", at(1)).await;
    let new = registered(&world, "node-a").await;
    let new_stale = up(&world, "node-a", Some(&new.id), "new-stale", at(1)).await;

    // The new process starts: its startup reconcile frees only what no running process owns.
    assert_eq!(
        web_calls::reconcile_orphans(database, at(500))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        state_of(&world, &old_call, at(501)).await,
        State::InProgress
    );
    assert_eq!(
        state_of(&world, &legacy_call, at(501)).await,
        State::InProgress
    );
    // Minutes later its periodic reconcile, whose registry holds none of the old process's calls.
    let released = web_calls::reconcile_unattended(
        database,
        &new.id,
        |_: &str| false,
        at(500),
        web_calls::RECONCILE_GRACE,
    )
    .await
    .unwrap();
    // The positive control: it does release its own stale call, and only that.
    assert_eq!(released.len(), 1, "{released:?}");
    assert_eq!(released[0].id, new_stale);
    assert_eq!(
        state_of(&world, &old_call, at(501)).await,
        State::InProgress
    );
    assert_eq!(
        state_of(&world, &legacy_call, at(501)).await,
        State::InProgress
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_crashed_process_s_token_is_released_once_it_stops_beating_and_not_before() {
    let world = set_up().await;
    let database = &world.test.database;
    let crashed = registered(&world, "node-a").await;
    let call = up(&world, "node-a", Some(&crashed.id), "call-1", at(1)).await;
    let leading = a_live_leader(&world, "node-b").await;
    // Still inside its liveness window: neither the startup reconcile nor the sweep may take it.
    assert_eq!(
        web_calls::reconcile_orphans(database, at(10))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        web_calls::sweep(database, &leading, at(10))
            .await
            .unwrap()
            .unwrap()
            .released,
        0
    );
    assert_eq!(state_of(&world, &call, at(11)).await, State::InProgress);
    // Its heartbeat stops: the next start, and the sweep, free it.
    stopped_beating(&world, &crashed).await;
    assert_eq!(
        web_calls::sweep(database, &leading, at(20))
            .await
            .unwrap()
            .unwrap()
            .released,
        1
    );
    assert_eq!(state_of(&world, &call, at(21)).await, State::Ended);
    let second = up(&world, "node-a", Some(&crashed.id), "call-2", at(30)).await;
    assert_eq!(
        web_calls::reconcile_orphans(database, at(31))
            .await
            .unwrap(),
        1
    );
    assert_eq!(state_of(&world, &second, at(32)).await, State::Ended);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_old_process_stopping_later_has_its_own_tokens_released_by_the_sweep_and_the_new_ones_kept()
 {
    let world = set_up().await;
    let database = &world.test.database;
    let old = registered(&world, "node-a").await;
    let new = registered(&world, "node-a").await;
    let leading = a_live_leader(&world, "node-b").await;
    let old_call = up(&world, "node-a", Some(&old.id), "old-call", at(1)).await;
    let new_call = up(&world, "node-a", Some(&new.id), "new-call", at(1)).await;
    // The old release finishes draining and leaves cleanly (its registration is removed), still holding a call
    // whose release failed.
    instances::deregister(database, &old).await.unwrap();
    let swept = web_calls::sweep(database, &leading, at(20))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(swept.released, 1);
    assert_eq!(state_of(&world, &old_call, at(21)).await, State::Ended);
    // The new process shares its node id with nobody now, and its call stands.
    assert_eq!(state_of(&world, &new_call, at(21)).await, State::InProgress);
    assert_eq!(instances::sharing_node_id(database, &new).await.unwrap(), 0);
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn processes_sharing_a_node_id_are_counted_only_while_the_other_is_beating() {
    let world = set_up().await;
    let database = &world.test.database;
    let alone = registered(&world, NodeId::DEFAULT).await;
    // A node alone on the default id shares it with nobody, and starts as it always did.
    assert_eq!(
        instances::sharing_node_id(database, &alone).await.unwrap(),
        0
    );
    let upgrading = registered(&world, NodeId::DEFAULT).await;
    let neighbour = registered(&world, "node-b").await;
    assert_eq!(
        instances::sharing_node_id(database, &alone).await.unwrap(),
        1
    );
    assert_eq!(
        instances::sharing_node_id(database, &upgrading)
            .await
            .unwrap(),
        1
    );
    // A different node id is not sharing.
    assert_eq!(
        instances::sharing_node_id(database, &neighbour)
            .await
            .unwrap(),
        0
    );
    // Once the other stops beating it no longer counts.
    stopped_beating(&world, &upgrading).await;
    assert_eq!(
        instances::sharing_node_id(database, &alone).await.unwrap(),
        0
    );
    world.test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_warning_and_gauge_appear_for_a_shared_node_id_only_past_the_drain_window() {
    let world = set_up().await;
    let database = &world.test.database;
    let first = registered(&world, "node-a").await;
    let _second = registered(&world, "node-a").await;
    let window = i64::try_from(instances::SHARING_DRAIN_WINDOW.as_secs()).unwrap();
    let mut watch = instances::SharedNodeIdWatch::default();
    let sharing = instances::sharing_node_id(database, &first).await.unwrap();
    assert_eq!(sharing, 1);
    assert_eq!(
        watch.observe(sharing, at(0)),
        0,
        "an upgrade has just begun"
    );
    assert_eq!(watch.observe(sharing, at(window - 1)), 0);
    assert_eq!(watch.observe(sharing, at(window)), 1, "two nodes on one id");
    world.test.finish().await.expect("cleanup");
}
