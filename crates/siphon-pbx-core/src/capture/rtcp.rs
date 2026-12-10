//! What the captured RTCP says about how a call sounded.
//!
//! Receiver reports (RFC 3550 section 6.4) carry what the far end heard: how much it lost, how much
//! the arrival times jittered, and enough to work out the round trip. From those three the E-model
//! (ITU-T G.107) gives an R factor, and from R a mean opinion score, which is the number people
//! actually look at.
//!
//! Nothing here decodes media: it reads report blocks out of the RTCP already captured for every
//! call, so a call's quality is known without asking anyone to turn anything on.
//!
//! siphon-rtp works out its own score from the media it carries, which is the better number for the
//! leg it handles. These reports are the far end's view of the same call, and they arrive every few
//! seconds while it is still up, so a call that is going wrong shows it before it ends.

use jiff::Timestamp;

/// Seconds between the NTP epoch (1900) and the Unix epoch (1970).
const NTP_EPOCH_OFFSET: i64 = 2_208_988_800;

/// RTCP packet types (RFC 3550 section 12.1).
const SENDER_REPORT: u8 = 200;
const RECEIVER_REPORT: u8 = 201;
/// A report block is six 32-bit words.
const REPORT_BLOCK_LEN: usize = 24;

/// One receiver report block, as the far end sent it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Report {
    /// The stream being reported on.
    pub source: u32,
    /// Share of packets lost since the last report, in 1/256ths.
    pub fraction_lost: u8,
    /// Packets lost since the stream started.
    pub packets_lost: i32,
    /// Arrival jitter, in RTP timestamp units.
    pub jitter: u32,
    /// Middle 32 bits of the NTP timestamp of the last sender report heard, or 0.
    pub last_sender_report: u32,
    /// Time between receiving that report and sending this one, in 1/65536ths of a second.
    pub delay_since_last_sender_report: u32,
}

impl Report {
    /// The share of packets lost since the last report, as a percentage.
    pub fn loss_percent(&self) -> f64 {
        f64::from(self.fraction_lost) * 100.0 / 256.0
    }

    /// Jitter in milliseconds, for a stream at `clock_rate` (8000 for narrowband telephony).
    pub fn jitter_ms(&self, clock_rate: u32) -> f64 {
        if clock_rate == 0 {
            return 0.0;
        }
        f64::from(self.jitter) * 1000.0 / f64::from(clock_rate)
    }
}

/// Every report block in a compound RTCP packet. Packets that are not RTCP, or are cut short, give
/// nothing rather than an error: a capture is best effort.
pub fn reports(payload: &[u8]) -> Vec<Report> {
    let mut reports = Vec::new();
    let mut at = 0;
    while at + 4 <= payload.len() {
        let first = payload[at];
        if first >> 6 != 2 {
            break; // not RTCP version 2
        }
        let count = usize::from(first & 0x1f);
        let kind = payload[at + 1];
        let words = usize::from(u16::from_be_bytes([payload[at + 2], payload[at + 3]]));
        let length = (words + 1) * 4;
        let blocks_at = match kind {
            SENDER_REPORT => at + 28, // header, SSRC, then 20 bytes of sender information
            RECEIVER_REPORT => at + 8, // header, SSRC
            _ => {
                at += length;
                continue;
            }
        };
        for index in 0..count {
            let start = blocks_at + index * REPORT_BLOCK_LEN;
            let Some(block) = payload.get(start..start + REPORT_BLOCK_LEN) else {
                break;
            };
            reports.push(Report {
                source: u32::from_be_bytes([block[0], block[1], block[2], block[3]]),
                fraction_lost: block[4],
                packets_lost: signed24([block[5], block[6], block[7]]),
                jitter: u32::from_be_bytes([block[12], block[13], block[14], block[15]]),
                last_sender_report: u32::from_be_bytes([
                    block[16], block[17], block[18], block[19],
                ]),
                delay_since_last_sender_report: u32::from_be_bytes([
                    block[20], block[21], block[22], block[23],
                ]),
            });
        }
        if length == 0 {
            break;
        }
        at += length;
    }
    reports
}

/// A sender report, reduced to what a receiver report can be matched against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SenderReport {
    /// The SSRC that sent it.
    pub sender: u32,
    /// The middle 32 bits of its NTP timestamp: what a receiver echoes back as the report's
    /// "last sender report" field.
    pub ntp_middle32: u32,
}

