//! siphon-pbx on a managed or highly available Postgres, against a real server: the privilege split
//! `init-database` makes (`database_roles`), and the pool retrying what a failover interrupts (`db`).
//!
//! The roles each test makes are named for the test, never the shipped `siphon_sip`, so a shared test server's
//! other databases are not disturbed; the one exception is `siphon_sip_auth`, which migration 0008 names
//! outright, and which is only ever created when missing, never changed or dropped.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL, a superuser's URL.

#![cfg(feature = "postgres-tests")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

use siphon_pbx_core::database_roles::{self, BackendLogin, Roles, Setup};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::migrate::{MIGRATIONS, latest_version, migrate};
use siphon_pbx_core::password::random_hex;
use siphon_pbx_core::testing::{TEST_DATABASE_URL, TestDatabase};

fn server() -> tokio_postgres::Config {
    std::env::var(TEST_DATABASE_URL)
        .expect("SIPHON_PBX_TEST_DATABASE_URL")
        .parse()
        .expect("a Postgres URL")
}

/// A name no other test uses.
fn unique(prefix: &str) -> String {
    format!("{prefix}_{}", random_hex(5).expect("random"))
}

async fn superuser(database: &Database) -> siphon_pbx_core::db::Connection {
    database.get().await.expect("connection")
}

async fn database_name(database: &Database) -> String {
    superuser(database)
        .await
        .query_one("SELECT current_database()::text", &[])
        .await
        .expect("name")
        .get(0)
}

/// A login role that may not manage roles, as a managed Postgres gives an application.
async fn ordinary_role(admin: &Database, name: &str, password: &str) {
    superuser(admin)
        .await
        .batch_execute(&format!(
            "CREATE ROLE {name} LOGIN NOSUPERUSER NOCREATEROLE NOCREATEDB PASSWORD '{password}'"
        ))
        .await
        .expect("create role");
}

/// A pool connecting as `user` to `database`.
fn pool_as(user: &str, password: &str, database: &str) -> Database {
    let mut config = server();
    config.user(user).password(password).dbname(database);
    Database::with_postgres_config(config, 2, None).expect("pool")
}

