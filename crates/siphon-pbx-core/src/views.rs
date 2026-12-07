//! An operator entering an organisation and acting as it: the operator makes a one-time link at the
//! operator address, opens it once on the organisation's hostname, and it is exchanged there for a
//! short-lived session held in its own cookie.
//!
//! **What such a session may do is decided above this module.** Here it is only issued, exchanged, read
//! back and ended. siphon-pbx's API refuses the three things a session inside someone else's
//! organisation may not do (destroying anything, touching a credential or a secret, and reaching what a
//! caller said), and records everything it does change in that organisation's own `audit_log` as the
//! operator: `actor_kind = 'operator'` with the operator's own id and name, never the organisation's
//! user. So the organisation can tell a change it did not make from one it did.
//!
//! Only a hash of each token is kept, as for every other session. Both the link and the session are tied
//! by foreign key to the operator session they were made in, so whatever ends that operator session ends
//! this one with it: signing out, its own expiry, or a password reset, which ends every session of the
//! account. A password *change* keeps the session it was made in and ends the others, so a session inside
//! an organisation opened from the surviving one lives on, which is the point of keeping it. Either way an
//! operator cannot leave a way into someone else's organisation behind them.
//!
//! The organisation is not told a session was opened, by decision. What is written is one server-side
//! line where the link is issued, so the box's own logs show it.

use std::time::{Duration, SystemTime};

use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::security_policy;
use crate::{OperatorId, TenantId, password};

/// How long a one-time link stays usable before it must be opened: long enough to follow the link,
/// short enough that a leaked link is rarely still live.
pub const VIEW_LINK_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// How long a session inside an organisation lasts once the link is exchanged for it. Short on purpose:
/// an operator acting as someone else's organisation is meant to be a visit, not a residency.
pub const VIEW_SESSION_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// A link just made. The token is for the link and is not kept, so this is the only time it is shown;
/// no `Debug`, so it cannot end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedView {
    pub token: String,
    pub expires_at: jiff::Timestamp,
}

/// A session just started, and who is in it, for the banner the organisation's app shows.
#[derive(Clone, PartialEq, Eq)]
pub struct StartedView {
    pub token: String,
    pub operator: SessionOperator,
    pub expires_at: jiff::Timestamp,
}

/// What a live cookie reads: the organisation it is in, the operator behind it, and when it ends.
///
/// The operator is the whole [`SessionOperator`] rather than just a name, because every change made in
/// the session is recorded against it in the organisation's audit log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewing {
    pub tenant: TenantId,
    pub operator: SessionOperator,
    /// When the session ends whatever happens, which the banner counts down to.
    pub expires_at: jiff::Timestamp,
}

