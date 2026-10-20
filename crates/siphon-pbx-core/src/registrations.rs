//! Live SIP registration state: which extensions' phones are registered right now, and whether each
//! registering trunk's outbound registration to its carrier is up.
//!
//! siphon-sip's registrar is the authority. Its REGISTER script pushes every change here over the
//! http extension (`deploy/siphon-sip/pbx_register.py` → the ingest routes in `siphon-pbx-api`),
//! because the control plane does not surface registrations to a control app yet (upstream P5). What
//! is stored is live, not configuration: an extension counts as registered only while one of its
//! bindings has not lapsed (`expires_at > now()`), and the tables drain as bindings expire or
//! deregister. Reads filter on expiry and [`prune`] removes what has lapsed.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::ExtensionId;

use crate::db::Database;
use crate::error::Result;
use crate::hostnames::Hostname;
use crate::{TenantId, TrunkId, time};

/// One contact binding a phone offered in its REGISTER, as siphon-sip's registrar holds it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// The Contact URI the phone bound.
    pub contact: String,
    /// Where the REGISTER really came from, as the registrar recorded it (a SIP URI), if known.
    #[serde(default)]
    pub source: Option<String>,
    /// Seconds until the binding lapses unless the phone refreshes it.
    pub expires_secs: i64,
}

/// An extension whose phone is registered, with its live bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtensionRegistration {
    pub number: ExtensionId,
    pub contacts: Vec<RegisteredContact>,
    /// The most recent time any of its bindings was seen.
    pub last_seen: jiff::Timestamp,
}

/// One live binding of a registered extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredContact {
    pub contact: String,
    pub source: Option<String>,
    pub expires_at: jiff::Timestamp,
}

/// The state siphon-sip last reported for a trunk's outbound registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TrunkState {
    Registered,
    Failed,
    Deregistered,
}

impl TrunkState {
    /// The state an outbound-registration event of this type leaves the trunk in. siphon-sip reports
    /// `registered`, `refreshed`, `failed` and `deregistered`; a refresh keeps it registered.
    pub fn from_event(event: &str) -> Option<Self> {
        match event {
            "registered" | "refreshed" => Some(Self::Registered),
            "failed" => Some(Self::Failed),
            "deregistered" => Some(Self::Deregistered),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Registered => "registered",
            Self::Failed => "failed",
            Self::Deregistered => "deregistered",
        }
    }
}

/// A trunk's outbound registration state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrunkRegistration {
    pub trunk_id: TrunkId,
    pub state: TrunkState,
    /// When the registration lapses unless refreshed, while it is registered.
    pub expires_at: Option<jiff::Timestamp>,
    pub failure_count: i32,
    /// The last failure's SIP status, when the state is failed.
    pub status_code: Option<i32>,
    pub updated_at: jiff::Timestamp,
}

/// Split an address-of-record like `sip:201@pbx.example.com` into its user part and the SIP domain
/// (the realm), normalising the domain the way [`Hostname`] keeps it. The scheme is optional; a port
/// or parameters on the host are dropped. `None` when there is no user or the host is not a hostname.
pub fn parse_aor(aor: &str) -> Option<(String, Hostname)> {
    let without_scheme = aor
        .strip_prefix("sips:")
        .or_else(|| aor.strip_prefix("sip:"))
        .unwrap_or(aor);
    let (user, rest) = without_scheme.rsplit_once('@')?;
    if user.is_empty() {
        return None;
    }
    // Drop a port, transport parameter or anything else after the host.
    let host = rest
        .split([':', ';'])
        .next()
        .filter(|host| !host.is_empty())?;
    let domain = Hostname::parse(host).ok()?;
    Some((user.to_owned(), domain))
}

/// Where a registration push stands in siphon-sip's order of events: a larger one was sent later.
///
/// siphon-sip's script pushes each change as a separate HTTP request, so two can arrive out of order,
/// and before 1.15.1 nothing siphon-sip handed the script said which came first. 1.15.1 hands it a
/// `sequence`, but that restarts with every siphon-sip process, so it cannot order a push across a
/// restart. So the script draws the order itself: the larger of the wall clock in nanoseconds and one past the last order it handed out.
/// That is monotonic within one siphon-sip process whatever the clock does, and it orders across a
/// restart without knowing one happened: a new process starts from the clock, which is past anything
/// the previous one handed out, since it handed out at most one per event and events are microseconds
/// apart at the least. So a push the old process sent, landing after the new one's, is refused as the
/// stale push it is. A random process identity could not do that: it says two processes differ, not
/// which is newer.
///
/// The one case it gets wrong is a clock stepped back across a restart by more than the restart took.
/// Then the new process's pushes read as older than the old one's last, and are refused until the clock
/// passes that point again: staleness bounded by the size of the step, never permanent.
pub type Sequence = i64;

