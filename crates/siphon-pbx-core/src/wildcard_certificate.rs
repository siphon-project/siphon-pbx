//! The deployment's wildcard certificate: one `*.<base>` certificate the TLS proxy obtains by an ACME DNS-01
//! challenge through Route 53 or Cloudflare, and serves for every name one label under the base.
//!
//! **Why.** A certificate issued on demand names its one hostname, and every certificate a public authority
//! issues is published in the certificate transparency logs, so every organisation's hostname would be
//! listed there (crt.sh) the first time it is opened. With a wildcard set, a hostname one label under the
//! base is served the wildcard and never gets a certificate of its own: the logs show `*.<base>` and nothing
//! under it. A name outside the base is issued on demand as before, behind the same gate.
//!
//! **How it reaches the proxy.** The setting is rendered into the Caddyfile as a site of its own,
//! `*.<base>`, whose `tls` names the DNS provider and its credentials, in front of the same handling as
//! every other site ([`crate::caddy`]). It is part of the proxy's one configuration, so it is written the way
//! the address rules are ([`crate::proxy_rules`]): the row in a transaction under the same lock, the render
//! loaded into the running proxy, and the commit only once the proxy took it.
//!
//! **The credentials.** Sealed under the master key in the database ([`crate::seal`]), write-only through
//! the API, and opened only to render. The render writes them into the proxy's file, which only the proxy
//! and siphon-pbx can read ([`crate::caddy::CONFIG_FILE_MODE`] on a volume of their own group). Every value
//! is checked to be one plain Caddyfile token of the provider's own form before it is stored, so nothing in
//! it can be read as another directive or a placeholder, and Cloudflare's plugin never gets a token it would
//! refuse: it refuses a malformed one by repeating it in its error, which would put it in Caddy's log. A
//! refusal here never repeats a value either.
//!
//! **Not offered: Route 53 through the machine's own role.** Without keys the plugin would fall back to the
//! AWS default chain, which in this deployment means the instance metadata service reached from inside
//! Caddy's container. That works only when the instance allows a second network hop to it (an IMDSv2 hop
//! limit of 2), which nothing here can see or set, so a setting relying on it could be saved and never work.
//! The access key id and secret access key are required.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::hostnames::Hostname;
use crate::proxy_rules::{self, Proxy, ProxyConfiguration};
use crate::seal::{self, Context, MasterKey, SealError};

/// The table the setting is stored in, which its sealed values are bound to.
const SEALED_TABLE: &str = "proxy_wildcard_certificate";
/// The column holding Route 53's secret access key or Cloudflare's API token.
const SECRET_COLUMN: &str = "secret";
/// The column holding Cloudflare's zone token.
const ZONE_TOKEN_COLUMN: &str = "zone_token";

/// The SQLSTATE Postgres reports for a table that does not exist.
const UNDEFINED_TABLE: &str = "42P01";

/// The longest base: `*.` and the base must fit in a DNS name's 253 characters.
const MAX_BASE: usize = 251;

/// Which DNS provider the challenge records are written through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Route53,
    Cloudflare,
}

impl ProviderKind {
    /// The name Caddy's DNS provider module goes by, which is also how it is stored.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Route53 => "route53",
            Self::Cloudflare => "cloudflare",
        }
    }

    fn from_stored(text: &str) -> Result<Self> {
        match text {
            "route53" => Ok(Self::Route53),
            "cloudflare" => Ok(Self::Cloudflare),
            other => Err(Error::Corrupt {
                what: "wildcard certificate",
                reason: format!("{other:?} is not a DNS provider"),
            }),
        }
    }
}

/// A DNS provider's secret. Its `Debug` never shows it.
#[derive(Clone, PartialEq, Eq)]
pub struct Credential(String);

impl Credential {
    /// A credential of `value`, which is taken as it is: a written one is checked by [`WrittenWildcard`].
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The secret itself, for the render and nothing else.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Credential(..)")
    }
}

/// The DNS provider and what it is reached with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnsProvider {
    /// Amazon Route 53, with an IAM user's access key.
    Route53 {
        region: String,
        access_key_id: String,
        secret_access_key: Credential,
        /// When set, the zone the records are written in, which spares the plugin listing zones.
        hosted_zone_id: Option<String>,
    },
    /// Cloudflare, with a scoped API token, and optionally a second token that only reads zones.
    Cloudflare {
        api_token: Credential,
        zone_token: Option<Credential>,
    },
}

impl DnsProvider {
    /// Which provider this is.
    pub fn kind(&self) -> ProviderKind {
        match self {
            Self::Route53 { .. } => ProviderKind::Route53,
            Self::Cloudflare { .. } => ProviderKind::Cloudflare,
        }
    }
}

/// The deployment's wildcard certificate, its credentials opened, as the render needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wildcard {
    /// The name the wildcard sits on, without the `*.`.
    pub base: Hostname,
    pub provider: DnsProvider,
}

