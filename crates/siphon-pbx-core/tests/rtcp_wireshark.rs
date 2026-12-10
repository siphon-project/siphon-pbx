//! The RTCP fields a round trip is worked out from, read by a decoder that is not ours.
//!
//! The round trip rests on one equality: a receiver report's "last SR" field is the middle 32 bits of
//! the NTP timestamp of a sender report. Our reader of the sender report and our reader of the receiver
//! report could share a mistake about where those bits sit and still agree with each other, so this
//! test hands packets with known fields to `tshark` and checks that what Wireshark reads (the NTP
//! seconds and fraction of the sender report, the LSR, DLSR and jitter of the report block) is what our
//! readers produce.
//!
//! Without `tshark` and `text2pcap` this test FAILS, naming the tool and how to install it.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/wireshark.rs"]
mod wireshark;

use siphon_pbx_core::capture::rtcp;

/// A sender report with no report blocks (RFC 3550 section 6.4.1).
fn sender_report(sender: u32, ntp_seconds: u32, ntp_fraction: u32) -> Vec<u8> {
    let mut packet = vec![0x80, 200];
    packet.extend(6u16.to_be_bytes());
    packet.extend(sender.to_be_bytes());
    packet.extend(ntp_seconds.to_be_bytes());
    packet.extend(ntp_fraction.to_be_bytes());
    packet.extend([0; 12]);
    packet
}

/// A receiver report with one block (RFC 3550 section 6.4.2).
fn receiver_report(reporter: u32, source: u32, jitter: u32, lsr: u32, dlsr: u32) -> Vec<u8> {
    let mut packet = vec![0x81, 201];
    packet.extend(7u16.to_be_bytes());
    packet.extend(reporter.to_be_bytes());
    packet.extend(source.to_be_bytes());
    packet.push(13); // fraction lost
    packet.extend([0, 0, 5]); // cumulative lost
    packet.extend(2000u32.to_be_bytes()); // extended highest sequence number
    packet.extend(jitter.to_be_bytes());
    packet.extend(lsr.to_be_bytes());
    packet.extend(dlsr.to_be_bytes());
    packet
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

fn work_directory(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("siphon-pbx-rtcp-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a working directory");
    directory
}

/// The fields tshark reads from one RTCP packet sent over UDP port 5005, tab separated, in the order
/// asked for.
fn dissect(directory: &Path, packet: &[u8], fields: &[&str]) -> Vec<String> {
    let dump = directory.join("packet.txt");
    let capture = directory.join("packet.pcap");
    std::fs::write(&dump, hex_dump(packet)).expect("write the hex dump");
    let converted = Command::new("text2pcap")
        .args([
            "-q",
            "-i",
            "17",
            "-4",
            "192.0.2.10,192.0.2.20",
            "-u",
            "5005,5005",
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
    let mut command = Command::new("tshark");
    command
        .arg("-r")
        .arg(&capture)
        .args(["-d", "udp.port==5005,rtcp", "-T", "fields"]);
    for field in fields {
        command.args(["-e", field]);
    }
    let read = command.output().expect("run tshark");
    assert!(
        read.status.success(),
        "tshark failed: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    String::from_utf8_lossy(&read.stdout)
        .trim_end()
        .split('\t')
        .map(str::to_owned)
        .collect()
}

/// tshark prints some fields in decimal and the identifiers in hex; both are read as the number.
fn number(text: &str) -> u32 {
    match text.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).expect("hex number"),
        None => text.parse().expect("decimal number"),
    }
}

#[test]
fn wireshark_reads_back_the_sender_report_and_the_echo_our_readers_match_on() {
    wireshark::require_decoder();
    let directory = work_directory("echo");

    // NTP seconds 0xe9a4_1234, fraction 0x8000_0000: the middle 32 bits are 0x1234 then 0x8000.
    let sender = sender_report(0x1111_1111, 0xe9a4_1234, 0x8000_0000);
    let seen = dissect(
        &directory,
        &sender,
        &[
            "rtcp.senderssrc",
            "rtcp.timestamp.ntp.msw",
            "rtcp.timestamp.ntp.lsw",
        ],
    );
    assert_eq!(number(&seen[0]), 0x1111_1111, "the sender SSRC");
    let seconds = number(&seen[1]);
    let fraction = number(&seen[2]);
    assert_eq!(seconds, 0xe9a4_1234);
    assert_eq!(fraction, 0x8000_0000);
    // What Wireshark says the middle 32 bits are, worked out from its own reading of the packet.
    let middle32 = ((seconds & 0xffff) << 16) | (fraction >> 16);
    assert_eq!(middle32, 0x1234_8000);
    let ours = rtcp::sender_reports(&sender);
    assert_eq!(ours.len(), 1);
    assert_eq!(ours[0].sender, 0x1111_1111);
    assert_eq!(ours[0].ntp_middle32, middle32);

    // The receiver report that echoes it: LSR 0x1234_8000, held 0x1000/65536 s, jitter 960 ticks.
    let report = receiver_report(0x2222_2222, 0x1111_1111, 960, middle32, 0x1000);
    let seen = dissect(
        &directory,
        &report,
        &[
            "rtcp.ssrc.identifier",
            "rtcp.ssrc.jitter",
            "rtcp.ssrc.lsr",
            "rtcp.ssrc.dlsr",
        ],
    );
    assert_eq!(
        number(&seen[0]),
        0x1111_1111,
        "the block reports on the sender's SSRC"
    );
    assert_eq!(number(&seen[1]), 960);
    assert_eq!(number(&seen[2]), middle32);
    assert_eq!(number(&seen[3]), 4096);
    let ours = rtcp::reports(&report);
    assert_eq!(ours.len(), 1);
    assert_eq!(ours[0].source, 0x1111_1111);
    assert_eq!(ours[0].jitter, 960);
    assert_eq!(ours[0].last_sender_report, middle32);
    assert_eq!(ours[0].delay_since_last_sender_report, 4096);

    std::fs::remove_dir_all(&directory).expect("clean up");
}
