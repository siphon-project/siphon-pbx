//! Call flows: a draft that is edited, and immutable published versions, one of which is live.
//!
//! Saving a draft checks the revision it was based on, so two people (or two tabs) editing the same
//! flow cannot silently overwrite each other. Publishing validates the draft against the directory
//! as it is now, records it as the next version and makes that version live: its inbound numbers
//! then lead to this flow, and a number can lead to only one flow. Rolling back is making an
//! earlier version live, which is validated the same way.

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::ids::{NodeId, VoiceBotId};
use siphon_pbx_flow::model::{
    Block, Edge, Flow, FlowDirection, Node, NumberRange, NumericNumber, Position, port,
};
use siphon_pbx_flow::validate::{Validation, validate_as};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{
    Error, Result, conflict_on_duplicate, is_exclusion_violation, is_unique_violation,
    parse_stored, to_stored,
};
use crate::{FlowId, TenantId, clean_name, is_uuid, references, time};

/// The most blocks a flow may hold.
pub const MAX_NODES: usize = 500;
/// The most cables a flow may hold.
pub const MAX_EDGES: usize = 2000;

/// A flow in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlowSummary {
    pub id: FlowId,
    pub name: String,
    pub revision: i32,
    /// The version new calls enter, if one has been published.
    pub live_version: Option<i32>,
    /// The newest published version.
    pub latest_version: Option<i32>,
    /// The inbound numbers of the live version.
    pub numbers: Vec<String>,
    /// The blocks of consecutive numbers the live version claims, both ends written out.
    pub ranges: Vec<RangeClaim>,
    /// Whether the live version takes every other number of the organisation.
    pub catch_all: bool,
    /// Whether the draft differs from the newest published version (always true before the first).
    pub draft_changed: bool,
    /// Which way its calls go, from the live version's entry block, else the draft's. Read in the query rather than by parsing
    /// the document, so listing flows stays one round trip.
    pub direction: FlowDirection,
    /// Whether this is the organisation's default outbound flow (`tenants.outbound_flow_id`). Carried in
    /// the list so anybody who may read flows can see which one it is: the setting itself is the settings
    /// section's, and a flows-only member could not otherwise tell.
    pub default_outbound: bool,
    pub updated_at: jiff::Timestamp,
}

/// A flow with its draft.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlowRecord {
    #[serde(flatten)]
    pub summary: FlowSummary,
    pub draft: Flow,
}

/// A published version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FlowVersion {
    pub version: i32,
    pub published_at: jiff::Timestamp,
    /// The name of whoever published it, if their account still exists.
    pub published_by: Option<String>,
    pub numbers: Vec<String>,
    /// The blocks of consecutive numbers this version claims, both ends written out.
    pub ranges: Vec<RangeClaim>,
    /// Whether this version takes every other number of the organisation.
    pub catch_all: bool,
    pub live: bool,
}

/// What publishing did.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum PublishOutcome {
    /// The draft is now this version, and live.
    Published {
        version: i32,
        validation: Validation,
    },
    /// The draft has errors; nothing changed.
    Refused { validation: Validation },
}

fn check_id(id: &FlowId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("flow"))
    }
}

/// A new flow's first draft: its entry block cabled to a hang-up, ready for blocks. Which entry it
/// gets is what makes the flow inbound or outbound; nothing else records the direction.
pub fn starter(name: &str, direction: FlowDirection) -> Flow {
    Flow {
        name: name.to_owned(),
        nodes: vec![
            Node {
                id: NodeId::from(direction.as_str()),
                position: Position { x: 40.0, y: 160.0 },
                label: None,
                block: direction.entry(),
            },
            Node {
                id: NodeId::from("hang-up"),
                position: Position { x: 360.0, y: 160.0 },
                label: None,
                block: Block::HangUp,
            },
        ],
        edges: vec![Edge {
            from: NodeId::from(direction.as_str()),
            port: port::NEXT.into(),
            to: NodeId::from("hang-up"),
        }],
    }
}

fn cleaned(flow: &Flow) -> Result<Flow> {
    let mut flow = flow.clone();
    flow.name = clean_name("flow", &flow.name)?;
    if flow.nodes.len() > MAX_NODES {
        return Err(Error::Invalid(format!(
            "a flow may hold at most {MAX_NODES} blocks"
        )));
    }
    if flow.edges.len() > MAX_EDGES {
        return Err(Error::Invalid(format!(
            "a flow may hold at most {MAX_EDGES} cables"
        )));
    }
    Ok(flow)
}

/// The inbound numbers a flow claims, each once.
pub fn inbound_numbers(flow: &Flow) -> Vec<String> {
    flow.nodes
        .iter()
        .filter_map(|node| match &node.block {
            Block::Inbound(inbound) => Some(inbound.numbers.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// A number a call could have been dialled to reach this flow: the first number it names, or failing
/// that the first number of its first block.
///
/// What a simulation dials when the scenario names no number. A flow that claims only every other number
/// of its organisation names nothing at all, so a scenario against that one has to say what was dialled —
/// there is no number it could pick that would be more right than any other.
pub fn first_claimed_number(flow: &Flow) -> Option<String> {
    if let Some(number) = inbound_numbers(flow).into_iter().next() {
        return Some(number);
    }
    inbound_claims(flow)
        .ok()?
        .ranges
        .first()
        .map(|range| range.first.to_string())
}

/// A block of consecutive numbers a flow claims, both ends included.
///
/// Held as the numbers' own values, which is the form the lookup compares a dialled number against and
/// the form the database stores. The written form's leading `+` is not kept: both spellings of a number
/// read as one value, so a block claimed as `+15550140` to `+15550149` is also the block a carrier
/// delivering `15550143` lands in. Nothing records how many digits those numbers have, because a value
/// with no leading zero already says which number it is — see [`NumericNumber`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClaimedRange {
    pub first: i64,
    pub last: i64,
}

/// A block of consecutive numbers as the API reports it: both ends written out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeClaim {
    pub from: String,
    pub to: String,
}

impl From<&ClaimedRange> for RangeClaim {
    fn from(range: &ClaimedRange) -> Self {
        Self {
            from: range.first.to_string(),
            to: range.last.to_string(),
        }
    }
}

/// Everything a flow's entry block claims. What `claim_numbers` writes and what a call is matched
/// against, in one place so the two cannot drift.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Claims {
    /// Numbers named outright, each once.
    pub numbers: Vec<String>,
    /// Blocks of consecutive numbers, each once, in order.
    pub ranges: Vec<ClaimedRange>,
    /// Whether the flow takes every other number of its organisation.
    pub catch_all: bool,
}

/// What a flow claims, refusing a block the validator would have refused.
///
/// A published document has been through the validator, so a bad block cannot reach here from a
/// publish — but `make_live` re-reads a document stored by an older release, and a claim that cannot be
/// read must not silently become no claim at all. It is refused instead, naming the block.
pub fn inbound_claims(flow: &Flow) -> Result<Claims> {
    let mut claims = Claims::default();
    let mut numbers = BTreeSet::new();
    let mut ranges = BTreeSet::new();
    for node in &flow.nodes {
        if let Block::Inbound(inbound) = &node.block {
            numbers.extend(
                inbound
                    .numbers
                    .iter()
                    .map(|number| canonical_number(number)),
            );
            claims.catch_all |= inbound.catch_all;
            for range in &inbound.ranges {
                let (first, last) = range.bounds().map_err(|fault| {
                    Error::Invalid(format!(
                        "{}-{} is not a block of numbers: {fault}",
                        range.from, range.to
                    ))
                })?;
                ranges.insert(ClaimedRange {
                    first: first.value,
                    last: last.value,
                });
            }
        }
    }
    claims.numbers = numbers.into_iter().collect();
    claims.ranges = ranges.into_iter().collect();
    Ok(claims)
}

/// [`canonical_number`] as one SQL expression over a row of `flow_numbers`. The unique index of migration
/// 0105 is over exactly this expression, so a query written with it uses the index, and a row an older
/// release wrote under the other spelling during a rolling upgrade is still found and still collides.
macro_rules! canonical_claim_sql {
    () => {
        "(CASE WHEN flow_numbers.number ~ '^\\+[0-9]+$' THEN substr(flow_numbers.number, 2)
               ELSE flow_numbers.number END)"
    };
}

