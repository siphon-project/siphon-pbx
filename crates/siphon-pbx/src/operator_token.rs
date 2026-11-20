//! `siphon-pbx operator-token issue --as <operator email> --scope <scope> [--scope ...] [--expires <days>]
//! [--name <name>] --out <file>`: issue an operator token for configuration management, once.
//!
//! The token is written to `<file>` and nowhere else: the file is created new, mode 0600, and an existing
//! one is refused rather than overwritten, so a playbook that runs twice cannot silently replace the token a
//! system already holds. It is never printed. The file is made before the token is issued, so a path that
//! cannot be written costs nothing; if issuing then fails, the empty file is removed again.
//!
//! It reaches the database and records its change as `brand apply` does: against an operator who already
//! exists, as the console would record the same token issued there. A token acts as that operator.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use siphon_pbx_core::api_tokens::LIFETIME_DAYS;
use siphon_pbx_core::operator_tokens::{self, IssuedOperatorToken, NewOperatorToken, Scope};

use crate::one_shot;

/// What `operator-token issue` was asked to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Issue {
    /// The address the operator the token acts as signs in with.
    pub operator: String,
    pub scopes: Vec<Scope>,
    /// Days until it expires; the server's default when not given.
    pub expires_in_days: Option<u32>,
    /// The token's name; one naming when it was issued when not given.
    pub name: Option<String>,
    /// Where the token is written.
    pub out: PathBuf,
}

/// The value after `option`, which must be there and must not be another option.
fn value<'a>(
    option: &str,
    arguments: &mut impl Iterator<Item = &'a String>,
    what: &str,
) -> Result<&'a String, String> {
    arguments
        .next()
        .filter(|value| !value.starts_with("--") && !value.trim().is_empty())
        .ok_or_else(|| format!("{option} takes {what}"))
}

/// The scopes in one `--scope`: one name, or several separated by commas, which is how the compose service
/// passes the scopes its one variable holds.
fn scopes(text: &str) -> Result<Vec<Scope>, String> {
    text.split(',')
        .map(str::trim)
        .filter(|scope| !scope.is_empty())
        .map(|scope| {
            Scope::parse(scope).ok_or_else(|| {
                format!(
                    "{scope} is not an operator token scope; the scopes are {}",
                    Scope::ALL
                        .iter()
                        .map(|scope| scope.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
        })
        .collect()
}

/// The arguments after `operator-token issue`, in any order.
pub fn parse_issue(arguments: &[String]) -> Result<Issue, String> {
    let mut operator = None;
    let mut chosen = Vec::new();
    let mut expires_in_days = None;
    let mut name = None;
    let mut out = None;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--as" => {
                let email = value(
                    "--as",
                    &mut arguments,
                    "the email address of an operator (in the compose stack, SIPHON_PBX_OPERATOR_TOKEN_OPERATOR)",
                )?;
                if operator.replace(email.clone()).is_some() {
                    return Err("--as is given more than once".to_owned());
                }
            }
            "--scope" => {
                let text = value(
                    "--scope",
                    &mut arguments,
                    "a scope (in the compose stack, SIPHON_PBX_OPERATOR_TOKEN_SCOPES)",
                )?;
                chosen.extend(scopes(text)?);
            }
            "--expires" => {
                let text = value("--expires", &mut arguments, "a number of days, such as 90")?;
                let days: u32 = text
                    .strip_suffix('d')
                    .unwrap_or(text)
                    .parse()
                    .map_err(|_| format!("--expires takes a number of days, not {text:?}"))?;
                if !LIFETIME_DAYS.contains(&days) {
                    return Err(format!(
                        "--expires takes between {} and {} days",
                        LIFETIME_DAYS.start(),
                        LIFETIME_DAYS.end()
                    ));
                }
                if expires_in_days.replace(days).is_some() {
                    return Err("--expires is given more than once".to_owned());
                }
            }
            "--name" => {
                let text = value("--name", &mut arguments, "a name for the token")?;
                if name.replace(text.clone()).is_some() {
                    return Err("--name is given more than once".to_owned());
                }
            }
            "--out" => {
                let path = value("--out", &mut arguments, "the file to write the token to")?;
                if out.replace(PathBuf::from(path)).is_some() {
                    return Err("--out is given more than once".to_owned());
                }
            }
            other => return Err(format!("operator-token issue does not take {other}")),
        }
    }
    if chosen.is_empty() {
        return Err("operator-token issue needs at least one --scope".to_owned());
    }
    Ok(Issue {
        operator: operator.ok_or_else(|| {
            "operator-token issue needs --as <operator email>: the existing operator the token acts as"
                .to_owned()
        })?,
        scopes: chosen,
        expires_in_days,
        name,
        out: out.ok_or_else(|| {
            "operator-token issue needs --out <file>: the token is written there and never printed"
                .to_owned()
        })?,
    })
}

/// The file the token goes to, made new and readable by its owner only. An existing file is refused.
fn create(out: &Path) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(out)
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => format!(
                "{} already exists; operator-token issue never overwrites a token file. Remove it (and revoke the token it holds) or choose another --out",
                out.display()
            ),
            _ => format!("cannot create {}: {error}", out.display()),
        })
}

