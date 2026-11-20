//! The roles and grants siphon-pbx needs from Postgres, and who sets them up.
//!
//! Two roles belong to the whole server rather than to siphon-pbx's database: `siphon_sip_auth`, which may
//! read the `sip_credentials` view and nothing else (migration 0008), and `siphon_sip`, the login role
//! siphon-sip's credential backend connects as, a member of it. Creating or altering them takes
//! `CREATEROLE`.
//!
//! On a single box the role siphon-pbx runs as is the database's superuser, and siphon-pbx does all of it
//! itself at every start, as it always has. On a managed or highly available Postgres the runtime role is an
//! ordinary one that cannot manage roles, so a more privileged role does it once, through
//! `siphon-pbx init-database` ([`init`]), and siphon-pbx then starts without `CREATEROLE`. Which of the two
//! a start is, siphon-pbx reads from the server rather than from a setting: it tries what it always did,
//! and when the server refuses for want of privilege it checks that the roles are already in place, and
//! stops with a message naming `init-database` when they are not.
//!
//! What [`init`] grants, and why each:
//!
//! - the runtime role: `CONNECT`, `CREATE` and `TEMPORARY` on the database. `CREATE` is what lets it make
//!   the schema `siphon_pbx` ([`crate::migrate::SCHEMA`]) and so own it and everything in it; siphon-pbx
//!   creates nothing in `public`, which since Postgres 15 no longer lets every role create in it, so
//!   nothing is granted there. Its `search_path` is set to the schema (then `public`, so a release that
//!   knows nothing of the schema still finds its tables until the migration that moves them has run).
//!   That setting is made when the server lets this role make it and is reported either way, since
//!   siphon-pbx sets the path on every connection itself and this only covers what connects as the role
//!   otherwise.
//! - `siphon_sip_auth`: `CONNECT` on the database. It is given `USAGE` on the schema, and `SELECT` on the
//!   view, by migrations 0008 and 0106, which the runtime role runs and which makes it their owner: an
//!   administrator cannot grant on a schema the runtime role owns unless it is a superuser, so nothing is
//!   granted on it here.
//! - `siphon_sip`: membership of `siphon_sip_auth`, and its password, from the stack's
//!   `sip_auth_password` secret.

use tokio_postgres::GenericClient;
use tokio_postgres::error::SqlState;

use crate::config::{DatabaseConfig, environment};
use crate::db::{Database, read_password};
use crate::error::{Error, Result};

/// The two server-wide roles, by name. Tests name their own, so they cannot disturb the roles a shared
/// test server's other databases use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Roles<'a> {
    /// The role that may read the credentials view and nothing else.
    pub auth: &'a str,
    /// The login role siphon-sip's credential backend connects as.
    pub login: &'a str,
}

impl Roles<'static> {
    /// The names migration 0008 and siphon-sip's rendered configuration use.
    pub const SHIPPED: Roles<'static> = Roles {
        auth: "siphon_sip_auth",
        login: "siphon_sip",
    };
}

/// The command a deployment runs to set the roles up, as the refusals name it.
const INIT_DATABASE: &str = "run `siphon-pbx init-database` with SIPHON_PBX_DATABASE_ADMIN_URL naming a role that can create roles";

/// What [`init`] is asked to set up.
#[derive(Debug, Clone, Copy)]
pub struct Setup<'a> {
    pub roles: Roles<'a>,
    /// The role siphon-pbx runs as, which must already exist.
    pub runtime: &'a str,
    /// siphon-pbx's database.
    pub database: &'a str,
    /// The login role's password, hexadecimal; `None` leaves the login role alone, for a stack that takes
    /// no calls.
    pub login_password: Option<&'a str>,
}

