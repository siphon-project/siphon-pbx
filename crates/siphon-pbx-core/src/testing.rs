//! Support for integration tests against a real Postgres: each test gets a fresh, migrated
//! database of its own and drops it when done, and a software authenticator answers passkey ceremonies.
//!
//! Compiled only with the `postgres-tests` feature. The server is found through
//! `SIPHON_PBX_TEST_DATABASE_URL`, a URL for a role allowed to create databases.

use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, Ed25519KeyPair, KeyPair};
use serde_json::{Value, json};

use crate::base64url;
use crate::cose::Algorithm;
use crate::db::Database;
use crate::migrate::{MIGRATIONS, Migration, latest_version, migrate};
use crate::password::random_hex;

/// The variable naming the test server.
pub const TEST_DATABASE_URL: &str = "SIPHON_PBX_TEST_DATABASE_URL";

/// A database created for one test.
pub struct TestDatabase {
    pub database: Database,
    name: String,
    server: tokio_postgres::Config,
}

async fn connect(config: &tokio_postgres::Config) -> Result<tokio_postgres::Client, String> {
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|error| format!("cannot reach the test Postgres: {error}"))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(client)
}

/// Every template database's name starts with this, so stale ones can be found and dropped.
const TEMPLATE_PREFIX: &str = "siphon_pbx_template_";

/// The scratch name a template is built under before it is renamed to its digest name.
const TEMPLATE_BUILDING: &str = "siphon_pbx_template_building";

/// The advisory lock that guards the template. Clones hold it shared (many at once), a build or a
/// stale-template drop holds it exclusively, so nothing is dropped while another process clones it.
const TEMPLATE_LOCK: i64 = 0x7069_7062_7874_706c;

/// The name of the template database for `migrations`: a digest over every migration's version, name,
/// compatibility and SQL text, so a changed migration never reuses a template built from the old one, and
/// the UTC day it is built on (see [`template_name_on`]).
pub fn template_name(migrations: &[Migration]) -> String {
    template_name_on(
        migrations,
        jiff::Timestamp::now()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .date(),
    )
}

/// [`template_name`] for the UTC day `day`. The day is part of the name because migrating is not a pure
/// function of the SQL: the capture partitions a migration creates are a window around the day it runs
/// (`0027_capture_by_the_day.sql`). A template kept on a long-lived test server past midnight UTC would
/// otherwise hand every test yesterday's window, and a test that compares it with a database migrated today
/// fails for a reason that has nothing to do with the code under test.
pub fn template_name_on(migrations: &[Migration], day: jiff::civil::Date) -> String {
    let mut context = digest::Context::new(&digest::SHA256);
    for migration in migrations {
        context.update(&migration.version.to_be_bytes());
        context.update(&migration.compatible_from.to_be_bytes());
        // Length-prefixed, so moving a byte from the name into the SQL changes the digest.
        context.update(&(migration.name.len() as u64).to_be_bytes());
        context.update(migration.name.as_bytes());
        context.update(&(migration.sql.len() as u64).to_be_bytes());
        context.update(migration.sql.as_bytes());
    }
    let mut name = String::from(TEMPLATE_PREFIX);
    for byte in context.finish().as_ref().iter().take(8) {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(&format!("_{}", day.strftime("%Y%m%d")));
    name
}

fn server_config() -> Result<tokio_postgres::Config, String> {
    let url = std::env::var(TEST_DATABASE_URL).map_err(|_| {
        format!("{TEST_DATABASE_URL} must name a Postgres server for the postgres-tests feature")
    })?;
    url.parse()
        .map_err(|error| format!("{TEST_DATABASE_URL} is not a Postgres URL: {error}"))
}

async fn database_exists(client: &tokio_postgres::Client, name: &str) -> Result<bool, String> {
    client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_database WHERE datname = $1)",
            &[&name],
        )
        .await
        .map(|row| row.get(0))
        .map_err(|error| format!("cannot look for {name}: {error}"))
}

