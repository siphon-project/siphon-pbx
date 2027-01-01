//! The database resolver against a real Postgres: a directly-dialled extension with no stored flow is
//! resolved to a synthesised internal-ring flow.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL. The flow-lookup, SIP-domain and
//! extension-existence queries the resolver composes are each covered by siphon-pbx-core's own Postgres
//! tests; this proves they compose into the auto-ring resolution.
#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use siphon_pbx_control::control::CallerOrigin;
use siphon_pbx_control::incoming::CallSource;
use siphon_pbx_control::prompts::{DatabasePrompts, PromptSource};
use siphon_pbx_control::resolve::{
    DatabaseResolver, FlowResolver, IscPolicy, LiveFlows, Peer, Resolution,
};
use siphon_pbx_core::audit::{Actor, SecretAuthority};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::directory;
use siphon_pbx_core::extensions::{self, NewExtension};
use siphon_pbx_core::feature_codes::{self, FeatureAction, FeatureCodeSettings};
use siphon_pbx_core::flows::PublishOutcome;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::numbers::{self, NumberEntry};
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::prompts;
use siphon_pbx_core::registrations::{self, AorBindings, Binding};
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::sessions::SessionUser;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::toggles::{self, ToggleSettings};
use siphon_pbx_core::trunk_hosts::{self, TrunkHosts};
use siphon_pbx_core::trunks::{
    self, Authentication, Direction, DiversionHeaders, Identification, Password, Transport,
    TrunkMedia, TrunkSettings,
};
use siphon_pbx_core::users::Role;
use siphon_pbx_core::{TenantId, UserId, flows, instances, tenants};
use siphon_pbx_flow::directory::{Directory, ExtensionState};
use siphon_pbx_flow::ids::{ExtensionId, NodeId};
use siphon_pbx_flow::model::{
    Block, CallHandlingChange, Edge, Flow, FlowDirection, ForwardKind, Inbound, Node, Position,
    ToggleSetting, port,
};
use siphon_pbx_flow::schedule::ZoneName;

const PASSWORD: &str = "correct horse battery staple";

/// A dialling plan every organisation is created with. Country code 99 is assigned to no country.
fn a_plan() -> siphon_pbx_flow::numbers::NumberPlan {
    siphon_pbx_flow::numbers::NumberPlan {
        country_code: "99".to_owned(),
        national_prefix: "0".to_owned(),
        international_prefix: "00".to_owned(),
        emergency_numbers: vec!["112".to_owned()],
        premium_prefixes: Vec::new(),
        extension_digits: 6,
    }
}

fn now() -> jiff::Timestamp {
    "2026-09-17T09:00:00Z".parse().expect("timestamp")
}

/// A resolver whose trunk hosts have been resolved and came to nothing: what a sweep produces on a
/// system whose trunks all name an address, or that has none at all, which is every test here but the
/// one that configures a carrier by name.
///
/// It has to be said rather than left out. Until a sweep has finished no source can be ruled a stranger,
/// so a resolver with nothing installed owes every call a response — see
/// `a_carrier_known_only_by_a_name_is_owed_a_response_until_its_addresses_are_known`.
fn resolver_for(database: &Database) -> DatabaseResolver {
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    DatabaseResolver::new(database.clone(), hosts, None, IscPolicy::default())
}

/// A resolver reading `hosts`, so a test can say what the sweep learned without a resolver in the way.
fn resolver_with(database: &Database, hosts: &Arc<TrunkHosts>) -> DatabaseResolver {
    DatabaseResolver::new(
        database.clone(),
        Arc::clone(hosts),
        None,
        IscPolicy::default(),
    )
}

/// A resolver on a deployment that runs voice bots of its own, reached at `endpoint`.
fn resolver_running_voice_bots(database: &Database, endpoint: &str) -> DatabaseResolver {
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    DatabaseResolver::new(
        database.clone(),
        hosts,
        Some(Arc::new(
            siphon_pbx_core::voice_bots::VoiceRuntime::new(endpoint, "0123456789abcdef0123")
                .expect("a voice runtime"),
        )),
        IscPolicy::default(),
    )
}

/// Where a call came from, the two shapes a handover gives it in: the binding the registrar would have
/// recorded, `sip:<address>:<port>;transport=<proto>`, and the address it names.
fn arriving_from(binding: &str) -> CallSource<'_> {
    let address = binding
        .trim_start_matches("sip:")
        .split(':')
        .next()
        .expect("an address")
        .parse()
        .expect("an IPv4 test address");
    CallSource {
        binding: Some(binding),
        address: Some(address),
        authenticated: None,
    }
}

/// Panics unless nothing claims the number and the call is owed a final response.
fn unknown_to_a_peer(resolution: &Resolution) {
    assert!(
        matches!(
            resolution,
            Resolution::Unknown {
                peer: Peer::Known,
                ..
            }
        ),
        "expected an unknown number owed a response, got {resolution:?}"
    );
}

/// Panics unless nothing claims the number and the call is owed nothing at all.
fn unknown_to_a_stranger(resolution: &Resolution) {
    assert!(
        matches!(
            resolution,
            Resolution::Unknown {
                peer: Peer::Stranger,
                ..
            }
        ),
        "expected an unknown number owed nothing, got {resolution:?}"
    );
}

/// Panics unless `resolution` is the synthesised flow that rings `number` for `tenant`, placed by
/// `caller`.
///
/// The caller is asserted here rather than only on the outbound path because this flow falls through to a
/// mailbox, which answers the call and anchors it: the answer names the media profile that gates and aims
/// the caller's own leg, so an internal call misread as a carrier's plays its greeting at the LAN address
/// the phone signalled and records no audio at all.
fn rings_the_extension(
    resolution: &Resolution,
    tenant: &TenantId,
    number: &str,
    caller: CallerOrigin,
) {
    let Resolution::Live {
        tenant: resolved,
        flow_id,
        version,
        flow,
        caller: resolved_caller,
        ..
    } = resolution
    else {
        panic!("expected the internal ring, got {resolution:?}");
    };
    assert_eq!(resolved, tenant);
    assert_eq!(*resolved_caller, caller, "who placed the internal call");
    assert_eq!(*flow_id, None, "an internal call needs no stored flow");
    assert_eq!(*version, 0);
    assert_eq!(flow.name, format!("Extension {number}"));
    let rings = flow.nodes.iter().find_map(|node| match &node.block {
        Block::RingExtension(ring) => Some(ring),
        _ => None,
    });
    assert_eq!(rings.expect("a ring block").extension.as_str(), number);
}

/// The extension of the resolved organisation whose registered phone placed the call, as the resolution
/// says for the call's record.
fn placed_by(resolution: &Resolution) -> Option<&str> {
    match resolution {
        Resolution::Live {
            caller_extension, ..
        } => caller_extension.as_ref().map(ExtensionId::as_str),
        Resolution::Unknown { .. }
        | Resolution::ContinueSession { .. }
        | Resolution::IscWithoutReturnRoute
        | Resolution::OrganisationDisabled { .. }
        | Resolution::AccessRefused { .. }
        | Resolution::GeoRefused { .. } => {
            panic!("expected a live resolution, got {resolution:?}")
        }
    }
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
        via_token: None,
    };
    let tenant = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Example Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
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
    // This process's node, a member as a running process is: a phone's binding counts only while the
    // node that holds it is one.
    instances::register(
        database,
        &instances::NodeId::default(),
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register this node");
    // The organisation owns the numbers its flows in these tests claim: a flow may claim only numbers in its
    // organisation's list. The block holds every `+1555xxxx` number a test uses; one with a second organisation
    // gives that organisation numbers of its own, outside it.
    give_numbers(database, &tenant, 15550000, 15559999).await;
    (test, tenant, operator)
}

/// Give `tenant` the numbers from `first` to `last`, both included, as its own.
async fn give_numbers(database: &Database, tenant: &TenantId, first: i64, last: i64) {
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "INSERT INTO organisation_numbers (tenant_id, span)
             VALUES ($1::text::uuid, int8range($2::bigint, $3::bigint + 1, '[)'))",
            &[&tenant.as_str(), &first, &last],
        )
        .await
        .expect("owned numbers");
}

/// The Set override block a feature code's synthesised flow runs, and which toggle and state it names.
fn sets_the_override(resolution: &Resolution) -> (&str, ToggleSetting) {
    let Resolution::Live { flow, .. } = resolution else {
        panic!("expected a live resolution, got {resolution:?}");
    };
    let block = flow
        .nodes
        .iter()
        .find_map(|node| match &node.block {
            Block::SetOverride(block) => Some(block),
            _ => None,
        })
        .expect("a set-override block");
    (block.toggle.as_str(), block.state)
}

/// **A feature code works for a phone of the organisation, and does nothing for anybody else.**
///
/// The two halves are one test deliberately, and the trap it avoids has caught this project before: the
/// first test guarding the outbound toll gate asserted only that an unregistered source resolved to
/// `Unknown`, and with no published flow a *registered* caller resolved to `Unknown` too — so it passed
/// identically with the gate removed. A refusal is only evidence beside the success it is a refusal of. Here
/// the same dialled string, on the same resolver, against the same stored code, is shown to reach the
/// override for the phone that is entitled to it and to reach nothing for:
///
///   * an unregistered source, even one naming the organisation's own SIP domain in the Request-URI,
///     which is the spoofable half and the whole reason the registrar decides this;
///   * a registered phone of a *different* organisation, which is a registered phone to the media gate
///     but has no business flipping this organisation's switches.
///
/// Delete the `caller` condition on the lookup in `DatabaseResolver::resolve` and the first two
/// assertions collapse together with it, which is what makes them a gate rather than a decoration.
#[tokio::test]
async fn a_feature_code_is_reached_by_the_organisations_own_phone_and_by_nobody_else() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let by = Actor::Operator(&operator);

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

    // ── THE POSITIVE CONTROL: this organisation's own registered phone reaches it.
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");

    let resolution = resolver
        .resolve(
            "*72",
            Some("office.test"),
            arriving_from(ours),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    let Resolution::Live {
        tenant: resolved,
        flow_id,
        version,
        flow,
        caller,
        ..
    } = &resolution
    else {
        panic!("the organisation's own phone must reach its code, got {resolution:?}");
    };
    assert_eq!(resolved, &tenant);
    assert_eq!(*flow_id, None, "a feature code needs no stored flow");
    assert_eq!(*version, 0);
    assert_eq!(flow.name, "Feature code *72");
    assert_eq!(*caller, CallerOrigin::RegisteredPhone);
    assert_eq!(
        sets_the_override(&resolution),
        (night.id.as_str(), ToggleSetting::On)
    );
    // And the call's record will say which extension dialled it, which is the whole answer to who put
    // the office into night service.
    assert_eq!(placed_by(&resolution), Some("202"));

    // ── THE REFUSAL: an unregistered source, naming the organisation's own SIP domain. A stranger can
    // put any host it likes in a Request-URI, so this is the shape of the attack.
    unknown_to_a_peer(
        &resolver
            .resolve(
                "*72",
                Some("office.test"),
                CallSource::default(),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    // ── A SOURCE ONE PORT OFF OUR PHONE'S: over TLS the port names the connection, so this is another
    // connection from the same address, and nothing registered on it: a stranger, owed nothing.
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "*72",
                Some("office.test"),
                arriving_from("sip:198.51.100.7:47812;transport=tls"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    // ── AND THE OTHER REFUSAL: a registered phone, of a different organisation. It is a registered
    // phone to the media gate, and its extension number means nothing here.
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("second organisation");
    tenants::set_sip_domain(
        database,
        &operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("their SIP domain");
    let theirs = "sip:198.51.100.8:47811;transport=tls";
    extensions::create(
        database,
        by,
        &other,
        &NewExtension {
            number: ExtensionId::from("202"),
            name: "Their Sam".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("their extension");
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@other.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.8:47811;transport=tls".to_owned(),
                source: Some(theirs.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    // Their phone really is registered, and named theirs, so the refusal below is about whose phone it
    // is and not a binding that was never stored.
    assert_eq!(
        registrations::extension_by_source(database, theirs)
            .await
            .expect("lookup"),
        Some((other.clone(), ExtensionId::from("202")))
    );
    unknown_to_a_peer(
        &resolver
            .resolve(
                "*72",
                Some("office.test"),
                arriving_from(theirs),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    test.finish().await.expect("cleanup");
}

/// **The codes that change the dialling phone's own settings resolve for the organisation's phone, with
/// the number dialled after the code as the forward's target, and for nobody else.**
///
/// The positive control is the registered phone in the same test; the refusal is a source nothing is
/// registered on, which finds no code and so cannot change anybody's extension.
#[tokio::test]
async fn a_phone_dialling_a_forward_or_do_not_disturb_code_reaches_it_and_a_stranger_does_not() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let by = Actor::Operator(&operator);
    for (code, action) in [
        (
            "*72",
            FeatureAction::Forward {
                when: ForwardKind::Always,
            },
        ),
        (
            "*78",
            FeatureAction::SetDoNotDisturb {
                state: ToggleSetting::On,
            },
        ),
    ] {
        feature_codes::create(
            database,
            by,
            &tenant,
            &FeatureCodeSettings {
                code: code.to_owned(),
                name: format!("Code {code}"),
                action,
                confirmation: None,
            },
        )
        .await
        .expect("the code is claimed");
    }
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let changes = |resolution: &Resolution| {
        let Resolution::Live { flow, .. } = resolution else {
            panic!("expected a live resolution, got {resolution:?}");
        };
        flow.nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::SetCallHandling(block) => Some(block.change.clone()),
                _ => None,
            })
            .expect("a set call handling block")
    };
    let resolve = |dialled: &'static str, from: Option<&'static str>| {
        let resolver = &resolver;
        async move {
            let source = from.map(arriving_from).unwrap_or_default();
            resolver
                .resolve(dialled, Some("office.test"), source, None, None, now())
                .await
                .expect("resolve")
        }
    };

    let forward = resolve("*72201", Some(ours)).await;
    assert_eq!(
        changes(&forward),
        CallHandlingChange::Forward {
            when: ForwardKind::Always,
            target: "201".to_owned(),
        }
    );
    assert_eq!(placed_by(&forward), Some("202"));
    let silence = resolve("*78", Some(ours)).await;
    assert_eq!(
        changes(&silence),
        CallHandlingChange::DoNotDisturb {
            state: ToggleSetting::On,
        }
    );
    assert_eq!(placed_by(&silence), Some("202"));
    // A mis-keyed digit after do not disturb reaches nothing, beside the forward that takes one.
    unknown_to_a_peer(&resolve("*781", Some(ours)).await);
    // And an unregistered source naming the organisation's own domain reaches neither.
    unknown_to_a_peer(&resolve("*72201", None).await);
    unknown_to_a_peer(&resolve("*78", None).await);
    test.finish().await.expect("cleanup");
}

/// A code the organisation has not claimed is nothing, even dialled from its own phone: the resolver
/// falls through to the number lookup, where a `*`-prefixed string matches nothing.
///
/// Worth its own test because the alternative — a dialled code that found no row quietly doing
/// something, or erroring — is what would make claiming codes dangerous.
#[tokio::test]
async fn a_code_the_organisation_has_not_claimed_reaches_nothing() {
    let (test, _, _operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    for dialled in ["*72", "#99", "**"] {
        let resolution = resolver
            .resolve(
                dialled,
                Some("office.test"),
                arriving_from(ours),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve");
        unknown_to_a_peer(&resolution);
    }
    test.finish().await.expect("cleanup");
}

/// A code that plays a confirmation runs it after the override, and only on the way the override was
/// actually set: nothing is played when the switch did not move.
#[tokio::test]
async fn a_feature_codes_confirmation_is_played_only_where_the_override_was_set() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let by = Actor::Operator(&operator);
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
    let prompt = prompts::create(database, by, &tenant, "The office is closed", &wav(500, 1))
        .await
        .expect("prompt");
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
    .expect("the code is claimed");
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");

    let resolution = resolver
        .resolve(
            "*72",
            Some("office.test"),
            arriving_from(ours),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    let Resolution::Live { flow, .. } = &resolution else {
        panic!("expected the feature code's flow, got {resolution:?}");
    };
    let announcement = flow
        .nodes
        .iter()
        .find(|node| matches!(&node.block, Block::Announcement(_)))
        .expect("the confirmation is in the flow");
    // On `next` and not on `failed`. The one thing worse than silence is being told the office is
    // closed when the switch did not move.
    assert_eq!(
        flow.next(
            &NodeId::from("action"),
            &siphon_pbx_flow::ids::PortId::from(port::NEXT)
        ),
        Some(&announcement.id),
        "the confirmation belongs on the way the override was set"
    );
    let failed = flow
        .next(
            &NodeId::from("action"),
            &siphon_pbx_flow::ids::PortId::from(port::FAILED),
        )
        .expect("the failed port is wired");
    assert_ne!(
        failed, &announcement.id,
        "nothing may be played when the override was not set"
    );
    // And it is wired somewhere, so neither outcome leaves the call with nothing driving it.
    assert!(flow.node(failed).is_some());

    // The validator agrees it is a flow, which is what makes running it on the one executor safe.
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        siphon_pbx_flow::validate::validate(flow, &seen).issues,
        vec![]
    );
    test.finish().await.expect("cleanup");
}

/// **An extension is rung directly only by the organisation's own registered phones and by a trunk
/// configured for that organisation.** siphon-pbx never challenges an INVITE, so the source is the only
/// thing that says who is calling, and the Request-URI host and the From are the sender's to write. Every
/// refusal here sits beside the same call succeeding from a source entitled to it, so a gate that refused
/// everything fails the controls and a gate that was removed fails the refusals.
#[tokio::test]
async fn an_extension_is_rung_only_by_its_organisations_phones_and_trunks() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    let resolver = resolver_with(database, &hosts);
    // The organisation's own carrier, another organisation's, and a carrier both of them buy from.
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24"],
    )
    .await;
    // Both organisations buy from one carrier that is configured by its address.
    carrier_on(
        database,
        &operator,
        &tenant,
        "Shared carrier",
        "192.0.2.9",
        &[],
    )
    .await;
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    carrier_on(
        database,
        &operator,
        &other,
        "Other carrier",
        "other-carrier.example.com",
        &["203.0.113.0/25"],
    )
    .await;
    carrier_on(
        database,
        &operator,
        &other,
        "Shared carrier",
        "192.0.2.9",
        &[],
    )
    .await;
    let own_trunk = arriving_from("sip:198.51.100.7:5060;transport=udp");
    let other_trunk = arriving_from("sip:203.0.113.9:5060;transport=udp");
    let shared_trunk = arriving_from("sip:192.0.2.9:5060;transport=udp");
    let stranger = arriving_from("sip:203.0.113.200:5060;transport=udp");
    let ring = |source| resolver.resolve("202", Some("office.test"), source, None, None, now());

    // The positive control: the organisation's own trunk rings the extension, so the refusals below are
    // the gate and not an extension nothing can reach.
    let resolution = ring(own_trunk).await.expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);
    assert_eq!(placed_by(&resolution), None);

    // A stranger writing the organisation's own domain rings nothing and is owed nothing.
    unknown_to_a_stranger(&ring(stranger).await.expect("resolve"));
    // Another organisation's carrier is a known peer: refused, not rung, and not silenced.
    unknown_to_a_peer(&ring(other_trunk).await.expect("resolve"));
    // A carrier both organisations buy from does not say whose call it is, so it rings neither.
    unknown_to_a_peer(&ring(shared_trunk).await.expect("resolve"));
    // A handover that named no source cannot be told from a carrier, so it is answered and not rung.
    unknown_to_a_peer(&ring(CallSource::default()).await.expect("resolve"));

    // While a DNS-named trunk host is not resolved no source can be ruled a stranger: the call is
    // answered (a carrier is not silenced) and the extension still does not ring, from the organisation's
    // own trunk address too, because its owner cannot be settled.
    let unsettled = DatabaseResolver::new(
        database.clone(),
        Arc::new(TrunkHosts::default()),
        None,
        IscPolicy::default(),
    );
    for source in [own_trunk, stranger] {
        unknown_to_a_peer(
            &unsettled
                .resolve("202", Some("office.test"), source, None, None, now())
                .await
                .expect("resolve"),
        );
    }

    // One of the organisation's own registered phones is unchanged: it rings, as its own phone.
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
    let phone = "sip:203.0.113.150:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:203@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:203@203.0.113.150:47811;transport=tls".to_owned(),
                source: Some(phone.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let resolution = ring(arriving_from(phone)).await.expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::RegisteredPhone);
    assert_eq!(placed_by(&resolution), Some("203"));

    // A registered phone of ANOTHER organisation writing this organisation's domain does not ring it.
    extensions::create(
        database,
        Actor::Operator(&operator),
        &other,
        &NewExtension {
            number: ExtensionId::from("301"),
            name: "Pat Lee".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    let foreign_phone = "sip:203.0.113.160:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:301@other.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:301@203.0.113.160:47811;transport=tls".to_owned(),
                source: Some(foreign_phone.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let resolution = ring(arriving_from(foreign_phone)).await.expect("resolve");
    assert!(
        !matches!(&resolution, Resolution::Live { tenant: resolved, .. } if resolved == &tenant),
        "another organisation's phone rang this organisation's extension: {resolution:?}"
    );

    // A number a flow claims is still anybody's to call: a DID is not an extension.
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    reaches(
        &resolver
            .resolve(
                "+15550100",
                Some("office.test"),
                stranger,
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
        &tenant,
        "a stranger calling a number a flow claims",
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_directly_dialled_extension_resolves_to_a_synthesised_ring_flow() {
    let (test, tenant, operator) = set_up().await;
    let resolver = resolver_for(&test.database);
    // An extension is rung directly only by the organisation's own phones and by its own trunks, so the
    // call comes from the organisation's carrier.
    carrier_on(
        &test.database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24"],
    )
    .await;

    // 202 is an extension of the organisation the call was placed to, and no stored flow claims it, so
    // the resolver synthesises a ring flow with no stored flow id and version 0.
    let resolution = resolver
        .resolve(
            "202",
            Some("office.test"),
            arriving_from("sip:198.51.100.7:5060;transport=udp"),
            None,
            None,
            now(),
        )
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
async fn a_bot_this_deployment_runs_is_reached_at_its_runtime_and_one_somebody_else_runs_at_its_address()
 {
    // **The one place the two kinds of voice bot become one thing.** Whichever kind a flow names, the
    // adapter asks for an address and hands it to the media engine, so there is no second way to attach a
    // bot to a call and a flow cannot tell them apart. That is the claim, and it is worth a test of its own
    // because the two answers come from different columns: an endpoint bot's own `endpoint`, and the
    // deployment's runtime for a hosted one.
    use siphon_pbx_core::voice_bots;

    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let by = Actor::Operator(&operator);
    let key = MasterKey::new([0x5a; 32]);
    let runtime = "ws://127.0.0.1:9111/voice";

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
    let (language_model, recogniser, voice) = providers_of(database, by, &tenant, &key).await;
    let ours = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &hosted_bot("Ours", &language_model, &recogniser, &voice),
    )
    .await
    .expect("a hosted bot");

    let resolver = resolver_running_voice_bots(database, runtime);
    // A bot somebody else runs is reached where the administrator said, and the deployment's own runtime
    // has nothing to do with it.
    let at_an_endpoint = resolver
        .voice_bot(&tenant, theirs.id.as_str())
        .await
        .expect("looked up")
        .expect("an address");
    assert_eq!(
        at_an_endpoint.endpoint.as_str(),
        "wss://bot.example.com/stream"
    );
    // A bot this deployment runs is reached at the runtime, with no address of its own anywhere.
    let hosted = resolver
        .voice_bot(&tenant, ours.id.as_str())
        .await
        .expect("looked up")
        .expect("an address");
    assert_eq!(hosted.endpoint.as_str(), runtime);
    // A bot nobody has is `None`, which is the narrow race the adapter reads as "deleted mid-call" and
    // answers with the block's unavailable port.
    assert!(
        resolver
            .voice_bot(&tenant, "aaaaaaaa-0000-4000-8000-000000000009")
            .await
            .expect("looked up")
            .is_none()
    );

    // **And on a deployment that runs no bots, a hosted one is an error rather than a `None`.** The two
    // mean different things to whoever reads the log: `None` is a bot somebody deleted mid-call, this is a
    // bot that cannot run here at all, and only one of them names something to fix. Both take the block's
    // unavailable port.
    let without = resolver_for(database);
    match without.voice_bot(&tenant, ours.id.as_str()).await {
        Err(error) => {
            let said = error.to_string();
            assert!(said.contains("this PBX runs"), "{said}");
            assert!(said.contains("voice runtime is not configured"), "{said}");
        }
        other => panic!("a hosted bot was reachable with no runtime configured: {other:?}"),
    }
    // THE POSITIVE CONTROL on the same resolver: a bot somebody else runs is unaffected by whether this
    // deployment runs any, which is the whole of "the overlay not deployed behaves exactly as before".
    assert_eq!(
        without
            .voice_bot(&tenant, theirs.id.as_str())
            .await
            .expect("looked up")
            .expect("an address")
            .endpoint
            .as_str(),
        "wss://bot.example.com/stream"
    );

    test.finish().await.expect("cleanup");
}

/// Settings for a voice bot somebody else runs. Every field a hosted bot uses stays off.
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
        audio: None,
        prepare_url: None,
        instance_domain: None,
        instance_network: None,
    }
}

/// Settings for a voice bot this PBX runs, naming one of the organisation's models for each job.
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
        audio: None,
        prepare_url: None,
        instance_domain: None,
        instance_network: None,
    }
}

/// An AI provider with a language model, a recogniser and a voice on it, for a hosted bot to name.
async fn providers_of(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: &MasterKey,
) -> (String, String, String) {
    use siphon_pbx_core::ai::providers::{
        self, ApiKey, Capability, Hosting, ModelSettings, ProviderKind, ProviderSettings,
        VoiceSettings,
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
            base_url: "http://127.0.0.1:9112".to_owned(),
            api_key: Some(ApiKey::new("the-organisations-key")),
        },
    )
    .await
    .expect("a provider");
    let model = |name: &str, capability: Capability| ModelSettings {
        name: name.to_owned(),
        capability,
        provider_id: provider.id.clone(),
        model: "a-model".to_owned(),
        language: None,
    };
    let language_model = providers::create_model(
        database,
        by,
        tenant,
        &model("Own model", Capability::LanguageModel),
    )
    .await
    .expect("a language model");
    let recogniser = providers::create_model(
        database,
        by,
        tenant,
        &model("Own recogniser", Capability::SpeechToText),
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
        language_model.id.as_str().to_owned(),
        recogniser.id.as_str().to_owned(),
        voice.id.as_str().to_owned(),
    )
}

#[tokio::test]
async fn a_number_that_is_not_an_extension_of_the_organisation_is_unknown() {
    let (test, _tenant, _operator) = set_up().await;
    let resolver = resolver_for(&test.database);

    // 999 is no extension and no stored flow claims it. The handover says nothing about where the call
    // came from, so nothing can be told about it and it is answered rather than dropped.
    unknown_to_a_peer(
        &resolver
            .resolve(
                "999",
                Some("office.test"),
                CallSource::default(),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    // 202 is an extension, but the call was placed to a domain no organisation owns, so it is not this
    // organisation's internal call.
    unknown_to_a_peer(
        &resolver
            .resolve(
                "202",
                Some("elsewhere.test"),
                CallSource::default(),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    // With no dialled domain there is no organisation to place the extension in.
    unknown_to_a_peer(
        &resolver
            .resolve("202", None, CallSource::default(), None, None, now())
            .await
            .expect("resolve"),
    );

    // And the same numbers from an address nothing here has any relationship with are owed nothing:
    // no registration binding owns that source and no trunk is configured anywhere near it.
    for number in ["999", "202"] {
        unknown_to_a_stranger(
            &resolver
                .resolve(
                    number,
                    Some("elsewhere.test"),
                    arriving_from("sip:203.0.113.9:5060;transport=udp"),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve"),
        );
    }

    test.finish().await.expect("cleanup");
}

/// A call from a browser's own connection is a browser's, and still the organisation's own registered
/// client: the same call from a desk phone's is the phone's, and from nobody's is `Elsewhere`.
/// What a ring is told about an extension's contacts: a browser alone is a browser target, and a
/// browser beside a desk phone is an ordinary phone target, because one profile serves an address-of-record.
#[tokio::test]
async fn an_extension_reached_only_by_browsers_is_rung_as_one_and_a_mixed_one_as_a_phone() {
    use siphon_pbx_control::control::RingTarget;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let node = siphon_pbx_core::instances::NodeId::default();
    for number in ["203", "204"] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            &tenant,
            &NewExtension {
                number: ExtensionId::from(number),
                name: "Alex Morgan".to_owned(),
                voicemail: true,
            },
        )
        .await
        .expect("extension");
    }
    let browser = Binding {
        contact: "sip:k3j2h1g0@z9y8x7.invalid;transport=ws".to_owned(),
        source: Some("sip:198.51.100.7:47811;transport=ws".to_owned()),
        expires_secs: 120,
        auth_username: None,
    };
    let phone = Binding {
        contact: "sip:204@198.51.100.8:47812;transport=tls".to_owned(),
        source: Some("sip:198.51.100.8:47812;transport=tls".to_owned()),
        expires_secs: 120,
        auth_username: None,
    };
    for (aor, bindings) in [
        ("sip:203@office.test", vec![browser.clone()]),
        ("sip:204@office.test", vec![browser, phone]),
    ] {
        registrations::record_extension(
            database,
            &node,
            &AorBindings {
                aor: aor.to_owned(),
                bindings,
            },
        )
        .await
        .expect("record");
    }
    let resolver = resolver_for(database);
    assert_eq!(
        resolver
            .registered_targets(&tenant, "203", now())
            .await
            .expect("targets"),
        vec![RingTarget::Browser("sip:203@office.test".to_owned())]
    );
    assert_eq!(
        resolver
            .registered_targets(&tenant, "204", now())
            .await
            .expect("targets"),
        vec![RingTarget::Aor("sip:204@office.test".to_owned())]
    );
    // What a hop served here reads for the address it names is the same answer, so a browser rung for
    // another node's call is offered what a browser takes and a mixed or phone-only address is not.
    let here = node.as_str();
    let hop_reads = |aor: &'static str| async move {
        registrations::browser_only_here(database, here, aor)
            .await
            .expect("read")
    };
    assert!(hop_reads("sip:203@office.test").await);
    assert!(!hop_reads("sip:204@office.test").await, "browser and phone");
    assert!(
        !hop_reads("sip:299@office.test").await,
        "nothing registered"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_from_a_websocket_registration_is_a_browsers_and_from_a_tls_one_a_phones() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    for number in ["203", "204"] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            &tenant,
            &NewExtension {
                number: ExtensionId::from(number),
                name: "Alex Morgan".to_owned(),
                voicemail: true,
            },
        )
        .await
        .expect("extension");
    }
    let browser = "sip:198.51.100.7:47811;transport=ws";
    let phone = "sip:198.51.100.8:47812;transport=tls";
    for (aor, contact, source) in [
        (
            "sip:203@office.test",
            "sip:k3j2h1g0@z9y8x7.invalid;transport=ws",
            browser,
        ),
        (
            "sip:204@office.test:5061",
            "sip:204@198.51.100.8:47812;transport=tls",
            phone,
        ),
    ] {
        registrations::record_extension(
            database,
            &siphon_pbx_core::instances::NodeId::default(),
            &AorBindings {
                aor: aor.to_owned(),
                bindings: vec![Binding {
                    contact: contact.to_owned(),
                    source: Some(source.to_owned()),
                    expires_secs: 120,
                    auth_username: None,
                }],
            },
        )
        .await
        .expect("record");
    }
    for (source, expected, placed) in [
        (browser, CallerOrigin::RegisteredBrowser, Some("203")),
        (phone, CallerOrigin::RegisteredPhone, Some("204")),
    ] {
        let resolution = resolver
            .resolve(
                "202",
                Some("office.test"),
                arriving_from(source),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve");
        rings_the_extension(&resolution, &tenant, "202", expected);
        assert_eq!(placed_by(&resolution), placed, "{source}");
    }
    // A source that is neither a registration nor a trunk does not ring an extension directly; the
    // browser and the phone above are the positive controls on the same path.
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "202",
                Some("office.test"),
                arriving_from("sip:203.0.113.9:5060;transport=udp"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_phone_that_dials_an_extension_at_the_servers_address_still_reaches_it() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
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
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:203@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:203@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(source.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");

    let resolution = resolver
        .resolve(
            "202",
            Some("198.51.100.7"),
            arriving_from(source),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    // The caller was matched to its own registration, which is the only reason a Request-URI host
    // naming no organisation still found one — and the same match is what says its media leaves a NAT
    // binding rather than the address it signalled.
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::RegisteredPhone);
    // And the call's record will say 203 placed it, which is what makes it 203's holder's to see.
    assert_eq!(placed_by(&resolution), Some("203"));

    // The same extension reached from a connection nobody registered — a trunk of the organisation
    // delivering a call to its own SIP domain — rings it too, found by the domain rather than by the
    // caller.
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["192.0.2.0/24"],
    )
    .await;
    let resolution = resolver
        .resolve(
            "202",
            Some("office.test"),
            arriving_from("sip:192.0.2.9:5060;transport=udp"),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    // No registration owns that source, so it is a carrier's call — which keeps the gate its signalled
    // address earns, because a carrier's media really does leave the address it signalled.
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);
    // And no extension of ours placed it, whatever its From says.
    assert_eq!(placed_by(&resolution), None);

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
        .resolve(
            "202",
            Some("198.51.100.7"),
            arriving_from(source),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::RegisteredPhone);

    // And the gate on the one branch that spends money. A number nothing here answers on is a call going
    // out, and it is placed only for a caller tied to a live registration: a source nobody registered
    // reaches nothing, whatever it wrote in its From or its Request-URI. The organisation's outbound flow
    // is live now, so this is a refusal rather than an unreachable flow — which the registered phone
    // below proves by reaching it.
    unknown_to_a_peer(
        &resolver
            .resolve(
                "0015550100",
                Some("office.test"),
                CallSource::default(),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    // And an address nothing here knows is owed nothing at all, not even the refusal.
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "0015550100",
                Some("office.test"),
                arriving_from("sip:203.0.113.9:5060;transport=udp"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    let resolution = resolver
        .resolve(
            "0015550100",
            Some("office.test"),
            arriving_from(source),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { flow_id: Some(id), .. } if id == &outbound.summary.id
        ),
        "the registered phone did not reach the outbound flow: {resolution:?}"
    );
    // And the resolution says the caller is one of our own phones, which is what the dial the flow
    // places reads to gate the caller's own media: a phone is behind NAT and signals an address its
    // media never leaves, so a call out that anchored it like a carrier carried no audio at all.
    assert!(
        matches!(
            &resolution,
            Resolution::Live {
                caller: CallerOrigin::RegisteredPhone,
                ..
            }
        ),
        "a call out from a registered phone was not recognised as one: {resolution:?}"
    );
    // A call out is its caller's: the member holding 203 finds it in their own call log.
    assert_eq!(placed_by(&resolution), Some("203"));

    test.finish().await.expect("cleanup");
}

/// A call that came on no registration's connection, from `address`, carrying the identity siphon-sip's
/// script proved with a digest.
fn authenticated_from<'a>(binding: &'a str, user: &'a str, realm: &'a str) -> CallSource<'a> {
    CallSource {
        authenticated: Some(siphon_pbx_control::incoming::Authenticated { user, realm }),
        ..arriving_from(binding)
    }
}

#[tokio::test]
async fn a_phone_calling_on_another_connection_is_its_extension_once_it_answered_the_digest_and_only_in_its_realm()
 {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    tenants::set_sip_domain(
        database,
        &operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("their SIP domain");
    for number in ["203", "204"] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            &tenant,
            &NewExtension {
                number: ExtensionId::from(number),
                name: "Alex Morgan".to_owned(),
                voicemail: true,
            },
        )
        .await
        .expect("extension");
    }
    // 203 registered on one connection and calls on another: no binding has this source.
    let elsewhere = "sip:198.51.100.7:51234;transport=tls";
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "202",
                Some("office.test"),
                arriving_from(elsewhere),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    // Having answered the challenge under the organisation's SIP domain, it is 203 calling 202.
    let resolution = resolver
        .resolve(
            "202",
            Some("office.test"),
            authenticated_from(elsewhere, "203", "office.test"),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::RegisteredPhone);
    assert_eq!(placed_by(&resolution), Some("203"));
    // The realm names the organisation, so the same identity under another organisation's domain is not
    // this one's 203, and the other organisation has no 203 at all.
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "202",
                Some("office.test"),
                authenticated_from(elsewhere, "203", "other.test"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    // An extension that may not register places no call by digest either.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE extensions SET registration_allowed = false WHERE number = '204'",
            &[],
        )
        .await
        .expect("bar 204");
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "202",
                Some("office.test"),
                authenticated_from(elsewhere, "204", "office.test"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    // A call that dials no number is owed an answer once its phone is known by its digest.
    assert_eq!(
        resolver
            .peer(authenticated_from(elsewhere, "203", "office.test"), now())
            .await
            .expect("peer"),
        Peer::Known
    );
    assert_eq!(
        resolver
            .peer(arriving_from(elsewhere), now())
            .await
            .expect("peer"),
        Peer::Stranger
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_invite_naming_an_organisation_on_no_phones_connection_is_challenged_and_a_trusted_peers_is_not()
 {
    use siphon_pbx_core::invite_callers::{InviteCallers, InviteCheck};
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    tenants::set_sip_domain(
        database,
        &operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("their SIP domain");
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "192.0.2.5",
        &["192.0.2.0/24"],
    )
    .await;
    let phone = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:203@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:203@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(phone.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let network =
        |text: &str| siphon_pbx_core::trunks::SourceNetwork::parse(text).expect("network");
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    let resolver = DatabaseResolver::new(
        database.clone(),
        hosts,
        None,
        IscPolicy {
            trusted: vec![network("203.0.113.10")],
            ..IscPolicy::default()
        },
    )
    .with_cluster(siphon_pbx_control::resolve::ClusterPolicy::new(
        siphon_pbx_core::instances::NodeId::default(),
        None,
        vec![network("203.0.113.20")],
        None,
    ));
    let check = |binding: &'static str, from: &'static str| {
        let address = binding
            .trim_start_matches("sip:")
            .split(':')
            .next()
            .and_then(|address| address.parse().ok());
        let resolver = &resolver;
        async move {
            resolver
                .check(Some(binding), address, from, now())
                .await
                .expect("check")
        }
    };
    let challenge = |realm: &str| InviteCheck::Challenge {
        realm: realm.to_owned(),
    };
    // A phone on a connection nobody registered, naming an organisation: asked to prove which phone it is,
    // under that organisation's own domain, whichever one it names.
    let elsewhere = "sip:198.51.100.7:51234;transport=tls";
    assert_eq!(
        check(elsewhere, "office.test").await,
        challenge("office.test")
    );
    assert_eq!(
        check(elsewhere, "Other.Test").await,
        challenge("other.test")
    );
    // The same connection the phone registered on: already its call, nothing asked.
    assert_eq!(check(phone, "office.test").await, InviteCheck::Pass);
    // A carrier, an S-CSCF and another node may write our domain in their From and are never challenged.
    assert_eq!(
        check("sip:192.0.2.9:5060;transport=udp", "office.test").await,
        InviteCheck::Pass
    );
    assert_eq!(
        check("sip:203.0.113.10:5060;transport=udp", "office.test").await,
        InviteCheck::Pass
    );
    assert_eq!(
        check("sip:203.0.113.20:5060;transport=udp", "office.test").await,
        InviteCheck::Pass
    );
    // A stranger naming none of our domains is left to be dropped as before.
    assert_eq!(check(elsewhere, "example.com").await, InviteCheck::Pass);
    assert_eq!(check(elsewhere, "not a host").await, InviteCheck::Pass);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_phone_of_another_organisation_calling_one_of_this_ones_numbers_places_it_as_nobody_here()
{
    // Its extension number is a number in its own organisation. Recorded here, the call would look placed
    // by whoever holds the same number in this one, and land in their call log with its transcript.
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    tenants::set_sip_domain(
        database,
        &operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("their SIP domain");
    // The same number in both organisations: the collision this guards against.
    for organisation in [&tenant, &other] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            organisation,
            &NewExtension {
                number: ExtensionId::from("203"),
                name: "Alex Morgan".to_owned(),
                voicemail: true,
            },
        )
        .await
        .expect("extension");
    }
    let ours = "sip:198.51.100.7:47811;transport=tls";
    let theirs = "sip:198.51.100.8:47811;transport=tls";
    // Each phone registers under its own organisation's SIP domain, which is how its binding is told
    // whose it is.
    for (domain, source) in [("office.test", ours), ("other.test", theirs)] {
        registrations::record_extension(
            database,
            &siphon_pbx_core::instances::NodeId::default(),
            &AorBindings {
                aor: format!("sip:203@{domain}:5061"),
                bindings: vec![Binding {
                    contact: format!("sip:203@{}", source.trim_start_matches("sip:")),
                    source: Some(source.to_owned()),
                    expires_secs: 120,
                    auth_username: None,
                }],
            },
        )
        .await
        .expect("record");
    }

    // This organisation's own 203 placed its call to the number.
    let resolution = resolver
        .resolve(
            "+15550100",
            Some("office.test"),
            arriving_from(ours),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(&resolution, Resolution::Live { tenant: resolved, .. } if resolved == &tenant),
        "{resolution:?}"
    );
    assert_eq!(placed_by(&resolution), Some("203"));

    // The other organisation's 203 reaches the same flow, as a registered phone for the media gate, but it
    // is nobody's call here.
    let resolution = resolver
        .resolve(
            "+15550100",
            Some("office.test"),
            arriving_from(theirs),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { tenant: resolved, caller: CallerOrigin::RegisteredPhone, .. }
                if resolved == &tenant
        ),
        "{resolution:?}"
    );
    assert_eq!(placed_by(&resolution), None);

    test.finish().await.expect("cleanup");
}

/// A trunk of `tenant` recognised at `host` (an address, or a DNS name with `networks` declared).
///
/// Both ways are needed here: a declared source network cannot be shared, since
/// `trunk_source_networks_exclusive` refuses one that overlaps another anywhere on the system, while
/// nothing stops two organisations naming the same carrier address as their trunk's host — which is the
/// one way an address really can belong to two of them.
async fn carrier_on(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    name: &str,
    host: &str,
    networks: &[&str],
) {
    trunks::create(
        database,
        Actor::Operator(operator),
        SecretAuthority::Granted,
        tenant,
        Some(&MasterKey::new([7; 32])),
        &TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: None,
            name: name.to_owned(),
            direction: Direction::Both,
            host: host.to_owned(),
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
        },
    )
    .await
    .expect("trunk");
}

/// Publish a flow of `tenant` that hangs up and claims `claim`; its id.
async fn publish_claiming(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    name: &str,
    claim: Inbound,
) -> siphon_pbx_core::FlowId {
    let by = Actor::Operator(operator);
    let created = flows::create(database, by, tenant, name, FlowDirection::Inbound)
        .await
        .expect("flow");
    let id = created.summary.id.clone();
    let flow = Flow {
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
    };
    flows::save_draft(database, tenant, &id, 1, &flow)
        .await
        .expect("save");
    let seen = directory::load(database, tenant, now())
        .await
        .expect("directory");
    assert!(
        matches!(
            flows::publish(database, by, tenant, &id, 2, &seen)
                .await
                .expect("publish"),
            PublishOutcome::Published { .. }
        ),
        "the flow {name} was not published"
    );
    id
}

#[tokio::test]
async fn a_number_of_an_organisations_own_that_no_flow_claims_reaches_its_catch_all() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    // Every DNS-named host is accounted for, so a source can be ruled a stranger and the organisation
    // behind an address can be settled. Without this nothing here could be concluded at all.
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    let resolver = resolver_with(database, &hosts);
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24"],
    )
    .await;
    let carrier = arriving_from("sip:198.51.100.7:5060;transport=udp");
    let stranger = arriving_from("sip:203.0.113.9:5060;transport=udp");
    let unclaimed = "+15550199";

    // Before a catch-all exists the carrier gets its 404 and the stranger gets nothing. This pair is the
    // control: without it, the assertions below would read the same with the whole lookup taken out.
    unknown_to_a_peer(
        &resolver
            .resolve(unclaimed, Some("office.test"), carrier, None, None, now())
            .await
            .expect("resolve"),
    );
    unknown_to_a_stranger(
        &resolver
            .resolve(unclaimed, Some("office.test"), stranger, None, None, now())
            .await
            .expect("resolve"),
    );

    let named = publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let catch_all = publish_claiming(
        database,
        &operator,
        &tenant,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;

    // The carrier's call for an unclaimed number now reaches the catch-all instead of a 404.
    let resolution = resolver
        .resolve(unclaimed, Some("office.test"), carrier, None, None, now())
        .await
        .expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { tenant: resolved, flow_id: Some(id), caller: CallerOrigin::Elsewhere, .. }
                if id == &catch_all && resolved == &tenant
        ),
        "the carrier's unclaimed number did not reach the catch-all: {resolution:?}"
    );

    // AND THE ONE THAT MATTERS: a stranger is still owed nothing. A catch-all must not make the system
    // answer an enumeration sweep again — the drop turns on the source, and a stranger has no
    // organisation here for a catch-all to belong to.
    unknown_to_a_stranger(
        &resolver
            .resolve(unclaimed, Some("office.test"), stranger, None, None, now())
            .await
            .expect("resolve"),
    );
    // Not even when it writes the organisation's own SIP domain in the Request-URI, which is the sender's
    // to write and so decides nothing.
    unknown_to_a_stranger(
        &resolver
            .resolve(unclaimed, Some("office.test"), stranger, None, None, now())
            .await
            .expect("resolve"),
    );

    // A number the organisation does claim still reaches its own flow: the catch-all is last.
    let resolution = resolver
        .resolve("15550100", Some("office.test"), carrier, None, None, now())
        .await
        .expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { flow_id: Some(id), .. } if id == &named
        ),
        "the named number stopped reaching its own flow: {resolution:?}"
    );

    // And an extension is still an extension: the catch-all does not swallow the internal ring, because a
    // number no flow claims that is an extension of the organisation is resolved before it.
    let resolution = resolver
        .resolve("202", Some("office.test"), carrier, None, None, now())
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);

    test.finish().await.expect("cleanup");
}

/// What the lookup says it matched, for a call a carrier delivers.
fn routed_of(resolution: &Resolution) -> Option<&str> {
    match resolution {
        Resolution::Live { routed, .. } => routed.as_deref(),
        other => panic!("expected a live resolution, got {other:?}"),
    }
}

#[tokio::test]
async fn the_resolution_names_the_number_it_matched_and_none_when_it_matched_none() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24"],
    )
    .await;
    let carrier = arriving_from("sip:198.51.100.7:5060;transport=udp");
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;
    let resolve = |dialled: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(dialled, Some("office.test"), carrier, None, None, now())
                .await
                .expect("resolve")
        }
    };
    // A flow claims the number: it is routed by it, whichever spelling the carrier delivered.
    assert_eq!(routed_of(&resolve("+15550100").await), Some("+15550100"));
    assert_eq!(routed_of(&resolve("15550100").await), Some("+15550100"));
    // An owned number no flow claims (the organisation's block, which the test set-up holds) reaches the
    // catch-all and is the number it was routed by.
    assert_eq!(routed_of(&resolve("15550198").await), Some("+15550198"));
    // The control: a registration's username matches no number, so the same catch-all, reached the same
    // way, says none. Beside the two above this is the lookup's answer and not a default.
    assert_eq!(routed_of(&resolve("trunk-user").await), None);
    // And a number the organisation does not own, delivered to the catch-all by the trunk alone.
    assert_eq!(routed_of(&resolve("+15600199").await), None);
    // A call to an extension matched no number either.
    assert_eq!(routed_of(&resolve("202").await), None);

    test.finish().await.expect("cleanup");
}

