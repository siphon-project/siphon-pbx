//! The certificate gate: whether the TLS proxy in front of siphon-pbx may obtain a certificate for a
//! name.
//!
//! The proxy issues certificates on demand, the first time a name is opened, and asks here first
//! (`GET /tls/allowed?domain=<name>` on the internal listener): a 2xx lets it issue, anything else
//! cancels. Only a name siphon-pbx serves is allowed: the operator address, one of an organisation's
//! hostnames, or an organisation's SIP domain (which its phones reach over TLS), looked up on every
//! question as the site of a request is, so a hostname given in the console gets its certificate on
//! first visit, an organisation's SIP domain gets one when a phone first connects, and a name anyone
//! else points at the machine gets none.
//! An IP address never gets one: nothing is served on an address alone.
//!
//! A name the deployment's wildcard certificate covers (one label under its base,
//! [`siphon_pbx_core::wildcard_certificate`]) never gets one of its own either, even when it is an
//! organisation's: the proxy serves it the wildcard, and a certificate issued for the name itself would put
//! it in the certificate transparency logs, which is what the wildcard is there to prevent. The proxy never
//! asks for such a name while the wildcard's site is rendered; this answer is what holds should it ask
//! anyway. A name outside the base is decided exactly as before.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::{tenants, wildcard_certificate};

use crate::AppState;

/// The proxy's question.
#[derive(Deserialize)]
pub struct Question {
    #[serde(default)]
    domain: Option<String>,
}

/// What is known about a name before the database is asked.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    /// Missing, or not a name.
    Unreadable,
    /// An IP address.
    Address,
    /// The operator address.
    Operator,
    /// Allowed if an organisation has it.
    LookUp(Hostname),
}

fn decide(domain: Option<&str>, operator_host: &Hostname) -> Decision {
    let Some(Ok(name)) = domain.map(Hostname::parse) else {
        return Decision::Unreadable;
    };
    if name.is_ip_address() {
        Decision::Address
    } else if &name == operator_host {
        Decision::Operator
    } else {
        Decision::LookUp(name)
    }
}

/// 200 when a certificate may be issued for the domain, 404 when siphon-pbx does not serve it, 400
/// when it is no name, and 503 when the database cannot say, so nothing is issued while it cannot.
pub async fn allowed(
    State(state): State<AppState>,
    Query(question): Query<Question>,
) -> StatusCode {
    match decide(question.domain.as_deref(), state.public_address.host()) {
        Decision::Unreadable => StatusCode::BAD_REQUEST,
        Decision::Address => StatusCode::NOT_FOUND,
        Decision::Operator => StatusCode::OK,
        // A hostname siphon-pbx serves, or an organisation's SIP domain (which its phones reach over TLS
        // and which is not always one of its web hostnames), gets a certificate; anything else does not.
        Decision::LookUp(name) => match wildcard_certificate::base(&state.database).await {
            Ok(Some(base)) if wildcard_certificate::covers(&base, &name) => StatusCode::NOT_FOUND,
            Ok(_) => served(&state, &name).await,
            Err(error) => {
                tracing::error!(%error, domain = %name, "cannot tell whether the wildcard certificate covers a name");
                StatusCode::SERVICE_UNAVAILABLE
            }
        },
    }
}

/// 200 when siphon-pbx serves `name`, as an organisation's hostname or SIP domain or as the Arnacon app
/// listener's domain (which the proxy carries to siphon-sip); 404 when it does not.
async fn served(state: &AppState, name: &Hostname) -> StatusCode {
    if state.arnacon.hostname().as_ref() == Some(name) {
        return StatusCode::OK;
    }
    match hostnames::tenant_for(&state.database, name).await {
        Ok(Some(_)) => StatusCode::OK,
        Ok(None) => match tenants::with_sip_domain(&state.database, name).await {
            Ok(Some(_)) => StatusCode::OK,
            Ok(None) => StatusCode::NOT_FOUND,
            Err(error) => {
                tracing::error!(%error, domain = %name, "cannot tell whether a certificate may be issued");
                StatusCode::SERVICE_UNAVAILABLE
            }
        },
        Err(error) => {
            tracing::error!(%error, domain = %name, "cannot tell whether a certificate may be issued");
            StatusCode::SERVICE_UNAVAILABLE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operator_host() -> Hostname {
        Hostname::parse("pbx.test").unwrap()
    }

    #[test]
    fn the_operator_address_is_allowed_without_asking_the_database() {
        assert_eq!(
            decide(Some("pbx.test"), &operator_host()),
            Decision::Operator
        );
        assert_eq!(
            decide(Some("PBX.Test."), &operator_host()),
            Decision::Operator
        );
    }

    #[test]
    fn any_other_name_is_looked_up_in_its_stored_form() {
        assert_eq!(
            decide(Some("Office.Test."), &operator_host()),
            Decision::LookUp(Hostname::parse("office.test").unwrap())
        );
    }

    #[test]
    fn an_ip_address_gets_no_certificate_even_as_the_operator_address() {
        let by_address = Hostname::parse("192.0.2.10").unwrap();
        assert_eq!(decide(Some("192.0.2.10"), &by_address), Decision::Address);
        assert_eq!(
            decide(Some("[2001:db8::1]"), &operator_host()),
            Decision::Address
        );
    }

    #[test]
    fn a_missing_domain_or_one_that_is_no_name_is_unreadable() {
        for domain in [
            None,
            Some(""),
            Some("office.test:443"),
            Some("*.office.test"),
            Some("office test"),
        ] {
            assert_eq!(
                decide(domain, &operator_host()),
                Decision::Unreadable,
                "{domain:?}"
            );
        }
    }
}
