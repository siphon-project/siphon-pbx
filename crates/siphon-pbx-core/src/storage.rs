//! What the deployment stores, per organisation and per kind of data, and what each kind is kept for.
//!
//! **Measured by the leader, read by everyone.** Measuring scans the tables that hold the data: one grouped
//! pass per table, so its cost is the rows of the table and never the bytes (a stored audio value's size is
//! read from its header, not fetched). That is fine every few hours and wrong on every scrape or page view, so
//! the leader measures at the retention sweep's cadence ([`refresh`]) and writes the answer to
//! `storage_measurements`, replacing the previous one in one transaction. The operator's Storage page
//! ([`view`]) and the `siphon_pbx_stored_bytes` gauge read that snapshot and never scan. Only the leader
//! measures, so a deployment of several nodes measures once and reports once.
//!
//! **Sizes.** Recorded audio and voicemail are the size of the audio. A transcript is its segments and
//! summary, a call its trace, outcome and identifying text (its legs are not counted), an audit row the whole
//! row. Captured SIP is the partitions' total size, indexes included, and its row count is the planner's
//! estimate (counted exactly only for a partition the database has never analysed), because counting a day of
//! packets is the one scan here that is not cheap. An organisation's figures are never mixed with another's.
//!
//! **Organisation of nothing.** Captured SIP, and the audit rows of changes to the system itself, belong to no
//! organisation: they are measured under no tenant, and reported as the deployment's.

use std::collections::BTreeMap;

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::instances::Registration;
use crate::retention::{self, Fallbacks, Retention};
use crate::time;

/// One kind of stored data, as the Storage page counts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Recordings,
    Voicemail,
    Transcripts,
    CallHistory,
    AuditLog,
    SipTraces,
}

impl Kind {
    pub const ALL: [Self; 6] = [
        Self::Recordings,
        Self::Voicemail,
        Self::Transcripts,
        Self::CallHistory,
        Self::AuditLog,
        Self::SipTraces,
    ];

    /// What an organisation holds. Captured SIP is the deployment's alone.
    pub const PER_ORGANISATION: [Self; 5] = [
        Self::Recordings,
        Self::Voicemail,
        Self::Transcripts,
        Self::CallHistory,
        Self::AuditLog,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recordings => "recordings",
            Self::Voicemail => "voicemail",
            Self::Transcripts => "transcripts",
            Self::CallHistory => "call_history",
            Self::AuditLog => "audit_log",
            Self::SipTraces => "sip_traces",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }

    /// The retention windows that bound this kind. Voicemail has two.
    pub fn windows(self) -> &'static [retention::Kind] {
        match self {
            Self::Recordings => &[retention::Kind::Recordings],
            Self::Voicemail => &[
                retention::Kind::VoicemailHeard,
                retention::Kind::VoicemailUnheard,
            ],
            Self::Transcripts => &[retention::Kind::Transcripts],
            Self::CallHistory => &[retention::Kind::CallHistory],
            Self::AuditLog => &[retention::Kind::AuditLog],
            Self::SipTraces => &[retention::Kind::SipTraces],
        }
    }
}

/// One kind's measurement for one organisation (or, with no tenant, for the deployment).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    pub tenant: Option<TenantId>,
    pub kind: Kind,
    pub bytes: u64,
    pub rows: u64,
    /// When the oldest item was made. `None` when there is none.
    pub oldest_at: Option<jiff::Timestamp>,
}

/// Everything one measurement found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub measured_at: jiff::Timestamp,
    pub entries: Vec<Measured>,
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// One grouped pass over a table: each group's tenant (NULL for none), bytes, rows and oldest.
async fn grouped(
    client: &impl GenericClient,
    kind: Kind,
    statement: &str,
    into: &mut BTreeMap<(Option<String>, Kind), Measured>,
) -> Result<()> {
    for row in client.query(statement, &[]).await? {
        let tenant: Option<String> = row.get(0);
        let oldest: Option<std::time::SystemTime> = row.get(3);
        let measured = Measured {
            tenant: tenant.clone().map(TenantId::new),
            kind,
            bytes: unsigned(row.get(1)),
            rows: unsigned(row.get(2)),
            oldest_at: oldest.map(time::timestamp).transpose()?,
        };
        into.insert((tenant, kind), measured);
    }
    Ok(())
}

