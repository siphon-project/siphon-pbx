//! The deployment's own country and network rules: which countries and which autonomous systems may use any
//! of its sites (every organisation's web interface and the operator console), call it, and register a phone
//! to it. They are the operator's, and the same for everyone.
//!
//! **Where an address is placed comes from databases the operator provides.** `SIPHON_PBX_GEOIP_DIR` names a
//! directory that may hold `GeoLite2-Country.mmdb` and `GeoLite2-ASN.mmdb`, downloaded under the operator's
//! own MaxMind licence; siphon-pbx never downloads one. Each is read whole at start and read again whenever
//! the file changes ([`GeoDatabases::reload`], polled every [`RELOAD_INTERVAL`]). Every database is
//! `verify()`ed before it is used, because the reader indexes into the file without checking: a file that
//! does not load, does not verify, or is not the kind of database its name says is refused with an
//! `error!`, and the database loaded before it, if any, stays in use.
//!
//! [`decide`] is the whole meaning of the rules, and it is pure. Each dimension (country, network) is
//! decided on its own and both must allow:
//! - a deny entry that holds the address's place refuses it, whatever else the rules say;
//! - otherwise, a non-empty allow list admits only the places it names;
//! - an address the database cannot place is `UNK`, which a list may name like any other place.
//!
//! **A dimension whose database is not loaded has its rules ignored, which fails open.** Writing a rule
//! needs its database ([`set`] refuses one without it), but a database can disappear afterwards: its file
//! removed, its directory unmounted. Refusing every address then would lock everyone out, the operator
//! included, over a missing file; so the rules of that dimension are skipped, said loudly with a `warn!`
//! at most every [`IGNORED_WARNING_INTERVAL`], and shown as a banner in the console
//! ([`GeoStatus::ignored`]).
//!
//! **A write may not shut out the operator making it.** [`set`] decides the new rules against the
//! requester's own address and refuses with [`Error::WouldRefuseTheRequester`]. `siphon-pbx geo clear` is
//! the way back for an operator shut out some other way.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use maxminddb::{Reader, geoip2};
use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};

/// The country database's file name in the directory.
pub const COUNTRY_FILE: &str = "GeoLite2-Country.mmdb";
/// The network (ASN) database's file name in the directory.
pub const ASN_FILE: &str = "GeoLite2-ASN.mmdb";

/// How often the files are looked at for a change.
pub const RELOAD_INTERVAL: Duration = Duration::from_secs(30);

/// How long this process keeps the rules before reading them again. A write through this process forgets
/// them at once; one through another node counts here within this.
pub const CACHE_LIFETIME: Duration = Duration::from_secs(5);

/// How often the warning that rules are being ignored is repeated while they are.
pub const IGNORED_WARNING_INTERVAL: Duration = Duration::from_secs(60);

/// The most entries one list may hold.
pub const MAX_ENTRIES: usize = 500;

/// What the lists write for an address the database cannot place.
pub const UNKNOWN: &str = "UNK";

/// The largest file read as a database. GeoLite2-ASN is some ten megabytes and GeoLite2-Country some
/// five; a City database, which places countries too, is some seventy.
const MAX_DATABASE_BYTES: u64 = 256 * 1024 * 1024;

/// One of the two things an address is placed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Dimension {
    Country,
    Asn,
}

impl Dimension {
    fn as_str(self) -> &'static str {
        match self {
            Self::Country => "country",
            Self::Asn => "asn",
        }
    }

    /// What the dimension is called in a sentence.
    pub fn described(self) -> &'static str {
        match self {
            Self::Country => "country",
            Self::Asn => "network (ASN)",
        }
    }

    fn file(self) -> &'static str {
        match self {
            Self::Country => COUNTRY_FILE,
            Self::Asn => ASN_FILE,
        }
    }

    /// Whether a database of `database_type` places what this dimension needs. MaxMind's City databases
    /// carry the country too, and its ISP database the autonomous system.
    fn accepts(self, database_type: &str) -> bool {
        match self {
            Self::Country => database_type.contains("Country") || database_type.contains("City"),
            Self::Asn => database_type.contains("ASN") || database_type.contains("ISP"),
        }
    }
}

/// A country as a list names it: an ISO 3166 alpha-2 code, or `UNK`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Country {
    Code(String),
    Unknown,
}

impl Country {
    /// The country a database names, or `UNK` for anything that is not an alpha-2 code.
    fn placed(code: Option<&str>) -> Self {
        code.and_then(|code| Self::try_from(code.to_owned()).ok())
            .unwrap_or(Self::Unknown)
    }
}

impl TryFrom<String> for Country {
    type Error = String;

    fn try_from(text: String) -> std::result::Result<Self, String> {
        let upper = text.trim().to_ascii_uppercase();
        if upper == UNKNOWN {
            return Ok(Self::Unknown);
        }
        if upper.len() == 2 && upper.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return Ok(Self::Code(upper));
        }
        Err(format!(
            "{text:?} is not a country: give an ISO 3166 alpha-2 code such as NL, or {UNKNOWN} for an address no database can place"
        ))
    }
}

impl From<Country> for String {
    fn from(country: Country) -> Self {
        country.to_string()
    }
}

