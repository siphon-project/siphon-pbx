//! Continuous capture: every SIP message and RTCP report, kept per call.
//!
//! siphon-sip and siphon-rtp send HEP to siphon-pbx, which files each packet under the call it
//! belongs to. Nothing has to be switched on per call: a call that went wrong an hour ago can be
//! read back, and exported as a pcap, because it was already captured.
//!
//! Storage is one partitioned table, **a day per partition**, so retention is a `DROP TABLE` rather
//! than a delete of millions of rows. A day is the grain a retention counted in days needs: a month
//! per partition cannot serve a window of a week, because the month holding today cannot be dropped
//! until the whole month is past the window, which keeps up to five weeks of traffic for a setting
//! that says one. At the volume an office makes (tens of kilobytes a call) that is comfortable in
//! Postgres; a carrier-scale deployment would put the same rows in a column store, which is a change
//! to this module alone.
//!
//! Keepalives are not stored at all: see [`Packet::from_hep`].

pub mod attribution;
pub mod clock;
pub mod hep;
pub mod hop;
pub mod pcap;
pub mod rtcp;

use std::net::IpAddr;
use std::time::SystemTime;

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp, ToSpan};
use serde::Serialize;
use tokio_postgres::types::ToSql;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::time;
use crate::{TenantId, TrunkId};

use attribution::{Attribution, Directory, ExchangeKind};

/// How long captured packets are kept unless configured otherwise.
pub const DEFAULT_RETENTION_DAYS: u16 = 7;
/// The longest retention this may be configured for. A partition a day, so a year is 366 tables and
/// every read plans over all of them; past that the rows belong somewhere other than Postgres.
pub const MAX_RETENTION_DAYS: u16 = 366;
/// The method whose traffic is never stored: see [`Packet::from_hep`].
const KEEPALIVE_METHOD: &str = "OPTIONS";
/// The most packets one exchange's page or pcap reads.
pub const MAX_EXCHANGE_PACKETS: i64 = 5000;
/// How long before its claim a claimed call's packets still count as the call's: the INVITE is
/// captured before the call reaches its flow, and the senders' clocks are not exactly siphon-pbx's.
pub const CLAIM_LEAD: SignedDuration = SignedDuration::from_secs(60);

/// Whose captured traffic a read sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureScope<'a> {
    /// One organisation: the traffic attributed to it by what the messages themselves name, and the
    /// calls its flows claimed, from shortly before each claim.
    Tenant(&'a TenantId),
    /// Everything, traffic attributed to no organisation included: the operator's view.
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

/// Keeps a packet only when the scope may see it: the packet is attributed to the organisation by what
/// it says itself, or it belongs to a call the organisation's flow claimed. `tenant` and `lead` name the
/// placeholders carrying the organisation (NULL for everything) and the seconds before a claim that
/// still count as the call's.
fn scope_condition(tenant: u8, lead: u8) -> String {
    format!(
        "(${tenant}::text IS NULL
          OR capture_packets.tenant_id = ${tenant}::text::uuid
          OR EXISTS (
              SELECT 1 FROM capture_claims
              WHERE capture_claims.call_id = capture_packets.call_id
                AND capture_claims.tenant_id = ${tenant}::text::uuid
                AND capture_packets.captured_at
                    >= capture_claims.claimed_at - make_interval(secs => ${lead})))"
    )
}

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
    /// Who this packet concerns, from what it says itself. Set by [`Packet::attribute`] before it is
    /// stored; `None` for a packet that names no organisation of this system, or two.
    pub attribution: Option<Attribution>,
}

/// Why a captured packet was not filed. Both reasons are ordinary traffic rather than a fault, so a
/// collector counts them and reads on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotFiled {
    /// It names no call, so nothing could ever be asked about it.
    NoCall,
    /// It is part of an OPTIONS transaction: see [`Packet::from_hep`].
    Keepalive,
}

impl Packet {
    /// File a captured packet under its call, or say why it was not kept.
    ///
    /// Two kinds are dropped here, at ingest, so neither reaches the queue or the table.
    ///
    /// **A packet that names no call** ([`NotFiled::NoCall`]) can never be read back, because every read
    /// is by Call-ID.
    ///
    /// **An OPTIONS transaction** ([`NotFiled::Keepalive`]) is a trunk or a phone asking whether the
    /// other end is alive, twice every refresh interval, for as long as the deployment runs. A
    /// successful one records that a peer answered, which is a liveness fact and not a packet worth
    /// keeping: liveness is already reported by the registration state each trunk pushes, which is what
    /// the Trunks page shows, and by the registrant's own logging. Measured on a two-trunk, two-phone
    /// deployment, OPTIONS transactions were **38%** of every SIP packet stored.
    ///
    /// **Both directions of the transaction go, requests and responses alike**, which is what
    /// [`hep::sip_transaction_method`] is for: half of that 38% was `200 OK` and `401 Unauthorized`
    /// answers, which name no method on their first line.
    ///
    /// **There is no exception for a failed one.** It was considered: a peer refusing a keepalive is the
    /// one thing a keepalive can say that nothing else reports. It was rejected on the numbers. On the
    /// same deployment 17,295 of the OPTIONS responses captured in eleven days were `401` — a peer
    /// challenging a keepalive, and an unauthenticated probe from the internet being challenged, are
    /// both routine — so "keep the failures" is a second firehose, not a narrow carve-out. A response
    /// kept without its request would also read as [`ExchangeKind::Media`] in the list, since an
    /// exchange's kind comes from the first *request* captured in it. An **unanswered** OPTIONS is not
    /// covered either, and deliberately: nothing here sees transactions, only packets, so noticing that
    /// a request went unanswered would mean keeping per-transaction state for the one method whose
    /// traffic is not wanted.
    ///
    /// REGISTER is untouched. It is how a registration that will not complete is diagnosed, and it is
    /// attributed to the extension or the trunk that sent it, which is what makes a per-peer trace worth
    /// reading.
    pub fn from_hep(captured: hep::Captured) -> std::result::Result<Self, NotFiled> {
        let sip = captured.protocol == hep::PROTOCOL_SIP;
        if sip
            && hep::sip_transaction_method(&captured.payload).as_deref() == Some(KEEPALIVE_METHOD)
        {
            return Err(NotFiled::Keepalive);
        }
        let call_id = captured
            .correlation_id
            .clone()
            .or_else(|| hep::sip_call_id(&captured.payload))
            .ok_or(NotFiled::NoCall)?;
        let summary = sip.then(|| hep::sip_summary(&captured.payload)).flatten();
        Ok(Self {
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
            attribution: None,
        })
    }

