//! Trunks: the SIP connections an organisation's calls come in and go out through. A trunk knows
//! siphon-pbx either by the addresses it sends from (authentication by IP) or by a username and
//! password (digest), and siphon-pbx may register with a digest trunk.
//!
//! The password is write-only. It is sealed under the master key ([`crate::seal`]) with the table,
//! the column and the trunk's id bound to it, and a trunk as read back says only whether it has one.
//! The source networks decide which trunk, and so which organisation, a call from an address belongs
//! to, so no two of them overlap anywhere on the system. The database holds that rule; a clash with
//! another organisation's network is refused without saying anything about that organisation.
//!
//! Trunks are stored here only: siphon-sip does not use them until its configuration is rendered
//! from them.

use std::collections::BTreeSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::SystemTime;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row, Transaction};

use crate::audit::{self, Actor, SecretAuthority};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, is_exclusion_violation};
use crate::hostnames::Hostname;
use crate::seal::{self, Context, MasterKey, SealError};
use crate::{TenantId, TrunkId, clean_name, is_uuid, time, trunk_hosts};

/// The port a trunk is reached on unless given one (RFC 3261 section 19.1.2).
pub const DEFAULT_PORT: u16 = 5060;
/// The port a trunk is reached on over TLS unless given one.
pub const DEFAULT_TLS_PORT: u16 = 5061;
/// How often a registration may be renewed, in seconds.
pub const REGISTRATION_INTERVAL_SECS: std::ops::RangeInclusive<u32> = 60..=86_400;
/// How often a registration is renewed unless the trunk says otherwise, in seconds.
pub const DEFAULT_REGISTRATION_INTERVAL_SECS: u32 = 3600;
/// The longest username accepted.
const MAX_USERNAME: usize = 128;
/// The longest realm accepted.
const MAX_REALM: usize = 253;
/// The longest password accepted, in characters.
const MAX_PASSWORD_CHARS: usize = 256;
/// The widest source network, as its shortest prefix, for IPv4 and for IPv6. Networks are exclusive on
/// the whole system, so one organisation holding a wider one would keep every other out of it.
const SHORTEST_IPV4_PREFIX: u8 = 16;
const SHORTEST_IPV6_PREFIX: u8 = 32;
/// What siphon-sip expands in its configuration, where trunks are rendered: it reads every `${NAME}`
/// as an environment variable and has no escape.
const EXPANSION: &str = "${";
/// Where a trunk's password is sealed: the table and column, with the trunk's id as the row.
const SEALED_TABLE: &str = "trunks";
const SEALED_COLUMN: &str = "password";
/// IPv4 addresses written as IPv6. A network in it is refused, so an IPv4 source address is only
/// ever in an IPv4 network, where the database compares it with every other.
const IPV4_MAPPED: SourceNetwork = SourceNetwork {
    address: IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0, 0)),
    prefix: 96,
};

/// A setting that is one of a few words, the same word in the database and in JSON.
macro_rules! word_setting {
    ($(#[$meta:meta])* $name:ident, $what:literal {
        $($(#[$variant_meta:meta])* $variant:ident = $word:literal,)+
    }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$variant_meta])* #[serde(rename = $word)] $variant,)+
        }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word,)+
                }
            }

            pub(crate) fn from_stored(word: &str) -> Result<Self> {
                match word {
                    $($word => Ok(Self::$variant),)+
                    other => Err(Error::Corrupt {
                        what: "trunk",
                        reason: format!("{other:?} is not a {}", $what),
                    }),
                }
            }
        }
    };
}

word_setting!(
    /// Which calls a trunk carries.
    Direction, "direction" {
        Inbound = "inbound",
        Outbound = "outbound",
        Both = "both",
    }
);

word_setting!(
    /// What a trunk's SIP travels over.
    Transport, "transport" {
        Udp = "udp",
        Tcp = "tcp",
        Tls = "tls",
    }
);

word_setting!(
    /// How a trunk and siphon-pbx know each other.
    Authentication, "authentication" {
        /// By the addresses the trunk sends from: no username, password or realm.
        Ip = "ip",
        /// By a username and password (RFC 3261 section 22), with which siphon-pbx may register.
        Digest = "digest",
    }
);

word_setting!(
    /// What the carrier recognises a call this trunk places by, which is what the `From` user part of
    /// a call out carries.
    ///
    /// No carrier needs both, and which one a carrier needs is a property of that carrier: one looks
    /// its source up by that user and answers "no network found for src number" to an account name,
    /// another names its endpoint after the account and challenges the INVITE for ever when the user
    /// is anything else, however correct the digest is. The number to show the called party rides
    /// `P-Asserted-Identity` either way.
    Identification, "way a carrier recognises a trunk" {
        /// The number the flow chose to present.
        PresentedNumber = "number",
        /// The account the trunk authenticates as, which only a digest trunk has.
        TrunkAccount = "account",
    }
);

impl Default for Identification {
    /// The number, which is what every trunk presented before this was a setting.
    fn default() -> Self {
        Self::PresentedNumber
    }
}

word_setting!(
    /// Which headers a call diverted out through this trunk carries to say that it was diverted.
    ///
    /// `History-Info` is the standards-track one (RFC 7044) and `Diversion` the one most carriers
    /// actually parse (RFC 5806, informational and deprecated on paper). Sending both covers either
    /// kind of carrier, which is why it is the default — but a carrier that chokes on one of them is a
    /// real failure mode, and working around it must not need a new release, so which are sent is the
    /// trunk's own setting.
    ///
    /// It has no say over a divert to one of the organisation's own extensions: that goes through no
    /// trunk, and carries both so a desk phone can show who forwarded the call.
    DiversionHeaders, "set of diversion headers" {
        /// Both, which is what a carrier reading either of them needs.
        Both = "both",
        /// `History-Info` alone.
        HistoryInfo = "history_info",
        /// `Diversion` alone.
        Diversion = "diversion",
        /// Neither: the call goes out looking like an ordinary one.
        None = "none",
    }
);

impl Default for DiversionHeaders {
    /// Both, which is what the widest set of carriers reads.
    fn default() -> Self {
        Self::Both
    }
}

impl DiversionHeaders {
    /// Whether a call diverted out under this setting carries `History-Info`.
    pub fn sends_history_info(self) -> bool {
        matches!(self, Self::Both | Self::HistoryInfo)
    }

    /// Whether a call diverted out under this setting carries `Diversion`.
    pub fn sends_diversion(self) -> bool {
        matches!(self, Self::Both | Self::Diversion)
    }
}

word_setting!(
    /// What a call out over this trunk offers the carrier for its media.
    ///
    /// It is the trunk's own setting because it is a property of the carrier behind it, and because the
    /// alternative is what this replaced: the profile a call out was dialled with was chosen entirely by
    /// **who was calling**, so whether the carrier's leg was offered one transport or another fell out of
    /// the caller's NAT situation. Those are two different questions and one axis was deciding both.
    ///
    /// [`Self::FollowsSignalling`] is the default and is right for the overwhelming majority: a carrier
    /// reached over TLS has gone to the trouble of encrypting the signalling, and plaintext media beside
    /// an encrypted dialog is the arrangement nobody asks for on purpose. But **TLS is hop-by-hop and
    /// mandates nothing about the media** (RFC 3261 section 26.2.1 secures the signalling path, not the
    /// streams it describes), and a carrier that signals over TLS and takes plain RTP exists. Without a
    /// way to say so that carrier would be unreachable, which is why the inference is a default and not
    /// a rule.
    TrunkMedia, "trunk media setting" {
        /// From the trunk's signalling transport: SRTP over TLS, plain RTP over UDP or TCP.
        FollowsSignalling = "auto",
        /// Plain RTP, whatever the signalling runs over.
        Plain = "plain",
        /// SDES-SRTP, whatever the signalling runs over.
        Srtp = "srtp",
    }
);

impl Default for TrunkMedia {
    /// From the signalling transport, which for every trunk that existed before this was a setting is
    /// the plain RTP they were already being offered.
    fn default() -> Self {
        Self::FollowsSignalling
    }
}

impl TrunkMedia {
    /// What the carrier is actually offered, once the inference has been applied to `signalling`.
    ///
    /// Resolved here rather than where the profile is chosen so that one rule decides it: the renderer,
    /// the control adapter and the console would otherwise each hold their own copy of "TLS means SRTP",
    /// and the one that drifted would be the one nobody noticed.
    pub fn toward_the_carrier(self, signalling: Transport) -> CarrierMedia {
        match self {
            Self::Plain => CarrierMedia::Plain,
            Self::Srtp => CarrierMedia::Srtp,
            Self::FollowsSignalling => match signalling {
                Transport::Tls => CarrierMedia::Srtp,
                Transport::Udp | Transport::Tcp => CarrierMedia::Plain,
            },
        }
    }
}

/// What a call out actually offers the carrier, after [`TrunkMedia`]'s inference.
///
/// Deliberately a different type from [`TrunkMedia`]: that one has a third value meaning "work it out",
/// and nothing downstream of the resolution should have to consider it again. It is not stored, so it is
/// not a `word_setting!`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CarrierMedia {
    /// `RTP/AVP`: what every carrier leg was offered before this was a setting.
    Plain,
    /// `RTP/SAVP`, keyed with SDES.
    Srtp,
}

/// A trunk's password as submitted. It is never shown: its `Debug` says nothing of it, and it cannot
/// be serialized.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct Password(String);

impl Password {
    pub fn new(password: impl Into<String>) -> Self {
        Self(password.into())
    }

    /// The password, for the one place that seals it.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Password(..)")
    }
}

/// A network a trunk's calls come from: an address and a prefix length, with no bits set after the
/// prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceNetwork {
    address: IpAddr,
    prefix: u8,
}

impl SourceNetwork {
    /// A network in CIDR form, such as `198.51.100.0/24` or `2001:db8::/32`, or one address, which is
    /// the network of that address alone. A network with bits set after its prefix is refused rather
    /// than rounded down, since rounding would trust addresses nobody typed; the refusal names the
    /// network that was probably meant.
    pub fn parse(text: &str) -> Result<Self> {
        Self::parse_no_wider_than(text, SHORTEST_IPV4_PREFIX, SHORTEST_IPV6_PREFIX)
    }

    /// A network the **deployment** names rather than an organisation, such as the address ranges
    /// Microsoft Teams signals from (`config::TeamsConfig::signalling_networks`), which are `/14`s.
    ///
    /// The same form and the same refusals as [`SourceNetwork::parse`] but one: the `/16` and `/32` floor
    /// does not apply. That floor exists because a trunk's networks are exclusive across organisations, so
    /// one organisation holding a wide network would keep every other out of it; a network the operator
    /// configures for the whole machine is nobody's to be kept out of. A prefix of zero is still refused,
    /// because a network that holds every address trusts the whole internet.
    pub fn parse_deployment_network(text: &str) -> Result<Self> {
        Self::parse_no_wider_than(text, 1, 1)
    }

    fn parse_no_wider_than(text: &str, shortest_ipv4: u8, shortest_ipv6: u8) -> Result<Self> {
        let trimmed = text.trim();
        let refused = || {
            Error::Invalid(format!(
                "{trimmed:?} is not a network: give one such as 198.51.100.0/24 or 2001:db8::/32"
            ))
        };
        let (address, prefix) = match trimmed.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (trimmed, None),
        };
        let address: IpAddr = address.parse().map_err(|_| refused())?;
        let (longest, shortest, family) = match address {
            IpAddr::V4(_) => (32, shortest_ipv4, "IPv4"),
            IpAddr::V6(_) => (128, shortest_ipv6, "IPv6"),
        };
        let prefix = match prefix {
            None => longest,
            // Digits only: a prefix parsed as a number would also take "+24".
            Some(digits)
                if (1..=3).contains(&digits.len())
                    && digits.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                digits
                    .parse::<u8>()
                    .ok()
                    .filter(|prefix| *prefix <= longest)
                    .ok_or_else(refused)?
            }
            Some(_) => return Err(refused()),
        };
        if prefix < shortest {
            return Err(Error::Invalid(format!(
                "{trimmed} is too wide: an {family} source network is at most a /{shortest}, since no other organisation's trunk could have an address in it"
            )));
        }
        let network = Self {
            address: masked(address, prefix),
            prefix,
        };
        if network.address != address {
            return Err(Error::Invalid(format!(
                "{trimmed} has bits set after its /{prefix} prefix: the network is {network}"
            )));
        }
        if network.overlaps(&IPV4_MAPPED) {
            return Err(Error::Invalid(format!(
                "{trimmed} reaches into {IPV4_MAPPED}, where IPv4 addresses are written as IPv6: give an IPv4 network as IPv4"
            )));
        }
        Ok(network)
    }

    /// Whether an address is in this network. Comparing across families is always false: an IPv4
    /// address written as IPv6 cannot occur here, because such a network is refused when it is stored.
    pub fn contains(&self, address: IpAddr) -> bool {
        match (self.address, address) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                masked(address, self.prefix) == self.address
            }
            _ => false,
        }
    }

    /// A network written out in this crate's own source, such as the private ranges
    /// [`crate::voice_bots::PrivateNetworks`] is held to. Not a parser: the caller states a masked address
    /// and a prefix that fits its family, and a test beside each such constant proves it.
    pub(crate) const fn written_out(address: IpAddr, prefix: u8) -> Self {
        Self { address, prefix }
    }

    /// The prefix length: 24 for `198.51.100.0/24`.
    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// Whether this is an IPv4 network.
    pub fn is_ipv4(&self) -> bool {
        self.address.is_ipv4()
    }

    /// Whether every address in this network is also in `wider`: the same family, a prefix at least as
    /// long, and this network's first address inside `wider`.
    pub fn lies_within(&self, wider: &Self) -> bool {
        self.prefix >= wider.prefix && wider.contains(self.address)
    }

    /// Whether some address is in both networks.
    fn overlaps(&self, other: &Self) -> bool {
        let shorter = self.prefix.min(other.prefix);
        match (self.address, other.address) {
            (IpAddr::V4(_), IpAddr::V4(_)) | (IpAddr::V6(_), IpAddr::V6(_)) => {
                masked(self.address, shorter) == masked(other.address, shorter)
            }
            _ => false,
        }
    }
}

