//! Writing the deployment's lockout and idle timeout settings where every node reads them from, at start.

use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::security_policy;

/// Write the deployment's security settings to the policy row and say what they are.
pub async fn apply(database: &Database, config: &Config) -> Result<(), String> {
    security_policy::apply_deployment(database, &config.security)
        .await
        .map_err(|error| format!("cannot set the security policy: {error}"))?;
    let security = &config.security;
    tracing::info!(
        lockout_failures = security.account_lockout_failures,
        lockout_window_minutes = security.account_lockout_window_minutes,
        lockout_minutes = security.account_lockout_minutes,
        operator_idle_minutes = security.operator_session_idle_minutes,
        user_idle_minutes = security.session_idle_minutes,
        "wrong passwords lock an account's password sign-in, and idle sessions end (0 minutes is off)"
    );
    Ok(())
}
