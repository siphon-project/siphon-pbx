//! Writing the deployment's second factor switches where every node reads them from, at start.

use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::second_factor_policy;

/// Write the deployment's second factor switches to the policy row and say what they are.
pub async fn apply(database: &Database, config: &Config) -> Result<(), String> {
    let relying_party = config
        .public_address()
        .map_err(|error| error.to_string())?
        .host()
        .to_string();
    second_factor_policy::apply_deployment(database, &config.second_factor, &relying_party)
        .await
        .map_err(|error| format!("cannot set the second factor policy: {error}"))?;
    let second_factor = &config.second_factor;
    if second_factor.require_operators || second_factor.require_organisations {
        tracing::info!(
            operators = second_factor.require_operators,
            organisations = second_factor.require_organisations,
            grace_days = second_factor.grace_days,
            "a second factor is required of accounts, which are restricted to enrolling once their grace is over"
        );
    }
    Ok(())
}