/// What became of a push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// It was stored.
    Applied,
    /// A push sent later has already been stored, so this one was left out rather than overwriting it.
    Stale,
}

/// Replace the whole set of bindings an extension has, so the stored state matches what the registrar
/// now holds. An event with no bindings (a deregister or an expiry) leaves the extension with none, so
/// it reads as offline. Each binding's expiry is set on the database clock, the same clock reads
/// compare against.
///
/// With a `sequence`, the push is stored only when it is newer than every push already applied for this
/// extension, and that is decided and acted on in one transaction holding the extension's order row, so
/// two pushes posted at once cannot both read the old order and both write. The order outlives the
/// bindings, so a stale "registered" is refused after a deregister too. Without one (a script from
/// before the order existed) the push is stored as it arrives, as it always was, and the order is left
/// untouched.
pub async fn record_extension(
    database: &Database,
    tenant: &TenantId,
    number: &str,
    aor: &str,
    bindings: &[Binding],
    sequence: Option<Sequence>,
) -> Result<Recorded> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    if let Some(sequence) = sequence {
        // `ON CONFLICT ... DO UPDATE ... WHERE` locks the existing row and evaluates the condition against
        // its newest committed version, so a concurrent push waits here for the other to commit and is
        // then compared against what that one wrote. A first push for an extension that races another
        // waits on the primary key the same way. No row back means a newer push is already stored.
        let advanced = transaction
            .query_opt(
                "INSERT INTO extension_registration_order (tenant_id, number, sequence, updated_at)
                 VALUES ($1::text::uuid, $2, $3, now())
                 ON CONFLICT (tenant_id, number) DO UPDATE
                    SET sequence = EXCLUDED.sequence, updated_at = now()
                    WHERE extension_registration_order.sequence < EXCLUDED.sequence
                 RETURNING 1",
                &[&tenant.as_str(), &number, &sequence],
            )
            .await?;
        if advanced.is_none() {
            transaction.rollback().await?;
            return Ok(Recorded::Stale);
        }
    }
    transaction
        .execute(
            "DELETE FROM extension_registrations WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number],
        )
        .await?;
    for binding in bindings {
        transaction
            .execute(
                "INSERT INTO extension_registrations
                    (tenant_id, number, contact, source, expires_at, aor)
                 VALUES ($1::text::uuid, $2, $3, $4, now() + ($5::bigint * interval '1 second'), $6)",
                &[
                    &tenant.as_str(),
                    &number,
                    &binding.contact,
                    &binding.source,
                    &binding.expires_secs,
                    &aor,
                ],
            )
            .await?;
    }
    transaction.commit().await?;
    Ok(Recorded::Applied)
}

/// The address-of-record to dial to reach `number`'s phone: the exact AoR the registrar keyed a live
/// binding under, so a call reaches a phone that registered over TLS (whose AoR carries the transport
/// port). `None` when the extension has no live binding, so the caller falls back to the built
/// `sip:<number>@<sip domain>` — which a dial then reports as unreachable, the right outcome for an
/// extension whose phone is not registered.
pub async fn dial_aor(
    database: &Database,
    tenant: &TenantId,
    number: &str,
) -> Result<Option<String>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT aor FROM extension_registrations
             WHERE tenant_id = $1::text::uuid AND number = $2 AND aor IS NOT NULL
                   AND expires_at > now()
             ORDER BY updated_at DESC
             LIMIT 1",
            &[&tenant.as_str(), &number],
        )
        .await?;
    Ok(row.map(|row| row.get::<_, String>(0)))
}

