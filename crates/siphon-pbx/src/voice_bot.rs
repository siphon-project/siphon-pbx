//! `siphon-pbx voice-bot apply <dir> --as <operator email> [--check]`: set the voice bot the deployment
//! provides for every organisation from a directory, for configuration management. The directory holds
//! `voice-bot.yaml` and the file holding the bot's secret (see `siphon_pbx_core::voice_bot_apply`).
//!
//! It takes its arguments, reaches the database and records its change exactly as `brand apply` does, with
//! the same machinery: whoever can run it could already change the bot in the database, and the change is
//! recorded against an operator who already exists, as the console would record it. It also reads the master
//! key, since the secret is sealed under it and the stored one is opened to compare.
//!
//! The last line it prints is one a playbook can read: `voice-bot: unchanged`, or
//! `voice-bot: changed (<what>)` (`voice-bot: would change (<what>)` with `--check`). It never prints the
//! secret.

use siphon_pbx_core::voice_bot_apply::{self, Applied, Mode};

use crate::one_shot::{self, ApplyCommand};

/// What `voice-bot apply` was asked to do.
pub type Apply = one_shot::Apply;

/// How `voice-bot apply` is called.
const COMMAND: ApplyCommand = ApplyCommand {
    name: "voice-bot apply",
    operator_variable: "SIPHON_PBX_VOICE_BOT_OPERATOR",
    directory: "voice-bot directory",
    file: "voice-bot.yaml",
};

/// The arguments after `voice-bot apply`: a directory, `--as <email>` and optionally `--check`, in any order.
pub fn parse_apply(arguments: &[String]) -> Result<Apply, String> {
    one_shot::parse_apply(&COMMAND, arguments)
}

/// Apply the voice bot: the lines to print when it is done, or why it was not, in which case nothing was
/// written.
pub async fn run(apply: &Apply) -> Result<Vec<String>, String> {
    // The private networks as the server reads them, from the same configuration, so this accepts an
    // endpoint exactly when the console would. Then the directory: a refused file is reported without the
    // database being reachable.
    let private_networks = one_shot::voice_bot_private_networks()?;
    let prepared = voice_bot_apply::prepare(&apply.directory, &private_networks)
        .map_err(|error| error.to_string())?;
    let key = one_shot::master_key()?;
    let database = one_shot::database_for("apply the voice bot").await?;
    let operator = one_shot::operator(&database, &apply.operator).await?;
    let applied = voice_bot_apply::apply(&database, &operator, key.as_ref(), &prepared, apply.mode)
        .await
        .map_err(|error| error.to_string())?;
    Ok(report(&applied, apply.mode))
}

/// What the command prints, the summary a playbook reads last.
pub fn report(applied: &Applied, mode: Mode) -> Vec<String> {
    vec![if applied.changed.is_empty() {
        "voice-bot: unchanged".to_owned()
    } else {
        let verb = match mode {
            Mode::Write => "changed",
            Mode::Check => "would change",
        };
        format!("voice-bot: {verb} ({})", applied.changed.join(", "))
    }]
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn voice_bot_apply_takes_a_directory_an_operator_and_optionally_a_check_in_any_order() {
        assert_eq!(
            parse_apply(&arguments(&["/voice-bot", "--as", "operator@example.com"])),
            Ok(Apply {
                directory: PathBuf::from("/voice-bot"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Write,
            })
        );
        assert_eq!(
            parse_apply(&arguments(&[
                "--check",
                "--as",
                "operator@example.com",
                "/voice-bot"
            ])),
            Ok(Apply {
                directory: PathBuf::from("/voice-bot"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Check,
            })
        );
    }

    #[test]
    fn voice_bot_apply_is_refused_without_an_operator_or_a_directory_and_names_its_own_variable() {
        // What the compose service passes when its variable is unset names the variable — this command's,
        // not the brand's, which is the one thing the shared parser has to get right per command.
        let unset = parse_apply(&arguments(&["/voice-bot", "--as", ""]));
        assert!(
            unset
                .as_ref()
                .is_err_and(|message| message.contains("SIPHON_PBX_VOICE_BOT_OPERATOR")),
            "{unset:?}"
        );
        let missing_directory = parse_apply(&arguments(&["--as", "operator@example.com"]));
        assert!(
            missing_directory.as_ref().is_err_and(
                |message| message.contains("voice-bot directory holding voice-bot.yaml")
            ),
            "{missing_directory:?}"
        );
        let missing_operator = parse_apply(&arguments(&["/voice-bot"]));
        assert!(
            missing_operator
                .as_ref()
                .is_err_and(|message| message.starts_with("voice-bot apply needs --as")),
            "{missing_operator:?}"
        );
        // The secret is a file the YAML names, never an argument: there is no option that takes one.
        for refused in [
            &[
                "/voice-bot",
                "--as",
                "operator@example.com",
                "--secret",
                "x",
            ][..],
            &["/voice-bot", "/other", "--as", "operator@example.com"],
        ] {
            assert!(
                parse_apply(&arguments(refused)).is_err(),
                "{refused:?} was taken"
            );
        }
    }

    fn applied(changed: &[&'static str]) -> Applied {
        Applied {
            changed: changed.to_vec(),
            written: !changed.is_empty(),
        }
    }

    #[test]
    fn the_last_line_says_whether_the_voice_bot_changed_and_what() {
        assert_eq!(report(&applied(&[]), Mode::Write), ["voice-bot: unchanged"]);
        assert_eq!(report(&applied(&[]), Mode::Check), ["voice-bot: unchanged"]);
        assert_eq!(
            report(&applied(&["endpoint", "secret"]), Mode::Write),
            ["voice-bot: changed (endpoint, secret)"]
        );
        assert_eq!(
            report(&applied(&["name", "endpoint", "secret"]), Mode::Check),
            ["voice-bot: would change (name, endpoint, secret)"]
        );
        assert_eq!(
            report(&applied(&["audio"]), Mode::Write),
            ["voice-bot: changed (audio)"]
        );
    }

    /// The lines of one service's block in `deploy/docker-compose.yml`: from `  <service>:` to the next
    /// line at the same indentation.
    fn service_block<'a>(compose: &'a str, service: &str) -> Vec<&'a str> {
        let heading = format!("  {service}:");
        compose
            .lines()
            .skip_while(|line| *line != heading)
            .skip(1)
            .take_while(|line| {
                line.is_empty() || line.starts_with("   ") || line.trim_start().starts_with('#')
            })
            .collect()
    }

    #[test]
    fn the_server_and_the_one_shot_both_read_the_voice_bot_private_networks() {
        // The one wiring mistake a unit test can catch and a running stack would hide: the console and
        // `voice-bot apply` checking a bot's address against different settings because only one service
        // passes the variable through.
        let compose = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/docker-compose.yml"),
        )
        .expect("the compose file");
        let variable = siphon_pbx_core::config::environment::VOICE_BOT_PRIVATE_NETWORKS;
        let line = format!("{variable}: ${{{variable}:-}}");
        for service in ["siphon-pbx", "voice-bot-apply"] {
            let block = service_block(&compose, service);
            assert!(
                !block.is_empty(),
                "no {service} service in the compose file"
            );
            assert!(
                block.iter().any(|entry| entry.trim() == line),
                "{variable} is not passed into {service}"
            );
        }
    }
}