/// `address` with every bit after the first `prefix` cleared.
fn masked(address: IpAddr, prefix: u8) -> IpAddr {
    match address {
        IpAddr::V4(address) => {
            let mask = u32::MAX
                .checked_shl(32u32.saturating_sub(u32::from(prefix)))
                .unwrap_or(0);
            IpAddr::V4(Ipv4Addr::from(u32::from(address) & mask))
        }
        IpAddr::V6(address) => {
            let mask = u128::MAX
                .checked_shl(128u32.saturating_sub(u32::from(prefix)))
                .unwrap_or(0);
            IpAddr::V6(Ipv6Addr::from(u128::from(address) & mask))
        }
    }
}

impl fmt::Display for SourceNetwork {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}/{}", self.address, self.prefix)
    }
}

impl Serialize for SourceNetwork {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// A trunk as read back: whether it has a password, never the password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Trunk {
    pub id: TrunkId,
    pub name: String,
    pub direction: Direction,
    pub host: Hostname,
    pub port: Option<u16>,
    pub transport: Transport,
    pub authentication: Authentication,
    /// What the carrier recognises a call out from this trunk by.
    pub carrier_identifies_us_by: Identification,
    /// Which headers a call diverted out through this trunk carries to say so.
    pub diversion_headers: DiversionHeaders,
    /// What a call out over this trunk offers the carrier for its media.
    pub media: TrunkMedia,
    pub username: Option<String>,
    pub has_password: bool,
    pub realm: Option<String>,
    pub registers: bool,
    pub registration_interval_secs: u32,
    /// The user part of the Contact siphon-pbx registers, unique on the whole system, so a call the
    /// trunk sends to it finds this trunk.
    pub contact_user: String,
    /// In order: IPv4 before IPv6, then by address.
    pub source_networks: Vec<SourceNetwork>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
    /// The node that registers it, when it registers and a node has taken it
    /// ([`crate::trunk_ownership`]).
    pub owner_node: Option<String>,
    /// The node taking it over from its owner, while a handoff is under way.
    pub handoff_node: Option<String>,
    /// The node it is pinned to: that node registers it whenever it is running.
    pub preferred_node: Option<String>,
    /// Whether a call out through it leaves from the node that registers it ([`Self::owner_node`]), for a
    /// carrier that accepts a call only from the address that registered. A node that does not own it then
    /// sends the leg to the owner over the signed cluster hop ([`crate::cluster_hop`]).
    pub outbound_via_owner: bool,
    /// Whether a number shaped like one of the organisation's extensions, which no extension here answers,
    /// is sent out over this trunk, for linking to another phone system. Off, such a number is a wrong
    /// extension and never reaches the trunk.
    pub carries_extensions: bool,
    /// The number a call out over it shows when a flow's caller ID is "the trunk's own number": one of the
    /// numbers assigned to it ([`crate::numbers`]). None leaves the number to the carrier.
    pub presented_number: Option<String>,
    /// The SIP URI every request of the trunk is sent to, as [`crate::outbound_proxy`] normalises it, while
    /// [`Self::host`] stays the registrar and address-of-record domain. None sends them to the host.
    pub proxy: Option<String>,
    /// The user part of the address-of-record the trunk registers under, when it is not [`Self::username`]:
    /// the number the carrier knows the account by. None registers under the username.
    pub registration_user: Option<String>,
    /// The most calls, in and out together, the trunk carries at once ([`crate::trunk_slots`]). None is no
    /// limit.
    pub max_concurrent_calls: Option<u32>,
    /// The most new calls, in and out together, the trunk takes in any one second. None is no limit.
    pub max_calls_per_second: Option<u32>,
    /// The calls the trunk carries now, across every node, as its limits count them. None for a trunk with no
    /// limit, which counts nothing: a limit set while calls are up counts only the calls that start after it.
    pub calls_up: Option<u32>,
}

/// A trunk as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrunkSettings {
    pub name: String,
    pub direction: Direction,
    /// A DNS name or an IP address.
    pub host: String,
    /// If not given, found by DNS: SRV first, then the transport's default port ([`DEFAULT_PORT`], or
    /// [`DEFAULT_TLS_PORT`] over TLS). A port given turns SRV off (RFC 3263 section 4.2).
    #[serde(default)]
    pub port: Option<u16>,
    pub transport: Transport,
    pub authentication: Authentication,
    /// What the carrier recognises a call out from this trunk by. The presented number, as every
    /// trunk did before this was a setting, if not given.
    #[serde(default)]
    pub carrier_identifies_us_by: Identification,
    /// Which headers a call diverted out through this trunk carries to say that it was diverted. Both
    /// of them, as every trunk did before this was a setting, if not given.
    #[serde(default)]
    pub diversion_headers: DiversionHeaders,
    /// What a call out over this trunk offers the carrier for its media. From the signalling
    /// transport, as every trunk took before this was a setting, if not given.
    #[serde(default)]
    pub media: TrunkMedia,
    #[serde(default)]
    pub username: Option<String>,
    /// Write-only. On an update, none (or an empty one) keeps the stored password; authentication by
    /// IP clears it.
    #[serde(default)]
    pub password: Option<Password>,
    /// The realm to answer a challenge in; any the trunk challenges with, if not given.
    #[serde(default)]
    pub realm: Option<String>,
    #[serde(default)]
    pub registers: bool,
    /// [`DEFAULT_REGISTRATION_INTERVAL_SECS`] if not given.
    #[serde(default)]
    pub registration_interval_secs: Option<u32>,
    /// In CIDR form, or single addresses.
    #[serde(default)]
    pub source_networks: Vec<String>,
    /// The node a registering trunk is registered from whenever that node is running; any node, if not
    /// given. A node id ([`crate::instances::NodeId`]).
    #[serde(default)]
    pub preferred_node: Option<String>,
    /// Whether calls out leave from the node that registers the trunk, for a carrier that accepts a call
    /// only from the address that registered. Only a trunk that registers has such a node. On if not given
    /// for a trunk that registers (a registrar-bound carrier is why it registers), off for one that does
    /// not; an explicit false is honoured. See [`Self::via_owner`].
    #[serde(default)]
    pub outbound_via_owner: Option<bool>,
    /// Whether numbers shaped like extensions that no extension here answers go out over this trunk. Off if
    /// not given: they are refused as wrong extensions, as before this was a setting.
    #[serde(default)]
    pub carries_extensions: bool,
    /// An outbound proxy: a SIP URI such as `sip:sbc.example.com:5060;transport=udp` (`sips:` is TLS) that
    /// every request of the trunk is sent to, with [`Self::host`] still the registrar and address-of-record
    /// domain. For a carrier whose domain has no DNS record. The proxy's host is found by A/AAAA, never SRV, so
    /// a URI with no port is sent to the transport's default (5060, or 5061 over TLS): give a port when the
    /// carrier's is not that. None or empty if not given: requests go to the host.
    #[serde(default)]
    pub proxy: Option<String>,
    /// The registration number: the user part of the address-of-record the trunk registers under
    /// (`sip:<registration number>@<host>`, the To and From of its REGISTER and the key of its registration),
    /// for a carrier that wants a phone number there while the account [`Self::username`] is used only in the
    /// Digest `Authorization`. A SIP user part (RFC 3261 section 25.1): letters, digits, `-_.!~*'()&=+$,?/`
    /// and `%HH` escapes, so a leading `+` and digits are fine. None or empty if not given: the username is
    /// the user part, as before this was a setting. Only for a digest trunk.
    #[serde(default)]
    pub registration_user: Option<String>,
    /// The most calls, in and out together, the trunk carries at once: a call in past it is refused `503`, and
    /// a call out skips the trunk. From 1 to [`crate::trunk_slots::MAX_LIMIT`]; none if not given, no limit.
    #[serde(default)]
    pub max_concurrent_calls: Option<u32>,
    /// The most new calls, in and out together, the trunk takes in any one second, refused and skipped the same
    /// way. From 1 to [`crate::trunk_slots::MAX_LIMIT`]; none if not given, no limit.
    #[serde(default)]
    pub max_calls_per_second: Option<u32>,
}

impl TrunkSettings {
    /// What [`Self::outbound_via_owner`] comes to: as given, else on for a trunk that registers and off for
    /// one that does not (which has no owner node, so cannot be on).
    pub fn via_owner(&self) -> bool {
        self.outbound_via_owner.unwrap_or(self.registers)
    }
}

/// A host as typed: a DNS name or an IPv4 address, kept as [`Hostname`] keeps them, or an IPv6
/// address with or without its brackets, kept in brackets.
fn checked_host(text: &str) -> Result<Hostname> {
    let trimmed = text.trim();
    let bracketed = match trimmed.parse::<Ipv6Addr>() {
        Ok(address) => format!("[{address}]"),
        Err(_) => trimmed.to_owned(),
    };
    Hostname::parse(&bracketed).map_err(|_| {
        Error::Invalid(format!(
            "{trimmed:?} is not a host: give a DNS name or an IP address, and the port on its own"
        ))
    })
}

/// The port as given. None stays none: a SIP URI with no port is found by DNS, SRV first and the
/// transport's default port after (RFC 3263 section 4.2), and an explicit port turns SRV off.
fn checked_port(port: Option<u16>) -> Result<Option<u16>> {
    match port {
        Some(0) => Err(Error::Invalid(
            "a trunk's port is between 1 and 65535".to_owned(),
        )),
        other => Ok(other),
    }
}

