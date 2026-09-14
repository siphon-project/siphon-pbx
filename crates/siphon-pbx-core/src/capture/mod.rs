//! Continuous capture: every SIP message and RTCP report, kept per call.
//!
//! siphon-sip and siphon-rtp send HEP to siphon-pbx, which files each packet under the call it
//! belongs to. Nothing has to be switched on per call: a call that went wrong an hour ago can be
//! read back, and exported as a pcap, because it was already captured.
//!
//! Storage is one partitioned table, a month per partition, so retention is a `DROP TABLE` rather
//! than a delete of millions of rows. At the volume an office makes (tens of kilobytes a call) that
//! is comfortable in Postgres; a carrier-scale deployment would put the same rows in a column store,
//! which is a change to this module alone.

pub mod hep;
pub mod pcap;
pub mod rtcp;

use std::net::IpAddr;
use std::time::SystemTime;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp, ToSpan};
use serde::Serialize;

use crate::TenantId;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::time;

/// How long captured packets are kept unless configured otherwise.
pub const DEFAULT_RETENTION_DAYS: u16 = 30;
/// The media clock captured RTCP is read against. Narrowband telephony, which is what a PBX carries.
const CLOCK_RATE: u32 = 8000;
/// The most packets one call's page or pcap reads.
pub const MAX_CALL_PACKETS: i64 = 5000;
/// How long before its claim a claimed call's packets still count as the call's: the INVITE is
/// captured before the call reaches its flow, and the senders' clocks are not exactly siphon-pbx's.
pub const CLAIM_LEAD: SignedDuration = SignedDuration::from_secs(60);

/// Whose captured traffic a read sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureScope<'a> {
    /// One organisation: only the calls it claimed, from shortly before each claim.
    Tenant(&'a TenantId),
    /// Everything, including traffic no organisation claimed: the operator's view.
    Everything,
}

impl CaptureScope<'_> {
    /// The organisation to keep to, for the query; `None` for everything.
    fn tenant(&self) -> Option<&str> {
        match self {
            Self::Tenant(tenant) => Some(tenant.as_str()),
            Self::Everything => None,
        }
    }
}

/// Keeps a packet only when the scope may see it. `$3` is the organisation (NULL for everything) and
/// `$4` the seconds before a claim that still count as the call's.
const SCOPE_CONDITION: &str = "($3::text IS NULL OR EXISTS (
        SELECT 1 FROM capture_claims
        WHERE capture_claims.call_id = capture_packets.call_id
          AND capture_claims.tenant_id = $3::text::uuid
          AND capture_packets.captured_at >= capture_claims.claimed_at - make_interval(secs => $4)))";

/// Claim a call's captured traffic for the organisation whose flow took it. The first claim for a
/// Call-ID wins, so a later call reusing it (by chance or on purpose) cannot expose the first call's
/// packets: `false` when a claim was already there.
pub async fn claim(
    database: &Database,
    tenant: &TenantId,
    call_id: &str,
    at: Timestamp,
) -> Result<bool> {
    let connection = database.get().await?;
    let claimed = connection
        .execute(
            "INSERT INTO capture_claims (call_id, tenant_id, claimed_at)
             VALUES ($1, $2::text::uuid, $3)
             ON CONFLICT (call_id) DO NOTHING",
            &[&call_id, &tenant.as_str(), &time::system_time(at)],
        )
        .await?;
    Ok(claimed == 1)
}

/// A packet on its way into storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    pub captured_at: Timestamp,
    pub call_id: String,
    pub protocol: i16,
    pub transport: i16,
    pub source_address: String,
    pub source_port: i32,
    pub destination_address: String,
    pub destination_port: i32,
    pub capture_id: i32,
    pub node: Option<String>,
    pub summary: Option<String>,
    pub payload: Vec<u8>,
}

