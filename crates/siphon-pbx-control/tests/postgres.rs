//! The database resolver against a real Postgres: a directly-dialled extension with no stored flow is
//! resolved to a synthesised internal-ring flow.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL. The flow-lookup, SIP-domain and
//! extension-existence queries the resolver composes are each covered by siphon-pbx-core's own Postgres
//! tests; this proves they compose into the auto-ring resolution.
#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use siphon_pbx_control::prompts::{DatabasePrompts, PromptSource};
use siphon_pbx_control::resolve::{DatabaseResolver, FlowResolver, Resolution};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::directory;
use siphon_pbx_core::extensions::{self, NewExtension};
use siphon_pbx_core::flows::PublishOutcome;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::prompts;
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