/// Measure everything. Reads only; takes no lock.
async fn measure(client: &impl GenericClient) -> Result<Vec<Measured>> {
    let mut found = BTreeMap::new();
    grouped(
        client,
        Kind::Recordings,
        "SELECT tenant_id::text, coalesce(sum(octet_length(audio)), 0)::bigint, count(*)::bigint, min(created_at)
         FROM call_recordings GROUP BY tenant_id",
        &mut found,
    )
    .await?;
    grouped(
        client,
        Kind::Voicemail,
        "SELECT tenant_id::text, coalesce(sum(octet_length(audio)), 0)::bigint, count(*)::bigint, min(received_at)
         FROM voicemail_messages GROUP BY tenant_id",
        &mut found,
    )
    .await?;
    grouped(
        client,
        Kind::Transcripts,
        "SELECT tenant_id::text,
                coalesce(sum(pg_column_size(segments) + coalesce(pg_column_size(summary), 0)), 0)::bigint,
                count(*)::bigint, min(created_at)
         FROM call_transcripts GROUP BY tenant_id",
        &mut found,
    )
    .await?;
    grouped(
        client,
        Kind::CallHistory,
        "SELECT tenant_id::text,
                coalesce(sum(pg_column_size(trace) + pg_column_size(outcome) + octet_length(sip_call_id)
                             + octet_length(dialled_number) + octet_length(caller_number)
                             + octet_length(caller_name)), 0)::bigint,
                count(*)::bigint, min(started_at)
         FROM calls GROUP BY tenant_id",
        &mut found,
    )
    .await?;
    grouped(
        client,
        Kind::AuditLog,
        "SELECT tenant_id::text, coalesce(sum(pg_column_size(audit_log.*)), 0)::bigint, count(*)::bigint, min(at)
         FROM audit_log GROUP BY tenant_id",
        &mut found,
    )
    .await?;
    let traces = measure_traces(client).await?;
    found.insert((None, Kind::SipTraces), traces);

    // Every organisation reports every kind it can hold, zero where it holds none, so a reader never has to
    // tell "none" from "not measured".
    let tenants = client.query("SELECT id::text FROM tenants", &[]).await?;
    for row in tenants {
        let tenant: String = row.get(0);
        for kind in Kind::PER_ORGANISATION {
            found
                .entry((Some(tenant.clone()), kind))
                .or_insert_with(|| Measured {
                    tenant: Some(TenantId::new(tenant.clone())),
                    kind,
                    bytes: 0,
                    rows: 0,
                    oldest_at: None,
                });
        }
    }
    found
        .entry((None, Kind::AuditLog))
        .or_insert_with(|| Measured {
            tenant: None,
            kind: Kind::AuditLog,
            bytes: 0,
            rows: 0,
            oldest_at: None,
        });
    Ok(found.into_values().collect())
}

/// Captured SIP: the partitions' total size, the rows by the planner's estimate (exact for a partition never
/// analysed), and the oldest packet of the oldest partition that has one.
async fn measure_traces(client: &impl GenericClient) -> Result<Measured> {
    let rows = client
        .query(
            "SELECT child.relname::text, pg_total_relation_size(child.oid)::bigint, child.reltuples::bigint
             FROM pg_inherits
             JOIN pg_class child ON child.oid = pg_inherits.inhrelid
             WHERE pg_inherits.inhparent = 'capture_packets'::regclass",
            &[],
        )
        .await?;
    let mut partitions: Vec<(jiff::civil::Date, String, i64, i64)> = rows
        .iter()
        .filter_map(|row| {
            let name: String = row.get(0);
            // Only a name this crate made is ever put into a statement below.
            let (start, _) = crate::capture::partition_range(&name)?;
            Some((start, name, row.get(1), row.get(2)))
        })
        .collect();
    partitions.sort();
    let (mut bytes, mut count) = (0u64, 0u64);
    let mut oldest = None;
    for (_, name, size, estimate) in &partitions {
        bytes += unsigned(*size);
        count += if *estimate >= 0 {
            unsigned(*estimate)
        } else {
            unsigned(
                client
                    .query_one(&format!("SELECT count(*)::bigint FROM {name}"), &[])
                    .await?
                    .get(0),
            )
        };
        if oldest.is_none() {
            let first: Option<std::time::SystemTime> = client
                .query_one(&format!("SELECT min(captured_at) FROM {name}"), &[])
                .await?
                .get(0);
            oldest = first.map(time::timestamp).transpose()?;
        }
    }
    Ok(Measured {
        tenant: None,
        kind: Kind::SipTraces,
        bytes,
        rows: count,
        oldest_at: oldest,
    })
}