async fn finish(test: TestDatabase, roles: &[&str]) {
    let server = server();
    test.finish().await.expect("drop database");
    let (client, connection) = server
        .connect(tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(connection);
    for role in roles {
        client
            .batch_execute(&format!("DROP ROLE IF EXISTS {role}"))
            .await
            .expect("drop role");
    }
}

async fn flag(
    database: &Database,
    sql: &str,
    parameters: &[&(dyn tokio_postgres::types::ToSql + Sync)],
) -> bool {
    superuser(database)
        .await
        .query_one(sql, parameters)
        .await
        .expect(sql)
        .get(0)
}

async fn can_log_in(user: &str, password: &str, database: &str) -> bool {
    let mut config = server();
    config.user(user).password(password).dbname(database);
    config.connect(tokio_postgres::NoTls).await.is_ok()
}

#[tokio::test]
async fn init_database_creates_exactly_the_roles_and_grants() {
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let suffix = random_hex(5).expect("random");
    let runtime = format!("runtime_{suffix}");
    let auth = format!("auth_{suffix}");
    let login = format!("login_{suffix}");
    ordinary_role(&test.database, &runtime, "runtime-password").await;
    let roles = Roles {
        auth: &auth,
        login: &login,
    };
    let ours = |database: &Database| {
        let database = database.clone();
        let pattern = format!("%\\_{suffix}");
        async move {
            let rows = superuser(&database)
                .await
                .query(
                    "SELECT rolname::text FROM pg_roles WHERE rolname LIKE $1 ORDER BY rolname",
                    &[&pattern],
                )
                .await
                .expect("roles");
            rows.iter()
                .map(|row| row.get::<_, String>(0))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(ours(&test.database).await, vec![runtime.clone()]);
    let may = |role: &str, privileges: &str, on_database: bool| {
        let (role, privileges, name) = (role.to_owned(), privileges.to_owned(), name.clone());
        let database = test.database.clone();
        async move {
            if on_database {
                flag(
                    &database,
                    "SELECT has_database_privilege($1, $2, $3)",
                    &[&role, &name, &privileges],
                )
                .await
            } else {
                flag(
                    &database,
                    "SELECT has_schema_privilege($1, 'public', $2)",
                    &[&role, &privileges],
                )
                .await
            }
        }
    };
    // Postgres 15 and later: an ordinary role may not create in `public` until it is granted.
    assert!(
        !may(&runtime, "CREATE", false).await,
        "the runtime could create in public before"
    );

    let lines = database_roles::init(
        &test.database,
        &Setup {
            roles,
            runtime: &runtime,
            database: &name,
            login_password: Some("abc123"),
        },
    )
    .await
    .expect("init");
    assert!(
        lines
            .iter()
            .any(|line| line == &format!("role {auth}: created")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line == &format!("role {login}: created")),
        "{lines:?}"
    );

    // Exactly the two roles, with exactly the attributes they need.
    let mut expected = vec![auth.clone(), login.clone(), runtime.clone()];
    expected.sort();
    assert_eq!(ours(&test.database).await, expected);
    let attributes = |role: &str| {
        let role = role.to_owned();
        let database = test.database.clone();
        async move {
            let row = superuser(&database)
                .await
                .query_one(
                    "SELECT rolcanlogin, rolsuper, rolcreaterole, rolcreatedb FROM pg_roles WHERE rolname = $1",
                    &[&role],
                )
                .await
                .expect("attributes");
            (
                row.get::<_, bool>(0),
                row.get::<_, bool>(1),
                row.get::<_, bool>(2),
                row.get::<_, bool>(3),
            )
        }
    };
    assert_eq!(attributes(&auth).await, (false, false, false, false));
    assert_eq!(attributes(&login).await, (true, false, false, false));
    assert_eq!(
        attributes(&runtime).await,
        (true, false, false, false),
        "init-database gave the runtime a role attribute"
    );
    assert!(
        flag(
            &test.database,
            "SELECT pg_has_role($1, $2, 'MEMBER')",
            &[&login, &auth]
        )
        .await
    );
    assert!(
        can_log_in(&login, "abc123", &name).await,
        "the login role's password was not set"
    );

    // The runtime: connect, and create (the schema siphon-pbx lives in) and use temporary tables in the
    // database. Nothing is granted in public: siphon-pbx creates nothing there.
    assert!(may(&runtime, "CONNECT, CREATE, TEMPORARY", true).await);
    assert!(
        !may(&runtime, "CREATE", false).await,
        "init-database granted the runtime the right to create in public"
    );
    // Its search path is the schema, with public behind it for a release that knows nothing of the schema.
    assert!(
        flag(
            &test.database,
            "SELECT 'search_path=siphon_pbx, public' = ANY (rolconfig) FROM pg_roles WHERE rolname = $1",
            &[&runtime]
        )
        .await,
        "the runtime role's search_path was not set"
    );
    assert!(
        lines
            .iter()
            .any(|line| line == &format!("role {runtime}: search_path is siphon_pbx, public")),
        "{lines:?}"
    );
    // The auth role: connect, and create nothing. Its use of the schema is the migration's grant, since
    // the schema is the runtime's.
    assert!(may(&auth, "CONNECT", true).await);
    assert!(
        !may(&auth, "CREATE", false).await,
        "the auth role may create in public"
    );
    assert!(
        !may(&auth, "CREATE", true).await,
        "the auth role may create schemas"
    );

    // Run again, as every start does: nothing new, and a rotated password takes effect.
    let again = database_roles::init(
        &test.database,
        &Setup {
            roles,
            runtime: &runtime,
            database: &name,
            login_password: Some("def456"),
        },
    )
    .await
    .expect("init again");
    assert!(
        again
            .iter()
            .any(|line| line == &format!("role {auth}: already there")),
        "{again:?}"
    );
    assert_eq!(ours(&test.database).await, expected);
    assert!(can_log_in(&login, "def456", &name).await);
    assert!(
        !can_log_in(&login, "abc123", &name).await,
        "the old password still works"
    );

    finish(test, &[&login, &auth, &runtime]).await;
}

#[tokio::test]
async fn init_database_reports_a_role_setting_the_server_refuses_and_still_does_the_rest() {
    // An administrator that may create roles and owns the database, but did not make the runtime role, so
    // it may not give that role a setting: what a managed server's administrator can look like.
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let suffix = random_hex(5).expect("random");
    let (admin, runtime, auth) = (
        format!("admin_{suffix}"),
        format!("runtime_{suffix}"),
        format!("auth_{suffix}"),
    );
    ordinary_role(&test.database, &runtime, "runtime-password").await;
    superuser(&test.database)
        .await
        .batch_execute(&format!(
            "CREATE ROLE {admin} LOGIN CREATEROLE PASSWORD 'admin-password';
             ALTER DATABASE {name} OWNER TO {admin};"
        ))
        .await
        .expect("administrator");
    let as_admin = pool_as(&admin, "admin-password", &name);
    let lines = database_roles::init(
        &as_admin,
        &Setup {
            roles: Roles {
                auth: &auth,
                login: "unused",
            },
            runtime: &runtime,
            database: &name,
            login_password: None,
        },
    )
    .await
    .expect("init");
    assert!(
        lines.iter().any(|line| line
            == &format!(
                "role {runtime}: search_path left alone, the server does not let this role set it; siphon-pbx sets it on every connection"
            )),
        "{lines:?}"
    );
    // The rest was done, and the refused statement left no setting behind.
    assert!(
        flag(
            &test.database,
            "SELECT has_database_privilege($1, $2, 'CREATE')",
            &[&runtime, &name]
        )
        .await
    );
    assert!(
        flag(
            &test.database,
            "SELECT rolconfig IS NULL FROM pg_roles WHERE rolname = $1",
            &[&runtime]
        )
        .await
    );
    drop(as_admin);
    finish(test, &[&auth, &runtime, &admin]).await;
}

#[tokio::test]
async fn init_database_refuses_a_runtime_role_that_does_not_exist() {
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let auth = unique("auth");
    let error = database_roles::init(
        &test.database,
        &Setup {
            roles: Roles {
                auth: &auth,
                login: "unused",
            },
            runtime: "nobody_by_this_name",
            database: &name,
            login_password: None,
        },
    )
    .await
    .expect_err("no runtime role");
    assert!(error.to_string().contains("nobody_by_this_name"), "{error}");
    assert!(
        !flag(
            &test.database,
            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)",
            &[&auth]
        )
        .await,
        "a refused init left a role behind"
    );
    finish(test, &[]).await;
}

#[tokio::test]
async fn the_runtime_starts_without_createrole_once_init_database_has_run() {
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let runtime = unique("runtime");
    let login = unique("login");
    ordinary_role(&test.database, &runtime, "runtime-password").await;
    let roles = Roles {
        auth: Roles::SHIPPED.auth,
        login: &login,
    };
    database_roles::init(
        &test.database,
        &Setup {
            roles,
            runtime: &runtime,
            database: &name,
            login_password: Some("0a1b2c"),
        },
    )
    .await
    .expect("init");

    let as_runtime = pool_as(&runtime, "runtime-password", &name);
    assert!(
        !flag(
            &as_runtime,
            "SELECT rolsuper OR rolcreaterole FROM pg_roles WHERE rolname = current_user",
            &[]
        )
        .await,
        "the runtime may manage roles, so this proves nothing"
    );
    database_roles::check_before_migrating(&as_runtime, &roles)
        .await
        .expect("the runtime may migrate");
    // Every migration, as a role that is neither a superuser nor able to create roles.
    let report = {
        let mut connection = as_runtime.get().await.expect("connection");
        migrate(&mut connection, MIGRATIONS)
            .await
            .expect("migrate as the runtime")
    };
    assert_eq!(report.schema_version, latest_version());
    let ready = database_roles::ensure_backend_login(&as_runtime, &roles, "0a1b2c")
        .await
        .expect("the login role is in place");
    assert_eq!(ready, BackendLogin::SetUpByInitDatabase);

    // The login role reads the credentials view, and nothing else.
    let as_login = pool_as(&login, "0a1b2c", &name);
    let connection = as_login.get().await.expect("log in");
    // By the name siphon-sip's query uses: this role has no search path of ours.
    connection
        .query_one("SELECT count(*) FROM siphon_pbx.sip_credentials", &[])
        .await
        .expect("the view");
    let refused = connection
        .query_one("SELECT count(*) FROM siphon_pbx.tenants", &[])
        .await
        .expect_err("a table");
    assert_eq!(
        refused.code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE)
    );
    drop(connection);
    drop(as_login);
    // The auth role may use the schema (the migration granted it, as the schema's owner) and make
    // nothing in it.
    assert!(
        flag(
            &as_runtime,
            "SELECT has_schema_privilege('siphon_sip_auth', 'siphon_pbx', 'USAGE')
                 AND NOT has_schema_privilege('siphon_sip_auth', 'siphon_pbx', 'CREATE')
                 AND pg_get_userbyid((SELECT nspowner FROM pg_namespace WHERE nspname = 'siphon_pbx')) = current_user::text",
            &[]
        )
        .await,
        "the schema is not the runtime's, or the auth role cannot use it"
    );
    drop(as_runtime);
    // The runtime owns everything it migrated; that goes with the database, and then the role can.
    finish(test, &[&login, &runtime]).await;
}

#[tokio::test]
async fn the_runtime_refuses_clearly_when_init_database_has_not_run() {
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let runtime = unique("runtime");
    let auth = unique("auth");
    let login = unique("login");
    ordinary_role(&test.database, &runtime, "runtime-password").await;
    // Everything but the roles, so the roles are the only thing missing.
    superuser(&test.database)
        .await
        .batch_execute(&format!(
            "GRANT CONNECT, CREATE, TEMPORARY ON DATABASE {name} TO {runtime};"
        ))
        .await
        .expect("grants");
    let roles = Roles {
        auth: &auth,
        login: &login,
    };
    let as_runtime = pool_as(&runtime, "runtime-password", &name);

    let refused = database_roles::check_before_migrating(&as_runtime, &roles)
        .await
        .expect_err("no auth role, and the runtime cannot create it")
        .to_string();
    assert!(refused.contains("init-database"), "{refused}");
    assert!(
        refused.contains(&auth) && refused.contains(&runtime),
        "{refused}"
    );
    // Positive control: the same check passes for a role that may create roles, which is a single box.
    database_roles::check_before_migrating(&test.database, &roles)
        .await
        .expect("a superuser may create the role");

    let refused = database_roles::ensure_backend_login(&as_runtime, &roles, "abcdef")
        .await
        .expect_err("no login role, and the runtime cannot create it")
        .to_string();
    assert!(refused.contains("init-database"), "{refused}");
    assert!(
        !flag(
            &test.database,
            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)",
            &[&login]
        )
        .await,
        "a refused start created a role"
    );
    drop(as_runtime);
    finish(test, &[&login, &auth, &runtime]).await;
}