/// The host part of a SIP URI for a trunk: the host alone when the trunk has no port, so the far end
/// is found by DNS SRV, else `host:port`. An IPv6 host is already bracketed as stored.
pub fn sip_authority(host: &str, port: Option<u16>) -> String {
    match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// The registration interval, or the default when none is given.
fn checked_registration_interval(secs: Option<u32>) -> Result<u32> {
    let secs = secs.unwrap_or(DEFAULT_REGISTRATION_INTERVAL_SECS);
    if REGISTRATION_INTERVAL_SECS.contains(&secs) {
        Ok(secs)
    } else {
        Err(Error::Invalid(format!(
            "a registration is renewed every {} to {} seconds",
            REGISTRATION_INTERVAL_SECS.start(),
            REGISTRATION_INTERVAL_SECS.end()
        )))
    }
}

/// Text as typed into an optional field: trimmed, and none if nothing is left.
fn filled(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

/// Whether `text` is printable ASCII a digest header can quote as it is: no double quote and no
/// backslash, and a space only if `spaces` allows one.
fn is_quotable(text: &str, spaces: bool) -> bool {
    text.bytes().all(|byte| match byte {
        b'"' | b'\\' => false,
        b' ' => spaces,
        _ => (b'!'..=b'~').contains(&byte),
    })
}

/// Refuse text holding [`EXPANSION`]. The message never repeats the text, so it serves for a password
/// too.
///
/// **The reason is now weaker than it reads.** A trunk's credentials are no longer rendered into
/// siphon-sip's configuration, where every `${NAME}` is expanded with no escape; they travel as JSON
/// over the provisioning routes, and siphon-sip expands nothing in a source's answer (`expand_env_vars`
/// is applied to the configuration file alone, read at v1.11.1). The refusal stays because migration
/// 0015's CHECK constraints refuse it for the username and the realm as well, so relaxing it is a
/// migration and its own decision, not a line removed here.
fn refuse_expansion(field: &str, text: &str) -> Result<()> {
    if text.contains(EXPANSION) {
        return Err(Error::Invalid(format!(
            "a trunk's {field} cannot contain {EXPANSION}: siphon-sip's configuration reads it as the start of an environment variable"
        )));
    }
    Ok(())
}

/// A username as typed; none if left blank. A digest username is sent quoted in the Authorization
/// header (`username-value`, RFC 3261 section 25.1), not in a URI, so a login such as user@domain is
/// one: printable ASCII without whitespace, a double quote or a backslash.
fn checked_username(text: Option<&str>) -> Result<Option<String>> {
    let Some(username) = filled(text) else {
        return Ok(None);
    };
    if !is_quotable(username, false) {
        return Err(Error::Invalid(format!(
            "{username:?} is not a username: use printable ASCII without spaces, double quotes or backslashes"
        )));
    }
    refuse_expansion("username", username)?;
    if username.len() > MAX_USERNAME {
        return Err(Error::Invalid(format!(
            "a trunk's username may have at most {MAX_USERNAME} characters"
        )));
    }
    Ok(Some(username.to_owned()))
}

/// A realm as typed; none if left blank. A digest challenge quotes it, so a quote or a backslash is
/// refused, as is anything but printable ASCII.
fn checked_realm(text: Option<&str>) -> Result<Option<String>> {
    let Some(realm) = filled(text) else {
        return Ok(None);
    };
    if !is_quotable(realm, true) {
        return Err(Error::Invalid(format!(
            "{realm:?} is not a realm: use printable ASCII without double quotes or backslashes"
        )));
    }
    refuse_expansion("realm", realm)?;
    if realm.len() > MAX_REALM {
        return Err(Error::Invalid(format!(
            "a trunk's realm may have at most {MAX_REALM} characters"
        )));
    }
    Ok(Some(realm.to_owned()))
}

/// A password as submitted; none if empty. No message names it.
fn checked_password(password: Option<&Password>) -> Result<Option<&Password>> {
    let Some(password) = password.filter(|password| !password.0.is_empty()) else {
        return Ok(None);
    };
    if password.0.chars().count() > MAX_PASSWORD_CHARS {
        return Err(Error::Invalid(format!(
            "a trunk's password may have at most {MAX_PASSWORD_CHARS} characters"
        )));
    }
    if password.0.chars().any(char::is_control) {
        return Err(Error::Invalid(
            "a trunk's password cannot hold control characters such as a line break".to_owned(),
        ));
    }
    refuse_expansion("password", &password.0)?;
    Ok(Some(password))
}

/// A trunk's networks, in order, refusing two that overlap: each address is in one network only.
fn checked_source_networks(texts: &[String]) -> Result<Vec<SourceNetwork>> {
    let mut networks = texts
        .iter()
        .map(|text| SourceNetwork::parse(text))
        .collect::<Result<Vec<_>>>()?;
    networks.sort();
    // In address order, a network that overlaps any later one overlaps the next: everything between
    // them starts inside it.
    for pair in networks.windows(2) {
        if let [first, second] = pair
            && first.overlaps(second)
        {
            return Err(Error::Invalid(format!(
                "{first} and {second} overlap: give each address in one network only"
            )));
        }
    }
    Ok(networks)
}

/// Settings that passed every check.
struct Checked<'a> {
    name: String,
    direction: Direction,
    host: Hostname,
    port: Option<i32>,
    transport: Transport,
    authentication: Authentication,
    carrier_identifies_us_by: Identification,
    diversion_headers: DiversionHeaders,
    media: TrunkMedia,
    username: Option<String>,
    password: Option<&'a Password>,
    realm: Option<String>,
    registers: bool,
    registration_interval_secs: i32,
    source_networks: Vec<String>,
    preferred_node: Option<String>,
    outbound_via_owner: bool,
    carries_extensions: bool,
    proxy: Option<String>,
    registration_user: Option<String>,
    max_concurrent_calls: Option<i32>,
    max_calls_per_second: Option<i32>,
}

/// Check every setting on its own, then that they fit together: a trunk by IP has no credentials and
/// so no account a carrier could recognise it by, a digest trunk has a username, and only a digest
/// trunk registers. Whether a digest trunk has a password depends on what is stored, so the caller
/// checks that.
fn checked(settings: &TrunkSettings) -> Result<Checked<'_>> {
    let name = clean_name("trunk", &settings.name)?;
    let host = checked_host(&settings.host)?;
    let port = checked_port(settings.port)?;
    let registration_interval_secs =
        checked_registration_interval(settings.registration_interval_secs)?;
    let username = checked_username(settings.username.as_deref())?;
    let password = checked_password(settings.password.as_ref())?;
    let realm = checked_realm(settings.realm.as_deref())?;
    let source_networks = checked_source_networks(&settings.source_networks)?;
    let preferred_node = checked_preferred_node(settings.preferred_node.as_deref())?;
    let proxy = crate::outbound_proxy::checked(settings.proxy.as_deref())?;
    let registration_user =
        crate::registration_user::checked(settings.registration_user.as_deref())?;
    let max_concurrent_calls = checked_limit("calls at once", settings.max_concurrent_calls)?;
    let max_calls_per_second = checked_limit("new calls a second", settings.max_calls_per_second)?;
    if preferred_node.is_some() && !settings.registers {
        return Err(Error::Invalid(
            "only a trunk that registers is registered from a node, so only one that registers can prefer one"
                .to_owned(),
        ));
    }
    if settings.outbound_via_owner == Some(true) && !settings.registers {
        return Err(Error::Invalid(
            "only a trunk that registers is registered from a node, so only one that registers can send its \
             calls out from that node"
                .to_owned(),
        ));
    }
    if settings.carries_extensions && settings.direction == Direction::Inbound {
        return Err(Error::Invalid(
            "a trunk that only takes calls in places none, so it cannot carry extension numbers out to \
             another phone system"
                .to_owned(),
        ));
    }
    match settings.authentication {
        Authentication::Ip if settings.registers => {
            return Err(Error::Invalid(
                "only a trunk with digest authentication registers: registering takes a username and password"
                    .to_owned(),
            ));
        }
        Authentication::Ip if username.is_some() || password.is_some() || realm.is_some() => {
            return Err(Error::Invalid(
                "a trunk authenticated by IP address has no username, password or realm".to_owned(),
            ));
        }
        // A trunk by IP does not register, so there is no address-of-record for a number to name. A
        // digest trunk keeps its number while it is set not to register: siphon-sip may still hold its
        // registration, and de-registering it looks the trunk up by this address-of-record.
        Authentication::Ip if registration_user.is_some() => {
            return Err(Error::Invalid(
                "a trunk authenticated by IP address does not register, so it has no registration number"
                    .to_owned(),
            ));
        }
        // There is no account to put in the `From` user of a call out, so the setting would be a
        // promise nothing could keep.
        Authentication::Ip if settings.carrier_identifies_us_by == Identification::TrunkAccount => {
            return Err(Error::Invalid(
                "a trunk authenticated by IP address has no account for the carrier to recognise it by: \
                 a call out presents the number instead"
                    .to_owned(),
            ));
        }
        Authentication::Digest if username.is_none() => {
            return Err(Error::Invalid(
                "a trunk with digest authentication needs a username".to_owned(),
            ));
        }
        Authentication::Ip | Authentication::Digest => {}
    }
    let out_of_range = || Error::Invalid("the setting is out of range".to_owned());
    Ok(Checked {
        name,
        direction: settings.direction,
        host,
        port: port.map(i32::from),
        transport: settings.transport,
        authentication: settings.authentication,
        carrier_identifies_us_by: settings.carrier_identifies_us_by,
        media: settings.media,
        diversion_headers: settings.diversion_headers,
        username,
        password,
        realm,
        registers: settings.registers,
        registration_interval_secs: i32::try_from(registration_interval_secs)
            .map_err(|_| out_of_range())?,
        source_networks: source_networks.iter().map(ToString::to_string).collect(),
        preferred_node,
        outbound_via_owner: settings.via_owner(),
        carries_extensions: settings.carries_extensions,
        proxy,
        registration_user,
        max_concurrent_calls,
        max_calls_per_second,
    })
}

/// A call limit as given: none for no limit, else from 1 to [`crate::trunk_slots::MAX_LIMIT`]. A limit of 0
/// would refuse every call, which is a trunk turned off, not a limit.
fn checked_limit(what: &str, limit: Option<u32>) -> Result<Option<i32>> {
    let Some(limit) = limit else {
        return Ok(None);
    };
    if !(1..=crate::trunk_slots::MAX_LIMIT).contains(&limit) {
        return Err(Error::Invalid(format!(
            "a trunk's limit of {what} is from 1 to {}, or none for no limit",
            crate::trunk_slots::MAX_LIMIT
        )));
    }
    i32::try_from(limit)
        .map(Some)
        .map_err(|_| Error::Invalid(format!("a trunk's limit of {what} is out of range")))
}

/// A preferred node as typed; none if left blank.
fn checked_preferred_node(text: Option<&str>) -> Result<Option<String>> {
    let Some(node) = filled(text) else {
        return Ok(None);
    };
    crate::instances::NodeId::parse(node)
        .map(|node| Some(node.as_str().to_owned()))
        .map_err(|error| Error::Invalid(format!("{node:?} is not a node id: {error}")))
}

fn needs_password() -> Error {
    Error::Invalid("a trunk with digest authentication needs a password".to_owned())
}

/// The key a digest trunk's password is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a trunk with digest authentication cannot be stored: its password is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal a trunk's password to its row.
fn seal_password(key: &MasterKey, id: &TrunkId, password: &Password) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        password.0.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

fn check_id(id: &TrunkId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("trunk"))
    }
}

/// Every column a [`Trunk`] is read from. The password itself is never selected. The networks are
/// ordered by the stored `cidr`, IPv4 before IPv6: a bare `network` in that ORDER BY would name the
/// text the subquery selects, and order them as strings.
fn columns() -> String {
    format!(
        "{COLUMNS}, trunks.max_concurrent_calls, trunks.max_calls_per_second, {}",
        crate::trunk_slots::calls_up("trunks")
    )
}

const COLUMNS: &str = "trunks.id::text, trunks.name, trunks.direction, trunks.host, trunks.port,
    trunks.transport, trunks.authentication, trunks.carrier_identifies_us_by,
    trunks.diversion_headers, trunks.media, trunks.username,
    trunks.password IS NOT NULL,
    trunks.realm, trunks.registers, trunks.registration_interval, trunks.contact_user,
    ARRAY(SELECT network::text FROM trunk_source_networks
          WHERE trunk_source_networks.tenant_id = trunks.tenant_id
            AND trunk_source_networks.trunk_id = trunks.id
          ORDER BY trunk_source_networks.network),
    trunks.created_at, trunks.updated_at, trunks.owner_node, trunks.handoff_node,
    trunks.preferred_node, trunks.outbound_via_owner, trunks.carries_extensions,
    trunks.presented_number, trunks.proxy, trunks.registration_user";

/// A stored call limit, which the column's own check keeps from 1 to [`crate::trunk_slots::MAX_LIMIT`].
fn limit_from(stored: Option<i32>, what: &str) -> Result<Option<u32>> {
    stored
        .map(u32::try_from)
        .transpose()
        .map_err(|_| Error::Corrupt {
            what: "trunk",
            reason: format!("its limit of {what} is out of range"),
        })
}

fn from_row(row: &Row) -> Result<Trunk> {
    let corrupt = |reason: String| Error::Corrupt {
        what: "trunk",
        reason,
    };
    Ok(Trunk {
        id: TrunkId::new(row.get::<_, String>(0)),
        name: row.get(1),
        direction: Direction::from_stored(row.get(2))?,
        host: Hostname::from_stored(row.get(3)),
        port: row
            .get::<_, Option<i32>>(4)
            .map(u16::try_from)
            .transpose()
            .map_err(|_| corrupt("the port is out of range".to_owned()))?,
        transport: Transport::from_stored(row.get(5))?,
        authentication: Authentication::from_stored(row.get(6))?,
        carrier_identifies_us_by: Identification::from_stored(row.get(7))?,
        diversion_headers: DiversionHeaders::from_stored(row.get(8))?,
        media: TrunkMedia::from_stored(row.get(9))?,
        username: row.get(10),
        has_password: row.get(11),
        realm: row.get(12),
        registers: row.get(13),
        registration_interval_secs: u32::try_from(row.get::<_, i32>(14))
            .map_err(|_| corrupt("the registration interval is out of range".to_owned()))?,
        contact_user: row.get(15),
        source_networks: row
            .get::<_, Vec<String>>(16)
            .iter()
            .map(|text| SourceNetwork::parse(text).map_err(|error| corrupt(error.to_string())))
            .collect::<Result<_>>()?,
        created_at: time::timestamp(row.get::<_, SystemTime>(17))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(18))?,
        owner_node: row.get(19),
        handoff_node: row.get(20),
        preferred_node: row.get(21),
        outbound_via_owner: row.get(22),
        carries_extensions: row.get(23),
        presented_number: row.get(24),
        proxy: row.get(25),
        registration_user: row.get(26),
        max_concurrent_calls: limit_from(row.get(27), "calls at once")?,
        max_calls_per_second: limit_from(row.get(28), "new calls a second")?,
        calls_up: row
            .get::<_, Option<i64>>(29)
            .map(u32::try_from)
            .transpose()
            .map_err(|_| corrupt("the calls up are out of range".to_owned()))?,
    })
}

pub(crate) async fn fetch(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &TrunkId,
) -> Result<Trunk> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {} FROM trunks
                 WHERE trunks.tenant_id = $1::text::uuid AND trunks.id = $2::text::uuid",
                columns()
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("trunk"))?;
    from_row(&row)
}

/// Give a trunk its source networks. The exclusion constraint decides whether one overlaps a network
/// already stored; only once it has refused is the network it overlaps looked up, to say which.
async fn add_source_networks(
    transaction: &mut Transaction<'_>,
    tenant: &TenantId,
    id: &TrunkId,
    networks: &[String],
) -> Result<()> {
    if networks.is_empty() {
        return Ok(());
    }
    let savepoint = transaction.savepoint("source_networks").await?;
    let added = savepoint
        .execute(
            "INSERT INTO trunk_source_networks (tenant_id, trunk_id, network)
             SELECT $1::text::uuid, $2::text::uuid, submitted::cidr FROM unnest($3::text[]) AS submitted",
            &[&tenant.as_str(), &id.as_str(), &networks],
        )
        .await;
    match added {
        Ok(_) => {
            savepoint.commit().await?;
            Ok(())
        }
        Err(error) if is_exclusion_violation(&error) => {
            savepoint.rollback().await?;
            Err(overlap(&*transaction, tenant, networks).await?)
        }
        Err(error) => Err(Error::Database(error)),
    }
}

/// The conflict for submitted networks that overlap one stored: naming that network and its trunk
/// when the trunk is the organisation's own, and nothing of it when it is another organisation's.
/// Another organisation's network and trunk name never leave the database.
async fn overlap(
    client: &impl GenericClient,
    tenant: &TenantId,
    networks: &[String],
) -> Result<Error> {
    let row = client
        .query_opt(
            "SELECT submitted,
                    CASE WHEN existing.tenant_id = $1::text::uuid THEN existing.network::text END,
                    CASE WHEN existing.tenant_id = $1::text::uuid THEN trunks.name END
             FROM unnest($2::text[]) AS submitted
             JOIN trunk_source_networks AS existing ON existing.network && submitted::cidr
             JOIN trunks ON trunks.tenant_id = existing.tenant_id AND trunks.id = existing.trunk_id
             ORDER BY existing.tenant_id = $1::text::uuid DESC
             LIMIT 1",
            &[&tenant.as_str(), &networks],
        )
        .await?;
    let Some(row) = row else {
        // What it overlapped was deleted in the meantime.
        return Ok(Error::Conflict(
            "a source network overlapped one in use on this system; try again".to_owned(),
        ));
    };
    let submitted: String = row.get(0);
    Ok(
        match (
            row.get::<_, Option<String>>(1),
            row.get::<_, Option<String>>(2),
        ) {
            (Some(network), Some(name)) => Error::Conflict(format!(
                "{submitted} overlaps {network}, a source network of the trunk \u{201c}{name}\u{201d}"
            )),
            _ => Error::Conflict(format!(
                "{submitted} overlaps a source network already in use on this system"
            )),
        },
    )
}

fn name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    conflict_on_duplicate(move || format!("a trunk named \u{201c}{name}\u{201d} already exists"))
}

/// The organisation's trunks, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Trunk>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {} FROM trunks WHERE trunks.tenant_id = $1::text::uuid
                 ORDER BY trunks.name",
                columns()
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// Whether any of the organisation's trunks is set to carry extension numbers to another phone system
/// ([`Trunk::carries_extensions`]).
pub async fn any_carries_extensions(database: &Database, tenant: &TenantId) -> Result<bool> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM trunks
                            WHERE tenant_id = $1::text::uuid AND carries_extensions)",
            &[&tenant.as_str()],
        )
        .await?;
    Ok(row.get(0))
}

