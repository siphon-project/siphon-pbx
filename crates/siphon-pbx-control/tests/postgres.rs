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
use siphon_pbx_core::directory;
use siphon_pbx_core::extensions::{self, NewExtension};
use siphon_pbx_core::flows::PublishOutcome;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::registrations::{self, Binding};
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::trunks::{
    self, Authentication, Direction, Identification, Password, Transport, TrunkSettings,
};
use siphon_pbx_core::{TenantId, flows, tenants};
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::model::{Block, FlowDirection};
use siphon_pbx_flow::schedule::ZoneName;

const PASSWORD: &str = "correct horse battery staple";

fn now() -> jiff::Timestamp {
    "2026-09-17T09:00:00Z".parse().expect("timestamp")
}

/// Panics unless `resolution` is the synthesised flow that rings `number` for `tenant`.
fn rings_the_extension(resolution: &Resolution, tenant: &TenantId, number: &str) {
    let Resolution::Live {
        tenant: resolved,
        flow_id,
        version,
        flow,
        ..
    } = resolution
    else {
        panic!("expected the internal ring, got {resolution:?}");
    };
    assert_eq!(resolved, tenant);
    assert_eq!(*flow_id, None, "an internal call needs no stored flow");
    assert_eq!(*version, 0);
    assert_eq!(flow.name, format!("Extension {number}"));
    let rings = flow.nodes.iter().find_map(|node| match &node.block {
        Block::RingExtension(ring) => Some(ring),
        _ => None,
    });
    assert_eq!(rings.expect("a ring block").extension.as_str(), number);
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
        &NewExtension {
            number: ExtensionId::from("202"),
            name: "Sam Carter".to_owned(),
            voicemail: true,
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

#[tokio::test]
async fn a_phone_that_dials_an_extension_at_the_servers_address_still_reaches_it() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = DatabaseResolver::new(database.clone());
    extensions::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewExtension {
            number: ExtensionId::from("203"),
            name: "Alex Morgan".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");

    // 203's softphone is configured with the server's address rather than the organisation's SIP
    // domain, so what it dials is `sip:202@198.51.100.7` and the Request-URI host names no
    // organisation. It is still 203 calling 202.
    let source = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &tenant,
        "203",
        "sip:203@office.test:5061",
        &[Binding {
            contact: "sip:203@198.51.100.7:47811;transport=tls".to_owned(),
            source: Some(source.to_owned()),
            expires_secs: 120,
        }],
    )
    .await
    .expect("record");

    let resolution = resolver
        .resolve("202", Some("198.51.100.7"), Some(source), now())
        .await
        .expect("resolve");
    // The caller was matched to its own registration, which is the only reason a Request-URI host
    // naming no organisation still found one.
    rings_the_extension(&resolution, &tenant, "202");

    // The same extension reached from a connection nobody registered — a trunk delivering a call to the
    // organisation's own SIP domain — rings it too, found by the domain rather than by the caller.
    let resolution = resolver
        .resolve(
            "202",
            Some("office.test"),
            Some("sip:203.0.113.9:5060;transport=udp"),
            now(),
        )
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202");

    // And it must not become a call out through a trunk, whatever the organisation's outbound flow
    // says: an internal number is internal, and sending it to a carrier would be billed.
    let outbound = flows::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        "Going out",
        FlowDirection::Outbound,
    )
    .await
    .expect("flow");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    let published = flows::publish(
        database,
        Actor::Operator(&operator),
        &tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    assert!(
        matches!(published, PublishOutcome::Published { .. }),
        "the outbound starter must be publishable for the gate below to mean anything: {published:?}"
    );
    organisation::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        Some(&outbound.summary.id),
    )
    .await
    .expect("choose");
    let resolution = resolver
        .resolve("202", Some("198.51.100.7"), Some(source), now())
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202");

    // And the gate on the one branch that spends money. A number nothing here answers on is a call going
    // out, and it is placed only for a caller tied to a live registration: a source nobody registered
    // reaches nothing, whatever it wrote in its From or its Request-URI. The organisation's outbound flow
    // is live now, so this is a refusal rather than an unreachable flow — which the registered phone
    // below proves by reaching it.
    for stranger in [None, Some("sip:203.0.113.9:5060;transport=udp")] {
        let resolution = resolver
            .resolve("0015550100", Some("office.test"), stranger, now())
            .await
            .expect("resolve");
        assert!(
            matches!(resolution, Resolution::Unknown),
            "{stranger:?} was allowed to place a call out: {resolution:?}"
        );
    }
    let resolution = resolver
        .resolve("0015550100", Some("office.test"), Some(source), now())
        .await
        .expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { flow_id: Some(id), .. } if id == &outbound.summary.id
        ),
        "the registered phone did not reach the outbound flow: {resolution:?}"
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_trunks_route_carries_what_its_carrier_recognises_the_call_by() {
    // The last link of the outbound identity: what an administrator stored on the trunk is what the
    // route a call out is built from carries. The builder's two modes are covered by the actor's own
    // tests; this proves the setting reaches it from storage rather than being defaulted on the way.
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = DatabaseResolver::new(database.clone());
    let key = MasterKey::new([7; 32]);
    let settings = |carrier_identifies_us_by| TrunkSettings {
        name: "Registrar".to_owned(),
        direction: Direction::Outbound,
        host: "registrar.example.com".to_owned(),
        port: None,
        transport: Transport::Udp,
        authentication: Authentication::Digest,
        carrier_identifies_us_by,
        username: Some("office-pbx".to_owned()),
        password: Some(Password::new("carrier secret for the office")),
        realm: None,
        registers: false,
        registration_interval_secs: None,
        source_networks: Vec::new(),
    };
    let trunk = trunks::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        Some(&key),
        &settings(Identification::PresentedNumber),
    )
    .await
    .expect("trunk");

    for expected in [
        Identification::PresentedNumber,
        Identification::TrunkAccount,
    ] {
        trunks::update(
            database,
            Actor::Operator(&operator),
            &tenant,
            Some(&key),
            &trunk.id,
            &settings(expected),
        )
        .await
        .expect("update");
        let route = resolver
            .trunk_route(&tenant, trunk.id.as_str())
            .await
            .expect("look the trunk up")
            .expect("a trunk that exists");
        assert_eq!(route.carrier_identifies_us_by, expected);
        assert_eq!(route.identity.as_deref(), Some("office-pbx"));
        assert_eq!(
            route.next_hop,
            "sip:registrar.example.com:5060;transport=udp"
        );
    }

    test.finish().await.expect("cleanup");
}
