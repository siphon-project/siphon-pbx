//! Hostnames: the addresses an organisation's web UI and API answer on.
//!
//! Which organisation a request is for is decided by the host it was sent to, so a hostname an
//! operator types and a host a browser sends go through the same normalisation: ASCII lower case, no
//! trailing dot. Only the ASCII form of a name is accepted (an internationalised name in its `xn--`
//! form): browsers always send that form, and the console converts what an operator types.

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::Serialize;

use crate::TenantId;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, is_foreign_key_violation};

/// The longest name DNS allows, without its trailing dot.
const MAX_NAME: usize = 253;
/// The longest label DNS allows.
const MAX_LABEL: usize = 63;

/// A hostname in the one form it is stored and compared in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Hostname(String);

impl Hostname {
    /// A hostname as an operator types it. Surrounding space, upper case and one trailing dot are
    /// forgiven; a port, a path, or anything DNS would not resolve is refused. An IP address is
    /// kept in its canonical form, an IPv6 one in brackets.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(Error::Invalid("a hostname cannot be empty".to_owned()));
        }
        if !trimmed.is_ascii() {
            return Err(Error::Invalid(format!(
                "{trimmed:?} is not a hostname: write an internationalised name in its xn-- form"
            )));
        }
        let refused = || Error::Invalid(format!("{trimmed:?} is not a hostname"));
        let lowered = trimmed.to_ascii_lowercase();
        if let Some(inner) = lowered
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
        {
            let address: Ipv6Addr = inner.parse().map_err(|_| refused())?;
            return Ok(Self(format!("[{address}]")));
        }
        let name = lowered.strip_suffix('.').unwrap_or(&lowered);
        if let Ok(address) = name.parse::<Ipv4Addr>() {
            return Ok(Self(address.to_string()));
        }
        let every_label_fits = name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= MAX_LABEL
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        });
        // A name ending in an all-digit label reads as a malformed IPv4 address, not a name.
        let ends_in_a_name = name
            .rsplit('.')
            .next()
            .is_some_and(|last| !last.bytes().all(|byte| byte.is_ascii_digit()));
        if name.len() <= MAX_NAME && every_label_fits && ends_in_a_name {
            Ok(Self(name.to_owned()))
        } else {
            Err(refused())
        }
    }

    /// The hostname as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is an IP address rather than a name.
    pub fn is_ip_address(&self) -> bool {
        self.0.starts_with('[') || self.0.parse::<Ipv4Addr>().is_ok()
    }
}

impl std::fmt::Display for Hostname {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The organisation a hostname belongs to, if any.
pub async fn tenant_for(database: &Database, hostname: &Hostname) -> Result<Option<TenantId>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenant_id::text FROM tenant_hostnames WHERE hostname = $1",
            &[&hostname.as_str()],
        )
        .await?;
    Ok(row.map(|row| TenantId::new(row.get::<_, String>(0))))
}

/// An organisation's hostnames, in order.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Hostname>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT hostname FROM tenant_hostnames WHERE tenant_id = $1::text::uuid ORDER BY hostname",
            &[&tenant.as_str()],
        )
        .await?;
    // Read back as stored: the table's CHECK only admits the normalised form.
    Ok(rows.into_iter().map(|row| Hostname(row.get(0))).collect())
}

/// Give an organisation a hostname. An IP address, the operator's own address and a hostname another
/// organisation holds are refused.
pub async fn add(
    database: &Database,
    tenant: &TenantId,
    hostname: &Hostname,
    operator_host: &Hostname,
) -> Result<()> {
    if hostname.is_ip_address() {
        return Err(Error::Invalid(format!(
            "{hostname} is an IP address; an organisation answers on a name"
        )));
    }
    if hostname == operator_host {
        return Err(Error::Conflict(format!(
            "{hostname} is the operator's own address"
        )));
    }
    let connection = database.get().await?;
    connection
        .execute(
            "INSERT INTO tenant_hostnames (hostname, tenant_id) VALUES ($1, $2::text::uuid)",
            &[&hostname.as_str(), &tenant.as_str()],
        )
        .await
        .map_err(|error| {
            if is_foreign_key_violation(&error) {
                Error::NotFound("organisation")
            } else {
                conflict_on_duplicate(|| format!("{hostname} already belongs to an organisation"))(
                    error,
                )
            }
        })?;
    Ok(())
}

/// Take a hostname away from the organisation that holds it.
pub async fn remove(database: &Database, tenant: &TenantId, hostname: &Hostname) -> Result<()> {
    let connection = database.get().await?;
    let removed = connection
        .execute(
            "DELETE FROM tenant_hostnames WHERE hostname = $1 AND tenant_id = $2::text::uuid",
            &[&hostname.as_str(), &tenant.as_str()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("hostname"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostname_is_kept_in_one_form_whatever_its_case_or_trailing_dot() {
        for (typed, stored) in [
            ("Office.Example.com.", "office.example.com"),
            ("  pbx.test ", "pbx.test"),
            ("localhost", "localhost"),
            ("office.localhost", "office.localhost"),
            ("xn--bcher-kva.example", "xn--bcher-kva.example"),
            ("a-b.c-d.test", "a-b.c-d.test"),
        ] {
            let hostname =
                Hostname::parse(typed).unwrap_or_else(|error| panic!("{typed:?}: {error}"));
            assert_eq!(hostname.as_str(), stored);
            assert!(!hostname.is_ip_address(), "{typed:?}");
        }
    }

    #[test]
    fn an_ip_address_is_a_hostname_in_its_canonical_form() {
        let v4 = Hostname::parse("192.0.2.10").expect("IPv4");
        assert_eq!(v4.as_str(), "192.0.2.10");
        assert!(v4.is_ip_address());
        let v6 = Hostname::parse("[2001:DB8:0:0::1]").expect("IPv6");
        assert_eq!(v6.as_str(), "[2001:db8::1]");
        assert!(v6.is_ip_address());
    }

    #[test]
    fn anything_that_is_not_a_hostname_is_refused() {
        let long_label = format!("{}.test", "a".repeat(64));
        // Five labels of 60 are 304 characters: past the 253 DNS allows.
        let long_name = format!("{}.test", vec!["a".repeat(60); 5].join("."));
        for refused in [
            "",
            "   ",
            ".",
            "a..test",
            "-office.test",
            "office-.test",
            "office_1.test",
            "*.example.com",
            "bücher.example",
            "office.test:8080",
            "office.test/setup",
            "admin@office.test",
            "123",
            "10.1.2",
            "[fe80::1%eth0]",
            "[office.test]",
            long_label.as_str(),
            long_name.as_str(),
        ] {
            assert!(Hostname::parse(refused).is_err(), "{refused:?}");
        }
    }
}