impl Packet {
    /// File a captured packet under its call. `None` when it names no call: a packet nothing can be
    /// asked about later is not worth keeping.
    pub fn from_hep(captured: hep::Captured) -> Option<Self> {
        let call_id = captured
            .correlation_id
            .clone()
            .or_else(|| hep::sip_call_id(&captured.payload))?;
        let summary = (captured.protocol == hep::PROTOCOL_SIP)
            .then(|| hep::sip_summary(&captured.payload))
            .flatten();
        Some(Self {
            captured_at: instant(captured.seconds, captured.microseconds),
            call_id,
            protocol: i16::from(captured.protocol),
            transport: i16::from(captured.transport),
            source_address: captured.source.to_string(),
            source_port: i32::from(captured.source_port),
            destination_address: captured.destination.to_string(),
            destination_port: i32::from(captured.destination_port),
            capture_id: i32::try_from(captured.capture_id).unwrap_or(i32::MAX),
            node: captured.node,
            summary,
            payload: captured.payload,
        })
    }
}

fn instant(seconds: u32, microseconds: u32) -> Timestamp {
    let epoch = Timestamp::from_second(i64::from(seconds)).unwrap_or(Timestamp::UNIX_EPOCH);
    epoch
        .checked_add(SignedDuration::from_micros(i64::from(microseconds)))
        .unwrap_or(epoch)
}

/// Write a batch of packets. One statement, whatever the batch size.
pub async fn store(database: &Database, packets: &[Packet]) -> Result<u64> {
    if packets.is_empty() {
        return Ok(0);
    }
    let captured_at: Vec<SystemTime> = packets
        .iter()
        .map(|packet| time::system_time(packet.captured_at))
        .collect();
    let call_id: Vec<&str> = packets
        .iter()
        .map(|packet| packet.call_id.as_str())
        .collect();
    let protocol: Vec<i16> = packets.iter().map(|packet| packet.protocol).collect();
    let transport: Vec<i16> = packets.iter().map(|packet| packet.transport).collect();
    let source_address: Vec<&str> = packets
        .iter()
        .map(|packet| packet.source_address.as_str())
        .collect();
    let source_port: Vec<i32> = packets.iter().map(|packet| packet.source_port).collect();
    let destination_address: Vec<&str> = packets
        .iter()
        .map(|packet| packet.destination_address.as_str())
        .collect();
    let destination_port: Vec<i32> = packets
        .iter()
        .map(|packet| packet.destination_port)
        .collect();
    let capture_id: Vec<i32> = packets.iter().map(|packet| packet.capture_id).collect();
    let node: Vec<Option<&str>> = packets
        .iter()
        .map(|packet| packet.node.as_deref())
        .collect();
    let summary: Vec<Option<&str>> = packets
        .iter()
        .map(|packet| packet.summary.as_deref())
        .collect();
    let payload: Vec<&[u8]> = packets
        .iter()
        .map(|packet| packet.payload.as_slice())
        .collect();

    let connection = database.get().await?;
    let written = connection
        .execute(
            "INSERT INTO capture_packets (
                 captured_at, call_id, protocol, transport, source_address, source_port,
                 destination_address, destination_port, capture_id, node, summary, payload)
             SELECT * FROM unnest($1::timestamptz[], $2::text[], $3::smallint[], $4::smallint[],
                 $5::text[], $6::integer[], $7::text[], $8::integer[], $9::integer[], $10::text[],
                 $11::text[], $12::bytea[])",
            &[
                &captured_at,
                &call_id,
                &protocol,
                &transport,
                &source_address,
                &source_port,
                &destination_address,
                &destination_port,
                &capture_id,
                &node,
                &summary,
                &payload,
            ],
        )
        .await?;
    Ok(written)
}

fn month_start(date: Date) -> Result<Date> {
    Date::new(date.year(), date.month(), 1).map_err(|error| Error::Corrupt {
        what: "capture partition date",
        reason: error.to_string(),
    })
}

fn partition_name(start: Date) -> String {
    format!("capture_packets_{:04}_{:02}", start.year(), start.month())
}