/// Set up the roles and grants, connected as a role that may: `CREATEROLE` and the right to grant on the
/// database. Idempotent, so a deployment runs it before every start; the login
/// role's password is set each time, so a rotated secret takes effect. Every statement runs in one
/// transaction, so a refusal part-way leaves nothing half done. Returns what it did, a line each.
pub async fn init(admin: &Database, setup: &Setup<'_>) -> Result<Vec<String>> {
    if let Some(password) = setup.login_password {
        check_password(password)?;
    }
    let mut connection = admin.get().await?;
    let mut transaction = connection.transaction().await?;
    let runtime_exists = role_exists(&transaction, setup.runtime).await?;
    if !runtime_exists {
        return Err(Error::Invalid(format!(
            "the role {} that SIPHON_PBX_DATABASE_URL connects as does not exist; create it (with LOGIN and a password) first",
            setup.runtime
        )));
    }
    let mut done = Vec::new();
    let auth = setup.roles.auth;
    if role_exists(&transaction, auth).await? {
        done.push(format!("role {auth}: already there"));
    } else {
        run(&transaction, "CREATE ROLE %I NOLOGIN", &[auth]).await?;
        done.push(format!("role {auth}: created"));
    }
    if let Some(password) = setup.login_password {
        let login = setup.roles.login;
        if role_exists(&transaction, login).await? {
            done.push(format!("role {login}: already there"));
        } else {
            run(&transaction, "CREATE ROLE %I LOGIN", &[login]).await?;
            done.push(format!("role {login}: created"));
        }
        run(
            &transaction,
            "ALTER ROLE %I WITH LOGIN PASSWORD %L",
            &[login, password],
        )
        .await?;
        run(&transaction, "GRANT %I TO %I", &[auth, login]).await?;
        done.push(format!("role {login}: password set, member of {auth}"));
    }
    let database = setup.database;
    let runtime = setup.runtime;
    run(
        &transaction,
        "GRANT CONNECT, CREATE, TEMPORARY ON DATABASE %I TO %I",
        &[database, runtime],
    )
    .await?;
    done.push(format!(
        "role {runtime}: may connect to {database} and create in it"
    ));
    let setting = transaction.transaction().await?;
    match run(
        &setting,
        "ALTER ROLE %I SET search_path = siphon_pbx, public",
        &[runtime],
    )
    .await
    {
        Ok(()) => {
            setting.commit().await?;
            done.push(format!("role {runtime}: search_path is siphon_pbx, public"));
        }
        Err(Error::Database(error)) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {
            setting.rollback().await?;
            done.push(format!(
                "role {runtime}: search_path left alone, the server does not let this role set it; siphon-pbx sets it on every connection"
            ));
        }
        Err(error) => return Err(error),
    }
    run(
        &transaction,
        "GRANT CONNECT ON DATABASE %I TO %I",
        &[database, auth],
    )
    .await?;
    done.push(format!("role {auth}: may connect to {database}"));
    transaction.commit().await?;
    Ok(done)
}

/// Before migrating: refuse, with a message saying what to do, when the auth role does not exist and the
/// role siphon-pbx runs as cannot create it, which migration 0008 would otherwise fail on with nothing
/// but "permission denied". Passes when the role exists or can be created, so a single box is unchanged.
pub async fn check_before_migrating(database: &Database, roles: &Roles<'_>) -> Result<()> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1),
                    rolsuper OR rolcreaterole, current_user::text
             FROM pg_roles WHERE rolname = current_user",
            &[&roles.auth],
        )
        .await?;
    let (exists, can_create, runtime): (bool, bool, String) = (row.get(0), row.get(1), row.get(2));
    if exists || can_create {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "the role {} does not exist and {runtime}, the role siphon-pbx connects as, cannot create roles; {INIT_DATABASE}",
        roles.auth
    )))
}

/// How siphon-sip's credential login role came to be ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendLogin {
    /// siphon-pbx created it, or set its password, itself.
    Set,
    /// siphon-pbx may not manage roles, and the role is in place already: `init-database` set it up, and
    /// sets its password.
    SetUpByInitDatabase,
}