    /// Work out who this packet concerns, from the message itself. Media carries no SIP, so it is left
    /// unattributed and is read through its call's claim, which is the only thing that can know whose a
    /// stream of RTCP is.
    pub fn attribute(&mut self, directory: &Directory) {
        if self.protocol != i16::from(hep::PROTOCOL_SIP) || directory.is_empty() {
            return;
        }
        let (Ok(source), Ok(destination)) = (
            self.source_address.parse::<IpAddr>(),
            self.destination_address.parse::<IpAddr>(),
        ) else {
            return;
        };
        self.attribution = attribution::Observed::read(&self.payload, source, destination)
            .and_then(|observed| directory.attribute(&observed));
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
    let organisation: Vec<Option<&str>> = packets
        .iter()
        .map(|packet| {
            packet
                .attribution
                .as_ref()
                .map(|whose| whose.organisation.as_str())
        })
        .collect();
    let extension: Vec<Option<&str>> = packets
        .iter()
        .map(|packet| {
            packet
                .attribution
                .as_ref()
                .and_then(|whose| whose.extension.as_deref())
        })
        .collect();
    let trunk: Vec<Option<&str>> = packets
        .iter()
        .map(|packet| {
            packet
                .attribution
                .as_ref()
                .and_then(|whose| whose.trunk.as_ref())
                .map(TrunkId::as_str)
        })
        .collect();

    let connection = database.get().await?;
    let written = connection
        .execute(
            "INSERT INTO capture_packets (
                 captured_at, call_id, protocol, transport, source_address, source_port,
                 destination_address, destination_port, capture_id, node, summary, payload,
                 tenant_id, extension_number, trunk_id)
             SELECT captured_at, call_id, protocol, transport, source_address, source_port,
                 destination_address, destination_port, capture_id, node, summary, payload,
                 tenant_id::uuid, extension_number, trunk_id::uuid
             FROM unnest($1::timestamptz[], $2::text[], $3::smallint[], $4::smallint[],
                 $5::text[], $6::integer[], $7::text[], $8::integer[], $9::integer[], $10::text[],
                 $11::text[], $12::bytea[], $13::text[], $14::text[], $15::text[])
             AS batch (captured_at, call_id, protocol, transport, source_address, source_port,
                 destination_address, destination_port, capture_id, node, summary, payload,
                 tenant_id, extension_number, trunk_id)",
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
                &organisation,
                &extension,
                &trunk,
            ],
        )
        .await?;
    Ok(written)
}

/// The day a retention window cuts at: anything captured before it is past the window. A whole day,
/// because partitions are whole days, so a packet is never dropped before its window is out.
fn cutoff_day(retention_days: u16, now: Timestamp) -> Date {
    now.checked_sub(SignedDuration::from_hours(i64::from(retention_days) * 24))
        .unwrap_or(now)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
}

fn partition_name(day: Date) -> String {
    format!(
        "capture_packets_{:04}_{:02}_{:02}",
        day.year(),
        day.month(),
        day.day()
    )
}

/// How many days either side of today [`ensure_partitions`] covers. A day ahead of the one after next
/// so a packet whose sender's clock runs fast still has somewhere to go, and yesterday so one whose
/// clock runs slow does too; the senders share this host's clock in the shipped stack, so the window is
/// about clock skew rather than about time zones.
const PARTITION_DAYS_BEHIND: i32 = 1;
const PARTITION_DAYS_AHEAD: i32 = 2;

/// Make sure the days around today have a partition. Cheap enough to run at start and every few hours.
pub async fn ensure_partitions(database: &Database, now: Timestamp) -> Result<Vec<String>> {
    let connection = database.get().await?;
    let today = now.to_zoned(jiff::tz::TimeZone::UTC).date();
    let day_of = |offset: i32| {
        today
            .checked_add(offset.days())
            .map_err(|error| Error::Corrupt {
                what: "capture partition date",
                reason: error.to_string(),
            })
    };
    let mut created = Vec::new();
    for offset in -PARTITION_DAYS_BEHIND..=PARTITION_DAYS_AHEAD {
        let start = day_of(offset)?;
        let end = day_of(offset + 1)?;
        let name = partition_name(start);
        connection
            .batch_execute(&format!(
                "CREATE TABLE IF NOT EXISTS {name} PARTITION OF capture_packets
                 FOR VALUES FROM ('{start}{DAY_BEGINS}') TO ('{end}{DAY_BEGINS}')"
            ))
            .await?;
        created.push(name);
    }
    Ok(created)
}

/// What a day begins at, spelled out in every partition bound this makes.
///
/// `captured_at` is a `timestamptz`, so a bare date in a bound would mean midnight in whatever time
/// zone the session happens to be set to, while the day a partition is named for, and the day the
/// retention cuts at, are both worked out in UTC. Saying the offset keeps the two from drifting apart
/// by the session's offset, and keeps two partitions made under different session settings from
/// overlapping, which is a create that fails and a day of traffic with nowhere to go.
const DAY_BEGINS: &str = " 00:00:00+00";

/// What bounds the captured traffic: how long it is kept and, optionally, how much of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TracePolicy {
    pub retention_days: u16,
    /// The most bytes the partitions may hold together. Whole days go, oldest first, while over; a day
    /// that is not over yet (today, and any ahead) never does.
    pub max_bytes: Option<i64>,
}

/// What a sweep of the captured traffic removed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pruned {
    pub dropped: Vec<String>,
    /// The size of the dropped partitions, in bytes.
    pub freed_bytes: u64,
}

/// Drop the partitions whose days ended before the retention window, and the claims that pointed into
/// them. Returns what it dropped; `None` when `leader`'s process does not hold the leader lease, in which
/// case nothing is dropped. [`prune_with`] with no size limit.
pub async fn prune(
    database: &Database,
    leader: &crate::instances::Registration,
    retention_days: u16,
    now: Timestamp,
) -> Result<Option<Vec<String>>> {
    let policy = TracePolicy {
        retention_days,
        max_bytes: None,
    };
    Ok(prune_with(database, leader, policy, now)
        .await?
        .map(|pruned| pruned.dropped))
}