/// Make sure this month and next month have a partition. Cheap enough to run at start and daily.
pub async fn ensure_partitions(database: &Database, now: Timestamp) -> Result<Vec<String>> {
    let connection = database.get().await?;
    let this_month = month_start(now.to_zoned(jiff::tz::TimeZone::UTC).date())?;
    let mut created = Vec::new();
    for offset in 0..2 {
        let start = this_month
            .checked_add(offset.month())
            .map_err(|error| Error::Corrupt {
                what: "capture partition date",
                reason: error.to_string(),
            })?;
        let end = start
            .checked_add(1.month())
            .map_err(|error| Error::Corrupt {
                what: "capture partition date",
                reason: error.to_string(),
            })?;
        let name = partition_name(start);
        connection
            .batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS {name} PARTITION OF capture_packets
                 FOR VALUES FROM ('{start}') TO ('{end}')"
            ))
            .await?;
        created.push(name);
    }
    Ok(created)
}

/// Drop partitions whose months ended before the retention window. Returns what it dropped.
pub async fn prune(
    database: &Database,
    retention_days: u16,
    now: Timestamp,
) -> Result<Vec<String>> {
    let cutoff = now
        .checked_sub(SignedDuration::from_hours(i64::from(retention_days) * 24))
        .unwrap_or(now)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date();
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT child.relname::text
             FROM pg_inherits
             JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
             JOIN pg_class child ON child.oid = pg_inherits.inhrelid
             WHERE parent.relname = 'capture_packets'",
            &[],
        )
        .await?;
    let mut dropped = Vec::new();
    for row in &rows {
        let name: String = row.get(0);
        let Some(start) = partition_month(&name) else {
            continue;
        };
        let Ok(end) = start.checked_add(1.month()) else {
            continue;
        };
        if end <= cutoff {
            connection
                .batch_execute(&format!("DROP TABLE IF EXISTS {name}"))
                .await?;
            dropped.push(name);
        }
    }
    // Claims go with the months they point into, a day later, so a call that crossed midnight at the
    // month's turn keeps its claim while its later packets are still there.
    connection
        .execute(
            "DELETE FROM capture_claims WHERE claimed_at < $1::text::date - interval '1 day'",
            &[&month_start(cutoff)?.to_string()],
        )
        .await?;
    Ok(dropped)
}

/// The month a partition covers, from the name this module gave it.
fn partition_month(name: &str) -> Option<Date> {
    let rest = name.strip_prefix("capture_packets_")?;
    let (year, month) = rest.split_once('_')?;
    Date::new(year.parse().ok()?, month.parse().ok()?, 1).ok()
}

/// The organisation whose flow took a call, and so claimed the call's captured traffic.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimedBy {
    pub organisation_id: TenantId,
    pub organisation: String,
}

/// The organisation that claimed a call's captured traffic, if one did.
pub async fn claim_of(database: &Database, call_id: &str) -> Result<Option<ClaimedBy>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT capture_claims.tenant_id::text, tenants.name
             FROM capture_claims JOIN tenants ON tenants.id = capture_claims.tenant_id
             WHERE capture_claims.call_id = $1",
            &[&call_id],
        )
        .await?;
    Ok(row.map(|row| ClaimedBy {
        organisation_id: TenantId::new(row.get::<_, String>(0)),
        organisation: row.get(1),
    }))
}

/// A call as the capture saw it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CallSummary {
    pub call_id: String,
    pub started_at: Timestamp,
    pub ended_at: Timestamp,
    pub packets: i64,
    pub sip_packets: i64,
    pub rtcp_packets: i64,
    /// The first line of the first SIP message: `INVITE sip:201@...`.
    pub first_line: Option<String>,
    pub source_address: String,
    pub destination_address: String,
    pub nodes: Vec<String>,
    /// The organisation whose flow took the call; `None` for traffic no flow took.
    pub claimed_by: Option<ClaimedBy>,
}