/// The spelling the administrator typed for the number of one `flow_numbers` row, as one SQL expression: the
/// matching name in the inbound blocks of the flow's live document, and the row's own (canonical) number when
/// the document no longer names it. The claim index is canonical (see [`canonical_number`]) and is for the
/// database to compare; what an administrator is shown is what they wrote.
macro_rules! typed_claim_sql {
    () => {
        "COALESCE((SELECT named.number
                   FROM flows AS owner
                   JOIN flow_versions ON flow_versions.flow_id = owner.id
                                     AND flow_versions.version = owner.live_version,
                        jsonb_array_elements(flow_versions.document -> 'nodes') AS node,
                        jsonb_array_elements_text(
                            CASE WHEN node -> 'block' ->> 'type' = 'inbound'
                                 THEN COALESCE(node -> 'block' -> 'numbers', '[]'::jsonb)
                                 ELSE '[]'::jsonb END) AS named (number)
                   WHERE owner.id = flow_numbers.flow_id
                     AND (CASE WHEN named.number ~ '^\\+[0-9]+$' THEN substr(named.number, 2)
                               ELSE named.number END) = flow_numbers.number
                   LIMIT 1),
                  flow_numbers.number)"
    };
}

/// The way a flow goes, as one SQL expression over a row of `flows`: the entry block of the version that is
/// live, because a published version is validated and so is never mixed, or of the draft while nothing is
/// published. A document with an `inbound` block is inbound, otherwise one with an `outbound` block is
/// outbound, otherwise inbound: a stray, unconnected outbound block dragged onto an inbound flow's draft
/// does not turn it round. The flow list and the directory both read it from here.
macro_rules! flow_direction_sql {
    () => {
        "(SELECT CASE
                    WHEN COALESCE(bool_or(node -> 'block' ->> 'type' = 'inbound'), false) THEN 'inbound'
                    WHEN COALESCE(bool_or(node -> 'block' ->> 'type' = 'outbound'), false) THEN 'outbound'
                    ELSE 'inbound'
                END
         FROM jsonb_array_elements(COALESCE(
                  (SELECT version_row.document FROM flow_versions version_row
                   WHERE version_row.flow_id = flows.id AND version_row.version = flows.live_version),
                  flows.draft) -> 'nodes') node)"
    };
}

pub(crate) use flow_direction_sql;

const SUMMARY: &str = concat!(
    "
    flows.id::text,
    flows.name,
    flows.revision,
    flows.live_version,
    latest.version,
    COALESCE((SELECT array_agg(",
    typed_claim_sql!(),
    " ORDER BY flow_numbers.number)
              FROM flow_numbers WHERE flow_numbers.flow_id = flows.id), '{}'),
    flows.draft IS DISTINCT FROM latest.document,
    flows.updated_at,
    flows.draft::text,
    ",
    flow_direction_sql!(),
    ",
    COALESCE((SELECT jsonb_agg(jsonb_build_object('from', lower(span)::text,
                                                 'to', (upper(span) - 1)::text)
                               ORDER BY lower(span))
              FROM flow_number_ranges WHERE flow_id = flows.id), '[]'::jsonb)::text,
    EXISTS (SELECT 1 FROM flow_catch_all WHERE flow_id = flows.id),
    EXISTS (SELECT 1 FROM tenants
            WHERE tenants.id = flows.tenant_id AND tenants.outbound_flow_id = flows.id)"
);

const FROM: &str = "
    FROM flows
    LEFT JOIN LATERAL (
        SELECT version, document FROM flow_versions
        WHERE flow_id = flows.id ORDER BY version DESC LIMIT 1
    ) latest ON true";

fn summary_from_row(row: &tokio_postgres::Row) -> Result<FlowSummary> {
    Ok(FlowSummary {
        id: FlowId::new(row.get::<_, String>(0)),
        name: row.get(1),
        revision: row.get(2),
        live_version: row.get(3),
        latest_version: row.get(4),
        numbers: row.get(5),
        ranges: parse_stored("flow number blocks", row.get(10))?,
        catch_all: row.get(11),
        default_outbound: row.get(12),
        draft_changed: row.get(6),
        direction: match row.get::<_, String>(9).as_str() {
            "outbound" => FlowDirection::Outbound,
            _ => FlowDirection::Inbound,
        },
        updated_at: time::timestamp(row.get::<_, SystemTime>(7))?,
    })
}

fn record_from_row(row: &tokio_postgres::Row) -> Result<FlowRecord> {
    Ok(FlowRecord {
        summary: summary_from_row(row)?,
        draft: parse_stored("flow", row.get(8))?,
    })
}

async fn fetch(client: &impl GenericClient, tenant: &TenantId, id: &FlowId) -> Result<FlowRecord> {
    let row = client
        .query_opt(
            &format!("SELECT {SUMMARY} {FROM} WHERE flows.tenant_id = $1::text::uuid AND flows.id = $2::text::uuid"),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("flow"))?;
    record_from_row(&row)
}

/// One flow's summary (its name and which way its calls go), on a connection or inside a transaction.
pub(crate) async fn summary(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &FlowId,
) -> Result<FlowSummary> {
    check_id(id)?;
    Ok(fetch(client, tenant, id).await?.summary)
}

/// All flows, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<FlowSummary>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {SUMMARY} {FROM} WHERE flows.tenant_id = $1::text::uuid ORDER BY flows.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(summary_from_row).collect()
}

/// One flow with its draft.
pub async fn get(database: &Database, tenant: &TenantId, id: &FlowId) -> Result<FlowRecord> {
    check_id(id)?;
    let connection = database.get().await?;
    fetch(&*connection, tenant, id).await
}

fn duplicate(name: &str) -> impl FnOnce() -> String + '_ {
    move || format!("a flow named \u{201c}{name}\u{201d} already exists")
}

