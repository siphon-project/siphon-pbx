//! A small Postgres connection pool: at most `pool_size` connections, idle ones reused.
//!
//! Hand-rolled on purpose. It is a semaphore over a list of clients; a pooling crate would add a
//! dependency for forty lines. Connections are plain TCP: the database lives on the compose
//! network next to siphon-pbx. A database reached over an untrusted network needs TLS, which is
//! not supported yet.

use std::ops::{Deref, DerefMut};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_postgres::{Client, NoTls};

use crate::config::DatabaseConfig;
use crate::error::{Error, Result};

/// A configuration the pool cannot use.
#[derive(Debug, thiserror::Error)]
pub enum DatabaseSetupError {
    #[error("database.url is not a valid Postgres URL: {0}")]
    Url(tokio_postgres::Error),
    #[error("cannot read the database password from {path}: {source}")]
    PasswordFile {
        path: std::path::PathBuf,
        source: std::io::Error,
    },
}

struct Inner {
    config: tokio_postgres::Config,
    idle: Mutex<Vec<Client>>,
    permits: Arc<Semaphore>,
}

/// The pool. Cheap to clone; every clone shares the same connections.
#[derive(Clone)]
pub struct Database {
    inner: Arc<Inner>,
}

/// A connection borrowed from the pool, returned to it when dropped.
pub struct Connection {
    client: Option<Client>,
    inner: Arc<Inner>,
    _permit: OwnedSemaphorePermit,
}

impl Database {
    /// A pool for `config`. Nothing connects until the first [`Database::get`].
    pub fn new(config: &DatabaseConfig) -> std::result::Result<Self, DatabaseSetupError> {
        let mut postgres: tokio_postgres::Config =
            config.url.parse().map_err(DatabaseSetupError::Url)?;
        if let Some(path) = &config.password_file {
            let password = std::fs::read_to_string(path).map_err(|source| {
                DatabaseSetupError::PasswordFile {
                    path: path.clone(),
                    source,
                }
            })?;
            postgres.password(password.trim_end_matches(['\r', '\n']));
        }
        Ok(Self::with_postgres_config(postgres, config.pool_size))
    }

    /// A pool over an already built Postgres configuration.
    pub fn with_postgres_config(mut postgres: tokio_postgres::Config, pool_size: usize) -> Self {
        postgres.application_name("siphon-pbx");
        postgres.connect_timeout(Duration::from_secs(10));
        Self {
            inner: Arc::new(Inner {
                config: postgres,
                idle: Mutex::new(Vec::new()),
                permits: Arc::new(Semaphore::new(pool_size)),
            }),
        }
    }

    /// Borrow a connection, waiting while all of them are in use.
    pub async fn get(&self) -> Result<Connection> {
        let permit = Arc::clone(&self.inner.permits)
            .acquire_owned()
            .await
            .map_err(|_| Error::Invalid("the database pool is closed".to_owned()))?;
        let reusable = self.take_idle();
        let client = match reusable {
            Some(client) => client,
            None => self.connect().await?,
        };
        Ok(Connection {
            client: Some(client),
            inner: Arc::clone(&self.inner),
            _permit: permit,
        })
    }

    fn take_idle(&self) -> Option<Client> {
        let mut idle = self
            .inner
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Some(client) = idle.pop() {
            if !client.is_closed() {
                return Some(client);
            }
        }
        None
    }

    async fn connect(&self) -> Result<Client> {
        let (client, connection) = self.inner.config.connect(NoTls).await?;
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                tracing::error!(%error, "postgres connection failed");
            }
        });
        Ok(client)
    }

    /// Wait until Postgres answers, retrying every two seconds up to `attempts` times. A compose
    /// stack starts the database and siphon-pbx together; the database is usually a moment behind.
    pub async fn wait_until_reachable(&self, attempts: u32) -> Result<()> {
        let mut attempt = 1;
        loop {
            match self.get().await {
                Ok(connection) => {
                    connection.simple_query("SELECT 1").await?;
                    return Ok(());
                }
                Err(error) if attempt < attempts => {
                    tracing::warn!(%error, attempt, "database not reachable yet, retrying");
                    attempt += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Deref for Connection {
    type Target = Client;

    fn deref(&self) -> &Client {
        // Only `Drop` takes the client out.
        match &self.client {
            Some(client) => client,
            None => unreachable!("a connection's client is only taken when it is dropped"),
        }
    }
}

impl DerefMut for Connection {
    fn deref_mut(&mut self) -> &mut Client {
        match &mut self.client {
            Some(client) => client,
            None => unreachable!("a connection's client is only taken when it is dropped"),
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(client) = self.client.take()
            && !client.is_closed()
        {
            self.inner
                .idle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(client);
        }
    }
}