/// Measure the deployment as the leader and replace the stored snapshot with what was found. `None` when this
/// process does not lead: it measures nothing and stores nothing.
pub async fn refresh(
    database: &Database,
    registration: &Registration,
    now: jiff::Timestamp,
) -> Result<Option<Snapshot>> {
    if !crate::retention_sweep::leads(database, registration).await? {
        return Ok(None);
    }
    let entries = {
        let connection = database.get().await?;
        measure(&*connection).await?
    };
    let mut connection = database.get().await?;
    let Some(transaction) = crate::leader::hold(&mut connection, registration).await? else {
        return Ok(None);
    };
    let tenants: Vec<Option<String>> = entries
        .iter()
        .map(|entry| {
            entry
                .tenant
                .as_ref()
                .map(|tenant| tenant.as_str().to_owned())
        })
        .collect();
    let kinds: Vec<&str> = entries.iter().map(|entry| entry.kind.as_str()).collect();
    let bytes: Vec<i64> = entries
        .iter()
        .map(|entry| i64::try_from(entry.bytes).unwrap_or(i64::MAX))
        .collect();
    let rows: Vec<i64> = entries
        .iter()
        .map(|entry| i64::try_from(entry.rows).unwrap_or(i64::MAX))
        .collect();
    let oldest: Vec<Option<std::time::SystemTime>> = entries
        .iter()
        .map(|entry| entry.oldest_at.map(time::system_time))
        .collect();
    transaction
        .execute("DELETE FROM storage_measurements", &[])
        .await?;
    // A tenant deleted since it was measured has no row to belong to; the foreign key would refuse it, so the
    // insert takes only the tenants that are still there.
    transaction
        .execute(
            "INSERT INTO storage_measurements (tenant_id, kind, bytes, row_count, oldest_at, measured_at)
             SELECT measured.tenant_id::uuid, measured.kind, measured.bytes, measured.row_count,
                    measured.oldest_at, $6
             FROM unnest($1::text[], $2::text[], $3::bigint[], $4::bigint[], $5::timestamptz[])
                  AS measured (tenant_id, kind, bytes, row_count, oldest_at)
             WHERE measured.tenant_id IS NULL
                OR EXISTS (SELECT 1 FROM tenants WHERE tenants.id = measured.tenant_id::uuid)",
            &[
                &tenants,
                &kinds,
                &bytes,
                &rows,
                &oldest,
                &time::system_time(now),
            ],
        )
        .await?;
    transaction.commit().await?;
    Ok(Some(Snapshot {
        measured_at: now,
        entries,
    }))
}

/// The stored snapshot, or `None` before the first measurement. A kind this release does not know is skipped.
pub async fn load(client: &impl GenericClient) -> Result<Option<Snapshot>> {
    let rows = client
        .query(
            "SELECT tenant_id::text, kind, bytes, row_count, oldest_at, measured_at FROM storage_measurements
             ORDER BY tenant_id NULLS LAST, kind",
            &[],
        )
        .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let measured_at = time::timestamp(first.get(5))?;
    let mut entries = Vec::with_capacity(rows.len());
    for row in &rows {
        let name: String = row.get(1);
        let Some(kind) = Kind::parse(&name) else {
            continue;
        };
        let tenant: Option<String> = row.get(0);
        let oldest: Option<std::time::SystemTime> = row.get(4);
        entries.push(Measured {
            tenant: tenant.map(TenantId::new),
            kind,
            bytes: unsigned(row.get(2)),
            rows: unsigned(row.get(3)),
            oldest_at: oldest.map(time::timestamp).transpose()?,
        });
    }
    Ok(Some(Snapshot {
        measured_at,
        entries,
    }))
}