impl Wildcard {
    /// The site the proxy serves it as: `*.<base>`.
    pub fn site(&self) -> String {
        format!("*.{}", self.base)
    }

    /// Every secret the render carries, so whatever comes back from the proxy can be cleaned of them.
    pub fn secrets(&self) -> Vec<&str> {
        match &self.provider {
            DnsProvider::Route53 {
                secret_access_key, ..
            } => vec![secret_access_key.expose()],
            DnsProvider::Cloudflare {
                api_token,
                zone_token,
            } => std::iter::once(api_token)
                .chain(zone_token)
                .map(Credential::expose)
                .collect(),
        }
    }
}

/// Whether `name` is one label under `base`, which is exactly what `*.<base>` covers: not the base itself,
/// and not a name two labels under it.
pub fn covers(base: &Hostname, name: &Hostname) -> bool {
    name.as_str()
        .strip_suffix(base.as_str())
        .and_then(|rest| rest.strip_suffix('.'))
        .is_some_and(|label| !label.is_empty() && !label.contains('.'))
}

/// The base an operator wrote, or why it cannot be one: a DNS name of two labels or more, written without
/// `*.`, not an address, and not a name the operator console sits one label under. That last one is
/// refused because the wildcard's site is not issued on demand: until the provider has issued it, and for as
/// long as it cannot, a name under the base is not served at all, and a console under it would lock its
/// operators out of the very setting that would put it right. A console at the base itself is fine, since
/// `*.<base>` does not cover it.
pub fn parse_base(written: &str, console: &Hostname) -> Result<Hostname> {
    let trimmed = written.trim();
    if trimmed.starts_with('*') {
        return Err(Error::Invalid(
            "write the base without the \"*.\": for *.pbx.example.com, write pbx.example.com"
                .to_owned(),
        ));
    }
    let base = Hostname::parse(trimmed)?;
    if base.is_ip_address() {
        return Err(Error::Invalid(
            "the base must be a DNS name: a certificate for an address has no wildcard".to_owned(),
        ));
    }
    if !base.as_str().contains('.') {
        return Err(Error::Invalid(format!(
            "{base} is a single label; the base must be a name of at least two, such as pbx.example.com"
        )));
    }
    if base.as_str().len() > MAX_BASE {
        return Err(Error::Invalid(format!(
            "the base may be at most {MAX_BASE} characters, so that *. and the base fit in a DNS name"
        )));
    }
    if covers(&base, console) {
        return Err(Error::Invalid(format!(
            "the operator console, {console}, is one label under {base}, so *.{base} would serve it: the \
             wildcard is not issued on demand, so until the provider issues it, and for as long as it \
             cannot, the console would not be served at all. Serve the console at {base} itself or outside \
             it, or choose another base"
        )));
    }
    Ok(base)
}

/// Whether every character of `value` is one `allowed` admits, and its length is in `lengths`.
fn of_form(value: &str, lengths: std::ops::RangeInclusive<usize>, allowed: fn(u8) -> bool) -> bool {
    lengths.contains(&value.len()) && value.bytes().all(allowed)
}

/// A Cloudflare API token's form, exactly as the Cloudflare plugin checks it: a legacy token of 35 to 50
/// letters, digits, `-` and `_`, or `cfut_` or `cfat_` followed by 32 to 256 of them. A token the plugin
/// would refuse is never rendered, because its refusal repeats the token in Caddy's log.
pub fn is_cloudflare_token(token: &str) -> bool {
    let character = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_';
    let prefixed = ["cfut_", "cfat_"]
        .iter()
        .find_map(|prefix| token.strip_prefix(prefix));
    match prefixed {
        Some(rest) => of_form(rest, 32..=256, character),
        None => of_form(token, 35..=50, character),
    }
}

/// An AWS region: lowercase letters, digits and `-`, starting with a letter.
fn is_region(region: &str) -> bool {
    of_form(region, 1..=32, |byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
    }) && region.as_bytes()[0].is_ascii_lowercase()
}

/// An AWS access key id: 16 to 128 uppercase letters and digits.
fn is_access_key_id(id: &str) -> bool {
    of_form(id, 16..=128, |byte| {
        byte.is_ascii_uppercase() || byte.is_ascii_digit()
    })
}

/// An AWS secret access key: base64 characters, 16 to 128 of them.
fn is_secret_access_key(key: &str) -> bool {
    of_form(key, 16..=128, |byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'+' | b'=')
    })
}

/// A Route 53 hosted zone id: uppercase letters and digits.
fn is_hosted_zone_id(id: &str) -> bool {
    of_form(id, 1..=32, |byte| {
        byte.is_ascii_uppercase() || byte.is_ascii_digit()
    })
}

