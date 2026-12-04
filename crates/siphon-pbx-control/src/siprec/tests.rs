#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use siphon_pbx_core::calls::{CallRecord, LegRecord, Origination};

use super::*;
use crate::clock::Clock;
use crate::control::VerbError;
use crate::history::{
    AppendFuture, AuditFuture, ClaimFuture, ImportedFuture, RecordFuture, StorePartFuture,
};
use crate::recordings::{CompletedFuture, Message, SaveFuture};

const STEREO_OGG_OPUS: &[u8] =
    include_bytes!("../../../siphon-pbx-core/tests/fixtures/ogg_opus/stereo_48k.opus");
const ROW: &str = "6f1d0c52-0000-4000-8000-0000000000c1";
const TENANT: &str = "6f1d0c52-0000-4000-8000-0000000000aa";

/// The `StasisStart` siphon-sip 1.16.0 sends for a SIPREC session (`docs/reference/control-plane.md`,
/// "Recording sessions (SIPREC)"), with RFC 5737 and `.test` addresses.
fn offer_payload() -> serde_json::Value {
    serde_json::json!({
        "kind": "siprec",
        "invite": {
            "method": "INVITE",
            "ruri": "sip:rec@Office.test;transport=tls",
            "headers": [["To", "<sip:rec@office.test>"], ["From", "<sip:src@pbx.example.test>;tag=1"]],
        },
        "source_ip": "198.51.100.20",
        "source_port": 5061,
        "transport": "tls",
        "recording_session": session_metadata(),
    })
}

fn session_metadata() -> serde_json::Value {
    serde_json::json!({
        "session_id": "c2Vzc2lvbg==",
        "sip_session_ids": ["call-1@example.test"],
        "datamode": "complete",
        "participants": [
            {"participant_id": "p-a", "aor": "sip:+15550100001@example.test", "name": "Alice"},
            {"participant_id": "p-b", "aor": "sip:+15550100002@example.test", "name": "Bob"},
        ],
        "streams": [
            {"stream_id": "s-0", "label": "1", "media": "audio"},
            {"stream_id": "s-1", "label": "2", "media": "audio"},
        ],
        "participant_stream": [
            {"participant_id": "p-a", "send": ["s-0"], "recv": ["s-1"]},
            {"participant_id": "p-b", "send": ["s-1"], "recv": ["s-0"]},
        ],
    })
}

/// `RecordingSessionEnded` for one stereo file at `path`.
fn ended(paths: &[&str], metadata: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "session_id": "c2Vzc2lvbg==",
        "sip_session_ids": ["call-1@example.test"],
        "reason": "bye",
        "metadata": metadata,
        "recordings": paths.iter().map(|path| serde_json::json!({
            "recording_id": "r-1", "path": path, "format": "ogg_opus", "channels": "stereo",
            "stream_ids": ["s-0", "s-1"], "label": "1", "labels": ["1", "2"],
            "participant_ids": ["p-a", "p-b"], "duration_ms": 900, "reason": "call_ended",
        })).collect::<Vec<_>>(),
    })
}

/// A directory of the test's own, removed when it is dropped.
struct Volume(PathBuf);

impl Volume {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "siphon-pbx-siprec-test-{}",
            siphon_pbx_core::password::random_hex(8).unwrap()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Volume {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct FixedClock(Timestamp);
impl Clock for FixedClock {
    fn now(&self) -> Timestamp {
        self.0
    }
}

/// What the decider was asked: the Request-URI host, the source and the participants' numbers.
type Asked = Arc<Mutex<Vec<(String, IpAddr, Vec<String>)>>>;

struct FakeDecider(Result<SessionVerdict, ()>, Asked);
impl SiprecDecider for FakeDecider {
    fn decide<'a>(
        &'a self,
        domain: &'a str,
        source: IpAddr,
        numbers: &'a [String],
    ) -> DecideFuture<'a> {
        self.1.lock().unwrap_or_else(PoisonError::into_inner).push((
            domain.to_owned(),
            source,
            numbers.to_vec(),
        ));
        let verdict = self.0.clone();
        Box::pin(async move {
            verdict.map_err(|()| siphon_pbx_core::Error::Invalid("the database is down".to_owned()))
        })
    }
}