impl std::fmt::Display for Country {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Code(code) => formatter.write_str(code),
            Self::Unknown => formatter.write_str(UNKNOWN),
        }
    }
}

/// An autonomous system as a list names it: its number, or `UNK`. In JSON a number, or the string `UNK`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Asn {
    Number(u32),
    Unknown,
}

impl std::fmt::Display for Asn {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Number(number) => write!(formatter, "AS{number}"),
            Self::Unknown => formatter.write_str(UNKNOWN),
        }
    }
}

impl Serialize for Asn {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        match self {
            Self::Number(number) => serializer.serialize_u32(*number),
            Self::Unknown => serializer.serialize_str(UNKNOWN),
        }
    }
}

impl<'de> Deserialize<'de> for Asn {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Written {
            Number(u32),
            Text(String),
        }
        match Written::deserialize(deserializer)? {
            Written::Number(number) => Ok(Self::Number(number)),
            Written::Text(text) if text.trim().eq_ignore_ascii_case(UNKNOWN) => Ok(Self::Unknown),
            Written::Text(text) => Err(serde::de::Error::custom(format!(
                "{text:?} is not a network: give an autonomous system number such as 64496, or {UNKNOWN}"
            ))),
        }
    }
}

impl Asn {
    fn stored(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Unknown => UNKNOWN.to_owned(),
        }
    }

    fn parse_stored(text: &str) -> Result<Self> {
        if text == UNKNOWN {
            return Ok(Self::Unknown);
        }
        text.parse().map(Self::Number).map_err(|_| Error::Corrupt {
            what: "geo rule",
            reason: format!("{text} is not an autonomous system number"),
        })
    }
}

/// What one dimension allows and denies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, bound(deserialize = "T: Deserialize<'de>"))]
pub struct Lists<T> {
    #[serde(default)]
    pub allow: Vec<T>,
    #[serde(default)]
    pub deny: Vec<T>,
}

impl<T> Default for Lists<T> {
    fn default() -> Self {
        Self {
            allow: Vec::new(),
            deny: Vec::new(),
        }
    }
}

impl<T: PartialEq> Lists<T> {
    /// Whether the lists hold no entry, so decide nothing.
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }

    /// What the lists make of `place`: deny wins, a non-empty allow list admits only what it names.
    fn allows(&self, place: &T) -> bool {
        if self.deny.contains(place) {
            return false;
        }
        self.allow.is_empty() || self.allow.contains(place)
    }
}

/// The deployment's rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GeoRules {
    #[serde(default)]
    pub countries: Lists<Country>,
    #[serde(default)]
    pub asns: Lists<Asn>,
}

impl GeoRules {
    /// Whether there are no rules at all, which is every address allowed.
    pub fn is_empty(&self) -> bool {
        self.countries.is_empty() && self.asns.is_empty()
    }

    /// Whether `dimension` has any rule.
    pub fn has(&self, dimension: Dimension) -> bool {
        match dimension {
            Dimension::Country => !self.countries.is_empty(),
            Dimension::Asn => !self.asns.is_empty(),
        }
    }
}

/// Where an address is, as far as the loaded databases tell: `None` in a dimension whose database is not
/// loaded, so nothing is known of it there, and `Unknown` for an address the database cannot place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Placement {
    pub country: Option<Country>,
    pub asn: Option<Asn>,
}

impl Placement {
    /// What the log says of the address's country.
    pub fn country_text(&self) -> String {
        self.country
            .as_ref()
            .map_or_else(|| "no database".to_owned(), ToString::to_string)
    }

    /// What the log says of the address's network.
    pub fn asn_text(&self) -> String {
        self.asn
            .as_ref()
            .map_or_else(|| "no database".to_owned(), ToString::to_string)
    }
}

/// What the rules make of an address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    /// Refused by the rules of this dimension (the country's when both would refuse).
    Refused(Dimension),
}

/// What `rules` make of an address placed at `placement`, and which dimensions' rules were skipped because
/// their database is not loaded.
pub fn decide(rules: &GeoRules, placement: &Placement) -> (Verdict, Vec<Dimension>) {
    let mut ignored = Vec::new();
    let mut verdict = Verdict::Allowed;
    if !rules.countries.is_empty() {
        match &placement.country {
            None => ignored.push(Dimension::Country),
            Some(country) if !rules.countries.allows(country) => {
                verdict = Verdict::Refused(Dimension::Country);
            }
            Some(_) => {}
        }
    }
    if !rules.asns.is_empty() {
        match &placement.asn {
            None => ignored.push(Dimension::Asn),
            Some(asn) if !rules.asns.allows(asn) && verdict == Verdict::Allowed => {
                verdict = Verdict::Refused(Dimension::Asn);
            }
            Some(_) => {}
        }
    }
    (verdict, ignored)
}

/// What a database file was, once it loaded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Loaded {
    /// The type its metadata names, such as `GeoLite2-Country`.
    pub database_type: String,
    /// When it was built, in seconds since the Unix epoch, as its metadata says.
    pub build_epoch: u64,
}