/// A field that may be absent, null or a value: absent is `None`, null is `Some(None)`.
fn present<'de, D>(deserializer: D) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// The setting as an operator writes it. A secret that is left out is kept as stored, when it can be: the
/// same provider, and for Route 53 the same access key id, since a secret belongs to its key. Everything
/// that is not secret is written whole every time. Its `Debug` shows no secret.
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WrittenWildcard {
    pub base: String,
    pub provider: Option<ProviderKind>,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub access_key_id: Option<String>,
    #[serde(default)]
    pub secret_access_key: Option<String>,
    #[serde(default)]
    pub hosted_zone_id: Option<String>,
    #[serde(default)]
    pub api_token: Option<String>,
    /// Absent keeps the stored one, null removes it, a value replaces it.
    #[serde(default, deserialize_with = "present")]
    pub zone_token: Option<Option<String>>,
}

impl fmt::Debug for WrittenWildcard {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let given = |value: &Option<String>| value.as_ref().map(|_| "..");
        formatter
            .debug_struct("WrittenWildcard")
            .field("base", &self.base)
            .field("provider", &self.provider)
            .field("region", &self.region)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &given(&self.secret_access_key))
            .field("hosted_zone_id", &self.hosted_zone_id)
            .field("api_token", &given(&self.api_token))
            .field("zone_token", &self.zone_token.as_ref().map(given))
            .finish()
    }
}

/// A sealed secret as stored, or one written in this request and still to be sealed.
#[derive(Clone)]
enum Secret {
    Kept(Vec<u8>),
    New(Credential),
}

/// The written setting checked and merged with what is stored, before anything is sealed.
struct Checked {
    base: Hostname,
    kind: ProviderKind,
    region: Option<String>,
    access_key_id: Option<String>,
    hosted_zone_id: Option<String>,
    secret: Secret,
    zone_token: Option<Secret>,
}

/// The stored row, its secrets still sealed.
#[derive(Clone)]
struct Stored {
    id: String,
    base: String,
    kind: ProviderKind,
    region: Option<String>,
    access_key_id: Option<String>,
    hosted_zone_id: Option<String>,
    secret: Vec<u8>,
    zone_token: Option<Vec<u8>>,
}

/// Refuse a field the chosen provider has no use for, so nothing written is quietly dropped.
fn refuse_other(kind: ProviderKind, name: &str, given: bool) -> Result<()> {
    if given {
        return Err(Error::Invalid(format!(
            "{name} is not a {} setting; leave it out",
            match kind {
                ProviderKind::Route53 => "Route 53",
                ProviderKind::Cloudflare => "Cloudflare",
            }
        )));
    }
    Ok(())
}