/// Build the template for `migrations`, called with the lock held exclusively: drop every other template
/// (stale digests and a half-built leftover), migrate a scratch database, and rename it once nothing is
/// connected to it, because `CREATE DATABASE ... TEMPLATE` refuses a source that has sessions.
async fn build_template(
    server: &tokio_postgres::Config,
    client: &tokio_postgres::Client,
    migrations: &[Migration],
) -> Result<(), String> {
    let template = template_name(migrations);
    if database_exists(client, &template).await? {
        return Ok(());
    }
    let stale = client
        .query(
            "SELECT datname FROM pg_database WHERE datname LIKE $1",
            &[&format!("{}%", TEMPLATE_PREFIX.replace('_', "\\_"))],
        )
        .await
        .map_err(|error| format!("cannot list templates: {error}"))?;
    for row in stale {
        let old: String = row.get(0);
        client
            .batch_execute(&format!("DROP DATABASE IF EXISTS {old} WITH (FORCE)"))
            .await
            .map_err(|error| format!("cannot drop {old}: {error}"))?;
    }
    client
        .batch_execute(&format!("CREATE DATABASE {TEMPLATE_BUILDING}"))
        .await
        .map_err(|error| format!("cannot create {TEMPLATE_BUILDING}: {error}"))?;
    let mut config = server.clone();
    config.dbname(TEMPLATE_BUILDING);
    let mut connection = connect(&config).await?;
    migrate(&mut connection, migrations)
        .await
        .map_err(|error| error.to_string())?;
    drop(connection);
    // The session ends when its connection task sees the close; wait for the server to agree.
    for _ in 0..200 {
        let sessions: i64 = client
            .query_one(
                "SELECT count(*) FROM pg_stat_activity WHERE datname = $1",
                &[&TEMPLATE_BUILDING],
            )
            .await
            .map_err(|error| format!("cannot count sessions: {error}"))?
            .get(0);
        if sessions == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    client
        .batch_execute(&format!(
            "ALTER DATABASE {TEMPLATE_BUILDING} RENAME TO {template}"
        ))
        .await
        .map_err(|error| format!("cannot rename the template to {template}: {error}"))
}

/// Create database `name` as a copy of the template for `migrations`, building the template first when
/// this server has none. Safe to call from many tests and many test binaries at once.
async fn clone_template(
    server: &tokio_postgres::Config,
    name: &str,
    migrations: &[Migration],
) -> Result<(), String> {
    let template = template_name(migrations);
    let client = connect(server).await?;
    // Another process may drop this template between building it and cloning it (a different digest
    // being built there), so look again rather than trust one build.
    for _ in 0..5 {
        client
            .execute("SELECT pg_advisory_lock_shared($1)", &[&TEMPLATE_LOCK])
            .await
            .map_err(|error| format!("cannot take the template lock: {error}"))?;
        if database_exists(&client, &template).await? {
            let created = client
                .batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {template}"))
                .await
                .map_err(|error| format!("cannot create {name} from {template}: {error}"));
            client
                .execute("SELECT pg_advisory_unlock_shared($1)", &[&TEMPLATE_LOCK])
                .await
                .map_err(|error| format!("cannot release the template lock: {error}"))?;
            return created;
        }
        client
            .execute("SELECT pg_advisory_unlock_shared($1)", &[&TEMPLATE_LOCK])
            .await
            .map_err(|error| format!("cannot release the template lock: {error}"))?;
        client
            .execute("SELECT pg_advisory_lock($1)", &[&TEMPLATE_LOCK])
            .await
            .map_err(|error| format!("cannot take the template lock: {error}"))?;
        let built = build_template(server, &client, migrations).await;
        client
            .execute("SELECT pg_advisory_unlock($1)", &[&TEMPLATE_LOCK])
            .await
            .map_err(|error| format!("cannot release the template lock: {error}"))?;
        built?;
    }
    Err(format!("the template {template} keeps disappearing"))
}

impl TestDatabase {
    async fn from_name(server: tokio_postgres::Config, name: String) -> Result<Self, String> {
        let mut config = server.clone();
        config.dbname(&name);
        Ok(Self {
            database: Database::with_postgres_config(config, 8, None)
                .map_err(|error| error.to_string())?,
            name,
            server,
        })
    }

    fn fresh_name() -> Result<String, String> {
        Ok(format!(
            "siphon_pbx_test_{}",
            random_hex(6).map_err(|error| error.to_string())?
        ))
    }

    /// Create an empty database, without running migrations.
    pub async fn empty() -> Result<Self, String> {
        let server = server_config()?;
        let name = Self::fresh_name()?;
        connect(&server)
            .await?
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .map_err(|error| format!("cannot create {name}: {error}"))?;
        Self::from_name(server, name).await
    }

    /// Create a database with this release's migrations applied: a copy of a template database that is
    /// migrated once per migration list and server, not a migration run per test.
    pub async fn migrated() -> Result<Self, String> {
        let server = server_config()?;
        let name = Self::fresh_name()?;
        clone_template(&server, &name, MIGRATIONS).await?;
        Self::from_name(server, name).await
    }

    /// Create a database with this release's migrations applied up to schema `version`, as an older
    /// release left it, so a test can store what that release wrote before the later migrations run.
    /// The latest version is the template copy; an older one is migrated here, since a test that wants
    /// one is about to run the later migrations itself.
    pub async fn migrated_to(version: i32) -> Result<Self, String> {
        if version == latest_version() {
            return Self::migrated().await;
        }
        Self::migrated_by_running(version).await
    }

    /// Migrate a fresh database up to `version` by running the migrations, with no template involved.
    async fn migrated_by_running(version: i32) -> Result<Self, String> {
        let test = Self::empty().await?;
        let mut connection = test
            .database
            .get()
            .await
            .map_err(|error| error.to_string())?;
        let migrations: Vec<Migration> = MIGRATIONS
            .iter()
            .copied()
            .take_while(|migration| migration.version <= version)
            .collect();
        migrate(&mut connection, &migrations)
            .await
            .map_err(|error| error.to_string())?;
        drop(connection);
        Ok(test)
    }

    /// Create a database as the releases before the `siphon_pbx` schema left it at schema `version`: every
    /// table in `public`, the bookkeeping there too. It is made by [`earlier_release_migrate`], not by this
    /// release's runner, which would make it in the schema.
    pub async fn legacy_at(version: i32) -> Result<Self, String> {
        let test = Self::empty().await?;
        let mut client = test.plain_connection("public").await?;
        let migrations: Vec<Migration> = MIGRATIONS
            .iter()
            .copied()
            .take_while(|migration| migration.version <= version)
            .collect();
        earlier_release_migrate(&mut client, &migrations).await?;
        Ok(test)
    }

    /// A connection to this database that is not the pool's: no search path of ours, `search_path` set to
    /// whatever the caller says, as a release that knows nothing of the schema would have it.
    pub async fn plain_connection(
        &self,
        search_path: &str,
    ) -> Result<tokio_postgres::Client, String> {
        let mut config = self.server.clone();
        config.dbname(&self.name);
        let client = connect(&config).await?;
        client
            .batch_execute(&format!("SET search_path = {search_path}"))
            .await
            .map_err(|error| format!("cannot set the search path: {error}"))?;
        Ok(client)
    }

    /// Drop the database. Connections still open are terminated first.
    pub async fn finish(self) -> Result<(), String> {
        let Self {
            database,
            name,
            server,
        } = self;
        drop(database);
        connect(&server)
            .await?
            .batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await
            .map_err(|error| format!("cannot drop {name}: {error}"))
    }
}

/// The migration runner of the releases before the `siphon_pbx` schema, kept as they had it: the bookkeeping
/// is `schema_migrations` by its bare name, wherever the connection's search path finds it or makes it, and
/// so are the tables. `client` carries whatever search path the caller gave it. It is what a test uses to
/// make a database as an earlier release left it, and to start an earlier release against a database this
/// one has migrated. Returns the versions applied, or why it stopped, in the words that release used.
pub async fn earlier_release_migrate(
    client: &mut tokio_postgres::Client,
    migrations: &[Migration],
) -> Result<Vec<i32>, String> {
    let known = migrations.last().map_or(0, |migration| migration.version);
    let mut applied = Vec::new();
    loop {
        let transaction = client
            .transaction()
            .await
            .map_err(|error| error.to_string())?;
        transaction
            .batch_execute(
                "CREATE TABLE IF NOT EXISTS schema_migrations (
                     version integer PRIMARY KEY,
                     name text NOT NULL,
                     compatible_from integer NOT NULL,
                     applied_at timestamptz NOT NULL DEFAULT now()
                 )",
            )
            .await
            .map_err(|error| error.to_string())?;
        let rows = transaction
            .query(
                "SELECT version, name, compatible_from FROM schema_migrations ORDER BY version",
                &[],
            )
            .await
            .map_err(|error| error.to_string())?;
        let mut schema_version = 0;
        for row in &rows {
            let version: i32 = row.get(0);
            let compatible_from: i32 = row.get(2);
            schema_version = schema_version.max(version);
            if !migrations
                .iter()
                .any(|migration| migration.version == version)
                && compatible_from > known
            {
                return Err(format!(
                    "the database is at schema {version}, migrated by a newer release that needs at least schema {compatible_from}; this release only knows schema {known}, so it cannot run against it"
                ));
            }
        }
        let Some(next) = migrations
            .iter()
            .find(|migration| migration.version > schema_version)
        else {
            transaction
                .commit()
                .await
                .map_err(|error| error.to_string())?;
            return Ok(applied);
        };
        transaction
            .batch_execute(next.sql)
            .await
            .map_err(|error| format!("migration {}: {error}", next.version))?;
        transaction
            .execute(
                "INSERT INTO schema_migrations (version, name, compatible_from) VALUES ($1, $2, $3)",
                &[&next.version, &next.name, &next.compatible_from],
            )
            .await
            .map_err(|error| error.to_string())?;
        transaction
            .commit()
            .await
            .map_err(|error| error.to_string())?;
        applied.push(next.version);
    }
}

