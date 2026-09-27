//! What a captured SIP message is, and whose it is.
//!
//! A call's captured traffic belongs to the organisation whose flow took its INVITE, which
//! [`super::claim`] records. Nothing else reaches a flow: a phone's REGISTER, an OPTIONS keepalive in
//! either direction and a message-summary SUBSCRIBE are answered by siphon-sip's registrar and script,
//! so they have no flow to be claimed by and used to read as belonging to nobody.
//!
//! They are not anonymous, though. A message addressed to an organisation's SIP domain names that
//! organisation, because a SIP domain is unique to one; a message to or from a trunk's address names
//! that trunk, because no two trunks may declare overlapping source networks. This module turns a
//! message into those facts and resolves them against a [`Directory`] read from the database, both
//! without any I/O, so the rules below are decided in one place and tested without a server.
//!
//! **Three rules keep one organisation from seeing another's traffic.**
//!
//! - *An attribution is refused when two organisations are named.* Everything a message says is written
//!   by whoever sent it, and an unauthenticated stranger may write anything. That is safe only because
//!   attribution decides who may read **this** message and nothing else, and a message that names an
//!   organisation and a second organisation's peer resolves to neither.
//! - *An organisation is named by where a message was sent, not by who it says sent it.* The request URI
//!   and `To` are what the PBX routes on; `From` is the sender's claim about itself, so it can name a
//!   trunk's own host — the only place a response names the carrier it came from — but never an
//!   extension, which would put anything claiming to be a phone under that phone.
//! - *A peer must be one the organisation configured.* A trunk is matched by the address its SIP is
//!   already sent to, by a source network an operator declared, or by its configured host; an extension
//!   by its number under its organisation's own SIP domain. Nothing is inferred from a name we do not
//!   serve, so the scanners that reach a public SIP port stay with the operator.

use std::collections::BTreeSet;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

use crate::db::Database;
use crate::error::Result;
use crate::trunks::{SourceNetwork, host_address};
use crate::{TenantId, TrunkId};

/// Every method that names a kind of its own, so [`ExchangeKind::Other`] can be asked for as
/// "a request that is none of these".
const CLASSIFIED_METHODS: &[&str] = &[
    "INVITE",
    "ACK",
    "BYE",
    "CANCEL",
    "PRACK",
    "UPDATE",
    "INFO",
    "REFER",
    "REGISTER",
    "OPTIONS",
    "SUBSCRIBE",
    "NOTIFY",
    "PUBLISH",
];

/// What a captured exchange is, from the first request captured in it.
///
/// A capture is grouped by Call-ID, so one exchange is one dialog or one standalone transaction. The
/// kind is what keeps a registration off a list of calls without hiding it: it is derived when the list
/// is read rather than stored, so it is right for traffic captured before this existed too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExchangeKind {
    /// An INVITE dialog, or a request that exists only inside one.
    Call,
    /// A phone or a trunk binding an address-of-record.
    Registration,
    /// An OPTIONS ping, in either direction.
    Keepalive,
    /// An event package: a message-waiting light, a busy lamp, a presence publication.
    Subscription,
    /// A request none of the others covers, a text message included.
    Other,
    /// No SIP at all: RTCP correlated to a call whose signalling was not captured.
    Media,
}

impl ExchangeKind {
    /// What a method makes an exchange. `None` for an exchange whose packets are all media or all
    /// responses, which names no method.
    pub fn of_method(method: Option<&str>) -> Self {
        match method {
            None => Self::Media,
            Some(method) => match method {
                "INVITE" | "ACK" | "BYE" | "CANCEL" | "PRACK" | "UPDATE" | "INFO" | "REFER" => {
                    Self::Call
                }
                "REGISTER" => Self::Registration,
                "OPTIONS" => Self::Keepalive,
                "SUBSCRIBE" | "NOTIFY" | "PUBLISH" => Self::Subscription,
                _ => Self::Other,
            },
        }
    }

