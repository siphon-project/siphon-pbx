//! Hostnames: the addresses an organisation's web UI and API answer on.
//!
//! Which organisation a request is for is decided by the host it was sent to, so a hostname an
//! operator types and a host a browser sends go through the same normalisation: ASCII lower case, no
//! trailing dot. Only the ASCII form of a name is accepted (an internationalised name in its `xn--`
//! form): browsers always send that form, and the console converts what an operator types.

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::Serialize;
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, is_foreign_key_violation};
use crate::operators::SessionOperator;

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

    /// A hostname read back from a column whose CHECK only admits the normalised form, such as
    /// `tenant_hostnames.hostname` or `trunks.host`.
    pub(crate) fn from_stored(stored: String) -> Self {
        Self(stored)
    }

    /// Whether this is an IP address rather than a name.
    pub fn is_ip_address(&self) -> bool {
        self.0.starts_with('[') || self.0.parse::<Ipv4Addr>().is_ok()
    }

    /// Whether this is `localhost` or a loopback address: the one place a page served over plain `http` is
    /// still its own machine's.
    pub fn is_loopback(&self) -> bool {
        self.0 == "localhost" || crate::voice_bots::is_loopback(&self.0)
    }

    /// The hostname a request was sent to, from its authority: `host` or `host:port`, an IPv6 address
    /// in brackets. The port is dropped, since a hostname on any port is one site, as cookies see it.
    /// `None` for anything that is not a plain host, so such a request is served as no site at all.
    pub fn from_authority(authority: &str) -> Option<Self> {
        if authority.is_empty()
            || authority
                .bytes()
                .any(|byte| byte.is_ascii_whitespace() || matches!(byte, b'@' | b'/' | b'?' | b'#'))
        {
            return None;
        }
        if let Some(rest) = authority.strip_prefix('[') {
            let (inner, after) = rest.split_once(']')?;
            if !after.is_empty() && !valid_port(after.strip_prefix(':')?) {
                return None;
            }
            let address: Ipv6Addr = inner.parse().ok()?;
            return Some(Self(format!("[{address}]")));
        }
        let host = match authority.rsplit_once(':') {
            Some((host, port)) if valid_port(port) => host,
            Some(_) => return None,
            None => authority,
        };
        Self::parse(host).ok()
    }
}

/// Whether `port` is a port as an authority may carry one: digits that fit, or nothing at all.
fn valid_port(port: &str) -> bool {
    port.is_empty()
        || (port.bytes().all(|byte| byte.is_ascii_digit()) && port.parse::<u16>().is_ok())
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

/// The organisation `hostname` belongs to, and whether it is disabled, in one lookup: what every request to
/// one of its hostnames needs to know before it is served.
pub async fn tenant_and_state_for(
    database: &Database,
    hostname: &Hostname,
) -> Result<Option<(TenantId, bool)>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT tenant_hostnames.tenant_id::text, tenants.disabled_at IS NOT NULL
             FROM tenant_hostnames JOIN tenants ON tenants.id = tenant_hostnames.tenant_id
             WHERE tenant_hostnames.hostname = $1",
            &[&hostname.as_str()],
        )
        .await?;
    Ok(row.map(|row| (TenantId::new(row.get::<_, String>(0)), row.get(1))))
}

/// Whether reading an organisation's hostnames locks their rows until the transaction ends, and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lock {
    Unlocked,
    /// Kept while a passkey is stored for the first of them, so none of them is removed meanwhile.
    Share,
    /// Taken to remove one of them, so no passkey is stored for the first meanwhile.
    Update,
}

/// An organisation's hostnames read through `client`, the first first: in the order they were added,
/// and hostnames added in the same instant by name. The first is the one an invite for its first
/// administrator opens setup on, and the relying party ID of all of its passkeys.
pub(crate) async fn in_order(
    client: &impl GenericClient,
    tenant: &TenantId,
    lock: Lock,
) -> Result<Vec<Hostname>> {
    let lock = match lock {
        Lock::Unlocked => "",
        Lock::Share => " FOR SHARE",
        Lock::Update => " FOR UPDATE",
    };
    let rows = client
        .query(
            &format!(
                "SELECT hostname FROM tenant_hostnames WHERE tenant_id = $1::text::uuid
                 ORDER BY created_at, hostname{lock}"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| Hostname::from_stored(row.get(0)))
        .collect())
}

/// An organisation's hostnames, the first first: in the order they were added, and hostnames added in
/// the same instant by name. The first is the one an invite opens setup on, and the relying party ID of
/// the organisation's passkeys.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Hostname>> {
    let connection = database.get().await?;
    in_order(&*connection, tenant, Lock::Unlocked).await
}

/// Give an organisation a hostname. An IP address, the operator's own address and a hostname another
/// organisation holds are refused.
pub async fn add(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    hostname: &Hostname,
    operator_host: &Hostname,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    add_in(&transaction, by, tenant, hostname, operator_host).await?;
    transaction.commit().await?;
    Ok(())
}