/// A field written with surrounding space, or blank, read as what it says.
fn trimmed(value: Option<&String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

impl WrittenWildcard {
    /// The setting this names, merged with `stored`, or why it is not one. No refusal repeats a secret.
    fn check(&self, console: &Hostname, stored: Option<&Stored>) -> Result<Checked> {
        let base = parse_base(&self.base, console)?;
        let kind = self.provider.ok_or_else(|| {
            Error::Invalid("name the DNS provider: route53 or cloudflare".to_owned())
        })?;
        let same_provider = stored.filter(|stored| stored.kind == kind);
        match kind {
            ProviderKind::Route53 => {
                refuse_other(kind, "api_token", self.api_token.is_some())?;
                refuse_other(kind, "zone_token", self.zone_token.is_some())?;
                let region = trimmed(self.region.as_ref()).ok_or_else(|| {
                    Error::Invalid(
                        "name the AWS region the Route 53 calls are made in, such as us-east-1"
                            .to_owned(),
                    )
                })?;
                if !is_region(&region) {
                    return Err(Error::Invalid(format!(
                        "{region:?} is not an AWS region: lowercase letters, digits and -, such as eu-central-1"
                    )));
                }
                let access_key_id = trimmed(self.access_key_id.as_ref()).ok_or_else(|| {
                    Error::Invalid(
                        "the access key id is needed: this deployment does not reach Route 53 through the \
                         machine's own role"
                            .to_owned(),
                    )
                })?;
                if !is_access_key_id(&access_key_id) {
                    return Err(Error::Invalid(
                        "the access key id is not of the form AWS gives one: 16 to 128 uppercase letters and digits, such as one beginning AKIA"
                            .to_owned(),
                    ));
                }
                let hosted_zone_id = trimmed(self.hosted_zone_id.as_ref());
                if let Some(zone) = &hosted_zone_id
                    && !is_hosted_zone_id(zone)
                {
                    return Err(Error::Invalid(format!(
                        "{zone:?} is not a hosted zone id: uppercase letters and digits only, written without /hostedzone/"
                    )));
                }
                let secret = match self.secret_access_key.as_deref().map(str::trim) {
                    Some(key) => {
                        if !is_secret_access_key(key) {
                            return Err(Error::Invalid(
                                "the secret access key is not of the form AWS gives one: 16 to 128 letters, digits, / + and = (it is not repeated here)"
                                    .to_owned(),
                            ));
                        }
                        Secret::New(Credential(key.to_owned()))
                    }
                    None => match same_provider.filter(|stored| {
                        stored.access_key_id.as_deref() == Some(access_key_id.as_str())
                    }) {
                        Some(stored) => Secret::Kept(stored.secret.clone()),
                        None => {
                            return Err(Error::Invalid(
                                "the secret access key is needed: none is stored for this access key id"
                                    .to_owned(),
                            ));
                        }
                    },
                };
                Ok(Checked {
                    base,
                    kind,
                    region: Some(region),
                    access_key_id: Some(access_key_id),
                    hosted_zone_id,
                    secret,
                    zone_token: None,
                })
            }
            ProviderKind::Cloudflare => {
                for (name, given) in [
                    ("region", self.region.is_some()),
                    ("access_key_id", self.access_key_id.is_some()),
                    ("secret_access_key", self.secret_access_key.is_some()),
                    ("hosted_zone_id", self.hosted_zone_id.is_some()),
                ] {
                    refuse_other(kind, name, given)?;
                }
                let token = |value: &str, which: &str| -> Result<Credential> {
                    let value = value.trim();
                    if is_cloudflare_token(value) {
                        Ok(Credential(value.to_owned()))
                    } else {
                        Err(Error::Invalid(format!(
                            "the {which} is not of the form Cloudflare gives one: 35 to 50 letters, digits, - and _, or cfut_ or cfat_ followed by 32 to 256 of them (it is not repeated here)"
                        )))
                    }
                };
                let secret = match &self.api_token {
                    Some(value) => Secret::New(token(value, "API token")?),
                    None => match same_provider {
                        Some(stored) => Secret::Kept(stored.secret.clone()),
                        None => {
                            return Err(Error::Invalid(
                                "the Cloudflare API token is needed: none is stored".to_owned(),
                            ));
                        }
                    },
                };
                let zone_token = match &self.zone_token {
                    Some(Some(value)) => Some(Secret::New(token(value, "zone token")?)),
                    Some(None) => None,
                    None => same_provider
                        .and_then(|stored| stored.zone_token.clone())
                        .map(Secret::Kept),
                };
                Ok(Checked {
                    base,
                    kind,
                    region: None,
                    access_key_id: None,
                    hosted_zone_id: None,
                    secret,
                    zone_token,
                })
            }
        }
    }
}

/// What an operator is shown of the setting: everything but the secrets, and whether each is stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WildcardView {
    pub base: Hostname,
    /// The site the proxy serves: `*.<base>`.
    pub site: String,
    pub provider: ProviderKind,
    pub region: Option<String>,
    pub access_key_id: Option<String>,
    pub hosted_zone_id: Option<String>,
    /// Route 53's secret access key or Cloudflare's API token. Always stored when there is a setting.
    pub secret_stored: bool,
    /// Cloudflare's zone token.
    pub zone_token_stored: bool,
}

impl Stored {
    fn view(&self) -> Result<WildcardView> {
        let base = Hostname::parse(&self.base).map_err(|error| Error::Corrupt {
            what: "wildcard certificate",
            reason: error.to_string(),
        })?;
        Ok(WildcardView {
            site: format!("*.{base}"),
            base,
            provider: self.kind,
            region: self.region.clone(),
            access_key_id: self.access_key_id.clone(),
            hosted_zone_id: self.hosted_zone_id.clone(),
            secret_stored: true,
            zone_token_stored: self.zone_token.is_some(),
        })
    }

    /// The setting with its secrets opened under `key`.
    fn open(&self, key: Option<&MasterKey>) -> Result<Wildcard> {
        let key = sealing_key(key)?;
        let view = self.view()?;
        let secret = open_credential(key, SECRET_COLUMN, &self.id, &self.secret)?;
        let provider = match self.kind {
            ProviderKind::Route53 => DnsProvider::Route53 {
                region: view
                    .region
                    .ok_or_else(|| corrupt("a Route 53 setting has no region"))?,
                access_key_id: view
                    .access_key_id
                    .ok_or_else(|| corrupt("a Route 53 setting has no access key id"))?,
                secret_access_key: secret,
                hosted_zone_id: view.hosted_zone_id,
            },
            ProviderKind::Cloudflare => DnsProvider::Cloudflare {
                api_token: secret,
                zone_token: self
                    .zone_token
                    .as_deref()
                    .map(|sealed| open_credential(key, ZONE_TOKEN_COLUMN, &self.id, sealed))
                    .transpose()?,
            },
        };
        Ok(Wildcard {
            base: view.base,
            provider,
        })
    }
}

fn corrupt(reason: &str) -> Error {
    Error::Corrupt {
        what: "wildcard certificate",
        reason: reason.to_owned(),
    }
}

/// The key the credentials are sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so the wildcard certificate's DNS credentials can be neither stored nor read: they are sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn seal_credential(
    key: &MasterKey,
    column: &'static str,
    id: &str,
    credential: &Credential,
) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, column, id),
        credential.expose().as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