#[tokio::test]
async fn a_runtime_that_may_manage_roles_still_sets_them_up_itself() {
    // What every single-box deployment does, with no admin URL anywhere: the runtime is the superuser.
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let auth = unique("auth");
    let login = unique("login");
    superuser(&test.database)
        .await
        .batch_execute(&format!("CREATE ROLE {auth} NOLOGIN"))
        .await
        .expect("auth role");
    let roles = Roles {
        auth: &auth,
        login: &login,
    };
    let ready = database_roles::ensure_backend_login(&test.database, &roles, "1234ab")
        .await
        .expect("created");
    assert_eq!(ready, BackendLogin::Set);
    assert!(
        flag(
            &test.database,
            "SELECT pg_has_role($1, $2, 'MEMBER')",
            &[&login, &auth]
        )
        .await
    );
    assert!(can_log_in(&login, "1234ab", &name).await);
    // A rotated secret takes effect on the next start.
    let ready = database_roles::ensure_backend_login(&test.database, &roles, "5678cd")
        .await
        .expect("altered");
    assert_eq!(ready, BackendLogin::Set);
    assert!(can_log_in(&login, "5678cd", &name).await);
    assert!(!can_log_in(&login, "1234ab", &name).await);
    finish(test, &[&login, &auth]).await;
}