/// Drop the partitions `policy` no longer keeps, and the claims that pointed into them.
///
/// A partition is dropped only once **every** hour it covers is out of the window, so the window is
/// rounded up to whole days rather than cutting a day in half: a 7-day retention keeps 7 to 8 days. Then,
/// while the rest still hold more than `max_bytes`, the oldest whole day that is over goes too.
///
/// One sweep across the whole deployment, run by the leader inside [`crate::leader::hold`], so two nodes
/// never drop at once and a node that lost the lease cannot start. The drops commit together.
pub async fn prune_with(
    database: &Database,
    leader: &crate::instances::Registration,
    policy: TracePolicy,
    now: Timestamp,
) -> Result<Option<Pruned>> {
    let cutoff = cutoff_day(policy.retention_days, now);
    let today = now.to_zoned(jiff::tz::TimeZone::UTC).date();
    let mut connection = database.get().await?;
    let Some(transaction) = crate::leader::hold(&mut connection, leader).await? else {
        return Ok(None);
    };
    let pruned = sweep(&transaction, cutoff, today, policy.max_bytes).await?;
    transaction.commit().await?;
    Ok(Some(pruned))
}

async fn sweep(
    connection: &tokio_postgres::Transaction<'_>,
    cutoff: Date,
    today: Date,
    max_bytes: Option<i64>,
) -> Result<Pruned> {
    let rows = connection
        .query(
            "SELECT child.relname::text, pg_total_relation_size(child.oid)::bigint
             FROM pg_inherits
             JOIN pg_class parent ON parent.oid = pg_inherits.inhparent
             JOIN pg_class child ON child.oid = pg_inherits.inhrelid
             WHERE parent.oid = 'capture_packets'::regclass",
            &[],
        )
        .await?;
    let mut partitions: Vec<(Date, String, i64)> = rows
        .iter()
        .filter_map(|row| {
            let name: String = row.get(0);
            let (_, end) = partition_range(&name)?;
            Some((end, name, row.get(1)))
        })
        .collect();
    partitions.sort();
    let mut pruned = Pruned::default();
    let mut kept_bytes: i64 = 0;
    let mut remaining = Vec::new();
    for (end, name, size) in partitions {
        if end <= cutoff {
            connection
                .batch_execute(&format!("DROP TABLE IF EXISTS {name}"))
                .await?;
            pruned.freed_bytes += u64::try_from(size).unwrap_or(0);
            pruned.dropped.push(name);
        } else {
            kept_bytes += size;
            remaining.push((end, name, size));
        }
    }
    if let Some(max_bytes) = max_bytes {
        for (end, name, size) in remaining {
            // Oldest first, and only a day that is over: never today, which is still being written.
            if kept_bytes <= max_bytes || end > today {
                break;
            }
            connection
                .batch_execute(&format!("DROP TABLE IF EXISTS {name}"))
                .await?;
            kept_bytes -= size;
            pruned.freed_bytes += u64::try_from(size).unwrap_or(0);
            pruned.dropped.push(name);
        }
    }
    // Claims go a day behind the packets they point into, so a call that crossed midnight keeps its
    // claim while its later packets are still there. A day the size limit dropped is behind the cutoff
    // for the same purpose: the claim is kept until the age window passes it.
    let claims_before = cutoff
        .checked_sub(1.day())
        .map_err(|error| Error::Corrupt {
            what: "capture claim cutoff",
            reason: error.to_string(),
        })?;
    connection
        .execute(
            "DELETE FROM capture_claims WHERE claimed_at < $1::text::date",
            &[&claims_before.to_string()],
        )
        .await?;
    Ok(pruned)
}

/// The half-open range of days a partition covers, from the name this module gave it.
///
/// Both shapes are read: `capture_packets_2026_09_27` is the day this module makes now, and
/// `capture_packets_2026_09` is a whole month, as partitions were made before the grain became a day.
/// A month left behind by an older release is dropped by the same rule, once the whole month is out of
/// the window.
pub(crate) fn partition_range(name: &str) -> Option<(Date, Date)> {
    let rest = name.strip_prefix("capture_packets_")?;
    let mut parts = rest.split('_');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let (start, end) = match parts.next() {
        Some(day) => {
            let start = Date::new(year, month, day.parse().ok()?).ok()?;
            (start, start.checked_add(1.day()).ok()?)
        }
        None => {
            let start = Date::new(year, month, 1).ok()?;
            (start, start.checked_add(1.month()).ok()?)
        }
    };
    parts.next().is_none().then_some((start, end))
}

/// A peer of an organisation that a captured exchange named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NamedPeer {
    /// An extension's number, or a trunk's identifier.
    pub id: String,
    /// Its name as it stands now, or `None` when it has since been taken away. The capture keeps no
    /// reference to either, so what it recorded outlives them.
    pub name: Option<String>,
}

/// Who a captured exchange concerns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Attributed {
    pub organisation_id: TenantId,
    pub organisation: String,
    /// The extension the messages were addressed to, when they name one of the organisation's.
    pub extension: Option<NamedPeer>,
    /// The trunk the messages crossed, when an address or a host names one.
    pub trunk: Option<NamedPeer>,
    /// Whether a flow of this organisation took the call. Always false for what is not a call, which is
    /// the point: a registration has no flow to be taken by and is not missing one.
    pub by_flow: bool,
}

/// A captured exchange: every packet of one Call-ID, and what they say together.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ExchangeSummary {
    pub call_id: String,
    /// What this exchange is, from the first request captured in it.
    pub kind: ExchangeKind,
    /// That first request's method, uppercase; `None` when only responses or media were captured.
    pub method: Option<String>,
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
    /// Who it concerns; `None` for traffic that names no organisation of this system.
    pub attributed: Option<Attributed>,
}

/// Which peer's traffic a read is narrowed to, beyond its organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Peer<'a> {
    Extension { number: &'a str },
    Trunk { id: &'a TrunkId },
}

/// Only what the scope's own organisation was attributed, so a packet of another organisation that
/// happened to share a Call-ID with a claimed call can contribute nothing about whose the exchange is —
/// not its organisation's name, not an extension number, not a trunk. `tenant` names the placeholder
/// carrying the organisation, NULL for everything.
fn own(tenant: u8) -> String {
    format!("(${tenant}::text IS NULL OR tenant_id = ${tenant}::text::uuid)")
}

/// Keeps an exchange of the asked-for kind. `$5` is the methods, NULL for every kind; `$6` keeps
/// everything but them instead; `$7` keeps an exchange that names no method at all.
const KIND_CONDITION: &str = "($5::text[] IS NULL
      OR ($7::bool AND method IS NULL)
      OR (method IS NOT NULL
          AND CASE WHEN $6::bool THEN NOT (method = ANY($5)) ELSE method = ANY($5) END))";