/// Ensure the login role siphon-sip's credential backend connects as exists with `password`, a member of
/// the auth role, so it can read the `sip_credentials` view and nothing else. Run at every start: the role
/// is created if missing and its password set each time, so a rotated secret takes effect on the next
/// start. `password` must be hexadecimal (the caller reads it through `Config::sip_auth_password`).
///
/// When the role siphon-pbx runs as may not do that, the server refuses (SQLSTATE 42501) and nothing is
/// changed; that is the deployment where `init-database` set the roles up, and it passes when the login
/// role is there, may log in and is a member of the auth role. Otherwise it fails, naming
/// `init-database`.
pub async fn ensure_backend_login(
    database: &Database,
    roles: &Roles<'_>,
    password: &str,
) -> Result<BackendLogin> {
    check_password(password)?;
    let connection = database.get().await?;
    let Roles { auth, login } = *roles;
    // The role belongs to the whole server, so two databases starting at once can both find it missing;
    // the second CREATE is a no-op inside the guard. The password is hexadecimal and the names are
    // quoted, so neither can break out of the statement.
    let statement = format!(
        "DO $$ BEGIN
             IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = {login_literal}) THEN
                 CREATE ROLE {login_identifier} LOGIN;
             END IF;
         END $$;
         ALTER ROLE {login_identifier} WITH LOGIN PASSWORD '{password}';
         GRANT {auth_identifier} TO {login_identifier};",
        login_literal = literal(login),
        login_identifier = identifier(login),
        auth_identifier = identifier(auth),
    );
    match connection.batch_execute(&statement).await {
        Ok(()) => Ok(BackendLogin::Set),
        Err(error) if error.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE) => {
            let row = connection
                .query_one(
                    "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1 AND rolcanlogin),
                            EXISTS (SELECT 1 FROM pg_auth_members
                                    JOIN pg_roles member ON member.oid = pg_auth_members.member
                                    JOIN pg_roles granted ON granted.oid = pg_auth_members.roleid
                                    WHERE member.rolname = $1 AND granted.rolname = $2)",
                    &[&login, &auth],
                )
                .await?;
            let (can_log_in, is_member): (bool, bool) = (row.get(0), row.get(1));
            if can_log_in && is_member {
                Ok(BackendLogin::SetUpByInitDatabase)
            } else {
                Err(Error::Conflict(format!(
                    "the role {login} siphon-sip reads credentials as is not set up (it must exist, log in and be a member of {auth}) and the role siphon-pbx connects as may not set it up ({error}); {INIT_DATABASE}"
                )))
            }
        }
        Err(error) => Err(Error::Database(error)),
    }
}

fn check_password(password: &str) -> Result<()> {
    if password.is_empty() || !password.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::Invalid(
            "the SIP auth password must be hexadecimal".to_owned(),
        ));
    }
    Ok(())
}

/// `name` as an SQL identifier, quoted.
fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// `text` as an SQL string literal.
fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

async fn role_exists(client: &impl GenericClient, name: &str) -> Result<bool> {
    Ok(client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)",
            &[&name],
        )
        .await?
        .get(0))
}

/// Run the statement `template` makes with `arguments`, quoted by the server's own `format()` (`%I` an
/// identifier, `%L` a literal), so no name or password is ever spliced into SQL by hand.
async fn run(client: &impl GenericClient, template: &str, arguments: &[&str]) -> Result<()> {
    let arguments: Vec<String> = arguments
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
    let statement: String = client
        .query_one(
            "SELECT format($1, VARIADIC $2::text[])",
            &[&template, &arguments],
        )
        .await?
        .get(0);
    client.batch_execute(&statement).await?;
    Ok(())
}

/// Where `init-database` connects, and as what, once the two URLs have been read.
#[derive(Debug)]
pub struct AdminPlan {
    pub admin: tokio_postgres::Config,
    /// The role `SIPHON_PBX_DATABASE_URL` connects as.
    pub runtime: String,
    pub database: String,
}

