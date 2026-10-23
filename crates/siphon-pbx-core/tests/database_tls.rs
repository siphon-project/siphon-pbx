//! TLS to Postgres against a real server: the oracle for the connector in `db::tls`.
//!
//! The server is the one SIPHON_PBX_TEST_DATABASE_URL names (a superuser's URL on 127.0.0.1, as CI's
//! service container is). Each test turns TLS on in it with a certificate from
//! `tests/fixtures/database-tls`: the files are written into its data directory with `lo_export`, and
//! `ALTER SYSTEM` plus a reload points `ssl_cert_file` and `ssl_key_file` at them. Nothing else changes, so
//! every other test, connecting in plaintext, is unaffected; the server keeps TLS on afterwards.
//!
//! Postgres computes its own `tls-server-end-point` hash of the certificate it serves, so a SCRAM
//! exchange with `channel_binding=require` succeeds only when ours is the same: that is what checks the
//! digest each signature algorithm is given, independently of anything this repository computes.
//!
//! The tests share one server's TLS settings, so they take turns.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::testing::TEST_DATABASE_URL;
use tokio::sync::Mutex;

/// The server's TLS settings belong to whichever test holds this.
static SERVER: Mutex<()> = Mutex::const_new(());

fn server() -> tokio_postgres::Config {
    std::env::var(TEST_DATABASE_URL)
        .expect("SIPHON_PBX_TEST_DATABASE_URL")
        .parse()
        .expect("a Postgres URL")
}

fn port() -> u16 {
    server().get_ports().first().copied().unwrap_or(5432)
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/database-tls")
        .join(name)
}