    /// How to ask a query for this kind: the methods to keep, whether to keep everything **but** them,
    /// and whether an exchange that names no method belongs here.
    pub fn wanted(self) -> WantedMethods {
        let of = |methods: &'static [&'static str]| WantedMethods {
            methods,
            excluded: false,
            without_method: false,
        };
        match self {
            Self::Call => of(&[
                "INVITE", "ACK", "BYE", "CANCEL", "PRACK", "UPDATE", "INFO", "REFER",
            ]),
            Self::Registration => of(&["REGISTER"]),
            Self::Keepalive => of(&["OPTIONS"]),
            Self::Subscription => of(&["SUBSCRIBE", "NOTIFY", "PUBLISH"]),
            // Everything that is a request but none of the above.
            Self::Other => WantedMethods {
                methods: CLASSIFIED_METHODS,
                excluded: true,
                without_method: false,
            },
            Self::Media => WantedMethods {
                methods: &[],
                excluded: false,
                without_method: true,
            },
        }
    }
}

/// A kind as a query asks for it. See [`ExchangeKind::wanted`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WantedMethods {
    pub methods: &'static [&'static str],
    /// Keep an exchange whose method is **not** one of `methods`.
    pub excluded: bool,
    /// Keep an exchange that names no method at all.
    pub without_method: bool,
}

/// An address a SIP message names: the user part and the host, both as written, lowercased, with the
/// port and any parameters removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub user: Option<String>,
    pub host: String,
}

/// What one captured SIP message says about who it concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The request method, uppercase. `None` for a response, which has no request line.
    pub method: Option<String>,
    /// Where the message was sent: the request URI, then `To`. What the PBX routes on, so an extension
    /// may be named here.
    pub addressed: Vec<Address>,
    /// `From`: who the message says sent it. A claim rather than a fact, so it may name a trunk's host
    /// — a response names the carrier nowhere else — but never an extension.
    pub sender: Option<Address>,
    pub source: IpAddr,
    pub destination: IpAddr,
}

impl Observed {
    /// Read a captured SIP payload. `None` when it is not SIP text or carries no first line.
    pub fn read(payload: &[u8], source: IpAddr, destination: IpAddr) -> Option<Self> {
        let text = std::str::from_utf8(payload).ok()?;
        let mut lines = text.lines();
        let first = lines.next()?.trim();
        if first.is_empty() {
            return None;
        }
        let mut addressed = Vec::new();
        // A response's first line is the status line, which names neither a method nor a URI.
        let method = if first.starts_with("SIP/2.0 ") {
            None
        } else {
            let mut parts = first.split_whitespace();
            let method = parts.next()?.to_ascii_uppercase();
            if let Some(address) = parts.next().and_then(uri_address) {
                addressed.push(address);
            }
            Some(method)
        };
        let mut to = None;
        let mut sender = None;
        for line in lines {
            if line.is_empty() {
                break; // the blank line before the body
            }
            let Some((name, value)) = line.split_once(':') else {
                continue; // a malformed header line is not the end of the headers
            };
            // `t` and `f` are the compact forms of To and From (RFC 3261 section 20).
            match name.trim().to_ascii_lowercase().as_str() {
                "to" | "t" if to.is_none() => to = header_address(value),
                "from" | "f" if sender.is_none() => sender = header_address(value),
                _ => {}
            }
        }
        addressed.extend(to);
        Some(Self {
            method,
            addressed,
            sender,
            source,
            destination,
        })
    }
}

/// The address a `To` or `From` header names, out of its display name and parameters.
fn header_address(value: &str) -> Option<Address> {
    let value = value.trim();
    let uri = match value.split_once('<') {
        Some((_display, rest)) => rest.split('>').next().unwrap_or(rest),
        // No angle brackets: the whole value is the URI, and a parameter after it belongs to the
        // header rather than the URI.
        None => value.split(';').next().unwrap_or(value),
    };
    uri_address(uri)
}

/// The user and host of a SIP URI: `sip:202@pbx.example:5061;transport=tls` is `202` at `pbx.example`.
fn uri_address(uri: &str) -> Option<Address> {
    let uri = uri.trim();
    let rest = uri
        .strip_prefix("sip:")
        .or_else(|| uri.strip_prefix("sips:"))
        .or_else(|| uri.strip_prefix("SIP:"))
        .or_else(|| uri.strip_prefix("SIPS:"))
        .unwrap_or(uri);
    // Parameters and headers end the host part; a user part may not contain them.
    let rest = rest.split([';', '?']).next().unwrap_or(rest);
    let (user, host) = match rest.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, rest),
    };
    let host = host_of(host)?;
    Some(Address {
        user: user.filter(|user| !user.is_empty()).map(str::to_owned),
        host,
    })
}