/// What is known of one database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DatabaseState {
    /// Loaded and in use.
    Loaded(Loaded),
    /// No such file (or no directory configured), so this dimension's rules cannot be written and any that
    /// are stored are ignored.
    Absent,
    /// The file is there and was refused. `in_use` is the database loaded before it, which stays in use.
    Refused {
        reason: String,
        in_use: Option<Loaded>,
    },
}

/// The state of geo on this process, for the console.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GeoStatus {
    /// Whether a directory is configured at all (`SIPHON_PBX_GEOIP_DIR`).
    pub configured: bool,
    pub country: DatabaseState,
    pub asn: DatabaseState,
    pub rules: GeoRules,
    /// The dimensions whose rules are stored and skipped, because their database is not loaded.
    pub ignored: Vec<Dimension>,
}

/// The stamp a file is told changed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stamp {
    modified: Option<SystemTime>,
    length: u64,
    /// A file put in place by a rename (the safe way to replace one) is a new inode, whatever its time.
    inode: u64,
}

#[derive(Default)]
struct SlotState {
    reader: Option<Arc<Reader<Vec<u8>>>>,
    loaded: Option<Loaded>,
    refused: Option<String>,
    /// The file last looked at, loaded or refused: the same file is not read again until it changes.
    seen: Option<Stamp>,
}

struct Slot {
    dimension: Dimension,
    state: RwLock<SlotState>,
}