/// Calls the scope may see, captured since `since`, most recent first.
pub async fn recent_calls(
    database: &Database,
    scope: CaptureScope<'_>,
    since: Timestamp,
    limit: i64,
) -> Result<Vec<CallSummary>> {
    let sql = format!(
        "SELECT calls.*, capture_claims.tenant_id::text, tenants.name
         FROM (
             SELECT call_id,
                    min(captured_at) AS started_at,
                    max(captured_at) AS ended_at,
                    count(*) AS packets,
                    count(*) FILTER (WHERE protocol = 1) AS sip_packets,
                    count(*) FILTER (WHERE protocol = 5) AS rtcp_packets,
                    (array_remove(array_agg(summary ORDER BY captured_at), NULL))[1] AS first_line,
                    (array_agg(source_address ORDER BY captured_at))[1] AS source_address,
                    (array_agg(destination_address ORDER BY captured_at))[1] AS destination_address,
                    array_remove(array_agg(DISTINCT node), NULL) AS nodes
             FROM capture_packets
             WHERE captured_at >= $1 AND {SCOPE_CONDITION}
             GROUP BY call_id
             ORDER BY started_at DESC
             LIMIT $2
         ) AS calls
         LEFT JOIN capture_claims ON capture_claims.call_id = calls.call_id
         LEFT JOIN tenants ON tenants.id = capture_claims.tenant_id
         ORDER BY calls.started_at DESC"
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            sql.as_str(),
            &[
                &time::system_time(since),
                &limit,
                &scope.tenant(),
                &CLAIM_LEAD.as_secs_f64(),
            ],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(CallSummary {
                call_id: row.get(0),
                started_at: time::timestamp(row.get::<_, SystemTime>(1))?,
                ended_at: time::timestamp(row.get::<_, SystemTime>(2))?,
                packets: row.get(3),
                sip_packets: row.get(4),
                rtcp_packets: row.get(5),
                first_line: row.get(6),
                source_address: row.get(7),
                destination_address: row.get(8),
                nodes: row.get(9),
                claimed_by: match (row.get::<_, Option<String>>(10), row.get(11)) {
                    (Some(organisation_id), Some(organisation)) => Some(ClaimedBy {
                        organisation_id: TenantId::new(organisation_id),
                        organisation,
                    }),
                    _ => None,
                },
            })
        })
        .collect()
}

/// One captured packet, read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredPacket {
    pub captured_at: Timestamp,
    pub protocol: i16,
    pub transport: i16,
    pub source_address: String,
    pub source_port: i32,
    pub destination_address: String,
    pub destination_port: i32,
    pub node: Option<String>,
    pub summary: Option<String>,
    #[serde(skip)]
    pub payload: Vec<u8>,
}

impl StoredPacket {
    /// The payload as text, for a SIP message.
    pub fn text(&self) -> Option<String> {
        (self.protocol == i16::from(hep::PROTOCOL_SIP))
            .then(|| String::from_utf8(self.payload.clone()).ok())
            .flatten()
    }
}

/// Every packet of a call the scope may see, in the order they were captured. The same `NotFound`
/// for a call that is not there and for one the scope may not see, so the answer tells nothing about
/// another organisation's calls.
pub async fn call_packets(
    database: &Database,
    scope: CaptureScope<'_>,
    call_id: &str,
    limit: i64,
) -> Result<Vec<StoredPacket>> {
    let sql = format!(
        "SELECT captured_at, protocol, transport, source_address, source_port,
                destination_address, destination_port, node, summary, payload
         FROM capture_packets
         WHERE call_id = $1 AND {SCOPE_CONDITION}
         ORDER BY captured_at, id
         LIMIT $2"
    );
    let connection = database.get().await?;
    let rows = connection
        .query(
            sql.as_str(),
            &[&call_id, &limit, &scope.tenant(), &CLAIM_LEAD.as_secs_f64()],
        )
        .await?;
    if rows.is_empty() {
        return Err(Error::NotFound("call"));
    }
    rows.iter()
        .map(|row| {
            Ok(StoredPacket {
                captured_at: time::timestamp(row.get::<_, SystemTime>(0))?,
                protocol: row.get(1),
                transport: row.get(2),
                source_address: row.get(3),
                source_port: row.get(4),
                destination_address: row.get(5),
                destination_port: row.get(6),
                node: row.get(7),
                summary: row.get(8),
                payload: row.get(9),
            })
        })
        .collect()
}

