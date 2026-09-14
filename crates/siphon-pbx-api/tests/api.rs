//! The API as browsers use it on several hostnames: the first operator with the one-time code,
//! organisations onboarded on their own hostnames through invites, sessions that work only where
//! they belong, the changing-request header, configuration, and a flow from draft to a simulated
//! call.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use siphon_pbx_api::{AppState, Metrics, REQUESTED_WITH, REQUESTED_WITH_VALUE, SetupGate, router};
use siphon_pbx_core::hostnames::PublicAddress;
use siphon_pbx_core::testing::TestDatabase;
use tower::ServiceExt;

const CODE: &str = "0123456789abcdef";
const PASSWORD: &str = "correct horse battery staple";
/// The operator address of the servers in these tests.
const OPERATOR_URL: &str = "http://pbx.test";

/// One browser: the host it sends requests to and the cookie it holds there. Browsers made with `at`
/// talk to the same server.
struct App {
    router: Router,
    state: AppState,
    host: String,
    cookie: Option<String>,
}

struct Reply {
    status: StatusCode,
    set_cookie: Option<String>,
    cache_control: Option<String>,
    body: Value,
}

impl App {
    /// A browser at the operator address of a new server.
    fn new(test: &TestDatabase) -> Self {
        Self::serving(test, OPERATOR_URL, "pbx.test")
    }

    /// A browser at `host` of a new server whose public URL is `public_url`.
    fn serving(test: &TestDatabase, public_url: &str, host: &str) -> Self {
        let state = AppState {
            database: test.database.clone(),
            setup: Arc::new(SetupGate::open(CODE.to_owned())),
            public_address: PublicAddress::parse(public_url).expect("public URL"),
            secure_cookies: false,
            release: "test",
            metrics: Arc::new(Metrics::default()),
            live_calls: Arc::new(siphon_pbx_core::live_calls::LiveCalls::default()),
        };
        Self {
            router: router(state.clone()),
            state,
            host: host.to_owned(),
            cookie: None,
        }
    }

    /// Another browser, holding no cookie, at `host` of the same server.
    fn at(&self, host: &str) -> Self {
        Self {
            router: self.router.clone(),
            state: self.state.clone(),
            host: host.to_owned(),
            cookie: None,
        }
    }

    async fn send(&mut self, request: Request<Body>) -> Reply {
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let status = response.status();
        let header_text = |name| {
            response
                .headers()
                .get(name)
                .map(|value: &header::HeaderValue| value.to_str().expect("ascii").to_owned())
        };
        let set_cookie = header_text(header::SET_COOKIE);
        let cache_control = header_text(header::CACHE_CONTROL);
        let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .expect("body");
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()))
        };
        if let Some(cookie) = &set_cookie {
            let pair = cookie.split(';').next().expect("pair").to_owned();
            self.cookie = if pair.ends_with('=') {
                None
            } else {
                Some(pair)
            };
        }
        Reply {
            status,
            set_cookie,
            cache_control,
            body,
        }
    }

    fn builder(&self, method: &str, path: &str) -> axum::http::request::Builder {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, &self.host);
        if let Some(cookie) = &self.cookie {
            builder = builder.header(header::COOKIE, cookie);
        }
        if method != "GET" {
            builder = builder.header(REQUESTED_WITH, REQUESTED_WITH_VALUE);
        }
        builder
    }

    async fn get(&mut self, path: &str) -> Reply {
        let request = self.builder("GET", path).body(Body::empty()).unwrap();
        self.send(request).await
    }

    async fn json(&mut self, method: &str, path: &str, body: Value) -> Reply {
        let request = self
            .builder(method, path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.send(request).await
    }

    async fn delete(&mut self, path: &str) -> Reply {
        let request = self.builder("DELETE", path).body(Body::empty()).unwrap();
        self.send(request).await
    }
}

fn operator_setup(code: &str) -> Value {
    json!({
        "code": code,
        "operator": { "name": "Robin Hale", "email": "operator@example.com", "password": PASSWORD }
    })
}