impl Slot {
    fn new(dimension: Dimension) -> Self {
        Self {
            dimension,
            state: RwLock::new(SlotState::default()),
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, SlotState> {
        self.state.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, SlotState> {
        self.state.write().unwrap_or_else(PoisonError::into_inner)
    }

    fn reader(&self) -> Option<Arc<Reader<Vec<u8>>>> {
        self.read().reader.clone()
    }

    fn state(&self) -> DatabaseState {
        let held = self.read();
        match (&held.refused, &held.loaded) {
            (Some(reason), in_use) => DatabaseState::Refused {
                reason: reason.clone(),
                in_use: in_use.clone(),
            },
            (None, Some(loaded)) => DatabaseState::Loaded(loaded.clone()),
            (None, None) => DatabaseState::Absent,
        }
    }

    /// Look at the file, and load it if it changed since it was last looked at.
    fn reload(&self, directory: &Path) {
        let path = directory.join(self.dimension.file());
        let stamp = match std::fs::metadata(&path) {
            Ok(metadata) => Stamp {
                modified: metadata.modified().ok(),
                length: metadata.len(),
                inode: std::os::unix::fs::MetadataExt::ino(&metadata),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let mut held = self.write();
                if held.reader.is_some() {
                    tracing::warn!(
                        path = %path.display(),
                        dimension = self.dimension.as_str(),
                        "the {} database has disappeared, so the deployment's {} rules are ignored until it is back",
                        self.dimension.described(),
                        self.dimension.described(),
                    );
                }
                *held = SlotState::default();
                return;
            }
            Err(error) => {
                let mut held = self.write();
                let reason = format!("cannot read {}: {error}", path.display());
                if held.refused.as_deref() != Some(reason.as_str()) {
                    tracing::error!(path = %path.display(), %error, "a geo database cannot be read; the one loaded before it, if any, stays in use");
                }
                held.refused = Some(reason);
                held.seen = None;
                return;
            }
        };
        if self.read().seen == Some(stamp) {
            return;
        }
        let outcome = load(&path, self.dimension);
        let mut held = self.write();
        held.seen = Some(stamp);
        match outcome {
            Ok((reader, loaded)) => {
                tracing::info!(
                    path = %path.display(),
                    database_type = loaded.database_type,
                    build_epoch = loaded.build_epoch,
                    "loaded a geo database"
                );
                held.reader = Some(Arc::new(reader));
                held.loaded = Some(loaded);
                held.refused = None;
            }
            Err(reason) => {
                tracing::error!(
                    path = %path.display(),
                    reason,
                    in_use = held.loaded.is_some(),
                    "refused a geo database; the one loaded before it, if any, stays in use"
                );
                held.refused = Some(reason);
            }
        }
    }

    #[cfg(test)]
    fn load_from(&self, path: &Path) -> std::result::Result<(), String> {
        let (reader, loaded) = load(path, self.dimension)?;
        let mut held = self.write();
        held.reader = Some(Arc::new(reader));
        held.loaded = Some(loaded);
        held.refused = None;
        Ok(())
    }
}

/// Read, open and verify one database, and check it is the kind `dimension` needs.
fn load(
    path: &Path,
    dimension: Dimension,
) -> std::result::Result<(Reader<Vec<u8>>, Loaded), String> {
    let length = std::fs::metadata(path)
        .map_err(|error| format!("cannot read it: {error}"))?
        .len();
    if length > MAX_DATABASE_BYTES {
        return Err(format!(
            "it is {length} bytes, more than the {MAX_DATABASE_BYTES} a geo database may be"
        ));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("cannot read it: {error}"))?;
    let reader = Reader::from_source(bytes)
        .map_err(|error| format!("it is not a MaxMind database: {error}"))?;
    reader
        .verify()
        .map_err(|error| format!("it does not verify: {error}"))?;
    let metadata = reader.metadata();
    if !dimension.accepts(&metadata.database_type) {
        return Err(format!(
            "it is a {} database, which does not place the {} {} is for",
            metadata.database_type,
            dimension.described(),
            dimension.file()
        ));
    }
    let loaded = Loaded {
        database_type: metadata.database_type.clone(),
        build_epoch: metadata.build_epoch,
    };
    Ok((reader, loaded))
}

/// The databases this process places addresses with.
pub struct GeoDatabases {
    directory: Option<PathBuf>,
    country: Slot,
    asn: Slot,
}

impl std::fmt::Debug for GeoDatabases {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GeoDatabases")
            .field("directory", &self.directory)
            .field("country", &self.country.state())
            .field("asn", &self.asn.state())
            .finish()
    }
}

impl Default for GeoDatabases {
    /// No directory: geo is unavailable.
    fn default() -> Self {
        Self::new(None)
    }
}

impl GeoDatabases {
    /// The databases in `directory`, loaded now. `None` is a deployment without geo.
    pub fn new(directory: Option<PathBuf>) -> Self {
        let databases = Self {
            directory,
            country: Slot::new(Dimension::Country),
            asn: Slot::new(Dimension::Asn),
        };
        databases.reload();
        databases
    }

    /// Look at both files, loading whichever changed.
    pub fn reload(&self) {
        if let Some(directory) = &self.directory {
            self.country.reload(directory);
            self.asn.reload(directory);
        }
    }

    /// Whether a directory is configured.
    pub fn configured(&self) -> bool {
        self.directory.is_some()
    }

    fn slot(&self, dimension: Dimension) -> &Slot {
        match dimension {
            Dimension::Country => &self.country,
            Dimension::Asn => &self.asn,
        }
    }

    /// Whether `dimension` has a database in use.
    pub fn is_loaded(&self, dimension: Dimension) -> bool {
        self.slot(dimension).read().reader.is_some()
    }

    /// The state of `dimension`'s database.
    pub fn state(&self, dimension: Dimension) -> DatabaseState {
        self.slot(dimension).state()
    }

    /// Where `address` is. An IPv4 address written as IPv6 is placed as the IPv4 address it is. `None` places
    /// a source whose address nobody knows: `UNK` wherever a database is loaded.
    pub fn place(&self, address: Option<IpAddr>) -> Placement {
        let address = address.map(|address| address.to_canonical());
        Placement {
            country: self.country.reader().map(|reader| {
                let Some(address) = address else {
                    return Country::Unknown;
                };
                match reader
                    .lookup(address)
                    .and_then(|found| found.decode::<geoip2::Country>())
                {
                    Ok(Some(record)) => Country::placed(record.country.iso_code),
                    Ok(None) => Country::Unknown,
                    Err(error) => {
                        tracing::warn!(%address, %error, "the country database could not place an address; it is UNK");
                        Country::Unknown
                    }
                }
            }),
            asn: self.asn.reader().map(|reader| {
                let Some(address) = address else {
                    return Asn::Unknown;
                };
                match reader
                    .lookup(address)
                    .and_then(|found| found.decode::<geoip2::Asn>())
                {
                    Ok(Some(record)) => record
                        .autonomous_system_number
                        .map_or(Asn::Unknown, Asn::Number),
                    Ok(None) => Asn::Unknown,
                    Err(error) => {
                        tracing::warn!(%address, %error, "the network database could not place an address; it is UNK");
                        Asn::Unknown
                    }
                }
            }),
        }
    }

    /// A process that reloads both files every `interval` until the process ends.
    pub fn spawn_reloading(self: &Arc<Self>, interval: Duration) {
        if !self.configured() {
            return;
        }
        let databases = Arc::clone(self);
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticks.tick().await;
            loop {
                ticks.tick().await;
                let databases = Arc::clone(&databases);
                // Reading a database is blocking file I/O and a verify of every record.
                if let Err(error) = tokio::task::spawn_blocking(move || databases.reload()).await {
                    tracing::error!(%error, "reloading the geo databases panicked; the ones loaded stay in use");
                }
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn from_files(country: Option<&Path>, asn: Option<&Path>) -> Self {
        let databases = Self::default();
        if let Some(path) = country {
            databases.country.load_from(path).expect("country database");
        }
        if let Some(path) = asn {
            databases.asn.load_from(path).expect("asn database");
        }
        databases
    }
}

/// The rules as stored.
async fn stored(client: &impl GenericClient) -> Result<GeoRules> {
    let rows = client
        .query(
            "SELECT kind, action, value FROM geo_rules ORDER BY kind, action, value",
            &[],
        )
        .await?;
    let mut rules = GeoRules::default();
    for row in rows {
        let kind: &str = row.get(0);
        let action: &str = row.get(1);
        let value: &str = row.get(2);
        let corrupt = |reason: String| Error::Corrupt {
            what: "geo rule",
            reason,
        };
        match kind {
            "country" => {
                let country = Country::try_from(value.to_owned()).map_err(corrupt)?;
                match action {
                    "allow" => rules.countries.allow.push(country),
                    "deny" => rules.countries.deny.push(country),
                    other => return Err(corrupt(format!("{other} is not something a rule does"))),
                }
            }
            "asn" => {
                let asn = Asn::parse_stored(value)?;
                match action {
                    "allow" => rules.asns.allow.push(asn),
                    "deny" => rules.asns.deny.push(asn),
                    other => return Err(corrupt(format!("{other} is not something a rule does"))),
                }
            }
            other => return Err(corrupt(format!("{other} is not a kind of geo rule"))),
        }
    }
    sort(&mut rules);
    Ok(rules)
}

fn sort(rules: &mut GeoRules) {
    rules.countries.allow.sort();
    rules.countries.deny.sort();
    rules.asns.allow.sort();
    rules.asns.deny.sort();
}

/// The deployment's rules.
pub async fn rules(database: &Database) -> Result<GeoRules> {
    let connection = database.get().await?;
    stored(&*connection).await
}

/// Refuse lists that repeat an entry, name one in both lists, or are too long.
fn check_lists<T: Ord + Clone + std::fmt::Display>(lists: &mut Lists<T>, what: &str) -> Result<()> {
    for (name, list) in [("allow", &mut lists.allow), ("deny", &mut lists.deny)] {
        if list.len() > MAX_ENTRIES {
            return Err(Error::Invalid(format!(
                "a {what} {name} list may have at most {MAX_ENTRIES} entries"
            )));
        }
        let unique: BTreeSet<T> = list.iter().cloned().collect();
        if unique.len() != list.len() {
            return Err(Error::Invalid(format!(
                "the {what} {name} list names an entry twice"
            )));
        }
    }
    if let Some(both) = lists.allow.iter().find(|entry| lists.deny.contains(entry)) {
        return Err(Error::Invalid(format!(
            "{both} is both allowed and denied; a deny would win, so name it in one list"
        )));
    }
    Ok(())
}

/// Replace the deployment's rules with `rules`, unless they need a database that is not loaded or would
/// refuse `requester`, the address the request came from.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    databases: &GeoDatabases,
    mut rules: GeoRules,
    requester: IpAddr,
) -> Result<GeoRules> {
    check_lists(&mut rules.countries, "country")?;
    check_lists(&mut rules.asns, "network")?;
    sort(&mut rules);
    for dimension in [Dimension::Country, Dimension::Asn] {
        if rules.has(dimension) && !databases.is_loaded(dimension) {
            return Err(Error::GeoDatabaseMissing(dimension.file()));
        }
    }
    let placement = databases.place(Some(requester));
    if let (Verdict::Refused(_), _) = decide(&rules, &placement) {
        return Err(Error::WouldRefuseTheRequester(requester.to_canonical()));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Two writes are decided one after the other: each replaces the whole set.
    transaction
        .execute("LOCK TABLE geo_rules IN EXCLUSIVE MODE", &[])
        .await?;
    transaction.execute("DELETE FROM geo_rules", &[]).await?;
    let entries = rules
        .countries
        .allow
        .iter()
        .map(|country| (Dimension::Country, "allow", country.to_string()))
        .chain(
            rules
                .countries
                .deny
                .iter()
                .map(|country| (Dimension::Country, "deny", country.to_string())),
        )
        .chain(
            rules
                .asns
                .allow
                .iter()
                .map(|asn| (Dimension::Asn, "allow", asn.stored())),
        )
        .chain(
            rules
                .asns
                .deny
                .iter()
                .map(|asn| (Dimension::Asn, "deny", asn.stored())),
        );
    for (dimension, action, value) in entries {
        transaction
            .execute(
                "INSERT INTO geo_rules (kind, action, value) VALUES ($1, $2, $3)",
                &[&dimension.as_str(), &action, &value],
            )
            .await?;
    }
    audit::record(&transaction, None, by, "geo-rules.set", &summary(&rules)).await?;
    transaction.commit().await?;
    Ok(rules)
}

/// Remove every rule, which leaves the deployment open to every place. How many entries there were.
///
/// No address is checked: rules that are gone refuse nobody. This is the way back for an operator who can
/// no longer reach the console, from `siphon-pbx geo clear` as much as from the console.
pub async fn clear(database: &Database, by: Actor<'_>) -> Result<u64> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("LOCK TABLE geo_rules IN EXCLUSIVE MODE", &[])
        .await?;
    let removed = transaction.execute("DELETE FROM geo_rules", &[]).await?;
    audit::record(
        &transaction,
        None,
        by,
        "geo-rules.cleared",
        &format!("{removed} entries"),
    )
    .await?;
    transaction.commit().await?;
    Ok(removed)
}

/// The rules in one line, for the audit log.
fn summary(rules: &GeoRules) -> String {
    let list = |entries: Vec<String>| {
        if entries.is_empty() {
            "-".to_owned()
        } else {
            entries.join(",")
        }
    };
    format!(
        "countries allow {} deny {}; networks allow {} deny {}",
        list(
            rules
                .countries
                .allow
                .iter()
                .map(ToString::to_string)
                .collect()
        ),
        list(
            rules
                .countries
                .deny
                .iter()
                .map(ToString::to_string)
                .collect()
        ),
        list(rules.asns.allow.iter().map(ToString::to_string).collect()),
        list(rules.asns.deny.iter().map(ToString::to_string).collect()),
    )
}

/// What [`Geo::decide`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoDecision {
    pub verdict: Verdict,
    pub placement: Placement,
}

/// The databases and this process's copy of the rules: what every site, every call and every registration
/// is decided by.
#[derive(Debug)]
pub struct Geo {
    databases: Arc<GeoDatabases>,
    lifetime: Duration,
    cached: Mutex<Option<(Instant, Arc<GeoRules>)>>,
    last_ignored_warning: Mutex<Option<Instant>>,
}

impl Default for Geo {
    /// No databases and no copy: every address allowed, as a deployment without geo is.
    fn default() -> Self {
        Self::new(Arc::default())
    }
}

impl Geo {
    /// Rules decided with `databases`, kept [`CACHE_LIFETIME`].
    pub fn new(databases: Arc<GeoDatabases>) -> Self {
        Self::with_lifetime(databases, CACHE_LIFETIME)
    }

    /// The same, with the rules kept `lifetime`. `Duration::ZERO` reads them on every decision.
    pub fn with_lifetime(databases: Arc<GeoDatabases>, lifetime: Duration) -> Self {
        Self {
            databases,
            lifetime,
            cached: Mutex::new(None),
            last_ignored_warning: Mutex::new(None),
        }
    }

    /// The databases.
    pub fn databases(&self) -> &GeoDatabases {
        &self.databases
    }

    /// The rules, from this process's copy when it is fresh.
    pub async fn rules(&self, database: &Database) -> Result<Arc<GeoRules>> {
        {
            let cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((read_at, rules)) = cached.as_ref()
                && read_at.elapsed() < self.lifetime
            {
                return Ok(Arc::clone(rules));
            }
        }
        let rules = Arc::new(rules(database).await?);
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), Arc::clone(&rules)));
        Ok(rules)
    }