/// Create a flow with a starter draft.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    name: &str,
    direction: FlowDirection,
) -> Result<FlowRecord> {
    let name = clean_name("flow", name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let record = insert(&transaction, by, tenant, &starter(&name, direction)).await?;
    transaction.commit().await?;
    Ok(record)
}

/// Create a flow whose first draft is `draft`, in `client`'s transaction, and record it. What [`create`]
/// does with a starter, and what an organisation's first flow is created through, so a flow made for a new
/// organisation is a row exactly like one an administrator made.
pub(crate) async fn insert(
    client: &impl GenericClient,
    by: Actor<'_>,
    tenant: &TenantId,
    draft: &Flow,
) -> Result<FlowRecord> {
    let draft = cleaned(draft)?;
    let stored = to_stored("flow", &draft)?;
    let id: String = client
        .query_one(
            "INSERT INTO flows (tenant_id, draft) VALUES ($1::text::uuid, $2::text::jsonb) RETURNING id::text",
            &[&tenant.as_str(), &stored],
        )
        .await
        .map_err(conflict_on_duplicate(duplicate(&draft.name)))?
        .get(0);
    let record = fetch(client, tenant, &FlowId::new(id)).await?;
    audit::record(client, Some(tenant), by, "flow.created", &draft.name).await?;
    Ok(record)
}

/// Save the draft, if it is still at `revision`. Not in the audit log: the editor saves every edit as
/// it goes, and a draft reaches no call until it is published, which is logged.
pub async fn save_draft(
    database: &Database,
    tenant: &TenantId,
    id: &FlowId,
    revision: i32,
    flow: &Flow,
) -> Result<FlowRecord> {
    check_id(id)?;
    let flow = cleaned(flow)?;
    let draft = to_stored("flow", &flow)?;
    let connection = database.get().await?;
    let updated = connection
        .execute(
            "UPDATE flows SET draft = $4::text::jsonb, revision = revision + 1, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid AND revision = $3",
            &[&tenant.as_str(), &id.as_str(), &revision, &draft],
        )
        .await
        .map_err(conflict_on_duplicate(duplicate(&flow.name)))?;
    if updated == 0 {
        let current = fetch(&*connection, tenant, id).await?;
        return Err(Error::Conflict(format!(
            "the flow was saved elsewhere since you opened it (revision {} is newer than {revision}); reload it to continue",
            current.summary.revision
        )));
    }
    fetch(&*connection, tenant, id).await
}

/// Replace a flow's draft in `client`'s transaction and return its new revision, for the operator's request to
/// bring a provisioned default flow up to the current default: the draft is then published like any other
/// ([`publish_in`]). Not audited here; the caller's own entry says what was done.
pub(crate) async fn replace_draft_in(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &FlowId,
    flow: &Flow,
) -> Result<i32> {
    check_id(id)?;
    let flow = cleaned(flow)?;
    let draft = to_stored("flow", &flow)?;
    let row = client
        .query_opt(
            "UPDATE flows SET draft = $3::text::jsonb, revision = revision + 1, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING revision",
            &[&tenant.as_str(), &id.as_str(), &draft],
        )
        .await
        .map_err(conflict_on_duplicate(duplicate(&flow.name)))?
        .ok_or(Error::NotFound("flow"))?;
    Ok(row.get(0))
}

/// What another flow already claims, when it collides with what this one is claiming: the claim in
/// words, that flow's name, and whether it belongs to the same organisation.
fn collision(row: &tokio_postgres::Row, claim: String) -> Error {
    let same_tenant: bool = row.get(1);
    Error::Conflict(if same_tenant {
        format!(
            "{claim} already leads to flow \u{201c}{}\u{201d}; remove it there first",
            row.get::<_, String>(0)
        )
    } else {
        format!("{claim} is in use elsewhere on this system")
    })
}

/// Make `flow` the live document of flow `id`: point everything it claims at it — the numbers it names,
/// the blocks of consecutive numbers it takes, and its organisation's catch-all.
///
/// Refused if another flow's live version already claims any of it. The three claims are checked before
/// anything is written, so the message names the other flow; the database's own constraints then hold
/// where two publishes race between a check and its insert.
async fn claim_numbers(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &FlowId,
    flow: &Flow,
) -> Result<()> {
    let claims = inbound_claims(flow)?;
    // Held to the organisation's own numbers here as well as by the validator, because this is inside the
    // publish's transaction: the tenant row is held shared (a number's removal holds it exclusive), so a
    // number cannot be removed between the validator's read and this write.
    client
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    let owned = crate::numbers::owned(client, tenant).await?;
    for number in &claims.numbers {
        if owned.owns(number) == Some(false) {
            return Err(Error::Invalid(format!(
                "{number} is not one of the organisation's numbers: add it under Trunks first"
            )));
        }
    }
    for range in &claims.ranges {
        if !owned.covers(range.first, range.last) {
            return Err(Error::Invalid(format!(
                "the block {}-{} is not all among the organisation's numbers: add it under Trunks first",
                range.first, range.last
            )));
        }
    }
    let taken = client
        .query_opt(
            concat!(
                "SELECT flows.name, flow_numbers.tenant_id = $1::text::uuid, flow_numbers.number
                 FROM flow_numbers JOIN flows ON flows.id = flow_numbers.flow_id
                 WHERE ",
                canonical_claim_sql!(),
                " = ANY($3) AND flow_numbers.flow_id <> $2::text::uuid
                 ORDER BY flow_numbers.number
                 LIMIT 1"
            ),
            &[&tenant.as_str(), &id.as_str(), &claims.numbers],
        )
        .await?;
    if let Some(row) = taken {
        return Err(collision(&row, row.get::<_, String>(2)));
    }
    // A block of ours overlapping a block of another flow's. The overlap is asked of the database rather
    // than computed here, because the stored blocks are the ones that must not be overlapped and there
    // may be any number of them; `&&` on the stored span is the same test its exclusion constraint makes.
    let firsts: Vec<i64> = claims.ranges.iter().map(|range| range.first).collect();
    let lasts: Vec<i64> = claims.ranges.iter().map(|range| range.last).collect();
    let overlapping = client
        .query_opt(
            "SELECT flows.name, flow_number_ranges.tenant_id = $1::text::uuid,
                    lower(flow_number_ranges.span)::text,
                    (upper(flow_number_ranges.span) - 1)::text
             FROM flow_number_ranges JOIN flows ON flows.id = flow_number_ranges.flow_id
             WHERE flow_number_ranges.flow_id <> $2::text::uuid
               AND EXISTS (
                   SELECT 1 FROM unnest($3::bigint[], $4::bigint[]) AS wanted (first, last)
                   WHERE flow_number_ranges.span && int8range(wanted.first, wanted.last + 1, '[)'))
             ORDER BY lower(flow_number_ranges.span)
             LIMIT 1",
            &[&tenant.as_str(), &id.as_str(), &firsts, &lasts],
        )
        .await?;
    if let Some(row) = overlapping {
        let claim = format!(
            "the block {}-{}",
            row.get::<_, String>(2),
            row.get::<_, String>(3)
        );
        return Err(collision(&row, claim));
    }
    if claims.catch_all {
        let held = client
            .query_opt(
                "SELECT flows.name, true
                 FROM flow_catch_all JOIN flows ON flows.id = flow_catch_all.flow_id
                 WHERE flow_catch_all.tenant_id = $1::text::uuid
                   AND flow_catch_all.flow_id <> $2::text::uuid",
                &[&tenant.as_str(), &id.as_str()],
            )
            .await?;
        if let Some(row) = held {
            return Err(collision(
                &row,
                "every other number of this organisation".to_owned(),
            ));
        }
    }
    client
        .execute(
            "DELETE FROM flow_numbers WHERE flow_id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    client
        .execute(
            "DELETE FROM flow_number_ranges WHERE flow_id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    client
        .execute(
            "DELETE FROM flow_catch_all WHERE flow_id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    for number in &claims.numbers {
        client
            .execute(
                "INSERT INTO flow_numbers (number, tenant_id, flow_id) VALUES ($1, $2::text::uuid, $3::text::uuid)",
                &[number, &tenant.as_str(), &id.as_str()],
            )
            .await
            .map_err(exclusive_claim(number.clone()))?;
    }
    for range in &claims.ranges {
        client
            .execute(
                "INSERT INTO flow_number_ranges (tenant_id, flow_id, span)
                 VALUES ($1::text::uuid, $2::text::uuid,
                         int8range($3::bigint, $4::bigint + 1, '[)'))",
                &[&tenant.as_str(), &id.as_str(), &range.first, &range.last],
            )
            .await
            .map_err(exclusive_claim(format!(
                "the block {}-{}",
                range.first, range.last
            )))?;
    }
    if claims.catch_all {
        client
            .execute(
                "INSERT INTO flow_catch_all (tenant_id, flow_id) VALUES ($1::text::uuid, $2::text::uuid)",
                &[&tenant.as_str(), &id.as_str()],
            )
            .await
            .map_err(exclusive_claim(
                "every other number of this organisation".to_owned(),
            ))?;
    }
    Ok(())
}

/// A claim the database refused because something else already holds it, reported as the conflict it is
/// rather than as a server error.
///
/// This is the path a publish takes when a second publish claimed the same numbers after the check above
/// read the table and before this insert ran. Both a duplicate number and an overlapping block land here:
/// a number's claim is a primary key, a block's is an exclusion constraint, and the two raise different
/// SQLSTATEs for the same thing happening.
fn exclusive_claim(claim: String) -> impl FnOnce(tokio_postgres::Error) -> Error {
    move |error| {
        if is_unique_violation(&error) || is_exclusion_violation(&error) {
            Error::Conflict(format!("{claim} was claimed elsewhere just now; try again"))
        } else {
            Error::Database(error)
        }
    }
}

/// Publish the draft, if it is still at `revision` and valid against `directory`.
pub async fn publish(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &FlowId,
    revision: i32,
    directory: &(dyn Directory + Sync),
) -> Result<PublishOutcome> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let outcome = publish_in(&transaction, by, tenant, id, revision, directory).await?;
    // A refused draft wrote nothing, so there is nothing to keep: the transaction is dropped unfinished.
    if matches!(outcome, PublishOutcome::Published { .. }) {
        transaction.commit().await?;
    }
    Ok(outcome)
}

/// [`publish`], in `client`'s transaction, which the caller commits. The one publish path, so a flow
/// published for a new organisation is validated, versioned and claims its numbers exactly as one an
/// administrator publishes.
pub(crate) async fn publish_in(
    client: &impl GenericClient,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &FlowId,
    revision: i32,
    directory: &(dyn Directory + Sync),
) -> Result<PublishOutcome> {
    check_id(id)?;
    let row = client
        .query_opt(
            "SELECT draft::text, revision FROM flows
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("flow"))?;
    let draft: Flow = parse_stored("flow", row.get(0))?;
    let current: i32 = row.get(1);
    if current != revision {
        return Err(Error::Conflict(format!(
            "the flow was saved elsewhere since you opened it (revision {current} is newer than {revision}); reload it before publishing"
        )));
    }
    let validation = validate_as(
        &draft,
        Some(&siphon_pbx_flow::ids::FlowId::from(id)),
        directory,
    );
    if !validation.is_publishable() {
        return Ok(PublishOutcome::Refused { validation });
    }
    let version: i32 = client
        .query_one(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM flow_versions WHERE flow_id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?
        .get(0);
    let document = to_stored("flow", &draft)?;
    // A version names the organisation's account that published it; an operator has none there.
    let published_by = match by {
        Actor::User(user) => Some(user.user_id.as_str()),
        Actor::Operator(_) => None,
    };
    client
        .execute(
            "INSERT INTO flow_versions (flow_id, tenant_id, version, document, published_by)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4::text::jsonb, $5::text::uuid)",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &version,
                &document,
                &published_by,
            ],
        )
        .await?;
    client
        .execute(
            "UPDATE flows SET live_version = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &version],
        )
        .await?;
    claim_numbers(client, tenant, id, &draft).await?;
    audit::record(
        client,
        Some(tenant),
        by,
        "flow.published",
        &format!("{} version {version}", draft.name),
    )
    .await?;
    Ok(PublishOutcome::Published {
        version,
        validation,
    })
}

/// One change to what a flow's inbound block claims, made to the flow's live version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Amendment {
    /// Name a number outright.
    AddNumber(String),
    /// Stop naming a number (under either of its two spellings, see [`canonical_number`]).
    RemoveNumber(String),
    /// Claim a block of consecutive numbers.
    AddRange(NumberRange),
    /// Stop claiming a block, the same ends.
    RemoveRange(NumberRange),
    /// Name which bot the flow's voice block hands the call to (`Some`, the reserved `operator` or one of the
    /// organisation's), or name none (`None`: the organisation's own bot, as a block that names none resolves).
    /// Changes nothing else in the flow.
    SetVoiceBot(Option<VoiceBotId>),
    /// Name a pool of bots in the flow's voice blocks in place of the one bot they name (see
    /// [`crate::flow_extras::set_voice_pool`]). Changes nothing else in the flow.
    SetVoicePool(siphon_pbx_flow::model::BotPool),
}

impl Amendment {
    /// The audit entry's action and what it names, for a flow called `flow`.
    fn recorded(&self, flow: &str) -> (&'static str, String) {
        match self {
            Self::AddNumber(number) => ("flow.number_attached", format!("{number} on {flow}")),
            Self::RemoveNumber(number) => ("flow.number_detached", format!("{number} on {flow}")),
            Self::AddRange(range) => (
                "flow.number_range_attached",
                format!("{}-{} on {flow}", range.from, range.to),
            ),
            Self::RemoveRange(range) => (
                "flow.number_range_detached",
                format!("{}-{} on {flow}", range.from, range.to),
            ),
            Self::SetVoiceBot(bot) => (
                "flow.voice_bot_set",
                format!(
                    "{} on {flow}",
                    bot.as_ref()
                        .map_or("the organisation's own bot", |bot| bot.as_str())
                ),
            ),
            Self::SetVoicePool(pool) => (
                "flow.voice_pool_set",
                format!("{} bots on {flow}", pool.members.len()),
            ),
        }
    }

    /// Make this change to `flow`, saying whether it changed anything.
    fn apply_to(&self, flow: &mut Flow) -> Result<bool> {
        match self {
            Self::SetVoiceBot(bot) => set_voice_bot(flow, bot.as_ref()),
            Self::SetVoicePool(pool) => crate::flow_extras::set_voice_pool(flow, pool),
            claim => Ok(apply(inbound_block(flow)?, claim)),
        }
    }
}

/// Name `bot` in every Voice bot block of `flow`, and in every Prepare bot block, which has to prepare the bot
/// the conversation will be with. Nothing else in the flow is touched. Says whether anything changed.
///
/// [`Error::NoVoiceBlock`] when the flow has no Voice bot block (a Prepare bot block alone is not one), and
/// the flow is as it was.
pub fn set_voice_bot(flow: &mut Flow, bot: Option<&VoiceBotId>) -> Result<bool> {
    if !flow
        .nodes
        .iter()
        .any(|node| matches!(node.block, Block::VoiceBot(_)))
    {
        return Err(Error::NoVoiceBlock);
    }
    let mut changed = false;
    for node in &mut flow.nodes {
        let named = match &mut node.block {
            // A block that spreads its calls over a pool names its bots there; a single bot set here
            // would be refused beside it, and the pool is the choice the author made.
            Block::VoiceBot(block) if block.pool.is_none() => &mut block.bot,
            Block::PrepareVoiceBot(block) if block.pool.is_none() => &mut block.bot,
            _ => continue,
        };
        if named.as_ref() != bot {
            *named = bot.cloned();
            changed = true;
        }
    }
    Ok(changed)
}

/// What [`amend_inbound`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Amended {
    /// The live version already said it (a number it names, a block it claims) or never said it (one it
    /// does not claim, to take away): nothing was written, and this is the version that stays live.
    Unchanged { version: i32 },
    /// A new version carrying the change is live.
    Published { version: i32 },
}