/// Issue the token: the lines to print when it is done, or why it was not, in which case no token works.
pub async fn run(issue: &Issue) -> Result<Vec<String>, String> {
    let mut file = create(&issue.out)?;
    let issued = match issued(issue).await {
        Ok(issued) => issued,
        Err(message) => {
            drop(file);
            if let Err(error) = std::fs::remove_file(&issue.out) {
                return Err(format!(
                    "{message} (and the empty {} could not be removed: {error})",
                    issue.out.display()
                ));
            }
            return Err(message);
        }
    };
    file.write_all(format!("{}\n", issued.token).as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            format!(
                "token {} was issued but could not be written to {}: {error}; revoke it at the operator console",
                issued.details.name,
                issue.out.display()
            )
        })?;
    Ok(report(&issued, &issue.out))
}

async fn issued(issue: &Issue) -> Result<IssuedOperatorToken, String> {
    let database = one_shot::database_for("issue the operator token").await?;
    let operator = one_shot::operator(&database, &issue.operator).await?;
    let name = issue.name.clone().unwrap_or_else(|| {
        format!(
            "issued by siphon-pbx operator-token at {}",
            jiff::Timestamp::now()
                .round(jiff::Unit::Second)
                .unwrap_or_else(|_| jiff::Timestamp::now())
        )
    });
    operator_tokens::issue(
        &database,
        &operator,
        &NewOperatorToken {
            name,
            scopes: issue.scopes.clone(),
            expires_in_days: issue.expires_in_days,
        },
    )
    .await
    .map_err(|error| format!("cannot issue the operator token: {error}"))
}

