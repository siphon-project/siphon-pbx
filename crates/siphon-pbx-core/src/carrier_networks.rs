//! Which trunk networks siphon-sip's abuse controls exempt, and the operator's approvals of the wide ones.
//!
//! An organisation's trunk source networks become siphon-sip's `security.trusted_cidrs`, which exempts them
//! from the ban store, the rate limit, the scanner block and the APIBAN feed **for the whole machine**: a
//! carrier is the one peer that can never clear its own score, so without the exemption any signal against
//! it builds until every inbound call stops. That is a decision with every organisation's exposure in it,
//! so an organisation makes it alone only for a network narrow enough to be a carrier's own edge: an IPv4
//! `/24` or longer, an IPv6 `/48` or longer. A wider network (an organisation may enter one up to a `/16` or
//! a `/32`) is exempt only once it lies within a network the operator approved here.
//!
//! A wider network that is not approved still identifies its trunk for routing exactly as before
//! ([`crate::trunks::peer_at`] never reads this): only the exemption waits for the operator.
//!
//! The exemptions are rendered when siphon-sip's configuration is ([`crate::trunks::peer_networks`]), by
//! init-telephony on `docker compose up`, and apply-telephony has siphon-sip reload `trusted_cidrs` without a
//! restart. So an approval takes effect at the next `docker compose up -d`, as a trunk's own networks always
//! have.

use std::time::SystemTime;

use serde::Serialize;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::time;
use crate::trunks::SourceNetwork;
use crate::{Error, Result};

/// The shortest IPv4 prefix an organisation's trunk network is exempted at without the operator's approval.
pub const EXEMPT_IPV4_PREFIX: u8 = 24;
/// The shortest IPv6 prefix an organisation's trunk network is exempted at without the operator's approval.
pub const EXEMPT_IPV6_PREFIX: u8 = 48;

/// Whether `network` is narrow enough to be exempted on an organisation's say-so alone.
pub fn narrow(network: &SourceNetwork) -> bool {
    let shortest = if network.is_ipv4() {
        EXEMPT_IPV4_PREFIX
    } else {
        EXEMPT_IPV6_PREFIX
    };
    network.prefix() >= shortest
}

/// Whether siphon-sip's abuse controls exempt `network`: narrow, or within a network the operator approved.
pub fn exempt(network: &SourceNetwork, approved: &[SourceNetwork]) -> bool {
    narrow(network) || approved.iter().any(|wider| network.lies_within(wider))
}

/// A network the operator approved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Approval {
    pub network: SourceNetwork,
    pub approved_at: jiff::Timestamp,
    /// The operator who approved it, by name, as the audit log names them.
    pub approved_by: String,
}

/// A trunk network too wide to be exempted without the operator, and not yet within an approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Awaiting {
    pub network: SourceNetwork,
    pub organisation_id: String,
    pub organisation_name: String,
    pub trunk_id: String,
    pub trunk_name: String,
}

/// The approvals, oldest first.
pub async fn approved(database: &Database) -> Result<Vec<Approval>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT network::text, approved_at, approved_by FROM carrier_network_approvals
             ORDER BY approved_at, network",
            &[],
        )
        .await?;
    rows.iter()
        .map(|row| {
            Ok(Approval {
                network: SourceNetwork::parse_deployment_network(row.get::<_, &str>(0))?,
                approved_at: time::timestamp(row.get::<_, SystemTime>(1))?,
                approved_by: row.get(2),
            })
        })
        .collect()
}

/// The approved networks alone, for deciding exemptions.
async fn approved_networks(database: &Database) -> Result<Vec<SourceNetwork>> {
    Ok(approved(database)
        .await?
        .into_iter()
        .map(|approval| approval.network)
        .collect())
}

/// Of the trunk networks `stored` as written, the ones siphon-sip's abuse controls exempt, as written.
///
/// A schema from before migration 0142 has no approvals, and that is an ordinary state rather than a failure:
/// `init-telephony` renders siphon-sip's configuration before siphon-pbx has migrated, and an error here would
/// render no carrier exempt at all. A stored network that does not parse is left out, loudly.
pub(crate) async fn exempt_only(database: &Database, stored: Vec<String>) -> Result<Vec<String>> {
    let approvals_exist: bool = database
        .get()
        .await?
        .query_one(
            "SELECT to_regclass('carrier_network_approvals') IS NOT NULL",
            &[],
        )
        .await?
        .get(0);
    let approvals = if approvals_exist {
        approved_networks(database).await?
    } else {
        Vec::new()
    };
    Ok(stored
        .into_iter()
        .filter(
            |text| match SourceNetwork::parse_deployment_network(text) {
                Ok(network) => exempt(&network, &approvals),
                Err(error) => {
                    tracing::error!(network = %text, %error, "a stored trunk network does not parse; it is not exempted");
                    false
                }
            },
        )
        .collect())
}