/// Whether `number` and `other` are one number: the same text, or the same number with its leading `+`
/// written or left off ([`canonical_number`]).
fn same_number(number: &str, other: &str) -> bool {
    canonical_number(number) == canonical_number(other)
}

/// Whether two blocks are the same block: the same ends as numbers, whether or not either is written with
/// its `+`. A block that is not one (its ends cannot be read) is the same only as itself, so the validator
/// is what refuses it rather than this comparison hiding it.
fn same_range(range: &NumberRange, other: &NumberRange) -> bool {
    match (range.bounds(), other.bounds()) {
        (Ok(range), Ok(other)) => range == other,
        _ => range == other,
    }
}

/// The inbound block an amendment edits, which has to be the flow's only one.
fn inbound_block(flow: &mut Flow) -> Result<&mut siphon_pbx_flow::model::Inbound> {
    if flow.direction() == Some(FlowDirection::Outbound) {
        return Err(Error::Invalid(
            "this is an outbound flow, which claims no numbers: numbers lead to an inbound flow"
                .to_owned(),
        ));
    }
    let mut blocks = flow
        .nodes
        .iter_mut()
        .filter_map(|node| match &mut node.block {
            Block::Inbound(inbound) => Some(inbound),
            _ => None,
        });
    match (blocks.next(), blocks.next()) {
        (Some(only), None) => Ok(only),
        (None, _) => Err(Error::Invalid(
            "this flow has no inbound block, so it claims no numbers".to_owned(),
        )),
        (Some(_), Some(_)) => Err(Error::Invalid(
            "this flow has more than one inbound block, so which one takes the number is not for a request to say"
                .to_owned(),
        )),
    }
}