/// One of the organisation's trunks.
pub async fn get(database: &Database, tenant: &TenantId, id: &TrunkId) -> Result<Trunk> {
    check_id(id)?;
    let connection = database.get().await?;
    fetch(&*connection, tenant, id).await
}

/// A registering trunk, with its password opened under the master key. Raw fields — forming the SIP
/// URIs (registrar, contact) is the SIP side's job, except the address-of-record, which
/// [`registration_aor`] forms.
///
/// Neither `Debug` nor `Serialize` is derived: this is the one struct in the crate that carries a
/// trunk password in the clear, so a derived `Debug` would put it in any log line that formatted the
/// struct, and a derived `Serialize` would put it in any response that returned one. The hand-written
/// `Debug` below redacts it; JSON is built field by field by the endpoint that serves siphon-sip.
#[derive(Clone, PartialEq, Eq)]
pub struct RegisteringTrunk {
    pub id: TrunkId,
    pub tenant: TenantId,
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub transport: Transport,
    pub username: String,
    pub password: String,
    pub realm: Option<String>,
    pub interval_secs: u32,
    pub contact_user: String,
    /// The proxy its REGISTERs are sent to ([`Trunk::proxy`]), none to send them to the host.
    pub proxy: Option<String>,
    /// The registration number ([`Trunk::registration_user`]), none to register under the username.
    pub registration_user: Option<String>,
    /// Whether the trunk is set to register. Always true for [`registering_served_by`]; a trunk found by
    /// [`registering_by_aor`] may have had registering turned off since siphon-sip registered it.
    pub registers: bool,
    /// How long siphon-sip may keep registering the trunk while this node's controller cannot be read,
    /// for the registrant source's `hold_secs` ([`crate::trunk_ownership::hold_secs`]). Set by
    /// [`registering_served_by`] only: a trunk found by [`registering_by_aor`] is one siphon-sip no
    /// longer serves, which has nothing to hold.
    pub hold_secs: Option<u32>,
}

impl std::fmt::Debug for RegisteringTrunk {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RegisteringTrunk")
            .field("id", &self.id)
            .field("tenant", &self.tenant)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("transport", &self.transport)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("realm", &self.realm)
            .field("interval_secs", &self.interval_secs)
            .field("contact_user", &self.contact_user)
            .field("proxy", &self.proxy)
            .field("registration_user", &self.registration_user)
            .field("registers", &self.registers)
            .field("hold_secs", &self.hold_secs)
            .finish()
    }
}

/// The address-of-record a registering trunk registers under.
///
/// The registration is keyed on it, and siphon-sip reports the registration's state back by it, which
/// [`crate::registrations`] matches to the trunk by its effective user and host. One function, so the AoR
/// served and the AoR matched cannot be spelled two ways.
///
/// The user part is the trunk's registration number ([`Trunk::registration_user`]) when it has one, else
/// its `username`. The Digest username never changes: it stays the account's.
///
/// The egress destination served to siphon-sip's gateway source no longer names it in `registers`: with
/// several nodes the registration lives in one of them only, so each destination carries its own
/// credential instead (`GatewayRow` in the API's internal routes).
pub fn registration_aor(username: &str, registration_user: Option<&str>, host: &str) -> String {
    format!("sip:{}@{host}", registration_user.unwrap_or(username))
}

/// The registering trunks `node` serves its siphon-sip: those it owns and those being handed to it
/// ([`crate::trunk_ownership`]), with their passwords opened under the master key. What
/// `/internal/registrants` answers on that node, so a trunk added, edited or deleted applies without
/// re-rendering siphon-sip's configuration and restarting it. Never exposed to a tenant.
///
/// Whether the owner's lease is still good is deliberately not asked of the list: a node whose beat is late
/// keeps serving what it owns until another node has actually taken it, rather than de-registering it for
/// the length of a slow beat and registering it again. It is asked of each row instead, as the row's
/// `hold_secs` ([`crate::trunk_ownership::hold_secs`]): how long siphon-sip may keep refreshing the trunk
/// if it can no longer read this list, which is what stops a node whose siphon-pbx died from taking the
/// trunk back from the node that took it over. Measured on the database's clock, as the lease is.
pub async fn registering_served_by(
    database: &Database,
    key: &MasterKey,
    node: &crate::instances::NodeId,
) -> Result<Vec<RegisteringTrunk>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT id::text, tenant_id::text, name, host, port, transport, username, realm,
                        registration_interval, contact_user, password, registers, proxy,
                        registration_user,
                        CASE WHEN owner_node = $1
                             THEN coalesce(extract(epoch FROM owner_expires_at - now()), 0)
                             ELSE least(coalesce(extract(epoch FROM handoff_started_at
                                                         + make_interval(secs => $2) - now()), 0),
                                        $3::float8)
                        END::float8
                 FROM trunks
                 WHERE {REGISTERING} AND (owner_node = $1 OR handoff_node = $1)
                 ORDER BY tenant_id, name"
            ),
            &[
                &node.as_str(),
                &crate::trunk_ownership::HANDOFF_WINDOW.as_secs_f64(),
                &crate::trunk_ownership::LEASE.as_secs_f64(),
            ],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let remaining: f64 = row.get(14);
            opened(row, key, Some(crate::trunk_ownership::hold_secs(remaining)))
        })
        .collect()
}

/// The one trunk whose [`registration_aor`] is `aor`, wherever it is owned and whether or not it is still
/// set to register, with its password opened under the master key. What `/internal/registrants/lookup`
/// answers: siphon-sip asks for the credentials of a registration it holds but no longer serves, to
/// de-register it.
///
/// The match is on the AoR exactly as [`registration_aor`] forms it (`sip:user@host`, user being the
/// registration number if the trunk has one, else its username; the host as
/// stored, which is lower case), compared in SQL as the same concatenation and then confirmed against
/// [`registration_aor`] itself, so a spelling that differs from the served one never matches. A username
/// may itself contain `@`, so the AoR is not taken apart.
///
/// Nothing guarantees an AoR names one trunk: no constraint spans the effective user and host, so two
/// organisations (or two trunks of one) may share it. The answer is then deterministic: a trunk set to
/// register first, then by organisation and name, which is the order of [`registering_served_by`], then
/// by id.
pub async fn registering_by_aor(
    database: &Database,
    key: &MasterKey,
    aor: &str,
) -> Result<Option<RegisteringTrunk>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT id::text, tenant_id::text, name, host, port, transport, username, realm,
                    registration_interval, contact_user, password, registers, proxy,
                    registration_user
             FROM trunks
             WHERE trunks.authentication = 'digest'
               AND trunks.username IS NOT NULL AND trunks.password IS NOT NULL
               AND 'sip:' || coalesce(trunks.registration_user, trunks.username) || '@' || trunks.host = $1
             ORDER BY trunks.registers DESC, tenant_id, name, id",
            &[&aor],
        )
        .await?;
    for row in &rows {
        let trunk = opened(row, key, None)?;
        if registration_aor(
            &trunk.username,
            trunk.registration_user.as_deref(),
            &trunk.host,
        ) == aor
        {
            return Ok(Some(trunk));
        }
    }
    Ok(None)
}

/// The SQL condition that the `trunks` row is a registering trunk: one that registers, with digest
/// credentials to register with. [`registering_served_by`] and [`crate::trunk_ownership`] both decide it
/// by this one rule.
pub(crate) const REGISTERING: &str = "trunks.registers = true AND trunks.authentication = 'digest'
     AND trunks.username IS NOT NULL AND trunks.password IS NOT NULL";

fn opened(row: &Row, key: &MasterKey, hold_secs: Option<u32>) -> Result<RegisteringTrunk> {
    let corrupt = |reason: String| Error::Corrupt {
        what: "trunk",
        reason,
    };
    let id = TrunkId::new(row.get::<_, String>(0));
    let sealed: Vec<u8> = row.get(10);
    let password = seal::open(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        &sealed,
    )
    .map_err(|error| corrupt(format!("its password will not open: {error}")))?;
    let password =
        String::from_utf8(password).map_err(|_| corrupt("its password is not text".to_owned()))?;
    Ok(RegisteringTrunk {
        tenant: TenantId::new(row.get::<_, String>(1)),
        name: row.get(2),
        host: row.get(3),
        port: row
            .get::<_, Option<i32>>(4)
            .map(u16::try_from)
            .transpose()
            .map_err(|_| corrupt("the port is out of range".to_owned()))?,
        transport: Transport::from_stored(row.get(5))?,
        username: row.get(6),
        realm: row.get(7),
        interval_secs: u32::try_from(row.get::<_, i32>(8))
            .map_err(|_| corrupt("the registration interval is out of range".to_owned()))?,
        contact_user: row.get(9),
        registers: row.get(11),
        proxy: row.get(12),
        registration_user: row.get(13),
        hold_secs,
        password,
        id,
    })
}

/// Every network a trunk of any organisation is configured at, as CIDRs, ordered and without
/// duplicates. Needs no master key: nothing here is sealed.
///
/// **What it is for.** siphon-sip's abuse controls ban a source that keeps failing, and a carrier is the
/// one peer that can never clear its own score: a successful digest resets it, and a trunk
/// authenticated by address never presents one — nor does a registering trunk, which authenticates to
/// *us* and not the other way round. Any signal that ever scores a trunk therefore accumulates with
/// nothing to reset it, and the ban costs every inbound call for its duration. A carrier is a peer the
/// operator chose, so it is exempted from those controls the way the fronting proxy is; this is the fact
/// that exemption is derived from, rather than a second list to keep in step.
///
/// **Only the networks [`crate::carrier_networks::exempt`] allows.** An organisation's network is exempted on
/// its own say-so only when it is narrow (an IPv4 `/24`, an IPv6 `/48` or longer); a wider one only within a
/// network the operator approved, since the exemption holds for every organisation on the machine.
///
/// **Two sources, both already stored.** The source networks an operator declared for the trunk, which
/// is what an address-authenticated trunk is identified by and so always has, and the trunk's `host`
/// where that host is an address rather than a name — the address siphon-pbx already sends this trunk's
/// SIP to, which covers a trunk configured by address with no source networks declared.
///
/// **A host that is a DNS name contributes nothing, deliberately.** There is no resolver here and
/// adding one would be worse than the gap: it would freeze one lookup into a file that outlives it, so a
/// carrier that moved would be exempt at its old address and banned at its new one, silently. Worse, an
/// address reassigned to somebody else would carry the exemption over to them. Such a trunk is exempt
/// only once its source networks are declared, which the trunk page already takes.
///
/// **[`peer_at`] does resolve a name, and the difference is the file.** That decision is made in this
/// process at the moment a call arrives, from an answer that is refreshed and that expires, so nothing
/// outlives its lookup. Whether a *rendered* exemption should be derived from a name at all is a separate
/// question, with the staleness objection above still against it, and it is deliberately left open here.
pub async fn peer_networks(database: &Database) -> Result<Vec<String>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT trunks.host,
                    ARRAY(SELECT network::text FROM trunk_source_networks
                          WHERE trunk_source_networks.tenant_id = trunks.tenant_id
                            AND trunk_source_networks.trunk_id = trunks.id
                          ORDER BY trunk_source_networks.network)
             FROM trunks
             ORDER BY trunks.tenant_id, trunks.name",
            &[],
        )
        .await?;
    drop(connection);
    let declared = rows
        .iter()
        .flat_map(|row| row.get::<_, Vec<String>>(1))
        .collect();
    let mut networks = crate::carrier_networks::exempt_only(database, declared).await?;
    for row in &rows {
        // A host written as an address is one address, which is always narrow enough.
        if let Some(network) = host_network(row.get::<_, &str>(0)) {
            networks.push(network);
        }
    }
    networks.sort();
    networks.dedup();
    Ok(networks)
}

/// Who the system has a relationship with at a source address, as far as its trunks go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerAt {
    /// A trunk some organisation configured there.
    Trunk { tenant: TenantId, trunk: TrunkId },
    /// No trunk is configured there, and enough is known to say so.
    Stranger,
    /// No trunk names the address outright and at least one trunk host named by DNS is not currently
    /// resolved, so a carrier cannot be ruled out. **The caller must treat this as a peer**: what reads
    /// this decides whether an unroutable call is answered or silently abandoned, and silencing a
    /// carrier costs inbound calling where refusing a stranger costs one response. The reason is carried
    /// so it can be logged where it will be read — out of the call's path, not once per probe.
    Unsettled(trunk_hosts::Unsettled),
}

