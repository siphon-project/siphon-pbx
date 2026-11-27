//! `siphon-pbx operator create --email <address> [--name <name>]`: create an operator account without the
//! console, for a deployment that has none (single-organisation mode) or that is provisioned by a playbook.
//!
//! The account has no password and cannot sign in until `reset-password --operator` gives it one; it exists
//! to own operator tokens (`operator-token issue --as <address>`). Idempotent by address: an operator that
//! exists is reported and left as it is, so a playbook can run it every time. The creation is recorded in the
//! audit log against the account itself, as the console records the first operator's.

use siphon_pbx_core::operators;

use crate::one_shot;

/// What `operator create` was asked to do.
#[derive(Debug, PartialEq, Eq)]
pub struct Create {
    pub email: String,
    /// The account's name; its address when not given.
    pub name: Option<String>,
}

/// The arguments after `operator create`, in any order.
pub fn parse_create(arguments: &[String]) -> Result<Create, String> {
    let mut email = None;
    let mut name = None;
    let mut arguments = arguments.iter();
    while let Some(argument) = arguments.next() {
        let slot = match argument.as_str() {
            "--email" => &mut email,
            "--name" => &mut name,
            other => return Err(format!("operator create does not take {other}")),
        };
        let value = arguments
            .next()
            .filter(|value| !value.starts_with("--") && !value.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "{argument} takes a value (in the compose stack, SIPHON_PBX_OPERATOR_CREATE_{})",
                    argument.trim_start_matches("--").to_uppercase()
                )
            })?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("{argument} is given more than once"));
        }
    }
    Ok(Create {
        email: email.ok_or_else(|| {
            "operator create needs --email <address> (in the compose stack, SIPHON_PBX_OPERATOR_CREATE_EMAIL)"
                .to_owned()
        })?,
        name,
    })
}

/// Create the operator: the line to print when it is done, or why it was not.
pub async fn run(create: &Create) -> Result<Vec<String>, String> {
    let database = one_shot::database_for("create the operator").await?;
    let name = create.name.as_deref().unwrap_or(&create.email);
    let (_, created) = operators::ensure(&database, name, &create.email)
        .await
        .map_err(|error| format!("cannot create the operator: {error}"))?;
    let email = create.email.trim();
    Ok(vec![if created {
        format!("operator create: created {email}, with no password")
    } else {
        format!("operator create: {email} already exists, left as it is")
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn operator_create_takes_an_address_and_an_optional_name_in_any_order() {
        assert_eq!(
            parse_create(&arguments(&[
                "--name",
                "Provisioning",
                "--email",
                "ops@example.com"
            ])),
            Ok(Create {
                email: "ops@example.com".to_owned(),
                name: Some("Provisioning".to_owned()),
            })
        );
        assert_eq!(
            parse_create(&arguments(&["--email", "ops@example.com"])),
            Ok(Create {
                email: "ops@example.com".to_owned(),
                name: None,
            })
        );
    }

    #[test]
    fn operator_create_refuses_what_it_cannot_act_on() {
        for refused in [
            &[][..],
            &["--name", "Provisioning"],
            &["--email"],
            &["--email", ""],
            &["--email", "--name"],
            &["--email", "a@example.com", "--email", "b@example.com"],
            &["--email", "a@example.com", "--password", "x"],
        ] {
            assert!(parse_create(&arguments(refused)).is_err(), "{refused:?}");
        }
    }
}