/// Apply `amendment` to `inbound`, saying whether it changed anything.
fn apply(inbound: &mut siphon_pbx_flow::model::Inbound, amendment: &Amendment) -> bool {
    match amendment {
        Amendment::AddNumber(number) => {
            if inbound
                .numbers
                .iter()
                .any(|named| same_number(number, named))
            {
                return false;
            }
            inbound.numbers.push(number.clone());
            true
        }
        Amendment::RemoveNumber(number) => {
            let before = inbound.numbers.len();
            inbound.numbers.retain(|named| !same_number(number, named));
            inbound.numbers.len() != before
        }
        Amendment::AddRange(range) => {
            if inbound
                .ranges
                .iter()
                .any(|claimed| same_range(range, claimed))
            {
                return false;
            }
            inbound.ranges.push(range.clone());
            true
        }
        Amendment::RemoveRange(range) => {
            let before = inbound.ranges.len();
            inbound.ranges.retain(|claimed| !same_range(range, claimed));
            inbound.ranges.len() != before
        }
        // Not a claim: [`Amendment::apply_to`] never hands it here.
        Amendment::SetVoiceBot(_) | Amendment::SetVoicePool(_) => false,
    }
}

/// The validator's errors in one sentence, for a refusal that has to say why.
pub fn refusal_message(validation: &Validation) -> String {
    let errors: Vec<&str> = validation
        .issues
        .iter()
        .filter(|issue| issue.severity == siphon_pbx_flow::validate::Severity::Error)
        .map(|issue| issue.message.as_str())
        .collect();
    format!("the flow would not validate: {}", errors.join("; "))
}

/// [`Error::DraftPending`] when `draft` is not `live`: publishing a change to the live version would publish or
/// replace the administrator's unpublished edits. The one check every amendment of a live version makes.
pub(crate) fn refuse_pending_draft(name: &str, draft: &Flow, live: &Flow) -> Result<()> {
    if draft != live {
        return Err(Error::DraftPending(format!(
            "the flow \u{201c}{name}\u{201d} has changes that are not published, and publishing this would publish or replace them; publish or discard them first"
        )));
    }
    Ok(())
}

/// Change what a flow's inbound block claims, as one new published version, in one transaction.
///
/// **It edits the live version, not the draft**, and refuses to when the two differ ([`Error::DraftPending`]):
/// publishing makes the draft the new version, so an administrator's unpublished edit would otherwise go live
/// with the number, or be replaced by it. A flow never published has no live version to edit and is refused
/// the same way. The comparison is of the two documents as flows, not of their text.
///
/// The change is then written as the flow's draft and published through `publish_in`, so what a number may
/// be, who else may hold it and what the flow must still satisfy are the publish path's own: the validator's
/// refusal comes back as [`Error::Invalid`], a number or block another flow holds as [`Error::Conflict`] with
/// the messages a publish gives, and a refused publish leaves the draft and the version as they were because
/// nothing is committed. There is no second check.
///
/// **Idempotent against the live version, and decided before the draft is looked at**: a number it already
/// names (or a block it already claims) is [`Amended::Unchanged`] and writes nothing, so a retry after an
/// administrator has started editing is still answered, and a removal of what it never claimed likewise. A
/// flow that does not have exactly one inbound block, or is outbound, is [`Error::Invalid`].
///
/// The flow's row is locked for the whole transaction, so two amendments of one flow queue and each is made
/// on the version the other left.
pub async fn amend_inbound(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &FlowId,
    amendment: &Amendment,
    directory: &(dyn Directory + Sync),
) -> Result<Amended> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT flows.name, flows.draft::text, flows.revision, flows.live_version
             FROM flows WHERE flows.tenant_id = $1::text::uuid AND flows.id = $2::text::uuid
             FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("flow"))?;
    let name: String = row.get(0);
    let draft: Flow = parse_stored("flow", row.get(1))?;
    let revision: i32 = row.get(2);
    let Some(live_version) = row.get::<_, Option<i32>>(3) else {
        // An outbound flow takes no number whether or not it was ever published, and says so rather than
        // asking for a publish that would change nothing.
        amendment.apply_to(&mut draft.clone())?;
        return Err(Error::DraftPending(format!(
            "the flow \u{201c}{name}\u{201d} has not been published, so there is no live version to change; publish it first"
        )));
    };
    let live: Flow = parse_stored(
        "flow version",
        transaction
            .query_one(
                "SELECT document::text FROM flow_versions
                 WHERE flow_id = $1::text::uuid AND version = $2",
                &[&id.as_str(), &live_version],
            )
            .await?
            .get(0),
    )?;
    let mut amended = live.clone();
    let changed = amendment.apply_to(&mut amended)?;
    if !changed {
        // Nothing to write, and the draft is not looked at: the answer is about the live version.
        return Ok(Amended::Unchanged {
            version: live_version,
        });
    }
    // Refused as a request, not by the validator, so it is a 409 about the deployment and not a 422 about the
    // flow: the reserved bot is the one the deployment provides, and there is none to name.
    if let Amendment::SetVoiceBot(Some(bot)) = amendment
        && bot.is_operator()
        && directory.deployment_voice_bot().is_none()
    {
        return Err(Error::NoDeploymentVoiceBot);
    }
    // Refused naming the request's field, by the validator's own pool checks, before the publish reports them
    // as the flow's.
    if let Amendment::SetVoicePool(pool) = amendment {
        crate::flow_extras::FlowExtras {
            pool: Some(pool.clone()),
            listen: None,
        }
        .check(&amended, directory)?;
    }
    refuse_pending_draft(&name, &draft, &live)?;
    let stored = to_stored("flow", &amended)?;
    transaction
        .execute(
            "UPDATE flows SET draft = $3::text::jsonb, revision = revision + 1, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str(), &stored],
        )
        .await?;
    match publish_in(&transaction, by, tenant, id, revision + 1, directory).await? {
        PublishOutcome::Published { version, .. } => {
            let (action, subject) = amendment.recorded(&name);
            audit::record(&transaction, Some(tenant), by, action, &subject).await?;
            transaction.commit().await?;
            Ok(Amended::Published { version })
        }
        // Dropped unfinished, so the draft is as it was.
        PublishOutcome::Refused { validation } => Err(Error::Invalid(refusal_message(&validation))),
    }
}

/// The live flow, if any, of `tenant` that names `number` outright (under either spelling), or claims the
/// block `range` exactly. How a detach finds the flow to take it from, out of the claim tables a call is
/// matched against rather than out of the documents.
pub async fn holder_of(
    database: &Database,
    tenant: &TenantId,
    claim: &Held,
) -> Result<Option<FlowId>> {
    let connection = database.get().await?;
    let row = match claim {
        Held::Number(number) => {
            connection
                .query_opt(
                    concat!(
                        "SELECT flow_id::text FROM flow_numbers
                         WHERE tenant_id = $1::text::uuid AND ",
                        canonical_claim_sql!(),
                        " = $2 LIMIT 1"
                    ),
                    &[&tenant.as_str(), &canonical_number(number)],
                )
                .await?
        }
        Held::Range(range) => {
            let Ok((first, last)) = range.bounds() else {
                return Ok(None);
            };
            connection
                .query_opt(
                    "SELECT flow_id::text FROM flow_number_ranges
                     WHERE tenant_id = $1::text::uuid
                       AND span = int8range($2::bigint, $3::bigint + 1, '[)') LIMIT 1",
                    &[&tenant.as_str(), &first.value, &last.value],
                )
                .await?
        }
    };
    Ok(row.map(|row| FlowId::new(row.get::<_, String>(0))))
}

/// What [`holder_of`] looks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Held {
    Number(String),
    Range(NumberRange),
}

