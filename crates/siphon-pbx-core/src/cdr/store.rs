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

/// Where a read carries on from: the position of the last record the previous read returned. Opaque to a
/// client, which passes back what it was given.
///
/// A position in the order `(xid, seq)`, which no later commit can land behind: see [`page`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    xid: u64,
    seq: i64,
}

impl Cursor {
    /// The writing transaction's id as text, for a query that compares it as `xid8`.
    pub(crate) fn xid_text(&self) -> String {
        self.xid.to_string()
    }

    /// The identity value within the transaction's order.
    pub(crate) fn seq(&self) -> i64 {
        self.seq
    }

    /// The cursor as a client is given it: base64url of `<xid>.<seq>`.
    pub fn encode(&self) -> String {
        crate::base64url::encode(format!("{}.{}", self.xid, self.seq).as_bytes())
    }

    /// The cursor `text` names, or why it is not one.
    pub fn decode(text: &str) -> Result<Self> {
        let invalid = || Error::Invalid("that is not a cursor this list gave out".to_owned());
        let bytes = crate::base64url::decode(text).ok_or_else(invalid)?;
        let text = String::from_utf8(bytes).map_err(|_| invalid())?;
        let (xid, seq) = text.split_once('.').ok_or_else(invalid)?;
        Ok(Self {
            xid: xid.parse().map_err(|_| invalid())?,
            seq: seq.parse().map_err(|_| invalid())?,
        })
    }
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

/// The records after `cursor` (from the start for `None`), at most `limit`, in `(xid, seq)` order.
///
/// **A cursor that cannot skip a record.** `seq` is an identity: values are taken in insertion order and
/// become visible in commit order, so a transaction that took a lower one can commit after a reader has
/// already read past it. Ordering by `(xid, seq)` and returning only rows whose `xid` is below
/// `pg_snapshot_xmin(pg_current_snapshot())` (the oldest transaction still running) closes that: a row a
/// still-running transaction will commit has an `xid` at or above the horizon, so it is never behind a cursor
/// handed out. The cost is that a record shows up when the writers before it have finished, which is
/// moments.
pub async fn page(
    database: &Database,
    scope: Scope<'_>,
    cursor: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    let limit = limit.clamp(1, MAX_PAGE);
    let after_xid = cursor.map(|cursor| cursor.xid.to_string());
    let after_seq = cursor.map(|cursor| cursor.seq);
    let tenant = match scope {
        Scope::Tenant(tenant) => Some(tenant.as_str().to_owned()),
        Scope::All => None,
    };
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT xid::text, seq, tenant_id::text, record::text
             FROM cdrs
             WHERE ($1::text IS NULL OR tenant_id = $1::text::uuid)
               AND ($2::text IS NULL OR (xid, seq) > ($2::text::xid8, $3::bigint))
               AND xid < pg_snapshot_xmin(pg_current_snapshot())
             ORDER BY xid, seq
             LIMIT $4",
            &[&tenant, &after_xid, &after_seq, &(limit + 1)],
        )
        .await?;
    let more = i64::try_from(rows.len()).is_ok_and(|rows| rows > limit);
    let mut records = Vec::new();
    for row in rows
        .iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
    {
        let xid: String = row.get(0);
        let record: String = row.get(3);
        records.push(Stored {
            cursor: Cursor {
                xid: xid.parse().map_err(|_| Error::Corrupt {
                    what: "cdr",
                    reason: format!("transaction id {xid} is not a number"),
                })?,
                seq: row.get(1),
            },
            tenant: TenantId::new(row.get::<_, String>(2)),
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
        let cursor = Cursor {
            xid: 18_446_744_073_709_551_000,
            seq: 42,
        };
        assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
    }

    #[test]
    fn a_cursor_is_base64url_of_the_transaction_and_the_sequence() {
        // "7.3" is the three bytes 0x37 0x2e 0x33: independent of our own encoder.
        assert_eq!(Cursor { xid: 7, seq: 3 }.encode(), "Ny4z");
    }

    #[test]
    fn what_is_not_a_cursor_is_refused() {
        for text in ["", "!!!", "Ny4", "bm9kb3Q", "LTEuMw", "MS5h"] {
            assert!(Cursor::decode(text).is_err(), "{text:?} was accepted");
        }
    }
}