/// Every organisation's trunk network that is too wide to be exempted on its own and lies within no approval,
/// by organisation and trunk name: what an operator looks at before approving.
pub async fn awaiting(database: &Database) -> Result<Vec<Awaiting>> {
    let approvals = approved_networks(database).await?;
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT trunk_source_networks.network::text, tenants.id::text, tenants.name,
                    trunks.id::text, trunks.name
             FROM trunk_source_networks
             JOIN trunks ON trunks.tenant_id = trunk_source_networks.tenant_id
                        AND trunks.id = trunk_source_networks.trunk_id
             JOIN tenants ON tenants.id = trunks.tenant_id
             ORDER BY tenants.name, trunks.name, trunk_source_networks.network",
            &[],
        )
        .await?;
    let mut out = Vec::new();
    for row in &rows {
        // Stored by `SourceNetwork::parse`, so it parses; read as a deployment network so a row from a
        // future, wider rule is still listed rather than failing the whole page.
        let network = SourceNetwork::parse_deployment_network(row.get::<_, &str>(0))?;
        if exempt(&network, &approvals) {
            continue;
        }
        out.push(Awaiting {
            network,
            organisation_id: row.get(1),
            organisation_name: row.get(2),
            trunk_id: row.get(3),
            trunk_name: row.get(4),
        });
    }
    Ok(out)
}

/// Approve `network`. 409 when it is already approved exactly as written.
pub async fn approve(
    database: &Database,
    by: Actor<'_>,
    network: &SourceNetwork,
) -> Result<Approval> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            "INSERT INTO carrier_network_approvals (network, approved_by) VALUES ($1::text::cidr, $2)
             RETURNING approved_at",
            &[&network.to_string(), &by.name()],
        )
        .await
        .map_err(crate::error::conflict_on_duplicate(|| {
            format!("{network} is already an approved carrier network")
        }))?;
    audit::record(
        &transaction,
        None,
        by,
        "carrier-network.approved",
        &network.to_string(),
    )
    .await?;
    transaction.commit().await?;
    Ok(Approval {
        network: *network,
        approved_at: time::timestamp(row.get::<_, SystemTime>(0))?,
        approved_by: by.name().to_owned(),
    })
}

/// Withdraw the approval of `network`, exactly as written. 404 when there is none.
pub async fn withdraw(database: &Database, by: Actor<'_>, network: &SourceNetwork) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .execute(
            "DELETE FROM carrier_network_approvals WHERE network = $1::text::cidr",
            &[&network.to_string()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("approved carrier network"));
    }
    audit::record(
        &transaction,
        None,
        by,
        "carrier-network.withdrawn",
        &network.to_string(),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn network(text: &str) -> SourceNetwork {
        SourceNetwork::parse_deployment_network(text).expect("a network")
    }

    #[test]
    fn a_24_or_a_48_is_exempt_on_its_own_and_anything_wider_is_not() {
        assert!(narrow(&network("198.51.100.0/24")));
        assert!(narrow(&network("198.51.100.7")));
        assert!(!narrow(&network("198.51.0.0/23")));
        assert!(!narrow(&network("198.51.0.0/16")));
        assert!(narrow(&network("2001:db8:1::/48")));
        assert!(narrow(&network("2001:db8:1:2::/64")));
        assert!(!narrow(&network("2001:db8::/47")));
        assert!(!narrow(&network("2001:db8::/32")));
    }

    #[test]
    fn a_wide_network_is_exempt_only_within_an_approval() {
        let wide = network("198.51.0.0/16");
        // The negative and its positive control: refused with nothing approved, exempt once the same
        // network is.
        assert!(!exempt(&wide, &[]));
        assert!(exempt(&wide, &[network("198.51.0.0/16")]));
        // Within a wider approval, too; not within a narrower one, nor another family's.
        assert!(exempt(&wide, &[network("198.0.0.0/8")]));
        assert!(!exempt(&wide, &[network("198.51.100.0/24")]));
        assert!(!exempt(&wide, &[network("2001:db8::/32")]));
        // A narrow network needs no approval at all.
        assert!(exempt(&network("203.0.113.0/24"), &[]));
    }
}