/// What the command prints: everything about the token but the token.
pub fn report(issued: &IssuedOperatorToken, out: &Path) -> Vec<String> {
    let details = &issued.details;
    vec![format!(
        "operator-token: issued \u{201c}{}\u{201d} (\u{2026}{}, {}, expires {}) to {}",
        details.name,
        details.hint,
        details
            .scopes
            .iter()
            .map(|scope| scope.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        details.expires_at,
        out.display()
    )]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn operator_token_issue_takes_an_operator_scopes_a_lifetime_and_a_file_in_any_order() {
        assert_eq!(
            parse_issue(&arguments(&[
                "--scope",
                "organisations:write",
                "--as",
                "operator@example.com",
                "--out",
                "/out/token",
                "--scope",
                "organisations:read,voice-bot:write",
                "--expires",
                "30d",
            ])),
            Ok(Issue {
                operator: "operator@example.com".to_owned(),
                scopes: vec![
                    Scope::OrganisationsWrite,
                    Scope::OrganisationsRead,
                    Scope::VoiceBotWrite
                ],
                expires_in_days: Some(30),
                name: None,
                out: PathBuf::from("/out/token"),
            })
        );
        let named = parse_issue(&arguments(&[
            "--as",
            "operator@example.com",
            "--scope",
            "organisations:read",
            "--name",
            "Provisioning",
            "--out",
            "token",
            "--expires",
            "365",
        ]))
        .expect("parsed");
        assert_eq!(named.name.as_deref(), Some("Provisioning"));
        assert_eq!(named.expires_in_days, Some(365));
    }

    #[test]
    fn operator_token_issue_takes_the_trunk_scopes_and_names_every_scope_it_refuses_one_beside() {
        let issued = parse_issue(&arguments(&[
            "--as",
            "operator@example.com",
            "--scope",
            "trunks:read,trunks:write,trunks:secrets",
            "--out",
            "token",
        ]))
        .expect("parsed");
        assert_eq!(
            issued.scopes,
            vec![Scope::TrunksRead, Scope::TrunksWrite, Scope::TrunksSecrets]
        );
        // A scope no operator route asks for is refused, not stored for later, and the refusal lists the
        // ones that are taken.
        let refused = parse_issue(&arguments(&[
            "--as",
            "operator@example.com",
            "--scope",
            "flows:read",
            "--out",
            "token",
        ]))
        .expect_err("no such scope");
        assert!(refused.contains("flows:read"), "{refused}");
        assert!(refused.contains("trunks:secrets"), "{refused}");
    }

    #[test]
    fn operator_token_issue_takes_the_number_and_default_flow_scopes() {
        let issued = parse_issue(&arguments(&[
            "--as",
            "operator@example.com",
            "--scope",
            "numbers:read,numbers:write",
            "--scope",
            "flows:write",
            "--out",
            "token",
        ]))
        .expect("parsed");
        assert_eq!(
            issued.scopes,
            vec![Scope::NumbersRead, Scope::NumbersWrite, Scope::FlowsWrite]
        );
        // `flows:read` is an organisation token's scope, which no operator route reads.
        let refused = parse_issue(&arguments(&[
            "--as",
            "operator@example.com",
            "--scope",
            "flows:read",
            "--out",
            "token",
        ]))
        .expect_err("refused");
        assert!(refused.contains("flows:write"), "{refused}");
    }

    #[test]
    fn operator_token_issue_takes_the_extension_scopes() {
        let issued = parse_issue(&arguments(&[
            "--as",
            "operator@example.com",
            "--scope",
            "extensions:read,extensions:write",
            "--scope",
            "extensions:credentials",
            "--out",
            "token",
        ]))
        .expect("parsed");
        assert_eq!(
            issued.scopes,
            vec![
                Scope::ExtensionsRead,
                Scope::ExtensionsWrite,
                Scope::ExtensionsCredentials
            ]
        );
    }

    #[test]
    fn operator_token_issue_is_refused_without_what_it_needs_and_never_takes_the_token_on_the_line()
    {
        for (refused, says) in [
            (&["--scope", "organisations:read", "--out", "t"][..], "--as"),
            (&["--as", "operator@example.com", "--out", "t"], "--scope"),
            (
                &[
                    "--as",
                    "operator@example.com",
                    "--scope",
                    "organisations:read",
                ],
                "--out",
            ),
            // What the compose service passes when a variable is unset.
            (
                &["--as", "", "--scope", "organisations:read", "--out", "t"],
                "SIPHON_PBX_OPERATOR_TOKEN_OPERATOR",
            ),
            (
                &["--as", "operator@example.com", "--scope", "", "--out", "t"],
                "SIPHON_PBX_OPERATOR_TOKEN_SCOPES",
            ),
            (
                &[
                    "--as",
                    "operator@example.com",
                    "--scope",
                    "flows:read",
                    "--out",
                    "t",
                ],
                "flows:read",
            ),
            (
                &[
                    "--as",
                    "operator@example.com",
                    "--scope",
                    "organisations:read",
                    "--out",
                    "t",
                    "--expires",
                    "366",
                ],
                "between 1 and 365",
            ),
            (
                &[
                    "--as",
                    "operator@example.com",
                    "--scope",
                    "organisations:read",
                    "--out",
                    "t",
                    "--token",
                    "x",
                ],
                "--token",
            ),
            (
                &[
                    "--as",
                    "a@example.com",
                    "--as",
                    "b@example.com",
                    "--scope",
                    "organisations:read",
                    "--out",
                    "t",
                ],
                "more than once",
            ),
        ] {
            let answer = parse_issue(&arguments(refused));
            assert!(
                answer.as_ref().is_err_and(|message| message.contains(says)),
                "{refused:?}: {answer:?}"
            );
        }
    }

    #[test]
    fn what_the_command_prints_names_the_token_and_never_carries_it() {
        let token = format!("spbx_op_{}", "ab".repeat(32));
        let issued = IssuedOperatorToken {
            token: token.clone(),
            details: siphon_pbx_core::operator_tokens::OperatorToken {
                id: siphon_pbx_core::OperatorTokenId::new("00000000-0000-4000-8000-000000000001"),
                name: "Provisioning".to_owned(),
                hint: token[token.len() - 4..].to_owned(),
                scopes: vec![Scope::OrganisationsWrite],
                operator_id: siphon_pbx_core::OperatorId::new(
                    "00000000-0000-4000-8000-000000000002",
                ),
                created_by: "Robin Hale".to_owned(),
                created_at: jiff::Timestamp::UNIX_EPOCH,
                expires_at: jiff::Timestamp::UNIX_EPOCH,
                last_used_at: None,
                revoked_at: None,
            },
        };
        let lines = report(&issued, Path::new("/out/token"));
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("operator-token: issued \u{201c}Provisioning\u{201d} (\u{2026}abab, organisations:write, expires "), "{lines:?}");
        assert!(lines[0].ends_with(" to /out/token"), "{lines:?}");
        assert!(!lines[0].contains(&token[..20]), "{lines:?}");
    }

    #[test]
    fn the_token_file_is_made_new_for_its_owner_only_and_an_existing_one_is_never_overwritten() {
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-operator-token-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("directory");
        let out = directory.join("token");
        let _ = std::fs::remove_file(&out);
        drop(create(&out).expect("made"));
        let mode = std::fs::metadata(&out)
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600, "{mode:o}");
        std::fs::write(&out, "spbx_op_kept\n").expect("write");
        let refused = create(&out);
        assert!(
            refused
                .as_ref()
                .is_err_and(|message| message.contains("never overwrites")),
            "{:?}",
            refused.err()
        );
        assert_eq!(
            std::fs::read_to_string(&out).expect("read"),
            "spbx_op_kept\n",
            "the existing token was left alone"
        );
        std::fs::remove_dir_all(&directory).expect("clean up");
    }
}