/// What the call's RTCP says about how it sounded.
pub fn quality(packets: &[StoredPacket]) -> Option<rtcp::Quality> {
    let mut reports = Vec::new();
    let mut round_trip = None;
    for packet in packets {
        if packet.protocol != i16::from(hep::PROTOCOL_RTCP) {
            continue;
        }
        for report in rtcp::reports(&packet.payload) {
            if let Some(measured) = rtcp::round_trip_ms(packet.captured_at, &report) {
                round_trip = Some(measured);
            }
            reports.push(report);
        }
    }
    rtcp::quality(&reports, CLOCK_RATE, round_trip)
}

/// The call as a pcap file: the frames rebuilt around each captured payload.
pub fn as_pcap(packets: &[StoredPacket]) -> Vec<u8> {
    let frames: Vec<pcap::Packet<'_>> = packets
        .iter()
        .filter_map(|packet| {
            let source: IpAddr = packet.source_address.parse().ok()?;
            let destination: IpAddr = packet.destination_address.parse().ok()?;
            let seconds = u32::try_from(packet.captured_at.as_second()).unwrap_or(0);
            let microseconds =
                u32::try_from(packet.captured_at.subsec_nanosecond().max(0) / 1000).unwrap_or(0);
            Some(pcap::Packet {
                seconds,
                microseconds,
                source,
                source_port: u16::try_from(packet.source_port).unwrap_or(0),
                destination,
                destination_port: u16::try_from(packet.destination_port).unwrap_or(0),
                transport: u8::try_from(packet.transport).unwrap_or(hep::TRANSPORT_UDP),
                payload: &packet.payload,
            })
        })
        .collect();
    pcap::write(&frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn captured(protocol: u8, payload: &[u8], correlation: Option<&str>) -> hep::Captured {
        hep::Captured {
            source: "192.0.2.10".parse().expect("address"),
            source_port: 5060,
            destination: "192.0.2.20".parse().expect("address"),
            destination_port: 5060,
            seconds: 1_789_000_000,
            microseconds: 250_000,
            protocol,
            transport: hep::TRANSPORT_UDP,
            capture_id: 2001,
            correlation_id: correlation.map(str::to_owned),
            node: Some("siphon-sip".to_owned()),
            payload: payload.to_vec(),
        }
    }

    #[test]
    fn a_sip_packet_is_filed_under_its_call_id_with_its_first_line() {
        let invite = b"INVITE sip:201@pbx.example SIP/2.0\r\nCall-ID: abc@192.0.2.10\r\n\r\n";
        let packet = Packet::from_hep(captured(hep::PROTOCOL_SIP, invite, None)).expect("stored");
        assert_eq!(packet.call_id, "abc@192.0.2.10");
        assert_eq!(
            packet.summary.as_deref(),
            Some("INVITE sip:201@pbx.example")
        );
        assert_eq!(packet.captured_at.to_string(), "2026-09-10T00:26:40.25Z");
        assert_eq!(packet.protocol, 1);
        assert_eq!(packet.source_address, "192.0.2.10");
    }

    #[test]
    fn media_is_filed_under_the_correlation_id_and_has_no_summary() {
        let report = [0x81, 0xc9, 0x00, 0x07];
        let packet = Packet::from_hep(captured(
            hep::PROTOCOL_RTCP,
            &report,
            Some("abc@192.0.2.10"),
        ))
        .expect("stored");
        assert_eq!(packet.call_id, "abc@192.0.2.10");
        assert_eq!(packet.summary, None);
        assert_eq!(packet.protocol, 5);
    }

    #[test]
    fn a_packet_that_names_no_call_is_not_kept() {
        assert!(
            Packet::from_hep(captured(
                hep::PROTOCOL_SIP,
                b"OPTIONS sip:pbx SIP/2.0\r\n\r\n",
                None
            ))
            .is_none()
        );
        assert!(Packet::from_hep(captured(hep::PROTOCOL_RTCP, &[0x81, 0xc9], None)).is_none());
    }

    #[test]
    fn partitions_are_named_by_their_month_and_read_back() {
        let september = Date::new(2026, 9, 1).expect("date");
        assert_eq!(partition_name(september), "capture_packets_2026_09");
        assert_eq!(partition_month("capture_packets_2026_09"), Some(september));
        assert_eq!(partition_month("capture_packets"), None);
        assert_eq!(partition_month("something_else"), None);
    }
}
