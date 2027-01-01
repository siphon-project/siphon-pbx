//! The diversion headers read back by an independent decoder.
//!
//! `History-Info` and `Diversion` are protocol-facing, so a round trip of our own code proves nothing:
//! a builder and a reader that share a mistake agree with each other. Wireshark does not share our
//! mistakes. This test emits the bytes the adapter puts on a diverted leg, turns them into a capture
//! with `text2pcap`, and asserts that `tshark`'s SIP dissector reads each header back — by name, whole,
//! with the indexes and cause codes intended, and with no expert note against them.
//!
//! **It carries its own positive control.** The same message with one header's name misspelt must come
//! back flagged `Unrecognised SIP header` and with nothing in `sip.History-Info`, so a green run on the
//! real headers means the check can tell the two apart rather than passing on anything at all.
//!
//! Without `tshark` and `text2pcap` the dissection cannot run, and then the test FAILS, naming the tool
//! and how to install it (`siphon-pbx-core/tests/support/wireshark.rs`). It used to print a line and
//! return, which `cargo test` reports as `ok`, so on a machine without Wireshark the decode was never
//! made and nothing said so.

// Test code unwraps: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "../../siphon-pbx-core/tests/support/wireshark.rs"]
mod wireshark;

use siphon_pbx_control::diversion::{self, Hop, Received};
use siphon_pbx_control::resolve::auto_ring_flow;
use siphon_pbx_core::trunks::DiversionHeaders;
use siphon_pbx_flow::directory::{ForwardTarget, Forwarding, StaticDirectory};
use siphon_pbx_flow::executor::{CallExecutor, CallInfo, Command as FlowCommand, Event};
use siphon_pbx_flow::model::DivertReason;

/// The call this test emits: a number of ours was dialled, extension 201 rang and did not answer, and
/// the flow forwards it to a number outside through a carrier.
fn first_divert() -> Vec<(String, String)> {
    diversion::headers(
        &Received::default(),
        &Hop {
            original: "sip:+15550100@pbx.example.test",
            diverting: "sip:201@pbx.example.test",
            target: "sip:+15550188@carrier.example.test",
            reason: DivertReason::NoAnswer,
            own_host: "pbx.example.test",
        },
        DiversionHeaders::Both,
    )
}

/// The same call diverted a second time: it arrived already carrying one hop, and the party it was
/// forwarded to is now forwarding it again because it is busy.
fn second_divert() -> Vec<(String, String)> {
    let received = Received {
        history_info: vec![
            "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1".to_owned(),
            "<sip:+15550177@pbx.example.test>;index=2".to_owned(),
        ],
        diversion: vec![
            "<sip:+15550100@pbx.example.test>;reason=unconditional;counter=1".to_owned(),
        ],
    };
    diversion::headers(
        &received,
        &Hop {
            original: "sip:+15550100@pbx.example.test",
            diverting: "sip:+15550177@pbx.example.test",
            target: "sip:+15550199@carrier.example.test",
            reason: DivertReason::UserBusy,
            own_host: "pbx.example.test",
        },
        DiversionHeaders::Both,
    )
}

fn value_of<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
    headers
        .iter()
        .find(|(header, _)| header == name)
        .map(|(_, value)| value.as_str())
        .unwrap_or_else(|| panic!("no {name} header was built"))
}

/// An INVITE carrying `headers`, as the leg siphon-sip sends for a divert.
///
/// Everything but the two headers is this test's own scaffolding: siphon-sip builds the request line,
/// the Via and the rest, and what is under test is the header values the control plane hands it.
fn invite(headers: &[(String, String)], target: &str) -> Vec<u8> {
    let mut message = String::new();
    for line in [
        format!("INVITE {target} SIP/2.0"),
        "Via: SIP/2.0/UDP 192.0.2.10:5060;branch=z9hG4bK-divert-1".to_owned(),
        "Max-Forwards: 70".to_owned(),
        "From: <sip:+15550142@carrier.example.test>;tag=a1".to_owned(),
        format!("To: <{target}>"),
        "Call-ID: divert-1@example.invalid".to_owned(),
        "CSeq: 1 INVITE".to_owned(),
        "Contact: <sip:192.0.2.10:5060>".to_owned(),
        "P-Asserted-Identity: <sip:+15550142@pbx.example.test>".to_owned(),
    ] {
        message.push_str(&line);
        message.push_str("\r\n");
    }
    for (name, value) in headers {
        message.push_str(&format!("{name}: {value}\r\n"));
    }
    message.push_str("Content-Length: 0\r\n\r\n");
    message.into_bytes()
}

