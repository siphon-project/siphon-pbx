//! What the one-shot commands that change the database share: reaching it with the server's own
//! configuration, and refusing to run against a schema their release was not written for.

use std::cmp::Ordering;
use std::path::PathBuf;

use siphon_pbx_core::apply_directory::Mode;
use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::migrate::{latest_version, schema_version};
use siphon_pbx_core::operators::{self, SessionOperator};
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::voice_bots::PrivateNetworks;

/// How long to keep trying to reach Postgres: ten seconds, since the server is expected to be running.
const DATABASE_ATTEMPTS: u32 = 5;

/// The database, reached with the configuration the server reads (SIPHON_PBX_CONFIG and the
/// environment), once it is known to be at the schema this release is written for. `action` is what the
/// command does, as the refusal says to do it afterwards ("reset the password").
pub async fn database_for(action: &str) -> Result<Database, String> {
    let config = config()?;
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

/// The configuration the server reads (SIPHON_PBX_CONFIG and the environment).
pub fn config() -> Result<Config, String> {
    let config_file = std::env::var_os("SIPHON_PBX_CONFIG").map(PathBuf::from);
    Config::load(config_file.as_deref(), |name| std::env::var(name).ok())
        .map_err(|error| error.to_string())
}

/// The master key the server reads, for a command that seals or opens a secret; `None` when none is
/// configured, which the write itself then refuses by name.
pub fn master_key() -> Result<Option<MasterKey>, String> {
    config()?
        .master_key()
        .map_err(|error| format!("cannot read the master key: {error}"))
}

/// The private networks a voice bot may be reached on over plain `ws://`, as the server reads them, for
/// `voice-bot apply`: none unless `SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS` (or the configuration file) names
/// some.
pub fn voice_bot_private_networks() -> Result<PrivateNetworks, String> {
    config()?
        .voice_bot_private_networks()
        .map_err(|error| error.to_string())
}

/// The operator a change is recorded against, who must already exist.
pub async fn operator(database: &Database, email: &str) -> Result<SessionOperator, String> {
    operators::by_email(database, email)
        .await
        .map_err(|error| format!("cannot look the operator up: {error}"))?
        .ok_or_else(|| format!("no operator {}; create one first", email.trim()))
}

/// What one `apply` command is called, for its arguments and its refusals.
pub struct ApplyCommand {
    /// The command as typed, such as `brand apply`.
    pub name: &'static str,
    /// The compose variable that names the operator, said when `--as` is given nothing.
    pub operator_variable: &'static str,
    /// What the directory is called, such as `brand directory`.
    pub directory: &'static str,
    /// The file the directory holds.
    pub file: &'static str,
}

/// What an `apply` command was asked to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Apply {
    /// The directory holding the command's file.
    pub directory: PathBuf,
    /// The address the operator the changes are recorded against signs in with.
    pub operator: String,
    pub mode: Mode,
}

/// The arguments after an `apply` command: a directory, `--as <email>` and optionally `--check`, in any
/// order. One parser for every such command, so they take their arguments the same way.
pub fn parse_apply(command: &ApplyCommand, arguments: &[String]) -> Result<Apply, String> {
    let name = command.name;
    let mut directory = None;
    let mut operator = None;
    let mut mode = Mode::Write;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--as" => {
                let email = arguments
                    .next()
                    .filter(|email| !email.starts_with('-') && !email.trim().is_empty())
                    .ok_or_else(|| {
                        format!(
                            "--as takes the email address of an operator (in the compose stack, {})",
                            command.operator_variable
                        )
                    })?;
                if operator.replace(email.clone()).is_some() {
                    return Err("--as is given more than once".to_owned());
                }
            }
            "--check" => {
                if mode == Mode::Check {
                    return Err("--check is given more than once".to_owned());
                }
                mode = Mode::Check;
            }
            option if option.starts_with('-') => {
                return Err(format!("{name} does not take {option}"));
            }
            path => {
                if directory.replace(PathBuf::from(path)).is_some() {
                    return Err(format!("{name} takes one {}", command.directory));
                }
            }
        }
    }
    Ok(Apply {
        directory: directory.ok_or_else(|| {
            format!(
                "{name} needs the {} holding {}",
                command.directory, command.file
            )
        })?,
        operator: operator.ok_or_else(|| {
            format!(
                "{name} needs --as <operator email>: the existing operator the change is recorded against"
            )
        })?,
        mode,
    })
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