/// One captured exchange per Call-ID, out of the packets `filter` keeps. `$3` is the scope's
/// organisation, NULL for everything.
fn grouped(filter: &str) -> String {
    let own = own(3);
    format!(
        "SELECT call_id,
                min(captured_at) AS started_at,
                max(captured_at) AS ended_at,
                count(*) AS packets,
                count(*) FILTER (WHERE protocol = 1) AS sip_packets,
                count(*) FILTER (WHERE protocol = 5) AS rtcp_packets,
                (array_remove(array_agg(summary ORDER BY captured_at), NULL))[1] AS first_line,
                (array_remove(array_agg(
                    CASE WHEN summary ~ '^[A-Z]+( |$)' THEN split_part(summary, ' ', 1) END
                    ORDER BY captured_at), NULL))[1] AS method,
                (array_agg(source_address ORDER BY captured_at))[1] AS source_address,
                (array_agg(destination_address ORDER BY captured_at))[1] AS destination_address,
                array_remove(array_agg(DISTINCT node), NULL) AS nodes,
                CASE WHEN count(DISTINCT CASE WHEN {own} THEN tenant_id END) = 1
                     THEN min(CASE WHEN {own} THEN tenant_id::text END) END AS organisation,
                CASE WHEN count(DISTINCT CASE WHEN {own} THEN extension_number END) = 1
                     THEN min(CASE WHEN {own} THEN extension_number END) END AS extension,
                CASE WHEN count(DISTINCT CASE WHEN {own} THEN trunk_id END) = 1
                     THEN min(CASE WHEN {own} THEN trunk_id::text END) END AS trunk
         FROM capture_packets
         WHERE {filter}
         GROUP BY call_id"
    )
}

/// Exchanges, newest first, with the names of whoever they were attributed to. The claim is joined
/// within the scope as well, so an organisation reads its own name and nobody else's.
fn exchanges_query(filter: &str) -> String {
    let grouped = grouped(filter);
    format!(
        "SELECT exchanges.call_id, exchanges.started_at, exchanges.ended_at, exchanges.packets,
                exchanges.sip_packets, exchanges.rtcp_packets, exchanges.first_line,
                exchanges.method, exchanges.source_address, exchanges.destination_address,
                exchanges.nodes,
                coalesce(exchanges.organisation, capture_claims.tenant_id::text) AS organisation,
                tenants.name AS organisation_name,
                exchanges.extension, extensions.name AS extension_name,
                exchanges.trunk, trunks.name AS trunk_name,
                capture_claims.call_id IS NOT NULL AS by_flow
         FROM (
             SELECT * FROM ({grouped}) AS grouped
             WHERE {KIND_CONDITION}
             ORDER BY started_at DESC
             LIMIT $2
         ) AS exchanges
         LEFT JOIN capture_claims
             ON capture_claims.call_id = exchanges.call_id
            AND ($3::text IS NULL OR capture_claims.tenant_id = $3::text::uuid)
         LEFT JOIN tenants
             ON tenants.id
                = coalesce(exchanges.organisation, capture_claims.tenant_id::text)::uuid
         LEFT JOIN extensions
             ON extensions.tenant_id = exchanges.organisation::uuid
            AND extensions.number = exchanges.extension
         LEFT JOIN trunks
             ON trunks.id = exchanges.trunk::uuid
            AND trunks.tenant_id = exchanges.organisation::uuid
         ORDER BY exchanges.started_at DESC"
    )
}

/// What a row of [`exchanges_query`] says.
fn exchange(row: &tokio_postgres::Row) -> Result<ExchangeSummary> {
    let method: Option<String> = row.get(7);
    let peer = |id: Option<String>, name: Option<String>| id.map(|id| NamedPeer { id, name });
    let attributed = match (row.get::<_, Option<String>>(11), row.get(12)) {
        (Some(organisation_id), Some(organisation)) => Some(Attributed {
            organisation_id: TenantId::new(organisation_id),
            organisation,
            extension: peer(row.get(13), row.get(14)),
            trunk: peer(row.get(15), row.get(16)),
            by_flow: row.get(17),
        }),
        _ => None,
    };
    Ok(ExchangeSummary {
        call_id: row.get(0),
        kind: ExchangeKind::of_method(method.as_deref()),
        started_at: time::timestamp(row.get::<_, SystemTime>(1))?,
        ended_at: time::timestamp(row.get::<_, SystemTime>(2))?,
        packets: row.get(3),
        sip_packets: row.get(4),
        rtcp_packets: row.get(5),
        first_line: row.get(6),
        method,
        source_address: row.get(8),
        destination_address: row.get(9),
        nodes: row.get(10),
        attributed,
    })
}

/// Exchanges the scope may see, captured since `since`, most recent first. `kind` keeps only one kind of
/// exchange; `None` keeps every kind.
pub async fn recent_exchanges(
    database: &Database,
    scope: CaptureScope<'_>,
    kind: Option<ExchangeKind>,
    since: Timestamp,
    limit: i64,
) -> Result<Vec<ExchangeSummary>> {
    read_exchanges(database, scope, None, kind, since, limit).await
}

/// One extension's or one trunk's recent SIP, newest first. Only what the organisation's own packets
/// were attributed to that peer: a claim on a call cannot name a peer, so it cannot widen this.
pub async fn peer_exchanges(
    database: &Database,
    organisation: &TenantId,
    peer: Peer<'_>,
    kind: Option<ExchangeKind>,
    since: Timestamp,
    limit: i64,
) -> Result<Vec<ExchangeSummary>> {
    read_exchanges(
        database,
        CaptureScope::Tenant(organisation),
        Some(peer),
        kind,
        since,
        limit,
    )
    .await
}

