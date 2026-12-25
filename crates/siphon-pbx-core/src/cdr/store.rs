//! Where the records are kept: the queue a call is put on when it is written, and the ordered read of the
//! frozen records.

use std::time::Duration;

use tokio_postgres::GenericClient;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, time};

/// How long after a call ended its record is made.
///
/// The call's record is written when the call ends, and a few things still land on it afterwards: the legs
/// another node placed for a signed hop are appended by that node ([`crate::calls::append_hop_legs`]), and
/// the call a voice bot places on the caller's behalf is written under the root's id and finishes on its own
/// clock. A record frozen at the instant of the end would miss both, and it is never changed afterwards.
pub const SETTLE: Duration = Duration::from_secs(15);

/// Queue the call `call_id` of `tenant` to have its record made [`SETTLE`] after `ended_at`, in the
/// transaction that writes the call. Queueing twice is the same as once.
pub(crate) async fn enqueue(
    client: &impl GenericClient,
    call_id: &str,
    tenant: &TenantId,
    ended_at: jiff::Timestamp,
) -> Result<()> {
    let due_at = time::system_time(ended_at + SETTLE);
    client
        .execute(
            "INSERT INTO cdr_outbox (call_id, tenant_id, due_at)
             VALUES ($1::text::uuid, $2::text::uuid, $3)
             ON CONFLICT (call_id) DO NOTHING",
            &[&call_id, &tenant.as_str(), &due_at],
        )
        .await?;
    Ok(())
}

/// Whose records a read covers.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    /// One organisation's.
    Tenant(&'a TenantId),
    /// Every organisation's: the operator's.
    All,
}

/// Where a read carries on from: the `seq` of the last record the previous read returned. Opaque to a client,
/// which passes back what it was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor {
    seq: i64,
}

impl Cursor {
    /// The position after which a read carries on.
    pub(crate) fn seq(&self) -> i64 {
        self.seq
    }

    /// The cursor that stands just after the row numbered `seq`. For another log numbered the same way, which
    /// shares this encoding rather than a second copy of it ([`crate::call_events`]).
    pub(crate) fn after(seq: i64) -> Self {
        Self { seq }
    }

    /// The cursor as a client is given it: base64url of the sequence number's decimal text.
    pub fn encode(&self) -> String {
        crate::base64url::encode(self.seq.to_string().as_bytes())
    }

    /// The cursor `text` names, or why it is not one.
    pub fn decode(text: &str) -> Result<Self> {
        let invalid = || Error::Invalid("that is not a cursor this list gave out".to_owned());
        let bytes = crate::base64url::decode(text).ok_or_else(invalid)?;
        let text = String::from_utf8(bytes).map_err(|_| invalid())?;
        let seq: i64 = text.parse().map_err(|_| invalid())?;
        if seq < 0 || seq.to_string() != text {
            return Err(invalid());
        }
        Ok(Self { seq })
    }
}

/// The key of the advisory lock every insert into `cdrs` takes ([`insert`]). One constant for the table, so
/// the inserts of every node are serialised: the ASCII of `cdrs`, shifted into a key nothing else uses.
pub const INSERT_LOCK_KEY: i64 = 0x0000_6364_7273_0001;

/// Store a record, the only way a row is ever added to `cdrs`. Answers its `seq`, or `None` when the call
/// already has one (the freeze is idempotent).
///
/// **The invariant a pull depends on: `seq` order is commit order.** An identity hands out values in the
/// order they are asked for, but rows become visible in the order their transactions commit, so two
/// concurrent inserts could make `seq` N+1 visible while N is still open, and a reader whose cursor passed N+1
/// would never see N. This takes a transaction-scoped advisory lock ([`INSERT_LOCK_KEY`]) before the insert,
/// which the transaction holds until it commits or rolls back: a second insert waits for the first to be
/// finished, so it takes its `seq` only afterwards. The caller must therefore commit **right after** this
/// (nothing slow between the insert and the commit), or every other freeze waits behind it. A transaction
/// that rolls back after taking a `seq` leaves a gap, which a reader never minds: a gap is not a missing row.
pub async fn insert(
    client: &impl GenericClient,
    call_id: &str,
    tenant: &TenantId,
    started_at: jiff::Timestamp,
    ended_at: jiff::Timestamp,
    record: &str,
) -> Result<Option<i64>> {
    client
        .execute("SELECT pg_advisory_xact_lock($1)", &[&INSERT_LOCK_KEY])
        .await?;
    let row = client
        .query_opt(
            "INSERT INTO cdrs (call_id, tenant_id, started_at, ended_at, record)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5::text::jsonb)
             ON CONFLICT (call_id) DO NOTHING
             RETURNING seq",
            &[
                &call_id,
                &tenant.as_str(),
                &time::system_time(started_at),
                &time::system_time(ended_at),
                &record,
            ],
        )
        .await?;
    Ok(row.map(|row| row.get(0)))
}