/// The flow of `tenant` with exactly this name, if there is one.
pub async fn id_by_name(
    client: &impl GenericClient,
    tenant: &TenantId,
    name: &str,
) -> Result<Option<FlowId>> {
    Ok(client
        .query_opt(
            "SELECT id::text FROM flows WHERE tenant_id = $1::text::uuid AND name = $2",
            &[&tenant.as_str(), &name],
        )
        .await?
        .map(|row| FlowId::new(row.get::<_, String>(0))))
}

/// The flow a claim leads to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClaimedBy {
    pub flow_id: FlowId,
    pub flow_name: String,
}

/// A number an organisation's live flow names outright.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NumberClaim {
    /// As the flow writes it.
    pub number: String,
    #[serde(flatten)]
    pub flow: ClaimedBy,
}

/// A block of consecutive numbers an organisation's live flow claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockClaim {
    pub from: String,
    pub to: String,
    #[serde(flatten)]
    pub flow: ClaimedBy,
}

/// Everything an organisation's live flows claim, and which flow each claim leads to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claimed {
    pub numbers: Vec<NumberClaim>,
    pub ranges: Vec<BlockClaim>,
    /// The flow that takes every other number of the organisation, if one does.
    pub catch_all: Option<ClaimedBy>,
}

/// Every number, block and catch-all `tenant`'s live flows claim, read from the claim tables a call is
/// matched against (`claim_numbers` writes them) rather than from the documents, so what is listed is what
/// a call would reach. In one snapshot, so the three lists cannot come from different moments.
pub async fn claimed(database: &Database, tenant: &TenantId) -> Result<Claimed> {
    let mut connection = database.get().await?;
    let transaction = connection
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let by = |row: &tokio_postgres::Row, at: usize| ClaimedBy {
        flow_id: FlowId::new(row.get::<_, String>(at)),
        flow_name: row.get(at + 1),
    };
    let numbers = transaction
        .query(
            concat!(
                "SELECT ",
                typed_claim_sql!(),
                ", flows.id::text, flows.name
                 FROM flow_numbers JOIN flows ON flows.id = flow_numbers.flow_id
                 WHERE flow_numbers.tenant_id = $1::text::uuid
                 ORDER BY flow_numbers.number"
            ),
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| NumberClaim {
            number: row.get(0),
            flow: by(row, 1),
        })
        .collect();
    let ranges = transaction
        .query(
            "SELECT lower(flow_number_ranges.span)::text, (upper(flow_number_ranges.span) - 1)::text,
                    flows.id::text, flows.name
             FROM flow_number_ranges JOIN flows ON flows.id = flow_number_ranges.flow_id
             WHERE flow_number_ranges.tenant_id = $1::text::uuid
             ORDER BY lower(flow_number_ranges.span)",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| BlockClaim {
            from: row.get(0),
            to: row.get(1),
            flow: by(row, 2),
        })
        .collect();
    let catch_all = transaction
        .query_opt(
            "SELECT flows.id::text, flows.name
             FROM flow_catch_all JOIN flows ON flows.id = flow_catch_all.flow_id
             WHERE flow_catch_all.tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .map(|row| by(&row, 0));
    transaction.commit().await?;
    Ok(Claimed {
        numbers,
        ranges,
        catch_all,
    })
}

/// Every published version, newest first.
pub async fn versions(
    database: &Database,
    tenant: &TenantId,
    id: &FlowId,
) -> Result<Vec<FlowVersion>> {
    check_id(id)?;
    let connection = database.get().await?;
    let live: Option<i32> = connection
        .query_opt(
            "SELECT live_version FROM flows WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("flow"))?
        .get(0);
    let rows = connection
        .query(
            "SELECT flow_versions.version, flow_versions.published_at, users.name, flow_versions.document::text
             FROM flow_versions LEFT JOIN users ON users.id = flow_versions.published_by
             WHERE flow_versions.flow_id = $1::text::uuid
             ORDER BY flow_versions.version DESC",
            &[&id.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let version: i32 = row.get(0);
            let document: Flow = parse_stored("flow version", row.get(3))?;
            // Read from the document rather than from the claim tables, because those hold what the LIVE
            // version claims: an older version's own claim is only in the document it was published from.
            // A block that cannot be read is reported as no block rather than failing the list, since this
            // is a read of history and the publish path is what refuses one.
            let claims = inbound_claims(&document).unwrap_or_default();
            Ok(FlowVersion {
                version,
                published_at: time::timestamp(row.get::<_, SystemTime>(1))?,
                published_by: row.get(2),
                numbers: inbound_numbers(&document),
                ranges: claims.ranges.iter().map(RangeClaim::from).collect(),
                catch_all: claims.catch_all,
                live: live == Some(version),
            })
        })
        .collect()
}

/// One published version's document.
pub async fn version(
    database: &Database,
    tenant: &TenantId,
    id: &FlowId,
    version: i32,
) -> Result<Flow> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT document::text FROM flow_versions
             WHERE tenant_id = $1::text::uuid AND flow_id = $2::text::uuid AND version = $3",
            &[&tenant.as_str(), &id.as_str(), &version],
        )
        .await?
        .ok_or(Error::NotFound("flow version"))?;
    parse_stored("flow version", row.get(0))
}

/// Make an earlier (or the latest) version live again, if it is still valid against `directory`.
pub async fn make_live(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &FlowId,
    version: i32,
    directory: &(dyn Directory + Sync),
) -> Result<std::result::Result<FlowRecord, Validation>> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT flow_versions.document::text FROM flow_versions
             JOIN flows ON flows.id = flow_versions.flow_id
             WHERE flows.tenant_id = $1::text::uuid AND flows.id = $2::text::uuid
               AND flow_versions.version = $3
             FOR UPDATE OF flows",
            &[&tenant.as_str(), &id.as_str(), &version],
        )
        .await?
        .ok_or(Error::NotFound("flow version"))?;
    let document: Flow = parse_stored("flow version", row.get(0))?;
    let validation = validate_as(
        &document,
        Some(&siphon_pbx_flow::ids::FlowId::from(id)),
        directory,
    );
    if !validation.is_publishable() {
        return Ok(Err(validation));
    }
    transaction
        .execute(
            "UPDATE flows SET live_version = $2 WHERE id = $1::text::uuid",
            &[&id.as_str(), &version],
        )
        .await?;
    claim_numbers(&transaction, tenant, id, &document).await?;
    let record = fetch(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "flow.made_live",
        &format!("{} version {version}", record.summary.name),
    )
    .await?;
    transaction.commit().await?;
    Ok(Ok(record))
}

/// Delete a flow and all its versions. Its numbers stop leading anywhere. Refused while another flow's draft
/// or live version hands calls to it.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &FlowId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Before the delete, and in its transaction: a flow another flow hands calls to would leave that
    // flow's callers at its `unavailable` port from the next call on, with nothing saying why.
    references::ensure_flow_not_handed_calls(&transaction, tenant, id).await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM flows WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("flow"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "flow.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

/// What a dialled number leads to: the live version of the flow that claims it.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveFlow {
    pub tenant: TenantId,
    pub flow_id: FlowId,
    pub version: i32,
    pub document: Flow,
}

/// The one spelling a claimed or dialled number is held and matched under: the digits, without a leading
/// `+`. Carriers deliver a DID without the `+` in the Request-URI (`15550123`) while an operator naturally
/// enters it with one (`+15550123`), and the two must reach the same flow, so a claim is stored, compared
/// for collisions and looked up in this form and never in the one that was typed. The flow's own document
/// keeps what its author typed; only the claim index is canonical.
///
/// Only a `+` followed by digits alone is stripped: a name, a feature code or a bare `+` is left as it is.
/// Anything with a leading `0` or too short to be a DID is canonicalised the same way, because routing
/// ignores the `+` for every number, and a rule that held for some numbers only would leave two flows
/// claiming one of the others.
pub fn canonical_number(number: &str) -> String {
    match number.strip_prefix('+') {
        Some(digits) if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) => {
            digits.to_owned()
        }
        _ => number.to_owned(),
    }
}