/// One of the retention windows that bound a kind, and what it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Window {
    pub kind: retention::Kind,
    pub effective: Retention,
}

/// One kind as the Storage page shows it: what is held and what the policy keeps it for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KindStorage {
    pub kind: Kind,
    pub bytes: u64,
    pub rows: u64,
    pub oldest_at: Option<jiff::Timestamp>,
    pub retention: Vec<Window>,
}

/// One organisation's storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationStorage {
    pub id: String,
    pub name: String,
    /// Whether the operator holds the organisation: nothing of it is deleted by age.
    pub held: bool,
    pub total_bytes: u64,
    /// Empty before the first measurement.
    pub kinds: Vec<KindStorage>,
}

/// The Storage page: the last measurement, with each value beside what the policy keeps it for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct View {
    /// When the snapshot was measured. `None` before the first measurement.
    pub measured_at: Option<jiff::Timestamp>,
    /// The deployment's totals per kind, captured SIP and system audit rows included, against the
    /// deployment's default window.
    pub totals: Vec<KindStorage>,
    pub organisations: Vec<OrganisationStorage>,
}

fn windows(kind: Kind, resolved: &BTreeMap<retention::Kind, Retention>) -> Vec<Window> {
    kind.windows()
        .iter()
        .map(|window| Window {
            kind: *window,
            effective: resolved.get(window).copied().unwrap_or(Retention::Forever),
        })
        .collect()
}

/// The last snapshot read for the operator, never a scan.
pub async fn view(client: &impl GenericClient, fallbacks: Fallbacks) -> Result<View> {
    let snapshot = load(client).await?;
    let policy = retention::load_policy(client).await?;
    let find = |tenant: Option<&str>, kind: Kind| -> Option<&Measured> {
        snapshot.as_ref()?.entries.iter().find(|entry| {
            entry.kind == kind && entry.tenant.as_ref().map(TenantId::as_str) == tenant
        })
    };
    let entry = |measured: Option<&Measured>, kind, resolved: &BTreeMap<_, _>| KindStorage {
        kind,
        bytes: measured.map_or(0, |measured| measured.bytes),
        rows: measured.map_or(0, |measured| measured.rows),
        oldest_at: measured.and_then(|measured| measured.oldest_at),
        retention: windows(kind, resolved),
    };

    let deployment = retention::resolve(&policy, fallbacks, &BTreeMap::new(), false);
    let totals = Kind::ALL
        .into_iter()
        .map(|kind| {
            let mut total = entry(None, kind, &deployment);
            if let Some(snapshot) = &snapshot {
                for measured in snapshot.entries.iter().filter(|entry| entry.kind == kind) {
                    total.bytes += measured.bytes;
                    total.rows += measured.rows;
                    total.oldest_at = match (total.oldest_at, measured.oldest_at) {
                        (Some(one), Some(other)) => Some(one.min(other)),
                        (one, other) => one.or(other),
                    };
                }
            }
            total
        })
        .collect();

    let mut organisations = Vec::new();
    for row in client
        .query(
            "SELECT id::text, name, legal_hold_at IS NOT NULL FROM tenants ORDER BY name, id",
            &[],
        )
        .await?
    {
        let id: String = row.get(0);
        let held: bool = row.get(2);
        let choices = retention::load_choices(client, &TenantId::new(id.clone())).await?;
        let resolved = retention::resolve(&policy, fallbacks, &choices, held);
        let kinds: Vec<KindStorage> = if snapshot.is_some() {
            Kind::PER_ORGANISATION
                .into_iter()
                .map(|kind| entry(find(Some(&id), kind), kind, &resolved))
                .collect()
        } else {
            Vec::new()
        };
        organisations.push(OrganisationStorage {
            total_bytes: kinds.iter().map(|kind| kind.bytes).sum(),
            id,
            name: row.get(1),
            held,
            kinds,
        });
    }
    Ok(View {
        measured_at: snapshot.map(|snapshot| snapshot.measured_at),
        totals,
        organisations,
    })
}
