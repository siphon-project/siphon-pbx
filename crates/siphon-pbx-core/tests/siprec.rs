//! Which organisation takes a SIPREC recording session, and from where, against a real Postgres: the
//! operator's switch over who may manage it, an organisation's own settings, and the decision a recording
//! session gets before siphon-sip answers it.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::net::IpAddr;

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::sessions::SessionUser;
use siphon_pbx_core::siprec::{self, Decision, NewSource, OrganisationSettings, Refusal};
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::users::Role;
use siphon_pbx_core::{TenantId, tenants};
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;

const DOMAIN: &str = "office.test";
const RECORDER: &str = "198.51.100.20";
const STRANGER: &str = "203.0.113.9";

struct World {
    test: TestDatabase,
    operator: SessionOperator,
    tenant: TenantId,
}

fn address(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn plan() -> NumberPlan {
    NumberPlan {
        country_code: "99".to_owned(),
        national_prefix: "0".to_owned(),
        international_prefix: "00".to_owned(),
        emergency_numbers: Vec::new(),
        premium_prefixes: Vec::new(),
        extension_digits: 6,
    }
}

async fn organisation(test: &TestDatabase, operator: &SessionOperator, name: &str) -> TenantId {
    tenants::create(
        &test.database,
        operator,
        &Organisation {
            name: name.to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").unwrap(),
        },
        &plan(),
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
    let tenant = organisation(&test, &operator, "Example Office").await;
    tenants::set_sip_domain(
        &test.database,
        &operator,
        &tenant,
        Some(&Hostname::parse(DOMAIN).unwrap()),
    )
    .await
    .expect("SIP domain");
    World {
        test,
        operator,
        tenant,
    }
}

/// An administrator of the organisation, as a session names them. The id is never read by the code
/// under test, only the role and the organisation.
fn administrator(tenant: &TenantId) -> SessionUser {
    SessionUser {
        user_id: siphon_pbx_core::UserId::new("00000000-0000-0000-0000-000000000001".to_owned()),
        tenant_id: tenant.clone(),
        name: "Alex Admin".to_owned(),
        email: "admin@example.com".to_owned(),
        role: Role::Admin,
    }
}

fn settings(enabled: bool, networks: &[&str]) -> OrganisationSettings {
    OrganisationSettings {
        enabled,
        sources: networks
            .iter()
            .map(|network| NewSource {
                network: (*network).to_owned(),
                note: String::new(),
            })
            .collect(),
    }
}

async fn switch_on(world: &World, networks: &[&str]) {
    siprec::set_organisation(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.tenant,
        &settings(true, networks),
    )
    .await
    .expect("settings");
}

async fn decision(world: &World, domain: &str, source: &str) -> Decision {
    siprec::decide(&world.test.database, domain, address(source))
        .await
        .expect("decision")
}

fn refused(code: u16, reason: Refusal) -> Decision {
    Decision::Refuse { code, reason }
}

#[tokio::test]
async fn a_session_from_a_listed_network_is_taken_for_the_organisation_its_domain_names() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept {
            tenant: world.tenant.clone()
        }
    );
}

#[tokio::test]
async fn a_session_from_a_network_the_organisation_did_not_list_is_refused() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    assert_eq!(
        decision(&world, DOMAIN, STRANGER).await,
        refused(403, Refusal::SourceNotListed)
    );
    // The positive control: the same domain from the listed network is taken, so the refusal is the
    // source and not something else about the session.
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn an_organisation_with_no_networks_listed_refuses_every_session() {
    let world = set_up().await;
    switch_on(&world, &[]).await;

    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        refused(403, Refusal::SourceNotListed)
    );
    switch_on(&world, &[RECORDER]).await;
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn an_organisation_that_has_not_switched_siprec_on_refuses_even_a_listed_network() {
    let world = set_up().await;
    siprec::set_organisation(
        &world.test.database,
        Actor::Operator(&world.operator),
        &world.tenant,
        &settings(false, &["198.51.100.0/24"]),
    )
    .await
    .expect("settings");

    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        refused(403, Refusal::NotEnabled)
    );
    switch_on(&world, &["198.51.100.0/24"]).await;
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn an_organisation_with_no_settings_at_all_refuses() {
    let world = set_up().await;

    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        refused(403, Refusal::NotEnabled)
    );
}

#[tokio::test]
async fn a_domain_no_organisation_has_is_not_found() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    assert_eq!(
        decision(&world, "elsewhere.test", RECORDER).await,
        refused(404, Refusal::UnknownDomain)
    );
    assert_eq!(
        decision(&world, "not a hostname", RECORDER).await,
        refused(404, Refusal::UnknownDomain)
    );
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn the_domain_is_matched_without_regard_to_case() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    assert_eq!(
        decision(&world, "Office.TEST", RECORDER).await,
        Decision::Accept {
            tenant: world.tenant.clone()
        }
    );
}