/// The key a software passkey signs with.
enum SigningKey {
    Es256(EcdsaKeyPair),
    Ed25519(Ed25519KeyPair),
}

/// A passkey a [`SoftwareAuthenticator`] holds.
pub struct SoftwareCredential {
    pub credential_id: Vec<u8>,
    /// The hostname it was made for.
    pub rp_id: String,
    pub user_handle: Vec<u8>,
    /// The signature counter it last sent.
    pub sign_count: u32,
    /// Whether the counter goes up by one for each sign-in; an authenticator without a counter always
    /// sends zero.
    pub counts: bool,
    key: SigningKey,
}

/// A software authenticator for tests: it makes ES256 and Ed25519 passkeys with `ring` and answers
/// ceremonies in the JSON a browser relays, user present and verified, with no attestation statement.
/// It exercises the ceremonies from start to finish; it is no known-answer vector, and verification is
/// held to the published ones in `webauthn`'s own tests.
pub struct SoftwareAuthenticator {
    random: SystemRandom,
    pub credentials: Vec<SoftwareCredential>,
}

impl Default for SoftwareAuthenticator {
    fn default() -> Self {
        Self {
            random: SystemRandom::new(),
            credentials: Vec::new(),
        }
    }
}

fn text<'a>(options: &'a Value, pointer: &str) -> Result<&'a str, String> {
    options
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("the options have no {pointer}"))
}