/// `text2pcap`'s input format: an offset, then the bytes of that line in hex.
fn hex_dump(message: &[u8]) -> String {
    let mut dump = String::new();
    for (index, chunk) in message.chunks(16).enumerate() {
        dump.push_str(&format!("{:06x} ", index * 16));
        for byte in chunk {
            dump.push_str(&format!(" {byte:02x}"));
        }
        dump.push('\n');
    }
    dump
}

/// A directory of this test's own, removed by the test that made it.
fn work_directory(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!(
        "siphon-pbx-diversion-{name}-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).expect("a working directory");
    directory
}

/// What one INVITE's SIP headers dissect to: the fields asked for, and the whole verbose dissection.
struct Dissection {
    fields: Vec<String>,
    verbose: String,
}

impl Dissection {
    /// The value of the field asked for in that position. Empty when the dissector found no such field:
    /// it leaves a trailing column out altogether rather than writing an empty one, so a missing field
    /// and an empty one have to read the same way here.
    fn field(&self, index: usize) -> &str {
        self.fields.get(index).map(String::as_str).unwrap_or("")
    }
}

/// Write `message` as a capture and dissect it. RFC 5737 addresses, and UDP port 5060 so the SIP
/// dissector claims it without being told to.
fn dissect(directory: &Path, message: &[u8], fields: &[&str]) -> Dissection {
    let dump = directory.join("message.txt");
    let capture = directory.join("message.pcap");
    std::fs::write(&dump, hex_dump(message)).expect("write the hex dump");
    let converted = Command::new("text2pcap")
        .args([
            "-q",
            "-i",
            "17",
            "-4",
            "192.0.2.10,192.0.2.20",
            "-u",
            "5060,5060",
        ])
        .arg(&dump)
        .arg(&capture)
        .output()
        .expect("run text2pcap");
    assert!(
        converted.status.success(),
        "text2pcap failed: {}",
        String::from_utf8_lossy(&converted.stderr)
    );
    let mut arguments: Vec<String> = vec![
        "-r".to_owned(),
        capture.display().to_string(),
        "-T".to_owned(),
        "fields".to_owned(),
        "-E".to_owned(),
        "aggregator=|".to_owned(),
    ];
    for field in fields {
        arguments.push("-e".to_owned());
        arguments.push((*field).to_owned());
    }
    let read = Command::new("tshark")
        .args(&arguments)
        .output()
        .expect("run tshark");
    assert!(
        read.status.success(),
        "tshark failed: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    let line = String::from_utf8_lossy(&read.stdout).trim_end().to_owned();
    let verbose = Command::new("tshark")
        .arg("-r")
        .arg(&capture)
        .arg("-V")
        .output()
        .expect("run tshark -V");
    Dissection {
        fields: line.split('\t').map(str::to_owned).collect(),
        verbose: String::from_utf8_lossy(&verbose.stdout).into_owned(),
    }
}

#[test]
fn wireshark_reads_back_the_history_info_chain_and_the_diversion_a_divert_emits() {
    let headers = first_divert();
    let history_info = value_of(&headers, "History-Info");
    let diversion = value_of(&headers, "Diversion");

    // What the builder produced, asserted before anything is asked of a decoder: three hops in
    // chronological order, the cause on the extension that did not answer, and nothing on the target.
    assert_eq!(
        history_info,
        "<sip:+15550100@pbx.example.test>;index=1, \
         <sip:201@pbx.example.test?Reason=SIP%3Bcause%3D408>;index=2, \
         <sip:+15550188@carrier.example.test>;index=3"
    );
    assert_eq!(
        diversion,
        "<sip:201@pbx.example.test>;reason=no-answer;counter=1"
    );

    wireshark::require_decoder();
    let directory = work_directory("first");
    let message = invite(&headers, "sip:+15550188@carrier.example.test");
    let dissected = dissect(
        &directory,
        &message,
        &["sip.History-Info", "sip.Diversion", "sip.Method"],
    );
    assert_eq!(
        dissected.field(2),
        "INVITE",
        "the dissector did not read the message as an INVITE at all: {:?}",
        dissected.fields
    );
    // Byte for byte, by the name the dissector knows the header by. A value it folded, truncated at a
    // comma or refused would differ here.
    assert_eq!(
        dissected.field(0),
        history_info,
        "History-Info came back as {:?}",
        dissected.field(0)
    );
    assert_eq!(
        dissected.field(1),
        diversion,
        "Diversion came back as {:?}",
        dissected.field(1)
    );
    // Nothing the dissector could not make sense of, anywhere in the message.
    assert!(
        !dissected.verbose.contains("Malformed"),
        "the dissector called something malformed:\n{}",
        dissected.verbose
    );
    assert!(
        !dissected.verbose.contains("Unrecognised SIP header"),
        "the dissector did not recognise a header we sent:\n{}",
        dissected.verbose
    );
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn wireshark_reads_back_both_hops_of_a_call_diverted_twice() {
    let headers = second_divert();
    let history_info = value_of(&headers, "History-Info");
    let diversion = value_of(&headers, "Diversion");

    // The first hop is still there, untouched, and the second is appended with the next index. This is
    // the assertion the whole chain exists for.
    assert_eq!(
        history_info,
        "<sip:+15550100@pbx.example.test?Reason=SIP%3Bcause%3D302>;index=1, \
         <sip:+15550177@pbx.example.test?Reason=SIP%3Bcause%3D486>;index=2, \
         <sip:+15550199@carrier.example.test>;index=3"
    );
    // Diversion runs the other way: newest first, and what arrived is unchanged.
    assert_eq!(
        diversion,
        "<sip:+15550177@pbx.example.test>;reason=user-busy;counter=1, \
         <sip:+15550100@pbx.example.test>;reason=unconditional;counter=1"
    );

    wireshark::require_decoder();
    let directory = work_directory("second");
    let message = invite(&headers, "sip:+15550199@carrier.example.test");
    let dissected = dissect(&directory, &message, &["sip.History-Info", "sip.Diversion"]);
    assert_eq!(dissected.field(0), history_info);
    assert_eq!(dissected.field(1), diversion);
    // Both indexes and both causes survived the trip through the dissector.
    for expected in [
        "index=1",
        "index=2",
        "index=3",
        "cause%3D302",
        "cause%3D486",
    ] {
        assert!(
            dissected.fields[0].contains(expected),
            "{expected} is missing from {}",
            dissected.fields[0]
        );
    }
    assert!(!dissected.verbose.contains("Malformed"));
    assert!(!dissected.verbose.contains("Unrecognised SIP header"));
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_chain_a_peer_wrote_cannot_put_a_route_header_on_the_leg_we_send() {
    // The injection this matters for: siphon-sip writes a control-supplied header raw, so a carriage
    // return carried through from a peer's own INVITE would be a header of their choosing on a leg we
    // pay to send — a Route that sends the call wherever they like. The dissector is the right judge of
    // it, because it reads the bytes as a SIP stack does rather than as a string we wrote.
    let received = Received {
        history_info: vec![
            "<sip:+15550100@pbx.example.test>;index=1\r\nRoute: <sip:attacker.invalid;lr>"
                .to_owned(),
        ],
        diversion: Vec::new(),
    };
    let headers = diversion::headers(
        &received,
        &Hop {
            original: "sip:+15550100@pbx.example.test",
            diverting: "sip:+15550100@pbx.example.test",
            target: "sip:+15550188@carrier.example.test",
            reason: DivertReason::Unconditional,
            own_host: "pbx.example.test",
        },
        DiversionHeaders::Both,
    );
    wireshark::require_decoder();
    let directory = work_directory("injection");
    let message = invite(&headers, "sip:+15550188@carrier.example.test");
    let dissected = dissect(
        &directory,
        &message,
        &["sip.History-Info", "sip.Route", "sip.Route.uri"],
    );
    assert!(
        !dissected.field(0).is_empty(),
        "the header did not survive at all: {:?}",
        dissected.fields
    );
    // The dissector, not a string search of ours, is what says there is no Route header: the attacker's
    // text is still in the History-Info value, harmlessly, and only a SIP parser can tell the difference
    // between text inside a header and a header of its own.
    assert_eq!(
        dissected.field(1),
        "",
        "a peer's carriage return became a Route header on the leg we send: {:?}",
        dissected.fields
    );
    assert_eq!(dissected.field(2), "", "{:?}", dissected.fields);
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn the_decoder_says_so_when_a_header_name_is_wrong_so_a_pass_on_the_right_one_means_something() {
    wireshark::require_decoder();
    let directory = work_directory("control");
    // The same message, with `History-Info` misspelt and nothing else changed. If the checks above
    // could pass on any message at all, this one would pass them too.
    let headers = vec![
        (
            "Histry-Info".to_owned(),
            value_of(&first_divert(), "History-Info").to_owned(),
        ),
        (
            "Diversion".to_owned(),
            value_of(&first_divert(), "Diversion").to_owned(),
        ),
    ];
    let message = invite(&headers, "sip:+15550188@carrier.example.test");
    let dissected = dissect(&directory, &message, &["sip.History-Info", "sip.Diversion"]);
    assert!(
        dissected.verbose.contains("Unrecognised SIP header"),
        "a header name Wireshark does not know went unremarked, so it would not have caught ours \
         either:\n{}",
        dissected.verbose
    );
    assert_eq!(
        dissected.field(0),
        "",
        "the misspelt header still filled sip.History-Info, so the field says nothing about the name"
    );
    // And the header that is spelt correctly in the same message still reads back, so the control is
    // about the name and not about the message being unreadable.
    assert_eq!(dissected.field(1), value_of(&first_divert(), "Diversion"));
    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn wireshark_reads_back_a_chain_whose_carried_hops_were_rewritten_to_name_us() {
    // A chain the way a carrier writes one: its own switch's address and port, a display name,
    // `user=phone`, a transport parameter, and a header smuggled into the URI. Rewriting it is string
    // surgery on a peer's syntax, so the result is held to a decoder that does not share our parser.
    let received = Received {
        history_info: vec![
            "\"Sales\" <sip:+15550100@198.51.100.21:5060;user=phone;transport=udp\
             ?Route=%3Csip%3A198.51.100.22%3E&Reason=SIP%3Bcause%3D302>;index=1"
                .to_owned(),
        ],
        diversion: vec![
            "<sip:+15550100@[2001:db8::21]:5060;user=phone>;reason=unconditional;counter=1"
                .to_owned(),
        ],
    };
    let headers = diversion::headers(
        &received,
        &Hop {
            original: "sip:+15550100@pbx.example.test",
            diverting: "sip:201@pbx.example.test",
            target: "sip:+15550188@carrier.example.test",
            reason: DivertReason::NoAnswer,
            own_host: "pbx.example.test",
        },
        DiversionHeaders::Both,
    );
    let history_info = value_of(&headers, "History-Info");
    let diversion = value_of(&headers, "Diversion");
    assert_eq!(
        history_info,
        "\"Sales\" <sip:+15550100@pbx.example.test;user=phone?Reason=SIP%3Bcause%3D302>;index=1, \
         <sip:201@pbx.example.test?Reason=SIP%3Bcause%3D408>;index=2, \
         <sip:+15550188@carrier.example.test>;index=3"
    );
    assert_eq!(
        diversion,
        "<sip:201@pbx.example.test>;reason=no-answer;counter=1, \
         <sip:+15550100@pbx.example.test;user=phone>;reason=unconditional;counter=1"
    );

    wireshark::require_decoder();
    let directory = work_directory("hidden");
    let message = invite(&headers, "sip:+15550188@carrier.example.test");
    let dissected = dissect(&directory, &message, &["sip.History-Info", "sip.Diversion"]);
    assert_eq!(dissected.field(0), history_info);
    assert_eq!(dissected.field(1), diversion);
    for field in [dissected.field(0), dissected.field(1)] {
        for upstream in ["198.51.100", "2001:db8", "transport=", "Route="] {
            assert!(
                !field.contains(upstream),
                "{upstream} reached the wire: {field}"
            );
        }
    }
    assert!(
        !dissected.verbose.contains("Malformed"),
        "{}",
        dissected.verbose
    );
    assert!(
        !dissected.verbose.contains("Unrecognised SIP header"),
        "{}",
        dissected.verbose
    );
    std::fs::remove_dir_all(&directory).ok();
}

/// What the executor commands when 201's own forwarding sends a call placed to 201 on to a number outside,
/// then the headers the adapter builds from that command with the same function it uses for a Divert block.
///
/// Driven from the real direct-dial flow (`auto_ring_flow`), so what is asserted is the chain from an
/// extension's setting to the wire: the executor's command names the diverting party and the reason, and
/// the headers are built from nothing else.
fn forwarded_by_201(forwarding: Forwarding, events: &[Event]) -> Vec<(String, String)> {
    let directory = StaticDirectory::new()
        .with_extension("201", true)
        .with_forwarding_trunk("carrier")
        .with_forwarding("201", forwarding);
    let flow = std::sync::Arc::new(auto_ring_flow("201", &directory));
    let now: jiff::Timestamp = "2026-09-16T15:28:00Z".parse().expect("a time");
    let (mut executor, mut commands) = CallExecutor::start(
        flow,
        CallInfo {
            caller_number: "+15550142".to_owned(),
            caller_withheld: false,
            caller_name: String::new(),
            dialled_number: "201".to_owned(),
            inbound: None,
        },
        now,
        &directory,
    );
    for event in events {
        commands.extend(executor.handle(now, event.clone(), &directory));
    }
    let divert = commands
        .into_iter()
        .find_map(|command| match command {
            FlowCommand::Divert {
                original_number,
                diverting_number,
                reason,
                target,
                ..
            } => Some((original_number, diverting_number, reason, target)),
            _ => None,
        })
        .expect("the extension's forwarding commanded a divert");
    let (original_number, diverting_number, reason, target) = divert;
    assert!(
        matches!(&target, siphon_pbx_flow::executor::DivertTo::Number { number, .. } if number == "+15550188"),
        "{target:?}"
    );
    diversion::headers(
        &Received::default(),
        &Hop {
            original: &format!("sip:{original_number}@pbx.example.test"),
            diverting: &format!("sip:{diverting_number}@pbx.example.test"),
            target: "sip:+15550188@carrier.example.test",
            reason,
            own_host: "pbx.example.test",
        },
        DiversionHeaders::Both,
    )
}

fn forward_to_the_number(always: bool, busy: bool, no_answer: bool) -> Forwarding {
    let target = || {
        Some(ForwardTarget::Number {
            number: "+15550188".to_owned(),
        })
    };
    Forwarding {
        always: always.then(target).flatten(),
        busy: busy.then(target).flatten(),
        no_answer: no_answer.then(target).flatten(),
        no_answer_seconds: 20,
    }
}

#[test]
fn wireshark_reads_back_the_diversion_of_a_call_an_extension_forwarded_to_a_number() {
    wireshark::require_decoder();
    // Each forward carries its own reason on the wire, which is what a carrier or a mailbox reads. The
    // three cases are one executor, three settings, three different Diversion headers.
    for (forwarding, events, reason) in [
        (
            forward_to_the_number(true, false, false),
            vec![],
            "unconditional",
        ),
        (
            forward_to_the_number(false, true, false),
            vec![Event::RingBusy],
            "user-busy",
        ),
        (
            forward_to_the_number(false, false, true),
            vec![Event::RingNoAnswer],
            "no-answer",
        ),
    ] {
        let headers = forwarded_by_201(forwarding, &events);
        let diversion = value_of(&headers, "Diversion");
        assert_eq!(
            diversion,
            format!("<sip:201@pbx.example.test>;reason={reason};counter=1"),
            "the builder's own value"
        );
        let directory = work_directory(&format!("forward-{reason}"));
        let message = invite(&headers, "sip:+15550188@carrier.example.test");
        let dissected = dissect(
            &directory,
            &message,
            &["sip.Diversion", "sip.History-Info", "sip.Method"],
        );
        assert_eq!(dissected.field(2), "INVITE", "{:?}", dissected.fields);
        // The diverting party is extension 201 and the reason is the one the setting means, as the
        // dissector reads them back.
        assert_eq!(dissected.field(0), diversion, "{reason}");
        // The call was placed to 201 and 201 forwarded it, so the first hop is 201 with the cause that
        // says why (RFC 4458: 302 unconditional, 486 busy, 408 no answer), and the target is the second.
        let cause = match reason {
            "unconditional" => 302,
            "user-busy" => 486,
            _ => 408,
        };
        assert_eq!(
            dissected.field(1),
            format!(
                "<sip:201@pbx.example.test?Reason=SIP%3Bcause%3D{cause}>;index=1, \
                 <sip:+15550188@carrier.example.test>;index=2"
            ),
            "{reason}"
        );
        assert!(!dissected.verbose.contains("Malformed"), "{reason}");
        assert!(
            !dissected.verbose.contains("Unrecognised SIP header"),
            "{reason}"
        );
        std::fs::remove_dir_all(&directory).ok();
    }
}

#[test]
fn an_extension_with_no_forward_set_commands_no_divert_so_there_is_no_diversion_to_decode() {
    // The negative's positive control is the test above: the same flow and call, with the forward set,
    // commands one. Here nothing is set, and the ring is an ordinary one.
    let directory = StaticDirectory::new().with_extension("201", true);
    let flow = std::sync::Arc::new(auto_ring_flow("201", &directory));
    let now: jiff::Timestamp = "2026-09-16T15:28:00Z".parse().expect("a time");
    let (_, commands) = CallExecutor::start(
        flow,
        CallInfo {
            caller_number: "+15550142".to_owned(),
            caller_withheld: false,
            caller_name: String::new(),
            dialled_number: "201".to_owned(),
            inbound: None,
        },
        now,
        &directory,
    );
    assert!(
        commands
            .iter()
            .any(|command| matches!(command, FlowCommand::Ring { .. })),
        "{commands:?}"
    );
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, FlowCommand::Divert { .. })),
        "{commands:?}"
    );
}
