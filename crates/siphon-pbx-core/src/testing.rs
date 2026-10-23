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

impl TestDatabase {
    /// Create an empty database, without running migrations.
    pub async fn empty() -> Result<Self, String> {
        let url = std::env::var(TEST_DATABASE_URL).map_err(|_| {
            format!(
                "{TEST_DATABASE_URL} must name a Postgres server for the postgres-tests feature"
            )
        })?;
        let server: tokio_postgres::Config = url
            .parse()
            .map_err(|error| format!("{TEST_DATABASE_URL} is not a Postgres URL: {error}"))?;
        let name = format!(
            "siphon_pbx_test_{}",
            random_hex(6).map_err(|error| error.to_string())?
        );
        connect(&server)
            .await?
            .batch_execute(&format!("CREATE DATABASE {name}"))
            .await
            .map_err(|error| format!("cannot create {name}: {error}"))?;
        let mut config = server.clone();
        config.dbname(&name);
        Ok(Self {
            database: Database::with_postgres_config(config, 8, None)
                .map_err(|error| error.to_string())?,
            name,
            server,
        })
    }

    /// Create a database with this release's migrations applied.
    pub async fn migrated() -> Result<Self, String> {
        Self::migrated_to(latest_version()).await
    }

    /// Create a database with this release's migrations applied up to schema `version`, as an older
    /// release left it, so a test can store what that release wrote before the later migrations run.
    pub async fn migrated_to(version: i32) -> Result<Self, String> {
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
