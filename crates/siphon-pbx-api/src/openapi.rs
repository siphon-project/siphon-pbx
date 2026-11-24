//! The OpenAPI 3.1 document for the operator API, `openapi/operator.json`, written by hand.
//!
//! It is served at `GET /api/v1/openapi.json` with no token: it holds no secrets, and an integrator needs it
//! before they have one. What keeps it true is tested, not trusted: every route in
//! [`crate::OPERATOR_ROUTES`] an operator token may use is in it with the same scopes, nothing else is, every
//! request example reads into the type the route takes, and every answer the routes give is checked against the
//! schema of its status (`tests/api.rs`).

use axum::http::{HeaderValue, header};
use axum::response::IntoResponse;

/// The document, as served.
pub const DOCUMENT: &str = include_str!("../openapi/operator.json");

/// `GET /openapi.json`: the document. Public, static and read-only.
pub async fn serve() -> impl IntoResponse {
    (
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
        ],
        DOCUMENT,
    )
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use serde::de::DeserializeOwned;
    use serde_json::Value;
    use siphon_pbx_core::operator_tokens::Scope;

    use super::DOCUMENT;
    use crate::operator_access::{Access, ROUTES};

    fn document() -> Value {
        serde_json::from_str(DOCUMENT).expect("the document is JSON")
    }

    /// Every `(METHOD, path)` the document describes, with its operation.
    fn operations(document: &Value) -> BTreeMap<(String, String), Value> {
        let mut found = BTreeMap::new();
        for (path, item) in document["paths"].as_object().expect("paths") {
            for (method, operation) in item.as_object().expect("a path item") {
                found.insert((method.to_uppercase(), path.clone()), operation.clone());
            }
        }
        found
    }

    /// The scopes a token needs for a route, as the table says: none for a route no token may use.
    fn table() -> BTreeMap<(String, String), String> {
        ROUTES
            .iter()
            .filter_map(|route| match route.access {
                Access::Token(scope) => Some((
                    (route.method.to_owned(), route.path.to_owned()),
                    Scope::as_str(scope).to_owned(),
                )),
                Access::Open | Access::Session => None,
            })
            .collect()
    }

    #[test]
    fn the_document_is_an_openapi_3_1_object_with_the_operator_token_scheme() {
        let document = document();
        assert!(
            document["openapi"]
                .as_str()
                .is_some_and(|version| version.starts_with("3.1")),
            "{}",
            document["openapi"]
        );
        assert_eq!(
            document["components"]["securitySchemes"]["operatorToken"]["scheme"],
            "bearer"
        );
        assert_eq!(
            document["components"]["securitySchemes"]["operatorToken"]["type"],
            "http"
        );
    }

    #[test]
    fn every_route_a_token_may_use_is_in_the_document_and_nothing_else_is() {
        let table = table();
        // A positive control on the table side: it holds the routes this is about.
        assert!(table.len() > 60, "{} routes a token may use", table.len());
        let documented = operations(&document());
        let in_table: BTreeSet<_> = table.keys().cloned().collect();
        let in_document: BTreeSet<_> = documented.keys().cloned().collect();
        let missing: Vec<_> = in_table.difference(&in_document).collect();
        assert!(
            missing.is_empty(),
            "routes a token may use, undocumented: {missing:?}"
        );
        let invented: Vec<_> = in_document.difference(&in_table).collect();
        assert!(
            invented.is_empty(),
            "operations the table gives no token: {invented:?}"
        );
    }

    #[test]
    fn every_operation_names_exactly_the_scope_the_table_gives_it() {
        let table = table();
        let documented = operations(&document());
        for (route, scope) in &table {
            let operation = &documented[route];
            let security = operation["security"].as_array().expect("security");
            assert_eq!(security.len(), 1, "{route:?}: {security:?}");
            let requirement = security[0].as_object().expect("a requirement");
            assert_eq!(
                requirement.keys().collect::<Vec<_>>(),
                ["operatorToken"],
                "{route:?}"
            );
            assert_eq!(
                requirement["operatorToken"],
                serde_json::json!([scope]),
                "{route:?}"
            );
        }
    }

    #[test]
    fn every_path_parameter_of_a_route_is_declared_and_nothing_else_is() {
        for ((method, path), operation) in operations(&document()) {
            let in_path: BTreeSet<String> = path
                .split('{')
                .skip(1)
                .filter_map(|rest| rest.split('}').next())
                .map(str::to_owned)
                .collect();
            let declared: BTreeSet<String> = operation["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|parameter| parameter["in"] == "path")
                .map(|parameter| parameter["name"].as_str().expect("name").to_owned())
                .collect();
            assert_eq!(in_path, declared, "{method} {path}");
        }
    }

    fn reads_as<T: DeserializeOwned>(example: &Value) -> Result<(), String> {
        serde_json::from_value::<T>(example.clone())
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    type Reader = fn(&Value) -> Result<(), String>;

    /// The real type each operation's body is read into by its handler.
    fn reader(method: &str, path: &str) -> Option<Reader> {
        use crate::routes::{extensions, numbers, operator, retention, teams};
        use siphon_pbx_core::deployment_voice_bot::DeploymentVoiceBotSettings;
        use siphon_pbx_core::ims_lines::NewImsLine;
        use siphon_pbx_core::numbers::NumberEntry;
        use siphon_pbx_core::organisation::Organisation;
        use siphon_pbx_core::siprec::OrganisationSettings;
        use siphon_pbx_core::transfer_destinations::TransferSettings;
        use siphon_pbx_core::trunks::TrunkSettings;
        let read: Reader = match (method, path) {
            ("POST", "/operator/organisations")
            | ("PUT", "/operator/organisations/by-ref/{external_ref}") => {
                reads_as::<operator::NewOrganisation>
            }
            ("PUT", "/operator/organisations/{id}") => reads_as::<Organisation>,
            ("POST", "/operator/organisations/{id}/hostnames") => reads_as::<operator::NewHostname>,
            ("PUT", "/operator/organisations/{id}/sip-domain") => {
                reads_as::<operator::SipDomainBody>
            }
            ("PUT", "/operator/organisations/{id}/external-ref") => {
                reads_as::<operator::ExternalRefBody>
            }
            ("PUT", "/operator/organisations/{id}/dialling-plan") => {
                reads_as::<crate::routes::system::DiallingPlanState>
            }
            ("PUT", "/operator/organisations/{id}/ims-domain") => {
                reads_as::<operator::ImsDomainBody>
            }
            ("PUT", "/operator/organisations/{id}/ims-pcscf") => reads_as::<operator::ImsPcscfBody>,
            ("PUT", "/operator/organisations/{id}/ims-lines/{extension}") => reads_as::<NewImsLine>,
            ("PUT", "/operator/organisations/{id}/teams-label") => {
                reads_as::<teams::TeamsLabelBody>
            }
            ("PUT", "/operator/organisations/{id}/transfer-destinations") => {
                reads_as::<TransferSettings>
            }
            ("PUT", "/operator/organisations/{id}/siprec") => reads_as::<OrganisationSettings>,
            ("POST", "/operator/organisations/{id}/invite") => {
                reads_as::<operator::OrganisationInvite>
            }
            ("PUT", "/operator/organisations/{id}/retention/{kind}") => reads_as::<retention::Days>,
            ("PUT", "/operator/organisations/{id}/trunks/by-name/{name}") => {
                reads_as::<TrunkSettings>
            }
            ("PUT", "/operator/organisations/{id}/extensions/{number}") => {
                reads_as::<extensions::PutBody>
            }
            ("PUT", "/operator/organisations/{id}/extensions/{number}/registration") => {
                reads_as::<extensions::RegistrationBody>
            }
            ("PUT", "/operator/organisations/{id}/extensions/{number}/outbound-caller-id") => {
                reads_as::<extensions::OutboundCallerIdBody>
            }
            ("PUT", "/operator/organisations/{id}/extensions/{number}/outbound-flow") => {
                reads_as::<extensions::OutboundFlowBody>
            }
            ("PUT", "/operator/organisations/{id}/numbers/{number}")
            | ("PUT", "/operator/organisations/{id}/number-ranges/{range}") => {
                reads_as::<numbers::Target>
            }
            ("POST", "/operator/organisations/{id}/owned-numbers") => reads_as::<NumberEntry>,
            ("PUT", "/operator/voice-bot") => reads_as::<DeploymentVoiceBotSettings>,
            _ => return None,
        };
        Some(read)
    }

    #[test]
    fn every_request_example_reads_into_the_type_its_handler_takes() {
        let mut read = 0;
        for ((method, path), operation) in operations(&document()) {
            let body = &operation["requestBody"]["content"]["application/json"];
            if body.is_null() {
                assert!(
                    reader(&method, &path).is_none(),
                    "{method} {path} takes no body but a reader is registered for it"
                );
                continue;
            }
            let reader = reader(&method, &path)
                .unwrap_or_else(|| panic!("{method} {path} has a body and no registered type"));
            let example = &body["example"];
            assert!(example.is_object(), "{method} {path} has no example body");
            reader(example).unwrap_or_else(|error| panic!("{method} {path}: {error}"));
            // The positive control: the reader refuses a field the type does not name, so reading the example
            // proves something about its field names.
            let mut stray = example.clone();
            stray["walked_by_a_test"] = Value::Bool(true);
            assert!(
                reader(&stray).is_err(),
                "{method} {path}: the type took a field it does not have"
            );
            read += 1;
        }
        assert!(read >= 24, "only {read} examples read");
    }
}