/// [`add`], in a transaction the caller commits: so an organisation can be created with its hostname in
/// one, and neither exists without the other.
pub(crate) async fn add_in(
    transaction: &impl GenericClient,
    by: &SessionOperator,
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
    transaction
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
    audit::record(
        transaction,
        Some(tenant),
        Actor::Operator(by),
        "hostname.added",
        hostname.as_str(),
    )
    .await
}

/// How many of the passkeys made for a first hostname its refused removal names.
const NAMED_PASSKEYS: usize = 5;

/// Take a hostname away from the organisation that holds it. Its first hostname is refused while any of
/// the organisation's passkeys are made for it: it is their relying party ID on every hostname, and a
/// passkey made for a hostname its organisation no longer has signs in nowhere. A hostname that is not the
/// first is taken away whatever passkeys were once made for it.
pub async fn remove(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    hostname: &Hostname,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Locked until the removal commits: a passkey being stored for the first hostname meanwhile is either
    // counted below, or finds that hostname gone and is refused.
    let hostnames = in_order(&transaction, tenant, Lock::Update).await?;
    if !hostnames.contains(hostname) {
        return Err(Error::NotFound("hostname"));
    }
    if hostnames.first() == Some(hostname) {
        let passkeys: Vec<(String, String)> = transaction
            .query(
                "SELECT passkeys.name, users.name FROM passkeys JOIN users ON users.id = passkeys.user_id
                 WHERE passkeys.tenant_id = $1::text::uuid AND passkeys.rp_id = $2
                 ORDER BY passkeys.created_at, passkeys.id",
                &[&tenant.as_str(), &hostname.as_str()],
            )
            .await?
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        if !passkeys.is_empty() {
            return Err(Error::Conflict(made_for_first_hostname(
                hostname, &passkeys,
            )));
        }
    }
    let removed = transaction
        .execute(
            "DELETE FROM tenant_hostnames WHERE hostname = $1 AND tenant_id = $2::text::uuid",
            &[&hostname.as_str(), &tenant.as_str()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("hostname"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        Actor::Operator(by),
        "hostname.removed",
        hostname.as_str(),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Why `hostname`, an organisation's first, is not taken away: the `passkeys` made for it, each as its own
/// name and its owner's, oldest first.
fn made_for_first_hostname(hostname: &Hostname, passkeys: &[(String, String)]) -> String {
    let mut named = passkeys
        .iter()
        .take(NAMED_PASSKEYS)
        .map(|(passkey, owner)| format!("{passkey} ({owner})"))
        .collect::<Vec<_>>()
        .join(", ");
    let more = passkeys.len().saturating_sub(NAMED_PASSKEYS);
    if more > 0 {
        named = format!("{named} and {more} more");
    }
    format!(
        "{hostname} is the organisation's first hostname, which its passkeys are made for, so it cannot be removed while any are: {named}. Their owners can delete them under Passkeys."
    )
}

/// The operator address: where siphon-pbx itself is reached, from its public URL. It decides which
/// requests are the operator's, and gives links on an organisation's hostname the same scheme and
/// port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicAddress {
    scheme: &'static str,
    host: Hostname,
    port: Option<u16>,
}

impl PublicAddress {
    /// A public URL: `http://` or `https://`, a host, an optional port, and nothing after it but one
    /// slash. siphon-pbx answers at the root of its address, so a path is refused.
    pub fn parse(url: &str) -> Result<Self> {
        let refused = || {
            Error::Invalid(format!(
                "{url:?} is not a public URL: give http:// or https://, a host and at most a port, such as https://pbx.example.com"
            ))
        };
        let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
            ("https", rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            ("http", rest)
        } else {
            return Err(refused());
        };
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        let host = Hostname::from_authority(authority).ok_or_else(refused)?;
        let port = match authority.rsplit_once(':') {
            // The colons inside a bracketed IPv6 address end before its closing bracket.
            Some((_, port)) if !port.is_empty() && !port.contains(']') => {
                Some(port.parse::<u16>().map_err(|_| refused())?)
            }
            _ => None,
        };
        Ok(Self { scheme, host, port })
    }

    /// The operator address's host.
    pub fn host(&self) -> &Hostname {
        &self.host
    }

    /// The port a browser reaches this address on: the one in the URL, or the scheme's default.
    pub fn effective_port(&self) -> u16 {
        self.port
            .unwrap_or(if self.scheme == "https" { 443 } else { 80 })
    }

    /// A link to `path`, which starts with `/`, on `host`, with this address's scheme and port.
    pub fn link(&self, host: &Hostname, path: &str) -> String {
        match self.port {
            Some(port) => format!("{}://{host}:{port}{path}", self.scheme),
            None => format!("{}://{host}{path}", self.scheme),
        }
    }

    /// The origin a browser reports for a page on `host` reached the way this address is: the scheme,
    /// the host, and the port unless it is the scheme's default, which a browser leaves out of an origin.
    pub fn origin(&self, host: &Hostname) -> String {
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        match self.port {
            Some(port) if port != default_port => format!("{}://{host}:{port}", self.scheme),
            _ => format!("{}://{host}", self.scheme),
        }
    }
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

    #[test]
    fn the_host_a_request_was_sent_to_is_its_hostname_without_the_port() {
        for (authority, host) in [
            ("office.test", "office.test"),
            ("Office.Test:8080", "office.test"),
            ("office.test.:443", "office.test"),
            ("pbx.test:", "pbx.test"),
            ("192.0.2.10:80", "192.0.2.10"),
            ("[2001:DB8::1]:8443", "[2001:db8::1]"),
            ("[2001:db8::1]", "[2001:db8::1]"),
        ] {
            assert_eq!(
                Hostname::from_authority(authority).map(|hostname| hostname.to_string()),
                Some(host.to_owned()),
                "{authority:?}"
            );
        }
    }

    #[test]
    fn an_authority_that_names_no_host_is_no_hostname() {
        for authority in [
            "",
            ":8080",
            "office.test:http",
            "office.test:99999",
            "admin@office.test",
            "office.test/setup",
            "office.test?x",
            "office.test#x",
            " office.test",
            "[fe80::1%25eth0]:80",
            "[2001:db8::1",
            "2001:db8::1",
            "bücher.example",
        ] {
            assert_eq!(Hostname::from_authority(authority), None, "{authority:?}");
        }
    }

    #[test]
    fn the_operator_address_comes_from_the_public_url_and_makes_links_for_any_hostname() {
        let secure = PublicAddress::parse("https://PBX.example.com/").expect("public URL");
        assert_eq!(secure.host().as_str(), "pbx.example.com");
        assert_eq!(
            secure.link(
                &Hostname::parse("office.example.com").unwrap(),
                "/setup?invite=0f3a"
            ),
            "https://office.example.com/setup?invite=0f3a"
        );
        let local = PublicAddress::parse("http://localhost:5173").expect("public URL");
        assert_eq!(local.host().as_str(), "localhost");
        assert_eq!(
            local.link(
                &Hostname::parse("office.localhost").unwrap(),
                "/setup?invite=0f3a"
            ),
            "http://office.localhost:5173/setup?invite=0f3a"
        );
        let by_address = PublicAddress::parse("http://[2001:db8::1]:8080").expect("public URL");
        assert_eq!(by_address.host().as_str(), "[2001:db8::1]");
    }

    #[test]
    fn an_origin_has_the_public_urls_scheme_and_port_but_never_a_default_port() {
        let office = Hostname::parse("office.example.com").unwrap();
        for (url, origin) in [
            ("https://pbx.example.com", "https://office.example.com"),
            ("https://pbx.example.com:443/", "https://office.example.com"),
            (
                "https://pbx.example.com:8443",
                "https://office.example.com:8443",
            ),
            ("http://pbx.example.com:80", "http://office.example.com"),
            (
                "http://pbx.example.com:443",
                "http://office.example.com:443",
            ),
            ("http://localhost:5173", "http://office.example.com:5173"),
        ] {
            assert_eq!(
                PublicAddress::parse(url)
                    .expect("public URL")
                    .origin(&office),
                origin,
                "{url}"
            );
        }
    }

    #[test]
    fn a_refused_removal_names_the_passkeys_made_for_the_first_hostname_and_how_many_more() {
        let office = Hostname::parse("office.test").unwrap();
        let passkey = |number: usize| (format!("Key {number}"), "Alex Morgan".to_owned());
        assert_eq!(
            made_for_first_hostname(&office, &[passkey(1)]),
            "office.test is the organisation's first hostname, which its passkeys are made for, so it cannot be removed while any are: Key 1 (Alex Morgan). Their owners can delete them under Passkeys."
        );
        let many: Vec<_> = (1..=7).map(passkey).collect();
        let reason = made_for_first_hostname(&office, &many);
        assert!(
            reason.contains(": Key 1 (Alex Morgan), Key 2 (Alex Morgan), Key 3 (Alex Morgan), Key 4 (Alex Morgan), Key 5 (Alex Morgan) and 2 more."),
            "{reason}"
        );
        assert!(!reason.contains("Key 6"), "{reason}");
    }

    #[test]
    fn a_public_url_that_is_not_one_is_refused() {
        for url in [
            "",
            "pbx.example.com",
            "ftp://pbx.example.com",
            "https://",
            "https://pbx.example.com:port",
            "https://admin@pbx.example.com",
            "https://pbx_example.com",
            "https://pbx.example.com/pbx",
        ] {
            assert!(PublicAddress::parse(url).is_err(), "{url:?}");
        }
    }
}