/// The flow version a call to `number` enters, if a published flow claims the number. A number leads
/// to one flow on the whole system, so the number alone also decides the tenant. The number matches a
/// flow claimed under either spelling (with or without the leading `+`); see [`canonical_number`].
/// The live version of one flow of this organisation, whatever numbers it claims. How an outbound
/// flow is found: it claims no number, so it is named rather than matched.
pub async fn live_by_id(
    database: &Database,
    tenant: &TenantId,
    id: &FlowId,
) -> Result<Option<LiveFlow>> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT flows.tenant_id::text, flows.id::text, flows.live_version,
                    flow_versions.document::text
             FROM flows
             JOIN flow_versions ON flow_versions.flow_id = flows.id
                               AND flow_versions.version = flows.live_version
             WHERE flows.id = $1::text::uuid AND flows.tenant_id = $2::text::uuid",
            &[&id.as_str(), &tenant.as_str()],
        )
        .await?;
    row.map(|row| {
        Ok(LiveFlow {
            tenant: TenantId::new(row.get::<_, String>(0)),
            flow_id: FlowId::new(row.get::<_, String>(1)),
            version: row.get(2),
            document: parse_stored("flow version", row.get(3))?,
        })
    })
    .transpose()
}

pub async fn live_for_number(database: &Database, number: &str) -> Result<Option<LiveFlow>> {
    let connection = database.get().await?;
    live_for_number_in(&*connection, number).await
}

/// [`live_for_number`] on a connection or transaction the caller already holds, for a caller that must not
/// take a second pooled connection while it holds the first.
pub async fn live_for_number_in(
    connection: &impl GenericClient,
    number: &str,
) -> Result<Option<LiveFlow>> {
    let canonical = canonical_number(number);
    // A number the block claims is read as a number so both its spellings land in the same block. A
    // dialled number that is not one of those — an extension, a name, anything with a leading zero —
    // reads as nothing, and the block half of the query then matches nothing rather than being skipped,
    // which keeps one query for both.
    let value = NumericNumber::parse(number).map(|number| number.value);
    let row = connection
        .query_opt(
            // The two claims a number can match are gathered and then ORDERED, so which one wins is
            // stated here rather than left to whichever row the planner reaches first: a number named
            // outright beats a block that holds it, which is what makes a direct line inside a
            // department's block work. A number is claimed once under its canonical spelling, so at most
            // one named number matches, and at most one block can — no two may overlap — so the
            // ordering needs nothing to separate them.
            concat!(
                "WITH claim AS (
                 SELECT flow_numbers.tenant_id, flow_numbers.flow_id, 0 AS tier
                 FROM flow_numbers
                 WHERE ",
                canonical_claim_sql!(),
                " = $1
                 UNION ALL
                 SELECT flow_number_ranges.tenant_id, flow_number_ranges.flow_id, 1 AS tier
                 FROM flow_number_ranges
                 WHERE flow_number_ranges.span @> $2::bigint
             )
             SELECT claim.tenant_id::text, flows.id::text, flows.live_version,
                    flow_versions.document::text
             FROM claim
             JOIN flows ON flows.id = claim.flow_id
             JOIN flow_versions ON flow_versions.flow_id = flows.id
                               AND flow_versions.version = flows.live_version
             ORDER BY claim.tier
             LIMIT 1"
            ),
            &[&canonical, &value],
        )
        .await?;
    live_flow(row)
}

/// The flow every other number of `tenant` enters, if one of its flows claims them: the least specific
/// claim there is, taken only once nothing else has claimed the dialled number.
///
/// Keyed on the organisation alone, because there is no number to key on. Which organisation that is has
/// to be settled before this is called, and only the trunk the call arrived over settles it — never the
/// Request-URI's host, which the sender writes.
pub async fn live_catch_all(database: &Database, tenant: &TenantId) -> Result<Option<LiveFlow>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT flow_catch_all.tenant_id::text, flows.id::text, flows.live_version,
                    flow_versions.document::text
             FROM flow_catch_all
             JOIN flows ON flows.id = flow_catch_all.flow_id
             JOIN flow_versions ON flow_versions.flow_id = flows.id
                               AND flow_versions.version = flows.live_version
             WHERE flow_catch_all.tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    live_flow(row)
}

