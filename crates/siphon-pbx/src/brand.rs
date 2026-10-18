//! `siphon-pbx brand apply <dir> --as <operator email> [--check]`: apply the deployment's brand from a
//! directory, for configuration management. The directory holds `brand.yaml` and the files it names
//! (see `siphon_pbx_core::brand_apply`).
//!
//! It reaches the database with the server's own configuration, so whoever can run it could already
//! change the brand there; it records each change against an operator who already exists, exactly as
//! the console would, rather than against an account of its own.
//!
//! The last line it prints is one a playbook can read: `brand: unchanged`, or `brand: changed (<what>)`
//! (`brand: would change (<what>)` with `--check`). Before it, when the SIP product changed, a line says
//! siphon-sip must be rendered again and restarted, since siphon-sip reads its name only when it starts.

use std::path::PathBuf;

use siphon_pbx_core::brand_apply::{self, Applied, Mode};
use siphon_pbx_core::operators;

use crate::one_shot;

/// What `brand apply` was asked to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Apply {
    /// The brand directory, holding `brand.yaml`.
    pub directory: PathBuf,
    /// The address the operator the changes are recorded against signs in with.
    pub operator: String,
    pub mode: Mode,
}

/// The arguments after `brand apply`: a directory, `--as <email>` and optionally `--check`, in any order.
pub fn parse_apply(arguments: &[String]) -> Result<Apply, String> {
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
                    .ok_or("--as takes the email address of an operator (in the compose stack, SIPHON_PBX_BRAND_OPERATOR)")?;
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
                return Err(format!("brand apply does not take {option}"));
            }
            path => {
                if directory.replace(PathBuf::from(path)).is_some() {
                    return Err("brand apply takes one brand directory".to_owned());
                }
            }
        }
    }
    Ok(Apply {
        directory: directory.ok_or("brand apply needs the brand directory holding brand.yaml")?,
        operator: operator.ok_or(
            "brand apply needs --as <operator email>: the existing operator the change is recorded against",
        )?,
        mode,
    })
}

/// Apply the brand: the lines to print when it is done, or why it was not, in which case nothing was
/// written.
pub async fn run(apply: &Apply) -> Result<Vec<String>, String> {
    // The directory first: a refused file is reported without the database being reachable.
    let prepared = brand_apply::prepare(&apply.directory).map_err(|error| error.to_string())?;
    let database = one_shot::database_for("apply the brand").await?;
    let operator = operators::by_email(&database, &apply.operator)
        .await
        .map_err(|error| format!("cannot look the operator up: {error}"))?
        .ok_or_else(|| format!("no operator {}; create one first", apply.operator.trim()))?;
    let applied = brand_apply::apply(&database, &operator, &prepared, apply.mode)
        .await
        .map_err(|error| error.to_string())?;
    Ok(report(&applied, apply.mode))
}

/// The line that says siphon-sip must be rendered again and restarted to carry a new SIP product.
pub const SIP_PRODUCT_CHANGED: &str =
    "sip product changed: siphon-sip must be re-rendered (init-telephony) and restarted";
/// The same, for `--check`.
pub const SIP_PRODUCT_WOULD_CHANGE: &str = "sip product would change: siphon-sip would then need to be re-rendered (init-telephony) and restarted";