async fn backend(connection: &siphon_pbx_core::db::Connection) -> i32 {
    connection
        .query_one("SELECT pg_backend_pid()", &[])
        .await
        .expect("pid")
        .get(0)
}

async fn rows(database: &Database) -> i64 {
    superuser(database)
        .await
        .query_one("SELECT count(*) FROM written", &[])
        .await
        .expect("count")
        .get(0)
}

/// A pool of one connection over a fresh database holding one table (in the schema every pool connection
/// has as its search path, which a migration would have made), so every checkout is the same connection
/// until something replaces it.
async fn one_connection() -> (TestDatabase, Database) {
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let mut config = server();
    config.dbname(&name);
    let pool = Database::with_postgres_config(config, 1, None).expect("pool");
    superuser(&pool)
        .await
        .batch_execute("CREATE SCHEMA siphon_pbx; CREATE TABLE written (id int)")
        .await
        .expect("table");
    (test, pool)
}

/// End `pid`'s connection from another one, as a failover ends every connection to the old primary.
async fn terminate(test: &TestDatabase, pid: i32) {
    let ended: bool = superuser(&test.database)
        .await
        .query_one("SELECT pg_terminate_backend($1)", &[&pid])
        .await
        .expect("terminate")
        .get(0);
    assert!(ended);
    // Let the server close it before the next statement, as it would have during a failover.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
}