fn rp_id_hash(rp_id: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, rp_id.as_bytes())
        .as_ref()
        .to_vec()
}

impl SoftwareAuthenticator {
    /// Answer the creation options `options` with a new passkey that signs with `algorithm`, as a browser
    /// at `origin` relays it: the registration credential's JSON.
    pub fn register(
        &mut self,
        options: &Value,
        origin: &str,
        algorithm: Algorithm,
    ) -> Result<Value, String> {
        let rp_id = text(options, "/rp/id")?.to_owned();
        let challenge = text(options, "/challenge")?;
        let user_handle =
            base64url::decode(text(options, "/user/id")?).ok_or("the user id is not base64url")?;
        let offered = options["pubKeyCredParams"]
            .as_array()
            .is_some_and(|parameters| {
                parameters.iter().any(|parameter| {
                    parameter["alg"].as_i64() == Some(i64::from(algorithm.identifier()))
                })
            });
        if !offered {
            return Err(format!("{algorithm:?} is not offered"));
        }
        if let Some(excluded) = options["excludeCredentials"].as_array() {
            let held = excluded.iter().any(|descriptor| {
                self.credentials.iter().any(|credential| {
                    credential.rp_id == rp_id
                        && descriptor["id"].as_str()
                            == Some(base64url::encode(&credential.credential_id).as_str())
                })
            });
            if held {
                return Err("a passkey the options exclude is held here".to_owned());
            }
        }
        let mut credential_id = vec![0u8; 16];
        self.random
            .fill(&mut credential_id)
            .map_err(|_| "no random bytes")?;
        let (key, cose_key) = match algorithm {
            Algorithm::Es256 => {
                let pkcs8 =
                    EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.random)
                        .map_err(|_| "no ES256 key")?;
                let pair = EcdsaKeyPair::from_pkcs8(
                    &ECDSA_P256_SHA256_ASN1_SIGNING,
                    pkcs8.as_ref(),
                    &self.random,
                )
                .map_err(|_| "no ES256 key")?;
                let point = pair.public_key().as_ref();
                let (x, y) = point
                    .get(1..33)
                    .zip(point.get(33..65))
                    .ok_or("an ES256 public key that is not an uncompressed point")?;
                // {1: 2, 3: -7, -1: 1, -2: x, -3: y}
                let mut cose_key = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21, 0x58, 0x20];
                cose_key.extend_from_slice(x);
                cose_key.extend_from_slice(&[0x22, 0x58, 0x20]);
                cose_key.extend_from_slice(y);
                (SigningKey::Es256(pair), cose_key)
            }
            Algorithm::Ed25519 => {
                let pkcs8 =
                    Ed25519KeyPair::generate_pkcs8(&self.random).map_err(|_| "no Ed25519 key")?;
                let pair =
                    Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| "no Ed25519 key")?;
                // {1: 1, 3: -8, -1: 6, -2: x}
                let mut cose_key = vec![0xa4, 0x01, 0x01, 0x03, 0x27, 0x20, 0x06, 0x21, 0x58, 0x20];
                cose_key.extend_from_slice(pair.public_key().as_ref());
                (SigningKey::Ed25519(pair), cose_key)
            }
            Algorithm::Rs256 => {
                return Err("the software authenticator makes no RSA keys".to_owned());
            }
        };
        let client_data_json = json!({
            "type": "webauthn.create",
            "challenge": challenge,
            "origin": origin,
            "crossOrigin": false,
        })
        .to_string();
        // User present and verified, attested credential data included, counter zero, AAGUID zero.
        let mut authenticator_data = rp_id_hash(&rp_id);
        authenticator_data.push(0x45);
        authenticator_data.extend_from_slice(&[0; 4]);
        authenticator_data.extend_from_slice(&[0; 16]);
        authenticator_data.extend_from_slice(&16u16.to_be_bytes());
        authenticator_data.extend_from_slice(&credential_id);
        authenticator_data.extend_from_slice(&cose_key);
        // {"fmt": "none", "attStmt": {}, "authData": bytes}
        let mut attestation_object = vec![0xa3, 0x63];
        attestation_object.extend_from_slice(b"fmt");
        attestation_object.push(0x64);
        attestation_object.extend_from_slice(b"none");
        attestation_object.push(0x67);
        attestation_object.extend_from_slice(b"attStmt");
        attestation_object.push(0xa0);
        attestation_object.push(0x68);
        attestation_object.extend_from_slice(b"authData");
        let length =
            u16::try_from(authenticator_data.len()).map_err(|_| "authenticator data too long")?;
        attestation_object.push(0x59);
        attestation_object.extend_from_slice(&length.to_be_bytes());
        attestation_object.extend_from_slice(&authenticator_data);

        let id = base64url::encode(&credential_id);
        self.credentials.push(SoftwareCredential {
            credential_id,
            rp_id,
            user_handle,
            sign_count: 0,
            counts: true,
            key,
        });
        Ok(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "clientDataJSON": base64url::encode(client_data_json.as_bytes()),
                "attestationObject": base64url::encode(&attestation_object),
                "transports": ["internal"],
            },
            "clientExtensionResults": {},
            "authenticatorAttachment": "platform",
        }))
    }

    /// Answer the request options `options` with the first passkey held for their RP ID, as a browser at
    /// `origin` relays it: the authentication credential's JSON.
    pub fn sign_in(&mut self, options: &Value, origin: &str) -> Result<Value, String> {
        let rp_id = text(options, "/rpId")?;
        let index = self
            .credentials
            .iter()
            .position(|credential| credential.rp_id == rp_id)
            .ok_or_else(|| format!("no passkey is held for {rp_id}"))?;
        self.sign_in_with(index, options, origin)
    }

    /// Answer the request options `options` with the passkey at `index`, signed for the options' RP ID
    /// whatever hostname it was made for: what a browser never sends, and a tampered client might.
    pub fn sign_in_with(
        &mut self,
        index: usize,
        options: &Value,
        origin: &str,
    ) -> Result<Value, String> {
        let rp_id = text(options, "/rpId")?;
        let challenge = text(options, "/challenge")?;
        let random = &self.random;
        let credential = self
            .credentials
            .get_mut(index)
            .ok_or_else(|| format!("no passkey {index} is held"))?;
        if credential.counts {
            credential.sign_count = credential
                .sign_count
                .checked_add(1)
                .ok_or("the signature counter ran out")?;
        }
        let client_data_json = json!({
            "type": "webauthn.get",
            "challenge": challenge,
            "origin": origin,
            "crossOrigin": false,
        })
        .to_string();
        // User present and verified, and the counter.
        let mut authenticator_data = rp_id_hash(rp_id);
        authenticator_data.push(0x05);
        authenticator_data.extend_from_slice(&credential.sign_count.to_be_bytes());
        let mut message = authenticator_data.clone();
        message.extend_from_slice(
            digest::digest(&digest::SHA256, client_data_json.as_bytes()).as_ref(),
        );
        let signature = match &credential.key {
            SigningKey::Es256(pair) => pair
                .sign(random, &message)
                .map_err(|_| "signing failed")?
                .as_ref()
                .to_vec(),
            SigningKey::Ed25519(pair) => pair.sign(&message).as_ref().to_vec(),
        };
        let id = base64url::encode(&credential.credential_id);
        Ok(json!({
            "id": id,
            "rawId": id,
            "type": "public-key",
            "response": {
                "clientDataJSON": base64url::encode(client_data_json.as_bytes()),
                "authenticatorData": base64url::encode(&authenticator_data),
                "signature": base64url::encode(&signature),
                "userHandle": base64url::encode(&credential.user_handle),
            },
            "clientExtensionResults": {},
            "authenticatorAttachment": "platform",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrate::schema_version;

    /// A digest of the `siphon_pbx` schema (every column with its type, nullability and default) and of the
    /// applied-migration rows, so two databases can be compared for being the same schema.
    async fn catalog_digest(test: &TestDatabase) -> (String, String) {
        let connection = test.database.get().await.expect("connection");
        let columns: String = connection
            .query_one(
                "SELECT coalesce(md5(string_agg(concat_ws('|', table_name, column_name, data_type, \
                 is_nullable, column_default), E'\\n' ORDER BY table_name, column_name)), '') \
                 FROM information_schema.columns WHERE table_schema = 'siphon_pbx'",
                &[],
            )
            .await
            .expect("columns")
            .get(0);
        let migrations: String = connection
            .query_one(
                "SELECT coalesce(string_agg(concat_ws('|', version, name, compatible_from), E'\\n' \
                 ORDER BY version), '') FROM siphon_pbx.schema_migrations",
                &[],
            )
            .await
            .expect("schema_migrations")
            .get(0);
        (columns, migrations)
    }

    #[test]
    fn a_changed_migration_gives_a_different_template_name() {
        let original = template_name(MIGRATIONS);
        assert!(original.starts_with(TEMPLATE_PREFIX));
        assert!(original.len() <= 63, "a Postgres identifier is 63 bytes");
        assert_eq!(original, template_name(MIGRATIONS), "the name is stable");

        let mut changed = MIGRATIONS.to_vec();
        let last = changed.last_mut().expect("migrations");
        last.sql = "SELECT 1";
        assert_ne!(original, template_name(&changed));

        let mut renamed = MIGRATIONS.to_vec();
        renamed.last_mut().expect("migrations").name = "renamed";
        assert_ne!(original, template_name(&renamed));

        assert_ne!(original, template_name(&MIGRATIONS[..MIGRATIONS.len() - 1]));
    }

    #[test]
    fn the_template_of_another_utc_day_has_another_name() {
        let day = jiff::civil::date(2026, 12, 17);
        let next = jiff::civil::date(2026, 12, 18);
        let today = template_name_on(MIGRATIONS, day);
        assert_eq!(
            today,
            template_name_on(MIGRATIONS, day),
            "stable within a day"
        );
        assert_ne!(today, template_name_on(MIGRATIONS, next));
        assert!(today.ends_with("_20261217"), "{today}");
        assert!(
            today.len() <= 63,
            "a Postgres identifier is 63 bytes: {today}"
        );
    }

    #[tokio::test]
    async fn a_template_copy_is_the_same_schema_as_a_migrated_database() {
        let cloned = TestDatabase::migrated().await.expect("clone");
        let migrated = TestDatabase::migrated_by_running(latest_version())
            .await
            .expect("migrated");
        assert_eq!(
            catalog_digest(&cloned).await,
            catalog_digest(&migrated).await
        );
        let connection = cloned.database.get().await.expect("connection");
        assert_eq!(
            schema_version(&*connection).await.expect("version"),
            latest_version()
        );
        drop(connection);
        cloned.finish().await.expect("finish");
        migrated.finish().await.expect("finish");
    }

    #[tokio::test]
    async fn concurrent_migrated_calls_get_independent_current_databases() {
        let mut tasks = Vec::new();
        for _ in 0..8 {
            tasks.push(tokio::spawn(TestDatabase::migrated()));
        }
        let mut databases = Vec::new();
        for task in tasks {
            databases.push(task.await.expect("join").expect("database"));
        }
        for database in &databases {
            let connection = database.database.get().await.expect("connection");
            assert_eq!(
                schema_version(&*connection).await.expect("version"),
                latest_version()
            );
        }
        // A write in one is invisible in the others.
        databases[0]
            .database
            .get()
            .await
            .expect("connection")
            .batch_execute("CREATE TABLE only_in_the_first (id integer)")
            .await
            .expect("create");
        for database in &databases[1..] {
            let present: bool = database
                .database
                .get()
                .await
                .expect("connection")
                .query_one("SELECT to_regclass('only_in_the_first') IS NOT NULL", &[])
                .await
                .expect("query")
                .get(0);
            assert!(!present);
        }
        let mut names: Vec<&str> = databases
            .iter()
            .map(|database| database.name.as_str())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 8);
        for database in databases {
            database.finish().await.expect("finish");
        }
    }

    #[tokio::test]
    async fn an_older_version_is_still_migrated_by_running_the_migrations() {
        let older = TestDatabase::migrated_to(1).await.expect("older");
        let connection = older.database.get().await.expect("connection");
        assert_eq!(schema_version(&*connection).await.expect("version"), 1);
        drop(connection);
        older.finish().await.expect("finish");
    }
}
