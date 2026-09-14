//! Support for integration tests against a real Postgres: each test gets a fresh, migrated
//! database of its own and drops it when done.
//!
//! Compiled only with the `postgres-tests` feature. The server is found through
//! `SIPHON_PBX_TEST_DATABASE_URL`, a URL for a role allowed to create databases.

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
            database: Database::with_postgres_config(config, 8),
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