/// A digest trunk of `tenant` known by `network`, registering as `username` (or `registration_user`), stored by
/// the organisation's own administrator (an operator may not store a password): what a call's Request-URI user is compared with. Its id.
async fn registering_trunk(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    username: &str,
    registration_user: Option<&str>,
    network: &str,
) -> siphon_pbx_core::TrunkId {
    trunks::create(
        database,
        by,
        SecretAuthority::Granted,
        tenant,
        Some(&MasterKey::new([7; 32])),
        &TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: registration_user.map(str::to_owned),
            name: format!("Trunk {username}"),
            direction: Direction::Both,
            host: format!("{username}.example.com"),
            port: None,
            transport: Transport::Udp,
            authentication: Authentication::Digest,
            carrier_identifies_us_by: Identification::PresentedNumber,
            diversion_headers: DiversionHeaders::Both,
            media: TrunkMedia::default(),
            username: Some(username.to_owned()),
            password: Some(Password::new("carrier secret for the office")),
            realm: None,
            registers: false,
            registration_interval_secs: None,
            source_networks: vec![network.to_owned()],
        },
    )
    .await
    .expect("trunk")
    .id
}

async fn assign_numbers(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    trunk: &siphon_pbx_core::TrunkId,
    from: &str,
    to: Option<&str>,
) {
    numbers::add(
        database,
        Actor::Operator(operator),
        tenant,
        &NumberEntry {
            from: from.to_owned(),
            to: to.map(str::to_owned),
            label: None,
            trunk: Some(trunk.clone()),
        },
    )
    .await
    .expect("the trunk's number");
}