/// A resolved claim's row as the flow version a call enters.
fn live_flow(row: Option<tokio_postgres::Row>) -> Result<Option<LiveFlow>> {
    row.map(|row| {
        Ok(LiveFlow {
            tenant: TenantId::new(row.get::<_, String>(0)),
            flow_id: FlowId::new(row.get::<_, String>(1)),
            version: row.get(2),
            document: parse_stored("flow version", row.get(3))?,
        })
    })
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::directory::StaticDirectory;
    use siphon_pbx_flow::model::Inbound;
    use siphon_pbx_flow::validate::{IssueCode, validate};

    #[test]
    fn a_new_flow_starts_cabled_and_says_it_is_reached_only_from_other_flows_until_it_has_a_number()
    {
        let flow = starter("Main line", FlowDirection::Inbound);
        let validation = validate(&flow, &StaticDirectory::new());
        assert_eq!(validation.with_code(IssueCode::NoNumbers).count(), 1);
        assert!(
            validation.is_publishable(),
            "a flow that claims no number is the kind another flow hands calls to"
        );
        assert_eq!(validation.issues.len(), 1, "{:?}", validation.issues);
    }

    #[test]
    fn a_new_outbound_flow_needs_no_number_and_is_ready_to_publish() {
        let flow = starter("Outbound", FlowDirection::Outbound);
        assert_eq!(flow.direction(), Some(FlowDirection::Outbound));
        assert!(inbound_numbers(&flow).is_empty(), "it claims no numbers");
        let validation = validate(&flow, &StaticDirectory::new());
        assert!(validation.is_publishable(), "{:?}", validation.issues);
    }

    #[test]
    fn inbound_numbers_are_listed_once_each_in_order() {
        let mut flow = starter("Main line", FlowDirection::Inbound);
        flow.nodes[0].block = Block::Inbound(Inbound {
            numbers: vec![
                "+15550101".to_owned(),
                "+15550100".to_owned(),
                "+15550101".to_owned(),
            ],
            ..Inbound::default()
        });
        assert_eq!(inbound_numbers(&flow), vec!["+15550100", "+15550101"]);
    }

    #[test]
    fn oversized_flows_are_refused() {
        let mut flow = starter("Big", FlowDirection::Inbound);
        let node = flow.nodes[1].clone();
        flow.nodes = vec![node; MAX_NODES + 1];
        assert!(cleaned(&flow).is_err());
    }

    fn block(from: &str, to: &str) -> NumberRange {
        NumberRange {
            from: from.to_owned(),
            to: to.to_owned(),
        }
    }

    fn voice_flow(bot: Option<&str>) -> Flow {
        let mut flow = starter("Main line", FlowDirection::Inbound);
        flow.nodes.push(Node {
            id: NodeId::from("bot"),
            position: Position { x: 1.0, y: 2.0 },
            label: Some("kept".to_owned()),
            block: Block::VoiceBot(siphon_pbx_flow::model::VoiceBot {
                bot: bot.map(VoiceBotId::from),
                pool: None,
                instructions: "hand edited".to_owned(),
                max_secs: 90,
                destinations: Some(Vec::new()),
            }),
        });
        flow
    }

    fn named_bots(flow: &Flow) -> Vec<Option<String>> {
        flow.nodes
            .iter()
            .filter_map(|node| match &node.block {
                Block::VoiceBot(block) => {
                    Some(block.bot.as_ref().map(|bot| bot.as_str().to_owned()))
                }
                Block::PrepareVoiceBot(block) => {
                    Some(block.bot.as_ref().map(|bot| bot.as_str().to_owned()))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn setting_the_voice_bot_leaves_a_block_that_names_a_pool_to_its_pool() {
        use siphon_pbx_flow::distribution::Rule;
        use siphon_pbx_flow::model::{BotPool, PoolMember};
        let mut flow = voice_flow(None);
        let pool = BotPool {
            rule: Rule::Load,
            members: vec![
                PoolMember {
                    bot: VoiceBotId::from("alpha"),
                    weight: 1,
                    max_concurrent: None,
                },
                PoolMember {
                    bot: VoiceBotId::from("beta"),
                    weight: 1,
                    max_concurrent: None,
                },
            ],
        };
        for node in &mut flow.nodes {
            if let Block::VoiceBot(block) = &mut node.block {
                block.pool = Some(pool.clone());
            }
        }
        let operator = VoiceBotId::from("operator");
        assert!(!set_voice_bot(&mut flow, Some(&operator)).expect("a voice block"));
        assert_eq!(named_bots(&flow), vec![None]);
        // The control: the same flow without a pool takes the bot.
        let mut single = voice_flow(None);
        assert!(set_voice_bot(&mut single, Some(&operator)).expect("a voice block"));
        assert_eq!(named_bots(&single), vec![Some("operator".to_owned())]);
    }

    #[test]
    fn setting_the_voice_bot_changes_only_the_bot_of_the_voice_block() {
        let mut flow = voice_flow(None);
        let before = flow.clone();
        let operator = VoiceBotId::from("operator");
        assert!(set_voice_bot(&mut flow, Some(&operator)).expect("a voice block"));
        assert_eq!(named_bots(&flow), vec![Some("operator".to_owned())]);
        // Everything but that one field is as it was.
        let mut restored = flow.clone();
        for node in &mut restored.nodes {
            if let Block::VoiceBot(block) = &mut node.block {
                block.bot = None;
            }
        }
        assert_eq!(restored, before);
        // The same again says it changed nothing, and clearing it goes back.
        assert!(!set_voice_bot(&mut flow, Some(&operator)).expect("a voice block"));
        assert!(set_voice_bot(&mut flow, None).expect("a voice block"));
        assert_eq!(flow, before);
        assert!(!set_voice_bot(&mut flow, None).expect("a voice block"));
    }

    #[test]
    fn setting_the_voice_bot_also_moves_a_prepare_block_so_the_two_name_one_bot() {
        let mut flow = voice_flow(None);
        flow.nodes.push(Node {
            id: NodeId::from("prepare"),
            position: Position { x: 0.0, y: 0.0 },
            label: None,
            block: Block::PrepareVoiceBot(siphon_pbx_flow::model::PrepareVoiceBot {
                bot: None,
                pool: None,
                max_wait_secs: 7,
            }),
        });
        let operator = VoiceBotId::from("operator");
        assert!(set_voice_bot(&mut flow, Some(&operator)).expect("a voice block"));
        assert_eq!(
            named_bots(&flow),
            vec![Some("operator".to_owned()), Some("operator".to_owned())]
        );
    }

    #[test]
    fn a_flow_with_no_voice_block_cannot_have_its_bot_set() {
        let mut flow = starter("Main line", FlowDirection::Inbound);
        let before = flow.clone();
        let operator = VoiceBotId::from("operator");
        assert!(matches!(
            set_voice_bot(&mut flow, Some(&operator)),
            Err(Error::NoVoiceBlock)
        ));
        assert_eq!(flow, before);
        // The control: with a voice block the same call succeeds.
        let mut with = voice_flow(None);
        assert!(set_voice_bot(&mut with, Some(&operator)).is_ok());
    }

    #[test]
    fn an_amendment_adds_a_number_once_and_takes_it_away_under_either_spelling() {
        let mut flow = starter("Main line", FlowDirection::Inbound);
        let inbound = inbound_block(&mut flow).expect("one inbound block");
        assert!(apply(
            inbound,
            &Amendment::AddNumber("+15550123".to_owned())
        ));
        // The same number again, and without its +, adds nothing; a different one does.
        assert!(!apply(
            inbound,
            &Amendment::AddNumber("+15550123".to_owned())
        ));
        assert!(!apply(
            inbound,
            &Amendment::AddNumber("15550123".to_owned())
        ));
        assert!(apply(
            inbound,
            &Amendment::AddNumber("+15550124".to_owned())
        ));
        assert_eq!(inbound.numbers, vec!["+15550123", "+15550124"]);
        // A short number is its own: another short number is not it.
        assert!(apply(inbound, &Amendment::AddNumber("201".to_owned())));
        assert!(!apply(inbound, &Amendment::RemoveNumber("202".to_owned())));
        // Taking away by the other spelling takes it; taking away what is not there changes nothing.
        assert!(apply(
            inbound,
            &Amendment::RemoveNumber("15550123".to_owned())
        ));
        assert!(!apply(
            inbound,
            &Amendment::RemoveNumber("+15550123".to_owned())
        ));
        assert_eq!(inbound.numbers, vec!["+15550124", "201"]);
    }

    #[test]
    fn an_amendment_claims_a_block_once_however_its_ends_are_written() {
        let mut flow = starter("Main line", FlowDirection::Inbound);
        let inbound = inbound_block(&mut flow).expect("one inbound block");
        assert!(apply(
            inbound,
            &Amendment::AddRange(block("+15550300", "+15550309"))
        ));
        assert!(!apply(
            inbound,
            &Amendment::AddRange(block("15550300", "15550309"))
        ));
        // A block that is only part of it is another block, which the validator then refuses as an
        // overlap: the amendment does not decide that.
        assert!(apply(
            inbound,
            &Amendment::AddRange(block("15550305", "15550315"))
        ));
        assert!(apply(
            inbound,
            &Amendment::RemoveRange(block("15550305", "+15550315"))
        ));
        assert!(!apply(
            inbound,
            &Amendment::RemoveRange(block("15550305", "15550315"))
        ));
        assert_eq!(inbound.ranges, vec![block("+15550300", "+15550309")]);
        // The control that a block with unreadable ends is kept as written, for the validator to refuse.
        assert!(apply(inbound, &Amendment::AddRange(block("abc", "def"))));
        assert!(!apply(inbound, &Amendment::AddRange(block("abc", "def"))));
    }

    #[test]
    fn only_a_flow_with_exactly_one_inbound_block_has_one_to_amend() {
        let mut inbound = starter("Main line", FlowDirection::Inbound);
        assert!(inbound_block(&mut inbound).is_ok());
        // Outbound: it claims no number, and says so.
        let mut outbound = starter("Going out", FlowDirection::Outbound);
        let refused = inbound_block(&mut outbound).expect_err("outbound");
        assert!(refused.to_string().contains("outbound"), "{refused}");
        // Two inbound blocks: which one takes the number is not for a request to say.
        let mut two = starter("Two", FlowDirection::Inbound);
        let mut second = two.nodes[0].clone();
        second.id = NodeId::from("second");
        two.nodes.push(second);
        let refused = inbound_block(&mut two).expect_err("two");
        assert!(matches!(refused, Error::Invalid(_)));
        assert!(refused.to_string().contains("more than one"), "{refused}");
        // None at all, and not outbound either.
        let mut none = starter("None", FlowDirection::Inbound);
        none.nodes.remove(0);
        let refused = inbound_block(&mut none).expect_err("none");
        assert!(
            refused.to_string().contains("no inbound block"),
            "{refused}"
        );
    }

    #[test]
    fn a_number_has_one_spelling_with_or_without_its_plus() {
        // A carrier delivers a DID without the +, an operator enters it with one: one canonical form.
        assert_eq!(canonical_number("15550123"), "15550123");
        assert_eq!(canonical_number("+15550123"), "15550123");
        // The same for a number the list cannot hold: a leading zero, a short number.
        assert_eq!(canonical_number("+0201234"), "0201234");
        assert_eq!(canonical_number("+98765"), "98765");
        // A non-numeric target is left alone, and so is a bare plus.
        assert_eq!(canonical_number("sales"), "sales");
        assert_eq!(canonical_number("+"), "+");
        assert_eq!(canonical_number("+12+3"), "+12+3");
        assert!(same_number("+15550123", "15550123"));
        assert!(!same_number("15550123", "15550124"));
    }
}