/// The trunk whose calls come from `address`, when some organisation configured one there.
///
/// **Three sources, asked as one question.** A source network an operator declared for the trunk; the
/// trunk's `host` where that host is an address rather than a name — the address siphon-pbx already
/// sends this trunk's SIP to; and, for a host that is a name, the addresses that name was last resolved
/// to, learned out of the call path and passed in as `hosts` ([`crate::trunk_hosts`]). Networks cannot
/// overlap system-wide (`trunk_source_networks_exclusive`), so at most one trunk claims an address by
/// network; the first row is taken in the order trunks are listed either way, since the answer is
/// needed to tell a configured peer from a stranger rather than to route anything.
///
/// **Why a name is resolved for this and not for [`peer_networks`].** That one renders siphon-sip's
/// `trusted_cidrs`: bytes in a file that outlive the lookup, so a resolved address frozen into it would
/// still exempt whoever the address was reassigned to. This decision is made in this process at the
/// moment a call arrives, from an answer that is refreshed and that expires. A cached answer that is
/// refreshed is honest; one baked into a rendered config is not. So the `trusted_cidrs` gap stands, and
/// a carrier known only by a name is still exempt from siphon-sip's abuse controls only once its source
/// networks are declared.
///
/// **Nothing is resolved here.** The calls that reach this question are the sweep itself, so a lookup per
/// unroutable call would be a denial of service we inflict on ourselves. `hosts` is read from memory.
///
/// A name in the `From` is deliberately not consulted. A carrier's inbound INVITE carries the
/// *caller's* number there, not its own account, so [`crate::capture::attribution`]'s host-naming
/// rule does not match one anyway — and a header the sender writes is not a relationship.
pub async fn peer_at(
    database: &Database,
    hosts: &trunk_hosts::TrunkHosts,
    address: IpAddr,
    now: Timestamp,
) -> Result<PeerAt> {
    // The resolved hosts first: in memory, so a carrier that is known costs no round trip at all.
    let by_name = hosts.peer_at(address, now);
    if let trunk_hosts::HostPeer::Trunk { tenant, trunk } = by_name {
        return Ok(PeerAt::Trunk { tenant, trunk });
    }
    let host = match address {
        IpAddr::V4(address) => address.to_string(),
        // Stored in brackets, the one form `Hostname` keeps an IPv6 address in.
        IpAddr::V6(address) => format!("[{address}]"),
    };
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT trunks.tenant_id::text, trunks.id::text
             FROM trunks
             WHERE trunks.host = $1
                OR EXISTS (SELECT 1 FROM trunk_source_networks
                           WHERE trunk_source_networks.tenant_id = trunks.tenant_id
                             AND trunk_source_networks.trunk_id = trunks.id
                             AND trunk_source_networks.network >>= $2)
             ORDER BY trunks.tenant_id, trunks.name
             LIMIT 1",
            &[&host, &address],
        )
        .await?;
    if let Some(row) = row {
        return Ok(PeerAt::Trunk {
            tenant: TenantId::new(row.get::<_, &str>(0)),
            trunk: TrunkId::new(row.get::<_, &str>(1)),
        });
    }
    Ok(match by_name {
        // Ruled out by the database and by every name: nobody is there.
        trunk_hosts::HostPeer::NoTrunk => PeerAt::Stranger,
        trunk_hosts::HostPeer::Unsettled(why) => PeerAt::Unsettled(why),
        // Answered above, and the compiler is right to make us say so.
        trunk_hosts::HostPeer::Trunk { tenant, trunk } => PeerAt::Trunk { tenant, trunk },
    })
}

/// Whether every DNS-named trunk host was accounted for when an address was attributed to an organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Settledness {
    /// Every named host is resolved and current: no other organisation can be at the address by a name.
    Settled,
    /// At least one named host is not currently resolved, so another organisation's trunk could be at the
    /// address too. The owner is the only one *known* there, not the only one possible.
    Unsettled,
}

/// The one organisation with a trunk at an address, and how sure that is. See [`owner_at`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub tenant: TenantId,
    pub settledness: Settledness,
}

/// The organisation a call from `address` belongs to, when exactly one of them has a trunk there.
///
/// [`peer_at`] answers a different question — whether there is any relationship at all — and takes the
/// first trunk it finds, which is enough to tell a configured peer from a stranger and deliberately not
/// enough to route anything: two organisations may buy from one carrier, and then the address alone does
/// not say whose call it is. This answers the routing-grade question, and answers it only when there is
/// one answer.
///
/// **An unresolved name does not hide an address-known owner.** The address query always runs, so a trunk
/// known by an address literal or a source network is found whatever state DNS is in. What the unresolved
/// name changes is the *certainty*: the owner comes back [`Settledness::Unsettled`], because a named host
/// that did not resolve could turn out to be at this very address. The caller decides what an unsettled
/// owner may be given: the organisation's own numbers are safe (numbers are unique system-wide), ringing a
/// desk phone is not.
///
/// `None` is every other case, and every one of them is the safe direction: no trunk there, or more than
/// one organisation's trunk there. A call whose organisation cannot be settled is refused exactly as it
/// was before any of this existed, which costs one response; guessing an organisation would hand one
/// organisation's call to another's flow.
pub async fn owner_at(
    database: &Database,
    hosts: &trunk_hosts::TrunkHosts,
    address: IpAddr,
    now: Timestamp,
) -> Result<Option<Owner>> {
    let at = organisations_at(database, hosts, address, now).await?;
    let mut organisations = at.organisations.into_iter();
    Ok(match (organisations.next(), organisations.next()) {
        (Some(only), None) => Some(Owner {
            tenant: only,
            settledness: at.settledness,
        }),
        _ => None,
    })
}

/// Every organisation with a trunk at an address, and whether a DNS-named host elsewhere could add one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrganisationsAt {
    pub organisations: BTreeSet<TenantId>,
    pub settledness: Settledness,
}

/// Every organisation that has a trunk at `address`, by the three sources [`peer_at`] reads: a source
/// network, a host that is the address, and every name (a host, or a proxy) last resolved to it — all of
/// them, so a carrier several organisations buy from names every one of them.
///
/// [`owner_at`] is the case where this is exactly one organisation. Several is not an answer about the
/// address, but it is about a call: the dialled number belongs to one organisation system-wide, and a call
/// to it from an address where that organisation has a trunk is that organisation's call, whoever else
/// buys from the carrier.
pub async fn organisations_at(
    database: &Database,
    hosts: &trunk_hosts::TrunkHosts,
    address: IpAddr,
    now: Timestamp,
) -> Result<OrganisationsAt> {
    let mut organisations: BTreeSet<TenantId> = hosts
        .trunks_at(address)
        .into_iter()
        .map(|(tenant, _)| tenant)
        .collect();
    let settledness = match hosts.peer_at(address, now) {
        trunk_hosts::HostPeer::Trunk { .. } | trunk_hosts::HostPeer::NoTrunk => {
            Settledness::Settled
        }
        trunk_hosts::HostPeer::Unsettled(_) => Settledness::Unsettled,
    };
    let host = match address {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    };
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT DISTINCT trunks.tenant_id::text
             FROM trunks
             WHERE trunks.host = $1
                OR EXISTS (SELECT 1 FROM trunk_source_networks
                           WHERE trunk_source_networks.tenant_id = trunks.tenant_id
                             AND trunk_source_networks.trunk_id = trunks.id
                             AND trunk_source_networks.network >>= $2)",
            &[&host, &address],
        )
        .await?;
    for row in &rows {
        organisations.insert(TenantId::new(row.get::<_, &str>(0)));
    }
    Ok(OrganisationsAt {
        organisations,
        settledness,
    })
}

/// The one trunk of `tenant` a call from `address` came over, with its name, for telling a voice bot which
/// trunk delivered the call.
///
/// The same three sources [`peer_at`] reads, narrowed to this organisation's own trunks, and answered only
/// when they name exactly one: two of its trunks at one address say nothing about which carried this call.
/// While the DNS-named hosts are not all resolved, one of this organisation's trunks known by a name could be
/// a second at the address, so then the answer stands only for an organisation that has no trunk known by a
/// name. A trunk of another organisation is never the answer, so a bot cannot learn that another
/// organisation buys from the same carrier.
pub async fn of_organisation_at(
    database: &Database,
    hosts: &trunk_hosts::TrunkHosts,
    tenant: &TenantId,
    address: IpAddr,
    now: Timestamp,
) -> Result<Option<(TrunkId, String)>> {
    if !is_uuid(tenant.as_str()) {
        return Ok(None);
    }
    let mut trunks: BTreeSet<String> = hosts
        .trunks_at(address)
        .into_iter()
        .filter(|(owner, _)| owner == tenant)
        .map(|(_, trunk)| trunk.as_str().to_owned())
        .collect();
    let names_unsettled = matches!(
        hosts.peer_at(address, now),
        trunk_hosts::HostPeer::Unsettled(_)
    );
    let host = match address {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    };
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT trunks.id::text
             FROM trunks
             WHERE trunks.tenant_id = $3::text::uuid
               AND (trunks.host = $1
                    OR EXISTS (SELECT 1 FROM trunk_source_networks
                               WHERE trunk_source_networks.tenant_id = trunks.tenant_id
                                 AND trunk_source_networks.trunk_id = trunks.id
                                 AND trunk_source_networks.network >>= $2))
             LIMIT 2",
            &[&host, &address, &tenant.as_str()],
        )
        .await?;
    for row in &rows {
        trunks.insert(row.get::<_, String>(0));
    }
    if names_unsettled {
        // A trunk is known by a name when the host it is recognised by is one: its proxy's, where it has a
        // proxy, since that is what the sweep looks up for it.
        let known_by_a_name = connection
            .query(
                "SELECT host, proxy FROM trunks WHERE tenant_id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await?
            .iter()
            .any(|row| {
                let recognised_by = row
                    .get::<_, Option<&str>>(1)
                    .and_then(crate::outbound_proxy::host)
                    .unwrap_or_else(|| row.get::<_, String>(0));
                host_address(&recognised_by).is_none()
            });
        if known_by_a_name {
            return Ok(None);
        }
    }
    let mut trunks = trunks.into_iter();
    let (Some(only), None) = (trunks.next(), trunks.next()) else {
        return Ok(None);
    };
    Ok(connection
        .query_opt(
            "SELECT name FROM trunks WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &only],
        )
        .await?
        .map(|row| (TrunkId::new(only), row.get(0))))
}

/// The number a call stands for when its Request-URI user is the registration identity of the one trunk it
/// came over, and that trunk holds exactly one number: E.164, or `None`.
///
/// A carrier delivering to a registering trunk's contact often writes the registration's own identity there
/// (the registration number, else the username) and not a number that was dialled. When that identity is
/// `user`, **the trunk is exactly one trunk at `address`** (the three sources [`peer_at`] reads, whichever
/// organisation it belongs to) and **it has exactly one entry in the organisation's numbers, a single
/// number and not a block**, the call is to that number. Anything else is `None`, and every case of it is
/// the safe direction: a user that is not the identity, no trunk or two at the address with that identity,
/// a trunk with no numbers, several, or a block, and an address while a DNS-named host is unresolved (another
/// trunk with the same identity could be there). The call is then routed exactly as it was before this rule.
///
/// The number is read into E.164 by [`siphon_pbx_flow::numbers::delivered_e164`], the one reading of a number
/// a call delivers; no second normaliser.
pub async fn sole_number_of_registration_identity(
    database: &Database,
    hosts: &trunk_hosts::TrunkHosts,
    address: IpAddr,
    now: Timestamp,
    user: &str,
) -> Result<Option<String>> {
    if user.is_empty()
        || matches!(
            hosts.peer_at(address, now),
            trunk_hosts::HostPeer::Unsettled(_)
        )
    {
        return Ok(None);
    }
    let host = match address {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    };
    let connection = database.get().await?;
    let mut candidates: BTreeSet<String> = connection
        .query(
            "SELECT trunks.id::text
             FROM trunks
             WHERE coalesce(trunks.registration_user, trunks.username) = $3
               AND (trunks.host = $1
                    OR EXISTS (SELECT 1 FROM trunk_source_networks
                               WHERE trunk_source_networks.tenant_id = trunks.tenant_id
                                 AND trunk_source_networks.trunk_id = trunks.id
                                 AND trunk_source_networks.network >>= $2))",
            &[&host, &address, &user],
        )
        .await?
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect();
    for (_, named) in hosts.trunks_at(address) {
        if !is_uuid(named.as_str()) {
            continue;
        }
        if connection
            .query_opt(
                "SELECT 1 FROM trunks
                 WHERE id = $1::text::uuid AND coalesce(registration_user, username) = $2",
                &[&named.as_str(), &user],
            )
            .await?
            .is_some()
        {
            candidates.insert(named.as_str().to_owned());
        }
    }
    let mut candidates = candidates.into_iter();
    let (Some(trunk), None) = (candidates.next(), candidates.next()) else {
        return Ok(None);
    };
    let rows = connection
        .query(
            "SELECT lower(span)::text, (upper(span) - 1)::text FROM organisation_numbers
             WHERE trunk_id = $1::text::uuid LIMIT 2",
            &[&trunk],
        )
        .await?;
    let [row] = rows.as_slice() else {
        return Ok(None);
    };
    let (first, last) = (row.get::<_, String>(0), row.get::<_, String>(1));
    if first != last {
        return Ok(None);
    }
    Ok(siphon_pbx_flow::numbers::delivered_e164(
        None,
        &format!("+{first}"),
    ))
}

/// A trunk's host as an address, or `None` when it is a DNS name and so names no address here. IPv6 is
/// stored in brackets, which a parser does not take.
pub fn host_address(host: &str) -> Option<IpAddr> {
    let trimmed = host.trim();
    let unbracketed = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    unbracketed.parse().ok()
}

/// A host as the network holding that one address, or `None` when it names no address.
fn host_network(host: &str) -> Option<String> {
    match host_address(host)? {
        IpAddr::V4(address) => Some(format!("{address}/32")),
        IpAddr::V6(address) => Some(format!("{address}/128")),
    }
}

/// A trunk a call can be placed out through, as siphon-sip's gateway source needs it. The password is
/// opened here because siphon-sip answers the carrier's digest challenge with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundTrunk {
    pub id: TrunkId,
    pub tenant: TenantId,
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub transport: Transport,
    /// `None` for a trunk that authenticates by source address, which answers no challenge.
    pub username: Option<String>,
    pub password: Option<String>,
    /// The proxy a call out is sent to ([`Trunk::proxy`]), none to send it to the host.
    pub proxy: Option<String>,
}

/// The account a digest trunk answers its carrier's challenge with, opened for one call's legs.
///
/// Neither `Debug` nor `Serialize` is derived, for the reason [`RegisteringTrunk`] has none: this carries a
/// password in the clear. The hand-written `Debug` redacts it.
#[derive(Clone, PartialEq, Eq)]
pub struct DigestAccount {
    pub username: String,
    pub password: String,
    /// The realm the trunk answers a challenge in; none answers any.
    pub realm: Option<String>,
}

impl fmt::Debug for DigestAccount {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DigestAccount")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("realm", &self.realm)
            .finish()
    }
}

/// The digest account of one of the organisation's trunks, opened under the master key, for a call's legs to
/// answer the carrier's challenge with: the account of this trunk and no other trunk sharing its host.
///
/// `None` for a trunk that authenticates by source address, which answers no challenge and needs no key.
/// A digest trunk whose password will not open (no master key, a row that is unreadable) is an error and
/// never a leg without credentials: dialling it would be answered with another account or none.
pub async fn digest_account(
    database: &Database,
    tenant: &TenantId,
    id: &TrunkId,
    key: Option<&MasterKey>,
) -> Result<Option<DigestAccount>> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT authentication, username, password, realm FROM trunks
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("trunk"))?;
    let authentication = Authentication::from_stored(row.get::<_, String>(0).as_str())?;
    let (username, sealed, realm): (Option<String>, Option<Vec<u8>>, Option<String>) =
        (row.get(1), row.get(2), row.get(3));
    open_digest_account(authentication, id, username, sealed, realm, key)
}