fn open_credential(
    key: &MasterKey,
    column: &'static str,
    id: &str,
    sealed: &[u8],
) -> Result<Credential> {
    let opened =
        seal::open(key, &Context::new(SEALED_TABLE, column, id), sealed).map_err(|error| {
            Error::Corrupt {
                what: "wildcard certificate credential",
                reason: format!("it will not open: {error}"),
            }
        })?;
    String::from_utf8(opened)
        .map(Credential)
        .map_err(|_| corrupt("a credential is not text"))
}

/// The stored row, if there is one.
async fn stored_row(client: &impl GenericClient) -> Result<Option<Stored>> {
    let row = client
        .query_opt(
            "SELECT id::text, base, provider, region, access_key_id, hosted_zone_id, secret, zone_token
             FROM proxy_wildcard_certificate",
            &[],
        )
        .await?;
    row.map(|row| {
        Ok(Stored {
            id: row.get(0),
            base: row.get(1),
            kind: ProviderKind::from_stored(row.get(2))?,
            region: row.get(3),
            access_key_id: row.get(4),
            hosted_zone_id: row.get(5),
            secret: row.get(6),
            zone_token: row.get(7),
        })
    })
    .transpose()
}

/// The stored setting with its credentials opened, for a render. `None` with no setting, whatever the key.
pub(crate) async fn stored(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
) -> Result<Option<Wildcard>> {
    stored_row(client)
        .await?
        .map(|stored| stored.open(key))
        .transpose()
}

/// [`stored`], for a render before siphon-pbx has started: no setting on a database whose migrations have not
/// made the table yet, since then none can have been written.
pub(crate) async fn stored_for_rendering(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
) -> Result<Option<Wildcard>> {
    match stored(client, key).await {
        Err(Error::Database(error))
            if error
                .code()
                .is_some_and(|code| code.code() == UNDEFINED_TABLE) =>
        {
            Ok(None)
        }
        other => other,
    }
}

/// The setting as an operator is shown it, with no secret.
pub async fn view(database: &Database) -> Result<Option<WildcardView>> {
    let connection = database.get().await?;
    stored_row(&*connection)
        .await?
        .map(|stored| stored.view())
        .transpose()
}

/// The base of the setting, for the certificate gate: a name it covers is never issued a certificate of its
/// own. Nothing is opened.
pub async fn base(database: &Database) -> Result<Option<Hostname>> {
    Ok(view(database).await?.map(|view| view.base))
}

/// Make `written` the deployment's wildcard certificate, in the database and in the proxy, through the same
/// load-then-commit as the address rules: the proxy is loaded with the render first, and the row rolls back
/// if it refuses the render ([`Error::Proxy`], carrying its reason with every credential taken out) or cannot
/// be reached.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    proxy: &Proxy,
    written: &WrittenWildcard,
) -> Result<WildcardView> {
    let key = sealing_key(proxy.master_key())?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    proxy_rules::lock(&transaction).await?;
    let before = proxy_rules::stored_configuration(&transaction, Some(key)).await?;
    let stored = stored_row(&transaction).await?;
    let checked = written.check(&proxy.console, stored.as_ref())?;
    // The row keeps its id while it exists, so a kept secret still opens; a new row gets one of its own.
    let id: String = match &stored {
        Some(stored) => stored.id.clone(),
        None => transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get(0),
    };
    let seal_or_keep = |secret: &Secret, column| match secret {
        Secret::Kept(sealed) => Ok(sealed.clone()),
        Secret::New(credential) => seal_credential(key, column, &id, credential),
    };
    let secret = seal_or_keep(&checked.secret, SECRET_COLUMN)?;
    let zone_token = checked
        .zone_token
        .as_ref()
        .map(|token| seal_or_keep(token, ZONE_TOKEN_COLUMN))
        .transpose()?;
    let row = Stored {
        id: id.clone(),
        base: checked.base.as_str().to_owned(),
        kind: checked.kind,
        region: checked.region,
        access_key_id: checked.access_key_id,
        hosted_zone_id: checked.hosted_zone_id,
        secret,
        zone_token,
    };
    let wildcard = row.open(Some(key))?;
    transaction
        .execute(
            "INSERT INTO proxy_wildcard_certificate
                (id, base, provider, region, access_key_id, hosted_zone_id, secret, zone_token)
             VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (singleton) DO UPDATE SET
                base = EXCLUDED.base, provider = EXCLUDED.provider, region = EXCLUDED.region,
                access_key_id = EXCLUDED.access_key_id, hosted_zone_id = EXCLUDED.hosted_zone_id,
                secret = EXCLUDED.secret, zone_token = EXCLUDED.zone_token, updated_at = now()",
            &[
                &row.id,
                &row.base,
                &row.kind.as_str(),
                &row.region,
                &row.access_key_id,
                &row.hosted_zone_id,
                &row.secret,
                &row.zone_token,
            ],
        )
        .await?;
    let view = row.view()?;
    audit::record(
        &transaction,
        None,
        by,
        "proxy-wildcard-certificate.set",
        &summary(&view),
    )
    .await?;
    let after = ProxyConfiguration {
        rules: before.rules.clone(),
        wildcard: Some(wildcard),
    };
    proxy_rules::load_then_commit(transaction, proxy, &before, &after).await?;
    Ok(view)
}