/// Which extension holds the connection a request arrived on, from the source the registrar recorded
/// for its binding (`sip:<ip>:<port>;transport=<proto>`).
///
/// This is how an outbound call is tied to the phone that placed it. Over TCP and TLS the source port
/// identifies the connection, so a match means the request came in on the one that registered; over
/// UDP it does not, and the caller is asked for separately rather than trusted here. A binding that
/// has lapsed matches nothing, so a phone that stopped registering stops being able to call out.
pub async fn extension_by_source(
    database: &Database,
    source: &str,
) -> Result<Option<(TenantId, ExtensionId)>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenant_id::text, number FROM extension_registrations
             WHERE source = $1 AND expires_at > now()
             ORDER BY updated_at DESC
             LIMIT 1",
            &[&source],
        )
        .await?;
    Ok(row.map(|row| {
        (
            TenantId::new(row.get::<_, String>(0)),
            ExtensionId::from(row.get::<_, String>(1)),
        )
    }))
}

/// Every extension of an organisation whose phone is registered right now, its live bindings gathered
/// under it, by number.
pub async fn list_extensions(
    database: &Database,
    tenant: &TenantId,
) -> Result<Vec<ExtensionRegistration>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT number, contact, source, expires_at, updated_at
             FROM extension_registrations
             WHERE tenant_id = $1::text::uuid AND expires_at > now()
             ORDER BY length(number), number, contact",
            &[&tenant.as_str()],
        )
        .await?;
    let mut registrations: Vec<ExtensionRegistration> = Vec::new();
    for row in &rows {
        let number = ExtensionId::from(row.get::<_, String>(0));
        let contact = RegisteredContact {
            contact: row.get(1),
            source: row.get(2),
            expires_at: time::timestamp(row.get::<_, std::time::SystemTime>(3))?,
        };
        let last_seen = time::timestamp(row.get::<_, std::time::SystemTime>(4))?;
        match registrations.last_mut() {
            Some(existing) if existing.number == number => {
                existing.contacts.push(contact);
                existing.last_seen = existing.last_seen.max(last_seen);
            }
            _ => registrations.push(ExtensionRegistration {
                number,
                contacts: vec![contact],
                last_seen,
            }),
        }
    }
    Ok(registrations)
}

/// The organisation and trunk a carrier registration belongs to, matched by the username and host of
/// its address-of-record against the registering trunks. `None` when no registering trunk matches.
pub async fn trunk_for(
    database: &Database,
    username: &str,
    host: &Hostname,
) -> Result<Option<(TenantId, TrunkId)>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT tenant_id::text, id::text FROM trunks
             WHERE registers = true AND username = $1 AND host = $2",
            &[&username, &host.as_str()],
        )
        .await?;
    if rows.len() > 1 {
        tracing::warn!(
            username,
            host = %host.as_str(),
            "more than one registering trunk matches a registration; taking the first"
        );
    }
    Ok(rows.first().map(|row| {
        (
            TenantId::new(row.get::<_, String>(0)),
            TrunkId::new(row.get::<_, String>(1)),
        )
    }))
}

/// Record the state siphon-sip reported for a trunk's outbound registration. `expires_secs` is set
/// only while it is registered; `status_code` only when it failed.
///
/// With a `sequence`, the state is stored only when it is newer than the one already held, decided in
/// the one upsert that writes it (the conflicting row is locked and compared against its newest
/// committed version), so two pushes at once cannot both win. Without one (an older script) it is
/// stored as it arrives and the stored order is kept, as [`record_extension`] does.
#[allow(clippy::too_many_arguments)]
pub async fn record_trunk(
    database: &Database,
    tenant: &TenantId,
    trunk_id: &TrunkId,
    state: TrunkState,
    expires_secs: Option<i64>,
    failure_count: i32,
    status_code: Option<i32>,
    sequence: Option<Sequence>,
) -> Result<Recorded> {
    let connection = database.get().await?;
    let written = connection
        .execute(
            "INSERT INTO trunk_registrations
                (tenant_id, trunk_id, state, expires_at, failure_count, status_code, updated_at,
                 sequence)
             VALUES ($1::text::uuid, $2::text::uuid, $3,
                CASE WHEN $4::bigint IS NULL THEN NULL ELSE now() + ($4 * interval '1 second') END,
                $5, $6, now(), $7)
             ON CONFLICT (tenant_id, trunk_id) DO UPDATE SET
                state = EXCLUDED.state, expires_at = EXCLUDED.expires_at,
                failure_count = EXCLUDED.failure_count, status_code = EXCLUDED.status_code,
                updated_at = now(),
                sequence = coalesce(EXCLUDED.sequence, trunk_registrations.sequence)
             WHERE EXCLUDED.sequence IS NULL
                OR trunk_registrations.sequence IS NULL
                OR trunk_registrations.sequence < EXCLUDED.sequence",
            &[
                &tenant.as_str(),
                &trunk_id.as_str(),
                &state.as_str(),
                &expires_secs,
                &failure_count,
                &status_code,
                &sequence,
            ],
        )
        .await?;
    Ok(if written == 0 {
        Recorded::Stale
    } else {
        Recorded::Applied
    })
}