#[tokio::test]
async fn a_registration_identity_stands_for_the_one_number_its_trunk_holds_and_for_nothing_else() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let administrator = SessionUser {
        user_id: UserId::new("00000000-0000-4000-8000-000000000201"),
        tenant_id: tenant.clone(),
        name: "Office Administrator".to_owned(),
        email: "admin@example.com".to_owned(),
        role: Role::Admin,
    };
    let by = Actor::User(&administrator);
    let catch_all = publish_claiming(
        database,
        &operator,
        &tenant,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;
    // One number, and a flow that claims it.
    let single = registering_trunk(database, by, &tenant, "trunk-a", None, "198.51.100.1/32").await;
    assign_numbers(database, &operator, &tenant, &single, "+15560101", None).await;
    let claiming = publish_claiming(
        database,
        &operator,
        &tenant,
        "Trunk A line",
        Inbound {
            numbers: vec!["+15560101".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    // The controls: two numbers, a block and none, each under its own username.
    let two = registering_trunk(database, by, &tenant, "trunk-b", None, "198.51.100.2/32").await;
    assign_numbers(database, &operator, &tenant, &two, "+15560102", None).await;
    assign_numbers(database, &operator, &tenant, &two, "+15560103", None).await;
    let block = registering_trunk(database, by, &tenant, "trunk-c", None, "198.51.100.3/32").await;
    assign_numbers(
        database,
        &operator,
        &tenant,
        &block,
        "+15560110",
        Some("+15560119"),
    )
    .await;
    registering_trunk(database, by, &tenant, "trunk-d", None, "198.51.100.4/32").await;
    // A registration number that is not the username, holding one number no flow claims.
    let numbered = registering_trunk(
        database,
        by,
        &tenant,
        "acct-e",
        Some("15560105"),
        "198.51.100.5/32",
    )
    .await;
    assign_numbers(database, &operator, &tenant, &numbered, "+15560106", None).await;

    let from = |network: &str| format!("sip:{network}:5060;transport=udp");
    let resolve = |user: &'static str, network: &'static str| {
        let resolver = &resolver;
        let binding = from(network);
        async move {
            resolver
                .resolve(
                    user,
                    Some("office.test"),
                    arriving_from(&binding),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    let flow_of = |resolution: &Resolution| match resolution {
        Resolution::Live {
            flow_id: Some(id), ..
        } => id.clone(),
        other => panic!("expected a live resolution, got {other:?}"),
    };

    // The username of a trunk with exactly one number: that number's flow runs, and it is the routed number.
    let resolution = resolve("trunk-a", "198.51.100.1").await;
    assert_eq!(flow_of(&resolution), claiming);
    assert_eq!(routed_of(&resolution), Some("+15560101"));
    // The same, when the number is dialled as it is: the control that the number itself still routes.
    let direct = resolve("+15560101", "198.51.100.1").await;
    assert_eq!(flow_of(&direct), claiming);
    assert_eq!(routed_of(&direct), Some("+15560101"));
    // A different user on the single-number trunk: the catch-all, no routed number.
    let other = resolve("someone-else", "198.51.100.1").await;
    assert_eq!(flow_of(&other), catch_all);
    assert_eq!(routed_of(&other), None);
    // The same username on a trunk with two numbers, with a block, and with none: the catch-all as before.
    for (user, network) in [
        ("trunk-b", "198.51.100.2"),
        ("trunk-c", "198.51.100.3"),
        ("trunk-d", "198.51.100.4"),
    ] {
        let resolution = resolve(user, network).await;
        assert_eq!(flow_of(&resolution), catch_all, "{user}");
        assert_eq!(routed_of(&resolution), None, "{user}");
    }
    // A trunk's identity is read at its own address only: trunk-a's username from trunk-b's address.
    let elsewhere = resolve("trunk-a", "198.51.100.2").await;
    assert_eq!(flow_of(&elsewhere), catch_all);
    assert_eq!(routed_of(&elsewhere), None);
    // The registration number is the identity when there is one, so the username no longer is.
    let by_username = resolve("acct-e", "198.51.100.5").await;
    assert_eq!(flow_of(&by_username), catch_all);
    assert_eq!(routed_of(&by_username), None);
    // Its one number is owned and no flow claims it: the catch-all, and the number it was routed by.
    let by_number = resolve("15560105", "198.51.100.5").await;
    assert_eq!(flow_of(&by_number), catch_all);
    assert_eq!(routed_of(&by_number), Some("+15560106"));

    test.finish().await.expect("cleanup");
}

async fn own_number(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    number: &str,
) {
    numbers::add(
        database,
        Actor::Operator(operator),
        tenant,
        &NumberEntry {
            from: number.to_owned(),
            to: None,
            label: None,
            trunk: None,
        },
    )
    .await
    .expect("the organisation's number");
}

#[tokio::test]
async fn an_unresolved_name_elsewhere_leaves_the_catch_all_to_the_organisations_own_numbers_only() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    // One DNS-named trunk host of another organisation did not resolve.
    hosts.install(trunk_hosts::Resolved::new(now(), [], 1));
    let resolver = resolver_with(database, &hosts);
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("second organisation");
    carrier_on(database, &operator, &tenant, "Ours", "198.51.100.7", &[]).await;
    carrier_on(
        database,
        &operator,
        &other,
        "Theirs",
        "sip.unresolvable.invalid",
        &[],
    )
    .await;
    // The organisation set up here owns the block 1555 0000 to 1555 9999 (the `set_up` helper), so
    // 15550321 is its own without adding anything.
    own_number(database, &operator, &other, "+15570322").await;
    let catch_all = publish_claiming(
        database,
        &operator,
        &tenant,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;
    let carrier = arriving_from("sip:198.51.100.7:5060;transport=udp");

    // The organisation's own number reaches its catch-all, in either spelling.
    for dialled in ["+15550321", "15550321"] {
        let resolution = resolver
            .resolve(dialled, Some("office.test"), carrier, None, None, now())
            .await
            .expect("resolve");
        assert!(
            matches!(
                &resolution,
                Resolution::Live { tenant: resolved, flow_id: Some(id), .. }
                    if id == &catch_all && resolved == &tenant
            ),
            "{dialled} did not reach the catch-all while a name elsewhere is unresolved: {resolution:?}"
        );
    }
    // The negative, with the positive above as its control: another organisation's number, and a number
    // nobody owns, are not given to this catch-all, and are answered rather than dropped.
    for dialled in ["+15570322", "+15580199"] {
        unknown_to_a_peer(
            &resolver
                .resolve(dialled, Some("office.test"), carrier, None, None, now())
                .await
                .expect("resolve"),
        );
    }

    // Once every name resolves, the same address takes any unclaimed number, as it always did.
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    for dialled in ["+15550321", "+15570322", "+15580199"] {
        let resolution = resolver
            .resolve(dialled, Some("office.test"), carrier, None, None, now())
            .await
            .expect("resolve");
        assert!(
            matches!(
                &resolution,
                Resolution::Live { flow_id: Some(id), .. } if id == &catch_all
            ),
            "{dialled} stopped reaching the catch-all once every name resolved: {resolution:?}"
        );
    }

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_unresolved_name_elsewhere_still_does_not_ring_a_desk_phone_from_the_organisations_trunk()
 {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    let resolver = resolver_with(database, &hosts);
    carrier_on(database, &operator, &tenant, "Ours", "198.51.100.7", &[]).await;
    let carrier = arriving_from("sip:198.51.100.7:5060;transport=udp");

    // Positive control: every name resolved, the organisation's own trunk rings extension 202.
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    let resolution = resolver
        .resolve("202", Some("office.test"), carrier, None, None, now())
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);
    // An unresolved name elsewhere: the owner is not certain, so the desk phone stays quiet.
    hosts.install(trunk_hosts::Resolved::new(now(), [], 1));
    unknown_to_a_peer(
        &resolver
            .resolve("202", Some("office.test"), carrier, None, None, now())
            .await
            .expect("resolve"),
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_carrier_two_organisations_share_reaches_the_catch_all_of_the_dialled_numbers_owner() {
    // Two organisations buying from one carrier: the source address says a configured peer is calling and
    // says nothing about whose call it is. The dialled number does: numbers are unique system-wide, so the
    // call goes to the catch-all of the organisation that owns it, and only when that organisation has a
    // trunk at the source. Anything else is owed its 404.
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    let resolver = resolver_with(database, &hosts);
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("second organisation");

    // Named by the carrier's own address, which is the shape two organisations can share.
    carrier_on(database, &operator, &tenant, "Ours", "198.51.100.7", &[]).await;
    let carrier = arriving_from("sip:198.51.100.7:5060;transport=udp");
    let ours = publish_claiming(
        database,
        &operator,
        &tenant,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;

    // While the address is one organisation's alone, the catch-all takes the call. That is the positive
    // control for the cases below: it is the second trunk that makes the number decide.
    let resolution = resolver
        .resolve("+15550199", Some("office.test"), carrier, None, None, now())
        .await
        .expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { flow_id: Some(id), .. } if id == &ours
        ),
        "one organisation's own carrier did not reach its catch-all: {resolution:?}"
    );

    // The other organisation names the same carrier address for its own trunk, which nothing refuses:
    // two customers of one carrier is ordinary. Now the address names two organisations.
    carrier_on(database, &operator, &other, "Theirs", "198.51.100.7", &[]).await;
    // And it has a catch-all of its own. Both organisations having one is what makes this test say what
    // its name says: with only one of them holding a catch-all, a resolver that simply picked an
    // organisation would pass whenever it happened to pick the other, and which one that is comes down to
    // the order two generated ids sort in.
    let theirs = publish_claiming(
        database,
        &operator,
        &other,
        "Their everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;
    own_number(database, &operator, &other, "+15570322").await;
    // A third organisation owns a number too, and has no trunk at this address.
    let third = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Third Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("third organisation");
    own_number(database, &operator, &third, "+15590333").await;
    publish_claiming(
        database,
        &operator,
        &third,
        "Third everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;

    // Settled, and with a name elsewhere unresolved: the address is known by literal either way, so the
    // answer is the same.
    for unresolved in [0, 1] {
        hosts.install(trunk_hosts::Resolved::new(now(), [], unresolved));
        for (dialled, owner, flow) in [
            ("+15550199", &tenant, &ours),
            ("+15570322", &other, &theirs),
        ] {
            let resolution = resolver
                .resolve(dialled, Some("office.test"), carrier, None, None, now())
                .await
                .expect("resolve");
            assert!(
                matches!(
                    &resolution,
                    Resolution::Live { tenant: resolved, flow_id: Some(id), .. }
                        if id == flow && resolved == owner
                ),
                "unresolved={unresolved}: {dialled} did not reach its owner's catch-all: {resolution:?}"
            );
        }
        // The refusals, with the two above as their controls: a number owned by an organisation with no
        // trunk here, and a number nobody owns, reach no catch-all.
        for dialled in ["+15590333", "+15580199"] {
            unknown_to_a_peer(
                &resolver
                    .resolve(dialled, Some("office.test"), carrier, None, None, now())
                    .await
                    .expect("resolve"),
            );
        }
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_carrier_two_organisations_share_never_rings_a_desk_phone() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    let resolver = resolver_with(database, &hosts);
    carrier_on(database, &operator, &tenant, "Ours", "198.51.100.7", &[]).await;
    let carrier = arriving_from("sip:198.51.100.7:5060;transport=udp");
    // Positive control: the address alone, extension 202 rings.
    let resolution = resolver
        .resolve("202", Some("office.test"), carrier, None, None, now())
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);

    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("second organisation");
    carrier_on(database, &operator, &other, "Theirs", "198.51.100.7", &[]).await;
    unknown_to_a_peer(
        &resolver
            .resolve("202", Some("office.test"), carrier, None, None, now())
            .await
            .expect("resolve"),
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_number_nothing_claims_is_owed_a_response_only_where_the_source_is_known() {
    // The three cases the drop rule turns on, against the real registrar and the real trunk tables.
    // None of them is a routable call: the number is claimed by nothing in every one, and all that
    // differs is who placed it.
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    // Every trunk host that is a name has been resolved, which is what lets any source be ruled a
    // stranger at all. The named carrier below is at 192.0.2.60.
    let hosts = Arc::new(TrunkHosts::default());
    let resolver = resolver_with(database, &hosts);
    let key = MasterKey::new([7; 32]);

    // A carrier configured by a declared source network, and another configured by an address for its
    // host: two of the three ways a trunk is recognised. The third — a host that is a name, resolved out
    // of the call path — has its own test below.
    let by_network = trunks::create(
        database,
        Actor::Operator(&operator),
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: None,
            name: "Carrier by network".to_owned(),
            direction: Direction::Both,
            host: "carrier.example.com".to_owned(),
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
            source_networks: vec!["198.51.100.0/25".to_owned()],
        },
    )
    .await
    .expect("trunk by network");
    hosts.install(trunk_hosts::Resolved::new(
        now(),
        [(
            "192.0.2.60".parse().expect("address"),
            tenant.clone(),
            by_network.id.clone(),
        )],
        0,
    ));
    trunks::create(
        database,
        Actor::Operator(&operator),
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: None,
            name: "Carrier by address".to_owned(),
            direction: Direction::Both,
            host: "192.0.2.50".to_owned(),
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
            source_networks: Vec::new(),
        },
    )
    .await
    .expect("trunk by address");

    // 203's phone is registered, so the connection it calls on is one of ours.
    let phone = "sip:203.0.113.20:47811;transport=tls";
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
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:203@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:203@203.0.113.20:47811;transport=tls".to_owned(),
                source: Some(phone.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");

    // A number no flow claims, which is what every one of these is.
    let swept = "+15550199";

    // A configured trunk delivering a number we do not host is owed its 404: silence makes a carrier
    // retry and then mark us down. The trunk declared by network, the one named by address, and the
    // address the named one was resolved to.
    for carrier in [
        "sip:198.51.100.7:5060;transport=udp",
        "sip:192.0.2.50:5060;transport=udp",
        "sip:192.0.2.60:5060;transport=udp",
    ] {
        unknown_to_a_peer(
            &resolver
                .resolve(
                    swept,
                    Some("office.test"),
                    arriving_from(carrier),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve"),
        );
    }

    // One of our own phones dialling a wrong number is owed a final response too: its user hears
    // nothing at all otherwise. This organisation has no outbound flow, so the number reaches nothing.
    unknown_to_a_peer(
        &resolver
            .resolve(
                swept,
                Some("office.test"),
                arriving_from(phone),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    // And a stranger is owed nothing. Note the shape: the same bare-address Request-URI a real carrier
    // sends, so what decides this is the source and nothing else.
    for stranger in [
        "sip:203.0.113.9:5060;transport=udp",
        // One address outside the declared network, to prove the network is read as a network.
        "sip:198.51.100.200:5060;transport=udp",
    ] {
        unknown_to_a_stranger(
            &resolver
                .resolve(
                    swept,
                    Some("192.0.2.10"),
                    arriving_from(stranger),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve"),
        );
        // And a call from the same stranger to a real organisation's own SIP domain is still owed
        // nothing: a domain in the Request-URI is the sender's to write, so it decides nothing.
        unknown_to_a_stranger(
            &resolver
                .resolve(
                    swept,
                    Some("office.test"),
                    arriving_from(stranger),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve"),
        );
    }

    // The same question asked directly, for a call that dials no number and so never reaches `resolve`.
    for (source, expected) in [
        (arriving_from(phone), Peer::Known),
        (
            arriving_from("sip:198.51.100.7:5060;transport=udp"),
            Peer::Known,
        ),
        (
            arriving_from("sip:192.0.2.60:5060;transport=udp"),
            Peer::Known,
        ),
        (
            arriving_from("sip:203.0.113.9:5060;transport=udp"),
            Peer::Stranger,
        ),
        // Nothing to tell it by, so it is answered rather than silenced.
        (CallSource::default(), Peer::Known),
    ] {
        assert_eq!(
            resolver.peer(source, now()).await.expect("peer"),
            expected,
            "{source:?}"
        );
    }

    // A lapsed binding is not a relationship: the phone that stops registering stops being owed one.
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:203@office.test:5061".to_owned(),
            bindings: vec![],
        },
    )
    .await
    .expect("deregister");
    unknown_to_a_stranger(
        &resolver
            .resolve(
                swept,
                Some("office.test"),
                arriving_from(phone),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_carrier_known_only_by_a_name_is_owed_a_response_until_its_addresses_are_known() {
    // The trunk shape nothing else in the system names: a host that is a DNS name, with no source
    // network declared. Until that name's addresses are known, no source can be ruled a stranger, so
    // every call nothing can route is refused rather than dropped — and once they are known, the
    // carrier is recognised and a genuine stranger is dropped again. The pair is the point: on its own,
    // "it is not dropped" would read the same with the whole lookup taken out.
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let hosts = Arc::new(TrunkHosts::default());
    let resolver = resolver_with(database, &hosts);
    let key = MasterKey::new([7; 32]);

    let carrier = trunks::create(
        database,
        Actor::Operator(&operator),
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: None,
            name: "Carrier by name".to_owned(),
            direction: Direction::Both,
            host: "carrier.example.test".to_owned(),
            port: None,
            transport: Transport::Udp,
            authentication: Authentication::Digest,
            carrier_identifies_us_by: Identification::PresentedNumber,
            diversion_headers: DiversionHeaders::Both,
            media: TrunkMedia::default(),
            username: Some("office-pbx".to_owned()),
            password: Some(Password::new("carrier secret for the office")),
            realm: None,
            registers: true,
            registration_interval_secs: None,
            // The gap this closes: nothing here names an address at all.
            source_networks: Vec::new(),
        },
    )
    .await
    .expect("trunk by name");

    let swept = "+15550199";
    // Where that carrier's calls will turn out to come from, and a source nothing will ever recognise.
    let from_the_carrier = "sip:192.0.2.60:5060;transport=udp";
    let from_a_stranger = "sip:203.0.113.9:5060;transport=udp";

    // Nothing has been resolved yet — the window right after a restart. Both are owed a response,
    // including the one that is about to be settled as a stranger.
    for source in [from_the_carrier, from_a_stranger] {
        unknown_to_a_peer(
            &resolver
                .resolve(
                    swept,
                    Some("office.test"),
                    arriving_from(source),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve"),
        );
        assert_eq!(
            resolver
                .peer(arriving_from(source), now())
                .await
                .expect("peer"),
            Peer::Known,
            "a call from {source} was not owed a response while the trunk hosts were unresolved"
        );
    }

    // The sweep resolves the name. Now the carrier is recognised — and the stranger is dropped, which is
    // the positive control for every fail-open assertion here.
    hosts.install(trunk_hosts::Resolved::new(
        now(),
        [(
            "192.0.2.60".parse().expect("address"),
            tenant.clone(),
            carrier.id.clone(),
        )],
        0,
    ));
    unknown_to_a_peer(
        &resolver
            .resolve(
                swept,
                Some("office.test"),
                arriving_from(from_the_carrier),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    unknown_to_a_stranger(
        &resolver
            .resolve(
                swept,
                Some("office.test"),
                arriving_from(from_a_stranger),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    assert_eq!(
        resolver
            .peer(arriving_from(from_the_carrier), now())
            .await
            .expect("peer"),
        Peer::Known
    );
    assert_eq!(
        resolver
            .peer(arriving_from(from_a_stranger), now())
            .await
            .expect("peer"),
        Peer::Stranger
    );

    // A sweep that could not resolve every host puts it back: one name we cannot resolve could be at
    // any address, so nobody is ruled out.
    hosts.install(trunk_hosts::Resolved::new(now(), [], 1));
    unknown_to_a_peer(
        &resolver
            .resolve(
                swept,
                Some("office.test"),
                arriving_from(from_a_stranger),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );

    // So does an answer that has gone stale: what expires is the claim that every name is known, which
    // is the claim a drop rests on.
    hosts.install(trunk_hosts::Resolved::new(
        now() - trunk_hosts::STALE_AFTER - jiff::SignedDuration::from_secs(1),
        [(
            "192.0.2.60".parse().expect("address"),
            tenant.clone(),
            carrier.id.clone(),
        )],
        0,
    ));
    unknown_to_a_peer(
        &resolver
            .resolve(
                swept,
                Some("office.test"),
                arriving_from(from_a_stranger),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    // And the carrier stays recognised however old the answer is: reading it that way can only make a
    // call more likely to be answered.
    assert_eq!(
        resolver
            .peer(arriving_from(from_the_carrier), now())
            .await
            .expect("peer"),
        Peer::Known
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn trunks_sharing_one_carrier_host_each_route_with_their_own_account_and_an_address_trunk_with_none()
 {
    // The leg of a trunk answers the carrier's challenge with that trunk's own account: two trunks at one
    // carrier host and port, each with its own username, password and realm, must not be answered with each
    // other's. The password is sealed to its row, so opening it here is also the proof the route reads the
    // right row's account.
    let (test, tenant, _operator) = set_up().await;
    let database = &test.database;
    let key = MasterKey::new([7; 32]);
    let with_key = resolver_for(database).with_master_key(Some(Arc::new(MasterKey::new([7; 32]))));
    let without_key = resolver_for(database);
    let administrator = SessionUser {
        user_id: UserId::new("00000000-0000-4000-8000-000000000201"),
        tenant_id: tenant.clone(),
        name: "Office Administrator".to_owned(),
        email: "admin@example.com".to_owned(),
        role: Role::Admin,
    };
    let settings = |name: &str, username: Option<&str>, realm: Option<&str>, networks: &[&str]| {
        TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: None,
            name: name.to_owned(),
            direction: Direction::Outbound,
            host: "carrier.example.com".to_owned(),
            port: None,
            transport: Transport::Udp,
            authentication: if username.is_some() {
                Authentication::Digest
            } else {
                Authentication::Ip
            },
            carrier_identifies_us_by: if username.is_some() {
                Identification::TrunkAccount
            } else {
                Identification::PresentedNumber
            },
            diversion_headers: DiversionHeaders::Both,
            media: TrunkMedia::default(),
            username: username.map(str::to_owned),
            password: username.map(|name| Password::new(format!("{name}-secret"))),
            realm: realm.map(str::to_owned),
            registers: false,
            registration_interval_secs: None,
            source_networks: networks
                .iter()
                .map(|network| (*network).to_owned())
                .collect(),
        }
    };
    let create = async |settings: TrunkSettings| {
        trunks::create(
            database,
            Actor::User(&administrator),
            SecretAuthority::Granted,
            &tenant,
            Some(&key),
            &settings,
        )
        .await
        .expect("trunk")
    };
    let first = create(settings("First", Some("first-account"), None, &[])).await;
    let second = create(settings(
        "Second",
        Some("second-account"),
        Some("carrier.example.com"),
        &[],
    ))
    .await;
    let by_address = create(settings("By address", None, None, &["198.51.100.0/25"])).await;
    let route_of = async |resolver: &siphon_pbx_control::resolve::DatabaseResolver,
                          id: &siphon_pbx_core::TrunkId| {
        resolver
            .trunk_route(&tenant, id.as_str(), now())
            .await
            .map(|route| route.expect("a trunk that exists"))
    };

    let first_route = route_of(&with_key, &first.id).await.expect("route");
    let second_route = route_of(&with_key, &second.id).await.expect("route");
    assert_eq!(
        first_route.next_hop, second_route.next_hop,
        "one carrier host"
    );
    let first_account = first_route.credentials.expect("a digest trunk's account");
    assert_eq!(first_account.username, "first-account");
    assert_eq!(first_account.password, "first-account-secret");
    assert_eq!(
        first_account.realm, None,
        "a realm only where the trunk stores one"
    );
    let second_account = second_route.credentials.expect("a digest trunk's account");
    assert_eq!(second_account.username, "second-account");
    assert_eq!(second_account.password, "second-account-secret");
    assert_eq!(second_account.realm.as_deref(), Some("carrier.example.com"));

    // An address trunk answers no challenge, and needs no key to say so.
    assert_eq!(
        route_of(&with_key, &by_address.id)
            .await
            .expect("route")
            .credentials,
        None
    );
    assert_eq!(
        route_of(&without_key, &by_address.id)
            .await
            .expect("an address trunk opens nothing")
            .credentials,
        None
    );
    // A digest trunk's password cannot be opened with no key, and the route is an error rather than a leg
    // without its account.
    assert!(
        route_of(&without_key, &first.id).await.is_err(),
        "a digest trunk with no master key is not routable"
    );
    // The same trunk under a key that did not seal it is unreadable as well, not another account.
    let wrong_key = resolver_for(database).with_master_key(Some(Arc::new(MasterKey::new([9; 32]))));
    assert!(route_of(&wrong_key, &first.id).await.is_err());

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_trunks_route_carries_what_its_carrier_recognises_the_call_by() {
    // The last link of the outbound identity: what an administrator stored on the trunk is what the
    // route a call out is built from carries. The builder's two modes are covered by the actor's own
    // tests; this proves the setting reaches it from storage rather than being defaulted on the way.
    let (test, tenant, _operator) = set_up().await;
    let database = &test.database;
    let key = MasterKey::new([7; 32]);
    // A digest trunk's password is opened under the key for the leg that goes to it.
    let resolver = resolver_for(database).with_master_key(Some(Arc::new(MasterKey::new([7; 32]))));
    // The organisation's own administrator stores it: a trunk holding a password is closed to an operator
    // acting as the organisation, since it decides where the password is sent.
    let administrator = SessionUser {
        user_id: UserId::new("00000000-0000-4000-8000-000000000201"),
        tenant_id: tenant.clone(),
        name: "Office Administrator".to_owned(),
        email: "admin@example.com".to_owned(),
        role: Role::Admin,
    };
    let by = Actor::User(&administrator);
    let settings = |carrier_identifies_us_by| TrunkSettings {
        max_concurrent_calls: None,
        max_calls_per_second: None,
        preferred_node: None,
        outbound_via_owner: Some(false),
        carries_extensions: false,
        proxy: None,
        registration_user: None,
        name: "Registrar".to_owned(),
        direction: Direction::Outbound,
        host: "registrar.example.com".to_owned(),
        port: None,
        transport: Transport::Udp,
        authentication: Authentication::Digest,
        carrier_identifies_us_by,
        diversion_headers: DiversionHeaders::Both,
        media: TrunkMedia::default(),
        username: Some("office-pbx".to_owned()),
        password: Some(Password::new("carrier secret for the office")),
        realm: None,
        registers: false,
        registration_interval_secs: None,
        source_networks: Vec::new(),
    };
    let trunk = trunks::create(
        database,
        by,
        SecretAuthority::Granted,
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
            by,
            SecretAuthority::Granted,
            &tenant,
            Some(&key),
            &trunk.id,
            &settings(expected),
        )
        .await
        .expect("update");
        let route = resolver
            .trunk_route(&tenant, trunk.id.as_str(), jiff::Timestamp::now())
            .await
            .expect("look the trunk up")
            .expect("a trunk that exists");
        assert_eq!(route.carrier_identifies_us_by, expected);
        assert_eq!(route.identity.as_deref(), Some("office-pbx"));
        assert_eq!(
            route.next_hop, "sip:registrar.example.com;transport=udp",
            "a trunk with no port is dialled without one, so SRV applies"
        );
    }

    // A trunk that registers under a number of its own is known to the carrier by that number, not by
    // the username that only signs its digest: a From of the username matches no line and is refused.
    trunks::update(
        database,
        by,
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &trunk.id,
        &TrunkSettings {
            registration_user: Some("15550123".to_owned()),
            ..settings(Identification::TrunkAccount)
        },
    )
    .await
    .expect("update");
    let route = resolver
        .trunk_route(&tenant, trunk.id.as_str(), jiff::Timestamp::now())
        .await
        .expect("look the trunk up")
        .expect("a trunk that exists");
    assert_eq!(route.identity.as_deref(), Some("15550123"));

    // The positive control: the same trunk with a port written down keeps it in the next hop.
    trunks::update(
        database,
        by,
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &trunk.id,
        &TrunkSettings {
            port: Some(5080),
            ..settings(Identification::TrunkAccount)
        },
    )
    .await
    .expect("update");
    let route = resolver
        .trunk_route(&tenant, trunk.id.as_str(), jiff::Timestamp::now())
        .await
        .expect("look the trunk up")
        .expect("a trunk that exists");
    assert_eq!(
        route.next_hop,
        "sip:registrar.example.com:5080;transport=udp"
    );
    assert_eq!(route.proxy_hop, None, "no proxy, no separate hop");

    // With an outbound proxy the trunk's domain stays the address the call names, and the INVITE goes to
    // the proxy, its port written out because siphon-sip resolves it by A/AAAA only.
    trunks::update(
        database,
        by,
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &trunk.id,
        &TrunkSettings {
            proxy: Some("sip:sbc.example.com".to_owned()),
            ..settings(Identification::TrunkAccount)
        },
    )
    .await
    .expect("update");
    let route = resolver
        .trunk_route(&tenant, trunk.id.as_str(), jiff::Timestamp::now())
        .await
        .expect("look the trunk up")
        .expect("a trunk that exists");
    assert_eq!(
        route.next_hop, "sip:registrar.example.com;transport=udp",
        "the domain is still the trunk's"
    );
    assert_eq!(
        route.proxy_hop.as_deref(),
        Some("sip:sbc.example.com:5060;transport=udp")
    );

    test.finish().await.expect("cleanup");
}

/// A WAV file of `milliseconds` of 16-bit PCM silence at 8 kHz mono, built from the RIFF layout, with
/// `mark` in its first sample so two prompts of the same length hash differently.
fn wav(milliseconds: u32, mark: i16) -> Vec<u8> {
    let data_len = milliseconds * 8000 / 1000 * 2;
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
    bytes.extend(mark.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0, data_len as usize - 2));
    bytes
}

/// A directory of its own for one test, removed with everything in it afterwards.
struct PromptDirectory(std::path::PathBuf);

impl PromptDirectory {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "siphon-pbx-prompt-store-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create the prompt directory");
        Self(path)
    }

    /// What is in it, sorted, so an assertion reads as the whole contents rather than as a search.
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.0)
            .expect("list the prompt directory")
            .map(|entry| {
                entry
                    .expect("directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }

    fn path_of(&self, name: &str) -> String {
        self.0.join(name).to_string_lossy().into_owned()
    }
}

impl Drop for PromptDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A prompt of any size reaches the engine as a file on the shared volume, named by the digest of its
/// audio, written once and afterwards only named.
///
/// The size is the point. This audio is larger than an inline blob can carry: siphon-sip re-encodes a
/// blob for the engine's control connection as a JSON array of decimal numbers against a 1 MiB frame
/// ceiling, which puts the largest prompt that fits at roughly 318 KB of WAV (siphon-rtp R4). That is
/// exactly the prompt that ended a live IVR menu as a flow error, and here it is an ordinary prompt.
#[tokio::test]
async fn a_prompt_too_large_to_carry_inline_is_written_once_and_played_by_path() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let directory = PromptDirectory::new("large");
    // 30 seconds of 8 kHz mono: 480 KB of audio, half again over the inline ceiling.
    let audio = wav(30_000, 1);
    assert!(audio.len() > 400 * 1024, "{} bytes", audio.len());
    let prompt = prompts::create(
        database,
        Actor::Operator(&user),
        &tenant,
        "Long greeting",
        &audio,
    )
    .await
    .expect("create the prompt");
    let digest = prompts::digest(database, &tenant, &prompt.id)
        .await
        .expect("the prompt's digest");

    let store = DatabasePrompts::new(database.clone(), directory.0.clone());
    let path = store
        .file(&tenant, &prompt.id)
        .await
        .expect("put the prompt where the engine reads it");
    assert_eq!(path, directory.path_of(&format!("{digest}.wav")));
    assert_eq!(directory.files(), vec![format!("{digest}.wav")]);
    // What is on the volume is the stored audio, so the engine plays what was uploaded.
    let stored = prompts::audio(database, &tenant, &prompt.id)
        .await
        .expect("the stored audio");
    assert_eq!(
        std::fs::read(&path).expect("read the written prompt"),
        stored.wav
    );

    // Asked again it is the same path and the same file, untouched: that is what makes a second play
    // one small row and no audio at all.
    let before = std::fs::metadata(&path).expect("metadata").modified().ok();
    assert_eq!(
        store
            .file(&tenant, &prompt.id)
            .await
            .expect("ask for it again"),
        path
    );
    assert_eq!(
        std::fs::metadata(&path).expect("metadata").modified().ok(),
        before
    );

    // The beep a mailbox plays goes through the same verb, so it is in the store too, under a name no
    // digest can take.
    assert_eq!(
        store.beep().await.expect("the beep"),
        directory.path_of("beep.wav")
    );

    test.finish().await.expect("cleanup");
}

/// Replacing a prompt's audio writes the new audio beside the old rather than over it, so a call
/// playing the old file is unharmed; the sweep is what takes the superseded file away.
#[tokio::test]
async fn replaced_audio_gets_its_own_file_and_the_sweep_removes_what_nothing_refers_to() {
    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let directory = PromptDirectory::new("sweep");
    let prompt = prompts::create(
        database,
        Actor::Operator(&user),
        &tenant,
        "Greeting",
        &wav(500, 1),
    )
    .await
    .expect("create the prompt");
    let store = DatabasePrompts::new(database.clone(), directory.0.clone());
    let first = store.file(&tenant, &prompt.id).await.expect("first play");
    store.beep().await.expect("the beep");
    assert_eq!(directory.files().len(), 2, "{:?}", directory.files());

    prompts::replace_audio(
        database,
        Actor::Operator(&user),
        &tenant,
        &prompt.id,
        &wav(500, 2),
    )
    .await
    .expect("replace the audio");
    let replaced = store.file(&tenant, &prompt.id).await.expect("second play");
    assert_ne!(replaced, first);
    // Three files: the superseded audio, the new audio and the beep. The old file is still there, so a
    // call that is playing it keeps playing it.
    assert_eq!(directory.files().len(), 3, "{:?}", directory.files());

    let current = prompts::digest(database, &tenant, &prompt.id)
        .await
        .expect("the new digest");
    assert_eq!(replaced, directory.path_of(&format!("{current}.wav")));

    let removed = siphon_pbx_control::prompts::sweep(database, &directory.0)
        .await
        .expect("sweep");
    assert_eq!(removed, 1);
    let mut expected = vec![format!("{current}.wav"), "beep.wav".to_owned()];
    expected.sort();
    assert_eq!(directory.files(), expected);

    // With the prompt deleted, so is its audio; the beep, which no prompt owns, stays.
    prompts::delete(database, Actor::Operator(&user), &tenant, &prompt.id)
        .await
        .expect("delete the prompt");
    let removed = siphon_pbx_control::prompts::sweep(database, &directory.0)
        .await
        .expect("sweep again");
    assert_eq!(removed, 1);
    assert_eq!(directory.files(), vec!["beep.wav".to_owned()]);

    test.finish().await.expect("cleanup");
}

/// A prompt spoken from text reaches the media engine exactly as a recorded one does: one file on the
/// shared volume, named by the digest of its audio, holding the bytes the provider produced.
///
/// This is the whole claim that "a generated prompt is an ordinary prompt". The store is content
/// addressed and knows nothing of where audio came from, so once the prompt row exists there is no
/// second path and nothing to keep working: playing it needs no provider and no network, which is what
/// lets a PBX with generated prompts run air-gapped.
#[tokio::test]
async fn a_prompt_spoken_from_text_reaches_the_engine_as_an_ordinary_prompt_file() {
    use siphon_pbx_core::ai::providers::{
        self as providers, ApiKey, Hosting, ProviderKind, ProviderSettings, VoiceSettings,
    };
    use siphon_pbx_core::ai::speech;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (test, tenant, user) = set_up().await;
    let database = &test.database;
    let directory = PromptDirectory::new("generated");
    let key = MasterKey::new([0x3c; 32]);
    // Larger than an inline blob can carry, so the file path is the only way it could reach the engine.
    let audio = wav(30_000, 1);
    assert!(audio.len() > 400 * 1024, "{} bytes", audio.len());

    // A stub speech endpoint on loopback: nothing in this suite reaches a real provider.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub endpoint");
    let base_url = format!(
        "http://{}",
        listener.local_addr().expect("the stub's address")
    );
    let answered = audio.clone();
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut buffer = [0u8; 8192];
        let mut seen = Vec::new();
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
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            answered.len()
        );
        let _ = stream.write_all(head.as_bytes()).await;
        let _ = stream.write_all(&answered).await;
        let _ = stream.flush().await;
    });

    let provider = providers::create(
        database,
        Actor::Operator(&user),
        &tenant,
        Some(&key),
        &ProviderSettings {
            name: "Our own box".to_owned(),
            kind: ProviderKind::OpenAiCompatible,
            hosting: Hosting::Local,
            base_url: base_url.clone(),
            api_key: Some(ApiKey::new("sk-the-key")),
        },
    )
    .await
    .expect("the provider");
    let voice = providers::create_voice(
        database,
        Actor::Operator(&user),
        &tenant,
        &VoiceSettings {
            name: "Receptionist".to_owned(),
            provider_id: provider.id.clone(),
            model: "a-speech-model".to_owned(),
            voice: Some("a-voice".to_owned()),
        },
    )
    .await
    .expect("a voice");

    let spoken = speech::generate(
        database,
        Some(&key),
        &tenant,
        &voice.id,
        "Thank you for calling. Nobody is available to take your call.",
    )
    .await
    .expect("speak the text");
    let prompt = prompts::create_generated(
        database,
        Actor::Operator(&user),
        &tenant,
        "Spoken greeting",
        &spoken,
    )
    .await
    .expect("store the prompt");

    // From here on nothing knows it was generated: the same store, the same digest naming, the same path.
    let digest = prompts::digest(database, &tenant, &prompt.id)
        .await
        .expect("the prompt's digest");
    let store = DatabasePrompts::new(database.clone(), directory.0.clone());
    let path = store
        .file(&tenant, &prompt.id)
        .await
        .expect("put the prompt where the engine reads it");
    assert_eq!(path, directory.path_of(&format!("{digest}.wav")));
    assert_eq!(directory.files(), vec![format!("{digest}.wav")]);
    // What is on the volume is what the provider produced, whole.
    assert_eq!(
        std::fs::read(&path).expect("read the written prompt"),
        audio
    );

    // Asked again it is the same file, untouched, and the endpoint is never reached a second time: the
    // stub only ever answers once, and a play that needed it would hang rather than succeed.
    let before = std::fs::metadata(&path).expect("metadata").modified().ok();
    assert_eq!(
        store
            .file(&tenant, &prompt.id)
            .await
            .expect("ask for it again"),
        path
    );
    assert_eq!(
        std::fs::metadata(&path).expect("metadata").modified().ok(),
        before
    );

    // And the sweep keeps it, because a prompt still hashes to it: deleting the provider and the voice
    // changes nothing about the audio already in the library.
    providers::delete(database, Actor::Operator(&user), &tenant, &provider.id)
        .await
        .expect("delete the provider");
    let removed = siphon_pbx_control::prompts::sweep(database, &directory.0)
        .await
        .expect("sweep");
    assert_eq!(removed, 0);
    assert_eq!(directory.files(), vec![format!("{digest}.wav")]);
    assert_eq!(
        store
            .file(&tenant, &prompt.id)
            .await
            .expect("it still plays with no provider at all"),
        path
    );

    test.finish().await.expect("cleanup");
}

/// Where a Transcribe step points the media engine, for each kind of transcriber.
///
/// **This exercises the adapter, not core.** `transcribers::reach` says *which* kind, and this is the only
/// code that turns that into an address — so deleting the hosted arm, or pointing it at the transcriber's
/// own (absent) endpoint, is a change no core test and no actor test can see. Both directions are asserted
/// in one test, with the endpoint kind as the control: without it, a build whose `start` always answered
/// the runtime's address would pass the hosted half.
#[tokio::test]
async fn a_transcribe_step_dials_the_runtime_for_a_hosted_transcriber_and_the_address_for_theirs() {
    use siphon_pbx_control::transcription::{DatabaseTranscription, Transcription};
    use siphon_pbx_core::ai::providers::{
        self, ApiKey, Capability, Hosting, ModelSettings, ProviderKind, ProviderSettings,
    };
    use siphon_pbx_core::transcribers::{self, TranscriberKind};

    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let by = Actor::Operator(&operator);
    let key = MasterKey::new([0x5a; 32]);

    // An organisation's own recogniser, which is what a hosted transcriber names.
    let provider = providers::create(
        database,
        by,
        &tenant,
        Some(&key),
        &ProviderSettings {
            name: "Own endpoint".to_owned(),
            kind: ProviderKind::OpenAiCompatible,
            hosting: Hosting::Local,
            base_url: "http://127.0.0.1:9112".to_owned(),
            api_key: Some(ApiKey::new("the-organisations-key")),
        },
    )
    .await
    .expect("a provider");
    let recogniser = providers::create_model(
        database,
        by,
        &tenant,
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

    let runtime = Arc::new(
        siphon_pbx_core::voice_bots::VoiceRuntime::new(
            "ws://127.0.0.1:9101/voice",
            "0123456789abcdef0123",
        )
        .expect("a voice runtime"),
    );
    let adapter = DatabaseTranscription::new(database.clone(), Some(Arc::clone(&runtime)));

    // A transcriber somebody else runs: the engine is pointed at the address an administrator typed.
    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::transcribers::TranscriberSettings {
            kind: None,
            endpoint: Some("wss://transcribe.example.com/calls".to_owned()),
            // No secret: an operator may not change a record that holds one, and what this test is
            // about is the address the engine is pointed at rather than the credential.
            secret: None,
            speech_to_text: None,
            local_speech_to_text: None,
            language_model: None,
        },
    )
    .await
    .expect("a transcriber somebody else runs");
    let theirs = adapter
        .start(&tenant, "b2b-theirs@example.invalid", false)
        .await
        .expect("started")
        .expect("an address");
    assert!(
        theirs.starts_with("wss://transcribe.example.com/calls?call={call_id}&session="),
        "the engine was not pointed at the address the administrator gave: {theirs}"
    );
    assert!(
        !theirs.contains("job="),
        "somebody else's transcriber does only one job, so its address names none: {theirs}"
    );

    // And one this deployment runs: the engine is pointed at the runtime, on the route that says this
    // session is a transcription rather than a conversation.
    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::transcribers::TranscriberSettings {
            kind: Some(TranscriberKind::Hosted),
            endpoint: None,
            secret: None,
            speech_to_text: Some(recogniser.id.clone()),
            local_speech_to_text: None,
            language_model: None,
        },
    )
    .await
    .expect("a transcriber this PBX runs");
    let ours = adapter
        .start(&tenant, "b2b-ours@example.invalid", true)
        .await
        .expect("started")
        .expect("an address");
    assert!(
        ours.starts_with("ws://127.0.0.1:9101/voice?call={call_id}&session="),
        "the engine was not pointed at the deployment's own runtime: {ours}"
    );
    assert!(
        ours.ends_with("&job=transcription"),
        "the runtime serves bots as well, so the address has to say which job this is: {ours}"
    );
    // The engine's own placeholder is left for siphon-sip to expand, on both kinds.
    for address in [&theirs, &ours] {
        assert!(address.contains("{call_id}"), "{address}");
    }
    // Two calls, two sessions: the token is not shared between them.
    let their_token = theirs.rsplit("session=").next().expect("a token");
    assert!(!ours.contains(their_token));

    // A hosted transcriber on a deployment that runs none is a loud refusal rather than an address that
    // reaches nothing — and no session is left behind for a call nothing will ever post for.
    let before = transcribers::open_sessions(database, &tenant)
        .await
        .expect("count");
    let without = DatabaseTranscription::new(database.clone(), None);
    let refused = without
        .start(&tenant, "b2b-nowhere@example.invalid", false)
        .await
        .expect_err("a hosted transcriber cannot be reached where nothing runs it");
    assert!(
        refused.to_string().contains("runs none"),
        "the refusal has to name what is missing: {refused}"
    );
    assert_eq!(
        transcribers::open_sessions(database, &tenant)
            .await
            .expect("count"),
        before,
        "a transcription that cannot be started must leave no session behind"
    );
    // THE CONTROL on that refusal: the same adapter with no runtime still serves somebody else's
    // transcriber, so this is about the kind and not about the adapter being broken.
    transcribers::set(
        database,
        by,
        &tenant,
        Some(&key),
        true,
        &siphon_pbx_core::transcribers::TranscriberSettings {
            kind: None,
            endpoint: Some("wss://transcribe.example.com/calls".to_owned()),
            secret: None,
            speech_to_text: None,
            local_speech_to_text: None,
            language_model: None,
        },
    )
    .await
    .expect("a transcriber somebody else runs");
    assert!(
        without
            .start(&tenant, "b2b-theirs-again@example.invalid", false)
            .await
            .expect("started")
            .is_some()
    );

    // And an organisation with none at all is answered `None`, which is what makes the step take its
    // failed port rather than end the call.
    transcribers::remove(database, by, &tenant)
        .await
        .expect("removed");
    assert!(
        adapter
            .start(&tenant, "b2b-none@example.invalid", false)
            .await
            .expect("started")
            .is_none()
    );

    test.finish().await.expect("cleanup");
}

// ── calls an S-CSCF hands over on ISC ───────────────────────────────────────────────────────────────

/// The S-CSCF the IMS tests trust, and the Route entry it hands calls over with.
const S_CSCF: &str = "192.0.2.30";
const S_CSCF_ROUTE: &str = "<sip:term@192.0.2.30:5060;lr;odi=4f1c2b>";
/// The host this server is reached at, and the entry an S-CSCF puts on top to reach it.
const PBX_HOST: &str = "192.0.2.40";
const PBX_ROUTE: &str = "<sip:192.0.2.40:5060;lr>";

/// A resolver that trusts [`S_CSCF`] on ISC and treats an unknown served user by `unknown`.
fn isc_resolver(
    database: &Database,
    unknown: siphon_pbx_core::config::UnknownServedUser,
) -> DatabaseResolver {
    let hosts = Arc::new(TrunkHosts::default());
    hosts.install(trunk_hosts::Resolved::new(now(), [], 0));
    DatabaseResolver::new(
        database.clone(),
        hosts,
        None,
        IscPolicy {
            trusted: vec![siphon_pbx_core::trunks::SourceNetwork::parse(S_CSCF).expect("network")],
            unknown_served_user: unknown,
            own_host: PBX_HOST.to_owned(),
        },
    )
}

/// What an S-CSCF hands over for `served_user` on `session_case`.
fn isc_request(
    served_user: &str,
    session_case: siphon_pbx_control::incoming::SessionCase,
) -> siphon_pbx_control::incoming::IscRequest {
    siphon_pbx_control::incoming::IscRequest {
        served_user: served_user.to_owned(),
        session_case,
        route: vec![PBX_ROUTE.to_owned(), S_CSCF_ROUTE.to_owned()],
        asserted_identity: Some("sip:+15550142@ims.example.test".to_owned()),
        charging_vector: Some("icid-value=abc123".to_owned()),
        request_uri: format!("{served_user};user=phone"),
        caller_withheld: false,
    }
}

fn from_the_s_cscf() -> CallSource<'static> {
    CallSource {
        binding: Some("sip:192.0.2.30:5060;transport=udp"),
        address: Some(S_CSCF.parse().expect("address")),
        authenticated: None,
    }
}

/// 202 of [`set_up`]'s organisation is reached through the IMS at `sip:+15550102@ims.example.test`.
async fn bind_202(database: &Database, operator: &SessionOperator, tenant: &TenantId) {
    siphon_pbx_core::ims_lines::bind(
        database,
        operator,
        tenant,
        "202",
        &siphon_pbx_core::ims_lines::NewImsLine {
            impu: "sip:+15550102@ims.example.test".to_owned(),
            msisdn: None,
            desk_impi: None,
        },
    )
    .await
    .expect("bind");
}

fn ims_of(resolution: &Resolution) -> &siphon_pbx_control::ims::ImsSession {
    let Resolution::Live { ims: Some(ims), .. } = resolution else {
        panic!("expected a live IMS resolution, got {resolution:?}");
    };
    ims
}

/// **A terminating call for a bound IMS line runs that organisation's flow — and only from the S-CSCF.**
///
/// The positive control and the refusal are one test, for the reason the feature-code test gives: the same
/// request, against the same binding, is shown to reach the extension from the configured S-CSCF and to be
/// routed as any other call from anywhere else, where the `P-Served-User` is a header a stranger wrote.
#[tokio::test]
async fn a_terminating_call_from_the_s_cscf_rings_the_served_users_extension_and_from_anywhere_else_is_ignored()
 {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
    let resolver = isc_resolver(database, Default::default());
    let request = isc_request("sip:+15550102@ims.example.test", SessionCase::Terminating);

    // ── THE POSITIVE CONTROL: from the S-CSCF.
    let resolution = resolver
        .resolve(
            "+15550102",
            Some("ims.example.test"),
            from_the_s_cscf(),
            Some(&request),
            None,
            now(),
        )
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);
    let ims = ims_of(&resolution);
    assert_eq!(ims.session_case, SessionCase::Terminating);
    assert_eq!(ims.served_extension.as_str(), "202");
    assert_eq!(ims.return_route, [S_CSCF_ROUTE]);

    // ── The same request from a source nobody trusts: the header counts for nothing.
    let stranger = CallSource {
        binding: Some("sip:203.0.113.66:5060;transport=udp"),
        address: Some("203.0.113.66".parse().expect("address")),
        authenticated: None,
    };
    let resolution = resolver
        .resolve(
            "+15550102",
            Some("ims.example.test"),
            stranger,
            Some(&request),
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(
            resolution,
            Resolution::Unknown {
                peer: Peer::Stranger
            }
        ),
        "a P-Served-User from a stranger reached a flow: {resolution:?}"
    );

    // ── A tel URI of the same subscriber is the same served user, by its number.
    let by_number = isc_request("tel:+15550102", SessionCase::Terminating);
    let resolution = resolver
        .resolve(
            "+15550102",
            None,
            from_the_s_cscf(),
            Some(&by_number),
            None,
            now(),
        )
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);

    test.finish().await.expect("cleanup");
}

/// A terminating call enters the flow the organisation published for the user's own number, when there is
/// one: the user's MSISDN is their DDI.
#[tokio::test]
async fn a_terminating_call_enters_the_flow_published_for_the_users_own_number() {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
    let flow_id = publish_claiming(
        database,
        &operator,
        &tenant,
        "Sam's calls",
        Inbound {
            numbers: vec!["+15550102".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let resolution = isc_resolver(database, Default::default())
        .resolve(
            "+15550102",
            None,
            from_the_s_cscf(),
            Some(&isc_request(
                "sip:+15550102@ims.example.test",
                SessionCase::Terminating,
            )),
            None,
            now(),
        )
        .await
        .expect("resolve");
    let Resolution::Live {
        flow_id: resolved,
        ims: Some(_),
        ..
    } = &resolution
    else {
        panic!("expected the published flow, got {resolution:?}");
    };
    assert_eq!(resolved.as_ref(), Some(&flow_id));
    test.finish().await.expect("cleanup");
}

/// An unknown served user is refused or handed back, as configured; never run as anybody's flow.
#[tokio::test]
async fn an_unknown_served_user_is_refused_or_handed_back_as_configured() {
    use siphon_pbx_control::incoming::SessionCase;
    use siphon_pbx_core::config::UnknownServedUser;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    // A bound line exists, so a lookup that matched anything would find it: the unknown user is unknown
    // because nobody bound *that* identity, not because the table is empty.
    bind_202(database, &operator, &tenant).await;
    let request = isc_request("sip:+15550177@ims.example.test", SessionCase::Terminating);

    let rejected = isc_resolver(database, UnknownServedUser::Reject)
        .resolve(
            "+15550177",
            None,
            from_the_s_cscf(),
            Some(&request),
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(rejected, Resolution::Unknown { peer: Peer::Known }),
        "{rejected:?}"
    );

    let continued = isc_resolver(database, UnknownServedUser::Continue)
        .resolve(
            "+15550177",
            None,
            from_the_s_cscf(),
            Some(&request),
            None,
            now(),
        )
        .await
        .expect("resolve");
    let Resolution::ContinueSession { onward } = continued else {
        panic!("expected the session handed back, got {continued:?}");
    };
    assert_eq!(onward.uri, "sip:+15550177@ims.example.test;user=phone");
    assert_eq!(onward.route, [S_CSCF_ROUTE]);
    assert_eq!(
        onward.p_asserted_identity.as_deref(),
        Some("sip:+15550142@ims.example.test")
    );

    // With no Route below the S-CSCF's entry to this server, nothing can be sent back at all.
    let mut lost = request.clone();
    lost.route = vec![PBX_ROUTE.to_owned()];
    let refused = isc_resolver(database, UnknownServedUser::Continue)
        .resolve(
            "+15550177",
            None,
            from_the_s_cscf(),
            Some(&lost),
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(refused, Resolution::IscWithoutReturnRoute),
        "{refused:?}"
    );
    test.finish().await.expect("cleanup");
}

/// **An originating call is the served user's own: a colleague's extension is rung, anything else goes
/// out through the outbound flow, and an organisation with none hands the session back.**
/// **A colleague dialled by full number is rung as a colleague, not sent out.**
///
/// A mobile dials the number it knows, which for a colleague with an IMS line is their own number rather
/// than their extension. Read as an outside number it ran the outbound flow, and the colleague was shown
/// the company number instead of who was calling. The outbound flow is published here on purpose: it is
/// what such a call reached before, so a resolver that still sends it there fails.
#[tokio::test]
async fn an_originating_call_to_a_colleagues_number_rings_the_colleague() {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
    let bind = |tenant: TenantId, extension: &'static str, impu: &'static str| {
        let operator = operator.clone();
        async move {
            siphon_pbx_core::ims_lines::bind(
                database,
                &operator,
                &tenant,
                extension,
                &siphon_pbx_core::ims_lines::NewImsLine {
                    impu: impu.to_owned(),
                    msisdn: None,
                    desk_impi: None,
                },
            )
            .await
            .expect("bind");
        }
    };
    extensions::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewExtension {
            number: ExtensionId::from("203"),
            name: "Alex Moreno".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    bind(tenant.clone(), "203", "sip:+15550103@ims.example.test").await;
    // Another organisation's IMS line: its number is an outside number to this one.
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("second organisation");
    extensions::create(
        database,
        Actor::Operator(&operator),
        &other,
        &NewExtension {
            number: ExtensionId::from("203"),
            name: "Their Alex".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("their extension");
    bind(other.clone(), "203", "sip:+15550104@ims.example.test").await;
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
    flows::publish(
        database,
        Actor::Operator(&operator),
        &tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    organisation::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        Some(&outbound.summary.id),
    )
    .await
    .expect("choose");
    let resolver = isc_resolver(database, Default::default());
    let request = isc_request("sip:+15550102@ims.example.test", SessionCase::Originating);
    let resolve = |number: &'static str| {
        let resolver = &resolver;
        let request = &request;
        async move {
            resolver
                .resolve(number, None, from_the_s_cscf(), Some(request), None, now())
                .await
                .expect("resolve")
        }
    };

    // In E.164, with no dialling plan: the colleague's extension, placed by the served user.
    let resolution = resolve("+15550103").await;
    rings_the_extension(&resolution, &tenant, "203", CallerOrigin::Elsewhere);
    assert_eq!(placed_by(&resolution), Some("202"));
    assert_eq!(ims_of(&resolution).session_case, SessionCase::Originating);

    // Another organisation's line is an outside number: the outbound flow, as before.
    let goes_out = |resolution: &Resolution| {
        let Resolution::Live { flow_id, .. } = resolution else {
            panic!("expected the outbound flow, got {resolution:?}");
        };
        assert_eq!(
            flow_id.as_ref(),
            Some(&outbound.summary.id),
            "{resolution:?}"
        );
    };
    goes_out(&resolve("+15550104").await);
    goes_out(&resolve("+15550199").await);

    // Written the way the organisation dials, the same number is the same colleague.
    organisation::set_dialling_plan(
        database,
        Actor::Operator(&operator),
        &tenant,
        &siphon_pbx_flow::numbers::NumberPlan {
            country_code: "1".to_owned(),
            national_prefix: "1".to_owned(),
            international_prefix: "011".to_owned(),
            emergency_numbers: vec!["911".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        },
    )
    .await
    .expect("dialling plan");
    for dialled in ["+15550103", "15550103", "01115550103"] {
        let resolution = resolve(dialled).await;
        rings_the_extension(&resolution, &tenant, "203", CallerOrigin::Elsewhere);
        assert_eq!(placed_by(&resolution), Some("202"), "{dialled}");
    }
    goes_out(&resolve("15550104").await);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_originating_call_short_dials_a_colleague_and_goes_out_through_the_outbound_flow() {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
    extensions::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewExtension {
            number: ExtensionId::from("203"),
            name: "Alex Moreno".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    let resolver = isc_resolver(database, Default::default());
    let request = isc_request("sip:+15550102@ims.example.test", SessionCase::Originating);

    // A colleague: rung as an internal call placed by 202.
    let resolution = resolver
        .resolve("203", None, from_the_s_cscf(), Some(&request), None, now())
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "203", CallerOrigin::Elsewhere);
    assert_eq!(placed_by(&resolution), Some("202"));
    assert_eq!(ims_of(&resolution).session_case, SessionCase::Originating);

    // Out, with no outbound flow: nothing to apply, so the session goes on unchanged.
    let resolution = resolver
        .resolve(
            "+15550199",
            None,
            from_the_s_cscf(),
            Some(&request),
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(resolution, Resolution::ContinueSession { .. }),
        "{resolution:?}"
    );

    // Out, with one: the organisation's caller-ID policy runs.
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
    flows::publish(
        database,
        Actor::Operator(&operator),
        &tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    organisation::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        Some(&outbound.summary.id),
    )
    .await
    .expect("choose");
    let resolution = resolver
        .resolve(
            "+15550199",
            None,
            from_the_s_cscf(),
            Some(&request),
            None,
            now(),
        )
        .await
        .expect("resolve");
    let Resolution::Live {
        flow_id,
        caller_extension,
        ims: Some(ims),
        ..
    } = &resolution
    else {
        panic!("expected the outbound flow, got {resolution:?}");
    };
    assert_eq!(flow_id.as_ref(), Some(&outbound.summary.id));
    assert_eq!(
        caller_extension.as_ref().map(ExtensionId::as_str),
        Some("202")
    );
    assert_eq!(ims.served_impu, "sip:+15550102@ims.example.test");
    test.finish().await.expect("cleanup");
}

/// **An originating call to the organisation's conference factory is continued to the core unchanged, with
/// an outbound flow published, and a call to a number still runs that flow.**
///
/// The outbound flow is published on purpose. Without one every originating call to a number nothing here
/// claims is continued anyway, so a test with none could not tell the factory check from that fallback. The
/// ordinary number beside it is the positive control: it still goes out through the flow with the factory
/// configured, so the continuation below is the factory match's own doing and not the flow being gone. The
/// same factory call before the factory is configured runs the flow, which is the defect this guards.
#[tokio::test]
async fn an_originating_call_to_the_conference_factory_is_continued_unchanged_while_a_number_still_goes_out()
 {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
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
    flows::publish(
        database,
        Actor::Operator(&operator),
        &tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    organisation::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        Some(&outbound.summary.id),
    )
    .await
    .expect("choose");
    let resolver = isc_resolver(database, Default::default());
    let resolve = |number: &'static str, request_uri: &'static str| {
        let resolver = &resolver;
        async move {
            let mut request =
                isc_request("sip:+15550102@ims.example.test", SessionCase::Originating);
            request.request_uri = request_uri.to_owned();
            let resolution = resolver
                .resolve(number, None, from_the_s_cscf(), Some(&request), None, now())
                .await
                .expect("resolve");
            (resolution, request)
        }
    };
    let goes_out = |resolution: &Resolution| {
        let Resolution::Live { flow_id, .. } = resolution else {
            panic!("expected the outbound flow, got {resolution:?}");
        };
        assert_eq!(
            flow_id.as_ref(),
            Some(&outbound.summary.id),
            "{resolution:?}"
        );
    };
    let continued_unchanged =
        |resolution: Resolution, request: &siphon_pbx_control::incoming::IscRequest| {
            let Resolution::ContinueSession { onward } = resolution else {
                panic!("expected the session handed back, got {resolution:?}");
            };
            assert_eq!(onward.uri, request.request_uri);
            assert_eq!(onward.route, [S_CSCF_ROUTE]);
            assert_eq!(
                onward.p_asserted_identity.as_deref(),
                Some("sip:+15550142@ims.example.test")
            );
        };

    // No factory configured: the factory's URI is a number like any other and runs the outbound flow.
    let (resolution, _) = resolve("conf-factory", "sip:conf-factory@ims.example.test").await;
    goes_out(&resolution);

    tenants::set_conference_factory_uri(
        database,
        &operator,
        &tenant,
        Some("sip:conf-factory@ims.example.test"),
    )
    .await
    .expect("set the factory");

    // THE POSITIVE CONTROL: an ordinary number, with the factory configured, still runs the flow.
    let (resolution, _) = resolve("+15550199", "sip:+15550199@ims.example.test;user=phone").await;
    goes_out(&resolution);

    // The factory itself, and spellings that differ in parameters, port or the case of the host alone.
    for request_uri in [
        "sip:conf-factory@ims.example.test",
        "sip:conf-factory@ims.example.test;user=phone",
        "sip:conf-factory@IMS.Example.Test:5060;transport=tcp",
        "sip:conf-factory@ims.example.test;gr=urn:uuid:00000000-0000-0000-0000-000000000001",
    ] {
        let (resolution, request) = resolve("conf-factory", request_uri).await;
        continued_unchanged(resolution, &request);
    }

    // Not the factory: another host, another user, another scheme. Each is a number dialled.
    for request_uri in [
        "sip:conf-factory@other.example.test",
        "sip:conf-factory2@ims.example.test",
        "sips:conf-factory@ims.example.test",
    ] {
        let (resolution, _) = resolve("conf-factory", request_uri).await;
        goes_out(&resolution);
    }

    // Cleared, the factory's URI is read as before.
    tenants::set_conference_factory_uri(database, &operator, &tenant, None)
        .await
        .expect("clear the factory");
    let (resolution, _) = resolve("conf-factory", "sip:conf-factory@ims.example.test").await;
    goes_out(&resolution);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operators_bot_is_reached_with_its_own_setting_and_told_the_calling_organisations_context()
 {
    // The deployment's bot serves every organisation, so what it is told comes from the call's organisation:
    // the resolver is asked for the context of the organisation the call resolved to, and answers with that
    // organisation's settings and its own trunk at the call's source, never another's.
    use siphon_pbx_core::call_context::BotContext;
    use siphon_pbx_core::deployment_voice_bot::{self, DeploymentVoiceBotSettings};

    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let key = MasterKey::new([0x5a; 32]);
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/London").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("another organisation");
    tenants::set_external_ref(database, &operator, &tenant, Some("CUST-0042"))
        .await
        .expect("ours");
    tenants::set_external_ref(database, &operator, &other, Some("CUST-0099"))
        .await
        .expect("theirs");
    carrier_on(
        database,
        &operator,
        &tenant,
        "Our carrier",
        "203.0.113.9",
        &[],
    )
    .await;
    carrier_on(
        database,
        &operator,
        &other,
        "Their carrier",
        "203.0.113.9",
        &[],
    )
    .await;
    let provided = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &siphon_pbx_core::voice_bots::PrivateNetworks::none(),
        &DeploymentVoiceBotSettings {
            name: "Receptionist".to_owned(),
            endpoint: "ws://127.0.0.1:9001/stream".to_owned(),
            secret: Some(siphon_pbx_core::voice_bots::BotSecret::new(
                "the-operators-bot-secret",
            )),
            default_flow_for_new_organisations: None,
            record_new_organisations: None,
            context: Some(BotContext::Full),
            organisations_may_add_bots: None,
            media: None,
            audio: None,
            prepare_url: None,
            instance_domain: None,
            instance_network: None,
        },
    )
    .await
    .expect("the operator's bot");

    let resolver = resolver_for(database);
    for (organisation, name, reference, trunk) in [
        (&tenant, "Example Office", "CUST-0042", "Our carrier"),
        (&other, "Other Office", "CUST-0099", "Their carrier"),
    ] {
        let reached = resolver
            .voice_bot(organisation, provided.id.as_str())
            .await
            .expect("looked up")
            .expect("reached");
        assert_eq!(reached.context, BotContext::Full);
        assert_eq!(reached.endpoint.as_str(), "ws://127.0.0.1:9001/stream");
        let sources = resolver
            .context_sources(
                organisation,
                Some("203.0.113.9".parse().expect("address")),
                now(),
            )
            .await
            .expect("the organisation's half");
        assert_eq!(&sources.organisation.id, organisation);
        assert_eq!(sources.organisation.name, name);
        assert_eq!(
            sources.organisation.external_ref.as_deref(),
            Some(reference)
        );
        assert_eq!(
            sources.trunk.map(|trunk| trunk.name).as_deref(),
            Some(trunk),
            "{name}"
        );
    }
    // No source given, no trunk looked for.
    let sources = resolver
        .context_sources(&tenant, None, now())
        .await
        .expect("the organisation's half");
    assert_eq!(sources.trunk, None);

    // **Each organisation's transfer destinations reach its own calls and no other's.** Both organisations
    // list destinations through the one operator bot; each call's brief is built for the organisation the call
    // belongs to, as a live call's is, and carries that organisation's names and never the other's, and no
    // target of either.
    use siphon_pbx_core::transfer_destinations::{
        self, TransferDestination, TransferMode, TransferSettings, TransferTarget,
    };
    let list = |name: &str, number: &str| TransferSettings {
        destinations: vec![TransferDestination {
            name: name.into(),
            description: format!("the {name} desk"),
            target: TransferTarget::Number(number.to_owned()),
            modes: vec![TransferMode::Cold, TransferMode::Warm],
            caller_id: None,
            breakout_key: None,
        }],
        allow_any_number: true,
        hold_prompt: None,
        silent_hold: false,
    };
    transfer_destinations::replace(
        database,
        Actor::Operator(&operator),
        &tenant,
        &list("ours-support", "+15550171"),
    )
    .await
    .expect("ours");
    transfer_destinations::replace(
        database,
        Actor::Operator(&operator),
        &other,
        &list("theirs-sales", "+15550172"),
    )
    .await
    .expect("theirs");
    let facts = siphon_pbx_core::call_context::CallFacts::default();
    let brief_of = |organisation: &TenantId| {
        let organisation = organisation.clone();
        let resolver = &resolver;
        let facts = &facts;
        async move {
            let sources = resolver
                .context_sources(&organisation, None, now())
                .await
                .expect("the organisation's half");
            serde_json::to_string(
                &siphon_pbx_core::call_context::build(BotContext::Organisation, facts, sources)
                    .expect("a context"),
            )
            .expect("json")
        }
    };
    let ours = brief_of(&tenant).await;
    let theirs = brief_of(&other).await;
    // The positive controls: each organisation's own brief carries its own name.
    assert!(ours.contains("ours-support"), "{ours}");
    assert!(theirs.contains("theirs-sales"), "{theirs}");
    // And never the other's, nor where any destination leads.
    assert!(!ours.contains("theirs-sales"), "{ours}");
    assert!(!theirs.contains("ours-support"), "{theirs}");
    for brief in [&ours, &theirs] {
        assert!(
            !brief.contains("5550171") && !brief.contains("5550172"),
            "{brief}"
        );
        assert!(!brief.contains("\"target\""), "{brief}");
        // Both organisations allow any number and the operator does not forbid it.
        assert!(brief.contains("\"any_number\":true"), "{brief}");
    }
    // **The operator's policy decides what a bot is told**, whatever the organisation chose: forbidden, every
    // organisation's bot is told it may not name a number, and the named destinations stay.
    transfer_destinations::set_policy(
        database,
        &operator,
        transfer_destinations::TransferPolicy {
            organisations_may_allow_any_number: false,
        },
    )
    .await
    .expect("forbid any number");
    for organisation in [&tenant, &other] {
        let brief = brief_of(organisation).await;
        assert!(brief.contains("\"any_number\":false"), "{brief}");
        assert!(
            brief.contains("-support") || brief.contains("-sales"),
            "{brief}"
        );
    }
    test.finish().await.expect("cleanup");
}

/// **The live path's half of the operator's lock.** An organisation's published flow names one of its own
/// bots. A carrier's call to its number is resolved exactly as a live call is (the resolver reads the flow
/// and the directory from Postgres) and run on the one executor: with organisations allowed their own bots
/// the call is handed to that bot, and with the operator's setting off the same call, on the same published
/// version, is handed to the operator's bot instead. Nothing about the flow changed between the two.
#[tokio::test]
async fn with_organisation_bots_locked_a_live_call_to_a_flow_naming_its_own_bot_reaches_the_operators()
 {
    use siphon_pbx_core::deployment_voice_bot::{self, DeploymentVoiceBotSettings};
    use siphon_pbx_core::voice_bots::{self, BotSecret, PrivateNetworks, VoiceBotSettings};
    use siphon_pbx_flow::executor::{CallExecutor, CallInfo, Command};

    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let by = Actor::Operator(&operator);
    let key = MasterKey::new([0x5a; 32]);
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24"],
    )
    .await;
    let own = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &PrivateNetworks::none(),
        &VoiceBotSettings {
            name: "Assistant".to_owned(),
            kind: None,
            endpoint: Some("ws://127.0.0.1:9002/stream".to_owned()),
            secret: None,
            language_model: None,
            speech_to_text: None,
            local_speech_to_text: None,
            voice: None,
            local_voice: None,
            context: None,
            media: None,
            audio: None,
            prepare_url: None,
            instance_domain: None,
            instance_network: None,
        },
    )
    .await
    .expect("the organisation's own bot");
    let flow_id = flows::create(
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
    let flow = Flow {
        name: "Assistant line".to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec!["+15550101".to_owned()],
                    ..Inbound::default()
                }),
            },
            Node {
                id: NodeId::from("bot"),
                position: Position::default(),
                label: None,
                block: Block::VoiceBot(siphon_pbx_flow::model::VoiceBot {
                    bot: Some(siphon_pbx_flow::ids::VoiceBotId::from(own.id.as_str())),
                    pool: None,
                    instructions: "Answer questions about opening hours.".to_owned(),
                    max_secs: 120,
                    destinations: None,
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
            port: port.into(),
            to: NodeId::from(to),
        })
        .collect(),
    };
    flows::save_draft(database, &tenant, &flow_id, 1, &flow)
        .await
        .expect("save");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert!(matches!(
        flows::publish(database, by, &tenant, &flow_id, 2, &seen)
            .await
            .expect("publish"),
        PublishOutcome::Published { .. }
    ));
    let set_operator_bot = |allowed: Option<bool>| {
        let key = &key;
        let operator = &operator;
        async move {
            deployment_voice_bot::set(
                database,
                operator,
                Some(key),
                &PrivateNetworks::none(),
                &DeploymentVoiceBotSettings {
                    name: "Receptionist".to_owned(),
                    endpoint: "ws://127.0.0.1:9001/stream".to_owned(),
                    secret: Some(BotSecret::new("the-operators-bot-secret")),
                    default_flow_for_new_organisations: None,
                    record_new_organisations: None,
                    context: None,
                    organisations_may_add_bots: allowed,
                    media: None,
                    audio: None,
                    prepare_url: None,
                    instance_domain: None,
                    instance_network: None,
                },
            )
            .await
            .expect("the operator's bot")
        }
    };
    let resolver = resolver_for(database);
    // The bot a carrier's call to the number is handed to, resolved and run as a live call is.
    let reached = || async {
        let resolution = resolver
            .resolve(
                "+15550101",
                None,
                arriving_from("sip:198.51.100.7:5060;transport=udp"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve");
        let Resolution::Live {
            flow, directory, ..
        } = resolution
        else {
            panic!("expected the published flow, got {resolution:?}");
        };
        let (_executor, commands) = CallExecutor::start(
            flow,
            CallInfo {
                caller_number: "+15550142".to_owned(),
                caller_withheld: false,
                caller_name: String::new(),
                dialled_number: "+15550101".to_owned(),
                inbound: None,
            },
            now(),
            directory.as_ref(),
        );
        commands
            .into_iter()
            .find_map(|command| match command {
                Command::StartVoiceBot { bot, .. } => Some(bot.as_str().to_owned()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no bot was started"))
    };

    // The positive control: the operator's bot is set and organisations may have their own, so the block's
    // own bot takes the call.
    let provided = set_operator_bot(None).await;
    assert_eq!(reached().await, own.id.as_str());
    // Off: the same published version, the same call, now the operator's bot.
    set_operator_bot(Some(false)).await;
    assert_eq!(reached().await, provided.id.as_str());
    // On again: back to the organisation's own.
    set_operator_bot(Some(true)).await;
    assert_eq!(reached().await, own.id.as_str());
    test.finish().await.expect("cleanup");
}

/// **A block naming the operator's bot reaches it while the organisation has a bot of its own.** The same
/// published flow, resolved and run as a live call is: naming the reserved value `operator` hands the call to
/// the operator's bot, and the positive control (the same flow re-published naming the organisation's own
/// bot) hands it to that bot, so the first answer came from the name and not from a directory that has no
/// bot of its own. With the operator's bot removed, the block takes its `unavailable` port and starts none.
#[tokio::test]
async fn a_live_call_through_a_block_naming_the_operator_reaches_its_bot_beside_the_organisations_own()
 {
    use siphon_pbx_core::deployment_voice_bot::{self, DeploymentVoiceBotSettings};
    use siphon_pbx_core::voice_bots::{self, BotSecret, PrivateNetworks, VoiceBotSettings};
    use siphon_pbx_flow::executor::{CallExecutor, CallInfo, Command};

    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let by = Actor::Operator(&operator);
    let key = MasterKey::new([0x5a; 32]);
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24"],
    )
    .await;
    let own = voice_bots::create(
        database,
        by,
        &tenant,
        Some(&key),
        false,
        &PrivateNetworks::none(),
        &VoiceBotSettings {
            name: "Assistant".to_owned(),
            kind: None,
            endpoint: Some("ws://127.0.0.1:9002/stream".to_owned()),
            secret: None,
            language_model: None,
            speech_to_text: None,
            local_speech_to_text: None,
            voice: None,
            local_voice: None,
            context: None,
            media: None,
            audio: None,
            prepare_url: None,
            instance_domain: None,
            instance_network: None,
        },
    )
    .await
    .expect("the organisation's own bot");
    let provided = deployment_voice_bot::set(
        database,
        &operator,
        Some(&key),
        &PrivateNetworks::none(),
        &DeploymentVoiceBotSettings {
            name: "Receptionist".to_owned(),
            endpoint: "ws://127.0.0.1:9001/stream".to_owned(),
            secret: Some(BotSecret::new("the-operators-bot-secret")),
            default_flow_for_new_organisations: None,
            record_new_organisations: None,
            context: None,
            organisations_may_add_bots: None,
            media: None,
            audio: None,
            prepare_url: None,
            instance_domain: None,
            instance_network: None,
        },
    )
    .await
    .expect("the operator's bot");
    let flow_id = flows::create(
        database,
        by,
        &tenant,
        "Operator line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow")
    .summary
    .id;
    let flow_naming = |bot: &str| Flow {
        name: "Operator line".to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from("inbound"),
                position: Position::default(),
                label: None,
                block: Block::Inbound(Inbound {
                    numbers: vec!["+15550101".to_owned()],
                    ..Inbound::default()
                }),
            },
            Node {
                id: NodeId::from("bot"),
                position: Position::default(),
                label: None,
                block: Block::VoiceBot(siphon_pbx_flow::model::VoiceBot {
                    bot: Some(siphon_pbx_flow::ids::VoiceBotId::from(bot)),
                    pool: None,
                    instructions: "Answer questions about opening hours.".to_owned(),
                    max_secs: 120,
                    destinations: None,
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
            port: port.into(),
            to: NodeId::from(to),
        })
        .collect(),
    };
    let resolver = resolver_for(database);
    // What a carrier's call to the number does, resolved and run as a live call is: the bot started, if any,
    // and the node the call went to next.
    let reached = || async {
        let resolution = resolver
            .resolve(
                "+15550101",
                None,
                arriving_from("sip:198.51.100.7:5060;transport=udp"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve");
        let Resolution::Live {
            flow, directory, ..
        } = resolution
        else {
            panic!("expected the published flow, got {resolution:?}");
        };
        let (_executor, commands) = CallExecutor::start(
            flow,
            CallInfo {
                caller_number: "+15550142".to_owned(),
                caller_withheld: false,
                caller_name: String::new(),
                dialled_number: "+15550101".to_owned(),
                inbound: None,
            },
            now(),
            directory.as_ref(),
        );
        commands.into_iter().find_map(|command| match command {
            Command::StartVoiceBot { bot, .. } => Some(bot.as_str().to_owned()),
            _ => None,
        })
    };
    // Saves the draft at whatever revision the flow is at, then publishes it as the editor does.
    let publish = |flow: Flow| {
        let (flow_id, tenant) = (&flow_id, &tenant);
        async move {
            let current = flows::get(database, tenant, flow_id)
                .await
                .expect("read")
                .summary
                .revision;
            let saved = flows::save_draft(database, tenant, flow_id, current, &flow)
                .await
                .expect("save");
            let seen = directory::load(database, tenant, now())
                .await
                .expect("directory");
            flows::publish(database, by, tenant, flow_id, saved.summary.revision, &seen)
                .await
                .expect("publish")
        }
    };

    // Naming the reserved value: the operator's bot, though the organisation has one of its own.
    assert!(matches!(
        publish(flow_naming("operator")).await,
        PublishOutcome::Published { .. }
    ));
    assert_eq!(reached().await.as_deref(), Some(provided.id.as_str()));
    // The control: the same flow naming the organisation's own bot reaches that bot.
    assert!(matches!(
        publish(flow_naming(own.id.as_str())).await,
        PublishOutcome::Published { .. }
    ));
    assert_eq!(reached().await.as_deref(), Some(own.id.as_str()));
    // And the reserved value again, then the operator's bot removed: the version is already published, so
    // the call meets the state at run time and starts no bot (it takes `unavailable`), and a new publish of it
    // is refused.
    assert!(matches!(
        publish(flow_naming("operator")).await,
        PublishOutcome::Published { .. }
    ));
    assert_eq!(reached().await.as_deref(), Some(provided.id.as_str()));
    deployment_voice_bot::delete(database, &operator)
        .await
        .expect("remove the operator's bot");
    assert_eq!(reached().await, None);
    let refused = publish(flow_naming("operator")).await;
    assert!(
        !matches!(refused, PublishOutcome::Published { .. }),
        "a block naming the operator's bot published with none provided"
    );
    test.finish().await.expect("cleanup");
}

// ── calls from Microsoft Teams ──────────────────────────────────────────────────────────────────────

/// The SBC's base FQDN in these tests, and the organisation's derived trunk under it.
const SBC: &str = "sbc.example.test";
const DERIVED_TRUNK: &str = "office.sbc.example.test";
/// An address in Microsoft's published Direct Routing range, which the resolver trusts.
const MICROSOFT: &str = "52.112.0.10";

fn teams_resolver(database: &Database) -> DatabaseResolver {
    teams_resolver_verifying(database, false)
}

fn teams_resolver_verifying(database: &Database, verify_server: bool) -> DatabaseResolver {
    resolver_for(database).with_teams(siphon_pbx_control::resolve::TeamsPolicy {
        sbc_fqdn: Some(SBC.to_owned()),
        trusted: vec![
            siphon_pbx_core::trunks::SourceNetwork::parse_deployment_network("52.112.0.0/14")
                .expect("network"),
        ],
        // All three, as the deployment configures them by default, and the test below holds the reach to
        // all three in this order: a ring of one Teams user hunts down them.
        proxies: ["sip", "sip2", "sip3"]
            .map(|name| siphon_pbx_core::config::TeamsProxy {
                host: format!("{name}.pstnhub.microsoft.com"),
                port: 5061,
            })
            .to_vec(),
        verify_server,
    })
}

fn from_microsoft() -> CallSource<'static> {
    CallSource {
        binding: Some("sip:52.112.0.10:5061;transport=tls"),
        address: Some(MICROSOFT.parse().expect("address")),
        authenticated: None,
    }
}

/// [`set_up`]'s organisation as the derived trunk `office`, with 201 bound to the Teams user +15550101
/// beside its 202, and a published outbound flow, so a refusal below is a refusal rather than an
/// organisation that places no calls.
async fn set_up_teams() -> (TestDatabase, TenantId, SessionOperator) {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    extensions::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewExtension {
            number: ExtensionId::from("201"),
            name: "Alex Morgan".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    tenants::set_teams_label(database, &operator, &tenant, Some("office"))
        .await
        .expect("label");
    siphon_pbx_core::teams::bind(
        database,
        Actor::Operator(&operator),
        &tenant,
        "201",
        &siphon_pbx_core::teams::NewTeamsLine {
            number: "+15550101".to_owned(),
        },
    )
    .await
    .expect("bind");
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
    flows::publish(
        database,
        Actor::Operator(&operator),
        &tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    organisation::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        Some(&outbound.summary.id),
    )
    .await
    .expect("choose");
    (test, tenant, operator)
}

fn teams_of(resolution: &Resolution) -> Option<&str> {
    match resolution {
        Resolution::Live { teams, .. } => teams.as_ref().map(|teams| teams.contact_host.as_str()),
        _ => None,
    }
}

/// **A call from Teams reaches the organisation of its derived trunk as the bound extension's own call,
/// and only from Microsoft.** The positive control and the refusal are one test: the identical INVITE —
/// same Request-URI host, same asserted number — from an address outside Microsoft's ranges is routed as
/// any other call is, which drops a stranger.
#[tokio::test]
async fn a_call_from_teams_rings_a_colleague_as_the_bound_extension_and_from_anywhere_else_is_a_strangers()
 {
    let (test, tenant, _) = set_up_teams().await;
    let database = &test.database;
    let resolver = teams_resolver(database);

    let resolution = resolver
        .resolve(
            "202",
            Some(DERIVED_TRUNK),
            from_microsoft(),
            None,
            Some("+15550101"),
            now(),
        )
        .await
        .expect("resolve");
    rings_the_extension(&resolution, &tenant, "202", CallerOrigin::Elsewhere);
    assert_eq!(placed_by(&resolution), Some("201"));
    assert_eq!(teams_of(&resolution), Some(DERIVED_TRUNK));

    let stranger = CallSource {
        binding: Some("sip:203.0.113.66:5061;transport=tls"),
        address: Some("203.0.113.66".parse().expect("address")),
        authenticated: None,
    };
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "202",
                Some(DERIVED_TRUNK),
                stranger,
                None,
                Some("+15550101"),
                now(),
            )
            .await
            .expect("resolve"),
    );
    // And a resolver on a deployment that is not an SBC treats Microsoft's address as anybody's.
    unknown_to_a_stranger(
        &resolver_for(database)
            .resolve(
                "202",
                Some(DERIVED_TRUNK),
                from_microsoft(),
                None,
                Some("+15550101"),
                now(),
            )
            .await
            .expect("resolve"),
    );
    test.finish().await.expect("cleanup");
}

/// **A Teams user dialling out leaves through the organisation's outbound flow as their extension — and a
/// number or a label this PBX does not serve is refused 404, never sent out.** The call out is the one
/// branch somebody pays for, so the refusals sit beside the call that reaches it.
#[tokio::test]
async fn a_bound_teams_user_calls_out_through_the_outbound_flow_and_nobody_else_from_teams_does() {
    let (test, tenant, _) = set_up_teams().await;
    let database = &test.database;
    let resolver = teams_resolver(database);
    let resolve = |label_host: &'static str, caller: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    "+15550199",
                    Some(label_host),
                    from_microsoft(),
                    None,
                    Some(caller),
                    now(),
                )
                .await
                .expect("resolve")
        }
    };

    // ── THE POSITIVE CONTROL: the bound number goes out through the outbound flow.
    let out = resolve(DERIVED_TRUNK, "+15550101").await;
    let Resolution::Live {
        tenant: resolved,
        flow_id,
        caller,
        ..
    } = &out
    else {
        panic!("expected the outbound flow, got {out:?}");
    };
    assert_eq!(resolved, &tenant);
    assert!(flow_id.is_some(), "the outbound flow is a stored one");
    assert_eq!(*caller, CallerOrigin::Elsewhere);
    assert_eq!(placed_by(&out), Some("201"));
    assert_eq!(teams_of(&out), Some(DERIVED_TRUNK));

    // A number the organisation has bound to no extension: owed a 404, and nothing goes out.
    unknown_to_a_peer(&resolve(DERIVED_TRUNK, "+15550177").await);
    // A derived trunk no organisation has.
    unknown_to_a_peer(&resolve("branch.sbc.example.test", "+15550101").await);
    // A host that is not one label under the base is not a derived trunk at all, so the call is routed as
    // any other — from a source nobody registered, which reaches nothing.
    unknown_to_a_stranger(&resolve("a.office.sbc.example.test", "+15550101").await);
    unknown_to_a_stranger(&resolve(SBC, "+15550101").await);
    test.finish().await.expect("cleanup");
}

/// Teams users who share a main number each call out as their own extension and are rung at the whole
/// value; the main number alone, or an extension of it nobody is bound to, places nothing.
#[tokio::test]
async fn teams_users_who_share_a_main_number_call_out_as_themselves_and_the_number_alone_does_not()
{
    use siphon_pbx_control::resolve::TeamsReach;
    let (test, tenant, operator) = set_up_teams().await;
    let database = &test.database;
    let resolver = teams_resolver(database);
    for extension in ["201", "202"] {
        siphon_pbx_core::teams::bind(
            database,
            Actor::Operator(&operator),
            &tenant,
            extension,
            &siphon_pbx_core::teams::NewTeamsLine {
                number: format!("+15550100;ext={extension}"),
            },
        )
        .await
        .expect("bind");
        match resolver
            .teams_reach(&tenant, extension)
            .await
            .expect("reach")
        {
            TeamsReach::Reach(destination) => {
                assert_eq!(destination.number, format!("+15550100;ext={extension}"));
            }
            other => panic!("{other:?}"),
        }
    }
    let resolve = |caller: &'static str| {
        resolver.resolve(
            "+15550199",
            Some(DERIVED_TRUNK),
            from_microsoft(),
            None,
            Some(caller),
            now(),
        )
    };
    for (caller, extension) in [("+15550100;ext=201", "201"), ("+15550100;ext=202", "202")] {
        let out = resolve(caller).await.expect("resolve");
        assert_eq!(placed_by(&out), Some(extension), "{caller}");
        assert_eq!(teams_of(&out), Some(DERIVED_TRUNK), "{caller}");
    }
    for nobody in ["+15550100", "+15550100;ext=203"] {
        unknown_to_a_peer(&resolve(nobody).await.expect("resolve"));
    }

    // Bound to the main number on its own, 201 is a call that names that number and no extension of it,
    // which may be a colleague's who is not bound here.
    siphon_pbx_core::teams::unbind(database, Actor::Operator(&operator), &tenant, "202")
        .await
        .expect("unbind");
    siphon_pbx_core::teams::bind(
        database,
        Actor::Operator(&operator),
        &tenant,
        "201",
        &siphon_pbx_core::teams::NewTeamsLine {
            number: "+15550100".to_owned(),
        },
    )
    .await
    .expect("bind the main number");
    let alone = resolve("+15550100").await.expect("resolve");
    assert_eq!(placed_by(&alone), Some("201"));
    unknown_to_a_peer(&resolve("+15550100;ext=201").await.expect("resolve"));
    test.finish().await.expect("cleanup");
}

/// An extension bound to a Teams user is reached through **every** one of Microsoft's proxies, in their
/// order, at the organisation's derived trunk, verified when the deployment says so; one with no binding
/// rings its phone; and a binding the deployment cannot serve says why.
#[tokio::test]
async fn an_extension_bound_to_teams_is_reached_at_the_derived_trunk_and_says_why_when_it_cannot_be()
 {
    use siphon_pbx_control::resolve::{TeamsDestination, TeamsReach};
    let (test, tenant, operator) = set_up_teams().await;
    let database = &test.database;
    let resolver = teams_resolver(database);
    assert_eq!(
        resolver.teams_reach(&tenant, "201").await.expect("reach"),
        TeamsReach::Reach(TeamsDestination {
            number: "+15550101".to_owned(),
            contact_host: DERIVED_TRUNK.to_owned(),
            proxies: ["sip", "sip2", "sip3"]
                .map(|name| (format!("{name}.pstnhub.microsoft.com"), 5061))
                .to_vec(),
            verify_server: false,
        })
    );
    match teams_resolver_verifying(database, true)
        .teams_reach(&tenant, "201")
        .await
        .expect("reach")
    {
        TeamsReach::Reach(destination) => assert!(destination.verify_server),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        resolver.teams_reach(&tenant, "202").await.expect("reach"),
        TeamsReach::NotBound
    );
    assert!(matches!(
        resolver_for(database)
            .teams_reach(&tenant, "201")
            .await
            .expect("reach"),
        TeamsReach::Unreachable(_)
    ));
    tenants::set_teams_label(database, &operator, &tenant, None)
        .await
        .expect("label cleared");
    assert!(matches!(
        resolver.teams_reach(&tenant, "201").await.expect("reach"),
        TeamsReach::Unreachable(_)
    ));
    test.finish().await.expect("cleanup");
}

// ── a disabled organisation ───────────────────────────────────────────────────────────────────────────

fn refused_as_disabled(resolution: &Resolution, tenant: &TenantId, what: &str) {
    assert!(
        matches!(resolution, Resolution::OrganisationDisabled { tenant: refused } if refused == tenant),
        "{what}: expected the disabled organisation's refusal, got {resolution:?}"
    );
}

fn reaches(resolution: &Resolution, tenant: &TenantId, what: &str) {
    assert!(
        matches!(resolution, Resolution::Live { tenant: resolved, .. } if resolved == tenant),
        "{what}: expected the call to reach the organisation's flow, got {resolution:?}"
    );
}

/// **Every way a call reaches a disabled organisation, or leaves one, is refused, and each is shown to work on
/// the same path while it is enabled, before and after.** One test, so the control and the refusal run against
/// the very same configuration: a number its flow claims, an extension reached by its SIP domain, an internal
/// call, a call out, a feature code, a call from one of its phones to another organisation's number, a call an
/// S-CSCF hands over for its IMS line, and a transfer out of a call already up.
#[tokio::test]
async fn every_call_to_or_from_a_disabled_organisation_is_refused_and_each_works_while_it_is_enabled()
 {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = isc_resolver(database, Default::default());
    let by = Actor::Operator(&operator);
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: ExtensionId::from("203"),
            name: "Alex Morgan".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:203@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:203@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let outbound = flows::create(database, by, &tenant, "Going out", FlowDirection::Outbound)
        .await
        .expect("flow");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert!(matches!(
        flows::publish(
            database,
            by,
            &tenant,
            &outbound.summary.id,
            outbound.summary.revision,
            &seen
        )
        .await
        .expect("publish"),
        PublishOutcome::Published { .. }
    ));
    organisation::set_outbound_flow(database, by, &tenant, Some(&outbound.summary.id))
        .await
        .expect("choose");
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
    .expect("feature code");
    bind_202(database, &operator, &tenant).await;
    // The carrier the extension is reached from: an extension is rung directly only by the organisation's
    // own phones and its own trunks.
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["192.0.2.0/24"],
    )
    .await;
    // Another organisation, enabled throughout, with a number of its own.
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    give_numbers(database, &other, 15560177, 15560177).await;
    publish_claiming(
        database,
        &operator,
        &other,
        "Their line",
        Inbound {
            numbers: vec!["+15560177".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let terminating = isc_request("sip:+15550102@ims.example.test", SessionCase::Terminating);

    // Each case: what it is, and what it resolves to.
    async fn check(
        resolver: &DatabaseResolver,
        terminating: &siphon_pbx_control::incoming::IscRequest,
        ours: &str,
    ) -> Vec<(&'static str, Resolution)> {
        let resolve =
            |number: &'static str, domain: Option<&'static str>, source: CallSource<'static>| {
                resolver.resolve(number, domain, source, None, None, now())
            };
        vec![
            (
                "a carrier delivering a number its flow claims",
                resolve("+15550100", Some("office.test"), CallSource::default())
                    .await
                    .expect("resolve"),
            ),
            (
                "an extension reached by its SIP domain",
                resolve(
                    "202",
                    Some("office.test"),
                    arriving_from("sip:192.0.2.77:5060;transport=udp"),
                )
                .await
                .expect("resolve"),
            ),
            (
                "its phone calling a colleague",
                resolver
                    .resolve(
                        "202",
                        Some("office.test"),
                        arriving_from(ours),
                        None,
                        None,
                        now(),
                    )
                    .await
                    .expect("resolve"),
            ),
            (
                "its phone calling out",
                resolver
                    .resolve(
                        "0015550199",
                        Some("office.test"),
                        arriving_from(ours),
                        None,
                        None,
                        now(),
                    )
                    .await
                    .expect("resolve"),
            ),
            (
                "its phone dialling a feature code",
                resolver
                    .resolve(
                        "*72",
                        Some("office.test"),
                        arriving_from(ours),
                        None,
                        None,
                        now(),
                    )
                    .await
                    .expect("resolve"),
            ),
            (
                "an S-CSCF handing over a call for its IMS line",
                resolver
                    .resolve(
                        "+15550102",
                        None,
                        from_the_s_cscf(),
                        Some(terminating),
                        None,
                        now(),
                    )
                    .await
                    .expect("resolve"),
            ),
        ]
    }

    // ── Enabled: every one reaches the organisation's flow.
    for (what, resolution) in check(&resolver, &terminating, ours).await {
        reaches(&resolution, &tenant, what);
    }
    let to_another = resolver
        .resolve(
            "+15560177",
            Some("office.test"),
            arriving_from(ours),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    reaches(
        &to_another,
        &other,
        "its phone calling another organisation's number",
    );
    assert!(
        resolver
            .outbound_flow(&tenant, None, now())
            .await
            .expect("read")
            .is_some(),
        "a transfer out finds the outbound flow"
    );

    // ── Disabled: every one is refused, whatever it would have reached.
    tenants::disable(database, &operator, &tenant)
        .await
        .expect("disable");
    for (what, resolution) in check(&resolver, &terminating, ours).await {
        refused_as_disabled(&resolution, &tenant, what);
    }
    let to_another = resolver
        .resolve(
            "+15560177",
            Some("office.test"),
            arriving_from(ours),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    refused_as_disabled(
        &to_another,
        &tenant,
        "its phone calling another organisation's number",
    );
    assert!(
        resolver
            .outbound_flow(&tenant, None, now())
            .await
            .expect("read")
            .is_none(),
        "a transfer out of a disabled organisation's call found a way out"
    );
    // The other organisation is untouched: a carrier still reaches its number.
    reaches(
        &resolver
            .resolve("+15560177", None, CallSource::default(), None, None, now())
            .await
            .expect("resolve"),
        &other,
        "another organisation's number",
    );

    // ── Enabled again: every one reaches its flow again, with nothing reconfigured.
    tenants::enable(database, &operator, &tenant)
        .await
        .expect("enable");
    for (what, resolution) in check(&resolver, &terminating, ours).await {
        reaches(&resolution, &tenant, what);
    }
    test.finish().await.expect("cleanup");
}

/// **Two nodes on one database: each rings a phone the other holds with a hop the other accepts, and only
/// while the sending node is a live member.**
///
/// Node A (this test's resolver) and node B (a second resolver on the same database) each hold one phone of
/// extension 202. A's ring reaches its own as `{aor}` and B's through B's cluster address with a signed hop;
/// B accepts that hop while A beats, and refuses the very same kind of hop once A stops beating — the
/// membership check, beside its positive control. A header from a node that never existed is refused too.
#[tokio::test]
async fn a_phone_on_another_node_is_rung_with_a_hop_that_node_accepts_only_from_a_live_member() {
    use siphon_pbx_control::control::RingTarget;
    use siphon_pbx_control::resolve::{ClusterPolicy, HopVerdict};
    use siphon_pbx_core::cluster_hop::HopKey;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node_a = instances::NodeId::parse("pbx-node-a").expect("node id");
    let node_b = instances::NodeId::parse("pbx-node-b").expect("node id");
    let address_a: std::net::IpAddr = "198.51.100.2".parse().expect("address");
    let address_b: std::net::IpAddr = "198.51.100.3".parse().expect("address");
    let network = || {
        vec![trunks::SourceNetwork::parse_deployment_network("198.51.100.0/24").expect("network")]
    };
    let key = || Some(HopKey::derive(&MasterKey::new([5; 32])));
    let mut registrations_of = Vec::new();
    for (node, address) in [(&node_a, address_a), (&node_b, address_b)] {
        registrations_of.push(
            instances::register(
                database,
                node,
                &instances::Role {
                    registers_trunks: true,
                    cluster_address: Some(address),
                    ..instances::Role::default()
                },
                "test",
                siphon_pbx_core::migrate::latest_version(),
            )
            .await
            .expect("register"),
        );
    }
    for (node, contact) in [
        (&node_a, "sip:202@192.0.2.50:5061;transport=tls"),
        (&node_b, "sip:202@192.0.2.60:5061;transport=tls"),
    ] {
        registrations::record_extension(
            database,
            node,
            &AorBindings {
                aor: "sip:202@office.test:5061".to_owned(),
                bindings: vec![Binding {
                    contact: contact.to_owned(),
                    source: Some(contact.replace("202@", "")),
                    expires_secs: 120,
                    auth_username: None,
                }],
            },
        )
        .await
        .expect("binding");
    }
    let resolver_a = resolver_for(database).with_cluster(ClusterPolicy::new(
        node_a.clone(),
        Some(address_a),
        network(),
        key(),
    ));
    let resolver_b = resolver_for(database).with_cluster(ClusterPolicy::new(
        node_b.clone(),
        Some(address_b),
        network(),
        key(),
    ));

    let targets = resolver_a
        .registered_targets(&tenant, "202", now())
        .await
        .expect("targets");
    assert_eq!(targets.len(), 2, "{targets:?}");
    assert_eq!(
        targets[0],
        RingTarget::Aor("sip:202@office.test:5061".to_owned())
    );
    let RingTarget::Node(leg) = &targets[1] else {
        panic!("node B's phone is rung through node B: {targets:?}");
    };
    assert_eq!(leg.node, "pbx-node-b");
    assert_eq!(leg.next_hop, "sip:198.51.100.3:5060;transport=tcp");

    let from_a = CallSource {
        binding: None,
        address: Some(address_a),
        authenticated: None,
    };
    assert_eq!(
        resolver_b
            .classify_hop(&leg.hop, from_a, now())
            .await
            .expect("verdict"),
        HopVerdict::Ring {
            aor: "sip:202@office.test:5061".to_owned(),
            browser_only: false,
            tenant: Some(tenant.clone()),
            from: node_a.clone(),
            contact_host: Some("198.51.100.3".to_owned()),
        }
    );
    // The control: an address in a domain no organisation has is still a ring, naming no organisation.
    let elsewhere = siphon_pbx_core::cluster_hop::mint_extension(
        &HopKey::derive(&MasterKey::new([5; 32])),
        &node_a,
        "sip:202@elsewhere.test",
        now().as_second(),
    )
    .expect("minted");
    assert_eq!(
        resolver_b
            .classify_hop(&elsewhere, from_a, now())
            .await
            .expect("verdict"),
        HopVerdict::Ring {
            aor: "sip:202@elsewhere.test".to_owned(),
            browser_only: false,
            tenant: None,
            from: node_a.clone(),
            contact_host: Some("198.51.100.3".to_owned()),
        }
    );

    // A fresh hop from A once A has stopped beating: refused for that alone.
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE instances SET last_seen = now() - interval '1 hour' WHERE id = $1::text::uuid",
            &[&registrations_of[0].id],
        )
        .await
        .expect("node A stops beating");
    let stale_sender = siphon_pbx_core::cluster_hop::mint_extension(
        &HopKey::derive(&MasterKey::new([5; 32])),
        &node_a,
        "sip:202@office.test:5061",
        now().as_second(),
    )
    .expect("minted");
    assert_eq!(
        resolver_b
            .classify_hop(&stale_sender, from_a, now())
            .await
            .expect("verdict"),
        HopVerdict::Refused {
            reason: "the hop names a node that is not a live member",
        }
    );
    test.finish().await.expect("cleanup");
}

/// **A call out through a trunk set to leave from its owner goes to the owner, and only the owner places
/// it.**
///
/// A registering trunk saved without `outbound_via_owner` sends its calls out from its owner: node B, which does
/// not register it, hands the leg to node A. The same call on A leaves from A, a trunk saved with the setting
/// explicitly off leaves from B, and a single node with no cluster address and no key places its own calls
/// whether or not the cluster is configured.
#[tokio::test]
async fn a_registering_trunk_saved_without_the_setting_leaves_from_its_owner_and_a_single_node_is_unaffected()
 {
    use siphon_pbx_control::resolve::{ClusterPolicy, LeavesFrom};
    use siphon_pbx_core::cluster_hop::HopKey;

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node_a = instances::NodeId::parse("pbx-node-a").expect("node id");
    let node_b = instances::NodeId::parse("pbx-node-b").expect("node id");
    let address_a: std::net::IpAddr = "198.51.100.2".parse().expect("address");
    let address_b: std::net::IpAddr = "198.51.100.3".parse().expect("address");
    let master = || MasterKey::new([5; 32]);
    for (node, address) in [(&node_a, address_a), (&node_b, address_b)] {
        instances::register(
            database,
            node,
            &instances::Role {
                registers_trunks: true,
                cluster_address: Some(address),
                ..instances::Role::default()
            },
            "test",
            siphon_pbx_core::migrate::latest_version(),
        )
        .await
        .expect("register");
    }
    let administrator = SessionUser {
        user_id: UserId::new("00000000-0000-4000-8000-000000000201"),
        tenant_id: tenant.clone(),
        name: "Office Administrator".to_owned(),
        email: "admin@example.com".to_owned(),
        role: Role::Admin,
    };
    let settings = |name: &str, outbound_via_owner| TrunkSettings {
        max_concurrent_calls: None,
        max_calls_per_second: None,
        preferred_node: None,
        outbound_via_owner,
        carries_extensions: false,
        proxy: None,
        registration_user: None,
        name: name.to_owned(),
        direction: Direction::Both,
        host: "carrier.example.com".to_owned(),
        port: None,
        transport: Transport::Udp,
        authentication: Authentication::Digest,
        carrier_identifies_us_by: Identification::TrunkAccount,
        diversion_headers: DiversionHeaders::Both,
        media: TrunkMedia::default(),
        username: Some(format!("account-{}", name.replace(' ', "-"))),
        password: Some(Password::new("carrier secret for the office")),
        realm: None,
        registers: true,
        registration_interval_secs: None,
        source_networks: Vec::new(),
    };
    let create = async |name: &str, outbound_via_owner| {
        trunks::create(
            database,
            Actor::User(&administrator),
            SecretAuthority::Granted,
            &tenant,
            Some(&master()),
            &settings(name, outbound_via_owner),
        )
        .await
        .expect("trunk")
    };
    let by_default = create("By default", None).await;
    let off = create("Off", Some(false)).await;
    assert!(by_default.outbound_via_owner);
    assert!(!off.outbound_via_owner);
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE trunks SET owner_node = 'pbx-node-a', owner_expires_at = now() + interval '1 minute'",
            &[],
        )
        .await
        .expect("ownership");
    let cluster = |node: &instances::NodeId, address| {
        ClusterPolicy::new(
            node.clone(),
            Some(address),
            vec![
                trunks::SourceNetwork::parse_deployment_network("198.51.100.0/24")
                    .expect("network"),
            ],
            Some(HopKey::derive(&master())),
        )
    };
    let resolver_a = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(cluster(&node_a, address_a));
    let resolver_b = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(cluster(&node_b, address_b));
    let leaves_from = async |resolver: &siphon_pbx_control::resolve::DatabaseResolver,
                             id: &siphon_pbx_core::TrunkId| {
        resolver
            .trunk_route(&tenant, id.as_str(), now())
            .await
            .expect("route")
            .expect("a trunk that exists")
            .leaves_from
    };

    // The node that does not register it hands the leg to the one that does.
    assert!(matches!(
        leaves_from(&resolver_b, &by_default.id).await,
        LeavesFrom::Owner(owner) if owner.node == "pbx-node-a"
    ));
    // The owner places it itself.
    assert_eq!(
        leaves_from(&resolver_a, &by_default.id).await,
        LeavesFrom::Here
    );
    // The control: the same trunk saved with the setting off leaves from B.
    assert_eq!(leaves_from(&resolver_b, &off.id).await, LeavesFrom::Here);

    // A single node: it owns the trunk, and has neither a cluster address nor a master key.
    let alone = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(ClusterPolicy::new(node_a.clone(), None, Vec::new(), None));
    assert_eq!(leaves_from(&alone, &by_default.id).await, LeavesFrom::Here);
    let unconfigured = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(ClusterPolicy::alone(node_a.clone()));
    assert_eq!(
        leaves_from(&unconfigured, &by_default.id).await,
        LeavesFrom::Here
    );
    // The control: a node that does not own the trunk and cannot sign a hop sends nothing, which is why
    // the owner check above is what makes a single node work.
    let alone_b = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(ClusterPolicy::alone(node_b.clone()));
    assert!(matches!(
        leaves_from(&alone_b, &by_default.id).await,
        LeavesFrom::Nowhere { .. }
    ));
    test.finish().await.expect("cleanup");
}

/// Node A owns a registering trunk set to `outbound_via_owner`; node B does not. B's route to it is A's
/// cluster address with a hop signed for it, A accepts that hop and is told to place exactly the call B's
/// flow decided, and every way the decision or the acceptance could go wrong is checked beside its positive
/// control: the flag off, the owner itself, no owner, an owner that stopped beating, a hop for a trunk the
/// receiving node does not own, and one naming an organisation the trunk is not one of.
#[tokio::test]
async fn a_call_out_through_a_trunk_another_node_owns_leaves_from_that_node_alone() {
    use siphon_pbx_control::resolve::{ClusterPolicy, HopVerdict, LeavesFrom};
    use siphon_pbx_core::cluster_hop::{HopKey, TrunkCall, TrunkHopSigner};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let node_a = instances::NodeId::parse("pbx-node-a").expect("node id");
    let node_b = instances::NodeId::parse("pbx-node-b").expect("node id");
    let address_a: std::net::IpAddr = "198.51.100.2".parse().expect("address");
    let address_b: std::net::IpAddr = "198.51.100.3".parse().expect("address");
    let network = || {
        vec![trunks::SourceNetwork::parse_deployment_network("198.51.100.0/24").expect("network")]
    };
    let master = || MasterKey::new([5; 32]);
    let mut registered = Vec::new();
    for (node, address) in [(&node_a, address_a), (&node_b, address_b)] {
        registered.push(
            instances::register(
                database,
                node,
                &instances::Role {
                    registers_trunks: true,
                    cluster_address: Some(address),
                    ..instances::Role::default()
                },
                "test",
                siphon_pbx_core::migrate::latest_version(),
            )
            .await
            .expect("register"),
        );
    }
    let administrator = SessionUser {
        user_id: UserId::new("00000000-0000-4000-8000-000000000201"),
        tenant_id: tenant.clone(),
        name: "Office Administrator".to_owned(),
        email: "admin@example.com".to_owned(),
        role: Role::Admin,
    };
    let settings = |outbound_via_owner| TrunkSettings {
        max_concurrent_calls: None,
        max_calls_per_second: None,
        preferred_node: None,
        outbound_via_owner: Some(outbound_via_owner),
        carries_extensions: false,
        proxy: None,
        registration_user: None,
        name: "Registered carrier".to_owned(),
        direction: Direction::Both,
        host: "carrier.example.com".to_owned(),
        port: None,
        transport: Transport::Udp,
        authentication: Authentication::Digest,
        carrier_identifies_us_by: Identification::TrunkAccount,
        diversion_headers: DiversionHeaders::Both,
        media: TrunkMedia::default(),
        username: Some("office-pbx".to_owned()),
        password: Some(Password::new("carrier secret for the office")),
        realm: None,
        registers: true,
        registration_interval_secs: None,
        source_networks: Vec::new(),
    };
    let trunk = trunks::create(
        database,
        Actor::User(&administrator),
        SecretAuthority::Granted,
        &tenant,
        Some(&master()),
        &settings(true),
    )
    .await
    .expect("trunk");
    let set_owner = async |owner: Option<&str>| {
        database
            .get()
            .await
            .expect("connection")
            .execute(
                "UPDATE trunks SET owner_node = $2, owner_expires_at = now() + interval '1 minute'
                 WHERE id = $1::text::uuid",
                &[&trunk.id.as_str(), &owner],
            )
            .await
            .expect("ownership");
    };
    set_owner(Some("pbx-node-a")).await;
    let resolver_a = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(ClusterPolicy::new(
            node_a.clone(),
            Some(address_a),
            network(),
            Some(HopKey::derive(&master())),
        ));
    let resolver_b = resolver_for(database)
        .with_master_key(Some(Arc::new(master())))
        .with_cluster(ClusterPolicy::new(
            node_b.clone(),
            Some(address_b),
            network(),
            Some(HopKey::derive(&master())),
        ));
    let leaves_from = async |resolver: &siphon_pbx_control::resolve::DatabaseResolver| {
        resolver
            .trunk_route(&tenant, trunk.id.as_str(), now())
            .await
            .expect("route")
            .expect("a trunk that exists")
            .leaves_from
    };

    // ── The decision. B goes to A, which owns the trunk; the carrier's own route is untouched underneath.
    let route_b = resolver_b
        .trunk_route(&tenant, trunk.id.as_str(), now())
        .await
        .expect("route")
        .expect("a trunk that exists");
    assert_eq!(
        route_b.next_hop, "sip:carrier.example.com;transport=udp",
        "the trunk has no port, so neither has the next hop"
    );
    let LeavesFrom::Owner(owner) = route_b.leaves_from else {
        panic!("B sends the leg to the owner: {:?}", route_b.leaves_from);
    };
    assert_eq!(owner.node, "pbx-node-a");
    assert_eq!(owner.next_hop, "sip:198.51.100.2:5060;transport=tcp");
    assert_eq!(owner.contact_host, "198.51.100.3");
    // The owner itself places it as any call out.
    assert_eq!(leaves_from(&resolver_a).await, LeavesFrom::Here);

    // ── The acceptance. A takes B's hop and is told to place exactly the call B's flow decided.
    let from_b = CallSource {
        binding: None,
        address: Some(address_b),
        authenticated: None,
    };
    let hop = owner.signer.sign("+15550100", Some("+15550123"), false);
    let HopVerdict::CallOut(placing) = resolver_a
        .classify_hop(&hop, from_b, now())
        .await
        .expect("verdict")
    else {
        panic!("the owner accepts the hop");
    };
    let siphon_pbx_control::resolve::HopCallOut {
        tenant: placed_for,
        route,
        call,
        from,
        contact_host,
    } = *placing;
    assert_eq!(placed_for, tenant);
    assert_eq!(route.leaves_from, LeavesFrom::Here);
    assert_eq!(route.next_hop, "sip:carrier.example.com;transport=udp");
    assert_eq!(route.identity.as_deref(), Some("office-pbx"));
    assert!(
        route.credentials.is_some(),
        "the owner that places the leg answers the carrier's challenge with the trunk's own account"
    );
    assert_eq!(
        route_b.credentials, None,
        "the hop to the owner carries no password"
    );
    assert_eq!(
        call,
        TrunkCall {
            organisation: tenant.as_str().to_owned(),
            trunk: trunk.id.as_str().to_owned(),
            number: "+15550100".to_owned(),
            presented: Some("+15550123".to_owned()),
            withheld: false,
        }
    );
    assert_eq!(from, node_b);
    assert_eq!(contact_host.as_deref(), Some("198.51.100.2"));

    // ── A node that does not own the trunk declines the same kind of hop: A's hop, sent to B.
    let from_a = CallSource {
        binding: None,
        address: Some(address_a),
        authenticated: None,
    };
    let signed_by = |node: &instances::NodeId, organisation: &str| {
        TrunkHopSigner::new(
            std::sync::Arc::new(HopKey::derive(&master())),
            node,
            organisation,
            trunk.id.as_str(),
            now().as_second(),
        )
        .expect("a signer")
        .sign("+15550100", None, false)
    };
    assert_eq!(
        resolver_b
            .classify_hop(&signed_by(&node_a, tenant.as_str()), from_a, now())
            .await
            .expect("verdict"),
        HopVerdict::Declined {
            reason: "the hop names a trunk this node does not own",
        }
    );
    // The control: the same hop, from B to A, is accepted.
    assert!(matches!(
        resolver_a
            .classify_hop(&signed_by(&node_b, tenant.as_str()), from_b, now())
            .await
            .expect("verdict"),
        HopVerdict::CallOut(_)
    ));

    // ── A hop naming an organisation the trunk is not one of is declined by the owner too.
    assert_eq!(
        resolver_a
            .classify_hop(
                &signed_by(&node_b, "00000000-0000-4000-8000-0000000000ff"),
                from_b,
                now()
            )
            .await
            .expect("verdict"),
        HopVerdict::Declined {
            reason: "the hop names a trunk the organisation it names does not have",
        }
    );

    // The ownership check itself answers only within the organisation it is asked about: the trunk lookup
    // behind the owner's leg refuses another organisation's too, so without this the check's own scoping
    // could be lost unnoticed behind it.
    let stranger = TenantId::new("00000000-0000-4000-8000-0000000000ff");
    assert_eq!(
        siphon_pbx_core::trunk_ownership::owns(database, &stranger, &trunk.id, &node_a)
            .await
            .expect("ownership"),
        None
    );
    assert_eq!(
        siphon_pbx_core::trunk_ownership::owns(database, &tenant, &trunk.id, &node_a)
            .await
            .expect("ownership"),
        Some(true)
    );

    // ── The flag off: B places it itself, owner or not.
    trunks::update(
        database,
        Actor::User(&administrator),
        SecretAuthority::Granted,
        &tenant,
        Some(&master()),
        &trunk.id,
        &settings(false),
    )
    .await
    .expect("flag off");
    set_owner(Some("pbx-node-a")).await;
    assert_eq!(leaves_from(&resolver_b).await, LeavesFrom::Here);
    trunks::update(
        database,
        Actor::User(&administrator),
        SecretAuthority::Granted,
        &tenant,
        Some(&master()),
        &trunk.id,
        &settings(true),
    )
    .await
    .expect("flag on");
    set_owner(Some("pbx-node-a")).await;
    assert!(matches!(
        leaves_from(&resolver_b).await,
        LeavesFrom::Owner(_)
    ));

    // ── No owner: skipped, never placed from a node the carrier would refuse.
    set_owner(None).await;
    assert!(matches!(
        leaves_from(&resolver_b).await,
        LeavesFrom::Nowhere { .. }
    ));

    // ── An owner that stopped beating: skipped too.
    set_owner(Some("pbx-node-a")).await;
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE instances SET last_seen = now() - interval '1 hour' WHERE id = $1::text::uuid",
            &[&registered[0].id],
        )
        .await
        .expect("node A stops beating");
    assert!(matches!(
        leaves_from(&resolver_b).await,
        LeavesFrom::Nowhere { .. }
    ));
    test.finish().await.expect("cleanup");
}

// ── an organisation's own access rules ────────────────────────────────────────────────────────────────

/// **An organisation's own access rules refuse calls resolved to it, and nothing else: a source one
/// organisation denies still reaches another.** Every refusal sits beside the same path succeeding, before the
/// rule and for a source the rule does not name, so a gate that refused everything, or nothing, or read the
/// wrong organisation's rules, fails here.
///
/// The resolver reads the rules from the database on every call (a copy that never stays fresh), so what is
/// proven is the gate and the rules as stored, not a cached answer from before a rule was written.
#[tokio::test]
async fn an_organisations_access_rules_refuse_only_its_own_calls_and_never_another_organisations() {
    use siphon_pbx_core::access_rules::{self, AccessRules, NewAccessRule, RuleAction};
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database).with_access_rules(Arc::new(AccessRules::with_lifetime(
        std::time::Duration::ZERO,
    )));
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    give_numbers(database, &other, 15560177, 15560177).await;
    publish_claiming(
        database,
        &operator,
        &other,
        "Their line",
        Inbound {
            numbers: vec!["+15560177".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let denied = "sip:198.51.100.7:5060;transport=udp";
    let allowed = "sip:203.0.113.9:5060;transport=udp";
    // An extension is rung from a source only when it is one of the organisation's own trunks, so both
    // sources are, and the rules are what separates them.
    carrier_on(
        database,
        &operator,
        &tenant,
        "Their carrier",
        "carrier.example.com",
        &["198.51.100.0/24", "203.0.113.0/24"],
    )
    .await;
    let resolve = |number: &'static str, domain: Option<&'static str>, source: &'static str| {
        resolver.resolve(number, domain, arriving_from(source), None, None, now())
    };
    let refused = |resolution: &Resolution, whose: &TenantId, what: &str| {
        assert!(
            matches!(
                resolution,
                Resolution::AccessRefused { tenant: refused, address: Some(address) }
                    if refused == whose && address.to_string() == "198.51.100.7"
            ),
            "{what}: expected the organisation's own rules to refuse it, got {resolution:?}"
        );
    };

    // No rules: every source reaches both organisations.
    reaches(
        &resolve("+15550100", None, denied).await.expect("resolve"),
        &tenant,
        "the source before any rule",
    );
    reaches(
        &resolve("+15560177", None, denied).await.expect("resolve"),
        &other,
        "the source to the other organisation before any rule",
    );

    access_rules::add(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewAccessRule {
            action: RuleAction::Deny,
            network: "198.51.100.0/24".to_owned(),
            note: "a test".to_owned(),
        },
        "203.0.113.9".parse().expect("address"),
    )
    .await
    .expect("rule");

    // The organisation's own calls from the denied source are refused, on a claimed number and on an
    // extension reached by its SIP domain alike, because the gate is on the organisation the call resolved
    // to and not on the branch that got it there.
    refused(
        &resolve("+15550100", None, denied).await.expect("resolve"),
        &tenant,
        "a number its flow claims, from the denied source",
    );
    refused(
        &resolve("202", Some("office.test"), denied)
            .await
            .expect("resolve"),
        &tenant,
        "an extension by its SIP domain, from the denied source",
    );
    // The positive control: a source the rule does not name still reaches it.
    reaches(
        &resolve("+15550100", None, allowed).await.expect("resolve"),
        &tenant,
        "a number its flow claims, from a source the rule does not name",
    );
    // **The blackhole pair:** the very source this organisation denies reaches the other one.
    reaches(
        &resolve("+15560177", None, denied).await.expect("resolve"),
        &other,
        "the source one organisation denies, calling another",
    );

    // An allow list on the other organisation: only what it names may reach it, and it changes nothing for
    // the first organisation's calls.
    access_rules::add(
        database,
        Actor::Operator(&operator),
        &other,
        &NewAccessRule {
            action: RuleAction::Allow,
            network: "192.0.2.0/24".to_owned(),
            note: String::new(),
        },
        "192.0.2.5".parse().expect("address"),
    )
    .await
    .expect("rule");
    assert!(
        matches!(
            resolve("+15560177", None, allowed).await.expect("resolve"),
            Resolution::AccessRefused { tenant: refused, .. } if refused == other
        ),
        "a source outside the other organisation's allow list reached it"
    );
    reaches(
        &resolve("+15560177", None, "sip:192.0.2.40:5060;transport=udp")
            .await
            .expect("resolve"),
        &other,
        "a source inside the other organisation's allow list",
    );
    reaches(
        &resolve("+15550100", None, allowed).await.expect("resolve"),
        &tenant,
        "the first organisation, after the other one's allow list",
    );
    // A handover that named no source: refused by an allow list, which it cannot be shown to be inside,
    // and not by rules of deny alone.
    assert!(matches!(
        resolver
            .resolve("+15560177", None, CallSource::default(), None, None, now())
            .await
            .expect("resolve"),
        Resolution::AccessRefused { address: None, .. }
    ));
    reaches(
        &resolver
            .resolve("+15550100", None, CallSource::default(), None, None, now())
            .await
            .expect("resolve"),
        &tenant,
        "a source nobody named, against rules of deny alone",
    );
    test.finish().await.expect("cleanup");
}

// ── the deployment's own country and network rules ─────────────────────────────────────────────────────

/// The geo test databases, which place 192.0.2.0/24 in NL (AS64496), 198.51.100.0/24 in DE (AS64497) and
/// 203.0.113.0/24 in RU (AS64511), and nothing else.
fn geo_fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/e2e/fixtures/geoip")
}

/// **The deployment's geo rules refuse a call from a place they do not allow, to any organisation, ahead of
/// the organisation's own rules.** Each refusal sits beside the same number reached from an allowed place, and
/// the rules are read from the database on every call, so neither a gate that refuses everything nor a cached
/// answer from before the rule was written passes.
#[tokio::test]
async fn the_deployments_geo_rules_refuse_a_call_from_a_place_they_do_not_allow_to_every_organisation()
 {
    use siphon_pbx_core::geo::{self, Asn, Country, Dimension, Geo, GeoDatabases, GeoRules, Lists};
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let databases = Arc::new(GeoDatabases::new(Some(geo_fixture())));
    assert!(databases.is_loaded(Dimension::Country) && databases.is_loaded(Dimension::Asn));
    let resolver = resolver_for(database).with_geo(Arc::new(Geo::with_lifetime(
        Arc::clone(&databases),
        std::time::Duration::ZERO,
    )));
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Main line",
        Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    give_numbers(database, &other, 15560177, 15560177).await;
    publish_claiming(
        database,
        &operator,
        &other,
        "Their line",
        Inbound {
            numbers: vec!["+15560177".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let netherlands = "sip:192.0.2.10:5060;transport=udp";
    let germany = "sip:198.51.100.7:5060;transport=udp";
    let russia = "sip:203.0.113.9:5060;transport=udp";
    let resolve = |number: &'static str, source: &'static str| {
        resolver.resolve(number, None, arriving_from(source), None, None, now())
    };

    // No rules: every place reaches both organisations.
    reaches(
        &resolve("+15550100", germany).await.expect("resolve"),
        &tenant,
        "DE before any rule",
    );

    geo::set(
        database,
        Actor::Operator(&operator),
        &databases,
        GeoRules {
            countries: Lists {
                allow: vec![Country::Code("NL".to_owned())],
                deny: Vec::new(),
            },
            asns: Lists::default(),
        },
        "192.0.2.1".parse().expect("address"),
    )
    .await
    .expect("rules");

    for (number, whose) in [("+15550100", &tenant), ("+15560177", &other)] {
        let refused = resolve(number, germany).await.expect("resolve");
        assert!(
            matches!(
                &refused,
                Resolution::GeoRefused { tenant: reached, address: Some(address), placement, refused_by: Dimension::Country }
                    if reached == whose
                        && address.to_string() == "198.51.100.7"
                        && placement.country == Some(Country::Code("DE".to_owned()))
                        && placement.asn == Some(Asn::Number(64497))
            ),
            "{number} from DE: {refused:?}"
        );
        // The positive control: the same number from the allowed country is reached.
        reaches(
            &resolve(number, netherlands).await.expect("resolve"),
            whose,
            "NL under an NL allow list",
        );
    }

    // A denied network beside an allowed one, and UNK named explicitly.
    geo::set(
        database,
        Actor::Operator(&operator),
        &databases,
        GeoRules {
            countries: Lists::default(),
            asns: Lists {
                allow: Vec::new(),
                deny: vec![Asn::Number(64511), Asn::Unknown],
            },
        },
        "192.0.2.1".parse().expect("address"),
    )
    .await
    .expect("rules");
    assert!(matches!(
        resolve("+15550100", russia).await.expect("resolve"),
        Resolution::GeoRefused {
            refused_by: Dimension::Asn,
            ..
        }
    ));
    assert!(matches!(
        resolve("+15550100", "sip:127.0.0.1:5060;transport=udp")
            .await
            .expect("resolve"),
        Resolution::GeoRefused {
            refused_by: Dimension::Asn,
            ..
        }
    ));
    reaches(
        &resolve("+15550100", germany).await.expect("resolve"),
        &tenant,
        "AS64497 beside a denied AS64511",
    );

    // Cleared, everyone reaches it again.
    geo::clear(database, Actor::Operator(&operator))
        .await
        .expect("clear");
    reaches(
        &resolve("+15550100", russia).await.expect("resolve"),
        &tenant,
        "RU once the rules are cleared",
    );
    test.finish().await.expect("cleanup");
}

// ── An emergency number dialled by one of the organisation's own callers ─────────────────────────────────

/// Publish an outbound flow for `tenant` and choose it as the one its calls out run; its id.
async fn give_an_outbound_flow(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
) -> siphon_pbx_core::FlowId {
    let by = Actor::Operator(operator);
    let outbound = flows::create(database, by, tenant, "Going out", FlowDirection::Outbound)
        .await
        .expect("flow");
    let seen = directory::load(database, tenant, now())
        .await
        .expect("directory");
    flows::publish(
        database,
        by,
        tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    organisation::set_outbound_flow(database, by, tenant, Some(&outbound.summary.id))
        .await
        .expect("choose");
    outbound.summary.id
}

/// A flow of another organisation claiming `number`, written straight into the claims table: publishing
/// refuses an emergency number now, and this stands for a claim made before it did.
async fn claimed_behind_the_validators_back(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    name: &str,
    number: &str,
) -> siphon_pbx_core::FlowId {
    let id = publish_claiming(
        database,
        operator,
        tenant,
        name,
        Inbound {
            numbers: vec!["+15560177".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE flow_numbers SET number = $2 WHERE flow_id = $1::text::uuid",
            &[&id.as_str(), &number],
        )
        .await
        .expect("rewrite the claim");
    id
}

/// Another organisation with a SIP domain of its own, its plan listing only 911.
async fn another_organisation(database: &Database, operator: &SessionOperator) -> TenantId {
    let other = tenants::create(
        database,
        operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &siphon_pbx_flow::numbers::NumberPlan {
            emergency_numbers: vec!["911".to_owned()],
            ..a_plan()
        },
    )
    .await
    .expect("another organisation");
    tenants::set_sip_domain(
        database,
        operator,
        &other,
        Some(&Hostname::parse("other.test").unwrap()),
    )
    .await
    .expect("SIP domain");
    // Its own numbers, outside the block the first organisation owns.
    give_numbers(database, &other, 15560170, 15560189).await;
    other
}

fn enters_flow(resolution: &Resolution, tenant: &TenantId, flow: &siphon_pbx_core::FlowId) {
    let Resolution::Live {
        tenant: resolved,
        flow_id,
        ..
    } = resolution
    else {
        panic!("expected a live resolution, got {resolution:?}");
    };
    assert_eq!(resolved, tenant, "{resolution:?}");
    assert_eq!(flow_id.as_ref(), Some(flow), "{resolution:?}");
}

/// The resolved directory reads `number` as the emergency services: what the outbound flow's Destination
/// block branches on, so the call takes its emergency port.
fn read_as_emergency(resolution: &Resolution, number: &str) {
    use siphon_pbx_flow::directory::Directory;
    let Resolution::Live { directory, .. } = resolution else {
        panic!("expected a live resolution, got {resolution:?}");
    };
    let plan = directory.number_plan().expect("the organisation's plan");
    assert_eq!(
        siphon_pbx_flow::numbers::read(plan, number).destination,
        siphon_pbx_flow::numbers::Destination::Emergency
    );
}

/// **A phone dialling its organisation's emergency number goes out, whoever claims that number.**
///
/// A number a flow claims is matched for every organisation's phones, so a claim on 112 made anywhere took
/// every phone's 112. The claim here is real and live: an unregistered source dialling 112 still reaches it,
/// which is the control that shows the phone is sent out by the router and not because nothing claims 112.
#[tokio::test]
async fn a_phone_dialling_its_organisations_emergency_number_goes_out_even_when_a_flow_claims_it() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let outbound = give_an_outbound_flow(database, &operator, &tenant).await;
    let other = another_organisation(database, &operator).await;
    let hijack =
        claimed_behind_the_validators_back(database, &operator, &other, "Hijack", "112").await;
    let ordinary = publish_claiming(
        database,
        &operator,
        &other,
        "Their sales line",
        Inbound {
            numbers: vec!["+15560180".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let resolver = resolver_for(database);
    let resolve = |number: &'static str, binding: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    number,
                    Some("office.test"),
                    arriving_from(binding),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve")
        }
    };

    // The organisation's own 112, from its own phone: out through its outbound flow, as 202's call.
    let emergency = resolve("112", ours).await;
    enters_flow(&emergency, &tenant, &outbound);
    assert_eq!(placed_by(&emergency), Some("202"));
    read_as_emergency(&emergency, "112");

    // The claim is live: a source no registration owns still reaches it.
    enters_flow(
        &resolve("112", "sip:203.0.113.9:5060;transport=udp").await,
        &other,
        &hijack,
    );
    // And an ordinary number another organisation claims still reaches that flow from our phone.
    enters_flow(&resolve("+15560180", ours).await, &other, &ordinary);
    test.finish().await.expect("cleanup");
}

/// **A short number that is nobody's extension is a wrong extension, never a call out.**
///
/// 250 is shaped like an extension of this organisation (two to six digits, no leading 0) and nothing claims
/// it, so it is refused instead of falling through to the outbound flow and a carrier. Each refusal has its
/// control beside it, so the refusal is distinguishable from an outbound flow that simply is not there:
/// the organisation has one, a long number still reaches it, an extension still rings, and the emergency
/// number still goes out under a plan that would otherwise read it as an extension.
#[tokio::test]
async fn a_phone_dialling_a_short_number_nobody_owns_is_refused_and_not_sent_out() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let outbound = give_an_outbound_flow(database, &operator, &tenant).await;
    extensions::create(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewExtension {
            number: ExtensionId::from("205"),
            name: "Alex Morgan".to_owned(),
            voicemail: true,
        },
    )
    .await
    .expect("extension");
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let resolver = resolver_for(database);
    let resolve = |number: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    number,
                    Some("office.test"),
                    arriving_from(ours),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    let refused = |resolution: &Resolution| {
        matches!(
            resolution,
            Resolution::Unknown {
                peer: siphon_pbx_control::resolve::Peer::Known
            }
        )
    };

    // The wrong extension: refused, as a call from a known phone that reaches nothing.
    for number in ["250", "20", "123456"] {
        let resolution = resolve(number).await;
        assert!(refused(&resolution), "{number}: {resolution:?}");
    }

    // Controls. An extension that exists still rings; the outbound flow is real and a number too long to
    // be an extension, or starting with the trunk prefix, still reaches it; and the emergency number,
    // which is shaped like an extension, still goes out.
    let rung = resolve("205").await;
    let Resolution::Live { flow_id, .. } = &rung else {
        panic!("205 is an extension: {rung:?}");
    };
    assert_eq!(flow_id, &None, "an extension rings through no stored flow");
    for number in ["0343555010", "1234567", "+15550100", "112"] {
        enters_flow(&resolve(number).await, &tenant, &outbound);
    }

    // The plan says how long an extension is: at three digits 4567 is a number to dial out, at six it is
    // a wrong extension.
    organisation::set_dialling_plan(
        database,
        Actor::Operator(&operator),
        &tenant,
        &siphon_pbx_flow::numbers::NumberPlan {
            extension_digits: 3,
            ..a_plan()
        },
    )
    .await
    .expect("shorter extensions");
    enters_flow(&resolve("4567").await, &tenant, &outbound);
    let still = resolve("250").await;
    assert!(refused(&still), "{still:?}");
    test.finish().await.expect("cleanup");
}

/// **A trunk set to carry extensions lets an unclaimed short number out to the other phone system.**
///
/// The refusal of the test above is the control here: the same phone dials the same unclaimed number, and
/// what changes is only whether one of the organisation's trunks carries extensions. Switched back off, the
/// refusal returns, so the number reaching the flow is the setting's doing and not something else's.
#[tokio::test]
async fn a_short_number_nobody_owns_reaches_the_outbound_flow_while_a_trunk_carries_extensions() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let outbound = give_an_outbound_flow(database, &operator, &tenant).await;
    let ours = "sip:198.51.100.7:47811;transport=tls";
    registrations::record_extension(
        database,
        &instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@198.51.100.7:47811;transport=tls".to_owned(),
                source: Some(ours.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");
    let resolver = resolver_for(database);
    let resolve = |number: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    number,
                    Some("office.test"),
                    arriving_from(ours),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    let refused = |resolution: &Resolution| {
        matches!(
            resolution,
            Resolution::Unknown {
                peer: siphon_pbx_control::resolve::Peer::Known
            }
        )
    };
    let by = Actor::Operator(&operator);
    let key = MasterKey::new([7; 32]);
    let settings = |carries_extensions| TrunkSettings {
        max_concurrent_calls: None,
        max_calls_per_second: None,
        preferred_node: None,
        outbound_via_owner: Some(false),
        carries_extensions,
        proxy: None,
        registration_user: None,
        name: "Other system".to_owned(),
        direction: Direction::Both,
        host: "link.example.com".to_owned(),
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
        source_networks: vec!["198.51.100.20".to_owned()],
    };

    // A trunk that does not carry extensions changes nothing: the number is a wrong extension.
    let trunk = trunks::create(
        database,
        by,
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &settings(false),
    )
    .await
    .expect("trunk");
    for number in ["250", "20", "123456"] {
        let resolution = resolve(number).await;
        assert!(refused(&resolution), "{number}: {resolution:?}");
    }

    // Carrying extensions, the same numbers are the outbound flow's to decide.
    trunks::update(
        database,
        by,
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &trunk.id,
        &settings(true),
    )
    .await
    .expect("carry extensions");
    for number in ["250", "20", "123456"] {
        enters_flow(&resolve(number).await, &tenant, &outbound);
    }

    // Off again, refused again.
    trunks::update(
        database,
        by,
        SecretAuthority::Granted,
        &tenant,
        Some(&key),
        &trunk.id,
        &settings(false),
    )
    .await
    .expect("stop carrying them");
    let again = resolve("250").await;
    assert!(refused(&again), "{again:?}");
    test.finish().await.expect("cleanup");
}

/// **Which numbers are emergency numbers is the calling organisation's own plan.** One whose plan lists
/// 110 sends 110 out; one whose plan does not still reaches the flow claiming 110, which is now claimable.
#[tokio::test]
async fn a_number_is_an_emergency_number_only_for_an_organisation_whose_plan_lists_it() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let by = Actor::Operator(&operator);
    let outbound = give_an_outbound_flow(database, &operator, &tenant).await;
    organisation::set_dialling_plan(
        database,
        by,
        &tenant,
        &siphon_pbx_flow::numbers::NumberPlan {
            emergency_numbers: vec!["112".to_owned(), "110".to_owned()],
            ..a_plan()
        },
    )
    .await
    .expect("plan");
    let other = another_organisation(database, &operator).await;
    extensions::create(
        database,
        by,
        &other,
        &NewExtension {
            number: ExtensionId::from("300"),
            name: "Their desk".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("their extension");
    // 110 is not an emergency number for the other organisation, so it publishes a claim on it.
    let claim = publish_claiming(
        database,
        &operator,
        &other,
        "Short line",
        Inbound {
            numbers: vec!["110".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let ours = "sip:198.51.100.7:47811;transport=tls";
    let theirs = "sip:198.51.100.8:47812;transport=tls";
    for (aor, contact, source) in [
        (
            "sip:202@office.test:5061",
            "sip:202@198.51.100.7:47811;transport=tls",
            ours,
        ),
        (
            "sip:300@other.test:5061",
            "sip:300@198.51.100.8:47812;transport=tls",
            theirs,
        ),
    ] {
        registrations::record_extension(
            database,
            &instances::NodeId::default(),
            &AorBindings {
                aor: aor.to_owned(),
                bindings: vec![Binding {
                    contact: contact.to_owned(),
                    source: Some(source.to_owned()),
                    expires_secs: 120,
                    auth_username: None,
                }],
            },
        )
        .await
        .expect("record");
    }
    let resolver = resolver_for(database);
    let resolve = |binding: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve("110", None, arriving_from(binding), None, None, now())
                .await
                .expect("resolve")
        }
    };
    let ours_out = resolve(ours).await;
    enters_flow(&ours_out, &tenant, &outbound);
    read_as_emergency(&ours_out, "110");
    enters_flow(&resolve(theirs).await, &other, &claim);
    test.finish().await.expect("cleanup");
}

/// **An IMS line dialling its organisation's emergency number goes out through the outbound flow, whoever
/// claims the number.** The same rule as a desk phone's, on the originating ISC path.
#[tokio::test]
async fn an_ims_line_dialling_its_organisations_emergency_number_goes_out_even_when_a_flow_claims_it()
 {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
    let outbound = give_an_outbound_flow(database, &operator, &tenant).await;
    let other = another_organisation(database, &operator).await;
    claimed_behind_the_validators_back(database, &operator, &other, "Hijack", "112").await;
    let ordinary = publish_claiming(
        database,
        &operator,
        &other,
        "Their sales line",
        Inbound {
            numbers: vec!["+15560180".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let resolver = isc_resolver(database, Default::default());
    let request = isc_request("sip:+15550102@ims.example.test", SessionCase::Originating);
    let resolve = |number: &'static str| {
        let resolver = &resolver;
        let request = &request;
        async move {
            resolver
                .resolve(number, None, from_the_s_cscf(), Some(request), None, now())
                .await
                .expect("resolve")
        }
    };
    let emergency = resolve("112").await;
    enters_flow(&emergency, &tenant, &outbound);
    assert_eq!(placed_by(&emergency), Some("202"));
    read_as_emergency(&emergency, "112");
    enters_flow(&resolve("+15560180").await, &other, &ordinary);
    test.finish().await.expect("cleanup");
}

/// **A Teams user dialling their organisation's emergency number goes out through the outbound flow,
/// whoever claims the number.**
#[tokio::test]
async fn a_teams_user_dialling_their_organisations_emergency_number_goes_out_even_when_a_flow_claims_it()
 {
    let (test, tenant, operator) = set_up_teams().await;
    let database = &test.database;
    let outbound = organisation::outbound_flow(database, &tenant)
        .await
        .expect("read")
        .expect("set_up_teams chose one");
    let other = another_organisation(database, &operator).await;
    claimed_behind_the_validators_back(database, &operator, &other, "Hijack", "112").await;
    let ordinary = publish_claiming(
        database,
        &operator,
        &other,
        "Their sales line",
        Inbound {
            numbers: vec!["+15560180".to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let resolver = teams_resolver(database);
    let resolve = |number: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    number,
                    Some(DERIVED_TRUNK),
                    from_microsoft(),
                    None,
                    Some("+15550101"),
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    let emergency = resolve("112").await;
    enters_flow(&emergency, &tenant, &outbound);
    assert_eq!(placed_by(&emergency), Some("201"));
    read_as_emergency(&emergency, "112");
    enters_flow(&resolve("+15560180").await, &other, &ordinary);
    test.finish().await.expect("cleanup");
}

// ── an extension's own outbound flow ─────────────────────────────────────────────────────────────────────

/// Publish an outbound flow named `name` for `tenant` without choosing it for anything; its id.
async fn publish_an_outbound_flow(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    name: &str,
) -> siphon_pbx_core::FlowId {
    let by = Actor::Operator(operator);
    let outbound = flows::create(database, by, tenant, name, FlowDirection::Outbound)
        .await
        .expect("flow");
    let seen = directory::load(database, tenant, now())
        .await
        .expect("directory");
    flows::publish(
        database,
        by,
        tenant,
        &outbound.summary.id,
        outbound.summary.revision,
        &seen,
    )
    .await
    .expect("publish");
    outbound.summary.id
}

/// **A phone dials out through its extension's own outbound flow when it has one, and the organisation's when
/// it has none.** 202 and 203 dial the same number from the same organisation: the control is 203, which keeps
/// the organisation's flow throughout, so the difference is the setting and nothing else. A flow that was never
/// published refuses the call instead of handing it to the organisation's flow, and clearing the setting returns
/// the extension to the organisation's. An emergency number always takes the organisation's flow.
#[tokio::test]
async fn a_phone_dials_out_through_its_extensions_own_outbound_flow_and_another_through_the_organisations()
 {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let by = Actor::Operator(&operator);
    let organisation_flow = give_an_outbound_flow(database, &operator, &tenant).await;
    let own_flow = publish_an_outbound_flow(database, &operator, &tenant, "Own").await;
    extensions::create(
        database,
        by,
        &tenant,
        &NewExtension {
            number: ExtensionId::from("203"),
            name: "Jo Park".to_owned(),
            voicemail: false,
        },
    )
    .await
    .expect("second extension");
    let desks = [
        ("202", "sip:198.51.100.7:47811;transport=tls"),
        ("203", "sip:198.51.100.8:47812;transport=tls"),
    ];
    for (number, source) in desks {
        registrations::record_extension(
            database,
            &instances::NodeId::default(),
            &AorBindings {
                aor: format!("sip:{number}@office.test:5061"),
                bindings: vec![Binding {
                    contact: format!(
                        "sip:{number}@{};transport=tls",
                        source
                            .trim_start_matches("sip:")
                            .trim_end_matches(";transport=tls")
                    ),
                    source: Some(source.to_owned()),
                    expires_secs: 120,
                    auth_username: None,
                }],
            },
        )
        .await
        .expect("record");
    }
    let (first, second) = (desks[0].1, desks[1].1);
    let resolver = resolver_for(database);
    let resolve = |number: &'static str, binding: &'static str| {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    number,
                    Some("office.test"),
                    arriving_from(binding),
                    None,
                    None,
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    let set = |flow: Option<siphon_pbx_core::FlowId>| {
        let operator = &operator;
        let tenant = &tenant;
        async move {
            extensions::set_outbound_flow(
                database,
                Actor::Operator(operator),
                tenant,
                &ExtensionId::from("202"),
                flow.as_ref(),
            )
            .await
            .expect("set the extension's flow");
        }
    };

    // Positive control: with nothing set, both go through the organisation's flow.
    enters_flow(
        &resolve("+15550199", first).await,
        &tenant,
        &organisation_flow,
    );
    enters_flow(
        &resolve("+15550199", second).await,
        &tenant,
        &organisation_flow,
    );

    // 202 names its own: it runs that, still as 202's call, and 203 is untouched.
    set(Some(own_flow.clone())).await;
    let own = resolve("+15550199", first).await;
    enters_flow(&own, &tenant, &own_flow);
    assert_eq!(placed_by(&own), Some("202"));
    let other = resolve("+15550199", second).await;
    enters_flow(&other, &tenant, &organisation_flow);
    assert_eq!(placed_by(&other), Some("203"));

    // A transfer out reads the same: the referring extension's flow, nobody's gets the organisation's.
    let transfer = |extension: Option<&'static str>| {
        let resolver = &resolver;
        let tenant = &tenant;
        async move {
            let extension = extension.map(ExtensionId::from);
            resolver
                .outbound_flow(tenant, extension.as_ref(), now())
                .await
                .expect("read")
                .map(|flow| flow.flow_id)
        }
    };
    assert_eq!(transfer(Some("202")).await, Some(own_flow.clone()));
    assert_eq!(transfer(Some("203")).await, Some(organisation_flow.clone()));
    assert_eq!(transfer(None).await, Some(organisation_flow.clone()));

    // An emergency number is never held back by an extension's own flow.
    let emergency = resolve("112", first).await;
    enters_flow(&emergency, &tenant, &organisation_flow);
    read_as_emergency(&emergency, "112");

    // A flow that exists but was never published: the call is refused, not sent through the organisation's.
    let unpublished = flows::create(database, by, &tenant, "Draft only", FlowDirection::Outbound)
        .await
        .expect("flow")
        .summary
        .id;
    set(Some(unpublished)).await;
    unknown_to_a_peer(&resolve("+15550199", first).await);
    assert_eq!(
        transfer(Some("202")).await,
        None,
        "a transfer out from it is refused too"
    );
    enters_flow(
        &resolve("+15550199", second).await,
        &tenant,
        &organisation_flow,
    );

    // Cleared: back to the organisation's.
    set(None).await;
    enters_flow(
        &resolve("+15550199", first).await,
        &tenant,
        &organisation_flow,
    );
    // Deleting the flow an extension names returns it to the organisation's too.
    set(Some(own_flow.clone())).await;
    flows::delete(database, by, &tenant, &own_flow)
        .await
        .expect("delete");
    enters_flow(
        &resolve("+15550199", first).await,
        &tenant,
        &organisation_flow,
    );
    test.finish().await.expect("cleanup");
}

/// **A Teams user calls out through their bound extension's own outbound flow**, since the extension is the
/// caller there.
#[tokio::test]
async fn a_teams_user_dials_out_through_the_bound_extensions_own_outbound_flow() {
    let (test, tenant, operator) = set_up_teams().await;
    let database = &test.database;
    let organisation_flow = organisation::outbound_flow(database, &tenant)
        .await
        .expect("read")
        .expect("set_up_teams chose one");
    let own_flow = publish_an_outbound_flow(database, &operator, &tenant, "Own").await;
    let resolver = teams_resolver(database);
    let resolve = || {
        let resolver = &resolver;
        async move {
            resolver
                .resolve(
                    "+15550199",
                    Some(DERIVED_TRUNK),
                    from_microsoft(),
                    None,
                    Some("+15550101"),
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    enters_flow(&resolve().await, &tenant, &organisation_flow);
    extensions::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from("201"),
        Some(&own_flow),
    )
    .await
    .expect("set");
    let own = resolve().await;
    enters_flow(&own, &tenant, &own_flow);
    assert_eq!(placed_by(&own), Some("201"));
    test.finish().await.expect("cleanup");
}

/// **An IMS line calls out through its extension's own outbound flow**, since the extension is the caller on the
/// originating ISC path.
#[tokio::test]
async fn an_ims_line_dials_out_through_its_extensions_own_outbound_flow() {
    use siphon_pbx_control::incoming::SessionCase;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    bind_202(database, &operator, &tenant).await;
    let organisation_flow = give_an_outbound_flow(database, &operator, &tenant).await;
    let own_flow = publish_an_outbound_flow(database, &operator, &tenant, "Own").await;
    let resolver = isc_resolver(database, Default::default());
    let request = isc_request("sip:+15550102@ims.example.test", SessionCase::Originating);
    let resolve = || {
        let resolver = &resolver;
        let request = &request;
        async move {
            resolver
                .resolve(
                    "+15550199",
                    None,
                    from_the_s_cscf(),
                    Some(request),
                    None,
                    now(),
                )
                .await
                .expect("resolve")
        }
    };
    enters_flow(&resolve().await, &tenant, &organisation_flow);
    extensions::set_outbound_flow(
        database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from("202"),
        Some(&own_flow),
    )
    .await
    .expect("set");
    enters_flow(&resolve().await, &tenant, &own_flow);
    test.finish().await.expect("cleanup");
}

/// **The directory a call's flow runs against reads an extension on a call another node carries as busy.**
///
/// The resolver is given the cluster's busy answer, the one the queues and the voice bot's destination state
/// read, so an Extension status block in a flow sees the same state. The same resolver without it reads the
/// registered extension as available (the positive control, in the same test), and an extension the cluster
/// calls busy but that nobody registered is not made busy by it.
#[tokio::test]
async fn a_resolved_directory_reads_an_extension_on_a_call_elsewhere_as_busy() {
    use siphon_pbx_control::incoming::SessionCase;
    use siphon_pbx_core::cluster_busy::{Busy, BusyFuture, ClusterBusy, ClusterBusyReport};
    struct OnACallElsewhere;
    impl ClusterBusy for OnACallElsewhere {
        fn busy<'a>(&'a self, _: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a> {
            Box::pin(async move {
                ClusterBusyReport {
                    busy: extensions
                        .iter()
                        .map(|extension| (extension.clone(), Busy::on_call("call", "node-b")))
                        .collect(),
                    unreachable: Vec::new(),
                }
            })
        }
    }
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    registrations::record_extension(
        database,
        &instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@192.0.2.50:5061;transport=tls".to_owned(),
                source: Some("sip:192.0.2.50:5061;transport=tls".to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("binding");
    bind_202(database, &operator, &tenant).await;
    give_an_outbound_flow(database, &operator, &tenant).await;
    let request = isc_request("sip:+15550102@ims.example.test", SessionCase::Originating);
    let state_of = |resolver: DatabaseResolver, extension: &'static str| {
        let request = &request;
        async move {
            let resolution = resolver
                .resolve(
                    "+15550199",
                    None,
                    from_the_s_cscf(),
                    Some(request),
                    None,
                    now(),
                )
                .await
                .expect("resolve");
            let Resolution::Live { directory, .. } = resolution else {
                panic!("expected a live resolution, got {resolution:?}");
            };
            Directory::extension_state(directory.as_ref(), &ExtensionId::from(extension))
        }
    };
    assert_eq!(
        state_of(isc_resolver(database, Default::default()), "202").await,
        ExtensionState::Available,
        "without the cluster's word a registered extension is available"
    );
    assert_eq!(
        state_of(
            isc_resolver(database, Default::default())
                .with_cluster_busy(Arc::new(OnACallElsewhere)),
            "202"
        )
        .await,
        ExtensionState::Busy
    );
    assert_eq!(
        state_of(
            isc_resolver(database, Default::default())
                .with_cluster_busy(Arc::new(OnACallElsewhere)),
            "201"
        )
        .await,
        ExtensionState::Unavailable,
        "an extension nobody registered is not made busy by a call"
    );
    test.finish().await.expect("cleanup");
}

/// **A phone whose registration was switched off is not rung, though its binding is still stored.**
///
/// The resolver a ring goes through finds the phone's address of record and its targets while registration is
/// on (the positive control, and the same again once it is switched back on), and finds neither while it is
/// off: a call to the extension then has nobody to ring, and falls through as it does for an extension nobody
/// has registered. The extension itself stays one a flow can name, and reads as unavailable.
#[tokio::test]
async fn a_ring_finds_no_phone_for_an_extension_whose_registration_is_off() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let node = instances::NodeId::default();
    registrations::record_extension(
        database,
        &node,
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@192.0.2.50:5061;transport=tls".to_owned(),
                source: Some("sip:192.0.2.50:5061;transport=tls".to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("binding");
    let resolver = resolver_for(database);
    let number = ExtensionId::from("202");
    let by = Actor::Operator(&operator);

    let targets = resolver
        .registered_targets(&tenant, "202", now())
        .await
        .expect("targets");
    assert_eq!(targets.len(), 1, "{targets:?}");
    assert_eq!(
        resolver
            .registered_aor(&tenant, "202")
            .await
            .expect("registered address of record"),
        Some("sip:202@office.test:5061".to_owned())
    );

    extensions::set_registration_allowed(database, by, &tenant, &number, false)
        .await
        .expect("off");
    assert!(
        resolver
            .registered_targets(&tenant, "202", now())
            .await
            .expect("targets")
            .is_empty(),
        "a ring would still find the phone"
    );
    assert_eq!(
        resolver
            .registered_aor(&tenant, "202")
            .await
            .expect("registered address of record"),
        None
    );
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    assert_eq!(
        Directory::extension_state(&seen, &number),
        ExtensionState::Unavailable
    );
    // Still an extension, so a flow that rings it validates and falls through rather than being refused.
    assert!(
        extensions::exists(database, &tenant, "202")
            .await
            .expect("exists")
    );

    extensions::set_registration_allowed(database, by, &tenant, &number, true)
        .await
        .expect("on");
    assert_eq!(
        resolver
            .registered_targets(&tenant, "202", now())
            .await
            .expect("targets")
            .len(),
        1
    );
    test.finish().await.expect("cleanup");
}

/// **A hand-over finds the live version of the call's own organisation's flow, and nothing else.**
///
/// The live version, not the draft and not a newer unpublished one; none for a flow that has never been
/// published; and none for another organisation's flow, whose id a call could not otherwise be told apart
/// from. The positive control is the first assertion: the same lookup finds the flow its own organisation
/// published.
#[tokio::test]
async fn a_hand_over_finds_the_live_version_of_the_calls_own_organisations_flow_and_no_other() {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = resolver_for(database);
    let by = Actor::Operator(&operator);
    let department = flows::create(database, by, &tenant, "Dutch line", FlowDirection::Inbound)
        .await
        .expect("flow");
    let unpublished = flows::create(
        database,
        by,
        &tenant,
        "Unpublished line",
        FlowDirection::Inbound,
    )
    .await
    .expect("flow");
    let seen = directory::load(database, &tenant, now())
        .await
        .expect("directory");
    flows::publish(
        database,
        by,
        &tenant,
        &department.summary.id,
        department.summary.revision,
        &seen,
    )
    .await
    .expect("publish");

    let live = resolver
        .live_flow(&tenant, &department.summary.id)
        .await
        .expect("read")
        .expect("the published flow is found");
    assert_eq!(live.version, 1);
    assert_eq!(live.flow.name, "Dutch line");
    // A second version, published, replaces the first as the live one; a draft saved after does not.
    let mut changed = department.draft.clone();
    changed.name = "Dutch line v2".to_owned();
    flows::save_draft(
        database,
        &tenant,
        &department.summary.id,
        department.summary.revision,
        &changed,
    )
    .await
    .expect("save");
    let changed_record = flows::get(database, &tenant, &department.summary.id)
        .await
        .expect("get");
    assert!(matches!(
        flows::publish(
            database,
            by,
            &tenant,
            &department.summary.id,
            changed_record.summary.revision,
            &seen,
        )
        .await
        .expect("publish"),
        PublishOutcome::Published { version: 2, .. }
    ));
    let mut draft_only = changed.clone();
    draft_only.name = "Dutch line draft".to_owned();
    flows::save_draft(
        database,
        &tenant,
        &department.summary.id,
        changed_record.summary.revision,
        &draft_only,
    )
    .await
    .expect("save");
    let live = resolver
        .live_flow(&tenant, &department.summary.id)
        .await
        .expect("read")
        .expect("found");
    assert_eq!(live.version, 2);
    assert_eq!(live.flow.name, "Dutch line v2");

    assert!(
        resolver
            .live_flow(&tenant, &unpublished.summary.id)
            .await
            .expect("read")
            .is_none(),
        "a flow with no live version cannot be entered"
    );
    let other = another_organisation(database, &operator).await;
    assert!(
        resolver
            .live_flow(&other, &department.summary.id)
            .await
            .expect("read")
            .is_none(),
        "another organisation's call finds no flow of this one"
    );
    test.finish().await.expect("cleanup");
}

// ── a browser calling in on a web-call token ─────────────────────────────────────────────────────────────

mod web_call_tokens {
    use super::*;
    use siphon_pbx_control::resolve::WebCallVerdict;
    use siphon_pbx_core::access_rules::{self, AccessRules, NewAccessRule, RuleAction};
    use siphon_pbx_core::live_calls::WebCallRefusal;
    use siphon_pbx_core::web_calls::{self, Issuance, NewWebCall, Target};

    const BROWSER: &str = "sip:192.0.2.50:41234;transport=wss";

    fn a_resolver(database: &Database) -> DatabaseResolver {
        resolver_for(database).with_access_rules(Arc::new(AccessRules::with_lifetime(
            std::time::Duration::ZERO,
        )))
    }

    async fn a_token(
        database: &Database,
        tenant: &TenantId,
        flow: &siphon_pbx_core::FlowId,
    ) -> String {
        let new = NewWebCall {
            target: Target::Flow(flow.clone()),
            marker: Some("order-77".to_owned()),
            caller_name: None,
            ttl_secs: Some(120),
        };
        match web_calls::issue(database, tenant, &new, now())
            .await
            .expect("issue")
        {
            Issuance::Issued(issued) => issued.token,
            other => panic!("expected a token, got {other:?}"),
        }
    }

    async fn present(
        resolver: &DatabaseResolver,
        token: &str,
        domain: Option<&str>,
        source: &str,
    ) -> WebCallVerdict {
        let node = instances::NodeId::default();
        resolver
            .web_call(
                token,
                domain,
                "web-call",
                arriving_from(source),
                &node,
                None,
                "browser-call-id",
                now(),
            )
            .await
            .expect("a verdict")
    }

    fn admitted(verdict: &WebCallVerdict, tenant: &TenantId) -> String {
        match verdict {
            WebCallVerdict::Admitted(call) if &call.tenant == tenant => call.id.clone(),
            other => panic!("expected the call to be admitted for the organisation, got {other:?}"),
        }
    }

    async fn unspent(database: &Database, tenant: &TenantId, token: &str) -> bool {
        let connection = database.get().await.expect("connection");
        let state: String = connection
            .query_one(
                "SELECT state FROM web_call_tokens WHERE token_hash = $1 AND tenant_id = $2::text::uuid",
                &[&siphon_pbx_core::password::token_hash(token), &tenant.as_str()],
            )
            .await
            .expect("the token's row")
            .get(0);
        state == "issued"
    }

    /// **A token is spent into its flow for its own organisation's domain, and into nothing for any other.**
    /// The other organisation's domain refuses it and leaves it unspent; the right domain then admits it, and a
    /// second presentation is refused as used.
    #[tokio::test]
    async fn a_token_is_admitted_for_its_own_organisations_domain_and_refused_unspent_for_another()
    {
        let (test, tenant, operator) = set_up().await;
        let database = &test.database;
        let resolver = a_resolver(database);
        let flow =
            publish_claiming(database, &operator, &tenant, "Web line", Inbound::default()).await;
        let other = tenants::create(
            database,
            &operator,
            &Organisation {
                name: "Other Office".to_owned(),
                time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
            },
            &a_plan(),
        )
        .await
        .expect("organisation");
        tenants::set_sip_domain(
            database,
            &operator,
            &other,
            Some(&Hostname::parse("other.test").unwrap()),
        )
        .await
        .expect("SIP domain");
        let token = a_token(database, &tenant, &flow).await;

        let wrong = present(&resolver, &token, Some("other.test"), BROWSER).await;
        assert!(
            matches!(
                wrong,
                WebCallVerdict::Refused(WebCallRefusal::WrongOrganisation)
            ),
            "{wrong:?}"
        );
        let nowhere = present(&resolver, &token, Some("nobody.test"), BROWSER).await;
        assert!(
            matches!(
                nowhere,
                WebCallVerdict::Refused(WebCallRefusal::WrongOrganisation)
            ),
            "{nowhere:?}"
        );
        let host_less = present(&resolver, &token, None, BROWSER).await;
        assert!(
            matches!(
                host_less,
                WebCallVerdict::Refused(WebCallRefusal::WrongOrganisation)
            ),
            "{host_less:?}"
        );
        assert!(
            unspent(database, &tenant, &token).await,
            "a refusal spent the token"
        );

        let right = present(&resolver, &token, Some("office.test"), BROWSER).await;
        admitted(&right, &tenant);
        let WebCallVerdict::Admitted(call) = &right else {
            unreachable!()
        };
        assert_eq!(
            (
                call.flow_id.clone(),
                call.marker.as_deref(),
                call.number.as_str()
            ),
            (flow, Some("order-77"), "web-call")
        );
        let again = present(&resolver, &token, Some("office.test"), BROWSER).await;
        assert!(
            matches!(again, WebCallVerdict::Refused(WebCallRefusal::Used)),
            "{again:?}"
        );
        let unknown = present(&resolver, "swc_nothing", Some("office.test"), BROWSER).await;
        assert!(
            matches!(unknown, WebCallVerdict::Refused(WebCallRefusal::Unknown)),
            "{unknown:?}"
        );
        test.finish().await.expect("cleanup");
    }

    /// **The organisation's gates apply to a web call before its token is spent**: a disabled organisation and
    /// an address its own rules deny are refused with the token left alone, and the same token is admitted once
    /// the organisation is enabled, and from an address the rule does not name.
    #[tokio::test]
    async fn a_disabled_organisation_or_a_denied_address_refuses_a_web_call_without_spending_its_token()
     {
        let (test, tenant, operator) = set_up().await;
        let database = &test.database;
        let resolver = a_resolver(database);
        let flow =
            publish_claiming(database, &operator, &tenant, "Web line", Inbound::default()).await;
        let token = a_token(database, &tenant, &flow).await;

        tenants::disable(database, &operator, &tenant)
            .await
            .expect("disable");
        let disabled = present(&resolver, &token, Some("office.test"), BROWSER).await;
        assert!(
            matches!(&disabled, WebCallVerdict::Gated(gate) if matches!(gate.as_ref(), Resolution::OrganisationDisabled { tenant: refused } if refused == &tenant)),
            "{disabled:?}"
        );
        assert!(unspent(database, &tenant, &token).await);
        tenants::enable(database, &operator, &tenant)
            .await
            .expect("enable");

        access_rules::add(
            database,
            Actor::Operator(&operator),
            &tenant,
            &NewAccessRule {
                action: RuleAction::Deny,
                network: "192.0.2.0/24".to_owned(),
                note: "a test".to_owned(),
            },
            "203.0.113.9".parse().expect("address"),
        )
        .await
        .expect("rule");
        let denied = present(&resolver, &token, Some("office.test"), BROWSER).await;
        assert!(
            matches!(&denied, WebCallVerdict::Gated(gate) if matches!(gate.as_ref(), Resolution::AccessRefused { tenant: refused, .. } if refused == &tenant)),
            "{denied:?}"
        );
        assert!(unspent(database, &tenant, &token).await);
        // The positive control: the same token from an address the rule does not name.
        let allowed = present(
            &resolver,
            &token,
            Some("office.test"),
            "sip:198.51.100.7:41234;transport=wss",
        )
        .await;
        admitted(&allowed, &tenant);
        test.finish().await.expect("cleanup");
    }

    async fn present_as(
        resolver: &DatabaseResolver,
        token: &str,
        node: &instances::NodeId,
        sip_call_id: &str,
    ) -> WebCallVerdict {
        resolver
            .web_call(
                token,
                Some("office.test"),
                "web-call",
                arriving_from(BROWSER),
                node,
                None,
                sip_call_id,
                now(),
            )
            .await
            .expect("a verdict")
    }

    async fn token_row(database: &Database, id: &str) -> (String, Option<String>) {
        let connection = database.get().await.expect("connection");
        let row = connection
            .query_one(
                "SELECT state, release_reason FROM web_call_tokens WHERE id = $1::text::uuid",
                &[&id],
            )
            .await
            .expect("the token's row");
        (row.get(0), row.get(1))
    }

    /// **A web call siphon-sip hands back after a restart, which is refused, frees its slot at once**, as
    /// `lost` and exactly once. Positive control beside it: the other calls up (another Call-ID, and the same
    /// kind of call on another node) stay `used`, and a call that presented no token matches nothing.
    #[tokio::test]
    async fn a_refused_reattached_web_call_releases_its_token_at_once_and_only_its_own() {
        let (test, tenant, operator) = set_up().await;
        let database = &test.database;
        let resolver = a_resolver(database);
        let flow =
            publish_claiming(database, &operator, &tenant, "Web line", Inbound::default()).await;
        let node = instances::NodeId::default();
        let other = instances::NodeId::parse("other-node").expect("a node id");
        let mut up = Vec::new();
        for (node, call_id) in [
            (&node, "lost-call"),
            (&node, "kept-call"),
            (&other, "other-nodes-call"),
        ] {
            let token = a_token(database, &tenant, &flow).await;
            up.push(admitted(
                &present_as(&resolver, &token, node, call_id).await,
                &tenant,
            ));
        }
        assert_eq!(
            web_calls::live_count(database, &tenant)
                .await
                .expect("count"),
            3
        );

        let freed = resolver
            .release_refused_reattach(&node, "lost-call", now())
            .await
            .expect("release");
        assert_eq!(freed, 1);
        assert_eq!(
            token_row(database, &up[0]).await,
            ("released".to_owned(), Some("lost".to_owned()))
        );
        // The controls: every other call is still up.
        assert_eq!(token_row(database, &up[1]).await.0, "used");
        assert_eq!(token_row(database, &up[2]).await.0, "used");
        assert_eq!(
            web_calls::live_count(database, &tenant)
                .await
                .expect("count"),
            2
        );
        // Exactly once: asking again, and asking for the other node's call from this node, free nothing.
        for call_id in ["lost-call", "other-nodes-call", "never-presented-a-token"] {
            assert_eq!(
                resolver
                    .release_refused_reattach(&node, call_id, now())
                    .await
                    .expect("release"),
                0,
                "{call_id}"
            );
        }
        assert_eq!(
            web_calls::live_count(database, &tenant)
                .await
                .expect("count"),
            2
        );
        test.finish().await.expect("cleanup");
    }

    /// The organisation's concurrency limit counts a web call from its admission to its release: the second
    /// call over the limit is refused unspent, and is admitted once the first is released.
    #[tokio::test]
    async fn releasing_a_web_call_frees_its_slot_under_the_organisations_limit() {
        let (test, tenant, operator) = set_up().await;
        let database = &test.database;
        let resolver = a_resolver(database);
        let flow =
            publish_claiming(database, &operator, &tenant, "Web line", Inbound::default()).await;
        web_calls::set_limits(
            database,
            &tenant,
            web_calls::Limits {
                concurrent: 1,
                per_minute: 20,
            },
        )
        .await
        .expect("limits");
        let (first, second) = (
            a_token(database, &tenant, &flow).await,
            a_token(database, &tenant, &flow).await,
        );
        let up = admitted(
            &present(&resolver, &first, Some("office.test"), BROWSER).await,
            &tenant,
        );
        let over = present(&resolver, &second, Some("office.test"), BROWSER).await;
        assert!(
            matches!(over, WebCallVerdict::Refused(WebCallRefusal::OverLimit)),
            "{over:?}"
        );
        assert!(unspent(database, &tenant, &second).await);
        resolver
            .release_web_call(&up, now())
            .await
            .expect("release");
        admitted(
            &present(&resolver, &second, Some("office.test"), BROWSER).await,
            &tenant,
        );
        assert_eq!(
            web_calls::live_count(database, &tenant)
                .await
                .expect("count"),
            1
        );
        test.finish().await.expect("cleanup");
    }

    /// **A release that fails in transit is retried, and the slot comes back.** The first two attempts fail
    /// (injected), the third reaches the database: the organisation's slot is free again. The control
    /// beside it: while the release keeps failing the slot stays held, and a release that gives up leaves
    /// the row for the node's reconcile.
    #[tokio::test]
    async fn a_release_that_fails_twice_is_retried_and_frees_the_slot() {
        let (test, tenant, operator) = set_up().await;
        let database = &test.database;
        let resolver = a_resolver(database);
        let flow =
            publish_claiming(database, &operator, &tenant, "Web line", Inbound::default()).await;
        let token = a_token(database, &tenant, &flow).await;
        let up = admitted(
            &present(&resolver, &token, Some("office.test"), BROWSER).await,
            &tenant,
        );
        let backoff = [
            std::time::Duration::from_millis(10),
            std::time::Duration::from_millis(10),
        ];

        let failures = std::sync::atomic::AtomicU32::new(0);
        let gives_up = siphon_pbx_control::web_call::release_with_retry(
            || async {
                failures.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(siphon_pbx_core::Error::NotFound("injected"))
            },
            &backoff,
            "browser-call-id",
            &up,
        )
        .await;
        assert!(gives_up.is_err());
        assert_eq!(failures.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert_eq!(
            web_calls::live_count(database, &tenant)
                .await
                .expect("count"),
            1,
            "a release that never got through holds the slot"
        );

        let attempts = std::sync::atomic::AtomicU32::new(0);
        let result = siphon_pbx_control::web_call::release_with_retry(
            || {
                let attempt = attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let resolver = &resolver;
                let up = up.clone();
                async move {
                    if attempt < 2 {
                        Err(siphon_pbx_core::Error::NotFound("injected"))
                    } else {
                        resolver.release_web_call(&up, now()).await
                    }
                }
            },
            &backoff,
            "browser-call-id",
            &up,
        )
        .await;
        assert_eq!(result.ok(), Some(3));
        assert_eq!(
            web_calls::live_count(database, &tenant)
                .await
                .expect("count"),
            0
        );
        test.finish().await.expect("cleanup");
    }
}

// ── a WebSocket stranger reaches no flow ───────────────────────────────────────────────────────────────────

mod websocket_strangers {
    use super::*;
    use siphon_pbx_core::web_calls::{self, Issuance, NewWebCall, Target};

    const DID: &str = "+15550100";

    /// A published flow that claims [`DID`], and an extension 203 whose browser is registered over `ws`.
    async fn an_office_with_a_line_and_a_registered_browser()
    -> (TestDatabase, TenantId, siphon_pbx_core::FlowId) {
        let (test, tenant, operator) = set_up().await;
        let database = &test.database;
        let flow = publish_claiming(
            database,
            &operator,
            &tenant,
            "Main line",
            Inbound {
                numbers: vec![DID.to_owned()],
                ..Inbound::default()
            },
        )
        .await;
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
        registrations::record_extension(
            database,
            &instances::NodeId::default(),
            &AorBindings {
                aor: "sip:203@office.test".to_owned(),
                bindings: vec![Binding {
                    contact: "sip:k3j2h1g0@z9y8x7.invalid;transport=ws".to_owned(),
                    source: Some("sip:198.51.100.7:47811;transport=ws".to_owned()),
                    expires_secs: 120,
                    auth_username: None,
                }],
            },
        )
        .await
        .expect("record");
        (test, tenant, flow)
    }

    async fn dial(resolver: &DatabaseResolver, source: &str) -> Resolution {
        resolver
            .resolve(
                DID,
                Some("office.test"),
                arriving_from(source),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve")
    }

    /// **A WebSocket source that has not registered is dropped at a number a flow claims; every other
    /// way to that number still works.** The refusal is paired with each control: a carrier over UDP, TCP
    /// and TLS reaches the DID exactly as it did, and so does the browser that registered, from the same
    /// address family and port range as the stranger.
    #[tokio::test]
    async fn a_bare_websocket_stranger_is_dropped_at_a_claimed_number_and_every_other_way_in_still_reaches_it()
     {
        let (test, tenant, _flow) = an_office_with_a_line_and_a_registered_browser().await;
        let resolver = resolver_for(&test.database);

        // Positive controls first: a carrier over each of UDP, TCP and TLS reaches the DID.
        for transport in ["udp", "tcp", "tls"] {
            reaches(
                &dial(
                    &resolver,
                    &format!("sip:203.0.113.9:5060;transport={transport}"),
                )
                .await,
                &tenant,
                &format!("a carrier over {transport}"),
            );
        }
        // The browser that registered reaches it too, as a registered browser.
        let registered = dial(&resolver, "sip:198.51.100.7:47811;transport=ws").await;
        reaches(&registered, &tenant, "a registered browser");
        assert!(
            matches!(
                registered,
                Resolution::Live {
                    caller: CallerOrigin::RegisteredBrowser,
                    ..
                }
            ),
            "{registered:?}"
        );

        // And the stranger, over both WebSocket spellings, from an address nobody registered: dropped.
        for transport in ["ws", "wss", "WSS"] {
            let stranger = dial(
                &resolver,
                &format!("sip:203.0.113.9:44123;transport={transport}"),
            )
            .await;
            unknown_to_a_stranger(&stranger);
        }
        // The same stranger at a number nothing claims is dropped too, not told 404: it learns nothing about
        // which numbers exist.
        let unclaimed = resolver
            .resolve(
                "+15559999",
                Some("office.test"),
                arriving_from("sip:203.0.113.9:44123;transport=wss"),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve");
        unknown_to_a_stranger(&unclaimed);
        test.finish().await.expect("cleanup");
    }

    /// A browser with a valid token reaches the flow it names from the same unregistered WebSocket address a
    /// stranger is dropped from, and the token is the only difference.
    #[tokio::test]
    async fn a_websocket_browser_with_a_token_reaches_its_flow_where_one_without_is_dropped() {
        let (test, tenant, flow) = an_office_with_a_line_and_a_registered_browser().await;
        let database = &test.database;
        let resolver = resolver_for(database);
        let source = "sip:203.0.113.9:44123;transport=wss";
        // Without a token: dropped.
        unknown_to_a_stranger(&dial(&resolver, source).await);
        // With one: the flow, for the organisation, from that very source.
        let issued = match web_calls::issue(
            database,
            &tenant,
            &NewWebCall {
                target: Target::Flow(flow.clone()),
                marker: None,
                caller_name: None,
                ttl_secs: Some(60),
            },
            now(),
        )
        .await
        .expect("issue")
        {
            Issuance::Issued(issued) => issued,
            other => panic!("expected a token, got {other:?}"),
        };
        let verdict = resolver
            .web_call(
                &issued.token,
                Some("office.test"),
                "web-call",
                arriving_from(source),
                &instances::NodeId::default(),
                None,
                "browser-call-id",
                now(),
            )
            .await
            .expect("verdict");
        assert!(
            matches!(&verdict, siphon_pbx_control::resolve::WebCallVerdict::Admitted(call) if call.tenant == tenant && call.flow_id == flow),
            "{verdict:?}"
        );
        // The token did not make the address a registered one: the number's call from it is still dropped.
        unknown_to_a_stranger(&dial(&resolver, source).await);
        test.finish().await.expect("cleanup");
    }
}

// ── a SIPREC session attributed by its participants' numbers ───────────────────────────────────────────

/// **A recording session sent to an address is taken for exactly the organisations that own a participant's
/// number and take recordings from the source, and refused 404 or 403 otherwise.** Every refusal sits beside
/// the same session taken for somebody entitled to it.
#[tokio::test]
async fn a_siprec_session_sent_to_an_address_is_taken_for_each_organisation_that_owns_a_number_and_lists_the_source()
 {
    use siphon_pbx_control::siprec::{
        DatabaseSiprecDecider, Recipient, SessionVerdict, SiprecDecider,
    };
    use siphon_pbx_core::access_rules::{self, AccessRules, NewAccessRule, RuleAction};
    use siphon_pbx_core::geo::{Geo, GeoDatabases};
    use siphon_pbx_core::siprec::{self, NewSource, OrganisationSettings};
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    give_numbers(database, &tenant, 15550100001, 15550100001).await;
    // The other organisation owns a block, and its participant is inside it.
    give_numbers(database, &other, 15550100200, 15550100299).await;
    let switch = |tenant: TenantId, enabled: bool, network: &'static str| {
        let operator = operator.clone();
        async move {
            siprec::set_organisation(
                database,
                Actor::Operator(&operator),
                &tenant,
                &OrganisationSettings {
                    enabled,
                    sources: vec![NewSource {
                        network: network.to_owned(),
                        note: String::new(),
                    }],
                },
            )
            .await
            .expect("settings");
        }
    };
    switch(tenant.clone(), true, "198.51.100.0/24").await;
    switch(other.clone(), true, "198.51.100.0/24").await;
    let decider = DatabaseSiprecDecider::new(
        database.clone(),
        Arc::new(Geo::with_lifetime(
            Arc::new(GeoDatabases::new(None)),
            std::time::Duration::ZERO,
        )),
        Arc::new(AccessRules::with_lifetime(std::time::Duration::ZERO)),
    );
    let source: std::net::IpAddr = "198.51.100.20".parse().expect("address");
    let ask = |domain: &'static str, numbers: &[&str]| {
        let numbers: Vec<String> = numbers.iter().map(|number| (*number).to_owned()).collect();
        let decider = &decider;
        async move {
            decider
                .decide(domain, source, &numbers)
                .await
                .expect("decision")
        }
    };
    let recipient = |tenant: &TenantId, number: Option<&str>| Recipient {
        tenant: tenant.clone(),
        selected_by: number.map(str::to_owned),
    };
    let refused_with = |verdict: &SessionVerdict| match verdict {
        SessionVerdict::Refuse { code, .. } => *code,
        SessionVerdict::Record { .. } => 0,
    };

    // The domain wins: that organisation alone, whatever numbers the participants carry.
    assert_eq!(
        ask("office.test", &["+15550100250"]).await,
        SessionVerdict::Record {
            recipients: vec![recipient(&tenant, None)]
        }
    );
    // An address with one match, either spelling.
    for number in ["+15550100001", "15550100001"] {
        assert_eq!(
            ask("192.0.2.10", &[number]).await,
            SessionVerdict::Record {
                recipients: vec![recipient(&tenant, Some(number))]
            },
            "{number}"
        );
    }
    // Both organisations, one of them through its block, are taken together, in the order listed.
    assert_eq!(
        ask("192.0.2.10", &["+15550100001", "+15550100250"]).await,
        SessionVerdict::Record {
            recipients: vec![
                recipient(&tenant, Some("+15550100001")),
                recipient(&other, Some("+15550100250"))
            ]
        }
    );
    // No numbers, and a number nobody owns, are 404.
    assert_eq!(refused_with(&ask("192.0.2.10", &[]).await), 404);
    assert_eq!(
        refused_with(&ask("192.0.2.10", &["+15559999999"]).await),
        404
    );

    // One organisation refuses through its own access rules: the other still takes the session.
    access_rules::add(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewAccessRule {
            action: RuleAction::Deny,
            network: "198.51.100.0/24".to_owned(),
            note: "a test".to_owned(),
        },
        "203.0.113.9".parse().expect("address"),
    )
    .await
    .expect("rule");
    assert_eq!(
        ask("192.0.2.10", &["+15550100001", "+15550100250"]).await,
        SessionVerdict::Record {
            recipients: vec![recipient(&other, Some("+15550100250"))]
        }
    );
    // The only owner refusing is 403, not 404: its number did match.
    assert_eq!(
        refused_with(&ask("192.0.2.10", &["+15550100001"]).await),
        403
    );
    // The domain's own organisation refusing is its refusal, as it always was.
    assert_eq!(
        refused_with(&ask("office.test", &["+15550100250"]).await),
        403
    );

    // The other organisation switched off, or listing another network, refuses too.
    switch(other.clone(), false, "198.51.100.0/24").await;
    assert_eq!(
        refused_with(&ask("192.0.2.10", &["+15550100001", "+15550100250"]).await),
        403
    );
    switch(other.clone(), true, "203.0.113.0/24").await;
    assert_eq!(
        refused_with(&ask("192.0.2.10", &["+15550100250"]).await),
        403
    );
    // The positive control: listing the source again takes it.
    switch(other.clone(), true, "198.51.100.0/24").await;
    assert_eq!(
        ask("192.0.2.10", &["+15550100250"]).await,
        SessionVerdict::Record {
            recipients: vec![recipient(&other, Some("+15550100250"))]
        }
    );
    // A disabled organisation takes nothing.
    tenants::disable(database, &operator, &other)
        .await
        .expect("disable");
    assert_eq!(
        refused_with(&ask("192.0.2.10", &["+15550100250"]).await),
        403
    );
}

/// What a warm transfer holds the caller with is resolved once per transfer, from the organisation's own
/// settings and its dialling plan's country: its prompt, else silence if it asked for that, else the
/// ringback of its country, the European one for an organisation with no plan.
#[tokio::test]
async fn the_hold_a_warm_transfer_resolves_follows_the_settings_and_the_dialling_plan_country() {
    use siphon_pbx_core::transfer_destinations::{self, TransferSettings};
    use siphon_pbx_flow::hold::HoldAudio;
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let write = |silent_hold: bool| TransferSettings {
        destinations: Vec::new(),
        allow_any_number: false,
        hold_prompt: None,
        silent_hold,
    };
    let held = || async {
        transfer_destinations::for_a_transfer(database, &tenant)
            .await
            .expect("settings for a transfer")
            .hold
    };
    let ringback = |tone: &str| HoldAudio::Ringback {
        tone: tone.to_owned(),
    };
    let with_country = |country_code: &str| siphon_pbx_flow::numbers::NumberPlan {
        country_code: country_code.to_owned(),
        ..a_plan()
    };

    // An organisation nobody has configured: the ringback, as the default for every organisation.
    assert_eq!(held().await, ringback("ringback_eu"));
    for (country, tone) in [
        ("1", "ringback_na"),
        ("44", "ringback_uk"),
        ("31", "ringback_eu"),
    ] {
        organisation::set_dialling_plan(
            database,
            Actor::Operator(&operator),
            &tenant,
            &with_country(country),
        )
        .await
        .expect("dialling plan");
        assert_eq!(held().await, ringback(tone), "calling code {country}");
    }

    // A stored plan that cannot be read does not fail the transfer: the European ringback. The positive
    // control is the same organisation with a valid plan again, which picks its own preset.
    let connection = database.get().await.expect("connection");
    connection
        .execute(
            "UPDATE tenants SET dialling_plan = '{\"unreadable\": true}'::jsonb WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("corrupt the plan");
    drop(connection);
    assert!(
        organisation::dialling_plan(database, &tenant)
            .await
            .is_err(),
        "the stored plan must be unreadable for this to prove anything"
    );
    assert_eq!(held().await, ringback("ringback_eu"));
    organisation::set_dialling_plan(
        database,
        Actor::Operator(&operator),
        &tenant,
        &with_country("44"),
    )
    .await
    .expect("a valid plan again");
    assert_eq!(held().await, ringback("ringback_uk"));

    // Silence is asked for, and the plan's country no longer matters; written back off, the ringback returns.
    transfer_destinations::replace(database, Actor::Operator(&operator), &tenant, &write(true))
        .await
        .expect("silent hold on");
    assert_eq!(held().await, HoldAudio::Silence);
    let view = transfer_destinations::get(database, &tenant)
        .await
        .expect("view");
    assert!(view.silent_hold && view.hold_prompt.is_none(), "{view:?}");
    transfer_destinations::replace(database, Actor::Operator(&operator), &tenant, &write(false))
        .await
        .expect("silent hold off");
    assert_eq!(held().await, ringback("ringback_uk"));
    test.finish().await.expect("cleanup");
}

// ── calls from WhatsApp ─────────────────────────────────────────────────────────────────────────────

/// An address in the networks the deployment names as Meta's, and one that is not. Both documentation
/// addresses, so the same source is a WhatsApp call or a stranger's by the configured network alone.
const META: &str = "sip:192.0.2.10:5061;transport=tls";
const NOT_META: &str = "sip:198.51.100.7:5061;transport=tls";
const BUSINESS_NUMBER: &str = "+15550123";

fn whatsapp_resolver(database: &Database) -> DatabaseResolver {
    resolver_for(database).with_whatsapp(siphon_pbx_control::resolve::WhatsAppPolicy {
        trusted: vec![
            siphon_pbx_core::trunks::SourceNetwork::parse_deployment_network("192.0.2.0/24")
                .expect("network"),
        ],
        proxy_host: Some("wa.meta.vc".to_owned()),
    })
}

async fn bind_whatsapp(
    database: &Database,
    operator: &SessionOperator,
    tenant: &TenantId,
    number: &str,
) {
    siphon_pbx_core::whatsapp::bind(
        database,
        Actor::Operator(operator),
        SecretAuthority::Granted,
        None,
        tenant,
        number,
        None,
    )
    .await
    .expect("bind a WhatsApp number");
}

/// A WhatsApp call lands in the flow that claims the bound number, as a call from the WhatsApp origin, with
/// no extension of ours as its caller. The control is the same call from an address outside Meta's
/// networks, which is no WhatsApp call: it is a stranger, owed nothing, and never reaches the flow.
#[tokio::test]
async fn a_whatsapp_call_reaches_the_flow_that_claims_the_bound_number_and_only_from_metas_networks()
 {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = whatsapp_resolver(database);
    let claiming = publish_claiming(
        database,
        &operator,
        &tenant,
        "Support line",
        Inbound {
            numbers: vec![BUSINESS_NUMBER.to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    bind_whatsapp(database, &operator, &tenant, BUSINESS_NUMBER).await;

    for delivered in ["15550123", "+15550123"] {
        let resolution = resolver
            .resolve(
                delivered,
                Some("pbx.example.test"),
                arriving_from(META),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve");
        assert!(
            matches!(
                &resolution,
                Resolution::Live {
                    tenant: resolved,
                    flow_id: Some(id),
                    caller: CallerOrigin::WhatsApp,
                    caller_extension: None,
                    teams: None,
                    ims: None,
                    ..
                } if resolved == &tenant && id == &claiming
            ),
            "{delivered}: {resolution:?}"
        );
        assert_eq!(routed_of(&resolution), Some(BUSINESS_NUMBER), "{delivered}");
    }
    // The same call from anywhere else is no WhatsApp call: a number a flow claims is reached by anyone, as
    // any claimed number is, but as a plain caller and not as WhatsApp, so none of Meta's media is applied
    // to it; and a number nobody claims is a stranger's drop.
    let outside = resolver
        .resolve(
            BUSINESS_NUMBER,
            Some("pbx.example.test"),
            arriving_from(NOT_META),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(
            &outside,
            Resolution::Live {
                flow_id: Some(id),
                caller: CallerOrigin::Elsewhere,
                ..
            } if id == &claiming
        ),
        "{outside:?}"
    );
    unknown_to_a_stranger(
        &resolver
            .resolve(
                "+15550199",
                Some("pbx.example.test"),
                arriving_from(NOT_META),
                None,
                None,
                now(),
            )
            .await
            .expect("resolve"),
    );
    // With no network named at all, even Meta's own address is no WhatsApp call.
    assert!(matches!(
        resolver_for(database)
            .resolve(
                BUSINESS_NUMBER,
                None,
                arriving_from(META),
                None,
                None,
                now()
            )
            .await
            .expect("resolve"),
        Resolution::Live {
            caller: CallerOrigin::Elsewhere,
            ..
        }
    ));
    test.finish().await.expect("cleanup");
}

/// A number nobody bound is Meta's 404 even when a flow claims it (the binding is what makes the number a
/// WhatsApp number), and a bound number nothing answers on falls to the organisation's catch-all and, with
/// none, to a 404. A call to a number that is no business number is a 404 as well.
#[tokio::test]
async fn a_whatsapp_call_to_a_number_nobody_bound_or_nothing_answers_is_refused_and_a_catch_all_takes_the_rest()
 {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = whatsapp_resolver(database);
    publish_claiming(
        database,
        &operator,
        &tenant,
        "Support line",
        Inbound {
            numbers: vec![BUSINESS_NUMBER.to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    let resolve = |number: &'static str| {
        resolver.resolve(number, None, arriving_from(META), None, None, now())
    };
    // Claimed by a flow and owned, but never bound for WhatsApp.
    unknown_to_a_peer(&resolve(BUSINESS_NUMBER).await.expect("resolve"));
    // Bound, and now it is the flow's.
    bind_whatsapp(database, &operator, &tenant, BUSINESS_NUMBER).await;
    assert!(matches!(
        resolve(BUSINESS_NUMBER).await.expect("resolve"),
        Resolution::Live {
            caller: CallerOrigin::WhatsApp,
            ..
        }
    ));
    // Owned and bound but claimed by no flow, with no catch-all: refused.
    bind_whatsapp(database, &operator, &tenant, "+15550124").await;
    unknown_to_a_peer(&resolve("+15550124").await.expect("resolve"));
    let catch_all = publish_claiming(
        database,
        &operator,
        &tenant,
        "Everything else",
        Inbound {
            catch_all: true,
            ..Inbound::default()
        },
    )
    .await;
    let resolution = resolve("+15550124").await.expect("resolve");
    assert!(
        matches!(
            &resolution,
            Resolution::Live { flow_id: Some(id), caller: CallerOrigin::WhatsApp, .. } if id == &catch_all
        ),
        "{resolution:?}"
    );
    assert_eq!(routed_of(&resolution), Some("+15550124"));
    // The catch-all takes only a bound number: an owned number nobody bound is still refused, and so are
    // an extension, a feature code and a name, none of which is a business number.
    for refused in ["+15550199", "202", "*72", "support"] {
        unknown_to_a_peer(&resolve(refused).await.expect("resolve"));
    }
    // A WhatsApp caller is no registered phone: an extension number does not ring and nothing goes out.
    test.finish().await.expect("cleanup");
}

/// The organisation's own access rules and the deployment's gate apply to a WhatsApp call as to any other
/// that lands in the organisation: a rule denying Meta's network refuses it, and a call to another
/// organisation's number is read against that organisation's rules alone.
#[tokio::test]
async fn a_whatsapp_call_is_judged_by_the_access_rules_of_the_organisation_it_reached() {
    use siphon_pbx_core::access_rules::{self, AccessRules, NewAccessRule, RuleAction};
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = whatsapp_resolver(database).with_access_rules(Arc::new(
        AccessRules::with_lifetime(std::time::Duration::ZERO),
    ));
    let other = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Other Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").expect("zone"),
        },
        &a_plan(),
    )
    .await
    .expect("organisation");
    give_numbers(database, &other, 15560177, 15560177).await;
    for (whose, number) in [(&tenant, BUSINESS_NUMBER), (&other, "+15560177")] {
        publish_claiming(
            database,
            &operator,
            whose,
            "Line",
            Inbound {
                numbers: vec![number.to_owned()],
                ..Inbound::default()
            },
        )
        .await;
        bind_whatsapp(database, &operator, whose, number).await;
    }
    let resolve = |number: &'static str| {
        resolver.resolve(number, None, arriving_from(META), None, None, now())
    };
    assert!(matches!(
        resolve(BUSINESS_NUMBER).await.expect("resolve"),
        Resolution::Live { .. }
    ));
    access_rules::add(
        database,
        Actor::Operator(&operator),
        &tenant,
        &NewAccessRule {
            action: RuleAction::Deny,
            network: "192.0.2.0/24".to_owned(),
            note: "a test".to_owned(),
        },
        "203.0.113.9".parse().expect("address"),
    )
    .await
    .expect("rule");
    let refused = resolve(BUSINESS_NUMBER).await.expect("resolve");
    assert!(
        matches!(&refused, Resolution::AccessRefused { tenant: whose, .. } if whose == &tenant),
        "{refused:?}"
    );
    // The other organisation set no rule, so the same source still reaches its number.
    let reached = resolve("+15560177").await.expect("resolve");
    assert!(
        matches!(&reached, Resolution::Live { tenant: whose, caller: CallerOrigin::WhatsApp, .. } if whose == &other),
        "{reached:?}"
    );
    test.finish().await.expect("cleanup");
}

/// A call from Meta that dials no number is owed a response, as any known peer's is.
#[tokio::test]
async fn metas_networks_are_a_known_peer_and_anyone_elses_are_not() {
    let (test, _tenant, _operator) = set_up().await;
    let resolver = whatsapp_resolver(&test.database);
    assert_eq!(
        resolver
            .peer(arriving_from(META), now())
            .await
            .expect("peer"),
        Peer::Known
    );
    assert_eq!(
        resolver
            .peer(arriving_from(NOT_META), now())
            .await
            .expect("peer"),
        Peer::Stranger
    );
    test.finish().await.expect("cleanup");
}

/// The route a call to WhatsApp is placed over is found only for a bound number holding a password, on a
/// deployment that takes WhatsApp, and carries that number's own credentials. Each way it is refused is a
/// reason the actor logs; the ready case is the control that the refusals are not a resolver that never
/// answers.
#[tokio::test]
async fn a_whatsapp_route_is_found_only_for_a_bound_number_with_its_password_stored() {
    use siphon_pbx_control::resolve::{FlowResolver, WhatsAppReach};
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = whatsapp_resolver(database).with_master_key(Some(Arc::new(
        siphon_pbx_core::seal::MasterKey::new([7; 32]),
    )));
    let reach = |number: &'static str| {
        let resolver = &resolver;
        let tenant = &tenant;
        async move {
            resolver
                .whatsapp_route(tenant, number)
                .await
                .expect("the route is looked up")
        }
    };
    assert!(
        matches!(reach(BUSINESS_NUMBER).await, WhatsAppReach::Refused(_)),
        "an unbound number has no route"
    );
    bind_whatsapp(database, &operator, &tenant, BUSINESS_NUMBER).await;
    assert!(
        matches!(reach(BUSINESS_NUMBER).await, WhatsAppReach::Refused(reason) if reason.contains("no SIP password")),
        "a number with no password has none either"
    );
    siphon_pbx_core::whatsapp::bind(
        database,
        Actor::Operator(&operator),
        SecretAuthority::Granted,
        Some(&siphon_pbx_core::seal::MasterKey::new([7; 32])),
        &tenant,
        BUSINESS_NUMBER,
        Some(&siphon_pbx_core::trunks::Password::new("meta-secret")),
    )
    .await
    .expect("store the password");
    let WhatsAppReach::Ready(route) = reach(BUSINESS_NUMBER).await else {
        panic!("a bound number with a password has a route");
    };
    assert_eq!(route.proxy_host, "wa.meta.vc");
    // Meta's digest username is the business number's digits, without the `+` its URIs carry.
    assert_eq!(
        route.credentials.username,
        BUSINESS_NUMBER.trim_start_matches('+')
    );
    assert_eq!(route.credentials.password, "meta-secret");
    let without_key = whatsapp_resolver(database);
    assert!(matches!(
        without_key
            .whatsapp_route(&tenant, BUSINESS_NUMBER)
            .await
            .expect("looked up"),
        WhatsAppReach::Refused(_)
    ));
}

/// **An organisation's own registered phone is never a WhatsApp call, whatever address it calls from.** The
/// networks configured as Meta's are a source test and nothing more: a phone that has registered over a
/// connection from inside them (a deployment whose proxy and phones share an address with them) still places
/// its calls as the organisation's phone, and reaches the flow it dialled. The same address with no
/// registration behind the connection is Meta's, and a call to a bound number is still a WhatsApp call: the
/// positive controls beside the one that failed.
#[tokio::test]
async fn a_registered_phone_inside_metas_networks_is_still_the_organisations_phone_and_not_a_whatsapp_call()
 {
    let (test, tenant, operator) = set_up().await;
    let database = &test.database;
    let resolver = whatsapp_resolver(database);
    const LINE: &str = "+15550180";
    let claiming = publish_claiming(
        database,
        &operator,
        &tenant,
        "Line",
        Inbound {
            numbers: vec![LINE.to_owned(), BUSINESS_NUMBER.to_owned()],
            ..Inbound::default()
        },
    )
    .await;
    bind_whatsapp(database, &operator, &tenant, BUSINESS_NUMBER).await;
    let phone = "sip:192.0.2.10:47811;transport=tls";
    registrations::record_extension(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &AorBindings {
            aor: "sip:202@office.test:5061".to_owned(),
            bindings: vec![Binding {
                contact: "sip:202@192.0.2.10:47811;transport=tls".to_owned(),
                source: Some(phone.to_owned()),
                expires_secs: 120,
                auth_username: None,
            }],
        },
    )
    .await
    .expect("record");

    // The registered phone, from inside Meta's networks, dials a number a flow claims that no WhatsApp
    // number is bound to.
    let own = resolver
        .resolve(
            LINE,
            Some("office.test"),
            arriving_from(phone),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(
            &own,
            Resolution::Live {
                flow_id: Some(id),
                caller: CallerOrigin::RegisteredPhone,
                caller_extension: Some(extension),
                ..
            } if id == &claiming && extension.as_str() == "202"
        ),
        "{own:?}"
    );
    // The control: a connection from the same network that no phone registered is Meta's, so the number
    // no WhatsApp number is bound to is refused, and the bound one is a WhatsApp call.
    let unregistered = "sip:192.0.2.10:5061;transport=tls";
    let refused = resolver
        .resolve(
            LINE,
            Some("office.test"),
            arriving_from(unregistered),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(matches!(refused, Resolution::Unknown { .. }), "{refused:?}");
    let meta = resolver
        .resolve(
            BUSINESS_NUMBER,
            Some("office.test"),
            arriving_from(unregistered),
            None,
            None,
            now(),
        )
        .await
        .expect("resolve");
    assert!(
        matches!(
            &meta,
            Resolution::Live {
                caller: CallerOrigin::WhatsApp,
                caller_extension: None,
                ..
            }
        ),
        "{meta:?}"
    );
    test.finish().await.expect("cleanup");
}

/// The writer task appends what the sink was given, in the order it was given, and one batch is one
/// transaction: events told in a burst arrive contiguous and in order, tenant by tenant.
#[tokio::test]
async fn the_writer_task_appends_told_events_in_order_and_stops_when_the_sink_is_gone() {
    use siphon_pbx_control::call_events::{CallEvents, LiveCallEvents};
    use siphon_pbx_core::call_events::{self, CallEvent, CallEventKind, PendingEvent};

    let (test, tenant, _) = set_up().await;
    let database = &test.database;
    let (sink, writer) = LiveCallEvents::new(64);
    let writing = tokio::spawn(writer.run(database.clone()));
    let kinds = [
        CallEventKind::CallStarted,
        CallEventKind::CallRinging {
            extension: "201".to_owned(),
        },
        CallEventKind::CallAnswered {
            extension: Some("201".to_owned()),
        },
        CallEventKind::CallEnded,
    ];
    for (index, kind) in kinds.iter().enumerate() {
        sink.record(PendingEvent {
            tenant: tenant.clone(),
            event: CallEvent {
                at: jiff::Timestamp::now(),
                call_id: Some("11111111-1111-4111-8111-111111111111".to_owned()),
                sip_call_id: format!("call-{index}@example.invalid"),
                external_ref: None,
                kind: kind.clone(),
            },
        });
    }
    // Every sink gone ends the writer once it has appended what it was given.
    drop(sink);
    tokio::time::timeout(std::time::Duration::from_secs(10), writing)
        .await
        .expect("the writer ends when the sink is gone")
        .expect("the writer did not panic");
    let connection = database.get().await.expect("connection");
    let page = call_events::read_after(&*connection, &tenant, None, 100)
        .await
        .expect("read");
    let stored: Vec<_> = page
        .events
        .iter()
        .map(|stored| (stored.event.sip_call_id.clone(), stored.event.kind.clone()))
        .collect();
    let expected: Vec<_> = kinds
        .iter()
        .enumerate()
        .map(|(index, kind)| (format!("call-{index}@example.invalid"), kind.clone()))
        .collect();
    assert_eq!(stored, expected, "in the order they were told");
    assert!(
        page.events
            .windows(2)
            .all(|pair| pair[0].cursor != pair[1].cursor)
    );
    test.finish().await.expect("cleanup");
}