/// One frozen record, as it is read back.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
    /// The position after this record.
    pub cursor: Cursor,
    pub tenant: TenantId,
    /// The record as it was frozen: [`super::Cdr`]'s JSON, read back as JSON so a record keeps its shape
    /// when the type moves on.
    pub record: serde_json::Value,
}

/// A page of records, in order.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub records: Vec<Stored>,
    /// Whether the read stopped at its limit with more behind it. False means it caught up, which is not
    /// the end for good: a later call carries on from the last cursor.
    pub more: bool,
}

/// The longest page a read may ask for.
pub const MAX_PAGE: i64 = 1000;

/// The records after `cursor` (from the start for `None`), at most `limit`, in `seq` order.
///
/// **Nothing is skipped, because rows are only added by [`insert`]**, which serialises the inserts so that
/// `seq` order is commit order: once a record is visible, every record with a lower `seq` is too. A cursor
/// is therefore just the last `seq` read, and a read needs no knowledge of what else is running on the
/// database server.
pub async fn page(
    database: &Database,
    scope: Scope<'_>,
    cursor: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    page_in(database, scope, Order::Oldest, cursor, limit).await
}

/// Which way a read walks the records.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    /// Oldest first, in the order the records became visible: what a poller carries on from.
    #[default]
    Oldest,
    /// Newest first, for a list a person reads: the records **before** `cursor`, from the newest visible
    /// when there is none. `more` false then means the first record is behind it.
    Newest,
}

impl Order {
    /// `oldest` or `newest`, as the pull routes spell it.
    pub fn parse(text: &str) -> Result<Self> {
        match text {
            "oldest" => Ok(Self::Oldest),
            "newest" => Ok(Self::Newest),
            other => Err(Error::Invalid(format!(
                "{other:?} is not an order: use oldest or newest"
            ))),
        }
    }
}

/// [`page`] in either direction. Newest first reads the records strictly before `cursor` (`seq < cursor`,
/// highest first), which skips nothing either for the same reason: `seq` order is commit order.
pub async fn page_in(
    database: &Database,
    scope: Scope<'_>,
    order: Order,
    cursor: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    let limit = limit.clamp(1, MAX_PAGE);
    let (comparison, direction) = match order {
        Order::Oldest => (">", "ASC"),
        Order::Newest => ("<", "DESC"),
    };
    let query = format!(
        "SELECT seq, tenant_id::text, record::text
         FROM cdrs
         WHERE ($1::text IS NULL OR tenant_id = $1::text::uuid)
           AND ($2::bigint IS NULL OR seq {comparison} $2)
         ORDER BY seq {direction}
         LIMIT $3"
    );
    let after = cursor.map(Cursor::seq);
    let tenant = match scope {
        Scope::Tenant(tenant) => Some(tenant.as_str().to_owned()),
        Scope::All => None,
    };
    let connection = database.get().await?;
    let rows = connection
        .query(&query, &[&tenant, &after, &(limit + 1)])
        .await?;
    let more = i64::try_from(rows.len()).is_ok_and(|rows| rows > limit);
    let mut records = Vec::new();
    for row in rows
        .iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
    {
        let record: String = row.get(2);
        records.push(Stored {
            cursor: Cursor { seq: row.get(0) },
            tenant: TenantId::new(row.get::<_, String>(1)),
            record: crate::error::parse_stored("cdr", &record)?,
        });
    }
    Ok(Page { records, more })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_reads_back_as_the_one_that_wrote_it() {
        let cursor = Cursor { seq: 42 };
        assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
    }

    #[test]
    fn a_cursor_is_base64url_of_the_sequence() {
        // "73" is the two bytes 0x37 0x33: independent of our own encoder.
        assert_eq!(Cursor { seq: 73 }.encode(), "NzM");
    }

    #[test]
    fn what_is_not_a_cursor_is_refused() {
        for text in ["", "!!!", "bm9kb3Q", "LTE", "MDc", "NzMu"] {
            assert!(Cursor::decode(text).is_err(), "{text:?} was accepted");
        }
    }
}