/// Every trunk registration state an organisation has, by trunk.
pub async fn list_trunks(database: &Database, tenant: &TenantId) -> Result<Vec<TrunkRegistration>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT trunk_id::text, state, expires_at, failure_count, status_code, updated_at
             FROM trunk_registrations WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let state = match row.get::<_, String>(1).as_str() {
                "registered" => TrunkState::Registered,
                "failed" => TrunkState::Failed,
                "deregistered" => TrunkState::Deregistered,
                other => {
                    return Err(crate::error::Error::Corrupt {
                        what: "trunk registration state",
                        reason: other.to_owned(),
                    });
                }
            };
            Ok(TrunkRegistration {
                trunk_id: TrunkId::new(row.get::<_, String>(0)),
                state,
                expires_at: row
                    .get::<_, Option<std::time::SystemTime>>(2)
                    .map(time::timestamp)
                    .transpose()?,
                failure_count: row.get(3),
                status_code: row.get(4),
                updated_at: time::timestamp(row.get::<_, std::time::SystemTime>(5))?,
            })
        })
        .collect()
}

/// How long an extension's order is kept once it has no live binding. A push can only be overtaken
/// while it is in flight, which is seconds (the script gives up on a push after three, siphon-sip on a
/// handler after ten), so a day is far past any push that could still land and short enough that the
/// table drains with the bindings.
const ORDER_KEPT: &str = "1 day";

/// Delete the extension bindings that have lapsed, and the order of every extension that has had no
/// live binding and no push for a day. Called periodically so the tables drain rather than
/// keeping a row for every phone that ever registered. Answers how many rows went, of both.
pub async fn prune(database: &Database) -> Result<u64> {
    let connection = database.get().await?;
    let bindings = connection
        .execute(
            "DELETE FROM extension_registrations WHERE expires_at <= now()",
            &[],
        )
        .await?;
    let orders = connection
        .execute(
            &format!(
                "DELETE FROM extension_registration_order AS ordered
                 WHERE ordered.updated_at <= now() - interval '{ORDER_KEPT}'
                   AND NOT EXISTS (
                       SELECT 1 FROM extension_registrations AS bound
                       WHERE bound.tenant_id = ordered.tenant_id AND bound.number = ordered.number
                   )"
            ),
            &[],
        )
        .await?;
    Ok(bindings + orders)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_aor_splits_into_its_user_and_normalised_sip_domain() {
        let (user, domain) = parse_aor("sip:201@pbx.example.com").expect("aor");
        assert_eq!(user, "201");
        assert_eq!(domain.as_str(), "pbx.example.com");
    }

    #[test]
    fn a_port_transport_or_scheme_on_the_aor_is_handled() {
        assert_eq!(
            parse_aor("sips:trunk@Carrier.EXAMPLE.com:5061;transport=tls"),
            Some((
                "trunk".to_owned(),
                Hostname::parse("carrier.example.com").expect("host")
            )),
        );
        assert_eq!(
            parse_aor("bob@example.com").expect("aor").0,
            "bob".to_owned()
        );
    }

    #[test]
    fn a_missing_user_or_host_is_rejected() {
        for bad in [
            "sip:@example.com",
            "201",
            "sip:201@",
            "sip:201@ ",
            "@example.com",
        ] {
            assert!(parse_aor(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_trunk_event_type_maps_to_a_state_and_a_refresh_keeps_it_registered() {
        assert_eq!(
            TrunkState::from_event("registered"),
            Some(TrunkState::Registered)
        );
        assert_eq!(
            TrunkState::from_event("refreshed"),
            Some(TrunkState::Registered)
        );
        assert_eq!(TrunkState::from_event("failed"), Some(TrunkState::Failed));
        assert_eq!(
            TrunkState::from_event("deregistered"),
            Some(TrunkState::Deregistered)
        );
        assert_eq!(TrunkState::from_event("expired"), None);
    }
}
