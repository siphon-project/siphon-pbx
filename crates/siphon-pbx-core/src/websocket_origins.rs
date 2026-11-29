//! The origins an organisation allows to open WebSocket SIP to it: the Origin header of an upgrade on
//! `/sip` (RFC 7118), checked by the TLS proxy before the upgrade reaches siphon-sip.
//!
//! **Defence in depth, not access control.** A browser sets Origin itself and a page cannot change it, so
//! the list stops another website from driving a visitor's browser into the organisation's SIP. A program
//! that is not a browser sets any Origin it likes, so the list says nothing about who may call: that is the
//! single-use web-call token's job ([`crate::web_calls`]), and the SIP credentials' for a registered phone.
//!
//! The rule ([`decide`]):
//!
//! * An empty list is no enforcement at all: every upgrade is let through, as it was before the list existed.
//! * With a list, an upgrade with no Origin is let through (a client that is not a browser sends none), as is
//!   one whose Origin is one of the organisation's own hostnames (the console's own pages keep working) or is
//!   in the list. Anything else is refused, `null` included, which is what a sandboxed frame or a redirect
//!   across sites sends.
//!
//! An entry is an exact origin, [`Origin`]: scheme, host and optional port, lower case, nothing else. There is
//! no wildcard, since `https://*.example.com` would put every subdomain's owner on the list.

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::hostnames::Hostname;
use crate::{TenantId, is_uuid};

/// The most origins one organisation may list.
pub const MAX_ORIGINS: usize = 32;

/// How a scheme is written in an origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Scheme {
    Http,
    Https,
}

impl Scheme {
    fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }

    fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

/// An origin in the one form it is stored and compared in: a lower case scheme, host and port, with the
/// scheme's default port left out, as a browser writes the header.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Origin {
    scheme: Scheme,
    host: Hostname,
    port: Option<u16>,
}

impl Origin {
    /// An origin as an administrator writes it into the list. `https` for any host, and `http` for a loopback
    /// one only (a page served from `http://localhost:3000` while an integration is built): a page served
    /// over `http` anywhere else is one anybody on its network can rewrite, so its origin proves nothing
    /// worth listing. Refused: a path (a trailing slash too), a query, a fragment, credentials, a wildcard,
    /// and `null`.
    pub fn parse_entry(text: &str) -> Result<Self> {
        let origin = Self::parse(text.trim()).map_err(|reason| {
            Error::Invalid(format!("{:?} is not an origin: {reason}", text.trim()))
        })?;
        if origin.scheme == Scheme::Http && !origin.host.is_loopback() {
            return Err(Error::Invalid(format!(
                "{:?} is not an origin this list takes: http is allowed for localhost and loopback addresses only, write https://{}",
                text.trim(),
                origin.host
            )));
        }
        Ok(origin)
    }

    /// The Origin header of a request, which is whatever the browser wrote: `None` for anything that is not
    /// an `http` or `https` origin, `null` included.
    pub fn from_header(text: &str) -> Option<Self> {
        Self::parse(text).ok()
    }

    fn parse(text: &str) -> std::result::Result<Self, &'static str> {
        let (scheme, rest) = if let Some(rest) = text.strip_prefix("https://") {
            (Scheme::Https, rest)
        } else if let Some(rest) = text.strip_prefix("http://") {
            (Scheme::Http, rest)
        } else if text.eq_ignore_ascii_case("null") {
            return Err("null is not an origin");
        } else {
            return Err("it must start with https:// (or http:// for localhost)");
        };
        if rest.contains(['/', '?', '#']) {
            return Err(
                "write the scheme, host and port only, with no path, query or trailing slash",
            );
        }
        if rest.contains('@') {
            return Err("it carries credentials");
        }
        if rest.contains('*') {
            return Err("wildcards are not allowed, list each origin");
        }
        // The same reading of `host:port` as a request's authority, kept apart here because the port is
        // part of what is compared.
        let (host_text, port_text) = match rest.strip_prefix('[') {
            Some(inside) => {
                let (address, after) = inside.split_once(']').ok_or("an unclosed [")?;
                let port = match after {
                    "" => None,
                    after => Some(after.strip_prefix(':').ok_or("junk after the address")?),
                };
                (format!("[{address}]"), port)
            }
            None => match rest.rsplit_once(':') {
                Some((host, port)) => (host.to_owned(), Some(port)),
                None => (rest.to_owned(), None),
            },
        };
        let host = Hostname::parse(&host_text).map_err(|_| "the host is not a hostname")?;
        let port = match port_text {
            None => None,
            Some(digits) => {
                if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err("the port is not a number");
                }
                let number: u16 = digits.parse().map_err(|_| "the port is out of range")?;
                if number == 0 {
                    return Err("the port is out of range");
                }
                (number != scheme.default_port()).then_some(number)
            }
        };
        Ok(Self { scheme, host, port })
    }

    /// The origin as the browser writes it, and as it is stored.
    pub fn as_text(&self) -> String {
        match self.port {
            Some(port) => format!("{}://{}:{port}", self.scheme.as_str(), self.host),
            None => format!("{}://{}", self.scheme.as_str(), self.host),
        }
    }

    /// Whether this is `https://<hostname>` (any port, or `http` on a loopback host, which is how a deployment
    /// served on loopback reaches its own console) for one of `hostnames`.
    fn is_one_of(&self, hostnames: &[Hostname]) -> bool {
        (self.scheme == Scheme::Https || self.host.is_loopback()) && hostnames.contains(&self.host)
    }
}

