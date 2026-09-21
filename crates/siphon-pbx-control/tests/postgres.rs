//! The database resolver against a real Postgres: a directly-dialled extension with no stored flow is
//! resolved to a synthesised internal-ring flow.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL. The flow-lookup, SIP-domain and
//! extension-existence queries the resolver composes are each covered by siphon-pbx-core's own Postgres
//! tests; this proves they compose into the auto-ring resolution.
#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use siphon_pbx_control::resolve::{DatabaseResolver, FlowResolver, Resolution};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::extensions::{self, Extension};
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::{TenantId, tenants};
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::model::Block;
use siphon_pbx_flow::schedule::ZoneName;

const PASSWORD: &str = "correct horse battery staple";

fn now() -> jiff::Timestamp {
    "2026-09-17T09:00:00Z".parse().expect("timestamp")
}

/// An organisation with a SIP domain and one extension, and the operator who set it up.
async fn set_up() -> (TestDatabase, TenantId, SessionOperator) {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let operator = SessionOperator {
        operator_id: operators::create_first(
            database,
            &NewOperator {
                name: "Robin Hale".to_owned(),
                email: "operator@example.com".to_owned(),
                password: PASSWORD.to_owned(),
            },
        )
        .await
        .expect("operator"),
        name: "Robin Hale".to_owned(),
        email: "operator@example.com".to_owned(),
    };
    let tenant = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Example Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
    )
    .await
    .expect("organisation");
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
        Actor::Operator(&operator),
        &tenant,
        &Extension {
            number: ExtensionId::from("202"),
            name: "Sam Carter".to_owned(),
        },
    )
    .await
    .expect("extension");
    (test, tenant, operator)
}

#[tokio::test]
async fn a_directly_dialled_extension_resolves_to_a_synthesised_ring_flow() {
    let (test, tenant, _operator) = set_up().await;
    let resolver = DatabaseResolver::new(test.database.clone());

    // 202 is an extension of the organisation the call was placed to, and no stored flow claims it, so
    // the resolver synthesises a ring flow with no stored flow id and version 0.
    let resolution = resolver
        .resolve("202", Some("office.test"), None, now())
        .await
        .expect("resolve");
    let Resolution::Live {
        tenant: resolved,
        flow_id,
        version,
        flow,
        ..
    } = resolution
    else {
        panic!("expected a live resolution, got {resolution:?}");
    };
    assert_eq!(resolved, tenant);
    assert_eq!(flow_id, None);
    assert_eq!(version, 0);
    assert_eq!(flow.name, "Extension 202");
    let rings = flow.nodes.iter().find_map(|node| match &node.block {
        Block::RingExtension(ring) => Some(ring),
        _ => None,
    });
    assert_eq!(rings.expect("a ring block").extension.as_str(), "202");

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_number_that_is_not_an_extension_of_the_organisation_is_unknown() {
    let (test, _tenant, _operator) = set_up().await;
    let resolver = DatabaseResolver::new(test.database.clone());

    // 999 is no extension and no stored flow claims it.
    assert!(matches!(
        resolver
            .resolve("999", Some("office.test"), None, now())
            .await
            .expect("resolve"),
        Resolution::Unknown
    ));

    // 202 is an extension, but the call was placed to a domain no organisation owns, so it is not this
    // organisation's internal call.
    assert!(matches!(
        resolver
            .resolve("202", Some("elsewhere.test"), None, now())
            .await
            .expect("resolve"),
        Resolution::Unknown
    ));

    // With no dialled domain there is no organisation to place the extension in.
    assert!(matches!(
        resolver
            .resolve("202", None, None, now())
            .await
            .expect("resolve"),
        Resolution::Unknown
    ));

    test.finish().await.expect("cleanup");
}