/// Make a one-time link into `tenant`, in the operator session `operator_token` (which says who the
/// operator is, through the session it names). Refused when the organisation has no hostname to open the
/// link on, since that is where a session lives. The link works once and before it expires; a hash of its
/// token is kept, and it is tied to the operator session, so it dies with it.
pub async fn issue(
    database: &Database,
    tenant: &TenantId,
    operator_token: &str,
) -> Result<IssuedView> {
    let (token, token_hash) = password::new_token()?;
    let operator_session_hash = password::token_hash(operator_token);
    let expires_at = SystemTime::now() + VIEW_LINK_LIFETIME;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let has_hostname: bool = transaction
        .query_opt(
            "SELECT EXISTS (SELECT 1 FROM tenant_hostnames WHERE tenant_id = tenants.id)
             FROM tenants WHERE id = $1::text::uuid FOR SHARE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?
        .get(0);
    if !has_hostname {
        return Err(Error::Conflict(
            "give the organisation a hostname first: that is where the session opens".to_owned(),
        ));
    }
    prune(&transaction).await?;
    // The expiry comes back from the row rather than from the value sent: Postgres keeps microseconds
    // where a SystemTime has nanoseconds, so this is the instant the checks are really made against.
    let stored: SystemTime = transaction
        .query_one(
            "INSERT INTO operator_view_links (token_hash, tenant_id, operator_session_hash, expires_at)
             VALUES ($1, $2::text::uuid, $3, $4) RETURNING expires_at",
            &[
                &token_hash,
                &tenant.as_str(),
                &operator_session_hash,
                &expires_at,
            ],
        )
        .await?
        .get(0);
    transaction.commit().await?;
    Ok(IssuedView {
        token,
        expires_at: crate::time::timestamp(stored)?,
    })
}

/// Exchange a one-time link, opened on `tenant`'s hostname, for a session inside it. The link works once
/// and only before it expires; using it removes it. `None`, with nothing started, when the link is wrong,
/// used, expired or another organisation's — the same answer for each, so it tells nothing.
pub async fn exchange(
    database: &Database,
    tenant: &TenantId,
    token: &str,
) -> Result<Option<StartedView>> {
    let (view_token, view_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + VIEW_SESSION_LIFETIME;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The link's row is taken so it cannot be spent twice at once; the operator session it names is read
    // through it for the operator, and to tie the new session to the same operator session.
    let Some(row) = transaction
        .query_opt(
            &format!(
                "SELECT operator_view_links.operator_session_hash, operators.id::text, operators.name,
                        operators.email
                 FROM operator_view_links
                 JOIN operator_sessions ON operator_sessions.token_hash = operator_view_links.operator_session_hash
                 JOIN operators ON operators.id = operator_sessions.operator_id
                 WHERE operator_view_links.token_hash = $1 AND operator_view_links.tenant_id = $2::text::uuid
                   AND operator_view_links.expires_at > now()
                   AND operator_sessions.expires_at > now()
                   AND {not_idle}
                 FOR UPDATE OF operator_view_links",
                not_idle = security_policy::OPERATOR_SESSION_NOT_IDLE,
            ),
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let operator_session_hash: Vec<u8> = row.get(0);
    let operator = SessionOperator {
        operator_id: OperatorId::new(row.get::<_, String>(1)),
        name: row.get(2),
        email: row.get(3),
        via_token: None,
    };
    transaction
        .execute(
            "DELETE FROM operator_view_links WHERE token_hash = $1",
            &[&password::token_hash(token)],
        )
        .await?;
    prune(&transaction).await?;
    // As in `issue`: the stored expiry, not the one sent, so what is reported is what is checked.
    let stored: SystemTime = transaction
        .query_one(
            "INSERT INTO operator_view_sessions (token_hash, tenant_id, operator_session_hash, expires_at)
             VALUES ($1, $2::text::uuid, $3, $4) RETURNING expires_at",
            &[&view_hash, &tenant.as_str(), &operator_session_hash, &expires_at],
        )
        .await?
        .get(0);
    transaction.commit().await?;
    Ok(Some(StartedView {
        token: view_token,
        operator,
        expires_at: crate::time::timestamp(stored)?,
    }))
}

/// The organisation a live cookie is in, the operator behind it, and when it ends. `None` when the cookie
/// is no session of `tenant`, has expired, or its operator session has ended (signing out ends every such
/// session of that operator through the foreign key, but a lazily-unpruned row is caught here too).
pub async fn viewer(
    database: &Database,
    tenant: &TenantId,
    token: &str,
) -> Result<Option<Viewing>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT operators.id::text, operators.name, operators.email,
                        operator_view_sessions.expires_at, operator_view_sessions.operator_session_hash,
                        operator_sessions.last_seen_at < now() - {refresh}
                 FROM operator_view_sessions
                 JOIN operator_sessions ON operator_sessions.token_hash = operator_view_sessions.operator_session_hash
                 JOIN operators ON operators.id = operator_sessions.operator_id
                 WHERE operator_view_sessions.token_hash = $1
                   AND operator_view_sessions.tenant_id = $2::text::uuid
                   AND operator_view_sessions.expires_at > now()
                   AND operator_sessions.expires_at > now()
                   AND {not_idle}",
                refresh = security_policy::SEEN_REFRESH,
                not_idle = security_policy::OPERATOR_SESSION_NOT_IDLE,
            ),
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?;
    let Some(row) = row else { return Ok(None) };
    // A request in a view is the operator's own activity, so it keeps the operator session from idling out.
    if row.get::<_, bool>(5) {
        let operator_session_hash: Vec<u8> = row.get(4);
        connection
            .execute(
                "UPDATE operator_sessions SET last_seen_at = now() WHERE token_hash = $1",
                &[&operator_session_hash],
            )
            .await?;
    }
    Ok(Some(Viewing {
        tenant: tenant.clone(),
        operator: SessionOperator {
            operator_id: OperatorId::new(row.get::<_, String>(0)),
            name: row.get(1),
            email: row.get(2),
            via_token: None,
        },
        expires_at: crate::time::timestamp(row.get::<_, SystemTime>(3))?,
    }))
}

/// Leave: remove the session, if the cookie is a session of `tenant`. Another organisation's is left
/// alone.
pub async fn end(database: &Database, tenant: &TenantId, token: &str) -> Result<()> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM operator_view_sessions WHERE token_hash = $1 AND tenant_id = $2::text::uuid",
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?;
    Ok(())
}

/// Drop every link and session that has expired. Called where one is made, so the two tables drain by
/// themselves: nothing else sweeps them, and an unopened link or an abandoned session would otherwise sit
/// there until the operator signed out.
async fn prune(client: &impl tokio_postgres::GenericClient) -> Result<()> {
    client
        .execute(
            "DELETE FROM operator_view_links WHERE expires_at < now()",
            &[],
        )
        .await?;
    client
        .execute(
            "DELETE FROM operator_view_sessions WHERE expires_at < now()",
            &[],
        )
        .await?;
    Ok(())
}