#[tokio::test]
async fn a_disabled_organisation_refuses_a_session_it_would_otherwise_take() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));

    tenants::disable(&world.test.database, &world.operator, &world.tenant)
        .await
        .expect("disable");

    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        refused(403, Refusal::OrganisationDisabled)
    );
}

#[tokio::test]
async fn one_organisations_networks_do_not_admit_a_session_for_another() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;
    let other = organisation(&world.test, &world.operator, "Other Office").await;
    tenants::set_sip_domain(
        &world.test.database,
        &world.operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    siprec::set_organisation(
        &world.test.database,
        Actor::Operator(&world.operator),
        &other,
        &settings(true, &["192.0.2.0/24"]),
    )
    .await
    .expect("settings");

    assert_eq!(
        decision(&world, "other.test", RECORDER).await,
        refused(403, Refusal::SourceNotListed)
    );
    assert_eq!(
        decision(&world, "other.test", "192.0.2.7").await,
        Decision::Accept { tenant: other }
    );
}

#[tokio::test]
async fn an_ipv4_source_written_as_ipv6_matches_its_ipv4_network() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    assert!(matches!(
        decision(&world, DOMAIN, "::ffff:198.51.100.20").await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn an_organisation_cannot_manage_its_own_settings_until_the_operator_lets_it() {
    let world = set_up().await;
    let admin = administrator(&world.tenant);
    assert!(
        !siprec::deployment(&*world.test.database.get().await.unwrap())
            .await
            .unwrap()
            .organisations_may_manage_their_own,
        "off unless the operator turns it on"
    );

    let refused = siprec::set_organisation(
        &world.test.database,
        Actor::User(&admin),
        &world.tenant,
        &settings(true, &["198.51.100.0/24"]),
    )
    .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");
    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Refuse {
            code: 403,
            reason: Refusal::NotEnabled
        },
        "the refused write changed nothing"
    );

    siprec::set_deployment(&world.test.database, &world.operator, true)
        .await
        .expect("switch");
    siprec::set_organisation(
        &world.test.database,
        Actor::User(&admin),
        &world.tenant,
        &settings(true, &["198.51.100.0/24"]),
    )
    .await
    .expect("the organisation's own write, once allowed");
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn the_operator_can_set_an_organisations_settings_while_organisations_may_not() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    let view = siprec::organisation(&*world.test.database.get().await.unwrap(), &world.tenant)
        .await
        .unwrap();
    assert!(view.enabled);
    assert_eq!(view.sources.len(), 1);
    assert_eq!(view.sources[0].network.to_string(), "198.51.100.0/24");
    assert!(!view.organisations_may_manage_their_own);
}

#[tokio::test]
async fn a_write_replaces_the_networks_rather_than_adding_to_them() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24", "192.0.2.0/24"]).await;
    switch_on(&world, &["192.0.2.0/24"]).await;

    assert_eq!(
        decision(&world, DOMAIN, RECORDER).await,
        refused(403, Refusal::SourceNotListed)
    );
    assert!(matches!(
        decision(&world, DOMAIN, "192.0.2.7").await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn a_network_that_is_not_one_or_is_listed_twice_is_refused_and_nothing_changes() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    for networks in [
        &["not a network"][..],
        &["198.51.100.1/24"][..],
        &["0.0.0.0/0"][..],
        &["192.0.2.0/24", "192.0.2.0/24"][..],
    ] {
        let written = siprec::set_organisation(
            &world.test.database,
            Actor::Operator(&world.operator),
            &world.tenant,
            &settings(true, networks),
        )
        .await;
        assert!(
            matches!(written, Err(Error::Invalid(_))),
            "{networks:?}: {written:?}"
        );
    }
    assert!(matches!(
        decision(&world, DOMAIN, RECORDER).await,
        Decision::Accept { .. }
    ));
}

#[tokio::test]
async fn a_change_is_in_the_organisations_audit_log() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;

    let connection = world.test.database.get().await.unwrap();
    let actions: Vec<String> = connection
        .query(
            "SELECT action FROM audit_log WHERE tenant_id = $1::text::uuid ORDER BY at",
            &[&world.tenant.as_str()],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(
        actions.iter().any(|action| action == "siprec.changed"),
        "{actions:?}"
    );
}

#[tokio::test]
async fn an_organisation_that_is_removed_takes_its_settings_with_it() {
    let world = set_up().await;
    switch_on(&world, &["198.51.100.0/24"]).await;
    tenants::disable(&world.test.database, &world.operator, &world.tenant)
        .await
        .expect("disable");
    tenants::delete(&world.test.database, &world.operator, &world.tenant, 0)
        .await
        .expect("delete");

    let connection = world.test.database.get().await.unwrap();
    let left: i64 = connection
        .query_one(
            "SELECT (SELECT count(*) FROM tenant_siprec) + (SELECT count(*) FROM tenant_siprec_sources)",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(left, 0);
}