impl std::fmt::Display for Origin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.as_text())
    }
}

/// What the gate answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Refuse,
}

/// The Origin header of an upgrade, as the gate saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Header<'a> {
    /// No Origin header: not a browser.
    Absent,
    /// One header, with this value.
    Value(&'a str),
    /// More than one Origin header, or one that is not text. A browser sends exactly one, so this is not one.
    Unreadable,
}

/// Whether an upgrade to an organisation's `/sip` may go on.
///
/// `allowed` is the organisation's list, `hostnames` its own hostnames, `header` the request's Origin.
pub fn decide(allowed: &[Origin], hostnames: &[Hostname], header: Header<'_>) -> Verdict {
    if allowed.is_empty() {
        return Verdict::Allow;
    }
    let text = match header {
        Header::Absent => return Verdict::Allow,
        Header::Unreadable => return Verdict::Refuse,
        Header::Value(text) => text,
    };
    match Origin::from_header(text) {
        Some(origin) if origin.is_one_of(hostnames) || allowed.contains(&origin) => Verdict::Allow,
        _ => Verdict::Refuse,
    }
}

/// The list as the API reads and writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origins {
    /// Origins, each `https://host[:port]` (or `http://` for localhost). Empty means no enforcement.
    pub origins: Vec<String>,
}

/// An organisation's list, sorted: one write stores the whole list at one instant, so no order of writing survives.
pub(crate) async fn read(client: &impl GenericClient, tenant: &TenantId) -> Result<Vec<Origin>> {
    let rows = client
        .query(
            "SELECT origin FROM tenant_websocket_origins WHERE tenant_id = $1::text::uuid
             ORDER BY origin",
            &[&tenant.as_str()],
        )
        .await?;
    rows.into_iter()
        .map(|row| {
            let stored: String = row.get(0);
            Origin::parse(&stored).map_err(|reason| Error::Corrupt {
                what: "websocket origin",
                reason: format!("{stored:?}: {reason}"),
            })
        })
        .collect()
}

/// An organisation's list as the API shows it.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Origins> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let connection = database.get().await?;
    let found = connection
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    if found.is_none() {
        return Err(Error::NotFound("organisation"));
    }
    let origins = read(&*connection, tenant).await?;
    Ok(Origins {
        origins: origins.iter().map(Origin::as_text).collect(),
    })
}

/// Check a list as written: each entry an [`Origin`] the list takes, at most [`MAX_ORIGINS`], none twice
/// (compared in the normalised form, so `https://Example.com:443` and `https://example.com` are one).
pub fn check(written: &[String]) -> Result<Vec<Origin>> {
    if written.len() > MAX_ORIGINS {
        return Err(Error::Invalid(format!(
            "an organisation may list at most {MAX_ORIGINS} origins"
        )));
    }
    let mut checked: Vec<Origin> = Vec::with_capacity(written.len());
    for entry in written {
        let origin = Origin::parse_entry(entry)?;
        if checked.contains(&origin) {
            return Err(Error::Invalid(format!("{origin} is listed twice")));
        }
        checked.push(origin);
    }
    Ok(checked)
}