#[tokio::test]
async fn a_write_a_read_only_server_refused_is_retried_once_on_a_fresh_connection() {
    let (test, pool) = one_connection().await;
    let connection = pool.get().await.expect("connection");
    let refused_on = backend(&connection).await;
    // What a demoted primary is to its old connections: open, and refusing every write with 25006.
    connection
        .batch_execute("SET default_transaction_read_only = on")
        .await
        .expect("read only");
    let written = connection
        .execute("INSERT INTO written VALUES (1)", &[])
        .await
        .expect("retried on a fresh connection");
    assert_eq!(written, 1);
    let retried_on = backend(&connection).await;
    assert_ne!(refused_on, retried_on, "it was not a fresh connection");
    assert_eq!(pool.retries(), 1);
    drop(connection);
    assert_eq!(rows(&pool).await, 1, "written exactly once");
    // The refusing connection is gone; the fresh one is what the pool hands out now.
    let next = pool.get().await.expect("connection");
    assert_eq!(backend(&next).await, retried_on);
    let read_only: String = next
        .query_one("SHOW default_transaction_read_only", &[])
        .await
        .expect("show")
        .get(0);
    assert_eq!(read_only, "off");
    drop(next);
    drop(pool);
    finish(test, &[]).await;
}

#[tokio::test]
async fn a_second_failure_surfaces_rather_than_retrying_again() {
    let (test, pool) = one_connection().await;
    let name = database_name(&test.database).await;
    // Every new connection read-only too, so the fresh connection a retry makes refuses the write again.
    superuser(&test.database)
        .await
        .batch_execute(&format!(
            "ALTER DATABASE {name} SET default_transaction_read_only = on"
        ))
        .await
        .expect("read only");
    let connection = pool.get().await.expect("connection");
    let refused_on = backend(&connection).await;
    // The pooled connection was made before the database was, so it is made read-only by hand.
    connection
        .batch_execute("SET default_transaction_read_only = on")
        .await
        .expect("read only");
    let error = connection
        .execute("INSERT INTO written VALUES (1)", &[])
        .await
        .expect_err("read only twice");
    assert_eq!(
        error.code(),
        Some(&tokio_postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION)
    );
    assert_eq!(
        pool.retries(),
        1,
        "it retried more than once, or not at all"
    );
    // Once retried, a connection never retries again.
    let error = connection
        .execute("INSERT INTO written VALUES (2)", &[])
        .await
        .expect_err("read only again");
    assert_eq!(
        error.code(),
        Some(&tokio_postgres::error::SqlState::READ_ONLY_SQL_TRANSACTION)
    );
    assert_eq!(pool.retries(), 1);
    drop(connection);
    // A connection whose retry failed as a failover would is not pooled again.
    let next = pool.get().await.expect("connection");
    let now = backend(&next).await;
    assert_ne!(now, refused_on);
    drop(next);
    superuser(&test.database)
        .await
        .batch_execute(&format!(
            "ALTER DATABASE {name} RESET default_transaction_read_only"
        ))
        .await
        .expect("reset");
    assert_eq!(rows(&test.database).await, 0);
    drop(pool);
    finish(test, &[]).await;
}

#[tokio::test]
async fn a_write_that_lost_its_connection_is_never_retried() {
    let (test, pool) = one_connection().await;
    let connection = pool.get().await.expect("connection");
    terminate(&test, backend(&connection).await).await;
    connection
        .execute("INSERT INTO written VALUES (1)", &[])
        .await
        .expect_err("the connection is gone, and the write may have committed");
    assert_eq!(
        pool.retries(),
        0,
        "a write was retried after a lost connection"
    );
    drop(connection);
    assert_eq!(rows(&pool).await, 0);
    drop(pool);
    finish(test, &[]).await;
}

#[tokio::test]
async fn a_read_that_lost_its_connection_is_retried() {
    let (test, pool) = one_connection().await;
    let connection = pool.get().await.expect("connection");
    let lost = backend(&connection).await;
    terminate(&test, lost).await;
    let one: i32 = connection
        .query_one("SELECT 1", &[])
        .await
        .expect("retried")
        .get(0);
    assert_eq!(one, 1);
    assert_eq!(pool.retries(), 1);
    assert_ne!(backend(&connection).await, lost);
    drop(connection);
    drop(pool);
    finish(test, &[]).await;
}