    /// Drop this process's copy of the rules, so the next decision reads them again. Every change made
    /// through this process calls it once the change has committed.
    pub fn forget(&self) {
        *self.cached.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// What the rules make of `address`; `None` is a source nobody could say the address of, placed `UNK`.
    pub async fn decide(
        &self,
        database: &Database,
        address: Option<IpAddr>,
    ) -> Result<GeoDecision> {
        let rules = self.rules(database).await?;
        if rules.is_empty() {
            return Ok(GeoDecision {
                verdict: Verdict::Allowed,
                placement: Placement {
                    country: None,
                    asn: None,
                },
            });
        }
        let placement = self.databases.place(address);
        let (verdict, ignored) = decide(&rules, &placement);
        if !ignored.is_empty() {
            self.warn_ignored(&ignored);
        }
        Ok(GeoDecision { verdict, placement })
    }

    fn warn_ignored(&self, ignored: &[Dimension]) {
        let mut last = self
            .last_ignored_warning
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if last.is_some_and(|at| at.elapsed() < IGNORED_WARNING_INTERVAL) {
            return;
        }
        *last = Some(Instant::now());
        for dimension in ignored {
            tracing::warn!(
                dimension = dimension.as_str(),
                file = dimension.file(),
                "the deployment's {} rules are IGNORED: no {} database is loaded, so every address passes them until {} is back in the geo directory",
                dimension.described(),
                dimension.described(),
                dimension.file(),
            );
        }
    }

    /// Everything the console shows.
    pub async fn status(&self, database: &Database) -> Result<GeoStatus> {
        let rules = (*self.rules(database).await?).clone();
        let ignored = [Dimension::Country, Dimension::Asn]
            .into_iter()
            .filter(|dimension| rules.has(*dimension) && !self.databases.is_loaded(*dimension))
            .collect();
        Ok(GeoStatus {
            configured: self.databases.configured(),
            country: self.databases.state(Dimension::Country),
            asn: self.databases.state(Dimension::Asn),
            rules,
            ignored,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/e2e/fixtures/geoip")
            .join(name)
    }

    fn both() -> GeoDatabases {
        GeoDatabases::from_files(Some(&fixture(COUNTRY_FILE)), Some(&fixture(ASN_FILE)))
    }

    fn address(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    fn country(code: &str) -> Country {
        Country::try_from(code.to_owned()).expect("country")
    }

    fn countries(allow: &[&str], deny: &[&str]) -> GeoRules {
        GeoRules {
            countries: Lists {
                allow: allow.iter().map(|code| country(code)).collect(),
                deny: deny.iter().map(|code| country(code)).collect(),
            },
            asns: Lists::default(),
        }
    }

    fn verdict(databases: &GeoDatabases, rules: &GeoRules, text: &str) -> Verdict {
        decide(rules, &databases.place(Some(address(text)))).0
    }

    #[test]
    fn the_fixture_places_each_documentation_network_and_leaves_loopback_unknown() {
        let databases = both();
        for (text, code, asn) in [
            ("192.0.2.10", "NL", 64496),
            ("198.51.100.10", "DE", 64497),
            ("203.0.113.10", "RU", 64511),
            // Written as IPv6, an IPv4 address is placed as the IPv4 address it is.
            ("::ffff:192.0.2.10", "NL", 64496),
        ] {
            let placement = databases.place(Some(address(text)));
            assert_eq!(placement.country, Some(country(code)), "{text}");
            assert_eq!(placement.asn, Some(Asn::Number(asn)), "{text}");
        }
        for text in ["127.0.0.1", "127.0.0.2", "2001:db8::1"] {
            let placement = databases.place(Some(address(text)));
            assert_eq!(placement.country, Some(Country::Unknown), "{text}");
            assert_eq!(placement.asn, Some(Asn::Unknown), "{text}");
        }
        assert_eq!(
            databases.place(None),
            Placement {
                country: Some(Country::Unknown),
                asn: Some(Asn::Unknown)
            }
        );
        assert!(matches!(
            databases.state(Dimension::Country),
            DatabaseState::Loaded(Loaded { ref database_type, build_epoch: 1792800000 }) if database_type == "GeoLite2-Country"
        ));
    }

    #[test]
    fn an_allow_list_admits_only_its_countries() {
        let databases = both();
        let rules = countries(&["NL"], &[]);
        assert_eq!(verdict(&databases, &rules, "192.0.2.10"), Verdict::Allowed);
        assert_eq!(
            verdict(&databases, &rules, "198.51.100.10"),
            Verdict::Refused(Dimension::Country)
        );
        // An address nobody can place is not in the list either.
        assert_eq!(
            verdict(&databases, &rules, "127.0.0.1"),
            Verdict::Refused(Dimension::Country)
        );
    }

    #[test]
    fn deny_wins_and_a_deny_alone_refuses_only_what_it_names() {
        let databases = both();
        let rules = countries(&[], &["RU"]);
        assert_eq!(
            verdict(&databases, &rules, "203.0.113.10"),
            Verdict::Refused(Dimension::Country)
        );
        assert_eq!(
            verdict(&databases, &rules, "198.51.100.10"),
            Verdict::Allowed
        );
        assert_eq!(verdict(&databases, &rules, "127.0.0.1"), Verdict::Allowed);
        // Allowed and denied by different dimensions: the deny wins.
        let mixed = GeoRules {
            countries: Lists {
                allow: vec![country("NL")],
                deny: Vec::new(),
            },
            asns: Lists {
                allow: Vec::new(),
                deny: vec![Asn::Number(64496)],
            },
        };
        assert_eq!(
            verdict(&databases, &mixed, "192.0.2.10"),
            Verdict::Refused(Dimension::Asn)
        );
    }

    #[test]
    fn a_denied_network_is_refused_and_its_neighbour_is_not() {
        let databases = both();
        let rules = GeoRules {
            countries: Lists::default(),
            asns: Lists {
                allow: Vec::new(),
                deny: vec![Asn::Number(64497)],
            },
        };
        assert_eq!(
            verdict(&databases, &rules, "198.51.100.10"),
            Verdict::Refused(Dimension::Asn)
        );
        assert_eq!(verdict(&databases, &rules, "192.0.2.10"), Verdict::Allowed);
    }

    #[test]
    fn unk_can_be_allowed_or_denied_explicitly() {
        let databases = both();
        let allowed = countries(&["NL", "UNK"], &[]);
        assert_eq!(verdict(&databases, &allowed, "127.0.0.1"), Verdict::Allowed);
        assert_eq!(
            verdict(&databases, &allowed, "198.51.100.10"),
            Verdict::Refused(Dimension::Country)
        );
        let denied = GeoRules {
            countries: Lists::default(),
            asns: Lists {
                allow: Vec::new(),
                deny: vec![Asn::Unknown],
            },
        };
        assert_eq!(
            verdict(&databases, &denied, "127.0.0.1"),
            Verdict::Refused(Dimension::Asn)
        );
        assert_eq!(
            verdict(&databases, &denied, "203.0.113.10"),
            Verdict::Allowed
        );
    }

    #[test]
    fn rules_whose_database_is_not_loaded_are_ignored_and_said_so() {
        // Only the network database: the country rules have nothing to place by.
        let databases = GeoDatabases::from_files(None, Some(&fixture(ASN_FILE)));
        let rules = GeoRules {
            countries: Lists {
                allow: vec![country("NL")],
                deny: Vec::new(),
            },
            asns: Lists {
                allow: Vec::new(),
                deny: vec![Asn::Number(64511)],
            },
        };
        let (allowed, ignored) = decide(&rules, &databases.place(Some(address("198.51.100.10"))));
        assert_eq!(allowed, Verdict::Allowed);
        assert_eq!(ignored, vec![Dimension::Country]);
        // The control: the dimension that is loaded still refuses.
        let (refused, _) = decide(&rules, &databases.place(Some(address("203.0.113.10"))));
        assert_eq!(refused, Verdict::Refused(Dimension::Asn));
    }

    fn copy_into(directory: &Path, name: &str, bytes: &[u8]) {
        let temporary = directory.join(format!(".{name}.new"));
        std::fs::write(&temporary, bytes).expect("write");
        std::fs::rename(&temporary, directory.join(name)).expect("rename");
    }

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-geo-{name}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .expect("time")
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).expect("directory");
        directory
    }

    #[test]
    fn a_database_that_does_not_load_or_verify_is_refused_and_the_one_before_it_stays_in_use() {
        let directory = scratch("refused");
        let good = std::fs::read(fixture(COUNTRY_FILE)).expect("fixture");
        copy_into(&directory, COUNTRY_FILE, &good);
        let databases = GeoDatabases::new(Some(directory.clone()));
        assert!(databases.is_loaded(Dimension::Country));
        assert_eq!(databases.state(Dimension::Asn), DatabaseState::Absent);

        // A file that is not a database at all.
        copy_into(
            &directory,
            COUNTRY_FILE,
            b"not a database, and longer than nothing",
        );
        databases.reload();
        assert!(matches!(
            databases.state(Dimension::Country),
            DatabaseState::Refused {
                in_use: Some(_),
                ..
            }
        ));
        // The one before it still places addresses.
        assert_eq!(
            databases.place(Some(address("192.0.2.1"))).country,
            Some(country("NL"))
        );

        // A real database whose search tree points outside its data: it opens, and only verify() finds it.
        let mut broken = good.clone();
        for byte in broken.iter_mut().take(64) {
            *byte = 0xff;
        }
        copy_into(&directory, COUNTRY_FILE, &broken);
        databases.reload();
        let DatabaseState::Refused { reason, in_use } = databases.state(Dimension::Country) else {
            panic!("a corrupt tree was not refused");
        };
        assert!(in_use.is_some(), "{reason}");
        assert_eq!(
            databases.place(Some(address("198.51.100.1"))).country,
            Some(country("DE"))
        );

        // A database of the wrong kind under the country's name.
        let asn = std::fs::read(fixture(ASN_FILE)).expect("fixture");
        copy_into(&directory, COUNTRY_FILE, &asn);
        databases.reload();
        let DatabaseState::Refused { reason, .. } = databases.state(Dimension::Country) else {
            panic!("an ASN database was taken as the country database");
        };
        assert!(reason.contains("GeoLite2-ASN"), "{reason}");

        // The control: a good file again is loaded, and the refusal is gone.
        copy_into(&directory, COUNTRY_FILE, &good);
        databases.reload();
        assert!(matches!(
            databases.state(Dimension::Country),
            DatabaseState::Loaded(_)
        ));

        // Removed, it is absent and nothing is placed by it.
        std::fs::remove_file(directory.join(COUNTRY_FILE)).expect("remove");
        databases.reload();
        assert_eq!(databases.state(Dimension::Country), DatabaseState::Absent);
        assert_eq!(databases.place(Some(address("192.0.2.1"))).country, None);
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn a_corrupt_tree_is_refused_by_verify_even_though_it_opens() {
        // The positive control for the test above: the bytes it overwrites do make a file that opens, so the
        // refusal is verify()'s and not the reader's.
        let directory = scratch("verify");
        let mut broken = std::fs::read(fixture(COUNTRY_FILE)).expect("fixture");
        for byte in broken.iter_mut().take(64) {
            *byte = 0xff;
        }
        copy_into(&directory, COUNTRY_FILE, &broken);
        let path = directory.join(COUNTRY_FILE);
        let opened = Reader::from_source(std::fs::read(&path).expect("read")).expect("it opens");
        assert!(opened.verify().is_err());
        assert!(
            load(&path, Dimension::Country)
                .err()
                .is_some_and(|reason| reason.contains("does not verify"))
        );
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn entries_are_written_as_codes_numbers_or_unk() {
        let rules: GeoRules = serde_json::from_value(serde_json::json!({
            "countries": { "allow": ["nl", "UNK"] },
            "asns": { "deny": [64496, "unk"] }
        }))
        .expect("rules");
        assert_eq!(rules.countries.allow, vec![country("NL"), Country::Unknown]);
        assert_eq!(rules.asns.deny, vec![Asn::Number(64496), Asn::Unknown]);
        assert_eq!(
            serde_json::to_value(&rules.asns).expect("json"),
            serde_json::json!({ "allow": [], "deny": [64496, "UNK"] })
        );
        for refused in [
            serde_json::json!({ "countries": { "allow": ["NLD"] } }),
            serde_json::json!({ "countries": { "allow": ["N1"] } }),
            serde_json::json!({ "asns": { "allow": ["AS64496"] } }),
            serde_json::json!({ "asns": { "allow": [-1] } }),
            serde_json::json!({ "regions": {} }),
        ] {
            assert!(
                serde_json::from_value::<GeoRules>(refused.clone()).is_err(),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_list_naming_an_entry_twice_or_in_both_lists_is_refused() {
        let mut twice = countries(&["NL", "NL"], &[]).countries;
        assert!(check_lists(&mut twice, "country").is_err());
        let mut both_lists = countries(&["NL"], &["NL"]).countries;
        assert!(check_lists(&mut both_lists, "country").is_err());
        let mut fine = countries(&["NL", "DE"], &["RU"]).countries;
        assert!(check_lists(&mut fine, "country").is_ok());
    }

    #[test]
    fn a_country_the_database_names_oddly_is_unk() {
        assert_eq!(Country::placed(Some("NL")), country("NL"));
        assert_eq!(Country::placed(Some("nl")), country("NL"));
        assert_eq!(Country::placed(Some("EUR")), Country::Unknown);
        assert_eq!(Country::placed(None), Country::Unknown);
    }
}