/// [`digest_account`] once the row is read, apart from the database so each refusal is tested.
fn open_digest_account(
    authentication: Authentication,
    id: &TrunkId,
    username: Option<String>,
    sealed: Option<Vec<u8>>,
    realm: Option<String>,
    key: Option<&MasterKey>,
) -> Result<Option<DigestAccount>> {
    let corrupt = |reason: String| Error::Corrupt {
        what: "trunk",
        reason,
    };
    if authentication == Authentication::Ip {
        return Ok(None);
    }
    let key = key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so the password of a trunk with digest authentication cannot be opened for a call",
            environment::MASTER_KEY_FILE
        ))
    })?;
    let username = username.ok_or_else(|| corrupt("a digest trunk has no username".to_owned()))?;
    let sealed = sealed.ok_or_else(|| corrupt("a digest trunk has no password".to_owned()))?;
    let opened = seal::open(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        &sealed,
    )
    .map_err(|error| corrupt(format!("its password will not open: {error}")))?;
    let password =
        String::from_utf8(opened).map_err(|_| corrupt("its password is not text".to_owned()))?;
    Ok(Some(DigestAccount {
        username,
        password,
        realm,
    }))
}

/// Every organisation's trunks that can place a call out, with their passwords opened under the master
/// key. Served to siphon-sip's gateway source, so a trunk change applies without a restart. Never
/// exposed to a tenant.
pub async fn outbound(database: &Database, key: &MasterKey) -> Result<Vec<OutboundTrunk>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT id::text, tenant_id::text, name, host, port, transport, username, password, proxy
             FROM trunks
             WHERE direction IN ('outbound', 'both')
             ORDER BY tenant_id, name",
            &[],
        )
        .await?;
    rows.iter().map(|row| opened_outbound(row, key)).collect()
}

fn opened_outbound(row: &Row, key: &MasterKey) -> Result<OutboundTrunk> {
    let corrupt = |reason: String| Error::Corrupt {
        what: "trunk",
        reason,
    };
    let id = TrunkId::new(row.get::<_, String>(0));
    let username: Option<String> = row.get(6);
    let sealed: Option<Vec<u8>> = row.get(7);
    let password = match sealed {
        Some(sealed) => {
            let opened = seal::open(
                key,
                &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
                &sealed,
            )
            .map_err(|error| corrupt(format!("its password will not open: {error}")))?;
            Some(
                String::from_utf8(opened)
                    .map_err(|_| corrupt("its password is not text".to_owned()))?,
            )
        }
        None => None,
    };
    Ok(OutboundTrunk {
        tenant: TenantId::new(row.get::<_, String>(1)),
        name: row.get(2),
        port: row
            .get::<_, Option<i32>>(4)
            .map(u16::try_from)
            .transpose()
            .map_err(|_| corrupt("the port is out of range".to_owned()))?,
        transport: Transport::from_stored(row.get(5))?,
        username,
        password,
        proxy: row.get(8),
        host: row.get(3),
        id,
    })
}

/// Create a trunk. A digest trunk needs a password and the master key to seal it under, and
/// `secrets` must allow setting one.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &TrunkSettings,
) -> Result<Trunk> {
    let checked = checked(settings)?;
    secrets.may_write("the trunk", false, checked.password.is_some(), false)?;
    let password = match checked.authentication {
        Authentication::Ip => None,
        Authentication::Digest => {
            let password = checked.password.ok_or_else(needs_password)?;
            Some((sealing_key(key)?, password))
        }
    };
    let mut connection = database.get().await?;
    let mut transaction = connection.transaction().await?;
    // The id comes first: the password is sealed to the row it is stored in.
    let id = TrunkId::new(
        transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get::<_, String>(0),
    );
    let sealed = password
        .map(|(key, password)| seal_password(key, &id, password))
        .transpose()?;
    transaction
        .execute(
            "INSERT INTO trunks (id, tenant_id, name, direction, host, port, transport,
                                 authentication, carrier_identifies_us_by, diversion_headers,
                                 media, username, password, realm, registers, registration_interval,
                                 preferred_node, outbound_via_owner, carries_extensions, proxy,
                                 registration_user, max_concurrent_calls, max_calls_per_second)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13,
                     $14, $15, $16, $17, $18, $19, $20, $21, $22, $23)",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &checked.name,
                &checked.direction.as_str(),
                &checked.host.as_str(),
                &checked.port,
                &checked.transport.as_str(),
                &checked.authentication.as_str(),
                &checked.carrier_identifies_us_by.as_str(),
                &checked.diversion_headers.as_str(),
                &checked.media.as_str(),
                &checked.username,
                &sealed,
                &checked.realm,
                &checked.registers,
                &checked.registration_interval_secs,
                &checked.preferred_node,
                &checked.outbound_via_owner,
                &checked.carries_extensions,
                &checked.proxy,
                &checked.registration_user,
                &checked.max_concurrent_calls,
                &checked.max_calls_per_second,
            ],
        )
        .await
        .map_err(name_taken(&checked.name))?;
    add_source_networks(&mut transaction, tenant, &id, &checked.source_networks).await?;
    let trunk = fetch(&transaction, tenant, &id).await?;
    audit::record(&transaction, Some(tenant), by, "trunk.created", &trunk.name).await?;
    transaction.commit().await?;
    Ok(trunk)
}

/// Change a trunk. A digest trunk given no password keeps the one stored; a trunk switched to
/// authentication by IP loses it. `secrets` decides what may be done to one that holds a password: see
/// [`SecretAuthority`].
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    id: &TrunkId,
    settings: &TrunkSettings,
) -> Result<Trunk> {
    check_id(id)?;
    let checked = checked(settings)?;
    let key = match checked.authentication {
        Authentication::Ip => None,
        Authentication::Digest => Some(sealing_key(key)?),
    };
    let mut connection = database.get().await?;
    let mut transaction = connection.transaction().await?;
    let stored = transaction
        .query_opt(
            "SELECT password IS NOT NULL, host, port, transport, proxy, registration_user FROM trunks
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("trunk"))?;
    let has_password: bool = stored.get(0);
    // Its host, port, transport and proxy are where the password goes, and its registration number is the
    // address-of-record the carrier is asked to accept it for, so a change of any of them, or of
    // authentication to IP, which clears it, is a change to the secret like any other.
    let moves_it = checked.authentication == Authentication::Ip
        || stored.get::<_, String>(1) != checked.host.as_str()
        || stored.get::<_, Option<i32>>(2) != checked.port
        || stored.get::<_, String>(3) != checked.transport.as_str()
        || stored.get::<_, Option<String>>(4) != checked.proxy
        || stored.get::<_, Option<String>>(5) != checked.registration_user;
    secrets.may_write(
        "the trunk",
        has_password,
        checked.password.is_some(),
        has_password && moves_it,
    )?;
    // Whether the stored password stays, and what replaces it otherwise: a new one sealed, or none.
    let (keep, sealed) = match (key, checked.password) {
        (Some(key), Some(password)) => (false, Some(seal_password(key, id, password)?)),
        (Some(_), None) if has_password => (true, None),
        (Some(_), None) => return Err(needs_password()),
        (None, _) => (false, None),
    };
    transaction
        .execute(
            "UPDATE trunks SET name = $3, direction = $4, host = $5, port = $6, transport = $7,
                 authentication = $8, carrier_identifies_us_by = $9, diversion_headers = $10,
                 media = $11, username = $12,
                 password = CASE WHEN $13::boolean THEN password ELSE $14::bytea END,
                 realm = $15, registers = $16, registration_interval = $17, preferred_node = $18,
                 outbound_via_owner = $19, carries_extensions = $20, proxy = $21,
                 registration_user = $22, max_concurrent_calls = $23, max_calls_per_second = $24,
                 updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &checked.name,
                &checked.direction.as_str(),
                &checked.host.as_str(),
                &checked.port,
                &checked.transport.as_str(),
                &checked.authentication.as_str(),
                &checked.carrier_identifies_us_by.as_str(),
                &checked.diversion_headers.as_str(),
                &checked.media.as_str(),
                &checked.username,
                &keep,
                &sealed,
                &checked.realm,
                &checked.registers,
                &checked.registration_interval_secs,
                &checked.preferred_node,
                &checked.outbound_via_owner,
                &checked.carries_extensions,
                &checked.proxy,
                &checked.registration_user,
                &checked.max_concurrent_calls,
                &checked.max_calls_per_second,
            ],
        )
        .await
        .map_err(name_taken(&checked.name))?;
    transaction
        .execute(
            "DELETE FROM trunk_source_networks
             WHERE tenant_id = $1::text::uuid AND trunk_id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?;
    add_source_networks(&mut transaction, tenant, id, &checked.source_networks).await?;
    let trunk = fetch(&transaction, tenant, id).await?;
    audit::record(&transaction, Some(tenant), by, "trunk.updated", &trunk.name).await?;
    transaction.commit().await?;
    Ok(trunk)
}

/// What [`put_by_name`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// No trunk had the name, so one was created.
    Created,
    /// The organisation's trunk of that name was set to the settings.
    Updated,
}

/// The id of the organisation's trunk named `name`, if it has one. The name as [`clean_name`] keeps it.
async fn id_by_name(
    client: &impl GenericClient,
    tenant: &TenantId,
    name: &str,
) -> Result<Option<TrunkId>> {
    Ok(client
        .query_opt(
            "SELECT id::text FROM trunks WHERE tenant_id = $1::text::uuid AND name = $2",
            &[&tenant.as_str(), &name],
        )
        .await?
        .map(|row| TrunkId::new(row.get::<_, String>(0))))
}