/// A host out of a host and port, lowercased. IPv6 keeps its brackets, as a trunk's host is stored.
fn host_of(hostport: &str) -> Option<String> {
    let hostport = hostport.trim();
    if hostport.is_empty() {
        return None;
    }
    let host = match hostport.strip_prefix('[') {
        Some(rest) => {
            let inside = rest.split(']').next()?;
            format!("[{inside}]")
        }
        None => match hostport.rsplit_once(':') {
            Some((host, port))
                if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                host.to_owned()
            }
            _ => hostport.to_owned(),
        },
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// An organisation a message can name: its SIP domain and the extensions it has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Organisation {
    pub id: TenantId,
    /// Unique across the system, which is why it can name only one organisation.
    pub sip_domain: String,
    pub extensions: BTreeSet<String>,
}

/// A trunk a message can name, by an address or by the host it is configured with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrunkPeer {
    pub id: TrunkId,
    pub organisation: TenantId,
    /// The carrier's host as configured: a DNS name or an address.
    pub host: String,
    /// That host as an address, when it is one — the address this trunk's SIP is already sent to.
    pub address: Option<IpAddr>,
    /// The account this trunk authenticates as, when it has one.
    pub username: Option<String>,
    /// The networks an operator declared this trunk's calls come from. No two trunks may overlap, so an
    /// address in one names a single trunk.
    pub networks: Vec<SourceNetwork>,
}

/// The peers a captured message is resolved against, as one snapshot so resolving is pure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Directory {
    organisations: Vec<Organisation>,
    trunks: Vec<TrunkPeer>,
}

/// Who a captured packet concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribution {
    pub organisation: TenantId,
    /// The extension the message was addressed to, when it names one of the organisation's.
    pub extension: Option<String>,
    /// The trunk the message crossed, when an address or a host names one.
    pub trunk: Option<TrunkId>,
}

impl Directory {
    pub fn new(organisations: Vec<Organisation>, trunks: Vec<TrunkPeer>) -> Self {
        Self {
            organisations,
            trunks,
        }
    }

    /// Whether anything can be attributed at all: an empty directory resolves nothing, so a batch is
    /// not walked for it.
    pub fn is_empty(&self) -> bool {
        self.organisations.is_empty() && self.trunks.is_empty()
    }

    /// Who a message concerns, or `None` when it names no organisation of this system or names two.
    pub fn attribute(&self, observed: &Observed) -> Option<Attribution> {
        let mut organisations: BTreeSet<&TenantId> = BTreeSet::new();
        let mut extensions: BTreeSet<&str> = BTreeSet::new();
        let mut trunks: BTreeSet<&TrunkId> = BTreeSet::new();

        for address in &observed.addressed {
            if let Some(organisation) = self.with_sip_domain(&address.host) {
                organisations.insert(&organisation.id);
                if let Some(user) = &address.user
                    && organisation.extensions.contains(user)
                {
                    extensions.insert(user);
                }
            }
        }
        // A `From` names a trunk's own host and nothing else; see the module's second rule.
        for address in observed.addressed.iter().chain(&observed.sender) {
            for trunk in self.trunks.iter().filter(|trunk| trunk.named_by(address)) {
                organisations.insert(&trunk.organisation);
                trunks.insert(&trunk.id);
            }
        }
        for peer in [observed.source, observed.destination] {
            for trunk in self.trunks.iter().filter(|trunk| trunk.at(peer)) {
                organisations.insert(&trunk.organisation);
                trunks.insert(&trunk.id);
            }
        }

        // Two organisations named: neither, rather than a guess between them.
        let mut named = organisations.into_iter();
        let organisation = named.next()?;
        if named.next().is_some() {
            return None;
        }
        Some(Attribution {
            organisation: organisation.clone(),
            extension: only(extensions).map(str::to_owned),
            trunk: only(trunks).cloned(),
        })
    }

    fn with_sip_domain(&self, host: &str) -> Option<&Organisation> {
        self.organisations
            .iter()
            .find(|organisation| organisation.sip_domain == host)
    }
}

/// The one member of a set, or `None` when it has none or several. A message naming two extensions or
/// two trunks names neither: there is one column for the answer and no basis for choosing.
fn only<T>(candidates: BTreeSet<T>) -> Option<T> {
    let mut candidates = candidates.into_iter();
    let first = candidates.next()?;
    candidates.next().is_none().then_some(first)
}