/// A plaintext superuser connection, which these tests set the server up through.
async fn superuser() -> tokio_postgres::Client {
    let (client, connection) = server()
        .connect(tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(connection);
    client
}

/// Write `bytes` to `path` on the server, as the server's own user.
async fn write_on_server(client: &tokio_postgres::Client, bytes: &[u8], path: &str) {
    let object: u32 = client
        .query_one("SELECT lo_from_bytea(0, $1)", &[&bytes])
        .await
        .expect("large object")
        .get(0);
    client
        .execute("SELECT lo_export($1, $2)", &[&object, &path])
        .await
        .expect("lo_export");
    client
        .execute("SELECT lo_unlink($1)", &[&object])
        .await
        .expect("lo_unlink");
}

/// Have the server serve the leaf `name` (its `.crt` and `.key`), and wait until it does.
async fn serve(name: &str) {
    let client = superuser().await;
    let directory: String = client
        .query_one("SELECT current_setting('data_directory')", &[])
        .await
        .expect("data directory")
        .get(0);
    let certificate = format!("{directory}/siphon_pbx_test_{name}.crt");
    let key = format!("{directory}/siphon_pbx_test_{name}.key");
    write_on_server(
        &client,
        &std::fs::read(fixture(&format!("{name}.crt"))).expect("certificate"),
        &certificate,
    )
    .await;
    write_on_server(
        &client,
        &std::fs::read(fixture(&format!("{name}.key"))).expect("key"),
        &key,
    )
    .await;
    // lo_export leaves a file readable by all, and Postgres refuses a key anyone but its owner can read.
    let chmod: String = client
        .query_one(
            "SELECT format('COPY (SELECT 1) TO PROGRAM %L', 'chmod 600 ' || quote_ident($1::text))",
            &[&key],
        )
        .await
        .expect("format")
        .get(0);
    client.batch_execute(&chmod).await.expect(&chmod);
    for (setting, value) in [
        ("ssl_cert_file", certificate.as_str()),
        ("ssl_key_file", key.as_str()),
        ("ssl", "on"),
    ] {
        let statement: String = client
            .query_one(
                "SELECT format('ALTER SYSTEM SET %I = %L', $1::text, $2::text)",
                &[&setting, &value],
            )
            .await
            .expect("format")
            .get(0);
        client.batch_execute(&statement).await.expect(&statement);
    }
    client
        .execute("SELECT pg_reload_conf()", &[])
        .await
        .expect("reload");
    // A reload is a signal; a new backend sees the new settings once the postmaster has read them.
    for _ in 0..100 {
        let current: String = superuser()
            .await
            .query_one("SELECT current_setting('ssl_cert_file')", &[])
            .await
            .expect("setting")
            .get(0);
        if current == certificate {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the server never took up {certificate}");
}

/// The test server reached at `host` with `query`, in the form docs/configuration.md gives.
fn url(host: &str, query: &str) -> tokio_postgres::Config {
    let base = server();
    let mut config: tokio_postgres::Config = format!("postgresql://{host}:{}/{query}", port())
        .parse()
        .expect("a Postgres URL");
    config.user(base.get_user().expect("a user"));
    if let Some(password) = base.get_password() {
        config.password(password);
    }
    config.dbname(base.get_dbname().unwrap_or("postgres"));
    config
}

const VERIFIED: &str = "?sslmode=require&channel_binding=require";

/// Connect through the pool and say whether the session is encrypted, as the server sees it.
/// An error and every error under it: what failed in a handshake is in a source, not the top message.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

async fn session_is_encrypted(
    config: tokio_postgres::Config,
    ca_file: Option<&Path>,
) -> Result<bool, String> {
    let database =
        Database::with_postgres_config(config, 1, ca_file).map_err(|error| error.to_string())?;
    let connection = database.get().await.map_err(|error| chain(&error))?;
    let row = connection
        .query_one(
            "SELECT ssl FROM pg_stat_ssl WHERE pid = pg_backend_pid()",
            &[],
        )
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.get(0))
}

#[tokio::test]
async fn scram_with_channel_binding_succeeds_for_each_digest_the_server_hashes_with() {
    let _turn = SERVER.lock().await;
    let bundle = fixture("ca-bundle.crt");
    for leaf in ["rsa-sha256", "ecdsa-sha384", "rsa-sha512"] {
        serve(leaf).await;
        assert_eq!(
            session_is_encrypted(url("127.0.0.1", VERIFIED), Some(&bundle)).await,
            Ok(true),
            "{leaf}"
        );
    }
}

#[tokio::test]
async fn an_ed25519_certificate_has_no_binding_so_requiring_one_fails() {
    let _turn = SERVER.lock().await;
    serve("ed25519").await;
    let bundle = fixture("ca-bundle.crt");
    let refused = session_is_encrypted(url("127.0.0.1", VERIFIED), Some(&bundle))
        .await
        .expect_err("no binding to give");
    assert!(refused.contains("channel binding"), "{refused}");
    // The certificate itself is fine: without asking for a binding, the same connection is made.
    assert_eq!(
        session_is_encrypted(
            url("127.0.0.1", "?sslmode=require&channel_binding=prefer"),
            Some(&bundle)
        )
        .await,
        Ok(true)
    );
}

#[tokio::test]
async fn a_certificate_no_trusted_ca_signed_is_refused() {
    let _turn = SERVER.lock().await;
    serve("rsa-sha256").await;
    let refused = session_is_encrypted(url("127.0.0.1", VERIFIED), Some(&fixture("other-ca.crt")))
        .await
        .expect_err("another CA's certificate");
    assert!(refused.contains("UnknownIssuer"), "{refused}");
    // Nor do the web roots trust a private CA: the CA file is what makes it verifiable.
    let refused = session_is_encrypted(url("127.0.0.1", VERIFIED), None)
        .await
        .expect_err("not a public CA");
    assert!(refused.contains("UnknownIssuer"), "{refused}");
    // Positive control: the CA that did sign it.
    assert_eq!(
        session_is_encrypted(url("127.0.0.1", VERIFIED), Some(&fixture("ca-rsa.crt"))).await,
        Ok(true)
    );
}

#[tokio::test]
async fn a_certificate_for_another_host_is_refused() {
    let _turn = SERVER.lock().await;
    serve("rsa-sha256").await;
    let bundle = fixture("ca-bundle.crt");
    // localhost reaches the same server, but the certificate names 127.0.0.1, ::1 and postgres.test.
    let refused = session_is_encrypted(url("localhost", VERIFIED), Some(&bundle))
        .await
        .expect_err("a name the certificate does not carry");
    assert!(refused.contains("not valid for name"), "{refused}");
    assert_eq!(
        session_is_encrypted(url("127.0.0.1", VERIFIED), Some(&bundle)).await,
        Ok(true)
    );
}

#[tokio::test]
async fn without_sslmode_require_the_connection_stays_plaintext() {
    let _turn = SERVER.lock().await;
    serve("rsa-sha256").await;
    // The server offers TLS; only require takes it.
    for query in ["?sslmode=disable", "?sslmode=prefer", ""] {
        assert_eq!(
            session_is_encrypted(url("127.0.0.1", query), None).await,
            Ok(false),
            "{query:?}"
        );
    }
    assert_eq!(
        session_is_encrypted(
            url("127.0.0.1", "?sslmode=require"),
            Some(&fixture("ca-bundle.crt"))
        )
        .await,
        Ok(true)
    );
}