#[derive(Default)]
struct FakeControl {
    said: Mutex<Vec<String>>,
    /// What was asked to be kept on the channel, for a restart to find.
    remembered: Mutex<Vec<Taken>>,
    fail_accept: bool,
}
impl FakeControl {
    fn said(&self) -> Vec<String> {
        self.said
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
    fn say(&self, what: String) {
        self.said
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(what);
    }
}
impl SiprecControl for FakeControl {
    fn remember<'a>(&'a self, taken: &'a Taken) -> VerbFuture<'a> {
        self.say(format!(
            "remember {} {}",
            taken
                .recipients
                .iter()
                .map(|recipient| recipient.tenant.as_str())
                .collect::<Vec<_>>()
                .join(","),
            taken.key.len()
        ));
        self.remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(taken.clone());
        Box::pin(async { Ok(()) })
    }
    fn accept<'a>(&'a self, directory: &'a str) -> VerbFuture<'a> {
        self.say(format!("accept {directory}"));
        let fail = self.fail_accept;
        Box::pin(async move { if fail { Err(VerbError::Gone) } else { Ok(()) } })
    }
    fn reject(&self, code: u16, reason: &'static str) -> VerbFuture<'_> {
        self.say(format!("reject {code} {reason}"));
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct FakeHistory {
    calls: Mutex<Vec<SiprecCall>>,
    parts: Mutex<Vec<(String, i32, String, Source)>>,
    /// The organisation each stored part was stored for, in the order of `parts`.
    part_tenants: Mutex<Vec<String>>,
    imported: Mutex<Vec<(String, u32)>>,
    fail_store: bool,
}
impl CallHistory for FakeHistory {
    fn record_transfer<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _transfer: &'a siphon_pbx_core::audit::VoiceBotTransfer<'a>,
    ) -> AuditFuture<'a> {
        unreachable!("a recording session transfers nothing")
    }
    fn record_originate<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _originate: &'a siphon_pbx_core::audit::VoiceBotOriginate<'a>,
    ) -> AuditFuture<'a> {
        unreachable!("a recording session originates nothing")
    }
    fn record<'a>(&'a self, _call: &'a CallRecord) -> RecordFuture<'a> {
        unreachable!("a recording session is written as one")
    }
    fn record_originated<'a>(
        &'a self,
        _call: &'a CallRecord,
        _origination: &'a Origination,
    ) -> RecordFuture<'a> {
        unreachable!("a recording session was not placed")
    }
    fn record_siprec<'a>(&'a self, call: &'a SiprecCall) -> RecordFuture<'a> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(call.clone());
        let written = self
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        // The first call is `ROW`, the next ones `ROW` and their number, so each organisation's is its own.
        let id = if written == 1 {
            ROW.to_owned()
        } else {
            format!("{ROW}-{written}")
        };
        Box::pin(async move { Ok(id) })
    }
    fn store_recording_part<'a>(
        &'a self,
        tenant: &'a TenantId,
        call_id: &'a str,
        part: &'a NewPart<'a>,
    ) -> StorePartFuture<'a> {
        // Measured from the bytes, as the real store does.
        let measured = siphon_pbx_core::ogg_opus::inspect(part.audio)
            .map(|info| info.duration_ms)
            .unwrap_or_default();
        if !self.fail_store {
            self.part_tenants
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(tenant.to_string());
            self.parts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((
                    call_id.to_owned(),
                    part.position,
                    part.key.to_owned(),
                    part.source,
                ));
        }
        let fail = self.fail_store;
        Box::pin(async move {
            if fail {
                Err(siphon_pbx_core::Error::Invalid(
                    "the database is down".to_owned(),
                ))
            } else {
                Ok(measured)
            }
        })
    }
    fn recordings_imported<'a>(&'a self, call_id: &'a str, stored: u32) -> ImportedFuture<'a> {
        self.imported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((call_id.to_owned(), stored));
        Box::pin(async { Ok(true) })
    }
    fn append_hop_legs<'a>(
        &'a self,
        _hop_sip_call_id: &'a str,
        _legs: &'a [LegRecord],
    ) -> AppendFuture<'a> {
        unreachable!("a recording session is no hop")
    }
    fn claim<'a>(
        &'a self,
        _tenant: &'a TenantId,
        _sip_call_id: &'a str,
        _at: Timestamp,
    ) -> ClaimFuture<'a> {
        unreachable!("a recording session claims no capture")
    }
}

/// The recordings volume, at a directory of the test's own; a call recording reads a real file.
struct FakeRecordings(PathBuf);
impl Recordings for FakeRecordings {
    fn path(&self, key: &str) -> String {
        self.0.join(format!("{key}.wav")).display().to_string()
    }
    fn call_path(&self, key: &str) -> String {
        self.0.join(format!("{key}.opus")).display().to_string()
    }
    fn siprec_directory(&self, key: &str) -> String {
        self.0
            .join(format!("{SIPREC_DIRECTORY_PREFIX}{key}"))
            .display()
            .to_string()
    }
    fn save<'a>(&'a self, _message: &'a Message) -> SaveFuture<'a> {
        unreachable!("a recording session leaves no voicemail")
    }
    fn completed_call<'a>(&'a self, path: &'a str) -> CompletedFuture<'a> {
        Box::pin(async move {
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|error| siphon_pbx_core::Error::Invalid(error.to_string()))?;
            Ok((!bytes.is_empty()).then_some(bytes))
        })
    }
}