/// Every sender report in a compound RTCP packet (RFC 3550 section 6.4.1: header, sender SSRC, then
/// the 64-bit NTP timestamp, of which a receiver echoes the middle 32 bits).
pub fn sender_reports(payload: &[u8]) -> Vec<SenderReport> {
    let mut found = Vec::new();
    let mut at = 0;
    while at + 4 <= payload.len() {
        if payload[at] >> 6 != 2 {
            break;
        }
        let words = usize::from(u16::from_be_bytes([payload[at + 2], payload[at + 3]]));
        let length = (words + 1) * 4;
        if payload[at + 1] == SENDER_REPORT
            && let Some(head) = payload.get(at + 4..at + 16)
        {
            found.push(SenderReport {
                sender: u32::from_be_bytes([head[0], head[1], head[2], head[3]]),
                // Past the SSRC come the NTP seconds (head[4..8]) and its fraction (head[8..12]):
                // the low 16 bits of the one and the high 16 bits of the other are the four bytes
                // where they meet.
                ntp_middle32: u32::from_be_bytes([head[6], head[7], head[8], head[9]]),
            });
        }
        at += length;
    }
    found
}

/// The cumulative-lost field is a signed 24-bit number.
fn signed24(bytes: [u8; 3]) -> i32 {
    let value = i32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]);
    if value & 0x0080_0000 != 0 {
        value - 0x0100_0000
    } else {
        value
    }
}

/// The middle 32 bits of the NTP timestamp of an instant: the low 16 bits of the seconds and the
/// high 16 bits of the fraction, which is the form RTCP reports carry (RFC 3550 section 6.4.1).
pub fn ntp_middle32(at: Timestamp) -> u32 {
    let seconds = at.as_second().saturating_add(NTP_EPOCH_OFFSET).max(0);
    let fraction = (f64::from(at.subsec_nanosecond().max(0)) / 1e9 * f64::from(u32::MAX)) as u32;
    let seconds = u32::try_from(seconds & 0xffff).unwrap_or(0);
    (seconds << 16) | (fraction >> 16)
}

/// The round trip to whoever sent this report (RFC 3550 section 6.4.1): the time between the sender
/// report it answers and the report itself, less the time the far end held it.
///
/// Both instants are when the packets were *captured*, so no endpoint's clock enters into it; the
/// caller has to have matched the report to a sender report it actually captured going the other way
/// (see `capture::quality`). `None` when the report answers no sender report (`LSR` of zero), or when
/// the arithmetic gives something a call cannot have.
pub fn round_trip_ms(
    report_captured_at: Timestamp,
    sender_report_captured_at: Timestamp,
    report: &Report,
) -> Option<f64> {
    if report.last_sender_report == 0 {
        return None;
    }
    let since_sender_report = report_captured_at
        .duration_since(sender_report_captured_at)
        .as_secs_f64()
        * 1000.0;
    let held = f64::from(report.delay_since_last_sender_report) * 1000.0 / 65_536.0;
    let milliseconds = since_sender_report - held;
    // Beyond ten seconds, or before the report could have been answered, the captures disagree
    // rather than the network being slow.
    (0.0..10_000.0)
        .contains(&milliseconds)
        .then_some(milliseconds)
}

/// How a call sounded, gathered from all its reports.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Quality {
    /// Reports seen.
    pub reports: usize,
    /// The worst loss any report showed, as a percentage.
    pub worst_loss_percent: f64,
    /// Loss over the whole call, weighted by how much each report covered.
    pub mean_loss_percent: f64,
    /// The worst jitter any report showed, in milliseconds.
    pub worst_jitter_ms: f64,
    pub mean_jitter_ms: f64,
    /// Round trip from the last report that carried one, in milliseconds.
    pub round_trip_ms: Option<f64>,
    /// The E-model score for the call at its worst.
    pub mos: f64,
}