async fn read_exchanges(
    database: &Database,
    scope: CaptureScope<'_>,
    peer: Option<Peer<'_>>,
    kind: Option<ExchangeKind>,
    since: Timestamp,
    limit: i64,
) -> Result<Vec<ExchangeSummary>> {
    let scope_condition = scope_condition(3, 4);
    let narrowed = match peer {
        None => format!("captured_at >= $1 AND {scope_condition}"),
        Some(Peer::Extension { .. }) => format!(
            "captured_at >= $1 AND {scope_condition}
             AND capture_packets.tenant_id = $3::text::uuid
             AND capture_packets.extension_number = $8"
        ),
        Some(Peer::Trunk { .. }) => format!(
            "captured_at >= $1 AND {scope_condition}
             AND capture_packets.tenant_id = $3::text::uuid
             AND capture_packets.trunk_id = $8::text::uuid"
        ),
    };
    let wanted = kind.map(ExchangeKind::wanted);
    let methods: Option<Vec<&str>> = wanted.map(|wanted| wanted.methods.to_vec());
    let excluded = wanted.is_some_and(|wanted| wanted.excluded);
    let without_method = wanted.is_some_and(|wanted| wanted.without_method);
    let since = time::system_time(since);
    let tenant = scope.tenant();
    let lead = CLAIM_LEAD.as_secs_f64();
    let mut parameters: Vec<&(dyn ToSql + Sync)> = vec![
        &since,
        &limit,
        &tenant,
        &lead,
        &methods,
        &excluded,
        &without_method,
    ];
    let named = match peer {
        Some(Peer::Extension { number }) => Some(number.to_owned()),
        Some(Peer::Trunk { id }) => Some(id.as_str().to_owned()),
        None => None,
    };
    if let Some(named) = &named {
        parameters.push(named);
    }
    let connection = database.get().await?;
    let rows = connection
        .query(exchanges_query(&narrowed).as_str(), &parameters)
        .await?;
    rows.iter().map(exchange).collect()
}

/// Who one exchange concerns, for its own page.
///
/// Scoped like every other read, although the packets are read under a scope first: this answer carries
/// an organisation's name and a peer of it, and a packet of another organisation that happened to share
/// this Call-ID must not be what names them.
pub async fn attribution_of(
    database: &Database,
    scope: CaptureScope<'_>,
    call_id: &str,
) -> Result<Option<Attributed>> {
    let own = own(2);
    let scope_condition = scope_condition(2, 3);
    let sql = format!(
        "SELECT coalesce(exchange.organisation, capture_claims.tenant_id::text),
                tenants.name,
                exchange.extension, extensions.name,
                exchange.trunk, trunks.name,
                capture_claims.call_id IS NOT NULL
         FROM (
             SELECT CASE WHEN count(DISTINCT CASE WHEN {own} THEN tenant_id END) = 1
                         THEN min(CASE WHEN {own} THEN tenant_id::text END) END AS organisation,
                    CASE WHEN count(DISTINCT CASE WHEN {own} THEN extension_number END) = 1
                         THEN min(CASE WHEN {own} THEN extension_number END) END AS extension,
                    CASE WHEN count(DISTINCT CASE WHEN {own} THEN trunk_id END) = 1
                         THEN min(CASE WHEN {own} THEN trunk_id::text END) END AS trunk
             FROM capture_packets
             WHERE call_id = $1 AND {scope_condition}
         ) AS exchange
         LEFT JOIN capture_claims
             ON capture_claims.call_id = $1
            AND ($2::text IS NULL OR capture_claims.tenant_id = $2::text::uuid)
         LEFT JOIN tenants
             ON tenants.id = coalesce(exchange.organisation, capture_claims.tenant_id::text)::uuid
         LEFT JOIN extensions
             ON extensions.tenant_id = exchange.organisation::uuid
            AND extensions.number = exchange.extension
         LEFT JOIN trunks
             ON trunks.id = exchange.trunk::uuid
            AND trunks.tenant_id = exchange.organisation::uuid"
    );
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            sql.as_str(),
            &[&call_id, &scope.tenant(), &CLAIM_LEAD.as_secs_f64()],
        )
        .await?;
    let peer = |id: Option<String>, name: Option<String>| id.map(|id| NamedPeer { id, name });
    Ok(
        row.and_then(|row| match (row.get::<_, Option<String>>(0), row.get(1)) {
            (Some(organisation_id), Some(organisation)) => Some(Attributed {
                organisation_id: TenantId::new(organisation_id),
                organisation,
                extension: peer(row.get(2), row.get(3)),
                trunk: peer(row.get(4), row.get(5)),
                by_flow: row.get(6),
            }),
            _ => None,
        }),
    )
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