impl TrunkPeer {
    /// Whether an address a message names is this trunk: its configured host, and either no user part
    /// or this trunk's own account. A user part that is neither is somebody on the carrier rather than
    /// the carrier.
    fn named_by(&self, address: &Address) -> bool {
        address.host == self.host
            && match &address.user {
                None => true,
                Some(user) => self.username.as_deref() == Some(user.as_str()),
            }
    }

    /// Whether an address on the wire is this trunk's.
    fn at(&self, peer: IpAddr) -> bool {
        self.address == Some(peer) || self.networks.iter().any(|network| network.contains(peer))
    }
}

/// The peers captured traffic is attributed against, read from the database.
///
/// Organisations without a SIP domain are left out: nothing can be addressed to them, so they can name
/// nothing. Trunks are all read, since a trunk with a DNS name and no declared network is still named
/// by that name in what siphon-pbx itself sends it.
pub async fn directory(database: &Database) -> Result<Directory> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT tenants.id::text, tenants.sip_domain,
                    ARRAY(SELECT number FROM extensions
                          WHERE extensions.tenant_id = tenants.id
                          ORDER BY number)
             FROM tenants
             WHERE sip_domain IS NOT NULL",
            &[],
        )
        .await?;
    let organisations = rows
        .iter()
        .map(|row| Organisation {
            id: TenantId::new(row.get::<_, String>(0)),
            sip_domain: row.get::<_, String>(1).to_ascii_lowercase(),
            extensions: row.get::<_, Vec<String>>(2).into_iter().collect(),
        })
        .collect();
    let rows = connection
        .query(
            "SELECT trunks.id::text, trunks.tenant_id::text, trunks.host, trunks.username,
                    ARRAY(SELECT network::text FROM trunk_source_networks
                          WHERE trunk_source_networks.tenant_id = trunks.tenant_id
                            AND trunk_source_networks.trunk_id = trunks.id
                          ORDER BY trunk_source_networks.network)
             FROM trunks",
            &[],
        )
        .await?;
    let trunks = rows
        .iter()
        .map(|row| {
            let host: String = row.get(2);
            TrunkPeer {
                id: TrunkId::new(row.get::<_, String>(0)),
                organisation: TenantId::new(row.get::<_, String>(1)),
                address: host_address(&host),
                host: host.to_ascii_lowercase(),
                username: row.get(3),
                // A stored network was checked when it was stored; one that no longer parses is left
                // out rather than failing the whole directory, which would stop attributing anything.
                networks: row
                    .get::<_, Vec<String>>(4)
                    .iter()
                    .filter_map(|text| SourceNetwork::parse(text).ok())
                    .collect(),
            }
        })
        .collect();
    Ok(Directory::new(organisations, trunks))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(host: &str) -> IpAddr {
        host.parse().expect("address")
    }

    fn organisation(id: &str, domain: &str, extensions: &[&str]) -> Organisation {
        Organisation {
            id: TenantId::new(id),
            sip_domain: domain.to_owned(),
            extensions: extensions
                .iter()
                .map(|number| (*number).to_owned())
                .collect(),
        }
    }

    fn trunk(id: &str, organisation: &str, host: &str, username: Option<&str>) -> TrunkPeer {
        TrunkPeer {
            id: TrunkId::new(id),
            organisation: TenantId::new(organisation),
            address: host_address(host),
            host: host.to_owned(),
            username: username.map(str::to_owned),
            networks: Vec::new(),
        }
    }

    const OURS: &str = "11111111-1111-4111-8111-111111111111";
    const THEIRS: &str = "22222222-2222-4222-8222-222222222222";
    const OUR_TRUNK: &str = "33333333-3333-4333-8333-333333333333";
    const THEIR_TRUNK: &str = "44444444-4444-4444-8444-444444444444";

    /// Two organisations, each with its own SIP domain, extensions and trunk. Their trunks are the two
    /// shapes that exist: one configured by address, one by a DNS name with a declared network.
    fn directory() -> Directory {
        let mut theirs = trunk(THEIR_TRUNK, THEIRS, "sip.carrier.test", Some("account"));
        theirs.networks = vec![SourceNetwork::parse("203.0.113.0/24").expect("network")];
        Directory::new(
            vec![
                organisation(OURS, "pbx.example.test", &["201", "202"]),
                organisation(THEIRS, "pbx.other.test", &["201", "301"]),
            ],
            vec![trunk(OUR_TRUNK, OURS, "198.51.100.9", Some("pbx")), theirs],
        )
    }

    fn observed(message: &str, source: &str, destination: &str) -> Observed {
        Observed::read(message.as_bytes(), address(source), address(destination))
            .expect("a SIP message")
    }

    fn register(domain: &str, extension: &str) -> String {
        format!(
            "REGISTER sip:{domain}:5061 SIP/2.0\r\n\
             Via: SIP/2.0/TLS 192.0.2.50:12335;branch=z9hG4bK4108051733\r\n\
             From: \"{extension}\" <sip:{extension}@{domain}:5061>;tag=4103931907\r\n\
             To: \"{extension}\" <sip:{extension}@{domain}:5061>\r\n\
             Call-ID: 0_4104018666@192.0.2.50\r\n\
             CSeq: 52 REGISTER\r\n\
             Contact: <sip:{extension}@192.0.2.50:12335;transport=TLS>\r\n\
             Expires: 300\r\n\
             Content-Length: 0\r\n\r\n"
        )
    }

    #[test]
    fn a_method_decides_what_an_exchange_is() {
        for (method, kind) in [
            ("INVITE", ExchangeKind::Call),
            ("ACK", ExchangeKind::Call),
            ("BYE", ExchangeKind::Call),
            ("CANCEL", ExchangeKind::Call),
            ("PRACK", ExchangeKind::Call),
            ("UPDATE", ExchangeKind::Call),
            ("INFO", ExchangeKind::Call),
            ("REFER", ExchangeKind::Call),
            ("REGISTER", ExchangeKind::Registration),
            ("OPTIONS", ExchangeKind::Keepalive),
            ("SUBSCRIBE", ExchangeKind::Subscription),
            ("NOTIFY", ExchangeKind::Subscription),
            ("PUBLISH", ExchangeKind::Subscription),
            ("MESSAGE", ExchangeKind::Other),
            ("WHATEVER", ExchangeKind::Other),
        ] {
            assert_eq!(
                ExchangeKind::of_method(Some(method)),
                kind,
                "{method} is not {kind:?}"
            );
        }
        assert_eq!(ExchangeKind::of_method(None), ExchangeKind::Media);
    }

    /// Every method a kind asks for classifies back to that kind, and every classified method belongs
    /// to exactly one kind's request — so nothing the list can filter for is unreachable or double.
    #[test]
    fn what_a_kind_asks_for_is_what_classifies_back_to_it() {
        let kinds = [
            ExchangeKind::Call,
            ExchangeKind::Registration,
            ExchangeKind::Keepalive,
            ExchangeKind::Subscription,
        ];
        let mut asked: Vec<&str> = Vec::new();
        for kind in kinds {
            let wanted = kind.wanted();
            assert!(!wanted.excluded && !wanted.without_method);
            for method in wanted.methods {
                assert_eq!(ExchangeKind::of_method(Some(method)), kind);
                asked.push(method);
            }
        }
        asked.sort_unstable();
        let mut classified = CLASSIFIED_METHODS.to_vec();
        classified.sort_unstable();
        assert_eq!(asked, classified);

        let other = ExchangeKind::Other.wanted();
        assert!(other.excluded && !other.without_method);
        assert_eq!(other.methods, CLASSIFIED_METHODS);
        let media = ExchangeKind::Media.wanted();
        assert!(media.without_method && !media.excluded && media.methods.is_empty());
    }

    #[test]
    fn a_request_is_read_as_its_method_and_the_addresses_it_names() {
        let observed = observed(
            &register("pbx.example.test", "202"),
            "192.0.2.50",
            "192.0.2.1",
        );
        assert_eq!(observed.method.as_deref(), Some("REGISTER"));
        assert_eq!(
            observed.addressed,
            vec![
                Address {
                    user: None,
                    host: "pbx.example.test".to_owned()
                },
                Address {
                    user: Some("202".to_owned()),
                    host: "pbx.example.test".to_owned()
                },
            ]
        );
        assert_eq!(
            observed.sender,
            Some(Address {
                user: Some("202".to_owned()),
                host: "pbx.example.test".to_owned()
            })
        );
    }

    #[test]
    fn a_response_names_no_method_and_no_request_uri() {
        let observed = observed(
            "SIP/2.0 401 Unauthorized\r\n\
             From: \"202\" <sip:202@pbx.example.test:5061>;tag=1\r\n\
             To: \"202\" <sip:202@pbx.example.test:5061>;tag=2\r\n\
             Call-ID: 0_4104018666@192.0.2.50\r\n\r\n",
            "192.0.2.1",
            "192.0.2.50",
        );
        assert_eq!(observed.method, None);
        assert_eq!(
            observed.addressed,
            vec![Address {
                user: Some("202".to_owned()),
                host: "pbx.example.test".to_owned()
            }]
        );
    }

    #[test]
    fn a_uri_is_read_without_its_port_parameters_or_display_name() {
        let read = |uri: &str| uri_address(uri).expect("an address");
        assert_eq!(
            read("sip:202@pbx.example.test:5061;transport=tls"),
            Address {
                user: Some("202".to_owned()),
                host: "pbx.example.test".to_owned()
            }
        );
        assert_eq!(
            read("SIPS:PBX.Example.Test"),
            Address {
                user: None,
                host: "pbx.example.test".to_owned()
            }
        );
        assert_eq!(
            read("sip:[2001:db8::1]:5060"),
            Address {
                user: None,
                host: "[2001:db8::1]".to_owned()
            }
        );
        assert_eq!(
            read("sip:pbx@198.51.100.9"),
            Address {
                user: Some("pbx".to_owned()),
                host: "198.51.100.9".to_owned()
            }
        );
        assert_eq!(
            header_address("\"Reception\" <sip:201@pbx.example.test>;tag=9"),
            Some(Address {
                user: Some("201".to_owned()),
                host: "pbx.example.test".to_owned()
            })
        );
        assert_eq!(
            header_address("sip:201@pbx.example.test;tag=9"),
            Some(Address {
                user: Some("201".to_owned()),
                host: "pbx.example.test".to_owned()
            })
        );
        assert_eq!(uri_address("sip:"), None);
        assert_eq!(
            Observed::read(b"", address("192.0.2.1"), address("192.0.2.2")),
            None
        );
        assert_eq!(
            Observed::read(&[0xff, 0xfe], address("192.0.2.1"), address("192.0.2.2")),
            None
        );
    }

    #[test]
    fn a_registration_is_attributed_to_the_extension_it_binds() {
        let attribution = directory()
            .attribute(&observed(
                &register("pbx.example.test", "202"),
                "198.51.100.77",
                "192.0.2.1",
            ))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(OURS));
        assert_eq!(attribution.extension.as_deref(), Some("202"));
        assert_eq!(attribution.trunk, None);
    }

    /// The domain names the organisation even when the number it names is not one of its extensions:
    /// an attempt on its own realm is its business. The peer stays unnamed, because there is none.
    #[test]
    fn a_registration_for_a_number_the_organisation_does_not_have_is_still_its_domain() {
        let attribution = directory()
            .attribute(&observed(
                &register("pbx.example.test", "999"),
                "198.51.100.77",
                "192.0.2.1",
            ))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(OURS));
        assert_eq!(attribution.extension, None);
        assert_eq!(attribution.trunk, None);
    }

    /// The case the deployment actually sees: a scan on the public SIP port, addressed to the server's
    /// own address, from nobody. It belongs to no organisation and must stay with the operator.
    #[test]
    fn a_strangers_scan_belongs_to_nobody() {
        let scan = "OPTIONS sip:100@192.0.2.1 SIP/2.0\r\n\
                    Via: SIP/2.0/UDP 198.51.100.200:5060;branch=z9hG4bK1\r\n\
                    From: <sip:100@192.0.2.1>;tag=1\r\n\
                    To: <sip:100@192.0.2.1>\r\n\
                    Call-ID: scan-1\r\n\
                    CSeq: 1 OPTIONS\r\n\r\n";
        assert_eq!(
            directory().attribute(&observed(scan, "198.51.100.200", "192.0.2.1")),
            None
        );
    }

    /// The same shape as the scan above, but the extension it guesses exists under two organisations.
    /// Neither domain is named, so nothing resolves — and this is also why the extension alone is never
    /// enough: only a domain names the organisation.
    #[test]
    fn an_extension_number_without_a_domain_names_nobody() {
        let probe = "INVITE sip:201@192.0.2.1 SIP/2.0\r\n\
                     From: <sip:201@192.0.2.1>;tag=1\r\n\
                     To: <sip:201@192.0.2.1>\r\n\
                     Call-ID: probe-1\r\n\r\n";
        assert_eq!(
            directory().attribute(&observed(probe, "198.51.100.200", "192.0.2.1")),
            None
        );
    }

    /// Multi-tenant isolation: one organisation's domain with another's trunk address names both, so it
    /// resolves to neither rather than letting either read it.
    #[test]
    fn a_message_naming_two_organisations_is_attributed_to_neither() {
        let crafted = "REGISTER sip:pbx.example.test SIP/2.0\r\n\
                       From: \"202\" <sip:202@pbx.example.test>;tag=1\r\n\
                       To: \"202\" <sip:202@pbx.example.test>\r\n\
                       Call-ID: crafted-1\r\n\r\n";
        // 203.0.113.7 is inside the other organisation's trunk's declared source network.
        assert_eq!(
            directory().attribute(&observed(crafted, "203.0.113.7", "192.0.2.1")),
            None
        );
    }

    /// The same extension number exists under both organisations. Each domain resolves to its own, and
    /// neither can reach the other's.
    #[test]
    fn the_same_extension_number_under_two_domains_stays_with_its_own_organisation() {
        let directory = directory();
        let ours = directory
            .attribute(&observed(
                &register("pbx.example.test", "201"),
                "198.51.100.77",
                "192.0.2.1",
            ))
            .expect("attributed");
        let theirs = directory
            .attribute(&observed(
                &register("pbx.other.test", "201"),
                "198.51.100.78",
                "192.0.2.1",
            ))
            .expect("attributed");
        assert_eq!(ours.organisation, TenantId::new(OURS));
        assert_eq!(theirs.organisation, TenantId::new(THEIRS));
        assert_eq!(ours.extension.as_deref(), Some("201"));
        assert_eq!(theirs.extension.as_deref(), Some("201"));
    }

    /// A `From` may not name an extension: a stranger claiming to be 202 is not 202's traffic.
    #[test]
    fn a_sender_claiming_to_be_an_extension_is_not_attributed_to_it() {
        let spoofed = "INVITE sip:100@192.0.2.1 SIP/2.0\r\n\
                       From: \"202\" <sip:202@pbx.example.test>;tag=1\r\n\
                       To: <sip:100@192.0.2.1>\r\n\
                       Call-ID: spoofed-1\r\n\r\n";
        assert_eq!(
            directory().attribute(&observed(spoofed, "198.51.100.200", "192.0.2.1")),
            None
        );
    }

    #[test]
    fn a_keepalive_to_a_trunks_address_is_attributed_to_that_trunk() {
        let ping = "OPTIONS sip:198.51.100.9:5060 SIP/2.0\r\n\
                    From: <sip:pbx@198.51.100.9>;tag=1\r\n\
                    To: <sip:pbx@198.51.100.9>\r\n\
                    Call-ID: ping-1\r\n\r\n";
        let attribution = directory()
            .attribute(&observed(ping, "192.0.2.1", "198.51.100.9"))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(OURS));
        assert_eq!(attribution.trunk, Some(TrunkId::new(OUR_TRUNK)));
        assert_eq!(attribution.extension, None);
    }

    #[test]
    fn a_carrier_in_a_declared_source_network_is_attributed_to_its_trunk() {
        let ping = "OPTIONS sip:pbx@192.0.2.1:5060 SIP/2.0\r\n\
                    From: <sip:carrier@203.0.113.7>;tag=1\r\n\
                    To: <sip:pbx@192.0.2.1>\r\n\
                    Call-ID: ping-2\r\n\r\n";
        let attribution = directory()
            .attribute(&observed(ping, "203.0.113.7", "192.0.2.1"))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(THEIRS));
        assert_eq!(attribution.trunk, Some(TrunkId::new(THEIR_TRUNK)));
    }

    /// A trunk configured with a DNS name is named by that name in what siphon-pbx sends it, and its
    /// reply names it in `To` and `From` — the only place a response can, having no request URI.
    #[test]
    fn a_trunk_with_a_dns_name_is_named_by_its_host_in_both_directions() {
        let directory = directory();
        let sent = "REGISTER sip:sip.carrier.test:5060 SIP/2.0\r\n\
                    From: <sip:account@sip.carrier.test>;tag=reg-1\r\n\
                    To: <sip:account@sip.carrier.test>\r\n\
                    Call-ID: reg-1\r\n\r\n";
        let answered = "SIP/2.0 401 Unauthorized\r\n\
                        From: <sip:account@sip.carrier.test>;tag=reg-1\r\n\
                        To: <sip:account@sip.carrier.test>;tag=far\r\n\
                        Call-ID: reg-1\r\n\r\n";
        for (message, source, destination) in [
            (sent, "192.0.2.1", "198.51.100.250"),
            (answered, "198.51.100.250", "192.0.2.1"),
        ] {
            let attribution = directory
                .attribute(&observed(message, source, destination))
                .expect("attributed");
            assert_eq!(attribution.organisation, TenantId::new(THEIRS));
            assert_eq!(attribution.trunk, Some(TrunkId::new(THEIR_TRUNK)));
        }
    }

    /// A subscriber on the carrier is not the carrier: the host matches but the user part is neither
    /// absent nor the trunk's own account.
    #[test]
    fn an_address_on_a_trunks_host_that_is_not_the_trunks_account_names_no_trunk() {
        let probe = "OPTIONS sip:somebody@sip.carrier.test SIP/2.0\r\n\
                     From: <sip:somebody@sip.carrier.test>;tag=1\r\n\
                     To: <sip:somebody@sip.carrier.test>\r\n\
                     Call-ID: probe-2\r\n\r\n";
        assert_eq!(
            directory().attribute(&observed(probe, "198.51.100.200", "192.0.2.1")),
            None
        );
    }

    /// A call the carrier delivers to an extension names both its trunk and that extension, and both
    /// are kept: the same organisation, so there is nothing to choose between.
    #[test]
    fn a_call_from_a_trunk_to_an_extension_names_both() {
        let invite = "INVITE sip:202@pbx.example.test SIP/2.0\r\n\
                      From: <sip:15550123@198.51.100.9>;tag=1\r\n\
                      To: <sip:202@pbx.example.test>\r\n\
                      Call-ID: inbound-1\r\n\r\n";
        let attribution = directory()
            .attribute(&observed(invite, "198.51.100.9", "192.0.2.1"))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(OURS));
        assert_eq!(attribution.extension.as_deref(), Some("202"));
        assert_eq!(attribution.trunk, Some(TrunkId::new(OUR_TRUNK)));
    }

    /// An internal call names the extension it is addressed to. The caller is in `From`, which names no
    /// extension on purpose, so there is one answer rather than two.
    #[test]
    fn an_internal_call_is_attributed_to_the_extension_it_rings() {
        let invite = "INVITE sip:202@pbx.example.test SIP/2.0\r\n\
                      From: \"201\" <sip:201@pbx.example.test>;tag=1\r\n\
                      To: <sip:202@pbx.example.test>\r\n\
                      Call-ID: internal-1\r\n\r\n";
        let attribution = directory()
            .attribute(&observed(invite, "198.51.100.77", "192.0.2.1"))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(OURS));
        assert_eq!(attribution.extension.as_deref(), Some("202"));
    }

    /// Two extensions of the same organisation named as addresses resolve to the organisation but to
    /// neither extension: there is one column and no basis for choosing.
    #[test]
    fn two_extensions_named_as_addresses_leave_the_extension_unnamed() {
        let odd = "INVITE sip:201@pbx.example.test SIP/2.0\r\n\
                   From: <sip:15550123@198.51.100.9>;tag=1\r\n\
                   To: <sip:202@pbx.example.test>\r\n\
                   Call-ID: odd-1\r\n\r\n";
        let attribution = directory()
            .attribute(&observed(odd, "192.0.2.50", "192.0.2.1"))
            .expect("attributed");
        assert_eq!(attribution.organisation, TenantId::new(OURS));
        assert_eq!(attribution.extension, None);
    }

    /// A system with nothing configured yet attributes nothing, and says so without being walked.
    #[test]
    fn an_empty_directory_attributes_nothing() {
        let empty = Directory::default();
        assert!(empty.is_empty());
        assert!(!directory().is_empty());
        assert_eq!(
            empty.attribute(&observed(
                &register("pbx.example.test", "202"),
                "198.51.100.77",
                "192.0.2.1"
            )),
            None
        );
    }
}