fn organisation_setup(invite: &str) -> Value {
    json!({
        "invite": invite,
        "setup": {
            "organisation": { "name": "Example Office", "time_zone": "Europe/Amsterdam" },
            "administrator": { "name": "Alex Morgan", "password": PASSWORD },
            "extensions": { "first": "201", "count": 3, "names": ["Alex Morgan", "Sam Carter", "Reception"] }
        }
    })
}

/// The token an invite link carries.
fn invite_token(link: &str) -> String {
    link.rsplit_once("invite=")
        .expect("an invite link")
        .1
        .to_owned()
}

/// As a signed-in operator: create an organisation, give it `hostname` and invite `email` to set it
/// up. The organisation's id and the invite link.
async fn create_organisation(
    operator: &mut App,
    name: &str,
    hostname: &str,
    email: &str,
) -> (String, String) {
    let created = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": name, "time_zone": "Europe/Amsterdam" }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().expect("id").to_owned();
    let added = operator
        .json(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/hostnames"),
            json!({ "hostname": hostname }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let invited = operator
        .json(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/invite"),
            json!({ "email": email }),
        )
        .await;
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    (id, invited.body["link"].as_str().expect("link").to_owned())
}

/// A server with its first operator signed in at pbx.test, and Example Office onboarded on
/// office.test, its administrator signed in there.
async fn onboard(test: &TestDatabase) -> (App, App) {
    let mut operator = App::new(test);
    let created = operator
        .json("POST", "/api/v1/operator/setup", operator_setup(CODE))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let (_, link) = create_organisation(
        &mut operator,
        "Example Office",
        "office.test",
        "admin@example.com",
    )
    .await;
    let mut office = operator.at("office.test");
    let accepted = office
        .json(
            "POST",
            "/api/v1/setup",
            organisation_setup(&invite_token(&link)),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.body);
    (operator, office)
}

/// 1.5 s of silence, 8 kHz mono 16-bit PCM.
fn wav() -> Vec<u8> {
    let data_len: u32 = 24_000;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(16000u32.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0, data_len as usize));
    bytes
}

#[tokio::test]
async fn the_first_operator_is_created_once_with_the_code_and_works_only_at_the_operator_address() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut operator = App::new(&test);
    let status = operator.get("/api/v1/status").await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.body["site"], "operator");
    assert_eq!(status.body["setup_required"], true);

    let no_header = Request::builder()
        .method("POST")
        .uri("/api/v1/operator/setup")
        .header(header::HOST, "pbx.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(operator_setup(CODE).to_string()))
        .unwrap();
    assert_eq!(operator.send(no_header).await.status, StatusCode::FORBIDDEN);
    let wrong = operator
        .json(
            "POST",
            "/api/v1/operator/setup",
            operator_setup("ffffffffffffffff"),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(wrong.body["error"]["code"], "setup_code");
    // Any other host is no site yet: no organisation has a hostname.
    let elsewhere = operator
        .at("office.test")
        .json("POST", "/api/v1/operator/setup", operator_setup(CODE))
        .await;
    assert_eq!(elsewhere.status, StatusCode::NOT_FOUND);
    assert_eq!(elsewhere.body["error"]["code"], "unknown_site");

    let done = operator
        .json("POST", "/api/v1/operator/setup", operator_setup(CODE))
        .await;
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);
    let cookie = done.set_cookie.expect("operator cookie");
    assert!(cookie.starts_with("siphon_pbx_operator="), "{cookie}");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert_eq!(done.body["operator"]["name"], "Robin Hale");
    let again = operator
        .json("POST", "/api/v1/operator/setup", operator_setup(CODE))
        .await;
    assert_eq!(again.status, StatusCode::FORBIDDEN, "the code works once");
    assert_eq!(
        operator.get("/api/v1/status").await.body["setup_required"],
        false
    );
    assert_eq!(
        operator.get("/api/v1/operator/session").await.body["operator"]["email"],
        "operator@example.com"
    );

    // An organisation's endpoints are not served at the operator address.
    assert_eq!(
        operator.get("/api/v1/extensions").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "operator@example.com", "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        operator.delete("/api/v1/operator/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        operator.get("/api/v1/operator/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        operator.get("/api/v1/operator/organisations").await.status,
        StatusCode::UNAUTHORIZED
    );
    let wrong_password = operator
        .json(
            "POST",
            "/api/v1/operator/session",
            json!({ "email": "operator@example.com", "password": "nope" }),
        )
        .await;
    assert_eq!(wrong_password.status, StatusCode::UNAUTHORIZED);
    let back = operator
        .json(
            "POST",
            "/api/v1/operator/session",
            json!({ "email": "operator@example.com", "password": PASSWORD }),
        )
        .await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    let organisations = operator.get("/api/v1/operator/organisations").await;
    assert_eq!(organisations.status, StatusCode::OK);
    assert_eq!(organisations.body, json!([]));

    // The operator address is a host: any case, a trailing dot and any port are the same site, and
    // an absolute request URI names the host rather than the Host header.
    for host in ["PBX.test:8080", "pbx.test."] {
        assert_eq!(
            operator.at(host).get("/api/v1/status").await.body["site"],
            "operator",
            "{host}"
        );
    }
    let absolute = Request::builder()
        .method("GET")
        .uri("http://pbx.test/api/v1/status")
        .header(header::HOST, "elsewhere.test")
        .body(Body::empty())
        .unwrap();
    assert_eq!(operator.send(absolute).await.body["site"], "operator");
    assert_eq!(
        operator.at("pbx.test/x").get("/api/v1/status").await.body,
        json!({ "site": "unknown" })
    );
    let mut by_address = App::serving(&test, "http://[2001:db8::1]:8080", "[2001:DB8:0::1]:8080");
    assert_eq!(
        by_address.get("/api/v1/status").await.body["site"],
        "operator"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_is_onboarded_on_its_own_hostname_through_an_invite() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut operator = App::new(&test);
    assert_eq!(
        operator
            .json("POST", "/api/v1/operator/setup", operator_setup(CODE))
            .await
            .status,
        StatusCode::CREATED
    );
    let created = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": "Example Office", "time_zone": "Europe/Amsterdam" }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["hostnames"], json!([]));
    assert_eq!(created.body["has_administrator"], false);
    assert_eq!(created.body["open_invite"], Value::Null);
    let id = created.body["id"].as_str().expect("id").to_owned();
    let organisation = format!("/api/v1/operator/organisations/{id}");

    // No invite before there is a hostname to accept it on.
    assert_eq!(
        operator
            .json(
                "POST",
                &format!("{organisation}/invite"),
                json!({ "email": "admin@example.com" }),
            )
            .await
            .status,
        StatusCode::CONFLICT
    );
    // A hostname is kept in one form; the operator's own address and an IP address are refused.
    let added = operator
        .json(
            "POST",
            &format!("{organisation}/hostnames"),
            json!({ "hostname": "Office.Test." }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(added.body["hostnames"], json!(["office.test"]));
    for (hostname, refused) in [
        ("pbx.test", StatusCode::CONFLICT),
        ("192.0.2.10", StatusCode::UNPROCESSABLE_ENTITY),
        ("office.test", StatusCode::CONFLICT),
    ] {
        assert_eq!(
            operator
                .json(
                    "POST",
                    &format!("{organisation}/hostnames"),
                    json!({ "hostname": hostname }),
                )
                .await
                .status,
            refused,
            "{hostname}"
        );
    }
    // A second hostname serves the organisation until it is taken away.
    assert_eq!(
        operator
            .json(
                "POST",
                &format!("{organisation}/hostnames"),
                json!({ "hostname": "reception.test" }),
            )
            .await
            .status,
        StatusCode::CREATED
    );
    let mut reception = operator.at("reception.test");
    assert_eq!(
        reception.get("/api/v1/status").await.body["site"],
        "organisation"
    );
    assert_eq!(
        operator
            .delete(&format!("{organisation}/hostnames/reception.test"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        reception.get("/api/v1/status").await.body["site"],
        "unknown"
    );
    let no_site = reception
        .json("POST", "/api/v1/setup/invite", json!({ "invite": "0f" }))
        .await;
    assert_eq!(no_site.status, StatusCode::NOT_FOUND);
    assert_eq!(no_site.body["error"]["code"], "unknown_site");
    for missing in ["0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "not-an-id"] {
        assert_eq!(
            operator
                .get(&format!("/api/v1/operator/organisations/{missing}"))
                .await
                .status,
            StatusCode::NOT_FOUND,
            "{missing}"
        );
        assert_eq!(
            operator
                .json(
                    "POST",
                    &format!("/api/v1/operator/organisations/{missing}/hostnames"),
                    json!({ "hostname": "spare.test" }),
                )
                .await
                .status,
            StatusCode::NOT_FOUND,
            "{missing}"
        );
    }

    let invited = operator
        .json(
            "POST",
            &format!("{organisation}/invite"),
            json!({ "email": " admin@example.com" }),
        )
        .await;
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    assert_eq!(invited.cache_control.as_deref(), Some("no-store"));
    assert_eq!(invited.body["email"], "admin@example.com");
    let link = invited.body["link"].as_str().expect("link");
    assert!(
        link.starts_with("http://office.test/setup?invite="),
        "{link}"
    );
    let token = invite_token(link);
    assert_eq!(
        operator.get(&organisation).await.body["open_invite"]["email"],
        "admin@example.com"
    );

    // The invite is read and accepted on the organisation's hostname, and nowhere else.
    let mut office = operator.at("office.test");
    let status = office.get("/api/v1/status").await;
    assert_eq!(status.body["site"], "organisation");
    assert!(status.body.get("setup_required").is_none());
    let details = office
        .json("POST", "/api/v1/setup/invite", json!({ "invite": token }))
        .await;
    assert_eq!(details.status, StatusCode::OK, "{}", details.body);
    assert_eq!(details.body["email"], "admin@example.com");
    assert_eq!(details.body["organisation"]["name"], "Example Office");
    assert_eq!(
        office
            .json(
                "POST",
                "/api/v1/setup/invite",
                json!({ "invite": "0f".repeat(32) }),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator
            .json("POST", "/api/v1/setup", organisation_setup(&token))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // A weak password is refused and leaves the invite usable.
    let mut weak = organisation_setup(&token);
    weak["setup"]["administrator"]["password"] = json!("short");
    assert_eq!(
        office.json("POST", "/api/v1/setup", weak).await.status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let accepted = office
        .json("POST", "/api/v1/setup", organisation_setup(&token))
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.body);
    let cookie = accepted.set_cookie.expect("session cookie");
    assert!(cookie.starts_with("siphon_pbx_session="), "{cookie}");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert_eq!(accepted.body["user"]["name"], "Alex Morgan");
    assert_eq!(accepted.body["user"]["email"], "admin@example.com");
    assert_eq!(
        accepted.body["organisation"]["time_zone"],
        "Europe/Amsterdam"
    );
    assert_eq!(
        office
            .at("office.test")
            .json("POST", "/api/v1/setup", organisation_setup(&token))
            .await
            .status,
        StatusCode::NOT_FOUND,
        "an invite works once"
    );
    assert_eq!(
        office
            .get("/api/v1/extensions")
            .await
            .body
            .as_array()
            .expect("list")
            .len(),
        3
    );

    let set_up = operator.get(&organisation).await;
    assert_eq!(set_up.body["has_administrator"], true);
    assert_eq!(set_up.body["open_invite"], Value::Null);
    assert_eq!(
        operator
            .json(
                "POST",
                &format!("{organisation}/invite"),
                json!({ "email": "second@example.com" }),
            )
            .await
            .status,
        StatusCode::CONFLICT,
        "an organisation with an administrator takes no invite"
    );
    let renamed = operator
        .json(
            "PUT",
            &organisation,
            json!({ "name": "Example Office B.V.", "time_zone": "Europe/Amsterdam" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["name"], "Example Office B.V.");
    assert_eq!(
        office.get("/api/v1/organisation").await.body["name"],
        "Example Office B.V."
    );
    assert_eq!(
        operator.get("/api/v1/operator/organisations").await.body[0]["hostnames"],
        json!(["office.test"])
    );

    // Signing out and in again, on the organisation's hostname.
    assert_eq!(
        office.delete("/api/v1/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    let wrong_password = office
        .json(
            "POST",
            "/api/v1/session",
            json!({ "email": "admin@example.com", "password": "nope" }),
        )
        .await;
    assert_eq!(wrong_password.status, StatusCode::UNAUTHORIZED);
    let back = office
        .json(
            "POST",
            "/api/v1/session",
            json!({ "email": "admin@example.com", "password": PASSWORD }),
        )
        .await;
    assert_eq!(back.status, StatusCode::OK);
    assert_eq!(
        office.get("/api/v1/session").await.body["user"]["name"],
        "Alex Morgan"
    );
    assert_eq!(
        office.get("/api/v1/system").await.body["schema_version"],
        siphon_pbx_core::migrate::latest_version(),
        "the API reports the schema this release is at"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_session_works_only_on_the_hostnames_of_its_own_organisation() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (_, link) = create_organisation(
        &mut operator,
        "Other Office",
        "other.test",
        "other@example.com",
    )
    .await;
    let mut other = operator.at("other.test");
    let mut other_setup = organisation_setup(&invite_token(&link));
    other_setup["setup"]["organisation"]["name"] = json!("Other Office");
    other_setup["setup"]["extensions"] = Value::Null;
    assert_eq!(
        other
            .json("POST", "/api/v1/setup", other_setup)
            .await
            .status,
        StatusCode::CREATED
    );
    let office_cookie = office.cookie.clone().expect("office session");
    let operator_cookie = operator.cookie.clone().expect("operator session");

    // Each organisation sees its own configuration.
    assert_eq!(
        office
            .get("/api/v1/extensions")
            .await
            .body
            .as_array()
            .expect("list")
            .len(),
        3
    );
    assert_eq!(other.get("/api/v1/extensions").await.body, json!([]));

    // The office's session, sent to the other organisation's hostname by a client that ignores
    // cookie scoping, is no session there, and signing out there does not end it.
    let mut carried = office.at("other.test");
    carried.cookie = Some(office_cookie.clone());
    assert_eq!(
        carried.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        carried.get("/api/v1/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    carried.cookie = Some(office_cookie.clone());
    assert_eq!(
        carried.delete("/api/v1/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );
    // The office's address and password do not sign in at the other organisation.
    assert_eq!(
        other
            .at("other.test")
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "admin@example.com", "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // At the operator address the office's token is neither an organisation's session nor an
    // operator's.
    let mut at_operator = office.at("pbx.test");
    at_operator.cookie = Some(office_cookie.clone());
    assert_eq!(
        at_operator.get("/api/v1/extensions").await.status,
        StatusCode::NOT_FOUND
    );
    at_operator.cookie =
        Some(office_cookie.replacen("siphon_pbx_session=", "siphon_pbx_operator=", 1));
    assert_eq!(
        at_operator.get("/api/v1/operator/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    // And the operator's token is no organisation's session, nor an operator's on a hostname.
    let mut operator_at_office = office.at("office.test");
    operator_at_office.cookie =
        Some(operator_cookie.replacen("siphon_pbx_operator=", "siphon_pbx_session=", 1));
    assert_eq!(
        operator_at_office.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    operator_at_office.cookie = Some(operator_cookie);
    assert_eq!(
        operator_at_office
            .get("/api/v1/operator/organisations")
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // The office's hostname in another case and with a port is the same site.
    let mut same = office.at("OFFICE.test:8080");
    same.cookie = Some(office_cookie);
    assert_eq!(same.get("/api/v1/extensions").await.status, StatusCode::OK);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_flow_is_built_published_and_simulated_over_the_api() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut app) = onboard(&test).await;

    let upload = app
        .builder("POST", "/api/v1/prompts?name=Main%20menu")
        .header(header::CONTENT_TYPE, "audio/wav")
        .body(Body::from(wav()))
        .unwrap();
    let prompt = app.send(upload).await;
    assert_eq!(prompt.status, StatusCode::CREATED, "{}", prompt.body);
    assert_eq!(prompt.body["duration_ms"], 1500);
    let prompt_id = prompt.body["id"].as_str().expect("id").to_owned();
    let audio = app.get(&format!("/api/v1/prompts/{prompt_id}/audio")).await;
    assert_eq!(audio.status, StatusCode::OK);
    let not_wav = app
        .builder("POST", "/api/v1/prompts?name=Other")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("hello"))
        .unwrap();
    assert_eq!(
        app.send(not_wav).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    let schedule = app
        .json(
            "POST",
            "/api/v1/schedules",
            json!({ "name": "Office hours", "time_zone": "Europe/Amsterdam",
                    "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }),
        )
        .await;
    assert_eq!(schedule.status, StatusCode::CREATED, "{}", schedule.body);
    let schedule_id = schedule.body["id"].as_str().expect("id").to_owned();
    let status = app
        .get(&format!("/api/v1/schedules/{schedule_id}/status"))
        .await;
    assert!(
        status.body["explanation"]
            .as_str()
            .expect("explanation")
            .contains("·")
    );

    let created = app
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let flow_id = created.body["id"].as_str().expect("id").to_owned();
    assert_eq!(
        created.body["validation"]["issues"][0]["code"],
        "no_numbers"
    );

    let flow = json!({
        "name": "Main line",
        "nodes": [
            { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550100"] } },
            { "id": "hours", "position": { "x": 200, "y": 0 }, "block": { "type": "time_schedule", "schedule": schedule_id } },
            { "id": "menu", "position": { "x": 400, "y": 0 }, "block": { "type": "ivr_menu", "prompt": prompt_id, "attempts": 2,
                "response_timeout_ms": 5000, "digit_timeout_ms": 3000, "options": [ { "port": "sales", "digits": "1" } ] } },
            { "id": "reception", "position": { "x": 600, "y": 0 }, "block": { "type": "ring_extension", "extension": "203", "timeout_secs": 20 } },
            { "id": "bye", "position": { "x": 800, "y": 0 }, "block": { "type": "hang_up" } }
        ],
        "edges": [
            { "from": "inbound", "port": "next", "to": "hours" },
            { "from": "hours", "port": "inside", "to": "menu" },
            { "from": "hours", "port": "outside", "to": "bye" },
            { "from": "hours", "port": "holiday", "to": "bye" },
            { "from": "menu", "port": "sales", "to": "reception" },
            { "from": "menu", "port": "no_input", "to": "bye" },
            { "from": "menu", "port": "invalid", "to": "bye" },
            { "from": "reception", "port": "no_answer", "to": "bye" },
            { "from": "reception", "port": "busy", "to": "bye" },
            { "from": "reception", "port": "unavailable", "to": "bye" }
        ]
    });
    let stale = app
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow_id}/draft"),
            json!({ "revision": 7, "flow": flow }),
        )
        .await;
    assert_eq!(stale.status, StatusCode::CONFLICT);
    let saved = app
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow_id}/draft"),
            json!({ "revision": 1, "flow": flow }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["revision"], 2);
    assert_eq!(saved.body["validation"]["issues"], json!([]));

    let published = app
        .json(
            "POST",
            &format!("/api/v1/flows/{flow_id}/publish"),
            json!({ "revision": 2 }),
        )
        .await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.body);
    assert_eq!(published.body["result"], "published");
    assert_eq!(published.body["version"], 1);

    // Wednesday 16 September 2026, 10:00 in Amsterdam: inside hours; the caller presses 1 during
    // the menu and reception answers after 4 s.
    let simulated = app
        .json(
            "POST",
            "/api/v1/simulate",
            json!({
                "flow": flow,
                "local_time": "2026-09-16T10:00:00",
                "caller_number": "+15550142",
                "keys": [ { "at_ms": 800, "key": "1" } ],
                "phones": { "203": { "state": "available", "answer_after_ms": 4000 } }
            }),
        )
        .await;
    assert_eq!(simulated.status, StatusCode::OK, "{}", simulated.body);
    assert_eq!(
        simulated.body["path"],
        json!(["inbound", "hours", "menu", "reception"])
    );
    assert_eq!(simulated.body["outcome"]["outcome"], "answered");
    assert_eq!(simulated.body["outcome"]["by"], "203");
    assert_eq!(simulated.body["dialled_number"], "+15550100");
    assert_eq!(simulated.body["start"], "2026-09-16T08:00:00Z");
    assert_eq!(simulated.body["duration_ms"], 4800);

    // Sunday: outside hours, straight to the hang-up.
    let sunday = app
        .json(
            "POST",
            "/api/v1/simulate",
            json!({ "flow": flow, "local_time": "2026-09-20T10:00", "caller_number": "+15550142" }),
        )
        .await;
    assert_eq!(sunday.status, StatusCode::OK, "{}", sunday.body);
    assert_eq!(sunday.body["path"], json!(["inbound", "hours", "bye"]));

    // The prompt is used by the live flow now.
    let refused = app.delete(&format!("/api/v1/prompts/{prompt_id}")).await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("Main line")
    );

    let versions = app.get(&format!("/api/v1/flows/{flow_id}/versions")).await;
    assert_eq!(versions.body[0]["version"], 1);
    assert_eq!(versions.body[0]["live"], true);
    let unknown = app.get("/api/v1/flows/not-a-flow").await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(
        app.get("/api/v1/nothing-here").await.status,
        StatusCode::NOT_FOUND
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn metrics_report_the_size_of_the_configuration_and_what_the_api_did() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut app) = onboard(&test).await;
    // One refused sign-in and one accepted, so both counters have something to say.
    app.json(
        "POST",
        "/api/v1/session",
        json!({ "email": "admin@example.com", "password": "nope" }),
    )
    .await;
    app.json(
        "POST",
        "/api/v1/session",
        json!({ "email": "admin@example.com", "password": PASSWORD }),
    )
    .await;

    let request = Request::builder()
        .method("GET")
        .uri("/metrics")
        .body(Body::empty())
        .unwrap();
    let response = siphon_pbx_api::metrics_router(app.state.clone())
        .oneshot(request)
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    let text = String::from_utf8(bytes.to_vec()).expect("utf-8");

    assert!(
        text.contains("siphon_pbx_build_info{release=\"test\"} 1"),
        "{text}"
    );
    assert!(text.contains("siphon_pbx_extensions 3"), "{text}");
    assert!(text.contains("siphon_pbx_flows 0"), "{text}");
    assert!(text.contains("siphon_pbx_database_up 1"), "{text}");
    assert!(text.contains("siphon_pbx_sign_ins_total 2"), "{text}");
    assert!(
        text.contains("siphon_pbx_sign_ins_refused_total 1"),
        "{text}"
    );
    assert!(text.contains("siphon_pbx_instances_running 0"), "{text}");
    // No control plane in this test: the live-call numbers are there, at zero.
    assert!(
        text.contains("siphon_pbx_live_calls_configured 0"),
        "{text}"
    );
    assert!(text.contains("siphon_pbx_control_connected 0"), "{text}");
    assert!(
        text.contains("siphon_pbx_calls_ended_total{outcome=\"flow_error\"} 0"),
        "{text}"
    );
    // Every metric carries its help and type, or Prometheus warns about it.
    let names: Vec<&str> = text
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .filter_map(|line| line.split([' ', '{']).next())
        .collect();
    for name in names {
        assert!(
            text.contains(&format!("# TYPE {name} ")),
            "{name} has no TYPE line"
        );
    }
    test.finish().await.expect("cleanup");
}

/// The id of the organisation a hostname serves.
async fn tenant_of(test: &TestDatabase, hostname: &str) -> siphon_pbx_core::TenantId {
    let id: String = test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT tenant_id::text FROM tenant_hostnames WHERE hostname = $1",
            &[&hostname],
        )
        .await
        .expect("the organisation")
        .get(0);
    siphon_pbx_core::TenantId::new(id)
}

#[tokio::test]
async fn a_finished_call_is_read_back_by_its_call_id() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut app) = onboard(&test).await;
    assert_eq!(
        app.get("/api/v1/system").await.body["live_calls"],
        json!({ "configured": false, "connected": false })
    );

    let created = app
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await;
    assert!(created.status.is_success(), "{}", created.body);
    let flow_id = created.body["id"].as_str().expect("flow id").to_owned();
    let at: jiff::Timestamp = "2026-09-16T15:28:00Z".parse().expect("timestamp");
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::calls::CallRecord {
            tenant: tenant_of(&test, "office.test").await,
            sip_call_id: "e2e-480-1@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            flow_id: siphon_pbx_core::FlowId::new(flow_id.clone()),
            flow_version: 1,
            started_at: at,
            ended_at: at,
            final_code: Some(480),
            outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                node: siphon_pbx_flow::ids::NodeId::from("bye"),
            },
            trace: Vec::new(),
        },
    )
    .await
    .expect("record");

    let found = app
        .get("/api/v1/calls?call_id=e2e-480-1%40example.invalid")
        .await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(found.body[0]["final_code"], 480);
    assert_eq!(found.body[0]["flow_id"], flow_id.as_str());
    assert_eq!(found.body[0]["outcome"]["outcome"], "hung_up");
    assert_eq!(
        app.get("/api/v1/calls?call_id=someone-else%40example.invalid")
            .await
            .body,
        json!([])
    );
    assert!(
        app.get("/api/v1/calls?call_id=%20")
            .await
            .status
            .is_client_error()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_lists_and_reads_only_the_captured_calls_it_claimed() {
    use siphon_pbx_core::capture;

    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (_, link) = create_organisation(
        &mut operator,
        "Other Office",
        "other.test",
        "other@example.com",
    )
    .await;
    let mut other_office = operator.at("other.test");
    let mut other_setup = organisation_setup(&invite_token(&link));
    other_setup["setup"]["extensions"] = Value::Null;
    assert_eq!(
        other_office
            .json("POST", "/api/v1/setup", other_setup)
            .await
            .status,
        StatusCode::CREATED
    );

    // One call, captured and claimed by the first organisation.
    let database = &test.database;
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");
    capture::store(
        database,
        &[capture::Packet {
            captured_at: now,
            call_id: "office-call@192.0.2.10".to_owned(),
            protocol: 1,
            transport: 17,
            source_address: "192.0.2.10".to_owned(),
            source_port: 5060,
            destination_address: "192.0.2.20".to_owned(),
            destination_port: 5060,
            capture_id: 2001,
            node: Some("siphon-sip".to_owned()),
            summary: Some("INVITE sip:+15550100@pbx.example".to_owned()),
            payload: b"INVITE sip:+15550100@pbx.example SIP/2.0\r\n\r\n".to_vec(),
        }],
    )
    .await
    .expect("store");
    assert!(
        capture::claim(
            database,
            &tenant_of(&test, "office.test").await,
            "office-call@192.0.2.10",
            now,
        )
        .await
        .expect("claim")
    );

    let listed = |body: &Value| -> Vec<String> {
        body.as_array()
            .expect("a list")
            .iter()
            .map(|call| call["call_id"].as_str().expect("an id").to_owned())
            .collect()
    };
    assert_eq!(
        listed(&office.get("/api/v1/captures").await.body),
        vec!["office-call@192.0.2.10".to_owned()]
    );
    assert!(listed(&other_office.get("/api/v1/captures").await.body).is_empty());
    assert_eq!(
        office
            .get("/api/v1/captures/call?id=office-call%40192.0.2.10")
            .await
            .status,
        StatusCode::OK
    );
    for path in [
        "/api/v1/captures/call?id=office-call%40192.0.2.10",
        "/api/v1/captures/call.pcap?id=office-call%40192.0.2.10",
    ] {
        assert_eq!(
            other_office.get(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    test.finish().await.expect("cleanup");
}