/// Summarise a call's reports. `clock_rate` is the media clock (8000 for G.711).
pub fn quality(reports: &[Report], clock_rate: u32, round_trip_ms: Option<f64>) -> Option<Quality> {
    if reports.is_empty() {
        return None;
    }
    let count = reports.len() as f64;
    let losses: Vec<f64> = reports.iter().map(Report::loss_percent).collect();
    let jitters: Vec<f64> = reports
        .iter()
        .map(|report| report.jitter_ms(clock_rate))
        .collect();
    let worst_loss = losses.iter().copied().fold(0.0, f64::max);
    let worst_jitter = jitters.iter().copied().fold(0.0, f64::max);
    let mean_loss = losses.iter().sum::<f64>() / count;
    let mean_jitter = jitters.iter().sum::<f64>() / count;
    Some(Quality {
        reports: reports.len(),
        worst_loss_percent: worst_loss,
        mean_loss_percent: mean_loss,
        worst_jitter_ms: worst_jitter,
        mean_jitter_ms: mean_jitter,
        round_trip_ms,
        mos: mos(worst_loss, worst_jitter, round_trip_ms.unwrap_or(0.0)),
    })
}

/// The mean opinion score the E-model gives for this loss, jitter and round trip.
///
/// ITU-T G.107: a transmission rating R starts at 93.2 for a clean narrowband call and loses ground
/// to delay (Id) and to what the codec and the losses do to it (Ie-eff), then maps to a score
/// between 1 and 4.5.
///
/// The assumptions are G.711 with packet loss concealment (the impairment at no loss is zero and the
/// robustness factor is 25.1, from ITU-T G.113 appendix I) and a jitter buffer holding back twice
/// the reported jitter, plus 10 ms for packetisation.
pub fn mos(loss_percent: f64, jitter_ms: f64, round_trip_ms: f64) -> f64 {
    let one_way_ms = round_trip_ms / 2.0 + jitter_ms * 2.0 + PACKETISATION_MS;
    let r =
        (R_CLEAN - delay_impairment(one_way_ms) - loss_impairment(loss_percent)).clamp(0.0, 100.0);
    let score = 1.0 + 0.035 * r + r * (r - 60.0) * (100.0 - r) * 7.10e-6;
    (score.clamp(1.0, 4.5) * 100.0).round() / 100.0
}

/// The rating a clean narrowband call starts from (ITU-T G.107 with default values).
const R_CLEAN: f64 = 93.2;
/// What packetisation and the codec add to the one-way delay.
const PACKETISATION_MS: f64 = 10.0;
/// Where delay starts to hurt much faster (ITU-T G.107 section 7.4).
const DELAY_KNEE_MS: f64 = 177.3;
/// G.711 with packet loss concealment: no impairment of its own, and this robust to loss
/// (ITU-T G.113 appendix I).
const CODEC_IMPAIRMENT: f64 = 0.0;
const LOSS_ROBUSTNESS: f64 = 25.1;

/// Id: what one-way delay alone costs.
fn delay_impairment(one_way_ms: f64) -> f64 {
    0.024 * one_way_ms + 0.11 * (one_way_ms - DELAY_KNEE_MS).max(0.0)
}