/// Remove the wildcard certificate, in the database and in the proxy, through the same load-then-commit.
/// Every name under the base is issued on demand again from then on, each in the transparency logs.
pub async fn clear(database: &Database, by: Actor<'_>, proxy: &Proxy) -> Result<bool> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    proxy_rules::lock(&transaction).await?;
    let Some(row) = stored_row(&transaction).await? else {
        return Ok(false);
    };
    // Removing is the way out of a setting that no longer opens (the master key was replaced, say), and every
    // other write to the proxy needs it opened: so one that will not open is removed all the same, and the
    // proxy is not put back on it should the load fail, since it could not be rendered anyway.
    let wildcard = match row.open(proxy.master_key()) {
        Ok(wildcard) => Some(wildcard),
        Err(error) => {
            tracing::error!(%error, "the stored wildcard certificate does not open; removing it anyway");
            None
        }
    };
    let before = ProxyConfiguration {
        rules: proxy_rules::stored_rules(&transaction).await?,
        wildcard,
    };
    transaction
        .execute("DELETE FROM proxy_wildcard_certificate", &[])
        .await?;
    audit::record(
        &transaction,
        None,
        by,
        "proxy-wildcard-certificate.cleared",
        &format!("*.{}", row.base),
    )
    .await?;
    let after = ProxyConfiguration {
        rules: before.rules.clone(),
        wildcard: None,
    };
    proxy_rules::load_then_commit(transaction, proxy, &before, &after).await?;
    Ok(true)
}