struct World {
    volume: Volume,
    history: Arc<FakeHistory>,
    asked: Asked,
    services: SiprecServices,
}

fn world(verdict: Result<SessionVerdict, ()>, history: FakeHistory) -> World {
    let volume = Volume::new();
    let history = Arc::new(history);
    let asked = Asked::default();
    let services = SiprecServices {
        decider: Arc::new(FakeDecider(verdict, asked.clone())),
        history: history.clone(),
        recordings: Arc::new(FakeRecordings(volume.0.clone())),
        clock: Arc::new(FixedClock("2026-11-19T10:00:00Z".parse().unwrap())),
    };
    World {
        volume,
        history,
        asked,
        services,
    }
}

fn recipient(tenant: &str, selected_by: Option<&str>) -> Recipient {
    Recipient {
        tenant: TenantId::new(tenant.to_owned()),
        selected_by: selected_by.map(str::to_owned),
    }
}

fn record() -> Result<SessionVerdict, ()> {
    Ok(SessionVerdict::Record {
        recipients: vec![recipient(TENANT, None)],
    })
}

fn offer() -> Offer {
    parse_offer("rec-1@example.test", &offer_payload()).expect("an offer")
}

/// The directory the session was accepted into, as the control was told it.
fn accepted_directory(control: &FakeControl) -> String {
    control
        .said()
        .iter()
        .find_map(|said| said.strip_prefix("accept ").map(str::to_owned))
        .expect("accepted")
}

/// Run a session to its end: the engine writes the files `write` names into the directory the session was
/// accepted into, then siphon-sip reports the end with `listed` (relative names, or absolute paths) and ends
/// the channel.
async fn session(
    world: &World,
    control: &FakeControl,
    write: &[&str],
    listed: impl Fn(&str) -> Vec<String>,
    metadata: serde_json::Value,
) -> Outcome {
    let (sender, mailbox) = mpsc::channel(8);
    let running = run(offer(), control, mailbox, &world.services);
    tokio::pin!(running);
    // Let the actor decide and accept before the session "records".
    loop {
        tokio::select! {
            outcome = &mut running => return outcome,
            () = tokio::time::sleep(std::time::Duration::from_millis(5)) => {
                if control.said().iter().any(|said| said.starts_with("accept ")) { break; }
            }
        }
    }
    let directory = accepted_directory(control);
    for name in write {
        std::fs::write(Path::new(&directory).join(name), STEREO_OGG_OPUS).unwrap();
    }
    let paths = listed(&directory);
    let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
    sender
        .send(SessionInput::SessionEnded(ended(&paths, metadata)))
        .await
        .unwrap();
    sender
        .send(SessionInput::Ended {
            reason: "bye".to_owned(),
        })
        .await
        .unwrap();
    drop(sender);
    running.await
}

fn in_directory(names: &'static [&'static str]) -> impl Fn(&str) -> Vec<String> {
    move |directory| {
        names
            .iter()
            .map(|name| format!("{directory}/{name}"))
            .collect()
    }
}

#[test]
fn an_offer_is_read_for_its_domain_and_source_and_a_plain_call_is_not_one() {
    assert!(is_offer(&offer_payload()));
    assert!(!is_offer(
        &serde_json::json!({"invite": {"ruri": "sip:201@office.test"}})
    ));
    assert_eq!(
        offer(),
        Offer {
            sip_call_id: "rec-1@example.test".to_owned(),
            domain: "office.test".to_owned(),
            source: "198.51.100.20".parse().unwrap(),
            numbers: vec!["+15550100001".to_owned(), "+15550100002".to_owned()],
        }
    );
    let mut tel = offer_payload();
    tel["invite"]["ruri"] = serde_json::json!("tel:+15550100001");
    assert_eq!(parse_offer("x", &tel), Err(OfferError::NoDomain));
    let mut nowhere = offer_payload();
    nowhere["source_ip"] = serde_json::json!("not an address");
    assert_eq!(parse_offer("x", &nowhere), Err(OfferError::NoSource));
}