#[tokio::test]
async fn a_transaction_that_could_not_begin_begins_again_on_a_fresh_connection() {
    let (test, pool) = one_connection().await;
    let mut connection = pool.get().await.expect("connection");
    terminate(&test, backend(&connection).await).await;
    let transaction = connection.transaction().await.expect("begun again");
    transaction
        .execute("INSERT INTO written VALUES (1)", &[])
        .await
        .expect("insert");
    transaction.commit().await.expect("commit");
    assert_eq!(pool.retries(), 1);
    drop(connection);
    assert_eq!(rows(&pool).await, 1);
    drop(pool);
    finish(test, &[]).await;
}

#[tokio::test]
async fn a_host_list_finds_the_writable_server_past_one_that_is_down() {
    let test = TestDatabase::empty().await.expect("database");
    let name = database_name(&test.database).await;
    let server = server();
    let host = match &server.get_hosts()[0] {
        tokio_postgres::config::Host::Tcp(host) => host.clone(),
        other => panic!("the test server is reached over TCP, not {other:?}"),
    };
    let port = server.get_ports().first().copied().unwrap_or(5432);
    let user = server.get_user().expect("user");
    let password = std::str::from_utf8(server.get_password().expect("password")).expect("utf-8");
    // Port 1 on loopback answers nothing: the first host of the list is down, as a failed primary is.
    let url = format!(
        "postgresql://{user}:{password}@127.0.0.1:1,{host}:{port}/{name}?target_session_attrs=read-write&connect_timeout=2"
    );
    let pool =
        Database::with_postgres_config(url.parse().expect("a host list"), 1, None).expect("pool");
    let found = pool.server().await.expect("the second host");
    assert!(!found.in_recovery);
    assert_eq!(found.port, Some(5432));
    assert!(found.address.is_some());
    drop(pool);
    finish(test, &[]).await;
}

/// Waits until `check` holds for the pool's status, or fails after two seconds.
async fn until_status(pool: &Database, check: impl Fn(siphon_pbx_core::db::PoolStatus) -> bool) {
    for _ in 0..200 {
        if check(pool.pool_status()) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "the pool never reached the status; it is {:?}",
        pool.pool_status()
    );
}

#[tokio::test]
async fn a_borrow_that_waits_past_the_slow_mark_is_counted_and_the_status_names_who_waits() {
    use siphon_pbx_core::db::{PoolStatus, SLOW_ACQUIRE};
    let pool = Database::with_postgres_config(server(), 1, None).expect("pool");
    let empty = PoolStatus {
        size: 1,
        in_use: 0,
        idle: 0,
        waiting: 0,
        slow_acquires: 0,
    };
    assert_eq!(pool.pool_status(), empty);

    // The positive control: a borrow with a free slot is in use and is not counted as slow.
    let held = pool.get().await.expect("connection");
    assert_eq!(pool.pool_status(), PoolStatus { in_use: 1, ..empty });

    // A second borrow waits for the only connection, is seen waiting, and is counted once it is let through
    // after more than the slow mark.
    let second = pool.clone();
    let waiter = tokio::spawn(async move { second.get().await.map(|_| ()) });
    until_status(&pool, |status| status.waiting == 1).await;
    assert_eq!(
        pool.pool_status(),
        PoolStatus {
            in_use: 1,
            waiting: 1,
            ..empty
        }
    );
    tokio::time::sleep(SLOW_ACQUIRE + std::time::Duration::from_millis(100)).await;
    drop(held);
    waiter
        .await
        .expect("joined")
        .expect("the waiter got the connection");
    assert_eq!(
        pool.pool_status(),
        PoolStatus {
            idle: 1,
            slow_acquires: 1,
            ..empty
        }
    );

    // A caller that gives up while waiting is no longer counted as waiting.
    let held = pool.get().await.expect("connection");
    let gave_up = tokio::time::timeout(std::time::Duration::from_millis(50), pool.get()).await;
    assert!(
        gave_up.is_err(),
        "the pool's only connection is held, so the borrow waits"
    );
    assert_eq!(
        pool.pool_status(),
        PoolStatus {
            in_use: 1,
            slow_acquires: 1,
            ..empty
        }
    );
    drop(held);
}