/// Set the organisation's trunk named `name` to exactly `settings`: create it when there is none, change it
/// when there is. Idempotent by the name, which is unique per organisation, so a provisioning system that
/// repeats the request, or two that race, end with one trunk. It never renames: `settings.name` has to be
/// `name`, or the request is [`Error::Invalid`].
///
/// This is [`create`] and [`update`] composed, with their checks and their audit entries, not a second
/// write. The race is the unique constraint's to decide: a create that finds the name taken (another
/// request made it between the lookup and the insert) looks again and changes that trunk instead, so the
/// loser is an update and nothing is a 500.
pub async fn put_by_name(
    database: &Database,
    by: Actor<'_>,
    secrets: SecretAuthority,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    name: &str,
    settings: &TrunkSettings,
) -> Result<(Trunk, Written)> {
    let name = clean_name("trunk", name)?;
    if clean_name("trunk", &settings.name)? != name {
        return Err(Error::Invalid(format!(
            "the trunk in the body is named {:?}, not {name:?} as the address says: this address sets the trunk it names and never renames one",
            settings.name.trim()
        )));
    }
    // A create that loses a race, or a change that finds the trunk deleted, looks again once; losing twice
    // means the trunk was being made and deleted at the same moment, which is the caller's to repeat.
    for _ in 0..2 {
        let existing = {
            let connection = database.get().await?;
            id_by_name(&*connection, tenant, &name).await?
        };
        if let Some(id) = existing {
            match update(database, by, secrets, tenant, key, &id, settings).await {
                Ok(trunk) => return Ok((trunk, Written::Updated)),
                // Deleted between the lookup and the change: look again, which creates it.
                Err(Error::NotFound(_)) => continue,
                Err(error) => return Err(error),
            }
        }
        match create(database, by, secrets, tenant, key, settings).await {
            Ok(trunk) => return Ok((trunk, Written::Created)),
            Err(Error::Conflict(message)) => {
                let taken = {
                    let connection = database.get().await?;
                    id_by_name(&*connection, tenant, &name).await?
                };
                if taken.is_none() {
                    return Err(Error::Conflict(message));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::Conflict(format!(
        "a trunk named {name:?} was being created and deleted at the same time; send the request again"
    )))
}

/// Delete a trunk, and its source networks with it.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &TrunkId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM trunks WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("trunk"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "trunk.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The address-of-record is formed in one place because two consumers must spell it the same, and
    /// a difference between them is silent: the egress destination names it to borrow the
    /// registration's credential and to know whether the registration is up.
    #[test]
    fn the_address_of_record_is_the_username_at_the_carriers_host() {
        assert_eq!(
            registration_aor("office-pbx", None, "carrier.example"),
            "sip:office-pbx@carrier.example"
        );
        // A host written as an address, and one written as a bracketed IPv6 literal as the trunks table
        // keeps it, go in whole: a registrar URI takes either.
        assert_eq!(
            registration_aor("6001", None, "198.51.100.7"),
            "sip:6001@198.51.100.7"
        );
        assert_eq!(
            registration_aor("6001", None, "[2001:db8::1]"),
            "sip:6001@[2001:db8::1]"
        );
    }

    /// A registration number is the user part instead of the username, never beside it.
    #[test]
    fn the_address_of_record_uses_the_registration_number_when_there_is_one() {
        assert_eq!(
            registration_aor("office-pbx", Some("+15550123"), "carrier.invalid"),
            "sip:+15550123@carrier.invalid"
        );
        assert_eq!(
            registration_aor("office-pbx", None, "carrier.invalid"),
            "sip:office-pbx@carrier.invalid"
        );
    }

    /// The one struct in this crate that holds a trunk password in the clear must not print it. Break
    /// the hand-written `Debug` (or derive one instead) and this fails, which is the point of having it.
    #[test]
    fn a_registering_trunks_password_is_not_printed_by_its_debug() {
        let trunk = RegisteringTrunk {
            id: TrunkId::new("11111111-2222-3333-4444-555555555555".to_owned()),
            tenant: TenantId::new("66666666-7777-8888-9999-000000000000".to_owned()),
            name: "Carrier".to_owned(),
            host: "carrier.example".to_owned(),
            port: Some(5060),
            transport: Transport::Udp,
            username: "office-pbx".to_owned(),
            password: "correct horse battery staple".to_owned(),
            realm: Some("carrier.example".to_owned()),
            interval_secs: 3600,
            contact_user: "0123456789abcdef0123456789abcdef".to_owned(),
            proxy: None,
            registration_user: None,
            registers: true,
            hold_secs: Some(25),
        };
        let printed = format!("{trunk:?}");
        assert!(
            !printed.contains("correct horse battery staple"),
            "the password was printed: {printed}"
        );
        assert!(printed.contains("<redacted>"), "{printed}");
        // The positive control: everything else worth seeing in a log line is still there, so this is
        // redaction and not a Debug that prints nothing.
        assert!(printed.contains("office-pbx"), "{printed}");
        assert!(printed.contains("carrier.example"), "{printed}");
    }

    fn invalid_message<T: fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_trunk_reached_at_an_address_names_the_network_of_that_address_alone() {
        // What the abuse-control exemption is built from, so it must be the one address and not a
        // neighbourhood: a wider prefix would exempt hosts the operator never configured.
        assert_eq!(host_network("198.51.100.7"), Some("198.51.100.7/32".into()));
        assert_eq!(
            host_network("  198.51.100.7  "),
            Some("198.51.100.7/32".into())
        );
        // IPv6 is stored bracketed, and a parser does not take the brackets.
        assert_eq!(
            host_network("[2001:db8::1]"),
            Some("2001:db8::1/128".into())
        );
        assert_eq!(host_network("2001:db8::1"), Some("2001:db8::1/128".into()));
    }

    #[test]
    fn a_trunk_reached_by_name_names_no_network_rather_than_a_resolved_one() {
        // Deliberate: resolving here would freeze one lookup into a file that outlives it, so a carrier
        // that moved would be exempt at its old address and banned at its new one, with nothing said.
        assert_eq!(host_network("sip.example.com"), None);
        assert_eq!(host_network("carrier.example.test"), None);
        assert_eq!(host_network(""), None);
    }

    fn settings(authentication: Authentication) -> TrunkSettings {
        TrunkSettings {
            max_concurrent_calls: None,
            max_calls_per_second: None,
            preferred_node: None,
            outbound_via_owner: Some(false),
            carries_extensions: false,
            proxy: None,
            registration_user: None,
            name: "Carrier".to_owned(),
            direction: Direction::Both,
            host: "sip.example.com".to_owned(),
            port: None,
            transport: Transport::Udp,
            authentication,
            carrier_identifies_us_by: Identification::default(),
            diversion_headers: DiversionHeaders::default(),
            media: TrunkMedia::default(),
            username: None,
            password: None,
            realm: None,
            registers: false,
            registration_interval_secs: None,
            source_networks: Vec::new(),
        }
    }

    #[test]
    fn a_registering_trunk_sends_its_calls_out_from_its_owner_unless_told_not_to() {
        let digest = |registers, outbound_via_owner| TrunkSettings {
            username: Some("office-pbx".to_owned()),
            registers,
            outbound_via_owner,
            ..settings(Authentication::Digest)
        };
        let resolved =
            |settings: &TrunkSettings| checked(settings).expect("valid").outbound_via_owner;
        // Not given: on for a trunk that registers, because a registrar-bound carrier is why it registers.
        assert!(resolved(&digest(true, None)));
        // The control: not given on a trunk that does not register, which has no owner node, is off.
        assert!(!resolved(&digest(false, None)));
        // An explicit false is honoured on a registering trunk, and an explicit true still is.
        assert!(!resolved(&digest(true, Some(false))));
        assert!(resolved(&digest(true, Some(true))));
        // An explicit true on a trunk that does not register is still refused.
        assert!(checked(&digest(false, Some(true))).is_err());
        // Read from a request with the field left out, it is not given.
        let body = serde_json::json!({
            "name": "Carrier", "direction": "both", "host": "sip.example.com", "transport": "udp",
            "authentication": "digest", "username": "office-pbx", "registers": true,
        });
        let read: TrunkSettings = serde_json::from_value(body).expect("a trunk");
        assert_eq!(read.outbound_via_owner, None);
        assert!(read.via_owner());
    }

    #[test]
    fn the_media_a_carrier_is_offered_follows_its_signalling_unless_the_trunk_says_otherwise() {
        // TLS is hop-by-hop and says nothing about the streams its SDP describes, so the inference is a
        // default and the override is what makes a TLS carrier that takes plain RTP reachable at all.
        for (signalling, expected) in [
            (Transport::Tls, CarrierMedia::Srtp),
            (Transport::Udp, CarrierMedia::Plain),
            (Transport::Tcp, CarrierMedia::Plain),
        ] {
            assert_eq!(
                TrunkMedia::FollowsSignalling.toward_the_carrier(signalling),
                expected,
                "auto over {signalling:?}"
            );
        }
        // The override wins over the inference in both directions, which is the half that has to work
        // for the setting to be worth having.
        for signalling in [Transport::Tls, Transport::Udp, Transport::Tcp] {
            assert_eq!(
                TrunkMedia::Plain.toward_the_carrier(signalling),
                CarrierMedia::Plain,
                "plain over {signalling:?}"
            );
            assert_eq!(
                TrunkMedia::Srtp.toward_the_carrier(signalling),
                CarrierMedia::Srtp,
                "srtp over {signalling:?}"
            );
        }
        // Non-vacuity: the override has to be able to disagree with the inference, or a test of it
        // passes whether or not it is consulted. These two are the cases where it does.
        assert_ne!(
            TrunkMedia::Plain.toward_the_carrier(Transport::Tls),
            TrunkMedia::FollowsSignalling.toward_the_carrier(Transport::Tls),
            "on TLS, `plain` must differ from the inference or it changes nothing"
        );
        assert_ne!(
            TrunkMedia::Srtp.toward_the_carrier(Transport::Udp),
            TrunkMedia::FollowsSignalling.toward_the_carrier(Transport::Udp),
            "on UDP, `srtp` must differ from the inference or it changes nothing"
        );
    }

    #[test]
    fn a_trunk_says_nothing_about_its_media_and_gets_the_inference() {
        // The wire default. Every trunk that existed before this setting carried no `media` at all, so
        // the shape an older client still sends has to deserialize and has to mean "work it out".
        let parsed: TrunkSettings = serde_json::from_str(
            r#"{"name":"Carrier","direction":"both","host":"sip.example.com",
                "transport":"tls","authentication":"ip"}"#,
        )
        .expect("a trunk naming no media is still a trunk");
        assert_eq!(parsed.media, TrunkMedia::FollowsSignalling);
        assert_eq!(
            parsed.media.toward_the_carrier(parsed.transport),
            CarrierMedia::Srtp
        );
    }

    #[test]
    fn a_host_is_a_dns_name_or_an_ip_address_with_ipv6_in_brackets() {
        for (typed, kept) in [
            ("SIP.Example.com.", "sip.example.com"),
            (" carrier ", "carrier"),
            ("192.0.2.10", "192.0.2.10"),
            ("2001:DB8:0::10", "[2001:db8::10]"),
            ("[2001:db8::10]", "[2001:db8::10]"),
        ] {
            let host = checked_host(typed).unwrap_or_else(|error| panic!("{typed:?}: {error}"));
            assert_eq!(host.as_str(), kept);
        }
        for refused in [
            "",
            "sip.example.com:5060",
            "192.0.2.10:5060",
            "[2001:db8::10]:5060",
            "sip_trunk.example.com",
            "sip.example.com/trunk",
            "office@sip.example.com",
            "fe80::1%eth0",
            "192.0.2",
            "192.0.2.256",
        ] {
            assert!(checked_host(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn an_absent_port_stays_absent_so_dns_srv_applies_and_zero_is_refused() {
        assert_eq!(checked_port(None).expect("port"), None);
        assert_eq!(checked_port(Some(1)).expect("port"), Some(1));
        assert_eq!(checked_port(Some(5060)).expect("port"), Some(5060));
        assert_eq!(checked_port(Some(65535)).expect("port"), Some(65535));
        assert!(checked_port(Some(0)).is_err());
    }

    #[test]
    fn an_authority_carries_a_port_only_when_there_is_one() {
        assert_eq!(sip_authority("carrier.test", None), "carrier.test");
        assert_eq!(
            sip_authority("carrier.test", Some(5080)),
            "carrier.test:5080"
        );
        assert_eq!(sip_authority("192.0.2.10", None), "192.0.2.10");
        assert_eq!(sip_authority("192.0.2.10", Some(5060)), "192.0.2.10:5060");
        assert_eq!(sip_authority("[2001:db8::10]", None), "[2001:db8::10]");
        assert_eq!(
            sip_authority("[2001:db8::10]", Some(5061)),
            "[2001:db8::10]:5061"
        );
    }

    #[test]
    fn a_registration_is_renewed_every_minute_to_every_day_and_hourly_unless_told() {
        assert_eq!(checked_registration_interval(None).expect("default"), 3600);
        assert_eq!(checked_registration_interval(Some(60)).expect("minute"), 60);
        assert_eq!(
            checked_registration_interval(Some(86_400)).expect("day"),
            86_400
        );
        assert!(checked_registration_interval(Some(59)).is_err());
        assert!(checked_registration_interval(Some(86_401)).is_err());
        assert!(checked_registration_interval(Some(0)).is_err());
    }

    #[test]
    fn a_source_network_is_cidr_or_one_address_with_no_bits_after_its_prefix() {
        for (typed, kept) in [
            ("198.51.100.0/24", "198.51.100.0/24"),
            (" 203.0.113.7 ", "203.0.113.7/32"),
            ("203.0.113.7/32", "203.0.113.7/32"),
            ("198.51.0.0/16", "198.51.0.0/16"),
            ("2001:DB8::/32", "2001:db8::/32"),
            ("2001:db8:0:0::1", "2001:db8::1/128"),
            ("2001:db8:10::/048", "2001:db8:10::/48"),
        ] {
            let network =
                SourceNetwork::parse(typed).unwrap_or_else(|error| panic!("{typed:?}: {error}"));
            assert_eq!(network.to_string(), kept);
            assert_eq!(
                serde_json::to_string(&network).expect("json"),
                format!("\"{kept}\"")
            );
        }

        // Bits after the prefix are refused, not rounded away, and the refusal names the network.
        let message = invalid_message(SourceNetwork::parse("198.51.100.7/24"));
        assert!(message.contains("198.51.100.0/24"), "{message}");
        let message = invalid_message(SourceNetwork::parse("2001:db8::1/32"));
        assert!(message.contains("2001:db8::/32"), "{message}");

        // Nothing wider than a /16 or a /32: networks are exclusive on the whole system, so a wider one
        // would keep every other organisation out of it. The refusal says the limit.
        for (refused, limit) in [
            ("0.0.0.0/0", "at most a /16"),
            ("198.50.0.0/15", "at most a /16"),
            ("::/0", "at most a /32"),
            ("2001:db8::/31", "at most a /32"),
        ] {
            let message = invalid_message(SourceNetwork::parse(refused));
            assert!(message.contains(limit), "{refused}: {message}");
        }

        for refused in [
            "",
            "/24",
            "198.51.100.0/",
            "198.51.100.0/33",
            "198.51.100.0/+24",
            "198.51.100.0/-1",
            "198.51.100.0/0024",
            "198.51.100.0/24/1",
            "198.51.100/24",
            "2001:db8::/129",
            "[2001:db8::]/32",
            "2001:db8::%eth0/64",
            "sip.example.com/24",
            // An IPv4 network written as IPv6, and every network holding one.
            "::ffff:198.51.100.0/120",
            "::/32",
        ] {
            assert!(SourceNetwork::parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_deployment_network_may_be_wider_than_an_organisations_and_never_everything() {
        // Microsoft's published Teams signalling ranges are /14s and an IPv6 /40: wider than any trunk
        // network may be, and exactly what the deployment has to trust.
        for (typed, kept) in [
            ("52.112.0.0/14", "52.112.0.0/14"),
            ("52.120.0.0/14", "52.120.0.0/14"),
            ("2603:1063:400::/40", "2603:1063:400::/40"),
            ("203.0.113.7", "203.0.113.7/32"),
        ] {
            let network = SourceNetwork::parse_deployment_network(typed)
                .unwrap_or_else(|error| panic!("{typed:?}: {error}"));
            assert_eq!(network.to_string(), kept);
        }
        // The positive control above is the same text an organisation is refused.
        assert!(SourceNetwork::parse("52.112.0.0/14").is_err());
        // Every other refusal still holds: the whole internet, bits after the prefix, IPv4 as IPv6.
        for refused in [
            "0.0.0.0/0",
            "::/0",
            "52.112.0.1/14",
            "::ffff:198.51.100.0/120",
            "sip.example.com/14",
            "",
        ] {
            assert!(
                SourceNetwork::parse_deployment_network(refused).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn networks_overlap_when_one_holds_an_address_of_the_other() {
        let network = |text: &str| SourceNetwork::parse(text).expect("network");
        for (first, second) in [
            ("198.51.100.0/24", "198.51.100.0/24"),
            ("198.51.100.0/24", "198.51.100.128/25"),
            ("198.51.100.0/24", "198.51.100.255"),
            ("203.0.0.0/16", "203.0.113.0/24"),
            ("2001:db8::/32", "2001:db8:ffff::/48"),
        ] {
            assert!(
                network(first).overlaps(&network(second)),
                "{first} {second}"
            );
            assert!(
                network(second).overlaps(&network(first)),
                "{second} {first}"
            );
        }
        for (first, second) in [
            ("198.51.100.0/25", "198.51.100.128/25"),
            ("198.51.100.0/24", "203.0.113.0/24"),
            ("2001:db8::/32", "2001:db9::/32"),
            ("198.51.0.0/16", "2001:db8::/32"),
        ] {
            assert!(
                !network(first).overlaps(&network(second)),
                "{first} {second}"
            );
            assert!(
                !network(second).overlaps(&network(first)),
                "{second} {first}"
            );
        }
    }

    #[test]
    fn the_networks_of_one_trunk_do_not_overlap_each_other() {
        let texts = |texts: &[&str]| -> Vec<String> {
            texts.iter().map(|text| (*text).to_owned()).collect()
        };
        let networks =
            checked_source_networks(&texts(&["2001:db8::/32", "203.0.113.0/24", "192.0.2.0/24"]))
                .expect("networks");
        let kept: Vec<String> = networks.iter().map(ToString::to_string).collect();
        assert_eq!(
            kept,
            vec!["192.0.2.0/24", "203.0.113.0/24", "2001:db8::/32"]
        );

        let message = invalid_message(checked_source_networks(&texts(&[
            "203.0.113.64/26",
            "192.0.2.0/24",
            "203.0.113.0/24",
        ])));
        assert!(
            message.contains("203.0.113.0/24") && message.contains("203.0.113.64/26"),
            "{message}"
        );
        // A network further on than the next one still counts.
        assert!(
            checked_source_networks(&texts(&[
                "198.51.100.0/24",
                "198.51.100.0/26",
                "198.51.100.200"
            ]))
            .is_err()
        );
        assert!(checked_source_networks(&texts(&["192.0.2.1", "192.0.2.1/32"])).is_err());
        assert!(checked_source_networks(&[]).expect("none").is_empty());
    }

    #[test]
    fn a_username_and_a_realm_are_printable_ascii_a_digest_header_can_quote() {
        // A digest username is sent quoted in the Authorization header, not in a URI, so a login such
        // as user@domain is a username.
        for (typed, kept) in [
            (" office-pbx ", "office-pbx"),
            ("office@pbx.example.com", "office@pbx.example.com"),
            ("trunk_7.main", "trunk_7.main"),
            ("office:pbx", "office:pbx"),
            ("a%2Fb%zz", "a%2Fb%zz"),
            (
                "x&y=z+1$,;?/!~*'(){}<>[]|^`#",
                "x&y=z+1$,;?/!~*'(){}<>[]|^`#",
            ),
        ] {
            assert_eq!(
                checked_username(Some(typed)).expect("username").as_deref(),
                Some(kept)
            );
        }
        assert_eq!(checked_username(None).expect("none"), None);
        assert_eq!(checked_username(Some("   ")).expect("blank"), None);
        let longest = "u".repeat(MAX_USERNAME);
        assert!(checked_username(Some(&longest)).is_ok());
        for refused in [
            "office pbx",
            "office\tpbx",
            "a\"b",
            "a\\b",
            "bü",
            &"u".repeat(MAX_USERNAME + 1),
        ] {
            assert!(checked_username(Some(refused)).is_err(), "{refused:?}");
        }

        for (typed, kept) in [
            (" sip.example.com ", "sip.example.com"),
            ("Office Realm", "Office Realm"),
            ("it's~{here}", "it's~{here}"),
        ] {
            assert_eq!(
                checked_realm(Some(typed)).expect("realm").as_deref(),
                Some(kept)
            );
        }
        assert_eq!(checked_realm(Some("")).expect("blank"), None);
        for refused in [
            "a\"b",
            "a\\b",
            "tab\there",
            "bü",
            &"r".repeat(MAX_REALM + 1),
        ] {
            assert!(checked_realm(Some(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn nothing_siphon_sips_configuration_would_expand_is_accepted() {
        // siphon-sip expands every ${NAME} in its configuration and has no escape. A trunk's
        // credentials no longer reach that file, so see `refuse_expansion` for why this still holds.
        for expanding in ["${HOME}", "office${", "a$${b}"] {
            let message = invalid_message(checked_username(Some(expanding)));
            assert!(message.contains("${"), "{message}");
            let message = invalid_message(checked_realm(Some(expanding)));
            assert!(message.contains("${"), "{message}");
        }
        let secret = "carrier ${SECRET} for the office";
        let message = invalid_message(checked_password(Some(&Password::new(secret))));
        assert!(message.contains("${"), "{message}");
        for part in [secret, "carrier", "SECRET", "office"] {
            assert!(!message.contains(part), "{part} in {message}");
        }

        // A dollar or a brace on its own is only a character.
        for harmless in ["$office{pbx}", "{$}", "$", "}$"] {
            assert!(checked_username(Some(harmless)).is_ok(), "{harmless:?}");
            assert!(checked_realm(Some(harmless)).is_ok(), "{harmless:?}");
            assert!(
                checked_password(Some(&Password::new(harmless))).is_ok(),
                "{harmless:?}"
            );
        }
        assert!(checked_realm(Some("$ {office}")).is_ok());
        assert!(checked_password(Some(&Password::new("$ {office}"))).is_ok());
    }

    #[test]
    fn a_trunk_by_ip_has_no_credentials_and_only_a_digest_trunk_registers() {
        assert!(checked(&settings(Authentication::Ip)).is_ok());
        let blank = TrunkSettings {
            username: Some(" ".to_owned()),
            password: Some(Password::new("")),
            realm: Some(String::new()),
            ..settings(Authentication::Ip)
        };
        assert!(checked(&blank).is_ok(), "blank fields are no credentials");
        for refused in [
            TrunkSettings {
                username: Some("office-pbx".to_owned()),
                ..settings(Authentication::Ip)
            },
            TrunkSettings {
                password: Some(Password::new("carrier secret")),
                ..settings(Authentication::Ip)
            },
            TrunkSettings {
                realm: Some("sip.example.com".to_owned()),
                ..settings(Authentication::Ip)
            },
            TrunkSettings {
                registers: true,
                ..settings(Authentication::Ip)
            },
            settings(Authentication::Digest),
            TrunkSettings {
                username: Some("  ".to_owned()),
                ..settings(Authentication::Digest)
            },
        ] {
            assert!(checked(&refused).is_err(), "{refused:?}");
        }
        let digest = TrunkSettings {
            username: Some("office-pbx".to_owned()),
            registers: true,
            ..settings(Authentication::Digest)
        };
        let checked = checked(&digest).expect("a digest trunk");
        assert!(
            checked.password.is_none(),
            "whether one is needed is the caller's to say"
        );
        assert_eq!(checked.port, None);
        assert_eq!(checked.registration_interval_secs, 3600);
    }

    #[test]
    fn a_carrier_recognises_us_by_the_number_unless_the_trunk_says_its_account() {
        // Every trunk presented the number before this was a setting, so that is what settings
        // saying nothing mean.
        let unsaid: TrunkSettings = serde_json::from_value(serde_json::json!({
            "name": "Carrier",
            "direction": "both",
            "host": "sip.example.com",
            "transport": "udp",
            "authentication": "ip"
        }))
        .expect("settings");
        assert_eq!(
            unsaid.carrier_identifies_us_by,
            Identification::PresentedNumber
        );
        assert_eq!(
            checked(&unsaid)
                .expect("a trunk by address")
                .carrier_identifies_us_by,
            Identification::PresentedNumber
        );

        // The words the database and the API both use, and nothing else.
        assert_eq!(Identification::PresentedNumber.as_str(), "number");
        assert_eq!(Identification::TrunkAccount.as_str(), "account");
        assert_eq!(
            serde_json::to_value(Identification::TrunkAccount).expect("json"),
            serde_json::json!("account")
        );
        assert_eq!(
            Identification::from_stored("account").expect("stored"),
            Identification::TrunkAccount
        );
        assert!(matches!(
            Identification::from_stored("the account"),
            Err(Error::Corrupt { what: "trunk", .. })
        ));

        // A digest trunk may be recognised either way.
        let digest = TrunkSettings {
            username: Some("office-pbx".to_owned()),
            carrier_identifies_us_by: Identification::TrunkAccount,
            ..settings(Authentication::Digest)
        };
        assert_eq!(
            checked(&digest)
                .expect("a digest trunk")
                .carrier_identifies_us_by,
            Identification::TrunkAccount
        );

        // A trunk authenticated by address has no account to be recognised by, so asking for one is
        // refused rather than quietly presenting nothing.
        let by_address = TrunkSettings {
            carrier_identifies_us_by: Identification::TrunkAccount,
            ..settings(Authentication::Ip)
        };
        match checked(&by_address) {
            Err(Error::Invalid(message)) => {
                assert!(message.contains("no account"), "{message}");
            }
            Err(other) => panic!("expected a refusal saying why, got {other}"),
            Ok(_) => panic!("a trunk by address has no account to be recognised by"),
        }
    }

    #[test]
    fn a_password_is_write_only_and_named_in_no_refusal() {
        let secret = "carrier secret for the office";
        let settings: TrunkSettings = serde_json::from_value(serde_json::json!({
            "name": "Registrar",
            "direction": "outbound",
            "host": "registrar.example.com",
            "transport": "tls",
            "authentication": "digest",
            "username": "office-pbx",
            "password": secret,
            "registers": true
        }))
        .expect("settings");
        assert_eq!(settings.password, Some(Password::new(secret)));
        assert!(!format!("{settings:?}").contains(secret));

        assert_eq!(
            checked_password(Some(&Password::new(""))).expect("empty"),
            None
        );
        let longest = Password::new("p".repeat(MAX_PASSWORD_CHARS));
        assert!(checked_password(Some(&longest)).is_ok());
        for refused in [
            format!("{secret}\n"),
            format!("{secret}\u{0}"),
            "p".repeat(MAX_PASSWORD_CHARS + 1),
        ] {
            let message = invalid_message(checked_password(Some(&Password::new(refused))));
            assert!(!message.contains(secret), "{message}");
        }
    }

    #[test]
    fn a_digest_trunk_without_a_master_key_is_refused_saying_so() {
        match sealing_key(None) {
            Err(Error::Conflict(message)) => {
                assert!(message.contains("master key"), "{message}");
                assert!(message.contains(environment::MASTER_KEY_FILE), "{message}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        let key = MasterKey::new([7; 32]);
        assert_eq!(sealing_key(Some(&key)).expect("key").id(), key.id());
    }

    fn sealed_for(key: &MasterKey, id: &TrunkId, password: &str) -> Vec<u8> {
        seal_password(key, id, &Password::new(password)).expect("sealed")
    }

    #[test]
    fn a_digest_trunks_account_opens_under_its_own_row_and_an_ip_trunk_has_none() {
        let key = MasterKey::new([7; 32]);
        let id = TrunkId::new("00000000-0000-4000-8000-00000000000a");
        let sealed = sealed_for(&key, &id, "first-secret");
        let account = open_digest_account(
            Authentication::Digest,
            &id,
            Some("+15550100".to_owned()),
            Some(sealed.clone()),
            Some("carrier.example".to_owned()),
            Some(&key),
        )
        .expect("opens")
        .expect("a digest trunk has an account");
        assert_eq!(account.username, "+15550100");
        assert_eq!(account.password, "first-secret");
        assert_eq!(account.realm.as_deref(), Some("carrier.example"));
        // The password is sealed to its row: the same bytes under another trunk's id do not open.
        let other = TrunkId::new("00000000-0000-4000-8000-00000000000b");
        assert!(matches!(
            open_digest_account(
                Authentication::Digest,
                &other,
                Some("+15550100".to_owned()),
                Some(sealed.clone()),
                None,
                Some(&key),
            ),
            Err(Error::Corrupt { .. })
        ));
        // An address trunk answers no challenge and needs no key.
        assert_eq!(
            open_digest_account(Authentication::Ip, &id, None, None, None, None).expect("ip"),
            None
        );
    }

    #[test]
    fn a_digest_account_that_cannot_be_opened_is_an_error_and_never_an_empty_account() {
        let key = MasterKey::new([7; 32]);
        let id = TrunkId::new("00000000-0000-4000-8000-00000000000a");
        let sealed = sealed_for(&key, &id, "secret");
        let open = |username: Option<&str>, sealed: Option<Vec<u8>>, key: Option<&MasterKey>| {
            open_digest_account(
                Authentication::Digest,
                &id,
                username.map(str::to_owned),
                sealed,
                None,
                key,
            )
        };
        assert!(
            open(Some("account"), Some(sealed.clone()), None).is_err(),
            "no master key"
        );
        assert!(
            open(Some("account"), None, Some(&key)).is_err(),
            "no password"
        );
        assert!(
            open(None, Some(sealed.clone()), Some(&key)).is_err(),
            "no username"
        );
        assert!(
            open(Some("account"), Some(vec![1, 2, 3]), Some(&key)).is_err(),
            "unreadable"
        );
        assert!(
            open(Some("account"), Some(sealed), Some(&key)).is_ok(),
            "the control"
        );
    }

    #[test]
    fn a_digest_accounts_debug_never_shows_the_password() {
        let account = DigestAccount {
            username: "account".to_owned(),
            password: "do-not-print".to_owned(),
            realm: None,
        };
        let rendered = format!("{account:?}");
        assert!(!rendered.contains("do-not-print"), "{rendered}");
        assert!(rendered.contains("account"), "{rendered}");
    }

    #[test]
    fn every_setting_word_reads_back_as_it_is_written() {
        for direction in [Direction::Inbound, Direction::Outbound, Direction::Both] {
            assert_eq!(
                Direction::from_stored(direction.as_str()).expect("word"),
                direction
            );
            assert_eq!(
                serde_json::to_string(&direction).expect("json"),
                format!("\"{}\"", direction.as_str())
            );
        }
        for transport in [Transport::Udp, Transport::Tcp, Transport::Tls] {
            assert_eq!(
                Transport::from_stored(transport.as_str()).expect("word"),
                transport
            );
        }
        for authentication in [Authentication::Ip, Authentication::Digest] {
            assert_eq!(
                Authentication::from_stored(authentication.as_str()).expect("word"),
                authentication
            );
        }
        for media in [
            TrunkMedia::FollowsSignalling,
            TrunkMedia::Plain,
            TrunkMedia::Srtp,
        ] {
            assert_eq!(
                TrunkMedia::from_stored(media.as_str()).expect("word"),
                media
            );
            assert_eq!(
                serde_json::to_string(&media).expect("json"),
                format!("\"{}\"", media.as_str())
            );
        }
        // The stored word for the default is `auto`, which the migration's CHECK also names: a rename
        // here without one there is a trunk that cannot be written.
        assert_eq!(TrunkMedia::default().as_str(), "auto");
        assert!(TrunkMedia::from_stored("dtls").is_err());
        assert_eq!(Direction::Both.as_str(), "both");
        assert_eq!(Transport::Tls.as_str(), "tls");
        assert_eq!(Authentication::Digest.as_str(), "digest");
        assert!(Direction::from_stored("sideways").is_err());
        assert!(Transport::from_stored("sctp").is_err());
        assert!(Authentication::from_stored("none").is_err());
    }
}