/// Replace the organisation's whole list, in one transaction, recorded in its own audit log as `by`. Refused,
/// with nothing changed, when an entry is not an origin the list takes, or the list is too long or repeats one.
pub async fn replace(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    written: &Origins,
) -> Result<Origins> {
    if !is_uuid(tenant.as_str()) {
        return Err(Error::NotFound("organisation"));
    }
    let checked = check(&written.origins)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR NO KEY UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("organisation"))?;
    transaction
        .execute(
            "DELETE FROM tenant_websocket_origins WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    for origin in &checked {
        transaction
            .execute(
                "INSERT INTO tenant_websocket_origins (tenant_id, origin) VALUES ($1::text::uuid, $2)",
                &[&tenant.as_str(), &origin.as_text()],
            )
            .await?;
    }
    let subject = if checked.is_empty() {
        "no origins (not enforced)".to_owned()
    } else {
        checked
            .iter()
            .map(Origin::as_text)
            .collect::<Vec<_>>()
            .join(", ")
    };
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "websocket-origins.replaced",
        &subject,
    )
    .await?;
    transaction.commit().await?;
    list(database, tenant).await
}

/// What the gate needs of an organisation: its list and its own hostnames, read on every question so a
/// change takes effect on the next upgrade.
pub async fn for_gate(
    database: &Database,
    tenant: &TenantId,
) -> Result<(Vec<Origin>, Vec<Hostname>)> {
    let connection = database.get().await?;
    let origins = read(&*connection, tenant).await?;
    let hostnames =
        crate::hostnames::in_order(&*connection, tenant, crate::hostnames::Lock::Unlocked).await?;
    Ok((origins, hostnames))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(text: &str) -> Origin {
        Origin::parse_entry(text).unwrap_or_else(|error| panic!("{text}: {error}"))
    }

    fn hostname(text: &str) -> Hostname {
        Hostname::parse(text).unwrap()
    }

    #[test]
    fn an_origin_is_written_the_way_a_browser_writes_it() {
        for (written, stored) in [
            ("https://example.com", "https://example.com"),
            ("  https://Example.COM  ", "https://example.com"),
            ("https://example.com:443", "https://example.com"),
            ("https://example.com:8443", "https://example.com:8443"),
            ("https://example.com.", "https://example.com"),
            ("https://203.0.113.7:9000", "https://203.0.113.7:9000"),
            ("https://[2001:db8::1]", "https://[2001:db8::1]"),
            ("https://[2001:DB8::1]:8443", "https://[2001:db8::1]:8443"),
            ("http://localhost:3000", "http://localhost:3000"),
            ("http://localhost:80", "http://localhost"),
            ("http://127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("http://[::1]:8080", "http://[::1]:8080"),
        ] {
            assert_eq!(entry(written).as_text(), stored, "{written}");
        }
    }

    #[test]
    fn what_is_not_an_origin_is_refused() {
        for refused in [
            "",
            "null",
            "NULL",
            "example.com",
            "//example.com",
            "ftp://example.com",
            "wss://example.com",
            "https://",
            "https://example.com/",
            "https://example.com/path",
            "https://example.com?x=1",
            "https://example.com#top",
            "https://user@example.com",
            "https://*.example.com",
            "https://example.com:",
            "https://example.com:0",
            "https://example.com:65536",
            "https://example.com:80a",
            "https://exa mple.com",
            "https://[2001:db8::1",
            "https://[2001:db8::1]x",
            "https://[not-an-address]",
        ] {
            assert!(
                matches!(Origin::parse_entry(refused), Err(Error::Invalid(_))),
                "{refused:?} was taken"
            );
        }
    }

    #[test]
    fn http_is_taken_for_loopback_only() {
        // The positive control: the same spelling over https, and loopback over http, are taken.
        assert!(Origin::parse_entry("https://app.example.com").is_ok());
        assert!(Origin::parse_entry("http://localhost").is_ok());
        assert!(Origin::parse_entry("http://127.0.0.1:3000").is_ok());
        for refused in [
            "http://app.example.com",
            "http://203.0.113.7",
            "http://192.0.2.1:8080",
            "http://[2001:db8::1]",
            "http://localhost.example.com",
        ] {
            assert!(
                matches!(Origin::parse_entry(refused), Err(Error::Invalid(_))),
                "{refused:?} was taken"
            );
        }
    }

    #[test]
    fn a_header_that_is_no_origin_reads_as_none() {
        assert!(Origin::from_header("https://example.com").is_some());
        // http from anywhere is a real header a browser sends; it only never matches a list entry.
        assert!(Origin::from_header("http://app.example.com").is_some());
        for header in [
            "null",
            "",
            "file://",
            "https://example.com/x",
            "chrome-extension://abc",
        ] {
            assert!(Origin::from_header(header).is_none(), "{header:?}");
        }
    }

    #[test]
    fn a_list_is_capped_and_refuses_a_duplicate() {
        let many: Vec<String> = (0..MAX_ORIGINS)
            .map(|index| format!("https://site{index}.example.com"))
            .collect();
        assert_eq!(check(&many).unwrap().len(), MAX_ORIGINS);
        let mut too_many = many.clone();
        too_many.push("https://one-more.example.com".to_owned());
        assert!(matches!(check(&too_many), Err(Error::Invalid(_))));
        // Two spellings of one origin are one origin.
        for pair in [
            ["https://example.com", "https://example.com"],
            ["https://example.com", "https://EXAMPLE.com:443"],
        ] {
            let written: Vec<String> = pair.iter().map(|text| (*text).to_owned()).collect();
            assert!(
                matches!(check(&written), Err(Error::Invalid(_))),
                "{pair:?}"
            );
        }
        assert!(check(&[]).unwrap().is_empty());
    }

    /// The table: (list, the organisation's hostnames, the header, the answer).
    #[test]
    fn the_decision_table() {
        use Header::{Absent, Unreadable, Value};
        use Verdict::{Allow, Refuse};
        let listed = ["https://shop.example.com", "https://app.example.net:8443"];
        let own = ["pbx.example.com", "office.example.org"];
        let table: [(&[&str], &[&str], Header<'_>, Verdict); 24] = [
            // No list: nothing is enforced, whatever arrives.
            (&[], &own, Absent, Allow),
            (&[], &own, Value("https://anything.example"), Allow),
            (&[], &own, Value("null"), Allow),
            (&[], &own, Unreadable, Allow),
            // A list: no Origin is a client that is not a browser.
            (&listed, &own, Absent, Allow),
            // Listed, exact.
            (&listed, &own, Value("https://shop.example.com"), Allow),
            (&listed, &own, Value("https://app.example.net:8443"), Allow),
            (&listed, &own, Value("https://SHOP.example.com"), Allow),
            // Not listed: another scheme, port, subdomain, parent or lookalike.
            (&listed, &own, Value("http://shop.example.com"), Refuse),
            (
                &listed,
                &own,
                Value("https://shop.example.com:8443"),
                Refuse,
            ),
            (&listed, &own, Value("https://app.example.net"), Refuse),
            (&listed, &own, Value("https://www.shop.example.com"), Refuse),
            (&listed, &own, Value("https://example.com"), Refuse),
            (
                &listed,
                &own,
                Value("https://shop.example.com.evil.example"),
                Refuse,
            ),
            (&listed, &own, Value("https://evil.example"), Refuse),
            // The organisation's own hostnames, with or without a port.
            (&listed, &own, Value("https://pbx.example.com"), Allow),
            (
                &listed,
                &own,
                Value("https://office.example.org:8443"),
                Allow,
            ),
            (&listed, &own, Value("https://other.example.com"), Refuse),
            // null, junk, a path and a repeated header are all refused.
            (&listed, &own, Value("null"), Refuse),
            (&listed, &own, Value(""), Refuse),
            (&listed, &own, Value("https://shop.example.com/"), Refuse),
            (&listed, &own, Unreadable, Refuse),
            // The own-hostname rule is not a wildcard over the list's hosts.
            (&listed, &[], Value("https://pbx.example.com"), Refuse),
            // http is the organisation's own only on loopback.
            (&listed, &own, Value("http://pbx.example.com"), Refuse),
        ];
        for (list, hostnames, header, expected) in table {
            let allowed: Vec<Origin> = list.iter().map(|text| entry(text)).collect();
            let hostnames: Vec<Hostname> = hostnames.iter().map(|text| hostname(text)).collect();
            assert_eq!(
                decide(&allowed, &hostnames, header),
                expected,
                "list {list:?}, hostnames {hostnames:?}, {header:?}"
            );
        }
    }

    #[test]
    fn a_console_served_on_loopback_reaches_its_own_hostname_over_http() {
        let allowed = [entry("https://shop.example.com")];
        let own = [hostname("localhost")];
        assert_eq!(
            decide(&allowed, &own, Header::Value("http://localhost:8080")),
            Verdict::Allow
        );
        // The control: the same page on a host that is not the organisation's is refused.
        assert_eq!(
            decide(&allowed, &own, Header::Value("http://127.0.0.1:8080")),
            Verdict::Refuse
        );
    }
}