/// What the command prints, the summary a playbook reads last.
pub fn report(applied: &Applied, mode: Mode) -> Vec<String> {
    let mut lines = Vec::new();
    if applied.sip_product_changed {
        lines.push(
            match mode {
                Mode::Write => SIP_PRODUCT_CHANGED,
                Mode::Check => SIP_PRODUCT_WOULD_CHANGE,
            }
            .to_owned(),
        );
    }
    lines.push(if applied.changed.is_empty() {
        "brand: unchanged".to_owned()
    } else {
        let verb = match mode {
            Mode::Write => "changed",
            Mode::Check => "would change",
        };
        format!("brand: {verb} ({})", applied.changed.join(", "))
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn brand_apply_takes_a_directory_an_operator_and_optionally_a_check_in_any_order() {
        assert_eq!(
            parse_apply(&arguments(&["/brand", "--as", "operator@example.com"])),
            Ok(Apply {
                directory: PathBuf::from("/brand"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Write,
            })
        );
        assert_eq!(
            parse_apply(&arguments(&[
                "--check",
                "--as",
                "operator@example.com",
                "/brand"
            ])),
            Ok(Apply {
                directory: PathBuf::from("/brand"),
                operator: "operator@example.com".to_owned(),
                mode: Mode::Check,
            })
        );
    }

    #[test]
    fn brand_apply_is_refused_without_an_operator_or_a_directory_or_with_anything_else() {
        let missing_operator = parse_apply(&arguments(&["/brand"]));
        assert!(
            missing_operator
                .as_ref()
                .is_err_and(|message| message.contains("--as <operator email>")),
            "{missing_operator:?}"
        );
        // What the compose service passes when its variable is unset names the variable.
        let unset = parse_apply(&arguments(&["/brand", "--as", ""]));
        assert!(
            unset
                .as_ref()
                .is_err_and(|message| message.contains("SIPHON_PBX_BRAND_OPERATOR")),
            "{unset:?}"
        );
        let missing_directory = parse_apply(&arguments(&["--as", "operator@example.com"]));
        assert!(
            missing_directory
                .as_ref()
                .is_err_and(|message| message.contains("brand directory")),
            "{missing_directory:?}"
        );
        for refused in [
            &[][..],
            &["/brand", "--as"],
            &["/brand", "--as", "--check"],
            // What the compose service passes when SIPHON_PBX_BRAND_OPERATOR is unset.
            &["/brand", "--as", ""],
            &["/brand", "--as", "a@example.com", "--as", "b@example.com"],
            &["/brand", "/other", "--as", "operator@example.com"],
            &[
                "/brand",
                "--as",
                "operator@example.com",
                "--check",
                "--check",
            ],
            &["/brand", "--as", "operator@example.com", "--force"],
        ] {
            assert!(
                parse_apply(&arguments(refused)).is_err(),
                "{refused:?} was taken"
            );
        }
    }

    fn applied(changed: &[&'static str], sip_product_changed: bool) -> Applied {
        Applied {
            changed: changed.to_vec(),
            sip_product_changed,
            written: !changed.is_empty(),
            revision: 3,
        }
    }

    #[test]
    fn the_last_line_says_whether_the_brand_changed_and_what() {
        assert_eq!(
            report(&applied(&[], false), Mode::Write),
            ["brand: unchanged"]
        );
        assert_eq!(
            report(&applied(&[], false), Mode::Check),
            ["brand: unchanged"]
        );
        assert_eq!(
            report(&applied(&["accent", "logo_light"], false), Mode::Write),
            ["brand: changed (accent, logo_light)"]
        );
        assert_eq!(
            report(&applied(&["accent", "logo_light"], false), Mode::Check),
            ["brand: would change (accent, logo_light)"]
        );
        assert_eq!(
            report(&applied(&["default_theme"], false), Mode::Write),
            ["brand: changed (default_theme)"]
        );
    }

    #[test]
    fn a_changed_sip_product_and_nothing_else_asks_for_siphon_sip_to_be_rendered_and_restarted() {
        assert_eq!(
            report(
                &applied(&["product_name", "sip_product"], true),
                Mode::Write
            ),
            [
                "sip product changed: siphon-sip must be re-rendered (init-telephony) and restarted",
                "brand: changed (product_name, sip_product)"
            ]
        );
        assert_eq!(
            report(&applied(&["sip_product"], true), Mode::Check),
            [
                SIP_PRODUCT_WOULD_CHANGE,
                "brand: would change (sip_product)"
            ]
        );
        // Every other change leaves siphon-sip alone.
        for lines in [
            report(
                &applied(&["product_name", "accent", "mark"], false),
                Mode::Write,
            ),
            report(&applied(&["product_name"], false), Mode::Check),
        ] {
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(!lines[0].contains("siphon-sip"), "{lines:?}");
        }
    }
}