/// Every packet of an exchange the scope may see, in the order they were captured. The same `NotFound`
/// for an exchange that is not there and for one the scope may not see, so the answer tells nothing
/// about another organisation's traffic.
pub async fn exchange_packets(
    database: &Database,
    scope: CaptureScope<'_>,
    call_id: &str,
    limit: i64,
) -> Result<Vec<StoredPacket>> {
    let scope_condition = scope_condition(3, 4);
    let sql = format!(
        "SELECT captured_at, protocol, transport, source_address, source_port,
                destination_address, destination_port, node, summary, payload
         FROM capture_packets
         WHERE call_id = $1 AND {scope_condition}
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
        return Err(Error::NotFound("exchange"));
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
///
/// A round trip is only ever measured the way RFC 3550 section 6.4.1 defines it: a report block whose
/// "last sender report" is the middle 32 bits of the NTP timestamp of a sender report that was
/// captured in this call, sent by the stream the block reports on, and travelling the opposite way.
/// The time is then between the two *captures*, less the delay the far end stated, so no endpoint's
/// clock enters into it. A report that answers nothing captured (a leg whose sender reports never
/// reached the capture, such as one bridged to a bot) has no round trip, and the score then carries no
/// delay impairment rather than an invented one.
///
/// Jitter is converted on the clock rate of the audio the call's SDP negotiated: RTCP does not say
/// which payload type a stream carries, so one rate is read per call, from the last SDP captured in it.
/// The mean opinion score pools the worst loss and the worst jitter over every report of the call, in
/// both directions: the score is "the call at its worst", which is what someone reading a capture
/// page is looking for.
pub fn quality(packets: &[StoredPacket]) -> Option<rtcp::Quality> {
    let mut reports = Vec::new();
    let mut round_trip = None;
    // Every sender report captured so far, with where and when it went.
    let mut sender_reports: Vec<(&StoredPacket, rtcp::SenderReport)> = Vec::new();
    for packet in packets {
        if packet.protocol != i16::from(hep::PROTOCOL_RTCP) {
            continue;
        }
        for report in rtcp::reports(&packet.payload) {
            let answered = sender_reports.iter().rev().find(|(sent, sender_report)| {
                sender_report.sender == report.source
                    && sender_report.ntp_middle32 == report.last_sender_report
                    && sent.source_address == packet.destination_address
                    && sent.destination_address == packet.source_address
            });
            if let Some((sent, _)) = answered
                && let Some(measured) =
                    rtcp::round_trip_ms(packet.captured_at, sent.captured_at, &report)
            {
                round_trip = Some(measured);
            }
            reports.push(report);
        }
        // Filed after the reports of the same packet, so a report never answers its own compound.
        for sender_report in rtcp::sender_reports(&packet.payload) {
            sender_reports.push((packet, sender_report));
        }
    }
    rtcp::quality(&reports, stream_clock_rate(packets), round_trip)
}

/// The clock the call's audio runs on: that of the last SDP captured in it which names one, or
/// [`clock::FALLBACK_CLOCK_RATE`] when none did (no SIP captured with the call, or no audio in it), in
/// which case jitter is read as narrowband telephony and may be off by the ratio of the real clock.
fn stream_clock_rate(packets: &[StoredPacket]) -> u32 {
    packets
        .iter()
        .filter_map(StoredPacket::text)
        .filter_map(|message| clock::audio_clock_rate(&message))
        .next_back()
        .unwrap_or(clock::FALLBACK_CLOCK_RATE)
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
        let invite =
            b"INVITE sip:201@pbx.example SIP/2.0\r\nCall-ID: abc@192.0.2.10\r\nCSeq: 1 INVITE\r\n\r\n";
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
        assert_eq!(
            Packet::from_hep(captured(
                hep::PROTOCOL_SIP,
                b"MESSAGE sip:201@pbx.example SIP/2.0\r\n\r\n",
                None
            )),
            Err(NotFiled::NoCall)
        );
        assert_eq!(
            Packet::from_hep(captured(hep::PROTOCOL_RTCP, &[0x81, 0xc9], None)),
            Err(NotFiled::NoCall)
        );
    }

    #[test]
    fn a_keepalive_is_not_captured_in_either_direction_and_neither_is_its_answer() {
        // A carrier's ping in, ours out, and both answers: the two that carry a status line name no
        // method of their own, so only the `CSeq` tells what transaction they belong to.
        for keepalive in [
            &b"OPTIONS sip:pbx.example SIP/2.0\r\nCall-ID: ping@192.0.2.10\r\nCSeq: 1 OPTIONS\r\n\r\n"
                [..],
            &b"OPTIONS sip:carrier.example SIP/2.0\r\nCall-ID: ours@192.0.2.20\r\nCSeq: 7 OPTIONS\r\n\r\n"[..],
            &b"SIP/2.0 200 OK\r\nCall-ID: ping@192.0.2.10\r\nCSeq: 1 OPTIONS\r\n\r\n"[..],
            // A challenge to a keepalive is routine, not a fault, so it goes with the rest.
            &b"SIP/2.0 401 Unauthorized\r\nCall-ID: ours@192.0.2.20\r\nCSeq: 7 OPTIONS\r\n\r\n"[..],
            // The compact header forms, and a lowercase CSeq.
            &b"SIP/2.0 200 OK\r\ni: ping@192.0.2.10\r\ncseq: 1 options\r\n\r\n"[..],
        ] {
            assert_eq!(
                Packet::from_hep(captured(hep::PROTOCOL_SIP, keepalive, None)),
                Err(NotFiled::Keepalive),
                "{}",
                String::from_utf8_lossy(keepalive)
            );
        }
        // A keepalive whose correlation chunk names a call is still a keepalive: the filter reads the
        // message, so it cannot be got round by filing the packet under something.
        assert_eq!(
            Packet::from_hep(captured(
                hep::PROTOCOL_SIP,
                b"OPTIONS sip:pbx.example SIP/2.0\r\nCSeq: 1 OPTIONS\r\n\r\n",
                Some("named@192.0.2.10")
            )),
            Err(NotFiled::Keepalive)
        );
    }

    #[test]
    fn a_registration_is_still_captured_request_and_answer_alike() {
        // What the keepalive filter must not catch: REGISTER is how a registration that will not
        // complete is diagnosed, and its 401 is half of that story.
        let register =
            b"REGISTER sip:pbx.example SIP/2.0\r\nCall-ID: reg@192.0.2.10\r\nCSeq: 1 REGISTER\r\n\r\n";
        let stored = Packet::from_hep(captured(hep::PROTOCOL_SIP, register, None)).expect("stored");
        assert_eq!(stored.call_id, "reg@192.0.2.10");
        assert_eq!(stored.summary.as_deref(), Some("REGISTER sip:pbx.example"));
        let challenge =
            b"SIP/2.0 401 Unauthorized\r\nCall-ID: reg@192.0.2.10\r\nCSeq: 1 REGISTER\r\n\r\n";
        let stored =
            Packet::from_hep(captured(hep::PROTOCOL_SIP, challenge, None)).expect("stored");
        assert_eq!(stored.summary.as_deref(), Some("401 Unauthorized"));
        // And a call, whose ACK shares the word with nothing: the filter is on the method alone.
        let invite = b"INVITE sip:201@pbx.example SIP/2.0\r\nCall-ID: c@192.0.2.10\r\nCSeq: 1 INVITE\r\n\r\n";
        assert!(Packet::from_hep(captured(hep::PROTOCOL_SIP, invite, None)).is_ok());
        // RTCP carries no SIP at all, so the filter never looks at it.
        let report = [0x81, 0xc9, 0x00, 0x07];
        assert!(
            Packet::from_hep(captured(hep::PROTOCOL_RTCP, &report, Some("c@192.0.2.10"))).is_ok()
        );
    }

    #[test]
    fn partitions_are_named_by_their_day_and_read_back() {
        let day = Date::new(2026, 9, 27).expect("date");
        assert_eq!(partition_name(day), "capture_packets_2026_09_27");
        assert_eq!(
            partition_range("capture_packets_2026_09_27"),
            Some((day, Date::new(2026, 9, 28).expect("date")))
        );
        // The last day of a month runs into the next one.
        assert_eq!(
            partition_range("capture_packets_2026_09_30"),
            Some((
                Date::new(2026, 9, 30).expect("date"),
                Date::new(2026, 10, 1).expect("date")
            ))
        );
        // A month left behind by a release that partitioned by the month is still read, so the sweep
        // can drop it.
        assert_eq!(
            partition_range("capture_packets_2026_09"),
            Some((
                Date::new(2026, 9, 1).expect("date"),
                Date::new(2026, 10, 1).expect("date")
            ))
        );
        for not_a_partition in [
            "capture_packets",
            "something_else",
            "capture_packets_2026",
            "capture_packets_2026_09_27_extra",
            "capture_packets_2026_13_01",
            "capture_packets_2026_02_30",
        ] {
            assert_eq!(partition_range(not_a_partition), None, "{not_a_partition}");
        }
    }

    #[test]
    fn the_window_is_rounded_up_to_whole_days_so_nothing_goes_early() {
        let now: Timestamp = "2026-09-27T15:28:00Z".parse().expect("timestamp");
        // Seven days back from the 27th is the 20th, and the 20th's own partition ends on the 21st,
        // which is not before the cutoff: it stays. The 19th's ends on the 20th, so it goes.
        assert_eq!(cutoff_day(7, now), Date::new(2026, 9, 20).expect("date"));
        let ends = |day| {
            partition_range(&partition_name(Date::new(2026, 9, day).expect("date")))
                .expect("a day")
                .1
        };
        assert!(ends(19) <= cutoff_day(7, now), "the day before the window");
        assert!(ends(20) > cutoff_day(7, now), "the first day in the window");
    }

    // ---- Quality: round trip and jitter, read the way RFC 3550 section 6.4.1 defines them ----

    const SENDER_SSRC: u32 = 0x1111_1111;
    const REPORTER_SSRC: u32 = 0x2222_2222;

    fn at(milliseconds_after_start: i64) -> Timestamp {
        let start: Timestamp = "2026-12-01T10:00:00Z".parse().expect("timestamp");
        start
            .checked_add(SignedDuration::from_millis(milliseconds_after_start))
            .expect("in range")
    }

    fn rtcp_packet(captured_at: Timestamp, from: &str, to: &str, payload: Vec<u8>) -> StoredPacket {
        StoredPacket {
            captured_at,
            protocol: i16::from(hep::PROTOCOL_RTCP),
            transport: i16::from(hep::TRANSPORT_UDP),
            source_address: from.to_owned(),
            source_port: 5005,
            destination_address: to.to_owned(),
            destination_port: 5005,
            node: Some("siphon-rtp".to_owned()),
            summary: None,
            payload,
        }
    }

    /// A sender report with no blocks (RFC 3550 section 6.4.1).
    fn sender_report(sender: u32, ntp_seconds: u32, ntp_fraction: u32) -> Vec<u8> {
        let mut packet = vec![0x80, 200];
        packet.extend(6u16.to_be_bytes());
        packet.extend(sender.to_be_bytes());
        packet.extend(ntp_seconds.to_be_bytes());
        packet.extend(ntp_fraction.to_be_bytes());
        packet.extend([0; 12]);
        packet
    }

    /// A receiver report with one block (RFC 3550 section 6.4.2), no loss.
    fn receiver_report(source: u32, jitter: u32, lsr: u32, dlsr: u32) -> Vec<u8> {
        let mut packet = vec![0x81, 201];
        packet.extend(7u16.to_be_bytes());
        packet.extend(REPORTER_SSRC.to_be_bytes());
        packet.extend(source.to_be_bytes());
        packet.extend([0; 4]); // fraction lost 0, cumulative lost 0
        packet.extend(2000u32.to_be_bytes());
        packet.extend(jitter.to_be_bytes());
        packet.extend(lsr.to_be_bytes());
        packet.extend(dlsr.to_be_bytes());
        packet
    }

    /// The sender report every round-trip vector answers. Its NTP time is deliberately unrelated to
    /// the capture clock (a different year): nothing may depend on the endpoint's clock. The middle
    /// 32 bits are the low half of 0xe9a4_1234 and the high half of 0x8000_0000: 0x1234_8000.
    const ECHOED: u32 = 0x1234_8000;
    fn captured_sender_report() -> StoredPacket {
        rtcp_packet(
            at(0),
            "192.0.2.10",
            "192.0.2.20",
            sender_report(SENDER_SSRC, 0xe9a4_1234, 0x8000_0000),
        )
    }

    fn sip_with_sdp(captured_at: Timestamp, sdp: &str) -> StoredPacket {
        let message = format!(
            "SIP/2.0 200 OK\r\nCall-ID: abc@192.0.2.10\r\nCSeq: 1 INVITE\r\nContent-Type: application/sdp\r\n\r\n{sdp}"
        );
        StoredPacket {
            captured_at,
            protocol: i16::from(hep::PROTOCOL_SIP),
            transport: i16::from(hep::TRANSPORT_UDP),
            source_address: "192.0.2.20".to_owned(),
            source_port: 5060,
            destination_address: "192.0.2.10".to_owned(),
            destination_port: 5060,
            node: Some("siphon-sip".to_owned()),
            summary: Some("200 OK".to_owned()),
            payload: message.into_bytes(),
        }
    }

    /// The far end answers the sender report, travelling the other way.
    fn answer(source: u32, jitter: u32, lsr: u32, dlsr: u32, after_ms: i64) -> StoredPacket {
        rtcp_packet(
            at(after_ms),
            "192.0.2.20",
            "192.0.2.10",
            receiver_report(source, jitter, lsr, dlsr),
        )
    }

    #[test]
    fn a_report_that_echoes_a_captured_sender_report_gives_the_exact_round_trip() {
        // Captured 250 ms apart, and the far end held the report 0x1000 / 65536 s = 62.5 ms:
        // 250 - 62.5 = 187.5 ms, whatever the NTP clocks said.
        let packets = [
            captured_sender_report(),
            answer(SENDER_SSRC, 0, ECHOED, 0x1000, 250),
        ];
        let quality = quality(&packets).expect("a report");
        let round_trip = quality.round_trip_ms.expect("a round trip");
        assert!((round_trip - 187.5).abs() < 1e-6, "{round_trip}");
    }

    #[test]
    fn a_report_that_answers_no_sender_report_has_no_round_trip() {
        let packets = [captured_sender_report(), answer(SENDER_SSRC, 0, 0, 0, 250)];
        assert_eq!(quality(&packets).expect("a report").round_trip_ms, None);
    }

    #[test]
    fn a_report_whose_sender_report_was_never_captured_has_no_round_trip() {
        // The block echoes 0x1234_8001, which no captured sender report carries.
        let packets = [
            captured_sender_report(),
            answer(SENDER_SSRC, 0, ECHOED + 1, 0x1000, 250),
        ];
        assert_eq!(quality(&packets).expect("a report").round_trip_ms, None);
        // And with no sender report captured at all.
        let packets = [answer(SENDER_SSRC, 0, ECHOED, 0x1000, 250)];
        assert_eq!(quality(&packets).expect("a report").round_trip_ms, None);
    }

    #[test]
    fn a_report_echoing_another_streams_sender_report_has_no_round_trip() {
        // Same LSR, but the block reports on 0x3333_3333, not on the stream that sent the report.
        let packets = [
            captured_sender_report(),
            answer(0x3333_3333, 0, ECHOED, 0x1000, 250),
        ];
        assert_eq!(quality(&packets).expect("a report").round_trip_ms, None);
    }

    #[test]
    fn a_report_travelling_the_same_way_as_the_sender_report_is_not_its_answer() {
        let packets = [
            captured_sender_report(),
            rtcp_packet(
                at(250),
                "192.0.2.10",
                "192.0.2.20",
                receiver_report(SENDER_SSRC, 0, ECHOED, 0x1000),
            ),
        ];
        assert_eq!(quality(&packets).expect("a report").round_trip_ms, None);
    }

    #[test]
    fn the_most_recent_matching_sender_report_is_the_one_answered() {
        // The same NTP middle bits seen twice (a retransmission 100 ms later): the answer at 350 ms
        // belongs to the later one, so 350 - 100 - 62.5 = 187.5 ms again.
        let again = rtcp_packet(
            at(100),
            "192.0.2.10",
            "192.0.2.20",
            sender_report(SENDER_SSRC, 0xe9a4_1234, 0x8000_0000),
        );
        let packets = [
            captured_sender_report(),
            again,
            answer(SENDER_SSRC, 0, ECHOED, 0x1000, 350),
        ];
        let round_trip = quality(&packets)
            .expect("a report")
            .round_trip_ms
            .expect("a round trip");
        assert!((round_trip - 187.5).abs() < 1e-6, "{round_trip}");
    }

    #[test]
    fn a_consult_leg_with_reports_that_echo_nothing_captured_is_not_scored_one() {
        // The production shape: siphon-rtp sent no sender reports on a bot-bridged leg, yet the far
        // end's reports carry a non-zero LSR (echoing a sender report that never reached the
        // capture), and the old arithmetic took capture time - LSR - DLSR for a round trip. Here the
        // LSR is ntp_middle32(capture time - 1777 ms), so it read 1777 ms, a delay that drove the
        // E-model to R < 0 and a MOS of 1.00, on a call with no loss and 20 ms of jitter.
        let arrived = at(30_000);
        let echoed = rtcp::ntp_middle32(
            arrived
                .checked_sub(SignedDuration::from_millis(1777))
                .expect("in range"),
        );
        let packets = [
            sip_with_sdp(
                at(0),
                "v=0\r\nm=audio 4000 RTP/AVP 0 101\r\na=rtpmap:101 telephone-event/8000\r\n",
            ),
            rtcp_packet(
                arrived,
                "192.0.2.20",
                "192.0.2.10",
                receiver_report(SENDER_SSRC, 160, echoed, 0),
            ),
        ];
        let quality = quality(&packets).expect("reports");
        assert_eq!(
            quality.round_trip_ms, None,
            "no sender report, no round trip"
        );
        // 160 ticks at 8 kHz is 20 ms; no loss and no measured delay: one way is 2 x 20 + 10 = 50 ms,
        // R = 93.2 - 0.024 x 50 = 92.0, which G.107 maps to 4.40.
        assert!((quality.worst_jitter_ms - 20.0).abs() < 1e-9);
        assert!((quality.mos - 4.40).abs() < 0.02, "{}", quality.mos);
    }

    #[test]
    fn the_same_jitter_is_a_fifth_as_long_on_a_48_khz_opus_stream_as_on_an_8_khz_one() {
        let report = |sdp: &str| {
            [
                sip_with_sdp(at(0), sdp),
                answer(SENDER_SSRC, 960, 0, 0, 1000),
            ]
        };
        // 960 ticks at 48000 Hz: 960 / 48000 = 20 ms.
        let opus = quality(&report(
            "v=0\r\nm=audio 4000 RTP/SAVPF 111 101\r\na=rtpmap:111 opus/48000/2\r\na=rtpmap:101 telephone-event/48000\r\n",
        ))
        .expect("a report");
        assert!(
            (opus.worst_jitter_ms - 20.0).abs() < 1e-9,
            "{}",
            opus.worst_jitter_ms
        );
        // 960 ticks at 8000 Hz: 960 / 8000 = 120 ms.
        let pcmu = quality(&report("v=0\r\nm=audio 4000 RTP/AVP 0\r\n")).expect("a report");
        assert!(
            (pcmu.worst_jitter_ms - 120.0).abs() < 1e-9,
            "{}",
            pcmu.worst_jitter_ms
        );
        assert!(opus.mos > pcmu.mos);
    }

    #[test]
    fn g722_jitter_is_read_on_its_8_khz_rtp_clock() {
        // RFC 3551: 160 ticks of G.722's 8000 Hz RTP clock is 20 ms, not the 10 ms a 16 kHz clock gives.
        let packets = [
            sip_with_sdp(
                at(0),
                "v=0\r\nm=audio 4000 RTP/AVP 9 101\r\na=rtpmap:9 G722/8000\r\na=rtpmap:101 telephone-event/8000\r\n",
            ),
            answer(SENDER_SSRC, 160, 0, 0, 1000),
        ];
        let quality = quality(&packets).expect("a report");
        assert!((quality.worst_jitter_ms - 20.0).abs() < 1e-9);
    }

    #[test]
    fn with_no_sdp_captured_jitter_falls_back_to_the_narrowband_clock() {
        let packets = [answer(SENDER_SSRC, 160, 0, 0, 1000)];
        let quality = quality(&packets).expect("a report");
        assert!((quality.worst_jitter_ms - 20.0).abs() < 1e-9);
    }

    #[test]
    fn the_clock_is_read_from_the_last_sdp_of_the_call() {
        // Offered Opus, answered G.711: the answer is what the stream carries.
        let packets = [
            sip_with_sdp(
                at(0),
                "v=0\r\nm=audio 4000 RTP/AVP 111 0\r\na=rtpmap:111 opus/48000/2\r\n",
            ),
            sip_with_sdp(at(100), "v=0\r\nm=audio 4000 RTP/AVP 0\r\n"),
            answer(SENDER_SSRC, 160, 0, 0, 1000),
        ];
        let quality = quality(&packets).expect("a report");
        assert!((quality.worst_jitter_ms - 20.0).abs() < 1e-9);
    }
}