#[tokio::test]
async fn a_refused_session_is_answered_with_the_refusal_and_nothing_is_made_or_kept() {
    let world = world(
        Ok(SessionVerdict::Refuse {
            code: 403,
            reason: "Source Not Allowed",
            why: "test",
        }),
        FakeHistory::default(),
    );
    let control = FakeControl::default();
    let (_sender, mailbox) = mpsc::channel(1);

    let outcome = run(offer(), &control, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Refused);
    assert_eq!(control.said(), vec!["reject 403 Source Not Allowed"]);
    assert_eq!(
        std::fs::read_dir(&world.volume.0).unwrap().count(),
        0,
        "no directory made"
    );
    assert!(world.history.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_session_that_cannot_be_decided_is_refused_500_never_taken() {
    let world = world(Err(()), FakeHistory::default());
    let control = FakeControl::default();
    let (_sender, mailbox) = mpsc::channel(1);

    let outcome = run(offer(), &control, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Failed);
    assert_eq!(control.said(), vec!["reject 500 Server Internal Error"]);
}

#[tokio::test]
async fn a_taken_session_is_kept_as_a_call_with_its_file_stored_and_its_upload_made_due() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();

    let outcome = session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        session_metadata(),
    )
    .await;

    assert_eq!(outcome, Outcome::Recorded);
    let said = control.said();
    assert_eq!(
        said[0],
        format!("remember {TENANT} 32"),
        "remembered before the accept"
    );
    assert!(said[1].starts_with("accept "), "{said:?}");
    let calls = world.history.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.tenant.as_str(), TENANT);
    assert_eq!(call.sip_call_id, "rec-1@example.test");
    // The left channel's participant is the caller, the right's the dialled party.
    assert_eq!(call.caller_number, "+15550100001");
    assert_eq!(call.caller_name, "Alice");
    assert_eq!(call.dialled_number, "+15550100002");
    assert_eq!(call.recorded_parts, 1);
    assert_eq!(
        call.source,
        Some("198.51.100.20".parse().unwrap()),
        "the recording client's address is on the call"
    );
    assert_eq!(call.metadata, session_metadata());
    let parts = world.history.parts.lock().unwrap().clone();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].0, ROW);
    assert_eq!(parts[0].1, 1, "positions count from 1");
    assert!(parts[0].2.starts_with(SIPREC_DIRECTORY_PREFIX) && parts[0].2.ends_with("/s-0.opus"));
    assert_eq!(parts[0].3, Source::Siprec);
    assert_eq!(
        world.history.imported.lock().unwrap().clone(),
        vec![(ROW.to_owned(), 1)]
    );
    // The file is imported and gone, and its directory with it.
    assert_eq!(std::fs::read_dir(&world.volume.0).unwrap().count(), 0);
}

#[tokio::test]
async fn the_final_metadata_is_what_is_kept_not_what_was_offered() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();
    let mut updated = session_metadata();
    // A transfer at the recorded PBX: Bob was replaced by Carol, who now sends s-1.
    updated["participants"][1] = serde_json::json!(
        {"participant_id": "p-c", "aor": "sip:+15550100003@example.test", "name": "Carol"}
    );
    updated["participant_stream"][1]["participant_id"] = serde_json::json!("p-c");

    session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        updated.clone(),
    )
    .await;

    let call = world.history.calls.lock().unwrap()[0].clone();
    assert_eq!(call.dialled_number, "+15550100003");
    assert_eq!(call.metadata, updated);
}

#[tokio::test]
async fn a_participant_named_as_a_name_addr_still_gives_its_number_and_an_empty_one_is_skipped() {
    // A recording client that writes `nameID aor` as a name-addr rather than the bare URI RFC 7865 asks for,
    // and leaves its other participant with no address and no name. The empty one is not a side, so the
    // number goes to the caller and the dialled side stays empty rather than an empty participant.
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();
    let mut sloppy = session_metadata();
    sloppy["participants"] = serde_json::json!([
        {"participant_id": "p-a", "aor": "", "name": null},
        {"participant_id": "p-b", "aor": " \"Front desk\" <sip:610@192.0.2.20> ", "name": null},
    ]);

    session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        sloppy.clone(),
    )
    .await;

    let call = world.history.calls.lock().unwrap()[0].clone();
    assert_eq!(call.caller_number, "610");
    assert_eq!(call.caller_name, "Front desk");
    assert_eq!(call.dialled_number, "");
    // What the client sent is what is kept; the reading is done when the call is shown.
    assert_eq!(call.metadata, sloppy);
}