/// The setting in one line, for the audit log: never a secret.
fn summary(view: &WildcardView) -> String {
    match view.provider {
        ProviderKind::Route53 => format!(
            "{} through route53 (region {}, access key id {}, hosted zone {})",
            view.site,
            view.region.as_deref().unwrap_or("-"),
            view.access_key_id.as_deref().unwrap_or("-"),
            view.hosted_zone_id.as_deref().unwrap_or("found by name")
        ),
        ProviderKind::Cloudflare => format!(
            "{} through cloudflare ({})",
            view.site,
            if view.zone_token_stored {
                "an API token and a zone token"
            } else {
                "an API token"
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Visibly fake credentials of each provider's form.
    pub(crate) const FAKE_CLOUDFLARE_TOKEN: &str = "cfut_FAKEtokenFORtestsONLYnotREAL0123456789";
    const FAKE_ZONE_TOKEN: &str = "cfut_FAKEzoneTOKENforTESTSonlyNOTreal987654";
    const FAKE_ACCESS_KEY_ID: &str = "AKIAFAKEFORTESTS0000";
    const FAKE_SECRET_ACCESS_KEY: &str = "FAKEsecretFORtestsONLYnotREAL0000000000+/";

    fn console() -> Hostname {
        Hostname::parse("pbx.example.com").expect("a hostname")
    }

    fn name(text: &str) -> Hostname {
        Hostname::parse(text).expect("a hostname")
    }

    fn cloudflare(base: &str) -> WrittenWildcard {
        WrittenWildcard {
            base: base.to_owned(),
            provider: Some(ProviderKind::Cloudflare),
            api_token: Some(FAKE_CLOUDFLARE_TOKEN.to_owned()),
            ..WrittenWildcard::default()
        }
    }

    fn route53(base: &str) -> WrittenWildcard {
        WrittenWildcard {
            base: base.to_owned(),
            provider: Some(ProviderKind::Route53),
            region: Some("eu-central-1".to_owned()),
            access_key_id: Some(FAKE_ACCESS_KEY_ID.to_owned()),
            secret_access_key: Some(FAKE_SECRET_ACCESS_KEY.to_owned()),
            ..WrittenWildcard::default()
        }
    }

    fn stored_from(checked: &Checked) -> Stored {
        let sealed = |secret: &Secret| match secret {
            Secret::Kept(sealed) => sealed.clone(),
            Secret::New(credential) => credential.expose().as_bytes().to_vec(),
        };
        Stored {
            id: "row".to_owned(),
            base: checked.base.as_str().to_owned(),
            kind: checked.kind,
            region: checked.region.clone(),
            access_key_id: checked.access_key_id.clone(),
            hosted_zone_id: checked.hosted_zone_id.clone(),
            secret: sealed(&checked.secret),
            zone_token: checked.zone_token.as_ref().map(sealed),
        }
    }

    #[test]
    fn the_wildcard_covers_one_label_under_its_base_and_nothing_else() {
        let base = name("pbx.example.com");
        assert!(covers(&base, &name("office.pbx.example.com")));
        for outside in [
            "pbx.example.com",
            "a.office.pbx.example.com",
            "office.example.com",
            "xpbx.example.com",
            "office.pbx.example.invalid",
        ] {
            assert!(!covers(&base, &name(outside)), "{outside}");
        }
    }

    #[test]
    fn a_base_is_a_name_of_two_labels_or_more_that_the_console_does_not_sit_under() {
        for refused in [
            "*.pbx.example.com",
            "com",
            "192.0.2.10",
            "[2001:db8::1]",
            "pbx example.com",
            "pbx.example.com/x",
            // The console is office.example.com's own label under example.com.
            "example.com",
        ] {
            let console = name("office.example.com");
            assert!(parse_base(refused, &console).is_err(), "{refused}");
        }
        // The positive control: the console at the base itself, and a console elsewhere.
        assert_eq!(
            parse_base(" PBX.Example.com. ", &console()).expect("a base"),
            name("pbx.example.com")
        );
        assert_eq!(
            parse_base("tenants.example.com", &console()).expect("a base"),
            name("tenants.example.com")
        );
        let refused = parse_base("example.com", &console()).expect_err("the console is under it");
        assert!(refused.to_string().contains("pbx.example.com"), "{refused}");
    }

    #[test]
    fn a_cloudflare_token_has_the_form_the_plugin_checks_and_nothing_else_is_taken() {
        for taken in [
            FAKE_CLOUDFLARE_TOKEN,
            "cfat_FAKEaccountTOKENforTESTSonlyNOTreal0000",
            "FAKE_legacy-token-for-tests-only-0000000",
            &"a".repeat(35),
            &"a".repeat(50),
        ] {
            assert!(is_cloudflare_token(taken), "{taken}");
        }
        for refused in [
            "",
            &"a".repeat(34),
            &"a".repeat(51),
            "cfut_short",
            "{env.CLOUDFLARE_API_TOKEN}",
            "\"FAKE_legacy-token-for-tests-only-0000000\"",
            "FAKE legacy token for tests only 00000000",
            "FAKE_legacy-token-for-tests-only-000000\n}",
        ] {
            assert!(!is_cloudflare_token(refused), "{refused:?}");
        }
    }

    #[test]
    fn a_malformed_cloudflare_token_is_refused_without_being_repeated() {
        let secret = "FAKE-but-malformed {token} with spaces";
        for written in [
            WrittenWildcard {
                api_token: Some(secret.to_owned()),
                ..cloudflare("pbx.example.com")
            },
            WrittenWildcard {
                zone_token: Some(Some(secret.to_owned())),
                ..cloudflare("pbx.example.com")
            },
        ] {
            let refused = match written.check(&console(), None) {
                Err(error) => error.to_string(),
                Ok(_) => panic!("a malformed token was taken"),
            };
            assert!(refused.contains("not of the form"), "{refused}");
            assert!(!refused.contains("FAKE-but-malformed"), "{refused}");
        }
        // The positive control: the same write with a token of the right form is taken.
        assert!(
            cloudflare("pbx.example.com")
                .check(&console(), None)
                .is_ok()
        );
    }

    #[test]
    fn route53_values_are_single_tokens_of_awss_own_forms() {
        assert!(route53("pbx.example.com").check(&console(), None).is_ok());
        let secret = "FAKE secret {with} a brace";
        for refused in [
            WrittenWildcard {
                region: Some("eu central 1".to_owned()),
                ..route53("pbx.example.com")
            },
            WrittenWildcard {
                access_key_id: Some("akiafakeforlowercase".to_owned()),
                ..route53("pbx.example.com")
            },
            WrittenWildcard {
                secret_access_key: Some(secret.to_owned()),
                ..route53("pbx.example.com")
            },
            WrittenWildcard {
                hosted_zone_id: Some("/hostedzone/Z0FAKE".to_owned()),
                ..route53("pbx.example.com")
            },
            // The machine's own role is not offered.
            WrittenWildcard {
                access_key_id: None,
                secret_access_key: None,
                ..route53("pbx.example.com")
            },
        ] {
            let refused = match refused.check(&console(), None) {
                Err(error) => error.to_string(),
                Ok(_) => panic!("taken: {refused:?}"),
            };
            assert!(!refused.contains("FAKE secret"), "{refused}");
        }
    }

    #[test]
    fn a_field_of_the_other_provider_is_refused_rather_than_dropped() {
        let mixed = WrittenWildcard {
            region: Some("eu-central-1".to_owned()),
            ..cloudflare("pbx.example.com")
        };
        assert!(mixed.check(&console(), None).is_err());
        let mixed = WrittenWildcard {
            api_token: Some(FAKE_CLOUDFLARE_TOKEN.to_owned()),
            ..route53("pbx.example.com")
        };
        assert!(mixed.check(&console(), None).is_err());
    }

    #[test]
    fn a_secret_left_out_is_kept_only_where_it_still_belongs() {
        let first = route53("pbx.example.com")
            .check(&console(), None)
            .expect("checked");
        let stored = stored_from(&first);
        // The same key id with no secret keeps the stored one.
        let again = WrittenWildcard {
            secret_access_key: None,
            region: Some("us-east-1".to_owned()),
            ..route53("pbx.example.com")
        }
        .check(&console(), Some(&stored))
        .expect("kept");
        assert!(matches!(&again.secret, Secret::Kept(sealed) if *sealed == stored.secret));
        // Another key id needs its own secret.
        let other_key = WrittenWildcard {
            access_key_id: Some("AKIAFAKEFORTESTS1111".to_owned()),
            secret_access_key: None,
            ..route53("pbx.example.com")
        };
        assert!(other_key.check(&console(), Some(&stored)).is_err());
        // And another provider never inherits it.
        let switched = WrittenWildcard {
            api_token: None,
            ..cloudflare("pbx.example.com")
        };
        assert!(switched.check(&console(), Some(&stored)).is_err());
    }

    #[test]
    fn a_zone_token_is_kept_when_absent_and_removed_when_null() {
        let first = WrittenWildcard {
            zone_token: Some(Some(FAKE_ZONE_TOKEN.to_owned())),
            ..cloudflare("pbx.example.com")
        }
        .check(&console(), None)
        .expect("checked");
        let stored = stored_from(&first);
        let kept = WrittenWildcard {
            api_token: None,
            ..cloudflare("pbx.example.com")
        }
        .check(&console(), Some(&stored))
        .expect("kept");
        assert!(kept.zone_token.is_some());
        let removed = WrittenWildcard {
            api_token: None,
            zone_token: Some(None),
            ..cloudflare("pbx.example.com")
        }
        .check(&console(), Some(&stored))
        .expect("removed");
        assert!(removed.zone_token.is_none());
    }

    #[test]
    fn the_written_form_reads_null_and_absent_apart_and_refuses_unknown_fields() {
        let absent: WrittenWildcard =
            serde_json::from_str(r#"{"base":"pbx.example.com","provider":"cloudflare"}"#)
                .expect("absent");
        assert!(absent.zone_token.is_none());
        let null: WrittenWildcard = serde_json::from_str(
            r#"{"base":"pbx.example.com","provider":"cloudflare","zone_token":null}"#,
        )
        .expect("null");
        assert_eq!(null.zone_token, Some(None));
        assert!(
            serde_json::from_str::<WrittenWildcard>(
                r#"{"base":"pbx.example.com","provider":"cloudflare","use_instance_role":true}"#
            )
            .is_err()
        );
    }

    #[test]
    fn nothing_debug_prints_shows_a_secret() {
        let written = WrittenWildcard {
            zone_token: Some(Some(FAKE_ZONE_TOKEN.to_owned())),
            ..cloudflare("pbx.example.com")
        };
        let wildcard = Wildcard {
            base: name("pbx.example.com"),
            provider: DnsProvider::Cloudflare {
                api_token: Credential(FAKE_CLOUDFLARE_TOKEN.to_owned()),
                zone_token: Some(Credential(FAKE_ZONE_TOKEN.to_owned())),
            },
        };
        let route = Wildcard {
            base: name("pbx.example.com"),
            provider: DnsProvider::Route53 {
                region: "eu-central-1".to_owned(),
                access_key_id: FAKE_ACCESS_KEY_ID.to_owned(),
                secret_access_key: Credential(FAKE_SECRET_ACCESS_KEY.to_owned()),
                hosted_zone_id: None,
            },
        };
        let printed = format!("{written:?} {wildcard:?} {route:?}");
        for secret in [
            FAKE_CLOUDFLARE_TOKEN,
            FAKE_ZONE_TOKEN,
            FAKE_SECRET_ACCESS_KEY,
        ] {
            assert!(!printed.contains(secret), "{printed}");
        }
        // The positive control: what is not secret is shown.
        assert!(printed.contains(FAKE_ACCESS_KEY_ID), "{printed}");
        assert_eq!(
            wildcard.secrets(),
            vec![FAKE_CLOUDFLARE_TOKEN, FAKE_ZONE_TOKEN]
        );
    }

    #[test]
    fn the_audit_summary_names_no_secret() {
        let checked = WrittenWildcard {
            zone_token: Some(Some(FAKE_ZONE_TOKEN.to_owned())),
            ..cloudflare("pbx.example.com")
        }
        .check(&console(), None)
        .expect("checked");
        let cloudflare_line = summary(&stored_from(&checked).view().expect("a view"));
        assert_eq!(
            cloudflare_line,
            "*.pbx.example.com through cloudflare (an API token and a zone token)"
        );
        let checked = route53("pbx.example.com")
            .check(&console(), None)
            .expect("checked");
        let route53_line = summary(&stored_from(&checked).view().expect("a view"));
        assert!(
            !route53_line.contains(FAKE_SECRET_ACCESS_KEY),
            "{route53_line}"
        );
        assert!(route53_line.contains(FAKE_ACCESS_KEY_ID), "{route53_line}");
    }
}
