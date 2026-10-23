//! `siphon-pbx init-database`: the privileged setup a managed or highly available Postgres needs before
//! siphon-pbx can start as an ordinary role (see `siphon_pbx_core::database_roles`).
//!
//! It connects with `SIPHON_PBX_DATABASE_ADMIN_URL` (and its password file), to the database
//! `SIPHON_PBX_DATABASE_URL` names, and sets up the two server-wide roles and the grants the runtime role
//! named in that URL needs. Run it before siphon-pbx on every start, as compose does: it is idempotent, and
//! it is what sets the credential login role's password from the `sip_auth_password` secret, which
//! siphon-pbx cannot do itself without `CREATEROLE`.

use std::path::PathBuf;

use siphon_pbx_core::config::Config;
use siphon_pbx_core::database_roles::{self, Roles, Setup};
use siphon_pbx_core::db::Database;

/// How long to keep trying to reach Postgres: a minute, since it runs as the stack starts.
const DATABASE_ATTEMPTS: u32 = 30;

/// Set the roles and grants up; a line for each thing done.
pub async fn run() -> Result<Vec<String>, String> {
    let config_file = std::env::var_os("SIPHON_PBX_CONFIG").map(PathBuf::from);
    let config = Config::load(config_file.as_deref(), |name| std::env::var(name).ok())
        .map_err(|error| error.to_string())?;
    let plan = database_roles::admin_plan(&config.database)?;
    let login_password = config
        .sip_auth_password()
        .map_err(|error| error.to_string())?;
    let admin = Database::with_postgres_config(plan.admin, 1, config.database.ca_file.as_deref())
        .map_err(|error| error.to_string())?;
    admin
        .wait_until_reachable(DATABASE_ATTEMPTS)
        .await
        .map_err(|error| format!("cannot reach the database as the admin role: {error}"))?;
    let mut lines = database_roles::init(
        &admin,
        &Setup {
            roles: Roles::SHIPPED,
            runtime: &plan.runtime,
            database: &plan.database,
            login_password: login_password.as_deref(),
        },
    )
    .await
    .map_err(|error| format!("cannot set the database's roles up: {error}"))?;
    lines.push(format!(
        "init-database: {} may now start as {} without CREATEROLE",
        plan.database, plan.runtime
    ));
    Ok(lines)
}