#[tokio::test]
async fn a_file_reported_outside_the_sessions_directory_is_never_read() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();
    // Somewhere the session never wrote, on the same volume: a file another call left there.
    let elsewhere = world.volume.0.join("someone-else.opus");
    std::fs::write(&elsewhere, STEREO_OGG_OPUS).unwrap();
    let elsewhere_path = elsewhere.display().to_string();

    let outcome = session(
        &world,
        &control,
        &["s-0.opus"],
        move |directory| {
            vec![
                format!("{directory}/s-0.opus"),
                elsewhere_path.clone(),
                format!("{directory}/../someone-else.opus"),
            ]
        },
        session_metadata(),
    )
    .await;

    // The positive control: the session's own file is stored, beside the two refused.
    assert_eq!(outcome, Outcome::Recorded);
    assert_eq!(world.history.parts.lock().unwrap().len(), 1);
    assert_eq!(world.history.calls.lock().unwrap()[0].recorded_parts, 1);
    assert!(elsewhere.exists(), "the other file is untouched");
}

#[tokio::test]
async fn a_session_that_recorded_nothing_is_still_a_call_but_sends_nothing() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();

    let outcome = session(&world, &control, &[], |_| Vec::new(), session_metadata()).await;

    assert_eq!(outcome, Outcome::Recorded);
    assert_eq!(world.history.calls.lock().unwrap()[0].recorded_parts, 0);
    assert_eq!(
        world.history.imported.lock().unwrap().clone(),
        vec![(ROW.to_owned(), 0)]
    );
}

#[tokio::test]
async fn a_file_that_cannot_be_stored_is_kept_on_the_volume_for_recovery() {
    let world = world(
        record(),
        FakeHistory {
            fail_store: true,
            ..FakeHistory::default()
        },
    );
    let control = FakeControl::default();

    let outcome = session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        session_metadata(),
    )
    .await;

    assert_eq!(outcome, Outcome::Failed);
    let directory = accepted_directory(&control);
    assert!(Path::new(&directory).join("s-0.opus").exists());
    assert_eq!(
        world.history.imported.lock().unwrap().clone(),
        vec![(ROW.to_owned(), 0)]
    );
}

#[tokio::test]
async fn a_session_whose_accept_fails_is_refused_and_leaves_no_directory() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl {
        fail_accept: true,
        ..FakeControl::default()
    };
    let (_sender, mailbox) = mpsc::channel(1);

    let outcome = run(offer(), &control, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Failed);
    assert!(control.said().last().unwrap().starts_with("reject 500"));
    assert_eq!(std::fs::read_dir(&world.volume.0).unwrap().count(), 0);
}

