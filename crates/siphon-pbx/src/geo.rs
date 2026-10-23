//! `siphon-pbx geo clear`: remove every one of the deployment's country and network rules, for an operator
//! whose own address the rules now refuse (they changed network, or a database update moved their address
//! to another country) and who can no longer reach the console to undo them. It reaches the database with
//! the server's own configuration, so whoever can run it could already change the rules there; the change
//! is recorded in the audit log against the operator it names.
//!
//! A running server reads the rules again within `geo::CACHE_LIFETIME`, so nothing has to be restarted.

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::geo;

use crate::one_shot;

/// The arguments after `geo clear`: `--as <operator email>`.
pub fn parse_clear(arguments: &[String]) -> Result<String, String> {
    match arguments {
        [flag, email] if flag == "--as" && !email.starts_with('-') && !email.trim().is_empty() => {
            Ok(email.clone())
        }
        _ => Err(
            "geo clear takes --as <operator email>, the operator the change is recorded against"
                .to_owned(),
        ),
    }
}

/// Clear the rules: what to print, or why they were not cleared.
pub async fn run_clear(operator: &str) -> Result<Vec<String>, String> {
    let database = one_shot::database_for("clear the geo rules").await?;
    let operator = one_shot::operator(&database, operator).await?;
    let removed = geo::clear(&database, Actor::Operator(&operator))
        .await
        .map_err(|error| format!("the geo rules were not cleared: {error}"))?;
    Ok(vec![format!(
        "cleared {removed} geo rule entries: every country and network may reach this deployment again (a running server applies it within {} seconds)",
        geo::CACHE_LIFETIME.as_secs()
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn clear_needs_the_operator_it_is_recorded_against() {
        assert_eq!(
            parse_clear(&arguments(&["--as", "operator@example.com"])),
            Ok("operator@example.com".to_owned())
        );
        for refused in [
            &[][..],
            &["--as"],
            &["--as", "--check"],
            &["operator@example.com"],
            &["--as", " "],
        ] {
            assert!(parse_clear(&arguments(refused)).is_err(), "{refused:?}");
        }
    }
}