/// Read the two URLs: the admin one to connect with, the runtime one for the role and the database. The
/// admin connection keeps its host list and session attributes, and is pointed at siphon-pbx's database.
pub fn admin_plan(database: &DatabaseConfig) -> std::result::Result<AdminPlan, String> {
    let admin_url = database.admin_url.as_deref().ok_or_else(|| {
        format!(
            "init-database needs {}: a URL for a role that can create roles and grant on the database",
            environment::DATABASE_ADMIN_URL
        )
    })?;
    let runtime_config: tokio_postgres::Config = database.url.parse().map_err(|error| {
        format!(
            "{} is not a valid Postgres URL: {error}",
            environment::DATABASE_URL
        )
    })?;
    let runtime = runtime_config
        .get_user()
        .ok_or_else(|| {
            format!(
                "{} names no user, so there is no runtime role to grant to",
                environment::DATABASE_URL
            )
        })?
        .to_owned();
    // As libpq does: no database named is the user's own.
    let database_name = runtime_config.get_dbname().unwrap_or(&runtime).to_owned();
    let mut admin: tokio_postgres::Config = admin_url.parse().map_err(|error| {
        format!(
            "{} is not a valid Postgres URL: {error}",
            environment::DATABASE_ADMIN_URL
        )
    })?;
    // The schema grants belong to one database, so they have to be made connected to siphon-pbx's own.
    match admin.get_dbname() {
        Some(named) if named != database_name => {
            return Err(format!(
                "{} names the database {named}, and {} names {database_name}; the grants are made in siphon-pbx's database, so name that one or none",
                environment::DATABASE_ADMIN_URL,
                environment::DATABASE_URL
            ));
        }
        _ => {}
    }
    admin.dbname(&database_name);
    if let Some(path) = &database.admin_password_file {
        admin.password(read_password(path).map_err(|error| error.to_string())?);
    }
    Ok(AdminPlan {
        admin,
        runtime,
        database: database_name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_names_are_the_ones_the_migration_and_siphon_sip_use() {
        let migration = include_str!("../migrations/0008_sip_credentials.sql");
        assert!(
            migration.contains(&format!("CREATE ROLE {} NOLOGIN", Roles::SHIPPED.auth)),
            "migration 0008 creates another role"
        );
        assert_eq!(Roles::SHIPPED.login, crate::sip_credentials::BACKEND_ROLE);
    }

    #[test]
    fn a_name_is_quoted_so_it_cannot_end_the_statement() {
        assert_eq!(identifier("siphon_sip"), "\"siphon_sip\"");
        assert_eq!(identifier("a\"b"), "\"a\"\"b\"");
        assert_eq!(literal("o'clock"), "'o''clock'");
    }

    #[test]
    fn a_password_that_is_not_hexadecimal_is_refused() {
        assert!(check_password("0123abcdef").is_ok());
        assert!(check_password("").is_err());
        assert!(check_password("abc'; DROP ROLE x; --").is_err());
    }

    fn database(url: &str, admin_url: Option<&str>) -> DatabaseConfig {
        DatabaseConfig {
            url: url.to_owned(),
            admin_url: admin_url.map(str::to_owned),
            ..DatabaseConfig::default()
        }
    }

    #[test]
    fn the_admin_connects_to_siphon_pbx_s_own_database_and_grants_to_the_runtime_role() {
        let plan = admin_plan(&database(
            "postgresql://siphon_pbx@db-1:5432,db-2:5432/pbx?target_session_attrs=read-write",
            Some("postgresql://admin@db-1:5432,db-2:5432?target_session_attrs=read-write"),
        ))
        .expect("plan");
        assert_eq!(plan.runtime, "siphon_pbx");
        assert_eq!(plan.database, "pbx");
        assert_eq!(plan.admin.get_dbname(), Some("pbx"));
        assert_eq!(plan.admin.get_user(), Some("admin"));
        assert_eq!(plan.admin.get_hosts().len(), 2, "the host list is kept");
        assert_eq!(
            plan.admin.get_target_session_attrs(),
            tokio_postgres::config::TargetSessionAttrs::ReadWrite
        );
    }

    #[test]
    fn a_runtime_url_naming_no_database_means_the_user_s_own() {
        let plan = admin_plan(&database(
            "postgresql://siphon_pbx@db",
            Some("postgresql://admin@db/siphon_pbx"),
        ))
        .expect("plan");
        assert_eq!(plan.database, "siphon_pbx");
    }

    #[test]
    fn an_admin_url_naming_another_database_is_refused() {
        let message = admin_plan(&database(
            "postgresql://siphon_pbx@db/pbx",
            Some("postgresql://admin@db/postgres"),
        ))
        .expect_err("another database");
        assert!(
            message.contains("postgres") && message.contains("pbx"),
            "{message}"
        );
    }

    #[test]
    fn no_admin_url_is_refused_by_name() {
        let message =
            admin_plan(&database("postgresql://siphon_pbx@db/pbx", None)).expect_err("no url");
        assert!(
            message.contains(environment::DATABASE_ADMIN_URL),
            "{message}"
        );
    }

    #[test]
    fn a_runtime_url_with_no_user_is_refused() {
        let message = admin_plan(&database(
            "postgresql://db/pbx",
            Some("postgresql://admin@db/pbx"),
        ))
        .expect_err("no user");
        assert!(message.contains(environment::DATABASE_URL), "{message}");
    }
}