/// Ie-eff: what the codec and the lost packets cost together.
fn loss_impairment(loss_percent: f64) -> f64 {
    let loss = loss_percent.max(0.0);
    CODEC_IMPAIRMENT + (95.0 - CODEC_IMPAIRMENT) * loss / (loss + LOSS_ROBUSTNESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A receiver report with one block, built from the layout in RFC 3550 section 6.4.2.
    fn receiver_report(fraction_lost: u8, cumulative: i32, jitter: u32, dlsr: u32) -> Vec<u8> {
        let mut packet = vec![0x81, RECEIVER_REPORT]; // version 2, one report block
        packet.extend(7u16.to_be_bytes()); // 8 words after the first
        packet.extend(0x1234_5678u32.to_be_bytes()); // reporter
        packet.extend(0xdead_beefu32.to_be_bytes()); // the stream reported on
        packet.push(fraction_lost);
        packet.extend(&cumulative.to_be_bytes()[1..4]);
        packet.extend(1000u32.to_be_bytes()); // extended highest sequence number
        packet.extend(jitter.to_be_bytes());
        packet.extend(0xaabb_ccddu32.to_be_bytes()); // last sender report
        packet.extend(dlsr.to_be_bytes());
        packet
    }

    /// A sender report with no report blocks (RFC 3550 section 6.4.1).
    fn sender_report_packet(sender: u32, ntp_seconds: u32, ntp_fraction: u32) -> Vec<u8> {
        let mut packet = vec![0x80, SENDER_REPORT];
        packet.extend(6u16.to_be_bytes()); // 7 words after the first
        packet.extend(sender.to_be_bytes());
        packet.extend(ntp_seconds.to_be_bytes());
        packet.extend(ntp_fraction.to_be_bytes());
        packet.extend([0; 12]); // RTP timestamp, packet count, octet count
        packet
    }

    #[test]
    fn a_receiver_report_reads_back_field_for_field() {
        let reports = reports(&receiver_report(26, 42, 160, 0x0001_0000));
        assert_eq!(reports.len(), 1);
        let report = reports[0];
        assert_eq!(report.source, 0xdead_beef);
        assert_eq!(report.fraction_lost, 26);
        assert_eq!(report.packets_lost, 42);
        assert_eq!(report.jitter, 160);
        assert_eq!(report.last_sender_report, 0xaabb_ccdd);
        assert_eq!(report.delay_since_last_sender_report, 0x0001_0000);
        // 26/256 is just over ten percent; 160 ticks at 8 kHz is 20 ms.
        assert!((report.loss_percent() - 10.156).abs() < 0.01);
        assert!((report.jitter_ms(8000) - 20.0).abs() < 0.001);
    }

    #[test]
    fn a_negative_cumulative_loss_stays_negative() {
        // More packets arrived than were expected (duplicates), which RFC 3550 reports as negative.
        let reports = reports(&receiver_report(0, -3, 0, 0));
        assert_eq!(reports[0].packets_lost, -3);
    }

    #[test]
    fn a_compound_packet_gives_every_report_block() {
        let mut sender_report = vec![0x81, SENDER_REPORT];
        sender_report.extend(12u16.to_be_bytes());
        sender_report.extend(0x1111_1111u32.to_be_bytes()); // sender
        sender_report.extend([0; 20]); // sender information
        sender_report.extend(0x2222_2222u32.to_be_bytes()); // the stream reported on
        sender_report.push(13);
        sender_report.extend([0, 0, 5]);
        sender_report.extend(2000u32.to_be_bytes());
        sender_report.extend(80u32.to_be_bytes());
        sender_report.extend([0; 8]);

        let mut compound = sender_report;
        compound.extend(receiver_report(0, 0, 40, 0));
        let reports = reports(&compound);
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].source, 0x2222_2222);
        assert_eq!(reports[0].packets_lost, 5);
        assert_eq!(reports[1].source, 0xdead_beef);
    }

    #[test]
    fn what_is_not_rtcp_gives_nothing() {
        assert!(reports(b"INVITE sip:201@pbx.example SIP/2.0").is_empty());
        assert!(reports(&[]).is_empty());
        assert!(
            reports(&[0x81, RECEIVER_REPORT, 0, 7]).is_empty(),
            "cut short"
        );
    }

    #[test]
    fn the_score_follows_g_107() {
        // Nothing lost, no jitter, no round trip: 10 ms of packetisation costs 0.24 of R, so
        // R = 92.96, which the G.107 mapping turns into 4.41. The best narrowband can do.
        let clean = mos(0.0, 0.0, 0.0);
        assert!((clean - 4.41).abs() < 0.01, "{clean}");

        // Five percent lost: Ie-eff = 95 × 5 / (5 + 25.1) = 15.78, so R = 77.2 and the score is 3.9.
        let lossy = mos(5.0, 0.0, 0.0);
        assert!((lossy - 3.92).abs() < 0.02, "{lossy}");

        // Twenty percent is a call nobody can follow.
        let bad = mos(20.0, 0.0, 0.0);
        assert!(bad < 2.8, "{bad}");

        // Half a second of round trip is past the knee: 250 ms one way, plus 10 ms of
        // packetisation, costs 0.024 × 260 plus 0.11 × (260 - 177.3), so R = 77.9 and the score
        // lands just under four.
        let slow = mos(0.0, 0.0, 500.0);
        assert!((slow - 3.94).abs() < 0.02, "{slow}");
        assert!(slow < clean);

        // Jitter counts twice, because the buffer has to hold that much back.
        assert!(mos(0.0, 60.0, 0.0) < mos(0.0, 20.0, 0.0));

        // The score never leaves the scale.
        assert!(mos(100.0, 500.0, 2000.0) >= 1.0);
        assert!(mos(0.0, 0.0, 0.0) <= 4.5);
    }

    #[test]
    fn the_impairments_are_the_ones_the_standard_names() {
        // No delay, no impairment; the knee only bites past 177.3 ms.
        assert!((delay_impairment(0.0)).abs() < 1e-9);
        assert!((delay_impairment(100.0) - 2.4).abs() < 1e-9);
        assert!((delay_impairment(277.3) - (0.024 * 277.3 + 11.0)).abs() < 1e-9);
        // Loss of nothing impairs nothing; loss tends towards 95 as it rises.
        assert!((loss_impairment(0.0)).abs() < 1e-9);
        assert!((loss_impairment(25.1) - 47.5).abs() < 1e-6);
        assert!(loss_impairment(100.0) > 75.0);
    }

    #[test]
    fn the_round_trip_is_the_time_between_two_captures_less_the_time_the_report_was_held() {
        let sender_report_at: Timestamp = "2026-09-16T15:28:00Z".parse().expect("timestamp");
        let report_at = sender_report_at
            .checked_add(jiff::SignedDuration::from_millis(250))
            .expect("in range");
        let report = Report {
            source: 1,
            fraction_lost: 0,
            packets_lost: 0,
            jitter: 0,
            last_sender_report: 0x1234_8000,
            // 0x1000 / 65536 s = 62.5 ms held by the far end.
            delay_since_last_sender_report: 0x1000,
        };
        // 250 ms between the captures, less 62.5 ms held: exactly 187.5 ms.
        let round_trip = round_trip_ms(report_at, sender_report_at, &report).expect("a round trip");
        assert!((round_trip - 187.5).abs() < 1e-6, "{round_trip}");

        // LSR of zero: the far end had heard no sender report.
        let no_sender_report = Report {
            last_sender_report: 0,
            ..report
        };
        assert_eq!(
            round_trip_ms(report_at, sender_report_at, &no_sender_report),
            None
        );
        // Held for longer than the captures are apart: negative, so not a round trip.
        let held_too_long = Report {
            delay_since_last_sender_report: 0x8000, // 500 ms
            ..report
        };
        assert_eq!(
            round_trip_ms(report_at, sender_report_at, &held_too_long),
            None
        );
        // Answering a sender report from a minute earlier is a clock problem, not a slow network.
        let long_ago = sender_report_at
            .checked_sub(jiff::SignedDuration::from_secs(60))
            .expect("in range");
        assert_eq!(round_trip_ms(report_at, long_ago, &report), None);
    }

    #[test]
    fn the_middle_32_bits_of_a_captured_sender_report_are_read_where_rfc_3550_puts_them() {
        // NTP seconds 0xe9a4_1234 and fraction 0x8000_0000: the middle 32 bits are the low half of
        // the seconds (0x1234) then the high half of the fraction (0x8000).
        let packet = sender_report_packet(0x1111_1111, 0xe9a4_1234, 0x8000_0000);
        assert_eq!(
            sender_reports(&packet),
            vec![SenderReport {
                sender: 0x1111_1111,
                ntp_middle32: 0x1234_8000
            }]
        );
        assert!(sender_reports(&receiver_report(0, 0, 0, 0)).is_empty());
        assert!(sender_reports(&packet[..10]).is_empty(), "cut short");
    }

    #[test]
    fn a_calls_quality_takes_the_worst_report_and_the_average() {
        let good = Report {
            source: 1,
            fraction_lost: 0,
            packets_lost: 0,
            jitter: 40,
            last_sender_report: 0,
            delay_since_last_sender_report: 0,
        };
        let bad = Report {
            fraction_lost: 26,
            jitter: 400,
            ..good
        };
        let summary = quality(&[good, bad], 8000, Some(30.0)).expect("reports");
        assert_eq!(summary.reports, 2);
        assert!((summary.worst_loss_percent - 10.156).abs() < 0.01);
        assert!((summary.mean_loss_percent - 5.078).abs() < 0.01);
        assert!((summary.worst_jitter_ms - 50.0).abs() < 0.001);
        assert!((summary.mean_jitter_ms - 27.5).abs() < 0.001);
        assert_eq!(summary.round_trip_ms, Some(30.0));
        assert!(
            summary.mos < 3.5,
            "a call losing ten percent does not score well"
        );
        assert!(quality(&[], 8000, None).is_none());
    }
}
