//! What the one-shot commands that change the database share: reaching it with the server's own
//! configuration, and refusing to run against a schema their release was not written for.

use std::cmp::Ordering;
use std::path::PathBuf;

use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::migrate::{latest_version, schema_version};

/// How long to keep trying to reach Postgres: ten seconds, since the server is expected to be running.
const DATABASE_ATTEMPTS: u32 = 5;

/// The database, reached with the configuration the server reads (SIPHON_PBX_CONFIG and the
/// environment), once it is known to be at the schema this release is written for. `action` is what the
/// command does, as the refusal says to do it afterwards ("reset the password").
pub async fn database_for(action: &str) -> Result<Database, String> {
    let config_file = std::env::var_os("SIPHON_PBX_CONFIG").map(PathBuf::from);
    let config = Config::load(config_file.as_deref(), |name| std::env::var(name).ok())
        .map_err(|error| error.to_string())?;
    let database = Database::new(&config.database).map_err(|error| error.to_string())?;
    database
        .wait_until_reachable(DATABASE_ATTEMPTS)
        .await
        .map_err(|error| format!("cannot reach the database: {error}"))?;
    let schema = {
        let connection = database
            .get()
            .await
            .map_err(|error| format!("cannot reach the database: {error}"))?;
        schema_version(&*connection)
            .await
            .map_err(|error| format!("cannot read the database's schema version: {error}"))?
    };
    match schema_problem(schema, latest_version(), action) {
        Some(problem) => Err(problem),
        None => Ok(database),
    }
}

/// Why a command cannot run against a database at schema `schema`, for a release written for
/// `written_for`; `None` when it can. A one-shot command never migrates: that is the server's to do,
/// while no older release is still running.
pub fn schema_problem(schema: i32, written_for: i32, action: &str) -> Option<String> {
    match schema.cmp(&written_for) {
        Ordering::Equal => None,
        Ordering::Less => Some(format!(
            "the database is at schema {schema} and this release is written for schema {written_for}: start this release of siphon-pbx once so it migrates the database, then {action}"
        )),
        Ordering::Greater => Some(format!(
            "the database is at schema {schema}, past this release's schema {written_for}: {action} with the release that runs against it"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_one_shot_command_runs_only_against_the_schema_its_release_is_written_for() {
        assert_eq!(schema_problem(15, 15, "reset the password"), None);
        let behind = schema_problem(12, 15, "reset the password").expect("a problem");
        assert!(behind.contains("schema 12"), "{behind}");
        assert!(
            behind.ends_with("start this release of siphon-pbx once so it migrates the database, then reset the password"),
            "{behind}"
        );
        let ahead = schema_problem(16, 15, "apply the brand").expect("a problem");
        assert!(ahead.contains("schema 16"), "{ahead}");
        assert!(
            ahead.ends_with("apply the brand with the release that runs against it"),
            "{ahead}"
        );
    }
}
