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

pub mod attribution;
pub mod hep;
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
pub const DEFAULT_RETENTION_DAYS: u16 = 30;
/// The media clock captured RTCP is read against. Narrowband telephony, which is what a PBX carries.
const CLOCK_RATE: u32 = 8000;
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