#[tokio::test]
async fn a_session_that_ends_without_its_end_event_keeps_nothing_and_says_so() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();
    let (sender, mailbox) = mpsc::channel(1);
    sender
        .send(SessionInput::Ended {
            reason: "owner_lost".to_owned(),
        })
        .await
        .unwrap();

    let outcome = run(offer(), &control, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Failed);
    assert!(world.history.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_session_taken_before_a_restart_is_finished_from_its_channel_variables() {
    let world = world(Err(()), FakeHistory::default());
    let key = "0123456789abcdef0123456789abcdef";
    let snapshot = serde_json::json!({
        "channel": "c-1", "sip_call_id": "rec-1@example.test", "state": "gone",
        "vars": {
            VARIABLE_KEY: key,
            VARIABLE_TENANT: TENANT,
            VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
            VARIABLE_SOURCE: "198.51.100.20",
        },
    });
    let taken = Taken::from_snapshot(&snapshot).expect("a session of ours");
    let directory = world.services.recordings.siprec_directory(key);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(Path::new(&directory).join("s-0.opus"), STEREO_OGG_OPUS).unwrap();
    let (sender, mailbox) = mpsc::channel(4);
    sender
        .send(SessionInput::SessionEnded(ended(
            &[&format!("{directory}/s-0.opus")],
            session_metadata(),
        )))
        .await
        .unwrap();
    drop(sender);

    // Nothing is decided again: the decider here would fail if it were asked.
    let outcome = resume("rec-1@example.test", &taken, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Recorded);
    let call = world.history.calls.lock().unwrap()[0].clone();
    assert_eq!(
        call.started_at,
        "2026-11-19T09:59:00Z".parse::<Timestamp>().unwrap()
    );
    assert_eq!(
        call.source,
        Some("198.51.100.20".parse().unwrap()),
        "the address survived the restart"
    );
    assert_eq!(world.history.parts.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_source_a_session_is_remembered_with_is_the_offers_and_what_is_remembered_is_read_back()
{
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();
    session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        session_metadata(),
    )
    .await;

    let remembered = control.remembered.lock().unwrap().clone();
    assert_eq!(remembered.len(), 1);
    assert_eq!(remembered[0].source, Some("198.51.100.20".parse().unwrap()));
    // What the channel is given is what a restart reads back, name for name.
    let snapshot = serde_json::json!({"vars": {
        VARIABLE_KEY: remembered[0].key,
        VARIABLE_TENANT: remembered[0].first_tenant().unwrap().as_str(),
        VARIABLE_RECIPIENTS: remembered[0].recipients_variable(),
        VARIABLE_STARTED_AT: remembered[0].started_at.to_string(),
        VARIABLE_SOURCE: remembered[0].source.unwrap().to_string(),
    }});
    assert_eq!(Taken::from_snapshot(&snapshot), Some(remembered[0].clone()));
}

#[test]
fn a_session_an_older_build_remembered_without_a_source_is_still_taken() {
    let key = "0123456789abcdef0123456789abcdef";
    let without = serde_json::json!({"vars": {
        VARIABLE_KEY: key, VARIABLE_TENANT: TENANT, VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
    }});
    let taken = Taken::from_snapshot(&without).expect("still ours, though it names no source");
    assert_eq!(taken.source, None);
    // The same snapshot with the variable is taken with it: the absence above is the variable's, not the reader's.
    let with = serde_json::json!({"vars": {
        VARIABLE_KEY: key, VARIABLE_TENANT: TENANT, VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
        VARIABLE_SOURCE: "198.51.100.20",
    }});
    assert_eq!(
        Taken::from_snapshot(&with).expect("ours").source,
        Some("198.51.100.20".parse().unwrap())
    );
    // A value that is no address is no source, and the session is still taken.
    let garbled = serde_json::json!({"vars": {
        VARIABLE_KEY: key, VARIABLE_TENANT: TENANT, VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
        VARIABLE_SOURCE: "not-an-address",
    }});
    assert_eq!(Taken::from_snapshot(&garbled).expect("ours").source, None);
}

#[test]
fn a_snapshot_that_is_not_one_of_this_apps_sessions_is_not_taken_for_one() {
    assert_eq!(Taken::from_snapshot(&serde_json::json!({"vars": {}})), None);
    assert_eq!(Taken::from_snapshot(&serde_json::json!({})), None);
    // A key that is not one this module makes would name a directory it never made.
    let forged = serde_json::json!({"vars": {
        VARIABLE_KEY: "../../etc", VARIABLE_TENANT: TENANT, VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
    }});
    assert_eq!(Taken::from_snapshot(&forged), None);
}

#[test]
fn only_a_plain_name_directly_inside_the_directory_is_inside_it() {
    let directory = "/recordings/siprec-0123456789abcdef0123456789abcdef";
    assert_eq!(
        inside(directory, &format!("{directory}/s-0.opus")),
        Some("s-0.opus".to_owned())
    );
    for outside in [
        "/recordings/other.opus".to_owned(),
        format!("{directory}/../other.opus"),
        format!("{directory}/nested/s-0.opus"),
        directory.to_owned(),
        "s-0.opus".to_owned(),
        String::new(),
    ] {
        assert_eq!(inside(directory, &outside), None, "{outside}");
    }
}

#[test]
fn every_outcome_is_counted_under_its_own_label() {
    assert_eq!(counted(Outcome::Recorded).label(), "siprec_recorded");
    assert_eq!(counted(Outcome::Refused).label(), "siprec_refused");
    assert_eq!(counted(Outcome::Failed).label(), "siprec_failed");
}

const OTHER_TENANT: &str = "6f1d0c52-0000-4000-8000-0000000000bb";

fn with_participants(aors: &[&str]) -> serde_json::Value {
    let mut payload = offer_payload();
    payload["invite"]["ruri"] = serde_json::json!("sip:192.0.2.10;user=phone");
    payload["recording_session"]["participants"] = serde_json::Value::Array(
        aors.iter()
            .enumerate()
            .map(|(index, aor)| serde_json::json!({"participant_id": format!("p-{index}"), "aor": aor}))
            .collect(),
    );
    payload
}

#[test]
fn an_offer_to_an_address_carries_the_numbers_of_its_participants_whatever_their_scheme() {
    let offer = parse_offer(
        "x",
        &with_participants(&[
            "sip:+15550100001@example.test;user=phone",
            "tel:+15550100002;phone-context=example.test",
            "sips:15550100003@example.test",
            "\"Front desk\" <sip:610@192.0.2.20>",
            // The same number again, and addresses with no user part, name nobody's number.
            "sip:+15550100001@other.example.test",
            "sip:192.0.2.30",
        ]),
    )
    .expect("an offer");
    assert_eq!(
        offer.domain, "192.0.2.10",
        "the host is the address it was sent to"
    );
    assert_eq!(
        offer.numbers,
        vec!["+15550100001", "+15550100002", "15550100003", "610"]
    );
    // The positive control: an offer with no participants has no numbers, and is still an offer.
    let mut none = offer_payload();
    none["recording_session"] = serde_json::json!({});
    assert_eq!(
        parse_offer("x", &none).expect("an offer").numbers,
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn the_decider_is_asked_the_host_the_source_and_the_numbers_of_the_offer() {
    let world = world(record(), FakeHistory::default());
    let control = FakeControl::default();
    session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        session_metadata(),
    )
    .await;

    assert_eq!(
        world.asked.lock().unwrap().clone(),
        vec![(
            "office.test".to_owned(),
            "198.51.100.20".parse::<IpAddr>().unwrap(),
            vec!["+15550100001".to_owned(), "+15550100002".to_owned()],
        )],
        "the Request-URI host lower-cased without a port, the client's address, the participants' numbers"
    );
}

#[test]
fn a_session_no_organisation_owns_a_number_of_is_not_found_and_one_every_owner_refused_is_forbidden()
 {
    assert_eq!(refusal_by_numbers(false).0, 404);
    assert_eq!(refusal_by_numbers(true).0, 403);
}

#[tokio::test]
async fn a_session_decided_for_nobody_is_refused_500_never_taken() {
    let world = world(
        Ok(SessionVerdict::Record {
            recipients: Vec::new(),
        }),
        FakeHistory::default(),
    );
    let control = FakeControl::default();
    let (_sender, mailbox) = mpsc::channel(1);

    let outcome = run(offer(), &control, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Failed);
    assert_eq!(control.said(), vec!["reject 500 Server Internal Error"]);
}

fn two_organisations() -> Result<SessionVerdict, ()> {
    Ok(SessionVerdict::Record {
        recipients: vec![
            recipient(TENANT, Some("+15550100001")),
            recipient(OTHER_TENANT, Some("+15550100002")),
        ],
    })
}

#[tokio::test]
async fn a_session_taken_for_two_organisations_is_one_recording_with_a_call_and_a_copy_for_each() {
    let world = world(two_organisations(), FakeHistory::default());
    let control = FakeControl::default();

    let outcome = session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        session_metadata(),
    )
    .await;

    assert_eq!(outcome, Outcome::Recorded);
    let said = control.said();
    assert_eq!(said[0], format!("remember {TENANT},{OTHER_TENANT} 32"));
    assert_eq!(
        said.iter()
            .filter(|said| said.starts_with("accept "))
            .count(),
        1,
        "one session, one 200: {said:?}"
    );
    let calls = world.history.calls.lock().unwrap().clone();
    let by: Vec<(&str, Option<&str>)> = calls
        .iter()
        .map(|call| (call.tenant.as_str(), call.selected_by.as_deref()))
        .collect();
    assert_eq!(
        by,
        vec![
            (TENANT, Some("+15550100001")),
            (OTHER_TENANT, Some("+15550100002"))
        ],
        "each organisation's call names the number that selected it"
    );
    assert!(calls.iter().all(|call| call.recorded_parts == 1));
    let parts = world.history.parts.lock().unwrap().clone();
    let tenants = world.history.part_tenants.lock().unwrap().clone();
    assert_eq!(parts.len(), 2, "a copy each");
    assert_eq!(tenants, vec![TENANT, OTHER_TENANT]);
    assert_ne!(
        parts[0].0, parts[1].0,
        "stored against each organisation's own call"
    );
    assert_ne!(
        parts[0].2, parts[1].2,
        "under a key of its own, which is unique system-wide"
    );
    for (part, tenant) in parts.iter().zip(&tenants) {
        assert!(
            part.2.starts_with(SIPREC_DIRECTORY_PREFIX)
                && part.2.contains(tenant.as_str())
                && part.2.ends_with("/s-0.opus"),
            "{}",
            part.2
        );
    }
    let imported = world.history.imported.lock().unwrap().clone();
    assert_eq!(imported.len(), 2);
    assert!(imported.iter().all(|(_, stored)| *stored == 1));
    // Imported for both, so the file and its directory are gone.
    assert_eq!(std::fs::read_dir(&world.volume.0).unwrap().count(), 0);
}

#[tokio::test]
async fn with_two_organisations_a_file_one_could_not_store_stays_on_the_volume() {
    let world = world(
        two_organisations(),
        FakeHistory {
            fail_store: true,
            ..FakeHistory::default()
        },
    );
    let control = FakeControl::default();

    let outcome = session(
        &world,
        &control,
        &["s-0.opus"],
        in_directory(&["s-0.opus"]),
        session_metadata(),
    )
    .await;

    assert_eq!(outcome, Outcome::Failed);
    assert!(
        Path::new(&accepted_directory(&control))
            .join("s-0.opus")
            .exists()
    );
    assert_eq!(
        world.history.calls.lock().unwrap().len(),
        2,
        "both calls are still written"
    );
}

#[test]
fn the_recipients_of_a_session_are_read_back_from_its_channel_variables_with_their_numbers() {
    let key = "0123456789abcdef0123456789abcdef";
    let taken = Taken {
        key: key.to_owned(),
        recipients: vec![
            recipient(TENANT, Some("+15550100001")),
            recipient(OTHER_TENANT, None),
        ],
        started_at: "2026-11-19T09:59:00Z".parse().unwrap(),
        source: Some("198.51.100.20".parse().unwrap()),
    };
    let snapshot = serde_json::json!({"vars": {
        VARIABLE_KEY: key,
        VARIABLE_TENANT: taken.first_tenant().unwrap().as_str(),
        VARIABLE_RECIPIENTS: taken.recipients_variable(),
        VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
        VARIABLE_SOURCE: "198.51.100.20",
    }});
    assert_eq!(Taken::from_snapshot(&snapshot), Some(taken));
}

#[test]
fn a_session_an_earlier_release_took_for_one_organisation_still_resumes_for_it() {
    let key = "0123456789abcdef0123456789abcdef";
    let legacy = serde_json::json!({"vars": {
        VARIABLE_KEY: key, VARIABLE_TENANT: TENANT, VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
    }});
    let taken = Taken::from_snapshot(&legacy).expect("a legacy session is ours");
    assert_eq!(taken.recipients, vec![recipient(TENANT, None)]);
    // A list that is garbled or empty falls back to the single organisation, never to none.
    for garbled in ["not json", "[]", "{\"tenant\": \"x\"}", "[{\"nope\": 1}]"] {
        let snapshot = serde_json::json!({"vars": {
            VARIABLE_KEY: key, VARIABLE_TENANT: TENANT, VARIABLE_RECIPIENTS: garbled,
            VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
        }});
        assert_eq!(
            Taken::from_snapshot(&snapshot).expect("ours").recipients,
            vec![recipient(TENANT, None)],
            "{garbled}"
        );
    }
    // No list and no organisation is no session of ours.
    let nobody = serde_json::json!({"vars": {VARIABLE_KEY: key, VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z"}});
    assert_eq!(Taken::from_snapshot(&nobody), None);
}

#[tokio::test]
async fn a_session_taken_for_two_organisations_is_finished_for_both_after_a_restart() {
    let world = world(Err(()), FakeHistory::default());
    let key = "0123456789abcdef0123456789abcdef";
    let taken = Taken {
        key: key.to_owned(),
        recipients: vec![
            recipient(TENANT, Some("+15550100001")),
            recipient(OTHER_TENANT, Some("+15550100002")),
        ],
        started_at: "2026-11-19T09:59:00Z".parse().unwrap(),
        source: Some("198.51.100.20".parse().unwrap()),
    };
    let snapshot = serde_json::json!({"vars": {
        VARIABLE_KEY: key,
        VARIABLE_TENANT: TENANT,
        VARIABLE_RECIPIENTS: taken.recipients_variable(),
        VARIABLE_STARTED_AT: "2026-11-19T09:59:00Z",
    }});
    let resumed = Taken::from_snapshot(&snapshot).expect("ours");
    let directory = world.services.recordings.siprec_directory(key);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(Path::new(&directory).join("s-0.opus"), STEREO_OGG_OPUS).unwrap();
    let (sender, mailbox) = mpsc::channel(4);
    sender
        .send(SessionInput::SessionEnded(ended(
            &[&format!("{directory}/s-0.opus")],
            session_metadata(),
        )))
        .await
        .unwrap();
    drop(sender);

    let outcome = resume("rec-1@example.test", &resumed, mailbox, &world.services).await;

    assert_eq!(outcome, Outcome::Recorded);
    let calls = world.history.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].selected_by.as_deref(), Some("+15550100002"));
    assert_eq!(world.history.parts.lock().unwrap().len(), 2);
    assert_eq!(
        world.history.part_tenants.lock().unwrap().clone(),
        vec![TENANT, OTHER_TENANT]
    );
}
