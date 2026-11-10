//! The API as browsers use it on several hostnames: the first operator with the one-time code,
//! organisations onboarded on their own hostnames through invites, sessions that work only where
//! they belong, the changing-request header, configuration, and a flow from draft to a simulated
//! call.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use serde_json::{Value, json};
use siphon_pbx_api::{
    AppState, MAX_PROMPT_UPLOAD_BYTES, Metrics, REQUESTED_WITH, REQUESTED_WITH_VALUE, SetupGate,
    router,
};
use siphon_pbx_core::base64url;
use siphon_pbx_core::cose::Algorithm;
use siphon_pbx_core::hostnames::PublicAddress;
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::smtp_sink::{self, SinkBehaviour, SmtpSink};
use siphon_pbx_core::testing::{SoftwareAuthenticator, TestDatabase};
use siphon_pbx_core::totp;
use tower::ServiceExt;

const CODE: &str = "0123456789abcdef";
const PASSWORD: &str = "correct horse battery staple";
/// The operator address of the servers in these tests.
const OPERATOR_URL: &str = "http://pbx.test";
/// How many simulations the servers in these tests run at once.
const SIMULATIONS: u32 = 2;
/// How many MCP requests a token may send a minute to the servers in these tests: more than any
/// test sends with one token, except the one that goes past it.
const TOKEN_REQUESTS: u32 = 50;
/// The address a request connects from unless a test names another: a proxy on the same machine, as
/// the TLS layer's is.
const PEER: SocketAddr =
    SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 40000);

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
    /// Every header of the response.
    headers: header::HeaderMap,
    body: Value,
}

impl App {
    /// A browser at the operator address of a new server.
    fn new(test: &TestDatabase) -> Self {
        Self::serving(test, OPERATOR_URL, "pbx.test")
    }

    /// A browser at `host` of a new server whose public URL is `public_url`, with a master key.
    fn serving(test: &TestDatabase, public_url: &str, host: &str) -> Self {
        Self::serving_with(test, public_url, host, Some(master_key()))
    }

    /// A browser at `host` of a new server whose public URL is `public_url`, with `master_key` or
    /// without one.
    fn serving_with(
        test: &TestDatabase,
        public_url: &str,
        host: &str,
        master_key: Option<Arc<MasterKey>>,
    ) -> Self {
        let state = AppState {
            database: test.database.clone(),
            setup: Arc::new(SetupGate::open(CODE.to_owned())),
            public_address: PublicAddress::parse(public_url).expect("public URL"),
            secure_cookies: false,
            release: "test",
            metrics: Arc::new(Metrics::default()),
            live_calls: Arc::new(siphon_pbx_core::live_calls::LiveCalls::default()),
            simulations: Arc::new(tokio::sync::Semaphore::new(
                usize::try_from(SIMULATIONS).unwrap(),
            )),
            token_limits: Arc::new(siphon_pbx_api::TokenLimits::new(
                TOKEN_REQUESTS,
                std::time::Duration::from_secs(60),
            )),
            sign_in_throttle: Arc::default(),
            // The binary's default: loopback and the private ranges. Every request below connects from
            // `PEER` unless it names another, so it is trusted to name the client in X-Forwarded-For.
            trusted_proxies: siphon_pbx_core::config::Config::default()
                .trusted_proxy_networks()
                .into(),
            access_rules: Arc::default(),
            geo: Arc::default(),
            // No proxy directory: the address rules can be read and not changed. The tests that change them
            // build a server with a stand-in for Caddy, `with_a_proxy`.
            proxy: None,
            master_key,
            invite_email_deadline: siphon_pbx_core::invite_email::SEND_DEADLINE,
            registration_token: None,
            sip_notifier: None,
            trunk_hosts: Arc::default(),
            provisioning_refresh: Arc::default(),
            credential_cache: Arc::default(),
            voice_sessions: Arc::default(),
            // No cluster address, so no forwarding: a session this server does not hold is a 404, as on a
            // single node. The tests that need a second node build it with `as_a_node`.
            voice_forwarding: None,
            dialog_presence: Arc::default(),
            // No voice runtime, so this server runs no bots of its own — the ordinary state of a stack
            // without the voice overlay. The tests that need one build it with `running_voice_bots`.
            voice_runtime: None,
            // No private networks named: a bot is reached over wss:// or loopback, today's rule.
            voice_bot_private_networks: Arc::default(),
            // The System view reads siphon-sip, siphon-rtp and Prometheus over the network, so a test
            // server configures none of them: every panel then reports "not configured", which is one of
            // the three states those endpoints have to answer in and the one this suite can assert on
            // without a stack. The log ring needs nothing configured, being this process's own memory.
            sip_admin: None,
            media_engine: None,
            prometheus: None,
            log_ring: Arc::default(),
            // No S-CSCF: an IMS subscription is refused unless a test trusts one.
            isc_sources: Arc::from(Vec::new()),
            // No control plane, so no call can be placed: the tests that place one build it with
            // `placing_calls`.
            originate: None,
            // Not a Teams SBC: the gateway route serves the trunks alone unless a test makes it one.
            teams: Arc::default(),
            // The default node, as a single-node deployment runs. It has decided nothing about its trunks
            // until a test beats for it (`beat_for_trunks`), exactly as the binary has not before its
            // first beat.
            node: siphon_pbx_core::instances::NodeId::default(),
            trunk_ownership: Arc::default(),
        };
        Self {
            router: router(state.clone()),
            state,
            host: host.to_owned(),
            cookie: None,
        }
    }

    /// The same browser, at a server that is a Teams SBC for `fqdn` with Microsoft's own proxies.
    fn as_a_teams_sbc(&self, fqdn: &str) -> Self {
        self.as_a_teams_sbc_verifying(fqdn, None)
    }

    /// The same browser, at a Teams SBC for `fqdn` that verifies Microsoft's certificates against the
    /// authorities in `server_ca`, when it names one.
    fn as_a_teams_sbc_verifying(&self, fqdn: &str, server_ca: Option<&str>) -> Self {
        let state = AppState {
            teams: Arc::new(siphon_pbx_core::config::TeamsConfig {
                sbc_fqdn: Some(fqdn.to_owned()),
                certificate_dir: Some(std::path::PathBuf::from("/etc/siphon/teams")),
                server_ca: server_ca.map(std::path::PathBuf::from),
                ..siphon_pbx_core::config::TeamsConfig::default()
            }),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at a server whose siphon-sip admin API is at `base_url`.
    fn reading_siphon_sip_at(&self, base_url: &str) -> Self {
        let state = AppState {
            sip_admin: Some(Arc::new(
                siphon_pbx_core::system::sip_admin::SipAdmin::new(base_url, "s3cret")
                    .expect("an admin client"),
            )),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at a server that runs voice bots of its own, reached at `endpoint` with `token`.
    fn running_voice_bots(&self, endpoint: &str, token: &str) -> Self {
        let state = AppState {
            voice_runtime: Some(Arc::new(
                siphon_pbx_core::voice_bots::VoiceRuntime::new(endpoint, token)
                    .expect("a voice runtime"),
            )),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at a server whose operator lets a voice bot be reached over plain ws:// on `networks`.
    fn allowing_voice_bots_on(&self, networks: &[&str]) -> Self {
        let state = AppState {
            voice_bot_private_networks: Arc::new(
                siphon_pbx_core::voice_bots::PrivateNetworks::parse(networks)
                    .expect("private networks"),
            ),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// The same browser, at a server that trusts an S-CSCF at `source` on ISC.
    fn trusting_an_s_cscf_at(&self, source: &str) -> Self {
        let state = AppState {
            isc_sources: Arc::from(vec![
                siphon_pbx_core::trunks::SourceNetwork::parse(source).expect("network"),
            ]),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at a server on the same database running as `node`, which has decided nothing
    /// about its trunks yet.
    fn as_node(&self, node: &str) -> Self {
        let state = AppState {
            node: siphon_pbx_core::instances::NodeId::parse(node).expect("node id"),
            trunk_ownership: Arc::default(),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// One ownership beat of this server's node, as the binary runs on its heartbeat: it takes its share of
    /// the registering trunks, and from then on `/internal/registrants` answers.
    async fn beat_for_trunks(&self) -> siphon_pbx_core::trunk_ownership::Owned {
        siphon_pbx_core::trunk_ownership::beat_once(
            &self.state.database,
            &self.state.node,
            siphon_pbx_core::trunk_ownership::LEASE,
            &self.state.trunk_ownership,
        )
        .await
        .expect("an ownership beat")
    }

    /// This browser, with its cookie, at another server on the same database that places addresses with the
    /// geo databases in `directory` (none: geo unavailable) and reads the geo rules on every request, so
    /// nothing a copy holds stands in for a decision a test is about.
    fn placing_addresses_with(&self, directory: Option<std::path::PathBuf>) -> Self {
        let databases = Arc::new(siphon_pbx_core::geo::GeoDatabases::new(directory));
        let state = AppState {
            geo: Arc::new(siphon_pbx_core::geo::Geo::with_lifetime(
                databases,
                std::time::Duration::ZERO,
            )),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, with its cookie, at a server that loads the deployment's address rules into `caddy`.
    fn with_a_proxy(&self, caddy: &StandInCaddy) -> Self {
        let state = AppState {
            proxy: Some(Arc::new(siphon_pbx_core::proxy_rules::Proxy {
                directory: caddy.directory.clone(),
                console: self.state.public_address.host().clone(),
                storage: siphon_pbx_core::caddy::CertificateStorage::FileSystem,
                issuer: siphon_pbx_core::caddy::CertificateIssuer::Acme,
                master_key: self.state.master_key.clone(),
            })),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at a server whose registration-ingest routes are enabled by `token`.
    fn with_registration_token(&self, token: &str) -> Self {
        let state = AppState {
            registration_token: Some(Arc::from(token)),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, with its cookie, at another server on the same database that gives emailing an
    /// invite at most `deadline`.
    fn emailing_invites_within(&self, deadline: std::time::Duration) -> Self {
        let state = AppState {
            invite_email_deadline: deadline,
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, with its cookie, at another server on the same database configured without a
    /// master key.
    fn without_master_key(&self) -> Self {
        let state = AppState {
            master_key: None,
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at another server on the same database that keeps no copy of any organisation's access
    /// rules, so every request is decided by the rules as stored. What this server's copy holds cannot then
    /// stand in for a decision a test is about.
    fn deciding_access_from_the_database(&self) -> Self {
        let state = AppState {
            access_rules: Arc::new(siphon_pbx_core::access_rules::AccessRules::with_lifetime(
                std::time::Duration::ZERO,
            )),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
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
            .oneshot(connected(request))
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
        let headers = response.headers().clone();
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
            headers,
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

    /// A GET of a voice session, shaped as the thing reading it sends: a bearer credential, no cookie and
    /// no `X-Requested-With`, because a bot and the deployment's own voice runtime are services rather
    /// than our page. `origin` adds the header a browser would send, which these routes refuse.
    async fn as_a_bot(&mut self, path: &str, credential: Option<&str>, origin: bool) -> Reply {
        let mut builder = Request::builder()
            .method("GET")
            .uri(path)
            .header(header::HOST, &self.host);
        if let Some(credential) = credential {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {credential}"));
        }
        if origin {
            builder = builder.header(header::ORIGIN, format!("http://{}", self.host));
        }
        self.send(builder.body(Body::empty()).unwrap()).await
    }

    /// A POST of a transcript, shaped as a transcriber sends it: a bearer credential, a JSON body, no
    /// cookie and no `X-Requested-With`, because the thing posting is a service the organisation runs
    /// rather than our own page.
    async fn as_a_transcriber(
        &mut self,
        path: &str,
        credential: Option<&str>,
        body: Value,
    ) -> Reply {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::HOST, &self.host)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(credential) = credential {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {credential}"));
        }
        self.send(builder.body(Body::from(body.to_string())).unwrap())
            .await
    }

    /// A POST with no body.
    async fn post(&mut self, path: &str) -> Reply {
        let request = self.builder("POST", path).body(Body::empty()).unwrap();
        self.send(request).await
    }

    /// A push to an internal ingest route, with an optional Bearer token and an optional browser
    /// Origin, as siphon-sip's REGISTER script would send (minus the token or Origin under test).
    async fn push(&mut self, path: &str, token: Option<&str>, origin: bool, body: Value) -> Reply {
        let mut builder = self
            .builder("POST", path)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if origin {
            builder = builder.header(header::ORIGIN, "https://attacker.test");
        }
        let request = builder.body(Body::from(body.to_string())).unwrap();
        self.send(request).await
    }

    /// A read of an internal provisioning route, with an optional Bearer token and an optional browser
    /// Origin, as siphon-sip's own source would send it (minus the token or Origin under test).
    async fn fetch(&mut self, path: &str, token: Option<&str>, origin: bool) -> Reply {
        let mut builder = self.builder("GET", path);
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if origin {
            builder = builder.header(header::ORIGIN, "https://attacker.test");
        }
        let request = builder.body(Body::empty()).unwrap();
        self.send(request).await
    }

    /// A request shaped as a program sends it with an operator token: the token as a bearer credential, no
    /// cookie and no `X-Requested-With`, a JSON body for anything but a GET or a DELETE. The browser's cookie
    /// is left alone, so the same `App` can still act as the console afterwards.
    async fn as_a_program(
        &mut self,
        method: &str,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> Reply {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, &self.host)
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let request = match body {
            Some(body) => builder
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        let cookie = self.cookie.clone();
        let reply = self.send(request).await;
        self.cookie = cookie;
        reply
    }
}

/// `request` with the connecting address the binary's server attaches to every request, unless a test chose
/// one. Every request a test sends the router directly goes through this, as the server's would.
fn connected(mut request: Request<Body>) -> Request<Body> {
    if request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_none()
    {
        request.extensions_mut().insert(ConnectInfo(PEER));
    }
    request
}

/// The master key of the servers in these tests.
fn master_key() -> Arc<MasterKey> {
    Arc::new(MasterKey::new([0x5a; 32]))
}

#[tokio::test]
async fn an_organisation_issues_lists_and_revokes_its_api_tokens() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    let issued = office
        .json(
            "POST",
            "/api/v1/tokens",
            json!({ "name": "Flow builder", "scopes": ["flows:read"] }),
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    assert_eq!(issued.cache_control.as_deref(), Some("no-store"));
    let token = issued.body["token"].as_str().expect("token").to_owned();
    assert!(token.starts_with("spbx_"), "{token}");
    assert_eq!(issued.body["name"], "Flow builder");
    assert_eq!(issued.body["scopes"], json!(["flows:read"]));
    assert_eq!(issued.body["created_by"], "Alex Morgan");
    let id = issued.body["id"].as_str().expect("id").to_owned();

    // A scope that nothing honours yet is refused rather than stored.
    let writer = office
        .json(
            "POST",
            "/api/v1/tokens",
            json!({ "name": "Writer", "scopes": ["flows:write"] }),
        )
        .await;
    assert!(writer.status.is_client_error(), "{}", writer.body);

    // The list names a token by its last characters and never carries it.
    let listed = office.get("/api/v1/tokens").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body.as_array().expect("tokens").len(), 1);
    assert_eq!(listed.body[0]["hint"], token[token.len() - 4..]);
    assert!(listed.body[0].get("token").is_none());
    assert!(!listed.body.to_string().contains(&token["spbx_".len()..]));

    // Another organisation neither sees it nor revokes it, and the operator address has no tokens.
    assert_eq!(other.get("/api/v1/tokens").await.body, json!([]));
    assert_eq!(
        other.delete(&format!("/api/v1/tokens/{id}")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator.get("/api/v1/tokens").await.status,
        StatusCode::NOT_FOUND
    );

    assert_eq!(
        office.delete(&format!("/api/v1/tokens/{id}")).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(office.get("/api/v1/tokens").await.body, json!([]));
    test.finish().await.expect("cleanup");
}

/// A POST to `/mcp` at `app`'s host carrying `headers` and a raw `body`, as an MCP client sends it.
fn mcp_request(app: &App, headers: &[(&str, &str)], body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header(header::HOST, &app.host)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(body.to_owned())).unwrap()
}

/// A `flows:read` token issued by `app`'s signed-in administrator: the token and its id.
async fn mcp_token(app: &mut App, name: &str) -> (String, String) {
    let issued = app
        .json(
            "POST",
            "/api/v1/tokens",
            json!({ "name": name, "scopes": ["flows:read"] }),
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    (
        issued.body["token"].as_str().expect("token").to_owned(),
        issued.body["id"].as_str().expect("id").to_owned(),
    )
}

/// The request `_meta` of protocol revision 2026-07-28, as the specification's examples carry it.
fn modern_meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "ExampleClient", "version": "1.0.0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    })
}

/// A 2026-07-28 `server/discover` request, from the specification's example.
fn discover_body() -> String {
    json!({
        "jsonrpc": "2.0",
        "id": "discover-1",
        "method": "server/discover",
        "params": { "_meta": modern_meta() }
    })
    .to_string()
}

#[tokio::test]
async fn the_mcp_endpoint_takes_an_organisations_bearer_token_on_its_hostnames_and_nothing_else() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let (token, token_id) = mcp_token(&mut office, "Assistant").await;
    let (theirs, _) = mcp_token(&mut other, "Theirs").await;
    let bearer = format!("Bearer {token}");
    let discover = discover_body();
    let with = |authorization: &str| -> Vec<(String, String)> {
        vec![
            ("authorization".to_owned(), authorization.to_owned()),
            ("mcp-protocol-version".to_owned(), "2026-07-28".to_owned()),
            ("mcp-method".to_owned(), "server/discover".to_owned()),
        ]
    };
    let borrowed = |headers: &[(String, String)]| -> Vec<(String, String)> { headers.to_vec() };
    let send = |app: &App, headers: Vec<(String, String)>, body: &str| {
        let pairs: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        mcp_request(app, &pairs, body)
    };

    let request = send(&office, with(&bearer), &discover);
    let discovered = office.send(request).await;
    assert_eq!(discovered.status, StatusCode::OK, "{}", discovered.body);
    assert!(
        discovered.headers[header::CONTENT_TYPE]
            .to_str()
            .expect("ascii")
            .starts_with("application/json")
    );
    assert!(discovered.headers.get("mcp-session-id").is_none());
    let result = &discovered.body["result"];
    assert_eq!(discovered.body["id"], "discover-1");
    assert_eq!(result["resultType"], "complete");
    assert!(
        result["supportedVersions"]
            .as_array()
            .expect("versions")
            .contains(&json!("2026-07-28"))
    );
    assert_eq!(result["capabilities"]["resources"], json!({}));
    assert!(
        result["capabilities"]["tools"] == json!({}),
        "tools are offered"
    );
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "SIPhon PBX"
    );
    assert!(result["ttlMs"].as_u64().is_some());
    assert_eq!(result["cacheScope"], "public");

    // No token, a token that is not one, another organisation's, or a session cookie: 401, before
    // anything in the body is looked at.
    let session_cookie = office.cookie.clone().expect("signed in");
    let lookalike = format!("Bearer spbx_{}", "0".repeat(64));
    let their_bearer = format!("Bearer {theirs}");
    let mut cookie_only = borrowed(&with(""));
    cookie_only.retain(|(name, _)| name != "authorization");
    cookie_only.push(("cookie".to_owned(), session_cookie));
    let mut unauthenticated = with("");
    unauthenticated.retain(|(name, _)| name != "authorization");
    for headers in [
        unauthenticated,
        with(&lookalike),
        with(&their_bearer),
        with(&token),
        cookie_only,
    ] {
        let request = send(&office, headers, "not even JSON");
        let refused = office.send(request).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.body);
        assert!(
            refused.headers[header::WWW_AUTHENTICATE]
                .to_str()
                .expect("ascii")
                .starts_with("Bearer")
        );
    }

    // A browser page cannot reach it: any Origin is refused.
    let mut from_a_page = with(&bearer);
    from_a_page.push(("origin".to_owned(), "https://office.test".to_owned()));
    let request = send(&office, from_a_page, &discover);
    assert_eq!(office.send(request).await.status, StatusCode::FORBIDDEN);

    // Not on the operator address or a host that is no site.
    let request = send(&operator, with(&bearer), &discover);
    assert_eq!(operator.send(request).await.status, StatusCode::NOT_FOUND);
    let mut nowhere = office.at("nowhere.test");
    let request = send(&nowhere, with(&bearer), &discover);
    assert_eq!(nowhere.send(request).await.status, StatusCode::NOT_FOUND);

    // No stream to open and no session to end.
    for method in ["GET", "DELETE"] {
        let request = Request::builder()
            .method(method)
            .uri("/mcp")
            .header(header::HOST, "office.test")
            .header(header::AUTHORIZATION, &bearer)
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            office.send(request).await.status,
            StatusCode::METHOD_NOT_ALLOWED,
            "{method}"
        );
    }

    // A revoked token stops working at once.
    assert_eq!(
        office
            .delete(&format!("/api/v1/tokens/{token_id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let request = send(&office, with(&bearer), &discover);
    assert_eq!(office.send(request).await.status, StatusCode::UNAUTHORIZED);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_2026_07_28_request_is_served_on_its_own_and_its_headers_must_match_its_body() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let (token, _) = mcp_token(&mut office, "Assistant").await;
    let bearer = format!("Bearer {token}");
    let post = |office: &App, headers: &[(&str, &str)], body: &Value| {
        let mut all = vec![("authorization", bearer.as_str())];
        all.extend_from_slice(headers);
        mcp_request(office, &all, &body.to_string())
    };
    let modern = |method: &str, id: i64, params: Value| -> Value {
        let mut params = params;
        params["_meta"] = modern_meta();
        json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })
    };

    // The resources: the flow document's JSON Schema and the block catalogue, the same for everyone.
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/list"),
        ],
        &modern("resources/list", 1, json!({})),
    );
    let listed = office.send(request).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let result = &listed.body["result"];
    assert_eq!(result["resultType"], "complete");
    let uris: Vec<&str> = result["resources"]
        .as_array()
        .expect("resources")
        .iter()
        .map(|resource| resource["uri"].as_str().expect("uri"))
        .collect();
    assert_eq!(
        uris,
        vec!["siphon-pbx://block-catalogue", "siphon-pbx://flow-schema"]
    );
    assert!(result["ttlMs"].as_u64().is_some());
    assert_eq!(result["cacheScope"], "public");
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "SIPhon PBX"
    );

    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/read"),
            ("mcp-name", "siphon-pbx://flow-schema"),
        ],
        &modern(
            "resources/read",
            2,
            json!({ "uri": "siphon-pbx://flow-schema" }),
        ),
    );
    let read = office.send(request).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let contents = &read.body["result"]["contents"][0];
    assert_eq!(contents["uri"], "siphon-pbx://flow-schema");
    assert_eq!(contents["mimeType"], "application/schema+json");
    let schema: Value = serde_json::from_str(contents["text"].as_str().expect("text")).unwrap();
    assert_eq!(
        schema,
        serde_json::from_str::<Value>(siphon_pbx_flow::schema::FLOW_SCHEMA).unwrap()
    );

    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/read"),
            ("mcp-name", "siphon-pbx://block-catalogue"),
        ],
        &modern(
            "resources/read",
            3,
            json!({ "uri": "siphon-pbx://block-catalogue" }),
        ),
    );
    let catalogue = office.send(request).await;
    assert_eq!(catalogue.status, StatusCode::OK, "{}", catalogue.body);
    let blocks: Value = serde_json::from_str(
        catalogue.body["result"]["contents"][0]["text"]
            .as_str()
            .expect("text"),
    )
    .unwrap();
    assert_eq!(
        blocks,
        serde_json::to_value(siphon_pbx_flow::catalogue::CATALOGUE).unwrap()
    );

    // Mcp-Name may come Base64-encoded (RFC 4648 section 10: "foobar" is "Zm9vYmFy"); it is decoded
    // before it is compared, so this request passes the headers and finds no such resource.
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/read"),
            ("mcp-name", "=?base64?Zm9vYmFy?="),
        ],
        &modern("resources/read", 4, json!({ "uri": "foobar" })),
    );
    let missing = office.send(request).await;
    assert_eq!(missing.status, StatusCode::OK, "{}", missing.body);
    assert_eq!(missing.body["id"], 4);
    assert_eq!(missing.body["error"]["code"], -32602);
    assert_eq!(missing.body["error"]["data"]["uri"], "foobar");

    // Headers that are missing or say something else than the body: 400, HeaderMismatch.
    for (headers, why) in [
        (
            vec![("mcp-method", "resources/list")],
            "no MCP-Protocol-Version",
        ),
        (
            vec![("mcp-protocol-version", "2026-07-28")],
            "no Mcp-Method",
        ),
        (
            vec![
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/list"),
            ],
            "another method",
        ),
        (
            vec![
                ("mcp-protocol-version", "2025-11-25"),
                ("mcp-method", "resources/list"),
            ],
            "another version",
        ),
    ] {
        let request = post(&office, &headers, &modern("resources/list", 5, json!({})));
        let mismatched = office.send(request).await;
        assert_eq!(mismatched.status, StatusCode::BAD_REQUEST, "{why}");
        assert_eq!(mismatched.body["id"], 5, "{why}");
        assert_eq!(mismatched.body["error"]["code"], -32020, "{why}");
    }
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/read"),
            ("mcp-name", "siphon-pbx://block-catalogue"),
        ],
        &modern(
            "resources/read",
            6,
            json!({ "uri": "siphon-pbx://flow-schema" }),
        ),
    );
    assert_eq!(office.send(request).await.body["error"]["code"], -32020);

    // A version this server does not speak.
    let mut old = modern("resources/list", 7, json!({}));
    old["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("1900-01-01");
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "1900-01-01"),
            ("mcp-method", "resources/list"),
        ],
        &old,
    );
    let unsupported = office.send(request).await;
    assert_eq!(unsupported.status, StatusCode::BAD_REQUEST);
    assert_eq!(unsupported.body["error"]["code"], -32022);
    assert_eq!(unsupported.body["error"]["data"]["requested"], "1900-01-01");
    assert!(
        unsupported.body["error"]["data"]["supported"]
            .as_array()
            .expect("supported")
            .contains(&json!("2026-07-28"))
    );

    // A request without its client capabilities is malformed.
    let mut incomplete = modern("resources/list", 8, json!({}));
    incomplete["params"]["_meta"]
        .as_object_mut()
        .unwrap()
        .remove("io.modelcontextprotocol/clientCapabilities");
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/list"),
        ],
        &incomplete,
    );
    let malformed = office.send(request).await;
    assert_eq!(malformed.status, StatusCode::BAD_REQUEST);
    assert_eq!(malformed.body["error"]["code"], -32602);

    // A method this server does not have.
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "prompts/list"),
        ],
        &modern("prompts/list", 9, json!({})),
    );
    let unknown = office.send(request).await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.body["error"]["code"], -32601);

    // A notification is taken with nothing to say back.
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "notifications/cancelled"),
        ],
        &json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "_meta": modern_meta() } }),
    );
    let noted = office.send(request).await;
    assert_eq!(noted.status, StatusCode::ACCEPTED);
    assert_eq!(noted.body, Value::Null);

    // One message per POST, and it must be JSON.
    let request = post(
        &office,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "resources/list"),
        ],
        &json!([modern("resources/list", 10, json!({}))]),
    );
    let batch = office.send(request).await;
    assert_eq!(batch.status, StatusCode::BAD_REQUEST);
    assert_eq!(batch.body["error"]["code"], -32600);
    let request = mcp_request(
        &office,
        &[("authorization", bearer.as_str())],
        "{\"jsonrpc\": \"2.0\", \"id\": ",
    );
    let garbled = office.send(request).await;
    assert_eq!(garbled.status, StatusCode::BAD_REQUEST);
    assert_eq!(garbled.body["error"]["code"], -32700);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_initialize_based_client_is_served_without_a_session() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let (token, _) = mcp_token(&mut office, "Assistant").await;
    let bearer = format!("Bearer {token}");
    let post = |office: &App, version: Option<&str>, body: &Value| {
        let mut headers = vec![("authorization", bearer.as_str())];
        if let Some(version) = version {
            headers.push(("mcp-protocol-version", version));
        }
        mcp_request(office, &headers, &body.to_string())
    };
    let initialize = |version: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": version,
                "capabilities": {},
                "clientInfo": { "name": "ExampleClient", "title": "Example Client Display Name", "version": "1.0.0" }
            }
        })
    };

    // The versions it speaks come back as asked; any other gets the newest of them.
    for (asked, answered) in [
        ("2025-06-18", "2025-06-18"),
        ("2025-11-25", "2025-11-25"),
        ("2024-11-05", "2025-11-25"),
    ] {
        let request = post(&office, None, &initialize(asked));
        let initialized = office.send(request).await;
        assert_eq!(initialized.status, StatusCode::OK, "{}", initialized.body);
        assert!(
            initialized.headers.get("mcp-session-id").is_none(),
            "no session"
        );
        let result = &initialized.body["result"];
        assert_eq!(result["protocolVersion"], answered, "{asked}");
        assert_eq!(result["capabilities"]["resources"], json!({}));
        assert_eq!(result["capabilities"]["tools"], json!({}));
        assert_eq!(result["serverInfo"]["name"], "SIPhon PBX");
        assert!(
            result.get("resultType").is_none(),
            "shaped for its revision"
        );
    }

    let request = post(
        &office,
        Some("2025-06-18"),
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    );
    let noted = office.send(request).await;
    assert_eq!(noted.status, StatusCode::ACCEPTED);
    assert_eq!(noted.body, Value::Null);

    let request = post(
        &office,
        Some("2025-06-18"),
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }),
    );
    let pong = office.send(request).await;
    assert_eq!(pong.status, StatusCode::OK, "{}", pong.body);
    assert_eq!(pong.body["result"], json!({}));

    let request = post(
        &office,
        Some("2025-11-25"),
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "resources/list" }),
    );
    let listed = office.send(request).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(
        listed.body["result"]["resources"]
            .as_array()
            .expect("resources")
            .len(),
        2
    );

    let request = post(
        &office,
        Some("2025-06-18"),
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/read", "params": { "uri": "siphon-pbx://flow-schema" } }),
    );
    let read = office.send(request).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(
        read.body["result"]["contents"][0]["uri"],
        "siphon-pbx://flow-schema"
    );

    // After initialize, every request says its version, and it must be one this server speaks.
    for version in [None, Some("1900-01-01")] {
        let request = post(
            &office,
            version,
            &json!({ "jsonrpc": "2.0", "id": 5, "method": "resources/list" }),
        );
        assert_eq!(
            office.send(request).await.status,
            StatusCode::BAD_REQUEST,
            "{version:?}"
        );
    }

    let request = post(
        &office,
        Some("2025-06-18"),
        &json!({ "jsonrpc": "2.0", "id": 6, "method": "prompts/list" }),
    );
    let unknown = office.send(request).await;
    assert_eq!(unknown.body["id"], 6);
    assert_eq!(unknown.body["error"]["code"], -32601);
    test.finish().await.expect("cleanup");
}

fn operator_setup(code: &str) -> Value {
    json!({
        "code": code,
        "operator": { "name": "Robin Hale", "email": "operator@example.com", "password": PASSWORD }
    })
}

#[tokio::test]
async fn a_token_reads_its_organisations_flows_through_the_mcp_tools() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let flow_id = publish_closed_line(&mut office).await;
    let theirs = other
        .json("POST", "/api/v1/flows", json!({ "name": "Their line" }))
        .await;
    assert_eq!(theirs.status, StatusCode::CREATED, "{}", theirs.body);
    let their_flow = theirs.body["id"].as_str().expect("id").to_owned();
    let (token, _) = mcp_token(&mut office, "Assistant").await;
    let bearer = format!("Bearer {token}");
    let call = |office: &App, id: i64, name: &str, arguments: Value| {
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments, "_meta": modern_meta() }
        });
        mcp_request(
            office,
            &[
                ("authorization", bearer.as_str()),
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/call"),
                ("mcp-name", name),
            ],
            &body.to_string(),
        )
    };

    // The tools a flows:read token may use, in a fixed order, each with its input schema.
    let request = mcp_request(
        &office,
        &[
            ("authorization", bearer.as_str()),
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "tools/list"),
        ],
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": { "_meta": modern_meta() } })
            .to_string(),
    );
    let listed = office.send(request).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let result = &listed.body["result"];
    assert_eq!(result["resultType"], "complete");
    let tools = result["tools"].as_array().expect("tools");
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().expect("name"))
        .collect();
    assert_eq!(
        names,
        vec![
            "list_flows",
            "get_flow",
            "get_flow_version",
            "get_flow_schema",
            "list_directory",
            "validate_flow",
            "simulate_flow"
        ]
    );
    for tool in tools {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        assert!(
            tool["description"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{tool}"
        );
    }
    assert_eq!(
        result["cacheScope"], "private",
        "the list depends on the token's scopes"
    );
    assert!(result["ttlMs"].as_u64().is_some());

    // The organisation's flows, as structured content and as the same JSON in text.
    let request = call(&office, 2, "list_flows", json!({}));
    let flows = office.send(request).await;
    assert_eq!(flows.status, StatusCode::OK, "{}", flows.body);
    let result = &flows.body["result"];
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], false);
    assert!(
        result.get("ttlMs").is_none(),
        "a call's result is not cached"
    );
    let listed_flows = result["structuredContent"]["flows"]
        .as_array()
        .expect("flows");
    assert_eq!(listed_flows.len(), 1, "only this organisation's flows");
    assert_eq!(listed_flows[0]["id"], flow_id.as_str());
    assert_eq!(listed_flows[0]["name"], "Main line");
    assert_eq!(listed_flows[0]["live_version"], 1);
    assert_eq!(result["content"][0]["type"], "text");
    let text: Value =
        serde_json::from_str(result["content"][0]["text"].as_str().expect("text")).unwrap();
    assert_eq!(text, result["structuredContent"]);

    let request = call(&office, 3, "get_flow", json!({ "flow_id": flow_id }));
    let flow = office.send(request).await;
    assert_eq!(flow.body["result"]["isError"], false, "{}", flow.body);
    let content = &flow.body["result"]["structuredContent"];
    assert_eq!(content["name"], "Main line");
    assert_eq!(content["draft"]["nodes"][0]["id"], "inbound");
    assert!(content["validation"]["issues"].is_array());

    let request = call(
        &office,
        4,
        "get_flow_version",
        json!({ "flow_id": flow_id, "version": 1 }),
    );
    let version = office.send(request).await;
    assert_eq!(version.body["result"]["isError"], false, "{}", version.body);
    let content = &version.body["result"]["structuredContent"];
    assert_eq!(content["version"], 1);
    assert_eq!(content["flow"]["name"], "Main line");

    let request = call(&office, 5, "get_flow_schema", json!({}));
    let schema = office.send(request).await;
    assert_eq!(
        schema.body["result"]["structuredContent"],
        serde_json::from_str::<Value>(siphon_pbx_flow::schema::FLOW_SCHEMA).unwrap()
    );

    let request = call(&office, 6, "list_directory", json!({}));
    let directory = office.send(request).await;
    assert_eq!(
        directory.body["result"]["isError"], false,
        "{}",
        directory.body
    );
    let content = &directory.body["result"]["structuredContent"];
    let numbers: Vec<&str> = content["extensions"]
        .as_array()
        .expect("extensions")
        .iter()
        .map(|extension| extension["number"].as_str().expect("number"))
        .collect();
    assert_eq!(numbers, vec!["201", "202", "203"]);
    for kind in ["prompts", "mailboxes", "schedules", "toggles", "queues"] {
        assert!(content[kind].is_array(), "{kind}");
    }

    // What a model can put right is a tool error it reads, not a protocol error.
    for (id, name, arguments, why) in [
        (7, "get_flow", json!({}), "no flow_id"),
        (
            8,
            "get_flow",
            json!({ "flow_id": 42 }),
            "a flow_id that is not text",
        ),
        (
            9,
            "get_flow",
            json!({ "flow_id": flow_id, "colour": "red" }),
            "an argument it does not take",
        ),
        (
            10,
            "get_flow_version",
            json!({ "flow_id": flow_id, "version": 0 }),
            "no version 0",
        ),
        (
            11,
            "get_flow",
            json!({ "flow_id": "00000000-0000-0000-0000-000000000000" }),
            "no such flow",
        ),
        (
            12,
            "get_flow",
            json!({ "flow_id": their_flow }),
            "another organisation's flow",
        ),
    ] {
        let request = call(&office, id, name, arguments);
        let refused = office.send(request).await;
        assert_eq!(refused.status, StatusCode::OK, "{why}");
        assert_eq!(
            refused.body["result"]["isError"], true,
            "{why}: {}",
            refused.body
        );
        assert!(
            refused.body["result"]["content"][0]["text"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{why}"
        );
    }

    // A tool that does not exist is a protocol error.
    let request = call(&office, 13, "delete_everything", json!({}));
    let unknown = office.send(request).await;
    assert_eq!(unknown.body["id"], 13);
    assert_eq!(unknown.body["error"]["code"], -32602);

    // The same tools for a client that began with initialize.
    let legacy = |office: &App, id: i64, method: &str, params: Value| {
        mcp_request(
            office,
            &[
                ("authorization", bearer.as_str()),
                ("mcp-protocol-version", "2025-06-18"),
            ],
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }).to_string(),
        )
    };
    let request = legacy(&office, 14, "tools/list", json!({}));
    let listed = office.send(request).await;
    assert_eq!(
        listed.body["result"]["tools"]
            .as_array()
            .expect("tools")
            .len(),
        7,
        "{}",
        listed.body
    );
    assert!(listed.body["result"].get("resultType").is_none());
    let request = legacy(
        &office,
        15,
        "tools/call",
        json!({ "name": "list_flows", "arguments": {} }),
    );
    let called = office.send(request).await;
    assert_eq!(called.body["result"]["isError"], false, "{}", called.body);
    assert_eq!(
        called.body["result"]["structuredContent"]["flows"][0]["name"],
        "Main line"
    );
    assert!(called.body["result"].get("resultType").is_none());
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_validates_and_simulates_a_flow_through_the_mcp_tools() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let upload = office
        .builder("POST", "/api/v1/prompts?name=Main%20menu")
        .header(header::CONTENT_TYPE, "audio/wav")
        .body(Body::from(wav()))
        .unwrap();
    let prompt = office.send(upload).await;
    assert_eq!(prompt.status, StatusCode::CREATED, "{}", prompt.body);
    let prompt_id = prompt.body["id"].as_str().expect("id").to_owned();
    let schedule = office
        .json(
            "POST",
            "/api/v1/schedules",
            json!({ "name": "Office hours", "time_zone": "Europe/Amsterdam",
                    "weekly": [ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ] }),
        )
        .await;
    assert_eq!(schedule.status, StatusCode::CREATED, "{}", schedule.body);
    let schedule_id = schedule.body["id"].as_str().expect("id").to_owned();
    // The flow the simulate endpoint test builds, ringing `extension` at reception.
    let flow = |extension: &str| {
        json!({
            "name": "Main line",
            "nodes": [
                { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550100"] } },
                { "id": "hours", "position": { "x": 200, "y": 0 }, "block": { "type": "time_schedule", "schedule": schedule_id } },
                { "id": "menu", "position": { "x": 400, "y": 0 }, "block": { "type": "ivr_menu", "prompt": prompt_id, "attempts": 2,
                    "response_timeout_ms": 5000, "digit_timeout_ms": 3000, "options": [ { "port": "sales", "digits": "1" } ] } },
                { "id": "reception", "position": { "x": 600, "y": 0 }, "block": { "type": "ring_extension", "extension": extension, "timeout_secs": 20 } },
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
        })
    };
    let (token, _) = mcp_token(&mut office, "Assistant").await;
    let bearer = format!("Bearer {token}");
    let call = |office: &App, id: i64, name: &str, arguments: Value| {
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments, "_meta": modern_meta() }
        });
        mcp_request(
            office,
            &[
                ("authorization", bearer.as_str()),
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/call"),
                ("mcp-name", name),
            ],
            &body.to_string(),
        )
    };

    // What the validator finds is the answer, not an error.
    let request = call(&office, 1, "validate_flow", json!({ "flow": flow("203") }));
    let valid = office.send(request).await;
    assert_eq!(valid.status, StatusCode::OK, "{}", valid.body);
    assert_eq!(valid.body["result"]["isError"], false, "{}", valid.body);
    assert_eq!(
        valid.body["result"]["structuredContent"],
        json!({ "issues": [] })
    );
    let request = call(&office, 2, "validate_flow", json!({ "flow": flow("999") }));
    let unknown_extension = office.send(request).await;
    assert_eq!(
        unknown_extension.body["result"]["isError"], false,
        "{}",
        unknown_extension.body
    );
    assert!(
        !unknown_extension.body["result"]["structuredContent"]["issues"]
            .as_array()
            .expect("issues")
            .is_empty()
    );
    let request = call(
        &office,
        3,
        "validate_flow",
        json!({ "flow": { "name": 5 } }),
    );
    let not_a_flow = office.send(request).await;
    assert_eq!(
        not_a_flow.body["result"]["isError"], true,
        "{}",
        not_a_flow.body
    );

    // A simulation over MCP answers exactly what the simulate endpoint answers for the same scenario.
    let scenario = json!({
        "flow": flow("203"),
        "local_time": "2026-09-16T10:00:00",
        "caller_number": "+15550142",
        "keys": [ { "at_ms": 800, "key": "1" } ],
        "phones": { "203": { "state": "available", "answer_after_ms": 4000 } }
    });
    let over_the_api = office
        .json("POST", "/api/v1/simulate", scenario.clone())
        .await;
    assert_eq!(over_the_api.status, StatusCode::OK, "{}", over_the_api.body);
    let request = call(&office, 4, "simulate_flow", scenario.clone());
    let simulated = office.send(request).await;
    assert_eq!(
        simulated.body["result"]["isError"], false,
        "{}",
        simulated.body
    );
    assert_eq!(
        simulated.body["result"]["structuredContent"],
        over_the_api.body
    );
    assert_eq!(
        simulated.body["result"]["structuredContent"]["path"],
        json!(["inbound", "hours", "menu", "reception"])
    );

    // A scenario the caller can put right is a tool error.
    let mut no_caller = scenario.clone();
    no_caller.as_object_mut().unwrap().remove("caller_number");
    let mut too_many_keys = scenario.clone();
    too_many_keys["keys"] = json!(vec![json!({ "at_ms": 800, "key": "1" }); 201]);
    for (id, arguments, why) in [
        (5, no_caller, "no caller number"),
        (6, too_many_keys, "more keys than a scenario may press"),
        (7, json!({ "flow": flow("203") }), "no time for the call"),
    ] {
        let request = call(&office, id, "simulate_flow", arguments);
        let refused = office.send(request).await;
        assert_eq!(
            refused.body["result"]["isError"], true,
            "{why}: {}",
            refused.body
        );
    }

    // Simulations share one limit: while every slot is taken, the endpoint and the tool both say so.
    let taken = office
        .state
        .simulations
        .clone()
        .try_acquire_many_owned(SIMULATIONS)
        .expect("free slots");
    assert_eq!(
        office
            .json("POST", "/api/v1/simulate", scenario.clone())
            .await
            .status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let request = call(&office, 8, "simulate_flow", scenario.clone());
    let busy = office.send(request).await;
    assert_eq!(busy.body["result"]["isError"], true, "{}", busy.body);
    drop(taken);
    assert_eq!(
        office
            .json("POST", "/api/v1/simulate", scenario)
            .await
            .status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_that_sends_too_many_requests_waits_and_other_tokens_do_not() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let (busy, _) = mcp_token(&mut office, "Busy assistant").await;
    let (quiet, _) = mcp_token(&mut office, "Quiet assistant").await;
    let discover = discover_body();
    let send = |office: &App, token: &str| {
        let bearer = format!("Bearer {token}");
        mcp_request(
            office,
            &[
                ("authorization", bearer.as_str()),
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "server/discover"),
            ],
            &discover,
        )
    };

    for sent in 1..=TOKEN_REQUESTS {
        let request = send(&office, &busy);
        let answered = office.send(request).await;
        assert_eq!(answered.status, StatusCode::OK, "request {sent}");
    }

    // One more within the minute is refused with how long to wait, before anything is read.
    let request = send(&office, &busy);
    let refused = office.send(request).await;
    assert_eq!(refused.status, StatusCode::TOO_MANY_REQUESTS);
    let wait: u64 = refused.headers[header::RETRY_AFTER]
        .to_str()
        .expect("ascii")
        .parse()
        .expect("whole seconds");
    assert!((1..=60).contains(&wait), "{wait}");
    assert_eq!(refused.body, Value::Null);

    // Each token has a limit of its own.
    let request = send(&office, &quiet);
    assert_eq!(office.send(request).await.status, StatusCode::OK);
    test.finish().await.expect("cleanup");
}

/// A password sign-in at `path`, connecting from `peer` and carrying `forwarded` as X-Forwarded-For when
/// it names one.
async fn sign_in_from(
    app: &mut App,
    path: &str,
    peer: &str,
    forwarded: Option<&str>,
    email: &str,
    password: &str,
) -> Reply {
    let mut builder = app
        .builder("POST", path)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(forwarded) = forwarded {
        builder = builder.header(siphon_pbx_api::FORWARDED_FOR, forwarded);
    }
    let mut request = builder
        .body(Body::from(
            json!({ "email": email, "password": password }).to_string(),
        ))
        .unwrap();
    let peer: std::net::IpAddr = peer.parse().expect("peer address");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(peer, 40001)));
    app.send(request).await
}

#[tokio::test]
async fn a_forwarded_address_is_believed_from_a_trusted_proxy_and_from_nobody_else() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let failures = siphon_pbx_api::SIGN_IN_FAILURES;

    // A client reaching the HTTP port directly names a different address on every guess. Each one counts
    // against the address it connected from all the same, so the limit arrives on time.
    for guess in 0..failures {
        let spoofed = format!("203.0.113.{guess}");
        let refused = sign_in_from(
            &mut office,
            "/api/v1/session",
            "198.51.100.7",
            Some(&spoofed),
            "admin@example.com",
            "nope",
        )
        .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "guess {guess}");
    }
    let throttled = sign_in_from(
        &mut office,
        "/api/v1/session",
        "198.51.100.7",
        Some("203.0.113.200"),
        "admin@example.com",
        PASSWORD,
    )
    .await;
    assert_eq!(throttled.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(throttled.body["error"]["code"], "too_many_sign_ins");

    // The positive control: the same header from a trusted proxy is believed, so each address it names
    // has a budget of its own, and more guesses than the limit pass through it without a refusal.
    for guess in 0..=failures {
        let client = format!("203.0.113.{guess}");
        let refused = sign_in_from(
            &mut office,
            "/api/v1/session",
            "127.0.0.1",
            Some(&client),
            "admin@example.com",
            "nope",
        )
        .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "client {client}");
    }
    // And the address the proxy names is the one counted: the one throttled above is still throttled
    // when the proxy says it is the client, whatever the client wrote further left.
    let named = sign_in_from(
        &mut office,
        "/api/v1/session",
        "10.0.0.2",
        Some("203.0.113.250, 198.51.100.7"),
        "admin@example.com",
        PASSWORD,
    )
    .await;
    assert_eq!(named.status, StatusCode::TOO_MANY_REQUESTS);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_password_sign_in_is_refused_past_its_failures_and_another_address_still_signs_in() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let failures = siphon_pbx_api::SIGN_IN_FAILURES;

    // One throttle serves both routes, so each route is tried from addresses of its own.
    for (app, path, email, host) in [
        (&mut office, "/api/v1/session", "admin@example.com", 1),
        (
            &mut operator,
            "/api/v1/operator/session",
            "operator@example.com",
            2,
        ),
    ] {
        let guesser = format!("192.0.2.1{host}");
        let colleague = format!("192.0.2.2{host}");
        let office_nat = format!("192.0.2.3{host}");
        // Right passwords cost nothing: more of them than the limit, from one address, all succeed.
        for attempt in 0..=failures {
            let signed_in = sign_in_from(app, path, &office_nat, None, email, PASSWORD).await;
            assert_eq!(signed_in.status, StatusCode::OK, "{path} sign-in {attempt}");
        }
        for guess in 0..failures {
            let refused = sign_in_from(app, path, &guesser, None, email, "nope").await;
            assert_eq!(
                refused.status,
                StatusCode::UNAUTHORIZED,
                "{path} guess {guess}"
            );
        }
        // Past the limit, even the right password is refused, before it is checked.
        let throttled = sign_in_from(app, path, &guesser, None, email, PASSWORD).await;
        assert_eq!(throttled.status, StatusCode::TOO_MANY_REQUESTS, "{path}");
        assert_eq!(throttled.body["error"]["code"], "too_many_sign_ins");
        let wait: u64 = throttled.headers[header::RETRY_AFTER]
            .to_str()
            .expect("ascii")
            .parse()
            .expect("whole seconds");
        let window = siphon_pbx_api::SIGN_IN_WINDOW.as_secs();
        assert!((1..=window).contains(&wait), "{wait}");
        assert!(
            throttled.set_cookie.is_none(),
            "no session for a throttled sign-in"
        );
        // Another address is served at once.
        let elsewhere = sign_in_from(app, path, &colleague, None, email, PASSWORD).await;
        assert_eq!(
            elsewhere.status,
            StatusCode::OK,
            "{path}: {}",
            elsewhere.body
        );
    }
    test.finish().await.expect("cleanup");
}

/// The dialling plan every organisation in these tests is created with. Country code 99 is assigned to no
/// country.
fn a_plan() -> Value {
    json!({
        "country_code": "99",
        "national_prefix": "0",
        "international_prefix": "00",
        "emergency_numbers": ["112"],
        "premium_prefixes": [],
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
            json!({ "name": name, "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() }),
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
    silent_wav(1500)
}

/// `milliseconds` of silence, 8 kHz mono 16-bit PCM.
fn silent_wav(milliseconds: u32) -> Vec<u8> {
    let data_len: u32 = milliseconds * 16;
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

/// 1.5 s of G.711 µ-law, 8 kHz mono, every sample code 0x80, which G.711 expands to +32124.
fn mu_law_wav() -> Vec<u8> {
    let data_len: u32 = 12_000;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + data_len).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(7u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_len.to_le_bytes());
    bytes.extend(std::iter::repeat_n(0x80, data_len as usize));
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
            json!({ "name": "Example Office", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() }),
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
    // An organisation is told the release and whether calls go live; the schema and the running
    // instances are the operator's to see.
    let system = office.get("/api/v1/system").await;
    assert_eq!(system.status, StatusCode::OK, "{}", system.body);
    assert_eq!(
        system.body,
        json!({ "release": "test", "live_calls": { "configured": false, "connected": false } })
    );
    assert_eq!(
        operator.get("/api/v1/operator/system").await.body["schema_version"],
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
async fn a_mu_law_prompt_is_uploaded_and_played_back_as_16_bit_pcm() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut app) = onboard(&test).await;
    let upload = app
        .builder("POST", "/api/v1/prompts?name=Greeting")
        .header(header::CONTENT_TYPE, "audio/wav")
        .body(Body::from(mu_law_wav()))
        .unwrap();
    let prompt = app.send(upload).await;
    assert_eq!(prompt.status, StatusCode::CREATED, "{}", prompt.body);
    assert_eq!(prompt.body["duration_ms"], 1500);
    assert_eq!(prompt.body["size_bytes"], 44 + 24_000);
    let prompt_id = prompt.body["id"].as_str().expect("id");

    // The audio is binary, so it is read here rather than through `send`, which keeps text or JSON.
    let request = app
        .builder("GET", &format!("/api/v1/prompts/{prompt_id}/audio"))
        .body(Body::empty())
        .unwrap();
    let response = app
        .router
        .clone()
        .oneshot(connected(request))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/wav");
    let audio = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    assert_eq!(audio.len(), 44 + 24_000);
    assert_eq!(&audio[20..22], &1u16.to_le_bytes(), "format tag: PCM");
    assert_eq!(&audio[34..36], &16u16.to_le_bytes(), "bits per sample");
    assert!(
        audio[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .all(|sample| *sample == 32124i16.to_le_bytes())
    );
    test.finish().await.expect("cleanup");
}

/// A prompt's audio as a browser fetches it, sending `If-None-Match` when given a tag. The audio is
/// binary, so it is read here rather than through `send`, which keeps text or JSON.
async fn prompt_audio(
    app: &App,
    id: &str,
    if_none_match: Option<&str>,
) -> (StatusCode, header::HeaderMap, axum::body::Bytes) {
    let mut builder = app.builder("GET", &format!("/api/v1/prompts/{id}/audio"));
    if let Some(tag) = if_none_match {
        builder = builder.header(header::IF_NONE_MATCH, tag);
    }
    let response = app
        .router
        .clone()
        .oneshot(connected(builder.body(Body::empty()).unwrap()))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let audio = to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("body");
    (status, headers, audio)
}

#[tokio::test]
async fn a_prompts_audio_is_replaced_in_place_and_the_browser_fetches_the_new_audio() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let upload = office
        .builder("POST", "/api/v1/prompts?name=Greeting")
        .header(header::CONTENT_TYPE, "audio/wav")
        .body(Body::from(wav()))
        .unwrap();
    let prompt = office.send(upload).await;
    assert_eq!(prompt.status, StatusCode::CREATED, "{}", prompt.body);
    let prompt_id = prompt.body["id"].as_str().expect("id").to_owned();
    let replace = |app: &App, content_type: &str, body: Vec<u8>| {
        app.builder("PUT", &format!("/api/v1/prompts/{prompt_id}/audio"))
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap()
    };

    // The browser may use the audio it has only after asking, and keeps it while the tag matches.
    let (status, headers, first) = prompt_audio(&office, &prompt_id, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first, wav());
    let cache_control = headers[header::CACHE_CONTROL].to_str().expect("ascii");
    assert!(cache_control.contains("no-cache"), "{cache_control}");
    let first_tag = headers[header::ETAG].to_str().expect("ascii").to_owned();
    // A strong tag, quoted and not W/: the SHA-256 of the audio, here `sha256sum` of `wav()` written
    // out byte for byte.
    assert_eq!(
        first_tag,
        "\"e9a21532f6f9019cb9f59a6933ce83554e128b0f995062054d215b22d7dc93a5\""
    );
    let (status, headers, again) = prompt_audio(&office, &prompt_id, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, wav());
    assert_eq!(
        headers[header::ETAG],
        first_tag,
        "reading it again keeps the tag"
    );
    let (status, headers, body) = prompt_audio(&office, &prompt_id, Some(&first_tag)).await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert!(body.is_empty());
    assert_eq!(headers[header::ETAG], first_tag);
    let cache_control = headers[header::CACHE_CONTROL].to_str().expect("ascii");
    assert!(cache_control.contains("no-cache"), "{cache_control}");

    let replacement = silent_wav(3000);
    let request = replace(&office, "audio/wav", replacement.clone());
    let replaced = office.send(request).await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    assert_eq!(replaced.body["id"], prompt_id.as_str());
    assert_eq!(replaced.body["name"], "Greeting");
    assert_eq!(replaced.body["duration_ms"], 3000);
    assert_eq!(replaced.body["size_bytes"], 44 + 48_000);
    let log = office.get("/api/v1/audit?limit=1").await;
    assert_eq!(
        log.body[0]["action"], "prompt.audio_replaced",
        "{}",
        log.body
    );
    assert_eq!(log.body[0]["subject"], "Greeting");

    // The tag the browser holds no longer matches, so it gets the new audio with a new tag.
    let (status, headers, second) = prompt_audio(&office, &prompt_id, Some(&first_tag)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(second, replacement);
    let second_tag = headers[header::ETAG].to_str().expect("ascii").to_owned();
    assert_ne!(second_tag, first_tag);
    assert_eq!(
        prompt_audio(&office, &prompt_id, Some(&second_tag)).await.0,
        StatusCode::NOT_MODIFIED
    );

    // A body over the upload limit, or one that is not a WAV, is refused.
    let request = replace(&office, "audio/wav", vec![0; MAX_PROMPT_UPLOAD_BYTES + 1]);
    assert_eq!(
        office.send(request).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let request = replace(&office, "text/plain", b"hello".to_vec());
    assert_eq!(
        office.send(request).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );

    // Another organisation does not find the prompt.
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let request = replace(&other, "audio/wav", silent_wav(1000));
    let refused = other.send(request).await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);

    // None of that changed the audio.
    assert_eq!(
        prompt_audio(&office, &prompt_id, Some(&second_tag)).await.0,
        StatusCode::NOT_MODIFIED
    );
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
    let log = app.get("/api/v1/audit?limit=1").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    assert_eq!(log.body[0]["action"], "flow.published");
    assert_eq!(log.body[0]["actor"], "Alex Morgan");
    assert!(
        log.body[0]["subject"]
            .as_str()
            .expect("subject")
            .ends_with(" version 1"),
        "{}",
        log.body
    );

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
    // 1500 ms of settling pause before the menu prompt, the key pressed at 800 ms held until it
    // starts, then reception's 4 s to pick up.
    assert_eq!(simulated.body["duration_ms"], 5500);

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

/// A flow holding a queue publishes, and the very same flow still simulates.
///
/// **The two halves are each other's control, which is the whole value of this test.** A queue used to
/// be refused at publish, because nothing could stop a ring that was already under way; it runs on a
/// live call now, and the simulator is deliberately unchanged by that — one test definition, two
/// backends. A publish that worked because the validator had stopped looking would pass the first half
/// on its own; a simulator that worked for a flow nobody can publish would pass the second on its own.
/// Only the pair says what was built.
///
/// The ring group at the end is the third leg: the same graph, publishable, so neither half is passing
/// for a reason about this fixture.
#[tokio::test]
async fn a_flow_with_a_queue_publishes_and_still_simulates() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    // `onboard` already gives the organisation 201; the queue's member has to be an extension that
    // exists, or the queue is refused before any of this is reached.
    let extensions = office.get("/api/v1/extensions").await;
    assert!(
        extensions
            .body
            .as_array()
            .expect("extensions")
            .iter()
            .any(|extension| extension["number"] == "201"),
        "{}",
        extensions.body
    );

    let queue = office
        .json(
            "POST",
            "/api/v1/queues",
            json!({
                "name": "Sales",
                "strategy": "linear",
                "max_wait_secs": 120,
                "join_when_empty": true,
                "leave_when_empty": false,
                "agent_ring_secs": 20,
                "agent_retry_secs": 5,
                "wrap_up_secs": 10,
                "members": [ { "extension": "201", "priority": 1 } ]
            }),
        )
        .await;
    assert_eq!(queue.status, StatusCode::CREATED, "{}", queue.body);
    let queue_id = queue.body["id"].as_str().expect("queue id").to_owned();

    let created = office
        .json("POST", "/api/v1/flows", json!({ "name": "Sales line" }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let flow_id = created.body["id"].as_str().expect("id").to_owned();

    // inbound → the line → (failover) hang up. The one block under test, wired through.
    let line = |waiting: Value, port: &str| {
        json!({
            "name": "Sales line",
            "nodes": [
                { "id": "inbound", "position": { "x": 0, "y": 0 },
                  "block": { "type": "inbound", "numbers": ["+15550100"] } },
                { "id": "waiting", "position": { "x": 200, "y": 0 }, "block": waiting },
                { "id": "bye", "position": { "x": 400, "y": 0 }, "block": { "type": "hang_up" } }
            ],
            "edges": [
                { "from": "inbound", "port": "next", "to": "waiting" },
                { "from": "waiting", "port": port, "to": "bye" }
            ]
        })
    };
    let queued = line(json!({ "type": "queue", "queue": queue_id }), "failover");

    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow_id}/draft"),
            json!({ "revision": 1, "flow": queued }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        saved.body["validation"]["issues"],
        json!([]),
        "a queue runs on a live call, so nothing is said about it: {}",
        saved.body
    );

    let published = office
        .json(
            "POST",
            &format!("/api/v1/flows/{flow_id}/publish"),
            json!({ "revision": 2 }),
        )
        .await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.body);
    assert_eq!(published.body["result"], "published");
    // Published and live, which is what a caller on that number would now run.
    let versions = office
        .get(&format!("/api/v1/flows/{flow_id}/versions"))
        .await;
    assert_eq!(versions.body[0]["version"], 1, "{}", versions.body);
    assert_eq!(versions.body[0]["live"], true, "{}", versions.body);

    // The same flow, simulated: the caller reaches the queue, waits out its 120 s and leaves through
    // the failover port. Nobody is registered in a simulation unless the scenario says so, so the
    // caller is offered to nobody and the maximum wait is what ends it.
    let simulated = office
        .json(
            "POST",
            "/api/v1/simulate",
            json!({
                "flow": queued,
                "local_time": "2026-09-16T10:00:00",
                "caller_number": "+15550142",
                "phones": { "201": { "state": "available", "answer_after_ms": 2000 } }
            }),
        )
        .await;
    assert_eq!(simulated.status, StatusCode::OK, "{}", simulated.body);
    assert_eq!(
        simulated.body["path"],
        json!(["inbound", "waiting"]),
        "{}",
        simulated.body
    );
    assert_eq!(simulated.body["outcome"]["outcome"], "answered");
    assert_eq!(simulated.body["outcome"]["by"], "201");
    // And the simulation says what the queue did, which is the thing the designer is testing.
    assert!(
        simulated.body["queue_actions"]
            .as_array()
            .expect("queue actions")
            .iter()
            .any(|action| action["action"] == "offer"),
        "{}",
        simulated.body
    );

    // The control: the same line, rung instead of queued, publishes.
    let rung = line(
        json!({ "type": "ring_group", "extensions": ["201"], "strategy": "all", "timeout_secs": 20 }),
        "no_answer",
    );
    let mut nodes = rung;
    nodes["edges"] = json!([
        { "from": "inbound", "port": "next", "to": "waiting" },
        { "from": "waiting", "port": "no_answer", "to": "bye" },
        { "from": "waiting", "port": "busy", "to": "bye" },
        { "from": "waiting", "port": "unavailable", "to": "bye" }
    ]);
    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow_id}/draft"),
            json!({ "revision": 2, "flow": nodes }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        saved.body["validation"]["issues"],
        json!([]),
        "{}",
        saved.body
    );
    let published = office
        .json(
            "POST",
            &format!("/api/v1/flows/{flow_id}/publish"),
            json!({ "revision": 3 }),
        )
        .await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.body);
    assert_eq!(published.body["result"], "published");

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_schedule_rule_running_past_midnight_is_refused_with_the_reason() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let past_midnight = json!({ "name": "Night desk", "time_zone": "Europe/Amsterdam",
        "weekly": [ { "days": ["fri"], "start": "22:00", "end": "06:00" } ] });
    let refused_reason = |reply: &Reply| {
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            reply.body
        );
        let message = reply.body["error"]["message"].as_str().expect("message");
        assert!(
            message.contains("a weekly rule ends on the day it starts")
                && message.contains("a night shift is two rules"),
            "{message}"
        );
    };

    refused_reason(
        &office
            .json("POST", "/api/v1/schedules", past_midnight.clone())
            .await,
    );

    // Written as two rules, the same shift is saved; changing it back is refused and changes nothing.
    let two_rules = json!({ "name": "Night desk", "time_zone": "Europe/Amsterdam",
        "weekly": [ { "days": ["fri"], "start": "22:00", "end": "24:00" },
                    { "days": ["sat"], "start": "00:00", "end": "06:00" } ] });
    let created = office
        .json("POST", "/api/v1/schedules", two_rules.clone())
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(
        created.body["summary"],
        json!(["Fri 22:00–24:00", "Sat 00:00–06:00"])
    );
    let schedule = created.body["id"].as_str().expect("id").to_owned();
    refused_reason(
        &office
            .json(
                "PUT",
                &format!("/api/v1/schedules/{schedule}"),
                past_midnight,
            )
            .await,
    );
    assert_eq!(
        office
            .get(&format!("/api/v1/schedules/{schedule}"))
            .await
            .body["weekly"],
        two_rules["weekly"]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_holiday_covers_a_date_range_or_its_hours_and_a_bad_one_is_refused_with_the_reason() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let weekly =
        json!([ { "days": ["mon","tue","wed","thu","fri"], "start": "08:30", "end": "17:30" } ]);
    let holidays = json!([
        { "name": "Winter closure", "from": "2026-12-24", "to": "2027-01-02", "annual": true },
        { "name": "Staff afternoons", "from": "2026-09-16", "to": "2026-09-18",
          "hours": { "start": "13:00", "end": "24:00" }, "annual": false }
    ]);
    let created = office
        .json(
            "POST",
            "/api/v1/schedules",
            json!({ "name": "Office hours", "time_zone": "Europe/Amsterdam",
                    "weekly": weekly, "holidays": holidays }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["holidays"], holidays);
    let schedule = created.body["id"].as_str().expect("id").to_owned();
    assert_eq!(
        office
            .get(&format!("/api/v1/schedules/{schedule}"))
            .await
            .body["holidays"],
        holidays
    );

    for (holiday, reason) in [
        (
            json!({ "name": "Closure", "from": "2026-09-22", "to": "2026-09-21", "annual": false }),
            "its last day is before its first",
        ),
        (
            json!({ "name": "Closure", "from": "2026-09-21", "to": "2026-09-21",
                    "hours": { "start": "17:00", "end": "09:00" }, "annual": false }),
            "a holiday's hours end on each of its days after they start",
        ),
        (
            json!({ "name": "Closure", "from": "2026-12-20", "to": "2028-01-05", "annual": true }),
            "repeated every year, it must be shorter than a year",
        ),
    ] {
        let refused_reason = |reply: &Reply| {
            assert_eq!(
                reply.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{}",
                reply.body
            );
            let message = reply.body["error"]["message"].as_str().expect("message");
            assert!(message.contains(reason), "{message}");
        };
        let with_it = json!({ "name": "Office hours", "time_zone": "Europe/Amsterdam",
                              "weekly": weekly, "holidays": [holiday] });
        refused_reason(
            &office
                .json(
                    "PUT",
                    &format!("/api/v1/schedules/{schedule}"),
                    with_it.clone(),
                )
                .await,
        );
        let mut new_one = with_it;
        new_one["name"] = json!("Another office");
        refused_reason(&office.json("POST", "/api/v1/schedules", new_one).await);
    }
    assert_eq!(
        office
            .get(&format!("/api/v1/schedules/{schedule}"))
            .await
            .body["holidays"],
        holidays,
        "a refused change changes nothing"
    );
    test.finish().await.expect("cleanup");
}

/// Store an override on `schedule` as though it had been set in January 2020.
async fn force_long_ago(test: &TestDatabase, schedule: &str, reset: &str) {
    let forced = json!({ "forced": "outside", "set_at": "2020-01-06T12:00:00Z", "reset": reset });
    test.database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE schedules SET override_state = $2::text::jsonb WHERE id = $1::text::uuid",
            &[&schedule, &forced.to_string()],
        )
        .await
        .expect("forced long ago");
}

#[tokio::test]
async fn a_schedule_is_answered_without_an_override_until_the_hours_change_once_they_have() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    // Open from 08:00 to 18:00 every day, so the hours change twice a day.
    let every_day = |name: &str| {
        json!({ "name": name, "time_zone": "UTC",
                "weekly": [ { "days": ["mon","tue","wed","thu","fri","sat","sun"], "start": "08:00", "end": "18:00" } ] })
    };
    let mut created = Vec::new();
    for name in ["Office hours", "Support hours"] {
        let reply = office
            .json("POST", "/api/v1/schedules", every_day(name))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        created.push(reply.body["id"].as_str().expect("id").to_owned());
    }
    let [lapsing, manual]: [String; 2] = created.try_into().expect("two schedules");
    let stored_until_the_hours_change =
        "SELECT count(*) FROM schedules WHERE override_state ->> 'reset' = 'next_change'";
    force_long_ago(&test, &manual, "manual").await;

    force_long_ago(&test, &lapsing, "next_change").await;
    let read = office.get(&format!("/api/v1/schedules/{lapsing}")).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["override"], Value::Null, "{}", read.body);
    assert_eq!(count(&test, stored_until_the_hours_change).await, 0);

    force_long_ago(&test, &lapsing, "next_change").await;
    let listed = office.get("/api/v1/schedules").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body[0]["name"], "Office hours");
    assert_eq!(listed.body[0]["override"], Value::Null, "{}", listed.body);
    assert_eq!(
        listed.body[1]["override"]["reset"], "manual",
        "{}",
        listed.body
    );
    assert_eq!(count(&test, stored_until_the_hours_change).await, 0);

    force_long_ago(&test, &lapsing, "next_change").await;
    let status = office
        .get(&format!("/api/v1/schedules/{lapsing}/status"))
        .await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(status.body["forced"], false, "{}", status.body);
    assert_eq!(count(&test, stored_until_the_hours_change).await, 0);

    force_long_ago(&test, &lapsing, "next_change").await;
    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/schedules/{lapsing}"),
            every_day("Office hours"),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["override"], Value::Null, "{}", saved.body);
    assert_eq!(count(&test, stored_until_the_hours_change).await, 0);

    // One forced until someone sets it back is still answered and stored.
    let support = office.get(&format!("/api/v1/schedules/{manual}")).await;
    assert_eq!(
        support.body["override"]["reset"], "manual",
        "{}",
        support.body
    );
    assert_eq!(
        count(
            &test,
            "SELECT count(*) FROM schedules WHERE override_state IS NOT NULL"
        )
        .await,
        1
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
    // The counter an operator reads to answer "is anyone probing us": the only per-probe record a
    // dropped call leaves here, so it is served whether or not anything has been dropped yet.
    assert!(
        text.contains("siphon_pbx_calls_ended_total{outcome=\"dropped\"} 0"),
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

/// What the internal listener answers the TLS proxy when it asks whether a certificate may be issued,
/// for the query string `query`.
async fn certificate_allowed(app: &App, query: &str) -> StatusCode {
    let request = Request::builder()
        .method("GET")
        .uri(format!("/tls/allowed{query}"))
        .body(Body::empty())
        .unwrap();
    siphon_pbx_api::metrics_router(app.state.clone())
        .oneshot(request)
        .await
        .expect("response")
        .status()
}

#[tokio::test]
async fn a_certificate_is_allowed_for_the_operator_address_an_organisations_hostnames_and_its_sip_domain()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;

    for (query, expected) in [
        ("?domain=pbx.test", StatusCode::OK),
        ("?domain=office.test", StatusCode::OK),
        // A name is compared in its one stored form, whatever its case or trailing dot.
        ("?domain=Office.Test.", StatusCode::OK),
        ("?domain=unknown.test", StatusCode::NOT_FOUND),
        ("?domain=www.office.test", StatusCode::NOT_FOUND),
        // Nothing is served on an address alone, so no certificate is issued for one.
        ("?domain=192.0.2.10", StatusCode::NOT_FOUND),
        ("?domain=%5B2001:db8::1%5D", StatusCode::NOT_FOUND),
        ("?domain=office.test:443", StatusCode::BAD_REQUEST),
        ("?domain=", StatusCode::BAD_REQUEST),
        ("", StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(
            certificate_allowed(&operator, query).await,
            expected,
            "{query:?}"
        );
    }

    // An organisation's SIP domain gets a certificate too, even when it is not one of its hostnames:
    // a phone reaches it over TLS to register.
    let organisation = tenant_of(&test, "office.test").await;
    let set = operator
        .json(
            "PUT",
            &format!(
                "/api/v1/operator/organisations/{}/sip-domain",
                organisation.as_str()
            ),
            json!({ "sip_domain": "sip.office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(
        certificate_allowed(&operator, "?domain=sip.office.test").await,
        StatusCode::OK
    );

    // Looked up live: a hostname taken away from its organisation gets no new certificate.
    let removed = operator
        .delete(&format!(
            "/api/v1/operator/organisations/{}/hostnames/office.test",
            organisation.as_str()
        ))
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(
        certificate_allowed(&operator, "?domain=office.test").await,
        StatusCode::NOT_FOUND
    );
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

/// Open a transcription session on the instance's own store, the way the live adapter does when a flow's
/// Transcribe step runs.
async fn open_a_transcription(
    app: &App,
    tenant: &siphon_pbx_core::TenantId,
    sip_call_id: &str,
    summarise: bool,
) -> String {
    siphon_pbx_core::transcribers::open_session(
        &app.state.database,
        tenant,
        sip_call_id,
        summarise,
        jiff::Timestamp::now(),
    )
    .await
    .expect("a transcription session")
}

/// The organisation's transcriber goes in through the API, never comes back out of it, and the answer says
/// what a transcribed call sends to it.
///
/// **The disclosure is asserted, not assumed.** The console prints these sentences as they stand, and they
/// come from Rust for the same reason an AI provider's do — a copy in the browser is a copy that drifts
/// from what the code sends. The pair of assertions below is what stops them being quietly reworded into
/// the text-to-speech wording, which would be technically true and useless: writing a prompt sends one
/// sentence an administrator typed, and this sends both parties' voices for as long as the call lasts.
#[tokio::test]
async fn a_transcriber_goes_in_through_the_api_and_says_what_a_transcribed_call_sends() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut app) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    // Nothing configured is the ordinary state, and the answer still carries the disclosure — so a console
    // showing the empty form shows what configuring one would mean.
    let empty = app.get("/api/v1/transcriber").await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
    assert!(
        empty.body.get("transcriber").is_none() || empty.body["transcriber"].is_null(),
        "{}",
        empty.body
    );
    // The disclosure is served per kind, because the console shows it while an administrator is *choosing*
    // a kind: what the choice is between is where their callers' voices go.
    let kind = |body: &serde_json::Value, wanted: &str| -> serde_json::Value {
        body["kinds"]
            .as_array()
            .expect("the kinds")
            .iter()
            .find(|kind| kind["kind"] == wanted)
            .unwrap_or_else(|| panic!("no {wanted} kind in {body}"))
            .clone()
    };
    let theirs_kind = kind(&empty.body, "endpoint");
    let ours_kind = kind(&empty.body, "hosted");
    let sends = theirs_kind["sends"]
        .as_str()
        .expect("a sentence")
        .to_owned();
    assert!(
        sends.contains("voices as audio") && sends.contains("continuously"),
        "the disclosure has to say that audio leaves, and that it keeps leaving: {sends}"
    );
    assert!(
        sends.contains("whoever answers"),
        "both parties' voices leave, not only the caller's: {sends}"
    );
    let summary_sends = theirs_kind["summary_sends"]
        .as_str()
        .expect("a sentence")
        .to_owned();
    assert!(
        summary_sends.contains("transcript") && summary_sends.contains("does not imply it"),
        "asking for a summary is its own decision and the sentence has to say so: {summary_sends}"
    );
    assert_ne!(
        sends, summary_sends,
        "audio leaving and a transcript leaving are different things to agree to"
    );
    // **And the two kinds do not share a sentence.** They send a call's audio to materially different
    // places and the whole value of the wording is that it says which; one shared between them would read
    // correctly and mislead.
    let ours = ours_kind["sends"].as_str().expect("a sentence").to_owned();
    assert_ne!(
        sends, ours,
        "the two kinds of transcriber share a disclosure sentence"
    );
    assert!(
        ours.contains("own runtime") && ours.contains("loopback"),
        "the hosted wording has to say the first hop stays on this machine: {ours}"
    );
    assert!(
        ours.contains("Where the audio goes next") && ours.contains("over the internet"),
        "the hosted wording has to admit the recogniser named may be off this machine: {ours}"
    );
    // This deployment runs no runtime, so the hosted kind is offered as unavailable rather than being
    // hidden: an administrator is told the feature exists and what it would need.
    assert_eq!(empty.body["runs_transcription"], false);
    assert_eq!(theirs_kind["available"], true);
    assert_eq!(ours_kind["available"], false);
    // The jobs a hosted transcriber names something for, each with what it sends.
    let roles = empty.body["roles"].as_array().expect("the roles").clone();
    assert_eq!(roles.len(), 2);
    assert_eq!(roles[0]["role"], "speech_to_text");
    assert_eq!(roles[0]["required"], true);
    assert_eq!(roles[0]["can_be_local"], true);
    assert_eq!(roles[1]["role"], "language_model");
    assert_eq!(
        roles[1]["required"], false,
        "an organisation that wants no summaries names no language model"
    );
    assert_eq!(roles[1]["can_be_local"], false);
    for role in &roles {
        let local = role["sends_when_local"].as_str().expect("a sentence");
        assert!(
            local.contains("never leaves this machine"),
            "a local model claims to send something: {local}"
        );
    }

    let stored = app
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({
                "endpoint": "wss://transcribe.example.com/calls",
                "secret": "a-transcriber-secret-value",
            }),
        )
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        stored.body["transcriber"]["endpoint"],
        "wss://transcribe.example.com/calls"
    );
    assert_eq!(stored.body["transcriber"]["host"], "transcribe.example.com");
    assert_eq!(stored.body["transcriber"]["protected"], true);
    assert_eq!(stored.body["transcriber"]["has_secret"], true);
    let shown = stored.body.to_string();
    assert!(
        !shown.contains("a-transcriber-secret-value"),
        "a secret goes in and never comes back out: {shown}"
    );

    // Plain ws:// to a host that is not loopback is refused with a reason that says what to do instead.
    let refused = app
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"endpoint": "ws://transcribe.example.com/calls"}),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert!(
        refused.body.to_string().contains("clear text"),
        "{}",
        refused.body
    );

    // It is the organisation's own: another organisation on the same instance has none.
    let theirs = other.get("/api/v1/transcriber").await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    assert!(
        theirs.body.get("transcriber").is_none() || theirs.body["transcriber"].is_null(),
        "{}",
        theirs.body
    );

    // Removed, and then there is none again — which is what makes a Transcribe step take its failed port.
    assert_eq!(
        app.delete("/api/v1/transcriber").await.status,
        StatusCode::NO_CONTENT
    );
    let gone = app.get("/api/v1/transcriber").await;
    assert!(
        gone.body.get("transcriber").is_none() || gone.body["transcriber"].is_null(),
        "{}",
        gone.body
    );
    assert_eq!(
        app.delete("/api/v1/transcriber").await.status,
        StatusCode::NOT_FOUND,
        "removing nothing says so rather than reporting success"
    );
}

/// A transcript reaches the call its session names, and only when the organisation's own transcriber
/// secret is presented for it.
///
/// **Every refusal here is paired with its own positive control on the same path in the same test.** A
/// `/transcription/...` refusal is a bare 404, byte-identical to a route that was never mounted, so "it
/// was refused" on its own proves nothing at all — the same shape the operator-site rule in this project's
/// notes is about.
#[tokio::test]
async fn a_transcript_is_taken_only_from_the_organisations_own_transcriber() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut app) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let tenant = tenant_of(&test, "office.test").await;
    let theirs = tenant_of(&test, "other.test").await;

    let our_secret = "the-offices-transcriber-secret";
    let their_secret = "the-other-organisations-secret";
    for (organisation, secret) in [(&mut app, our_secret), (&mut other, their_secret)] {
        let saved = organisation
            .json(
                "PUT",
                "/api/v1/transcriber",
                json!({"endpoint": "wss://transcribe.example.com/calls", "secret": secret}),
            )
            .await;
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    }

    let at: jiff::Timestamp = "2026-10-04T09:00:00Z".parse().expect("timestamp");
    let sip_call_id = "b2b-conversation@example.invalid";
    let session = open_a_transcription(&app, &tenant, sip_call_id, false).await;

    // The brief: which call, and whether a summary was asked for. Nothing about the caller.
    let brief = app
        .as_a_bot(
            &format!("/transcription/sessions/{session}"),
            Some(our_secret),
            false,
        )
        .await;
    assert_eq!(brief.status, StatusCode::OK, "{}", brief.body);
    assert_eq!(brief.cache_control.as_deref(), Some("no-store"));
    assert_eq!(brief.body["call_id"], sip_call_id);
    assert_eq!(brief.body["summarise"], false);
    let shown = brief.body.to_string();
    assert!(
        !shown.contains("15550142") && !shown.contains("Caller"),
        "a transcriber is told which call it is on and nothing about who is on it: {shown}"
    );

    // Each refusal, against that success as its control.
    for (what, credential, origin) in [
        ("no credential at all", None, false),
        ("a wrong secret", Some("not-the-secret-at-all"), false),
        ("another organisation's secret", Some(their_secret), false),
        ("a request from a browser", Some(our_secret), true),
    ] {
        let refused = app
            .as_a_bot(
                &format!("/transcription/sessions/{session}"),
                credential,
                origin,
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::NOT_FOUND,
            "{what} must not open a session: {}",
            refused.body
        );
    }
    // And a token nobody minted, so the wording of the refusal says nothing about what exists.
    assert_eq!(
        app.as_a_bot(
            "/transcription/sessions/0000000000000000000000000000000000000000000000000000000000000000",
            Some(our_secret),
            false
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );

    let transcript = json!({
        "segments": [
            {"speaker": "caller", "start_ms": 0, "end_ms": 900, "text": "Is this the sales desk?"},
            {"speaker": "callee", "start_ms": 1000, "end_ms": 1800, "text": "It is, how can I help?"},
        ],
        "language": "en",
    });

    // **The race, and its mechanism.** The engine closes the tee when the call's media is torn down, which
    // is the same moment this process writes the call's record — and a transcript is stored against that
    // record. A transcriber that finished promptly can arrive first, and losing a whole call's transcript
    // to a few milliseconds would be the wrong trade, so it is told to try again.
    let early = app
        .as_a_transcriber(
            &format!("/transcription/sessions/{session}/transcript"),
            Some(our_secret),
            transcript.clone(),
        )
        .await;
    assert_eq!(
        early.status,
        StatusCode::CONFLICT,
        "a transcript that beats the call's own record is a retry, not a loss: {}",
        early.body
    );
    assert_eq!(
        early
            .headers
            .get(axum::http::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()),
        Some("2"),
        "and it has to say when to try again"
    );

    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::Answered {
                by: siphon_pbx_flow::ids::ExtensionId::from("201"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call");

    // The retry lands.
    assert_eq!(
        app.as_a_transcriber(
            &format!("/transcription/sessions/{session}/transcript"),
            Some(our_secret),
            transcript.clone(),
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );

    // And it is the organisation's own call that has it, with both parties in it.
    let listed = app
        .get(&format!("/api/v1/calls?call_id={sip_call_id}"))
        .await;
    let call_id = listed.body[0]["id"].as_str().expect("a call id").to_owned();
    let read = app
        .get(&format!("/api/v1/calls/{call_id}/transcript"))
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["segments"][0]["speaker"], "caller");
    assert_eq!(read.body["segments"][1]["speaker"], "callee");
    assert_eq!(read.body["language"], "en");
    assert!(
        read.body["summary"].is_null(),
        "no summary was asked for and none was invented: {}",
        read.body
    );

    // A transcriber that summarises a call whose flow did not ask for one: the transcript is kept and the
    // summary is dropped, because the flow's step is the only thing that may agree to a second provider.
    let summarised = json!({
        "segments": [
            {"speaker": "caller", "start_ms": 0, "end_ms": 900, "text": "Is this the sales desk?"},
        ],
        "summary": "The caller asked for sales.",
    });
    assert_eq!(
        app.as_a_transcriber(
            &format!("/transcription/sessions/{session}/transcript"),
            Some(our_secret),
            summarised,
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    let again = app
        .get(&format!("/api/v1/calls/{call_id}/transcript"))
        .await;
    assert!(
        again.body["summary"].is_null(),
        "a summary nobody asked for is not stored as though it had been: {}",
        again.body
    );

    // THE CONTROL FOR THAT: a session whose flow *did* ask keeps the summary. Without this the assertion
    // above passes just as well against code that drops every summary there is.
    let asking = open_a_transcription(&app, &tenant, sip_call_id, true).await;
    let asked = app
        .as_a_bot(
            &format!("/transcription/sessions/{asking}"),
            Some(our_secret),
            false,
        )
        .await;
    assert_eq!(asked.body["summarise"], true, "{}", asked.body);
    assert_eq!(
        app.as_a_transcriber(
            &format!("/transcription/sessions/{asking}/transcript"),
            Some(our_secret),
            json!({
                "segments": [
                    {"speaker": "caller", "start_ms": 0, "end_ms": 900, "text": "Sales, please."},
                ],
                "summary": "The caller asked for sales.",
            }),
        )
        .await
        .status,
        StatusCode::NO_CONTENT
    );
    let kept = app
        .get(&format!("/api/v1/calls/{call_id}/transcript"))
        .await;
    assert_eq!(kept.body["summary"], "The caller asked for sales.");

    // A session of the other organisation cannot be posted for with our secret, and its own secret cannot
    // reach our call: the token says whose organisation it is, and that organisation's secret is what is
    // checked against it.
    let not_ours = open_a_transcription(&app, &theirs, "b2b-theirs@example.invalid", false).await;
    assert_eq!(
        app.as_a_transcriber(
            &format!("/transcription/sessions/{not_ours}/transcript"),
            Some(our_secret),
            transcript.clone(),
        )
        .await
        .status,
        StatusCode::NOT_FOUND,
        "one organisation's transcriber may not post for another's call"
    );
    // THE CONTROL: that same session is openable by the organisation it belongs to, so the refusal above
    // is about whose secret it was and not about the session being unusable.
    assert_eq!(
        other
            .as_a_bot(
                &format!("/transcription/sessions/{not_ours}"),
                Some(their_secret),
                false,
            )
            .await
            .status,
        StatusCode::OK
    );

    // An organisation whose transcriber has no secret stored authenticates nothing, so a post for one of
    // its sessions is refused — the alternative is an endpoint anybody may post a call's transcript to as
    // soon as a token leaks.
    let keyless = other
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"endpoint": "ws://127.0.0.1:9100/calls"}),
        )
        .await;
    assert_eq!(keyless.status, StatusCode::OK, "{}", keyless.body);
    assert_eq!(
        keyless.body["transcriber"]["has_secret"], true,
        "a save with no secret keeps the one stored"
    );
    // So take it away and put one back with nothing stored at all.
    assert_eq!(
        other.delete("/api/v1/transcriber").await.status,
        StatusCode::NO_CONTENT
    );
    other
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"endpoint": "ws://127.0.0.1:9100/calls"}),
        )
        .await;
    let bare_session = open_a_transcription(&app, &theirs, "b2b-bare@example.invalid", false).await;
    assert_eq!(
        other
            .as_a_bot(
                &format!("/transcription/sessions/{bare_session}"),
                Some(their_secret),
                false,
            )
            .await
            .status,
        StatusCode::NOT_FOUND,
        "a transcriber with no secret stored authenticates nothing"
    );
}

/// A transcribed call's transcript comes back on the call's own route, ordered, with its summary; a call
/// nobody transcribed is a plain not-found, and another organisation cannot read either.
///
/// Not-found is the ordinary answer here, which is why it is asserted as deliberately as the success: most
/// calls are not transcribed, and the console shows nothing at all for them rather than an empty panel.
#[tokio::test]
async fn a_transcript_comes_back_on_the_calls_own_route_and_only_for_its_organisation() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut app) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let tenant = tenant_of(&test, "office.test").await;

    let at: jiff::Timestamp = "2026-09-28T09:00:00Z".parse().expect("timestamp");
    let sip_call_id = "transcribed@example.invalid";
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                node: siphon_pbx_flow::ids::NodeId::from("bye"),
            },
            trace: Vec::new(),
            // No legs: this call rang nobody, and a transcript is about the audio of the call that
            // arrived rather than the legs it placed. The two are independent, which is why a transcript
            // reads back the same here as it would on a call that rang half the office.
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call");

    let listed = app
        .get(&format!("/api/v1/calls?call_id={sip_call_id}"))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let call_id = listed.body[0]["id"].as_str().expect("a call id").to_owned();

    // Before anything is transcribed, the route is a plain not-found rather than an empty transcript.
    assert_eq!(
        app.get(&format!("/api/v1/calls/{call_id}/transcript"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    siphon_pbx_core::transcripts::store(
        &test.database,
        &tenant,
        sip_call_id,
        siphon_pbx_core::ai::transcript::Transcript {
            segments: vec![
                siphon_pbx_core::ai::transcript::Segment {
                    speaker: siphon_pbx_core::ai::transcript::Speaker::Callee,
                    start_ms: 1_500,
                    end_ms: 2_500,
                    text: "Good morning.".to_owned(),
                },
                siphon_pbx_core::ai::transcript::Segment {
                    speaker: siphon_pbx_core::ai::transcript::Speaker::Caller,
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "Hello?".to_owned(),
                },
            ],
            language: Some("en".to_owned()),
            summary: Some("A short call.".to_owned()),
            truncated: false,
        },
    )
    .await
    .expect("store the transcript");

    let read = app
        .get(&format!("/api/v1/calls/{call_id}/transcript"))
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    // In the call's own order, with the speaker each stretch belongs to.
    assert_eq!(read.body["segments"][0]["speaker"], json!("caller"));
    assert_eq!(read.body["segments"][0]["text"], json!("Hello?"));
    assert_eq!(read.body["segments"][1]["speaker"], json!("callee"));
    assert_eq!(read.body["summary"], json!("A short call."));
    assert_eq!(read.body["language"], json!("en"));
    assert_eq!(read.body["truncated"], json!(false));

    // The other organisation cannot read it, even knowing the id.
    assert_eq!(
        other
            .get(&format!("/api/v1/calls/{call_id}/transcript"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // A malformed id is not found rather than an error.
    assert_eq!(
        app.get("/api/v1/calls/not-an-id/transcript").await.status,
        StatusCode::NOT_FOUND
    );

    test.finish().await.expect("cleanup");
}

/// The facts a call keeps for a recording's receiver are on the call as the API sends it, in the shape the
/// console and a receiver's own code read: a value where one was recorded and null where it was not, so a
/// call recorded before they were kept is told from a call the caller did not withhold.
#[tokio::test]
async fn a_call_carries_the_facts_it_kept_and_null_for_the_ones_it_did_not() {
    use siphon_pbx_core::calls::{CallDetails, CallRecord, EndedBy};
    use siphon_pbx_flow::executor::{BotReport, VoiceBotVisit};
    use siphon_pbx_flow::model::FlowDirection;

    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut app) = onboard(&test).await;
    let tenant = tenant_of(&test, "office.test").await;
    let at: jiff::Timestamp = "2026-09-16T15:28:00Z".parse().expect("timestamp");
    let answered: jiff::Timestamp = "2026-09-16T15:28:02Z".parse().expect("timestamp");
    let record = |sip_call_id: &str, details: CallDetails| CallRecord {
        details,
        tenant: tenant.clone(),
        sip_call_id: sip_call_id.to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: None,
        flow_id: None,
        flow_version: 0,
        started_at: at,
        ended_at: answered,
        final_code: Some(200),
        outcome: siphon_pbx_flow::executor::Outcome::HungUp {
            node: siphon_pbx_flow::ids::NodeId::from("bye"),
        },
        trace: Vec::new(),
        legs: Vec::new(),
    };
    let node = siphon_pbx_core::instances::NodeId::default();
    siphon_pbx_core::calls::record(
        &test.database,
        &node,
        &record(
            "kept@example.invalid",
            CallDetails {
                answered_at: Some(answered),
                ended_by: Some(EndedBy::BridgedParty),
                direction: Some(FlowDirection::Inbound),
                caller_withheld: Some(false),
                inbound_trunk: None,
                voice_bots: vec![VoiceBotVisit {
                    bot: siphon_pbx_flow::ids::VoiceBotId::from("front-desk"),
                    report: Some(BotReport::Transferred {
                        to: "support".to_owned(),
                        mode: "cold".to_owned(),
                    }),
                }],
            },
        ),
    )
    .await
    .expect("record");
    let listed = app.get("/api/v1/calls?call_id=kept@example.invalid").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let call = &listed.body[0];
    assert_eq!(call["answered_at"], json!("2026-09-16T15:28:02Z"));
    assert_eq!(call["ended_by"], json!("bridged_party"));
    assert_eq!(call["direction"], json!("inbound"));
    assert_eq!(call["caller_withheld"], json!(false));
    assert_eq!(call["trunk_id"], json!(null));
    assert_eq!(
        call["voice_bots"],
        json!([{
            "id": "front-desk",
            "name": null,
            "report": { "kind": "transferred", "to": "support", "mode": "cold" },
        }])
    );

    // The control: a row an older release wrote has none of them, and says so with nulls rather than with
    // values that would read as facts.
    let connection = test.database.get().await.expect("connection");
    connection
        .execute(
            "INSERT INTO calls (tenant_id, sip_call_id, dialled_number, caller_number, caller_name,
                                flow_version, started_at, ended_at, outcome, trace)
             VALUES ($1::text::uuid, 'older@example.invalid', '+15550100', '', '', 0, now(), now(),
                     '{\"outcome\":\"caller_hung_up\"}'::jsonb, '[]'::jsonb)",
            &[&tenant.as_str()],
        )
        .await
        .expect("an older release's row");
    drop(connection);
    let listed = app.get("/api/v1/calls?call_id=older@example.invalid").await;
    let call = &listed.body[0];
    for field in [
        "answered_at",
        "ended_by",
        "direction",
        "caller_withheld",
        "voice_bots",
    ] {
        assert_eq!(call[field], json!(null), "{field}: {call}");
    }
    test.finish().await.expect("cleanup");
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
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: tenant_of(&test, "office.test").await,
            sip_call_id: "e2e-480-1@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: Some(siphon_pbx_core::FlowId::new(flow_id.clone())),
            flow_version: 1,
            started_at: at,
            ended_at: at,
            final_code: Some(480),
            outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                node: siphon_pbx_flow::ids::NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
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
async fn a_calls_legs_reach_the_console_with_the_call_each_under_its_own_call_id() {
    // The console reads a call's legs from the call it already has, so they have to be on the call log's
    // own response: the operator opens a call and every leg it placed is there to look at.
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut app) = onboard(&test).await;
    // An hour ago, not a fixed date: the list read at the end of this test asks for the last 24 hours, so a
    // literal timestamp silently falls out of that window as the calendar moves on and the test then fails
    // for the passage of time rather than for anything in the code. Whole seconds, because Postgres keeps
    // microseconds and the legs are compared against this value after a round trip through it.
    let at: jiff::Timestamp = jiff::Timestamp::now()
        .round(jiff::Unit::Second)
        .expect("whole seconds")
        .checked_sub(jiff::SignedDuration::from_hours(1))
        .expect("an hour ago is in range");
    let at_text = at.to_string();
    let leg = |number: &str, outcome: siphon_pbx_core::calls::LegOutcome, code: u16| {
        siphon_pbx_core::calls::LegRecord {
            leg_id: format!("leg-{number}"),
            sip_call_id: format!("b2b-{number}@example.invalid"),
            target: format!("sip:{number}@192.0.2.10:5060"),
            aor: Some(format!("sip:{number}@office.test")),
            extension_number: Some(number.to_owned()),
            started_at: at,
            ended: Some(siphon_pbx_core::calls::LegEnd {
                outcome,
                code: Some(code),
                reason: Some("Request Terminated".to_owned()),
                at,
            }),
        }
    };
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: tenant_of(&test, "office.test").await,
            sip_call_id: "e2e-legs-1@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::Answered {
                by: siphon_pbx_flow::ids::ExtensionId::from("202"),
            },
            trace: Vec::new(),
            legs: vec![
                leg("201", siphon_pbx_core::calls::LegOutcome::Cancelled, 487),
                leg("202", siphon_pbx_core::calls::LegOutcome::Answered, 200),
            ],
        },
    )
    .await
    .expect("record");

    let found = app
        .get("/api/v1/calls?call_id=e2e-legs-1%40example.invalid")
        .await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(
        found.body[0]["legs"],
        json!([
            {
                "leg_id": "leg-201",
                "sip_call_id": "b2b-201@example.invalid",
                "target": "sip:201@192.0.2.10:5060",
                "aor": "sip:201@office.test",
                "extension_number": "201",
                "outcome": "cancelled",
                "code": 487,
                "reason": "Request Terminated",
                "started_at": at_text,
                "ended_at": at_text,
            },
            {
                "leg_id": "leg-202",
                "sip_call_id": "b2b-202@example.invalid",
                "target": "sip:202@192.0.2.10:5060",
                "aor": "sip:202@office.test",
                "extension_number": "202",
                "outcome": "answered",
                "code": 200,
                "reason": "Request Terminated",
                "started_at": at_text,
                "ended_at": at_text,
            },
        ]),
        "{}",
        found.body
    );
    // And on the list, which is where the console gets the call from in the first place.
    let listed = app.get("/api/v1/calls?hours=24&limit=10").await;
    assert_eq!(listed.body[0]["legs"].as_array().map(Vec::len), Some(2));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_call_log_lists_an_organisations_own_calls_over_a_window_of_hours() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    let created = office
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let flow_id = created.body["id"].as_str().expect("flow id").to_owned();
    let tenant = tenant_of(&test, "office.test").await;
    let now = jiff::Timestamp::now();
    for (sip_call_id, minutes_ago) in [
        ("this-morning@example.invalid", 120),
        ("recent@example.invalid", 1),
        ("yesterday@example.invalid", 30 * 60),
    ] {
        let started_at = now
            .checked_sub(jiff::SignedDuration::from_mins(minutes_ago))
            .expect("in range");
        siphon_pbx_core::calls::record(
            &test.database,
            &siphon_pbx_core::instances::NodeId::default(),
            &siphon_pbx_core::calls::CallRecord {
                details: Default::default(),
                tenant: tenant.clone(),
                sip_call_id: sip_call_id.to_owned(),
                dialled_number: "+15550100".to_owned(),
                caller_number: "+15550142".to_owned(),
                caller_name: "Test Caller".to_owned(),
                caller_extension: None,
                flow_id: Some(siphon_pbx_core::FlowId::new(flow_id.clone())),
                flow_version: 1,
                started_at,
                ended_at: started_at,
                final_code: Some(480),
                outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                    node: siphon_pbx_flow::ids::NodeId::from("bye"),
                },
                trace: Vec::new(),
                legs: Vec::new(),
            },
        )
        .await
        .expect("record");
    }

    let listed = |body: &Value| -> Vec<String> {
        body.as_array()
            .expect("a list")
            .iter()
            .map(|call| call["sip_call_id"].as_str().expect("a Call-ID").to_owned())
            .collect()
    };
    // The last day when nothing says otherwise, newest first, under the flow's name.
    let day = office.get("/api/v1/calls").await;
    assert_eq!(day.status, StatusCode::OK, "{}", day.body);
    assert_eq!(
        listed(&day.body),
        ["recent@example.invalid", "this-morning@example.invalid"]
    );
    assert_eq!(day.body[0]["flow_id"], flow_id.as_str());
    assert_eq!(day.body[0]["flow_name"], "Main line");
    assert_eq!(day.body[0]["outcome"]["outcome"], "hung_up");
    assert_eq!(
        listed(&office.get("/api/v1/calls?hours=48").await.body),
        [
            "recent@example.invalid",
            "this-morning@example.invalid",
            "yesterday@example.invalid"
        ]
    );
    assert_eq!(
        listed(&office.get("/api/v1/calls?hours=48&limit=1").await.body),
        ["recent@example.invalid"]
    );

    // A Call-ID still names one call, whenever it was.
    let named = office
        .get("/api/v1/calls?call_id=yesterday%40example.invalid")
        .await;
    assert_eq!(named.status, StatusCode::OK, "{}", named.body);
    assert_eq!(listed(&named.body), ["yesterday@example.invalid"]);

    // Another organisation lists none of them, however far back it looks, and finds none by Call-ID.
    let theirs = other.get("/api/v1/calls?hours=744&limit=500").await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    assert_eq!(theirs.body, json!([]));
    assert_eq!(
        other
            .get("/api/v1/calls?call_id=recent%40example.invalid")
            .await
            .body,
        json!([])
    );

    // A window or a page out of bounds is refused, and so is a window next to a Call-ID.
    for query in [
        "hours=0",
        "hours=-1",
        "hours=745",
        "limit=0",
        "limit=501",
        "call_id=recent%40example.invalid&hours=24",
        "call_id=recent%40example.invalid&limit=1",
    ] {
        let refused = office.get(&format!("/api/v1/calls?{query}")).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{query}: {}",
            refused.body
        );
    }
    assert_eq!(
        office.get("/api/v1/calls?hours=soon").await.status,
        StatusCode::BAD_REQUEST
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
            attribution: None,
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
            .get("/api/v1/captures/exchange?id=office-call%40192.0.2.10")
            .await
            .status,
        StatusCode::OK
    );
    for path in [
        "/api/v1/captures/exchange?id=office-call%40192.0.2.10",
        "/api/v1/captures/exchange.pcap?id=office-call%40192.0.2.10",
    ] {
        assert_eq!(
            other_office.get(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_extension_and_a_trunk_each_trace_the_sip_that_named_them_and_nobody_elses() {
    use siphon_pbx_core::capture::{self, attribution};

    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    assert_eq!(
        operator
            .json(
                "PUT",
                &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
                json!({ "sip_domain": "phones.office.test" }),
            )
            .await
            .status,
        StatusCode::OK
    );
    let created = office
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Carrier", &["203.0.113.0/24"]),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let trunk_id = created.body["id"].as_str().expect("an id").to_owned();

    // A second organisation with an extension of the same number, so the peer traces can be shown to
    // keep to their own even where the number is not what tells them apart.
    let (mut other, _other_id) =
        onboard_other(&mut operator, "other.test", "them@example.com").await;
    assert_eq!(
        other
            .json(
                "POST",
                "/api/v1/extensions",
                json!({ "number": "202", "name": "Their Reception", "voicemail": false }),
            )
            .await
            .status,
        StatusCode::CREATED
    );

    let database = &test.database;
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");
    let peers = attribution::directory(database).await.expect("the peers");
    let packet = |call_id: &str, from: &str, to: &str, message: String| {
        let first_line = message
            .lines()
            .next()
            .expect("a first line")
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        let mut packet = capture::Packet {
            captured_at: now,
            call_id: call_id.to_owned(),
            protocol: 1,
            transport: 17,
            source_address: from.to_owned(),
            source_port: 5060,
            destination_address: to.to_owned(),
            destination_port: 5060,
            capture_id: 2001,
            node: Some("siphon-sip".to_owned()),
            summary: Some(first_line),
            payload: message.into_bytes(),
            attribution: None,
        };
        packet.attribute(&peers);
        packet
    };
    capture::store(
        database,
        &[
            packet(
                "phone-register",
                "192.0.2.50",
                "192.0.2.1",
                "REGISTER sip:phones.office.test:5061 SIP/2.0\r\n\
                 From: \"202\" <sip:202@phones.office.test:5061>;tag=1\r\n\
                 To: \"202\" <sip:202@phones.office.test:5061>\r\n\r\n"
                    .to_owned(),
            ),
            packet(
                "carrier-keepalive",
                "203.0.113.7",
                "192.0.2.1",
                "OPTIONS sip:pbx@192.0.2.1:5060 SIP/2.0\r\n\
                 From: <sip:carrier@203.0.113.7>;tag=1\r\n\
                 To: <sip:pbx@192.0.2.1>\r\n\r\n"
                    .to_owned(),
            ),
            packet(
                "scan",
                "192.0.2.200",
                "192.0.2.1",
                "OPTIONS sip:100@192.0.2.1 SIP/2.0\r\n\
                 From: <sip:100@192.0.2.1>;tag=1\r\n\
                 To: <sip:100@192.0.2.1>\r\n\r\n"
                    .to_owned(),
            ),
        ],
    )
    .await
    .expect("store");

    let ids = |body: &Value| -> Vec<String> {
        body.as_array()
            .expect("a list")
            .iter()
            .map(|exchange| exchange["call_id"].as_str().expect("an id").to_owned())
            .collect()
    };

    // The extension's own trace: its registration, named as a registration and not as a call.
    let registrations = office.get("/api/v1/captures/extension?number=202").await;
    assert_eq!(
        registrations.status,
        StatusCode::OK,
        "{}",
        registrations.body
    );
    assert_eq!(ids(&registrations.body), vec!["phone-register".to_owned()]);
    let listed = &registrations.body[0];
    assert_eq!(listed["kind"], "registration");
    assert_eq!(listed["method"], "REGISTER");
    assert_eq!(listed["attributed"]["extension"]["id"], "202");
    assert_eq!(listed["attributed"]["extension"]["name"], "Sam Carter");
    assert_eq!(listed["attributed"]["by_flow"], false);

    // The trunk's own trace: the carrier's keepalive, by the network the trunk declared.
    let keepalives = office
        .get(&format!("/api/v1/captures/trunk?id={trunk_id}"))
        .await;
    assert_eq!(keepalives.status, StatusCode::OK, "{}", keepalives.body);
    assert_eq!(ids(&keepalives.body), vec!["carrier-keepalive".to_owned()]);
    assert_eq!(keepalives.body[0]["kind"], "keepalive");
    assert_eq!(keepalives.body[0]["attributed"]["trunk"]["name"], "Carrier");

    // A kind can be asked for on a peer's trace too.
    assert!(
        office
            .get("/api/v1/captures/extension?number=202&kind=call")
            .await
            .body
            .as_array()
            .expect("a list")
            .is_empty()
    );

    // The organisation's own list holds both and not the scan, and the scan is not readable by it.
    assert_eq!(
        {
            let mut listed = ids(&office.get("/api/v1/captures").await.body);
            listed.sort();
            listed
        },
        vec!["carrier-keepalive".to_owned(), "phone-register".to_owned()],
        "the list keeps every kind until one is asked for, and the scan is nobody's"
    );
    assert_eq!(
        office.get("/api/v1/captures/exchange?id=scan").await.status,
        StatusCode::NOT_FOUND
    );

    // A peer the organisation does not have is not found, so nothing says whether another organisation
    // has it. The second organisation reads nothing of the first's, by extension number or by trunk.
    for path in [
        "/api/v1/captures/extension?number=999",
        "/api/v1/captures/trunk?id=not-a-uuid",
        "/api/v1/captures/trunk?id=8f14e45f-ceea-467a-9d2a-1b2c3d4e5f60",
    ] {
        assert_eq!(
            office.get(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    assert_eq!(
        other
            .get(&format!("/api/v1/captures/trunk?id={trunk_id}"))
            .await
            .status,
        StatusCode::NOT_FOUND,
        "another organisation's trunk is not theirs to trace"
    );
    // 202 exists in both organisations, so this one answers — with nothing, since none of the captured
    // traffic named theirs.
    let theirs = other.get("/api/v1/captures/extension?number=202").await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    assert!(
        theirs.body.as_array().expect("a list").is_empty(),
        "the same extension number under another SIP domain is a different extension"
    );
    assert!(
        other
            .get("/api/v1/captures")
            .await
            .body
            .as_array()
            .expect("a list")
            .is_empty()
    );

    // The operator sees all three, and says outright that the scan is nobody's.
    let everything = operator.get("/api/v1/operator/captures").await;
    assert_eq!(everything.status, StatusCode::OK, "{}", everything.body);
    assert_eq!(everything.body.as_array().expect("a list").len(), 3);
    let scan = everything
        .body
        .as_array()
        .expect("a list")
        .iter()
        .find(|exchange| exchange["call_id"] == "scan")
        .expect("the scan");
    assert_eq!(scan["attributed"], Value::Null);
    assert_eq!(scan["kind"], "keepalive");

    // The peer traces are the organisation's own endpoints, not the operator's.
    for path in [
        "/api/v1/captures/extension?number=202",
        &format!("/api/v1/captures/trunk?id={trunk_id}"),
    ] {
        assert_eq!(
            operator.get(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    test.finish().await.expect("cleanup");
}

const OTHER_PASSWORD: &str = "another horse battery staple";

/// As a signed-in operator: onboard Other Office on `hostname`, its administrator invited as `email`
/// with [`OTHER_PASSWORD`] and no extensions. A browser signed in there, and the organisation's id.
async fn onboard_other(operator: &mut App, hostname: &str, email: &str) -> (App, String) {
    let (id, link) = create_organisation(operator, "Other Office", hostname, email).await;
    let mut other = operator.at(hostname);
    let mut setup = organisation_setup(&invite_token(&link));
    setup["setup"]["organisation"]["name"] = json!("Other Office");
    setup["setup"]["administrator"]["password"] = json!(OTHER_PASSWORD);
    setup["setup"]["extensions"] = Value::Null;
    let accepted = other.json("POST", "/api/v1/setup", setup).await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.body);
    (other, id)
}

/// A flow whose live version answers +15550100 by hanging up.
fn closed_line() -> Value {
    json!({
        "name": "Main line",
        "nodes": [
            { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550100"] } },
            { "id": "bye", "position": { "x": 200, "y": 0 }, "block": { "type": "hang_up" } }
        ],
        "edges": [ { "from": "inbound", "port": "next", "to": "bye" } ]
    })
}

/// Create and publish [`closed_line`]; its id.
async fn publish_closed_line(app: &mut App) -> String {
    let created = app
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().expect("id").to_owned();
    let saved = app
        .json(
            "PUT",
            &format!("/api/v1/flows/{id}/draft"),
            json!({ "revision": 1, "flow": closed_line() }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let published = app
        .json(
            "POST",
            &format!("/api/v1/flows/{id}/publish"),
            json!({ "revision": 2 }),
        )
        .await;
    assert_eq!(published.body["result"], "published", "{}", published.body);
    id
}

/// A flow answering +15550100 whose override block branches on `toggle`, both ways to a hang-up.
fn override_line(toggle: &str) -> Value {
    json!({
        "name": "Main line",
        "nodes": [
            { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550100"] } },
            { "id": "night", "position": { "x": 200, "y": 0 }, "block": { "type": "override", "toggle": toggle } },
            { "id": "bye", "position": { "x": 400, "y": 0 }, "block": { "type": "hang_up" } }
        ],
        "edges": [
            { "from": "inbound", "port": "next", "to": "night" },
            { "from": "night", "port": "normal", "to": "bye" },
            { "from": "night", "port": "override", "to": "bye" }
        ]
    })
}

#[tokio::test]
async fn a_feature_code_is_claimed_changed_and_given_up_and_is_never_another_organisations() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    let toggle = office
        .json(
            "POST",
            "/api/v1/toggles",
            json!({ "name": "Night service", "on": false }),
        )
        .await
        .body["id"]
        .as_str()
        .expect("id")
        .to_owned();

    let created = office
        .json(
            "POST",
            "/api/v1/feature-codes",
            json!({
                "code": "*72",
                "name": "Night service on",
                "action": { "kind": "set_toggle", "toggle": toggle, "state": "on" }
            }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["code"], "*72");
    assert_eq!(created.body["action"]["kind"], "set_toggle");
    assert_eq!(created.body["action"]["state"], "on");
    assert_eq!(created.body["confirmation"], json!(null));

    // A code that is not one is refused before anything is stored, naming what to do instead.
    let refused = office
        .json(
            "POST",
            "/api/v1/feature-codes",
            json!({
                "code": "72",
                "name": "Not a code",
                "action": { "kind": "set_toggle", "toggle": toggle, "state": "on" }
            }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    // The refusal says what to do rather than only that it was wrong, which is what an operator typing
    // into the form reads back.
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains('*') && message.contains('#')),
        "{}",
        refused.body
    );

    // Changed in place. The code carries a `*`, so the path has to be escaped — if it were not, this
    // call would reach a different route or none at all, which is why the client escapes it too.
    let changed = office
        .json(
            "PUT",
            "/api/v1/feature-codes/%2A72",
            json!({
                "code": "*72",
                "name": "Night service",
                "action": { "kind": "set_toggle", "toggle": toggle, "state": "flip" }
            }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["action"]["state"], "flip");

    // The organisation's own list shows it, and the other organisation's shows nothing: a code is its
    // organisation's, which is the whole reason it is not stored as a flow number.
    let listed = office.get("/api/v1/feature-codes").await;
    assert_eq!(listed.body.as_array().expect("a list").len(), 1);
    assert_eq!(listed.body[0]["code"], "*72");
    assert_eq!(other.get("/api/v1/feature-codes").await.body, json!([]));

    // And the other organisation cannot reach this one's by its code either.
    let strangers = other
        .json(
            "PUT",
            "/api/v1/feature-codes/%2A72",
            json!({
                "code": "*72",
                "name": "Theirs now",
                "action": { "kind": "set_toggle", "toggle": toggle, "state": "on" }
            }),
        )
        .await;
    assert_eq!(
        strangers.status,
        StatusCode::NOT_FOUND,
        "{}",
        strangers.body
    );

    // Claiming it is in the organisation's own audit log, under the code rather than under a name, so a
    // code that was claimed and given up again is still legible afterwards.
    let log = office.get("/api/v1/audit").await;
    assert!(
        log.body
            .as_array()
            .expect("a log")
            .iter()
            .any(|entry| entry["action"] == "feature-code.created" && entry["subject"] == "*72"),
        "{}",
        log.body
    );

    let gone = office.delete("/api/v1/feature-codes/%2A72").await;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(office.get("/api/v1/feature-codes").await.body, json!([]));

    // The override it flipped is left exactly as it was: giving up a code is not deleting a switch.
    assert_eq!(
        office.get("/api/v1/toggles").await.body[0]["name"],
        "Night service"
    );
    test.finish().await.expect("cleanup");
}

/// A pickup code is claimed with no settings of its own, and cannot carry a confirmation prompt.
///
/// **The pair is the test.** "A pickup code with a prompt is refused" would pass against an API that
/// refused every prompt, so the same prompt on a code that *does* something and hangs up is accepted
/// beside it — and a pickup code with no prompt is accepted too, so the refusal is about the
/// combination rather than about either half.
#[tokio::test]
async fn a_pickup_code_carries_no_settings_and_cannot_announce_anything() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    let toggle = office
        .json(
            "POST",
            "/api/v1/toggles",
            json!({ "name": "Night service", "on": false }),
        )
        .await
        .body["id"]
        .as_str()
        .expect("id")
        .to_owned();
    let upload = office
        .builder("POST", "/api/v1/prompts?name=Closed")
        .header(header::CONTENT_TYPE, "audio/wav")
        .body(Body::from(wav()))
        .unwrap();
    let uploaded = office.send(upload).await;
    assert_eq!(uploaded.status, StatusCode::CREATED, "{}", uploaded.body);
    let prompt = uploaded.body["id"].as_str().expect("id").to_owned();

    let created = office
        .json(
            "POST",
            "/api/v1/feature-codes",
            json!({ "code": "*8", "name": "Pick up", "action": { "kind": "pick_up" } }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["action"]["kind"], "pick_up");
    // No toggle and no state: whose call a pickup takes comes from the digits dialled after the code,
    // so there is nothing about it to store. A field here would be one nothing reads.
    assert_eq!(created.body["action"]["toggle"], json!(null));
    assert_eq!(created.body["action"]["state"], json!(null));
    assert_eq!(created.body["confirmation"], json!(null));

    let announcing = office
        .json(
            "POST",
            "/api/v1/feature-codes",
            json!({
                "code": "#8",
                "name": "Pick up and say so",
                "confirmation": prompt,
                "action": { "kind": "pick_up" }
            }),
        )
        .await;
    assert_eq!(
        announcing.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        announcing.body
    );
    // The refusal says why rather than only that it was wrong, which is what the form reads back.
    assert!(
        announcing.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("joins the two people")),
        "{}",
        announcing.body
    );

    // The control: the same prompt on a code that does something and hangs up is accepted.
    let allowed = office
        .json(
            "POST",
            "/api/v1/feature-codes",
            json!({
                "code": "*72",
                "name": "Night service on",
                "confirmation": prompt,
                "action": { "kind": "set_toggle", "toggle": toggle, "state": "on" }
            }),
        )
        .await;
    assert_eq!(allowed.status, StatusCode::CREATED, "{}", allowed.body);
    assert_eq!(allowed.body["confirmation"], json!(prompt));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn every_toggle_names_the_flows_of_its_own_organisation_that_use_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    let created = office
        .json(
            "POST",
            "/api/v1/toggles",
            json!({ "name": "Night service", "on": false }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["used_in"], json!([]));
    let toggle = created.body["id"].as_str().expect("id").to_owned();

    let flow = office
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await
        .body["id"]
        .as_str()
        .expect("flow id")
        .to_owned();
    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow}/draft"),
            json!({ "revision": 1, "flow": override_line(&toggle) }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        office.get("/api/v1/toggles").await.body[0]["used_in"],
        json!([{ "flow_id": flow, "flow": "Main line", "draft": true, "live": false }])
    );

    // Published, the live version uses it too, and flipping it answers with the same uses.
    let published = office
        .json(
            "POST",
            &format!("/api/v1/flows/{flow}/publish"),
            json!({ "revision": 2 }),
        )
        .await;
    assert_eq!(published.body["result"], "published", "{}", published.body);
    let flipped = office
        .json(
            "PUT",
            &format!("/api/v1/toggles/{toggle}"),
            json!({ "name": "Night service", "on": true }),
        )
        .await;
    assert_eq!(flipped.status, StatusCode::OK, "{}", flipped.body);
    assert_eq!(flipped.body["on"], true);
    assert_eq!(
        flipped.body["used_in"],
        json!([{ "flow_id": flow, "flow": "Main line", "draft": true, "live": true }])
    );
    let log = office.get("/api/v1/audit?limit=1").await;
    assert_eq!(log.body[0]["action"], "toggle.updated", "{}", log.body);
    assert_eq!(log.body[0]["subject"], "Night service");

    // Another organisation's draft may name the office's toggle: the office never sees that flow, and
    // the other organisation never sees the toggle.
    let theirs = other
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await
        .body["id"]
        .as_str()
        .expect("flow id")
        .to_owned();
    let saved = other
        .json(
            "PUT",
            &format!("/api/v1/flows/{theirs}/draft"),
            json!({ "revision": 1, "flow": override_line(&toggle) }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(other.get("/api/v1/toggles").await.body, json!([]));

    // The office's draft moves on without it; its live version still uses it, so it stays.
    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow}/draft"),
            json!({ "revision": 2, "flow": closed_line() }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        office.get("/api/v1/toggles").await.body[0]["used_in"],
        json!([{ "flow_id": flow, "flow": "Main line", "draft": false, "live": true }])
    );
    let refused = office.delete(&format!("/api/v1/toggles/{toggle}")).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(
        refused.body["error"]["message"],
        "the toggle is still used by the live version of flow \u{201c}Main line\u{201d}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn one_address_signs_in_to_a_different_account_on_each_organisations_hostname() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // The office's administrator is invited to a second organisation with the same address.
    onboard_other(&mut operator, "other.test", "admin@example.com").await;

    for (host, password, organisation, extensions) in [
        ("office.test", PASSWORD, "Example Office", 3),
        ("other.test", OTHER_PASSWORD, "Other Office", 0),
    ] {
        let mut browser = operator.at(host);
        let signed_in = browser
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "admin@example.com", "password": password }),
            )
            .await;
        assert_eq!(
            signed_in.status,
            StatusCode::OK,
            "{host}: {}",
            signed_in.body
        );
        assert_eq!(
            signed_in.body["organisation"]["name"], organisation,
            "{host}"
        );
        assert_eq!(
            browser
                .get("/api/v1/extensions")
                .await
                .body
                .as_array()
                .expect("list")
                .len(),
            extensions,
            "{host}"
        );
    }
    // Each organisation's password works on that organisation's hostname only.
    for (host, password) in [("office.test", OTHER_PASSWORD), ("other.test", PASSWORD)] {
        assert_eq!(
            operator
                .at(host)
                .json(
                    "POST",
                    "/api/v1/session",
                    json!({ "email": "admin@example.com", "password": password }),
                )
                .await
                .status,
            StatusCode::UNAUTHORIZED,
            "{host}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hostname_taken_away_ends_its_sessions_there_but_not_the_calls_to_its_numbers() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let office_path = format!("/api/v1/operator/organisations/{office_id}");
    let (_other, other_id) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let flow_id = publish_closed_line(&mut office).await;

    // The office signs in on a second hostname, which the operator then moves to the other
    // organisation: the office's session is no session of the organisation the hostname serves now.
    assert_eq!(
        operator
            .json(
                "POST",
                &format!("{office_path}/hostnames"),
                json!({ "hostname": "shared.test" }),
            )
            .await
            .status,
        StatusCode::CREATED
    );
    let mut shared = operator.at("shared.test");
    assert_eq!(
        shared
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "admin@example.com", "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        shared.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );
    assert_eq!(
        operator
            .delete(&format!("{office_path}/hostnames/shared.test"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        operator
            .json(
                "POST",
                &format!("/api/v1/operator/organisations/{other_id}/hostnames"),
                json!({ "hostname": "shared.test" }),
            )
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        shared.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );

    // Without its last hostname the office's API is served nowhere, while its number still leads
    // to its flow.
    assert_eq!(
        operator
            .delete(&format!("{office_path}/hostnames/office.test"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let gone = office.get("/api/v1/extensions").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
    assert_eq!(gone.body["error"]["code"], "unknown_site");
    let live = siphon_pbx_core::flows::live_for_number(&test.database, "+15550100")
        .await
        .expect("lookup")
        .expect("the number still leads to a flow");
    assert_eq!(live.tenant, office_id);
    assert_eq!(live.flow_id.as_str(), flow_id);
    // Given its hostname back, the office's session works there again.
    assert_eq!(
        operator
            .json(
                "POST",
                &format!("{office_path}/hostnames"),
                json!({ "hostname": "office.test" }),
            )
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        office.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn voicemail_audio_and_deletion_require_the_mailbox_owners_session() {
    use siphon_pbx_core::voicemail;
    use siphon_pbx_flow::ids::MailboxId;
    let test = TestDatabase::migrated().await.unwrap();
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let mailbox = office
        .json("POST", "/api/v1/mailboxes", json!({"name":"Inbox"}))
        .await;
    assert_eq!(mailbox.status, StatusCode::CREATED);
    let id = mailbox.body["id"].as_str().unwrap();
    let tenant = tenant_of(&test, "office.test").await;
    voicemail::save(
        &test.database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &MailboxId::from(id),
            key: "api-recording",
            sip_call_id: "test@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(),
    )
    .await
    .unwrap();
    let path = format!("/api/v1/mailboxes/{id}/messages");
    let list = office.get(&path).await;
    assert_eq!(list.status, StatusCode::OK);
    let message = list.body[0]["id"].as_str().unwrap();
    let audio_path = format!("{path}/{message}/audio");
    let audio = office
        .router
        .clone()
        .oneshot(connected(
            office
                .builder("GET", &audio_path)
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(audio.status(), StatusCode::OK);
    assert_eq!(audio.headers()[header::CONTENT_TYPE], "audio/wav");
    assert_eq!(audio.headers()[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(
        to_bytes(audio.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .as_ref(),
        wav()
    );
    assert_eq!(other.get(&path).await.status, StatusCode::NOT_FOUND);
    assert_eq!(other.get(&audio_path).await.status, StatusCode::NOT_FOUND);
    let message_path = format!("{path}/{message}");
    assert_eq!(
        other
            .json("DELETE", &message_path, Value::Null)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let anonymous = office.at("office.test");
    let reply = anonymous
        .router
        .clone()
        .oneshot(connected(
            anonymous
                .builder("GET", &audio_path)
                .body(Body::empty())
                .unwrap(),
        ))
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        office
            .json("DELETE", &message_path, Value::Null)
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(office.get(&audio_path).await.status, StatusCode::NOT_FOUND);
    test.finish().await.unwrap();
}

#[tokio::test]
async fn another_organisation_finds_none_of_the_offices_configuration_by_its_ids() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    // The office's configuration: one of everything that has an id. None of it names anything else,
    // so a request about it can only fail because the thing is not the requester's.
    let upload = office
        .builder("POST", "/api/v1/prompts?name=Greeting")
        .header(header::CONTENT_TYPE, "audio/wav")
        .body(Body::from(wav()))
        .unwrap();
    let prompt = office.send(upload).await.body["id"]
        .as_str()
        .expect("prompt id")
        .to_owned();
    let mailbox_settings =
        json!({ "name": "Reception", "greeting": null, "max_message_secs": null });
    let mailbox = office
        .json("POST", "/api/v1/mailboxes", mailbox_settings.clone())
        .await
        .body["id"]
        .as_str()
        .expect("mailbox id")
        .to_owned();
    let schedule_document = json!({ "name": "Office hours", "time_zone": "Europe/Amsterdam",
        "weekly": [ { "days": ["mon"], "start": "08:30", "end": "17:30" } ] });
    let schedule = office
        .json("POST", "/api/v1/schedules", schedule_document.clone())
        .await
        .body["id"]
        .as_str()
        .expect("schedule id")
        .to_owned();
    let toggle = office
        .json(
            "POST",
            "/api/v1/toggles",
            json!({ "name": "Closed", "on": false }),
        )
        .await
        .body["id"]
        .as_str()
        .expect("toggle id")
        .to_owned();
    let queue_document = json!({
        "name": "Sales", "strategy": "ring_all", "max_wait_secs": 300, "join_when_empty": true,
        "leave_when_empty": false, "hold_music": null, "announcements": null, "agent_ring_secs": 20,
        "agent_retry_secs": 5, "wrap_up_secs": 0, "members": []
    });
    let queue = office
        .json("POST", "/api/v1/queues", queue_document.clone())
        .await
        .body["id"]
        .as_str()
        .expect("queue id")
        .to_owned();
    let flow = publish_closed_line(&mut office).await;

    let requests: Vec<(&str, String, Option<Value>)> = vec![
        ("GET", format!("/api/v1/flows/{flow}"), None),
        (
            "PUT",
            format!("/api/v1/flows/{flow}/draft"),
            Some(json!({ "revision": 2, "flow": closed_line() })),
        ),
        (
            "POST",
            format!("/api/v1/flows/{flow}/publish"),
            Some(json!({ "revision": 2 })),
        ),
        ("GET", format!("/api/v1/flows/{flow}/versions"), None),
        ("GET", format!("/api/v1/flows/{flow}/versions/1"), None),
        (
            "POST",
            format!("/api/v1/flows/{flow}/versions/1/live"),
            None,
        ),
        ("DELETE", format!("/api/v1/flows/{flow}"), None),
        (
            "PUT",
            format!("/api/v1/prompts/{prompt}"),
            Some(json!({ "name": "Taken" })),
        ),
        ("GET", format!("/api/v1/prompts/{prompt}/audio"), None),
        ("DELETE", format!("/api/v1/prompts/{prompt}"), None),
        (
            "PUT",
            format!("/api/v1/mailboxes/{mailbox}"),
            Some(json!({ "name": "Taken", "greeting": null, "max_message_secs": null })),
        ),
        ("DELETE", format!("/api/v1/mailboxes/{mailbox}"), None),
        ("GET", format!("/api/v1/schedules/{schedule}"), None),
        (
            "PUT",
            format!("/api/v1/schedules/{schedule}"),
            Some(schedule_document.clone()),
        ),
        ("GET", format!("/api/v1/schedules/{schedule}/status"), None),
        (
            "PUT",
            format!("/api/v1/schedules/{schedule}/override"),
            Some(json!({ "forced": "outside", "reset": "manual" })),
        ),
        (
            "DELETE",
            format!("/api/v1/schedules/{schedule}/override"),
            None,
        ),
        ("DELETE", format!("/api/v1/schedules/{schedule}"), None),
        (
            "PUT",
            format!("/api/v1/toggles/{toggle}"),
            Some(json!({ "name": "Taken", "on": true })),
        ),
        ("DELETE", format!("/api/v1/toggles/{toggle}"), None),
        ("GET", format!("/api/v1/queues/{queue}"), None),
        (
            "PUT",
            format!("/api/v1/queues/{queue}"),
            Some(queue_document.clone()),
        ),
        ("DELETE", format!("/api/v1/queues/{queue}"), None),
        (
            "PUT",
            "/api/v1/extensions/201".to_owned(),
            Some(json!({ "name": "Taken" })),
        ),
        ("DELETE", "/api/v1/extensions/201".to_owned(), None),
    ];
    for (method, path, body) in requests {
        let reply = match (method, body) {
            ("GET", _) => other.get(&path).await,
            ("DELETE", _) => other.delete(&path).await,
            (_, body) => other.json(method, &path, body.unwrap_or(Value::Null)).await,
        };
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{method} {path}: {}",
            reply.body
        );
    }
    for list in [
        "/api/v1/flows",
        "/api/v1/prompts",
        "/api/v1/mailboxes",
        "/api/v1/schedules",
        "/api/v1/toggles",
        "/api/v1/queues",
        "/api/v1/extensions",
    ] {
        assert_eq!(other.get(list).await.body, json!([]), "{list}");
    }

    // And the office's configuration is as it was.
    let versions = office.get(&format!("/api/v1/flows/{flow}/versions")).await;
    assert_eq!(versions.body[0]["live"], true, "{}", versions.body);
    assert_eq!(
        office.get("/api/v1/prompts").await.body[0]["name"],
        "Greeting"
    );
    let mailboxes = office.get("/api/v1/mailboxes").await;
    assert!(
        mailboxes
            .body
            .as_array()
            .expect("list")
            .iter()
            .any(|entry| entry["name"] == "Reception"),
        "{}",
        mailboxes.body
    );
    assert_eq!(
        office
            .get(&format!("/api/v1/schedules/{schedule}"))
            .await
            .body["override"],
        Value::Null
    );
    let toggles = office.get("/api/v1/toggles").await;
    assert_eq!(toggles.body[0]["name"], "Closed");
    assert_eq!(toggles.body[0]["on"], false);
    assert_eq!(office.get("/api/v1/queues").await.body[0]["name"], "Sales");
    let extensions = office.get("/api/v1/extensions").await;
    assert_eq!(extensions.body.as_array().expect("list").len(), 3);
    assert_eq!(extensions.body[0]["name"], "Alex Morgan");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operator_reads_every_calls_capture_and_the_running_instances() {
    use siphon_pbx_core::capture;

    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let database = &test.database;
    let now = jiff::Timestamp::now();
    capture::ensure_partitions(database, now)
        .await
        .expect("partitions");
    let invite = |call_id: &str, line: &str| capture::Packet {
        captured_at: now,
        call_id: call_id.to_owned(),
        protocol: 1,
        transport: 17,
        source_address: "192.0.2.10".to_owned(),
        source_port: 5060,
        destination_address: "192.0.2.20".to_owned(),
        destination_port: 5060,
        capture_id: 2001,
        node: Some("siphon-sip".to_owned()),
        summary: Some(line.to_owned()),
        payload: format!("{line} SIP/2.0\r\n\r\n").into_bytes(),
        attribution: None,
    };
    // One call the office's flow took, and one nobody's flow took.
    capture::store(
        database,
        &[
            invite("office-call@192.0.2.10", "INVITE sip:+15550100@pbx.example"),
            invite("scan@198.51.100.7", "INVITE sip:+15550199@pbx.example"),
        ],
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

    let listed = operator.get("/api/v1/operator/captures").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let calls = listed.body.as_array().expect("a list");
    assert_eq!(calls.len(), 2);
    let attributed = |call_id: &str| {
        calls
            .iter()
            .find(|call| call["call_id"] == call_id)
            .expect("listed")["attributed"]
            .clone()
    };
    assert_eq!(
        attributed("office-call@192.0.2.10")["organisation"],
        "Example Office"
    );
    assert_eq!(attributed("office-call@192.0.2.10")["by_flow"], true);
    assert_eq!(attributed("scan@198.51.100.7"), Value::Null);
    // Both are calls, so asking for calls alone keeps both and asking for a registration keeps neither.
    assert_eq!(
        operator
            .get("/api/v1/operator/captures?kind=call")
            .await
            .body
            .as_array()
            .expect("a list")
            .len(),
        2
    );
    assert!(
        operator
            .get("/api/v1/operator/captures?kind=registration")
            .await
            .body
            .as_array()
            .expect("a list")
            .is_empty()
    );
    assert_eq!(
        operator
            .get("/api/v1/operator/captures?kind=nonsense")
            .await
            .status,
        StatusCode::BAD_REQUEST
    );

    let scan = operator
        .get("/api/v1/operator/captures/exchange?id=scan%40198.51.100.7")
        .await;
    assert_eq!(scan.status, StatusCode::OK, "{}", scan.body);
    assert_eq!(scan.body["packets"].as_array().expect("packets").len(), 1);
    assert_eq!(scan.body["attributed"], Value::Null);
    assert_eq!(
        operator
            .get("/api/v1/operator/captures/exchange?id=office-call%40192.0.2.10")
            .await
            .body["attributed"]["organisation"],
        "Example Office"
    );
    let pcap = operator
        .builder(
            "GET",
            "/api/v1/operator/captures/exchange.pcap?id=scan%40198.51.100.7",
        )
        .body(Body::empty())
        .unwrap();
    let response = operator
        .router
        .clone()
        // As the server always serves a request: with the address that connected, which every site's
        // address rules are decided by.
        .oneshot(connected(pcap))
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "application/vnd.tcpdump.pcap"
    );

    // An organisation sees neither the traffic nobody's flow took nor the operator's endpoints.
    assert_eq!(
        office
            .get("/api/v1/captures/exchange?id=scan%40198.51.100.7")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    for path in ["/api/v1/operator/captures", "/api/v1/operator/system"] {
        assert_eq!(
            office.get(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }

    // The running instances and the state of live calls, for the operator.
    siphon_pbx_core::instances::register(
        database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
    let system = operator.get("/api/v1/operator/system").await;
    assert_eq!(system.status, StatusCode::OK, "{}", system.body);
    assert_eq!(system.body["release"], "test");
    assert_eq!(
        system.body["schema_version"],
        siphon_pbx_core::migrate::latest_version()
    );
    assert_eq!(
        system.body["instances"]
            .as_array()
            .expect("instances")
            .len(),
        1
    );
    assert_eq!(
        system.body["live_calls"],
        json!({ "configured": false, "connected": false })
    );

    assert_eq!(
        operator.delete("/api/v1/operator/session").await.status,
        StatusCode::NO_CONTENT
    );
    for path in ["/api/v1/operator/captures", "/api/v1/operator/system"] {
        assert_eq!(
            operator.get(path).await.status,
            StatusCode::UNAUTHORIZED,
            "{path}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_extensions_phone_gets_a_password_shown_once_in_its_organisations_sip_domain() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let sip_domain = format!("/api/v1/operator/organisations/{office_id}/sip-domain");

    // No SIP domain, so no realm to make a password's digests for.
    let refused = office
        .json("POST", "/api/v1/extensions/201/credential", Value::Null)
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);

    // The operator gives the organisation its SIP domain, kept in one form; an IP address is not one,
    // and the organisation cannot set its own.
    let set = operator
        .json(
            "PUT",
            &sip_domain,
            json!({ "sip_domain": "Phones.Office.Test." }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["sip_domain"], "phones.office.test");
    assert_eq!(
        operator
            .json("PUT", &sip_domain, json!({ "sip_domain": "192.0.2.10" }))
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        office
            .json("PUT", &sip_domain, json!({ "sip_domain": "other.test" }))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let issued = office
        .json("POST", "/api/v1/extensions/201/credential", Value::Null)
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    assert_eq!(issued.cache_control.as_deref(), Some("no-store"));
    assert_eq!(issued.body["username"], "201");
    assert_eq!(issued.body["realm"], "phones.office.test");
    let password = issued.body["password"]
        .as_str()
        .expect("password")
        .to_owned();
    assert_eq!(password.len(), 24);

    // siphon-sip reads this password's digests, and the password is not shown again.
    let stored: String = test
        .database
        .get()
        .await
        .expect("connection")
        .query_one(
            "SELECT ha1_md5 FROM sip_credentials WHERE username = '201' AND realm = 'phones.office.test'",
            &[],
        )
        .await
        .expect("digests")
        .get(0);
    assert_eq!(
        stored,
        siphon_pbx_core::sip_credentials::ha1_md5("201", "phones.office.test", &password)
    );
    let listed = office.get("/api/v1/credentials").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body.as_array().expect("list").len(), 1);
    assert_eq!(listed.body[0]["number"], "201");
    assert_eq!(listed.body[0]["realm"], "phones.office.test");
    assert_eq!(listed.body[0]["current"], true);
    assert!(!listed.body.to_string().contains(&password));

    // Issuing again rotates it; an extension that does not exist has none; revoked, it is gone.
    let rotated = office
        .json("POST", "/api/v1/extensions/201/credential", Value::Null)
        .await;
    assert_eq!(rotated.status, StatusCode::CREATED, "{}", rotated.body);
    assert_ne!(rotated.body["password"], issued.body["password"]);
    assert_eq!(
        office
            .json("POST", "/api/v1/extensions/299/credential", Value::Null)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office
            .delete("/api/v1/extensions/201/credential")
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .delete("/api/v1/extensions/201/credential")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(office.get("/api/v1/credentials").await.body, json!([]));

    // The operator can take the SIP domain away again.
    let cleared = operator
        .json("PUT", &sip_domain, json!({ "sip_domain": null }))
        .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(cleared.body["sip_domain"], Value::Null);
    test.finish().await.expect("cleanup");
}

const TRUNK_PASSWORD: &str = "carrier secret for the office";
const NEW_TRUNK_PASSWORD: &str = "a new carrier secret";

/// A trunk that knows the organisation by the addresses it sends from, `networks`.
fn address_trunk(name: &str, networks: &[&str]) -> Value {
    json!({
        "name": name,
        "direction": "both",
        "host": "sip.example.com",
        "transport": "udp",
        "authentication": "ip",
        "source_networks": networks
    })
}

/// A trunk the organisation registers with over TLS, by username and `password` if one is given.
fn registering_trunk(name: &str, password: Option<&str>) -> Value {
    let mut trunk = json!({
        "name": name,
        "direction": "outbound",
        "host": "registrar.example.com",
        "transport": "tls",
        "authentication": "digest",
        "username": "office@pbx.example.com",
        "realm": "registrar.example.com",
        "registers": true
    });
    if let Some(password) = password {
        trunk["password"] = json!(password);
    }
    trunk
}

#[tokio::test]
async fn which_diversion_headers_a_trunks_carrier_takes_is_set_over_the_api() {
    // A carrier that chokes on one of the two is a real failure mode, and the way round it has to be a
    // setting rather than a release. A trunk of each kind, because which headers a carrier reads has
    // nothing to do with how it authenticates, and a trunk authenticated by address forwards calls too.
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    for settings in [
        address_trunk("Carrier", &["198.51.100.0/24"]),
        registering_trunk("Registrar", Some(TRUNK_PASSWORD)),
    ] {
        let name = settings["name"].as_str().expect("name").to_owned();
        let created = office
            .json("POST", "/api/v1/trunks", settings.clone())
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        assert_eq!(
            created.body["diversion_headers"], "both",
            "{name}: settings that say nothing forward with both, which most carriers read"
        );
        let path = format!(
            "/api/v1/trunks/{}",
            created.body["id"].as_str().expect("id")
        );
        for chosen in ["history_info", "diversion", "none", "both"] {
            let mut narrowed = settings.clone();
            narrowed["diversion_headers"] = json!(chosen);
            let updated = office.json("PUT", &path, narrowed).await;
            assert_eq!(updated.status, StatusCode::OK, "{name}: {}", updated.body);
            assert_eq!(updated.body["diversion_headers"], chosen, "{name}");
            assert_eq!(
                office.get(&path).await.body["diversion_headers"],
                chosen,
                "{name}: read back"
            );
        }
        // A spelling nothing reads is refused rather than stored and quietly ignored.
        let mut nonsense = settings.clone();
        nonsense["diversion_headers"] = json!("histinfo");
        let refused = office.json("PUT", &path, nonsense).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{name}: {}",
            refused.body
        );
        assert_eq!(
            office.get(&path).await.body["diversion_headers"],
            "both",
            "{name}: the refused change left the stored setting as it was"
        );
    }
    test.finish().await.expect("cleanup");
}

/// The names of the trunks a list answer holds, in its order.
fn trunk_names(list: &Value) -> Vec<&str> {
    list.as_array()
        .expect("trunks")
        .iter()
        .map(|trunk| trunk["name"].as_str().expect("name"))
        .collect()
}

#[tokio::test]
async fn an_organisation_keeps_its_trunks_and_a_trunks_password_never_comes_back() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    // Every answer, to look for the password in at the end.
    let mut answers: Vec<Value> = Vec::new();

    let carrier = office
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk(
                " Carrier ",
                &["2001:db8:10::/48", "203.0.113.7", "198.51.100.0/24"],
            ),
        )
        .await;
    assert_eq!(carrier.status, StatusCode::CREATED, "{}", carrier.body);
    assert_eq!(carrier.cache_control.as_deref(), Some("no-store"));
    assert_eq!(carrier.body["name"], "Carrier");
    assert_eq!(carrier.body["direction"], "both");
    assert_eq!(carrier.body["host"], "sip.example.com");
    assert_eq!(
        carrier.body["port"],
        Value::Null,
        "a port not given stays absent, so DNS SRV applies"
    );
    assert_eq!(carrier.body["transport"], "udp");
    assert_eq!(carrier.body["authentication"], "ip");
    assert_eq!(
        carrier.body["carrier_identifies_us_by"], "number",
        "settings that say nothing present the number, as every trunk did before the setting"
    );
    assert_eq!(
        carrier.body["diversion_headers"], "both",
        "settings that say nothing forward a call with both headers, which most carriers read"
    );
    assert_eq!(carrier.body["username"], Value::Null);
    assert_eq!(carrier.body["has_password"], false);
    assert_eq!(carrier.body["registers"], false);
    assert_eq!(
        carrier.body["source_networks"],
        json!(["198.51.100.0/24", "203.0.113.7/32", "2001:db8:10::/48"])
    );
    answers.push(carrier.body.clone());

    let registrar = office
        .json(
            "POST",
            "/api/v1/trunks",
            registering_trunk("Registrar", Some(TRUNK_PASSWORD)),
        )
        .await;
    assert_eq!(registrar.status, StatusCode::CREATED, "{}", registrar.body);
    assert_eq!(registrar.cache_control.as_deref(), Some("no-store"));
    assert_eq!(registrar.body["has_password"], true);
    assert!(
        registrar.body.get("password").is_none(),
        "{}",
        registrar.body
    );
    assert_eq!(
        registrar.body["port"],
        Value::Null,
        "a port not given stays absent, TLS or not"
    );
    assert_eq!(registrar.body["username"], "office@pbx.example.com");
    assert_eq!(registrar.body["registers"], true);
    assert_eq!(registrar.body["registration_interval_secs"], 3600);
    answers.push(registrar.body.clone());
    let id = registrar.body["id"].as_str().expect("id").to_owned();
    let path = format!("/api/v1/trunks/{id}");

    // A digest trunk needs a password when it is created, and settings that are not a trunk store
    // nothing.
    let mut port_in_host = address_trunk("Port in the host", &[]);
    port_in_host["host"] = json!("sip.example.com:5060");
    // A trunk known by its addresses has no account for a carrier to recognise it by.
    let mut account_without_one = address_trunk("No account of its own", &[]);
    account_without_one["carrier_identifies_us_by"] = json!("account");
    for refused in [
        registering_trunk("No password", None),
        address_trunk("Host bits", &["198.51.100.7/24"]),
        port_in_host,
        account_without_one,
    ] {
        let answer = office.json("POST", "/api/v1/trunks", refused).await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            answer.body
        );
        assert_eq!(answer.body["error"]["code"], "invalid");
    }

    // Listed by name, and read one at a time.
    let listed = office.get("/api/v1/trunks").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.cache_control.as_deref(), Some("no-store"));
    assert_eq!(trunk_names(&listed.body), vec!["Carrier", "Registrar"]);
    answers.push(listed.body.clone());
    let read = office.get(&path).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.cache_control.as_deref(), Some("no-store"));
    assert_eq!(read.body, registrar.body);
    answers.push(read.body.clone());

    // Changed without a password, or with an empty one, the trunk keeps the password it has; a new
    // one replaces it.
    let mut renamed = registering_trunk("Main registrar", None);
    renamed["registration_interval_secs"] = json!(600);
    let mut emptied = registering_trunk("Main registrar", Some(""));
    emptied["registration_interval_secs"] = json!(600);
    for (settings, what) in [
        (renamed, "no password"),
        (emptied, "an empty password"),
        (
            registering_trunk("Main registrar", Some(NEW_TRUNK_PASSWORD)),
            "a new password",
        ),
    ] {
        let updated = office.json("PUT", &path, settings).await;
        assert_eq!(updated.status, StatusCode::OK, "{what}: {}", updated.body);
        assert_eq!(updated.cache_control.as_deref(), Some("no-store"));
        assert_eq!(updated.body["name"], "Main registrar");
        assert_eq!(updated.body["has_password"], true, "{what}");
        assert!(updated.body.get("password").is_none(), "{}", updated.body);
        answers.push(updated.body);
    }
    let kept = office.get(&path).await;
    assert_eq!(kept.body["registration_interval_secs"], 3600);
    assert_eq!(kept.body["has_password"], true);
    answers.push(kept.body);

    // What the carrier recognises the trunk by goes out and comes back, and a read agrees with the
    // answer to the change.
    let mut keyed_on_the_account = registering_trunk("Main registrar", None);
    keyed_on_the_account["carrier_identifies_us_by"] = json!("account");
    let recognised = office.json("PUT", &path, keyed_on_the_account).await;
    assert_eq!(recognised.status, StatusCode::OK, "{}", recognised.body);
    assert_eq!(recognised.body["carrier_identifies_us_by"], "account");
    assert_eq!(
        office.get(&path).await.body["carrier_identifies_us_by"],
        "account"
    );
    answers.push(recognised.body);

    // Deleted, it is gone; an id that is not one was never there.
    let deleted = office.delete(&path).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(deleted.cache_control.as_deref(), Some("no-store"));
    assert_eq!(office.get(&path).await.status, StatusCode::NOT_FOUND);
    assert_eq!(office.delete(&path).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        office
            .json("PUT", &path, address_trunk("Back again", &[]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office.get("/api/v1/trunks/not-a-uuid").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        trunk_names(&office.get("/api/v1/trunks").await.body),
        vec!["Carrier"]
    );

    for answer in &answers {
        let text = answer.to_string();
        assert!(
            !text.contains(TRUNK_PASSWORD) && !text.contains(NEW_TRUNK_PASSWORD),
            "{text}"
        );
    }

    // Every change is in the audit log under whoever made it, and no entry holds a password.
    let log = office.get("/api/v1/audit?limit=7").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    let seen: Vec<(&str, &str, &str)> = log
        .body
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["action"].as_str().expect("action"),
                entry["subject"].as_str().expect("subject"),
                entry["actor"].as_str().expect("actor"),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            ("trunk.deleted", "Main registrar", "Alex Morgan"),
            ("trunk.updated", "Main registrar", "Alex Morgan"),
            ("trunk.updated", "Main registrar", "Alex Morgan"),
            ("trunk.updated", "Main registrar", "Alex Morgan"),
            ("trunk.updated", "Main registrar", "Alex Morgan"),
            ("trunk.created", "Registrar", "Alex Morgan"),
            ("trunk.created", "Carrier", "Alex Morgan"),
        ]
    );
    let log_text = log.body.to_string();
    assert!(!log_text.contains(TRUNK_PASSWORD) && !log_text.contains(NEW_TRUNK_PASSWORD));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn without_a_master_key_a_digest_trunk_is_refused_saying_why() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let registrar = office
        .json(
            "POST",
            "/api/v1/trunks",
            registering_trunk("Registrar", Some(TRUNK_PASSWORD)),
        )
        .await;
    assert_eq!(registrar.status, StatusCode::CREATED, "{}", registrar.body);
    let id = registrar.body["id"].as_str().expect("id").to_owned();

    // The same organisation, signed in, on a server configured without a master key.
    let mut keyless = office.without_master_key();
    let refused = keyless
        .json(
            "POST",
            "/api/v1/trunks",
            registering_trunk("Second registrar", Some(TRUNK_PASSWORD)),
        )
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "conflict");
    let message = refused.body["error"]["message"].as_str().expect("message");
    assert!(message.contains("master key"), "{message}");
    assert!(message.contains("SIPHON_PBX_MASTER_KEY_FILE"), "{message}");
    assert!(!message.contains(TRUNK_PASSWORD), "{message}");

    // A digest trunk cannot be changed there either, even keeping its password; a trunk known by its
    // addresses has nothing to seal.
    let unchanged = keyless
        .json(
            "PUT",
            &format!("/api/v1/trunks/{id}"),
            registering_trunk("Renamed registrar", None),
        )
        .await;
    assert_eq!(unchanged.status, StatusCode::CONFLICT, "{}", unchanged.body);
    let carrier = keyless
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Carrier", &["198.51.100.0/24"]),
        )
        .await;
    assert_eq!(carrier.status, StatusCode::CREATED, "{}", carrier.body);

    let listed = keyless.get("/api/v1/trunks").await;
    assert_eq!(trunk_names(&listed.body), vec!["Carrier", "Registrar"]);
    assert_eq!(listed.body[1]["has_password"], true);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn trunks_are_the_organisations_own_and_a_network_clash_names_nothing_of_another() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    let carrier = office
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Carrier", &["198.51.100.0/24", "2001:db8:10::/48"]),
        )
        .await;
    assert_eq!(carrier.status, StatusCode::CREATED, "{}", carrier.body);
    let path = format!(
        "/api/v1/trunks/{}",
        carrier.body["id"].as_str().expect("id")
    );

    // Within the organisation, the clash names the trunk that has the network.
    let clash = office
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Backup", &["198.51.100.128/25"]),
        )
        .await;
    assert_eq!(clash.status, StatusCode::CONFLICT, "{}", clash.body);
    let message = clash.body["error"]["message"].as_str().expect("message");
    for named in ["198.51.100.128/25", "198.51.100.0/24", "Carrier"] {
        assert!(message.contains(named), "{named} not in {message}");
    }

    // Across organisations it is refused too, and says nothing of the organisation that has it.
    let theirs = other
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Their trunk", &["2001:db8:10:ff::/64"]),
        )
        .await;
    assert_eq!(theirs.status, StatusCode::CONFLICT, "{}", theirs.body);
    let message = theirs.body["error"]["message"].as_str().expect("message");
    assert!(message.contains("2001:db8:10:ff::/64"), "{message}");
    for leaked in ["Carrier", "2001:db8:10::/48", "Example Office"] {
        assert!(!message.contains(leaked), "{leaked} in {message}");
    }

    // Another organisation neither lists, reads, changes nor deletes the trunk.
    let listed = other.get("/api/v1/trunks").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body, json!([]));
    assert_eq!(other.get(&path).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        other
            .json("PUT", &path, address_trunk("Taken over", &[]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(other.delete(&path).await.status, StatusCode::NOT_FOUND);
    let their_log = other.get("/api/v1/audit").await;
    assert!(
        their_log
            .body
            .as_array()
            .expect("entries")
            .iter()
            .all(|entry| !entry["action"]
                .as_str()
                .expect("action")
                .starts_with("trunk."))
    );

    // Nobody signed out reaches them, and the operator address has none.
    assert_eq!(
        operator
            .at("office.test")
            .get("/api/v1/trunks")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        operator.get("/api/v1/trunks").await.status,
        StatusCode::NOT_FOUND
    );

    let kept = office.get(&path).await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body, carrier.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn who_changed_what_is_in_the_audit_log_of_the_organisation_and_of_the_operator() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    onboard_other(&mut operator, "other.test", "other@example.com").await;
    let office_id = tenant_of(&test, "office.test").await;

    // The organisation renames itself, and the operator gives it a SIP domain.
    assert_eq!(
        office
            .json(
                "PUT",
                "/api/v1/organisation",
                json!({ "name": "Example Office B.V.", "time_zone": "Europe/Amsterdam" }),
            )
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        operator
            .json(
                "PUT",
                &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
                json!({ "sip_domain": "office.test" }),
            )
            .await
            .status,
        StatusCode::OK
    );

    // The organisation's log: its own changes, newest first, each under whoever made it.
    let log = office.get("/api/v1/audit").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    let entries = log.body.as_array().expect("entries");
    let seen: Vec<(&str, &str)> = entries
        .iter()
        .map(|entry| {
            (
                entry["action"].as_str().expect("action"),
                entry["actor"].as_str().expect("actor"),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            ("sip_domain.set", "Robin Hale"),
            ("organisation.updated", "Alex Morgan"),
            ("invite.accepted", "Alex Morgan"),
            ("invite.issued", "Robin Hale"),
            ("hostname.added", "Robin Hale"),
            ("organisation.dialling_plan_updated", "Robin Hale"),
            ("organisation.created", "Robin Hale"),
        ]
    );
    assert_eq!(entries[0]["actor_kind"], "operator");
    assert_eq!(entries[1]["actor_kind"], "user");
    assert!(
        entries
            .iter()
            .all(|entry| entry["organisation_id"] == office_id.as_str())
    );

    // A page of older entries at a time.
    let page = office
        .get(&format!(
            "/api/v1/audit?before={}&limit=2",
            entries[1]["id"]
        ))
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let paged: Vec<&str> = page
        .body
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["action"].as_str().expect("action"))
        .collect();
    assert_eq!(paged, vec!["invite.accepted", "invite.issued"]);

    // The operator's log holds every organisation's changes and the system's own.
    let everything = operator.get("/api/v1/operator/audit").await;
    assert_eq!(everything.status, StatusCode::OK, "{}", everything.body);
    let all = everything.body.as_array().expect("entries");
    assert!(
        all.iter()
            .any(|entry| entry["action"] == "operator.created"
                && entry["organisation"] == Value::Null)
    );
    assert!(
        all.iter()
            .any(|entry| entry["organisation"] == "Other Office")
    );
    assert_eq!(
        office.get("/api/v1/operator/audit").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator.get("/api/v1/audit").await.status,
        StatusCode::NOT_FOUND
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_changes_to_its_own_setup_are_logged_under_the_signed_in_user() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    let created = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "4711", "name": "Front desk" }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    // Refused because the number is taken, so nothing is logged for it.
    assert_eq!(
        office
            .json(
                "POST",
                "/api/v1/extensions",
                json!({ "number": "4711", "name": "Again" }),
            )
            .await
            .status,
        StatusCode::CONFLICT
    );
    let renamed = office
        .json(
            "PUT",
            "/api/v1/extensions/4711",
            json!({ "name": "Reception" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let toggle = office
        .json(
            "POST",
            "/api/v1/toggles",
            json!({ "name": "Night service" }),
        )
        .await;
    assert_eq!(toggle.status, StatusCode::CREATED, "{}", toggle.body);
    let toggle_id = toggle.body["id"].as_str().expect("id").to_owned();
    assert_eq!(
        office
            .delete(&format!("/api/v1/toggles/{toggle_id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.delete("/api/v1/extensions/4711").await.status,
        StatusCode::NO_CONTENT
    );

    let log = office.get("/api/v1/audit?limit=5").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    let seen: Vec<(&str, &str, &str)> = log
        .body
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["action"].as_str().expect("action"),
                entry["subject"].as_str().expect("subject"),
                entry["actor"].as_str().expect("actor"),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            ("extension.deleted", "4711", "Alex Morgan"),
            ("toggle.deleted", "Night service", "Alex Morgan"),
            ("toggle.created", "Night service", "Alex Morgan"),
            ("extension.updated", "4711", "Alex Morgan"),
            ("extension.created", "4711", "Alex Morgan"),
        ]
    );
    test.finish().await.expect("cleanup");
}

/// A flow answering +15550100 by ringing `extension`, falling through every failure port to the
/// mailbox of whoever was ringing.
fn ring_then_own_mailbox(extension: &str) -> Value {
    json!({
        "name": "Desk line",
        "nodes": [
            { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550100"] } },
            { "id": "desk", "position": { "x": 200, "y": 0 },
              "block": { "type": "ring_extension", "extension": extension, "timeout_secs": 20 } },
            { "id": "message", "position": { "x": 400, "y": 0 },
              "block": { "type": "voicemail", "mailbox": { "of": "ringing_extension" } } }
        ],
        "edges": [
            { "from": "inbound", "port": "next", "to": "desk" },
            { "from": "desk", "port": "no_answer", "to": "message" },
            { "from": "desk", "port": "busy", "to": "message" },
            { "from": "desk", "port": "unavailable", "to": "message" }
        ]
    })
}

#[tokio::test]
async fn an_extension_comes_with_a_mailbox_of_its_own_that_a_flow_can_send_a_caller_to() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    // The extensions the organisation was set up with each have one, named after them.
    let extensions = office.get("/api/v1/extensions").await;
    let listed: Vec<(&str, Option<&str>)> = extensions
        .body
        .as_array()
        .expect("list")
        .iter()
        .map(|entry| {
            (
                entry["name"].as_str().expect("name"),
                entry["mailbox"].as_str(),
            )
        })
        .collect();
    assert!(
        listed.iter().all(|(_, mailbox)| mailbox.is_some()),
        "{:?}",
        listed
    );
    let mailboxes = office.get("/api/v1/mailboxes").await;
    let alex = mailboxes
        .body
        .as_array()
        .expect("list")
        .iter()
        .find(|entry| entry["extension"] == "201")
        .expect("201's own mailbox")
        .clone();
    assert_eq!(alex["name"], "Alex Morgan (201)");

    // A flow may send a caller to the mailbox of whoever it was ringing.
    let created = office
        .json("POST", "/api/v1/flows", json!({ "name": "Desk line" }))
        .await;
    let flow = created.body["id"].as_str().expect("id").to_owned();
    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow}/draft"),
            json!({ "revision": 1, "flow": ring_then_own_mailbox("201") }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        saved.body["validation"]["issues"],
        json!([]),
        "{}",
        saved.body
    );
    let published = office
        .json(
            "POST",
            &format!("/api/v1/flows/{flow}/publish"),
            json!({ "revision": 2 }),
        )
        .await;
    assert_eq!(published.body["result"], "published", "{}", published.body);

    // A flow where nothing rang before the block is refused, with the reason on the block.
    let straight = json!({
        "name": "Desk line",
        "nodes": [
            { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550100"] } },
            { "id": "message", "position": { "x": 200, "y": 0 },
              "block": { "type": "voicemail", "mailbox": { "of": "ringing_extension" } } }
        ],
        "edges": [ { "from": "inbound", "port": "next", "to": "message" } ]
    });
    let saved = office
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow}/draft"),
            json!({ "revision": 2, "flow": straight }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let issues = saved.body["validation"]["issues"]
        .as_array()
        .expect("issues")
        .clone();
    assert!(
        issues
            .iter()
            .any(|issue| issue["code"] == "no_ringing_extension"
                && issue["node"] == "message"
                && issue["severity"] == "error"),
        "{}",
        saved.body["validation"]
    );
    let refused = office
        .json(
            "POST",
            &format!("/api/v1/flows/{flow}/publish"),
            json!({ "revision": 3 }),
        )
        .await;
    assert_eq!(refused.body["result"], "refused", "{}", refused.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_administrator_takes_an_extensions_mailbox_away_and_gives_it_back() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    // One of the few extensions that wants no mailbox: a lift phone, a door entry.
    let created = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "4711", "name": "Lift", "voicemail": false }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["mailbox"], Value::Null);

    // And it can have one after all.
    let given = office
        .json("POST", "/api/v1/extensions/4711/mailbox", Value::Null)
        .await;
    assert_eq!(given.status, StatusCode::CREATED, "{}", given.body);
    assert_eq!(given.body["name"], "Lift (4711)");
    assert_eq!(given.body["extension"], "4711");
    let mailbox = given.body["id"].as_str().expect("id").to_owned();
    // Twice over is a conflict rather than a second mailbox.
    assert_eq!(
        office
            .json("POST", "/api/v1/extensions/4711/mailbox", Value::Null)
            .await
            .status,
        StatusCode::CONFLICT
    );
    // An extension nobody has is not a mailbox to create.
    assert_eq!(
        office
            .json("POST", "/api/v1/extensions/4712/mailbox", Value::Null)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Renaming the extension renames the mailbox with it; renaming the mailbox itself is refused.
    let renamed = office
        .json(
            "PUT",
            "/api/v1/extensions/4711",
            json!({ "name": "Goods lift" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["mailbox"], json!(mailbox));
    let settings = json!({ "name": "Goods lift (4711)", "greeting": null, "max_message_secs": 60 });
    let saved = office
        .json("PUT", &format!("/api/v1/mailboxes/{mailbox}"), settings)
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["max_message_secs"], 60);
    let wrong_name =
        json!({ "name": "Somewhere else", "greeting": null, "max_message_secs": null });
    let refused = office
        .json("PUT", &format!("/api/v1/mailboxes/{mailbox}"), wrong_name)
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );

    // Taking it away is deleting it, and the extension then has none.
    assert_eq!(
        office
            .delete(&format!("/api/v1/mailboxes/{mailbox}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let extensions = office.get("/api/v1/extensions").await;
    let lift = extensions
        .body
        .as_array()
        .expect("list")
        .iter()
        .find(|entry| entry["number"] == "4711")
        .expect("the lift")
        .clone();
    assert_eq!(lift["mailbox"], Value::Null);
    test.finish().await.expect("cleanup");
}

const NEW_PASSWORD: &str = "a brand new battery staple";

fn password_change(current_password: &str, new_password: &str) -> Value {
    json!({ "current_password": current_password, "new_password": new_password })
}

#[tokio::test]
async fn a_user_changes_their_own_password_and_their_other_sessions_are_signed_out() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let office_cookie = office.cookie.clone().expect("office session");
    let mut laptop = operator.at("office.test");
    assert_eq!(
        laptop
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "admin@example.com", "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::OK
    );

    // A wrong current password is 403, not 401: the session is fine, and a 401 signs the UI out.
    let wrong = office
        .json(
            "PUT",
            "/api/v1/session/password",
            password_change("not the password", NEW_PASSWORD),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{}", wrong.body);
    assert_eq!(wrong.body["error"]["code"], "current_password");
    assert_eq!(
        wrong.body["error"]["message"],
        "the current password is not right"
    );
    let weak = office
        .json(
            "PUT",
            "/api/v1/session/password",
            password_change(PASSWORD, "short"),
        )
        .await;
    assert_eq!(
        weak.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        weak.body
    );
    assert_eq!(
        weak.body["error"]["message"],
        "the password needs at least 12 characters"
    );
    let mut extra = password_change(PASSWORD, NEW_PASSWORD);
    extra["email"] = json!("other@example.com");
    let refused = office.json("PUT", "/api/v1/session/password", extra).await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "bad_request");
    // The office's session carried to the other organisation's hostname changes nothing there.
    let mut carried = office.at("other.test");
    carried.cookie = Some(office_cookie);
    assert_eq!(
        carried
            .json(
                "PUT",
                "/api/v1/session/password",
                password_change(PASSWORD, NEW_PASSWORD),
            )
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    // Nor is the route served at the operator address, and an organisation has no operator's route.
    assert_eq!(
        operator
            .json(
                "PUT",
                "/api/v1/session/password",
                password_change(PASSWORD, NEW_PASSWORD),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office
            .json(
                "PUT",
                "/api/v1/operator/session/password",
                password_change(PASSWORD, NEW_PASSWORD),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        laptop.get("/api/v1/extensions").await.status,
        StatusCode::OK,
        "nothing refused ends a session"
    );

    let changed = office
        .json(
            "PUT",
            "/api/v1/session/password",
            password_change(PASSWORD, NEW_PASSWORD),
        )
        .await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT, "{}", changed.body);
    assert_eq!(changed.set_cookie, None, "this session's cookie stays");
    // This browser stays signed in; the account's other session is signed out.
    assert_eq!(
        office.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );
    assert_eq!(
        laptop.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    // Another organisation's session and the operator's are untouched.
    assert_eq!(other.get("/api/v1/extensions").await.status, StatusCode::OK);
    assert_eq!(
        operator.get("/api/v1/operator/organisations").await.status,
        StatusCode::OK
    );
    // The old password no longer signs in; the new one does.
    for (password, signs_in) in [
        (PASSWORD, StatusCode::UNAUTHORIZED),
        (NEW_PASSWORD, StatusCode::OK),
    ] {
        assert_eq!(
            operator
                .at("office.test")
                .json(
                    "POST",
                    "/api/v1/session",
                    json!({ "email": "admin@example.com", "password": password }),
                )
                .await
                .status,
            signs_in,
            "{password}"
        );
    }

    let log = office.get("/api/v1/audit?limit=1").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    assert_eq!(log.body[0]["action"], "password.changed");
    assert_eq!(log.body[0]["subject"], "admin@example.com");
    assert_eq!(log.body[0]["actor"], "Alex Morgan");
    let everything = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    assert!(!everything.contains(PASSWORD) && !everything.contains(NEW_PASSWORD));
    test.finish().await.expect("cleanup");
}

/// As a signed-in operator: invite `email` to become an operator. The link, shown this once.
async fn invite_operator(operator: &mut App, email: &str) -> String {
    let invited = operator
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": email }),
        )
        .await;
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    assert_eq!(invited.cache_control.as_deref(), Some("no-store"));
    assert_eq!(invited.body["email"], email);
    invited.body["link"].as_str().expect("link").to_owned()
}

/// Accept the operator invite in `link` as `name` in a new browser at the operator address, signed in
/// as the new operator.
async fn join_as_operator(server: &App, link: &str, name: &str) -> App {
    let mut browser = server.at("pbx.test");
    let joined = browser
        .json(
            "POST",
            "/api/v1/operator/join",
            json!({ "invite": invite_token(link), "name": name, "password": PASSWORD }),
        )
        .await;
    assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
    browser
}

/// The operators the operator list names, by address.
async fn operator_emails(operator: &mut App) -> Vec<String> {
    let listed = operator.get("/api/v1/operator/operators").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    listed
        .body
        .as_array()
        .expect("a list")
        .iter()
        .map(|entry| entry["email"].as_str().expect("email").to_owned())
        .collect()
}

#[tokio::test]
async fn an_invited_operator_joins_at_the_operator_address_and_runs_the_organisations() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;

    let link = invite_operator(&mut operator, "sam@example.com").await;
    assert!(
        link.starts_with("http://pbx.test/join?invite="),
        "the link opens the operator address: {link}"
    );
    let token = invite_token(&link);

    // Reading and accepting the invite need no session, and work only at the operator address: an
    // organisation's hostname answers the same path as a route it does not have.
    let mut stranger = operator.at("pbx.test");
    let read = stranger
        .json(
            "POST",
            "/api/v1/operator/join/invite",
            json!({ "invite": token }),
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["email"], "sam@example.com");
    assert_eq!(read.body["invited_by"], "Robin Hale");
    let mut elsewhere = operator.at("office.test");
    let read_elsewhere = elsewhere
        .json(
            "POST",
            "/api/v1/operator/join/invite",
            json!({ "invite": token }),
        )
        .await;
    assert_eq!(read_elsewhere.status, StatusCode::NOT_FOUND);
    let joined_elsewhere = elsewhere
        .json(
            "POST",
            "/api/v1/operator/join",
            json!({ "invite": token, "name": "Sam Carter", "password": PASSWORD }),
        )
        .await;
    assert_eq!(joined_elsewhere.status, StatusCode::NOT_FOUND);
    assert_eq!(joined_elsewhere.set_cookie, None);

    let joined = stranger
        .json(
            "POST",
            "/api/v1/operator/join",
            json!({ "invite": token, "name": "Sam Carter", "password": PASSWORD }),
        )
        .await;
    assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
    assert_eq!(joined.body["operator"]["email"], "sam@example.com");
    assert_eq!(joined.body["operator"]["name"], "Sam Carter");
    let mut sam = stranger;

    // Signed in as the new operator, who sees the organisations.
    let organisations = sam.get("/api/v1/operator/organisations").await;
    assert_eq!(
        organisations.status,
        StatusCode::OK,
        "{}",
        organisations.body
    );
    assert_eq!(organisations.body[0]["name"], "Example Office");
    assert_eq!(
        operator_emails(&mut sam).await,
        ["operator@example.com", "sam@example.com"]
    );

    // The link worked once.
    let again = operator
        .at("pbx.test")
        .json(
            "POST",
            "/api/v1/operator/join",
            json!({ "invite": token, "name": "Kim Lee", "password": PASSWORD }),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);

    // And the new operator signs in with their own password afterwards.
    let mut later = operator.at("pbx.test");
    let signed_in = later
        .json(
            "POST",
            "/api/v1/operator/session",
            json!({ "email": "sam@example.com", "password": PASSWORD }),
        )
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_user_is_refused_the_operators_while_an_operator_reads_them() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    // The same path, in the same test: the operator reads it, the organisation's user does not.
    let read = operator.get("/api/v1/operator/operators").await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let refused = office.get("/api/v1/operator/operators").await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    let invite_refused = office
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": "sam@example.com" }),
        )
        .await;
    assert_eq!(invite_refused.status, StatusCode::NOT_FOUND);
    // Nobody signed in at the operator address reads them either.
    let signed_out = operator
        .at("pbx.test")
        .get("/api/v1/operator/operators")
        .await;
    assert_eq!(signed_out.status, StatusCode::UNAUTHORIZED);
    // And nothing was invited by the refused request.
    let log = operator.get("/api/v1/operator/audit").await;
    assert!(
        !actions(&log).contains(&"operator.invited".to_owned()),
        "{}",
        log.body
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn nobody_removes_themselves_and_a_joined_operator_removes_the_one_who_invited_them() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut robin, _office) = onboard(&test).await;
    let robin_id = {
        let me = robin.get("/api/v1/operator/session").await;
        me.body["operator"]["operator_id"]
            .as_str()
            .expect("id")
            .to_owned()
    };
    let path = |id: &str| format!("/api/v1/operator/operators/{id}");

    // The last operator is the only one there is to remove, and nobody removes themselves.
    let alone = robin.delete(&path(&robin_id)).await;
    assert_eq!(alone.status, StatusCode::CONFLICT, "{}", alone.body);

    // Removing somebody else goes through, on the same route.
    let kim_link = invite_operator(&mut robin, "kim@example.com").await;
    let mut kim = join_as_operator(&robin, &kim_link, "Kim Lee").await;
    let kim_id = kim.get("/api/v1/operator/session").await.body["operator"]["operator_id"]
        .as_str()
        .expect("id")
        .to_owned();
    // Kim is also inside the organisation, acting as it, which works before the removal.
    let office = organisation_id(&mut kim, "office.test").await;
    let opened = kim
        .post(&format!("/api/v1/operator/organisations/{office}/view"))
        .await;
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
    let view_token = opened.body["link"]
        .as_str()
        .expect("link")
        .rsplit_once("token=")
        .expect("a token")
        .1
        .to_owned();
    let mut kim_inside = kim.at("office.test");
    let entered = kim_inside
        .json("POST", "/api/v1/view", json!({ "token": view_token }))
        .await;
    assert_eq!(entered.status, StatusCode::OK, "{}", entered.body);
    assert_eq!(
        kim_inside.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );

    let still_alone = robin.delete(&path(&robin_id)).await;
    assert_eq!(
        still_alone.status,
        StatusCode::CONFLICT,
        "{}",
        still_alone.body
    );
    let removed = robin.delete(&path(&kim_id)).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(
        kim.get("/api/v1/operator/session").await.status,
        StatusCode::UNAUTHORIZED,
        "a removed operator's session ends"
    );
    assert_eq!(
        kim_inside.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED,
        "and so does their session inside an organisation"
    );
    assert_eq!(
        robin.delete(&path(&kim_id)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        robin.delete(&path("not-an-id")).await.status,
        StatusCode::NOT_FOUND
    );

    // An operator who joined removes the one who invited them.
    let sam_link = invite_operator(&mut robin, "sam@example.com").await;
    let mut sam = join_as_operator(&robin, &sam_link, "Sam Carter").await;
    let removed_robin = sam.delete(&path(&robin_id)).await;
    assert_eq!(
        removed_robin.status,
        StatusCode::NO_CONTENT,
        "{}",
        removed_robin.body
    );
    assert_eq!(
        robin.get("/api/v1/operator/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(operator_emails(&mut sam).await, ["sam@example.com"]);
    let log = sam.get("/api/v1/operator/audit").await;
    let recorded = actions(&log);
    for action in ["operator.invited", "operator.joined", "operator.removed"] {
        assert!(
            recorded.contains(&action.to_owned()),
            "{action}: {}",
            log.body
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_changes_their_own_password_and_their_other_sessions_are_signed_out() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut laptop = operator.at("pbx.test");
    assert_eq!(
        laptop
            .json(
                "POST",
                "/api/v1/operator/session",
                json!({ "email": "operator@example.com", "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::OK
    );

    let wrong = operator
        .json(
            "PUT",
            "/api/v1/operator/session/password",
            password_change("not the password", NEW_PASSWORD),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{}", wrong.body);
    assert_eq!(wrong.body["error"]["code"], "current_password");
    let weak = operator
        .json(
            "PUT",
            "/api/v1/operator/session/password",
            password_change(PASSWORD, "short"),
        )
        .await;
    assert_eq!(
        weak.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        weak.body
    );
    assert_eq!(
        weak.body["error"]["message"],
        "the password needs at least 12 characters"
    );
    let mut extra = password_change(PASSWORD, NEW_PASSWORD);
    extra["operator_id"] = json!("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
    let refused = operator
        .json("PUT", "/api/v1/operator/session/password", extra)
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert_eq!(refused.body["error"]["code"], "bad_request");
    let mut signed_out = operator.at("pbx.test");
    assert_eq!(
        signed_out
            .json(
                "PUT",
                "/api/v1/operator/session/password",
                password_change(PASSWORD, NEW_PASSWORD),
            )
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        laptop.get("/api/v1/operator/organisations").await.status,
        StatusCode::OK
    );

    let changed = operator
        .json(
            "PUT",
            "/api/v1/operator/session/password",
            password_change(PASSWORD, NEW_PASSWORD),
        )
        .await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT, "{}", changed.body);
    assert_eq!(
        operator.get("/api/v1/operator/organisations").await.status,
        StatusCode::OK
    );
    assert_eq!(
        laptop.get("/api/v1/operator/organisations").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        office.get("/api/v1/extensions").await.status,
        StatusCode::OK,
        "an organisation's session is untouched"
    );
    for (password, signs_in) in [
        (PASSWORD, StatusCode::UNAUTHORIZED),
        (NEW_PASSWORD, StatusCode::OK),
    ] {
        assert_eq!(
            operator
                .at("pbx.test")
                .json(
                    "POST",
                    "/api/v1/operator/session",
                    json!({ "email": "operator@example.com", "password": password }),
                )
                .await
                .status,
            signs_in,
            "{password}"
        );
    }
    // The administrator's password, the same text as the operator's was, still signs in.
    assert_eq!(
        operator
            .at("office.test")
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "admin@example.com", "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::OK
    );

    let log = operator.get("/api/v1/operator/audit?limit=1").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    assert_eq!(log.body[0]["action"], "password.changed");
    assert_eq!(log.body[0]["subject"], "operator@example.com");
    assert_eq!(log.body[0]["actor_kind"], "operator");
    assert_eq!(log.body[0]["organisation"], Value::Null);
    test.finish().await.expect("cleanup");
}

/// A secret as an authenticator app reads it from base32 text: RFC 4648's alphabet, five bits a
/// character.
fn from_base32(text: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut held = 0;
    let mut bytes = Vec::new();
    for character in text.trim_end_matches('=').bytes() {
        let value = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"
            .iter()
            .position(|letter| *letter == character)
            .expect("a base32 character");
        bits = (bits << 5) | u32::try_from(value).unwrap();
        held += 5;
        if held >= 8 {
            held -= 8;
            bytes.push(u8::try_from((bits >> held) & 0xff).unwrap());
        }
    }
    bytes
}

/// The code an authenticator app holding `secret` shows `seconds` from now. The API reads the clock, so
/// these tests do too.
fn code_in(secret: &[u8], seconds: i64) -> String {
    let at = jiff::Timestamp::now()
        .checked_add(jiff::SignedDuration::from_secs(seconds))
        .unwrap();
    totp::code(secret, totp::step_at(at).unwrap())
}

/// Turn a second factor on through `prefix` (`/api/v1/session` or `/api/v1/operator/session`) as the
/// browser `app` is signed in: the secret, the link, the recovery codes and the confirming code.
async fn turn_on(app: &mut App, prefix: &str) -> (Vec<u8>, String, Vec<String>, String) {
    let enrolment = app.post(&format!("{prefix}/second-factor/enrolment")).await;
    assert_eq!(enrolment.status, StatusCode::OK, "{}", enrolment.body);
    assert_eq!(enrolment.cache_control.as_deref(), Some("no-store"));
    let secret = from_base32(enrolment.body["secret"].as_str().expect("secret"));
    let uri = enrolment.body["uri"].as_str().expect("uri").to_owned();
    let code = code_in(&secret, 0);
    let confirmed = app
        .json(
            "POST",
            &format!("{prefix}/second-factor/enrolment/confirm"),
            json!({ "code": code }),
        )
        .await;
    assert_eq!(confirmed.status, StatusCode::OK, "{}", confirmed.body);
    assert_eq!(confirmed.cache_control.as_deref(), Some("no-store"));
    let codes: Vec<String> = confirmed.body["recovery_codes"]
        .as_array()
        .expect("recovery codes")
        .iter()
        .map(|code| code.as_str().expect("a code").to_owned())
        .collect();
    assert_eq!(codes.len(), 10);
    (secret, uri, codes, code)
}

/// The pending sign-in's token a right password answers with, checking the answer starts no session
/// and is not cached.
fn pending_from(asked: &Reply) -> String {
    assert_eq!(asked.status, StatusCode::OK, "{}", asked.body);
    assert_eq!(asked.set_cookie, None, "no session before the second step");
    assert_eq!(asked.cache_control.as_deref(), Some("no-store"));
    assert!(
        asked.body["second_factor"]["expires_at"].is_string(),
        "{}",
        asked.body
    );
    assert!(asked.body.get("user").is_none() && asked.body.get("operator").is_none());
    let pending = asked.body["second_factor"]["pending"]
        .as_str()
        .expect("a pending sign-in")
        .to_owned();
    assert_eq!(pending.len(), 64);
    pending
}

/// The error code of a refused request.
fn error_code(reply: &Reply) -> &str {
    reply.body["error"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn a_user_signs_in_in_two_steps_once_a_second_factor_is_on() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let credentials = json!({ "email": "admin@example.com", "password": PASSWORD });

    // Without a second factor, signing in answers as it always has.
    let mut laptop = operator.at("office.test");
    let plain = laptop
        .json("POST", "/api/v1/session", credentials.clone())
        .await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
    assert!(plain.set_cookie.is_some());
    assert_eq!(plain.body["user"]["email"], "admin@example.com");
    assert!(plain.body.get("second_factor").is_none());
    assert_eq!(
        office.get("/api/v1/session/second-factor").await.body,
        json!({ "enabled": false, "recovery_codes_left": 0 })
    );

    // A wrong code does not turn it on and answers 403, so the page stays signed in.
    let enrolment = office.post("/api/v1/session/second-factor/enrolment").await;
    assert_eq!(enrolment.status, StatusCode::OK, "{}", enrolment.body);
    assert_eq!(enrolment.cache_control.as_deref(), Some("no-store"));
    let abandoned = from_base32(enrolment.body["secret"].as_str().expect("secret"));
    let wrong = office
        .json(
            "POST",
            "/api/v1/session/second-factor/enrolment/confirm",
            json!({ "code": code_in(&abandoned, 600) }),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{}", wrong.body);
    assert_eq!(error_code(&wrong), "second_factor");
    let (secret, uri, codes, confirming) = turn_on(&mut office, "/api/v1/session").await;
    assert!(
        uri.starts_with("otpauth://totp/Example%20Office:admin%40example.com?secret="),
        "{uri}"
    );
    // The browser that turned it on stays signed in; the account's other session is signed out.
    assert_eq!(
        office.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );
    assert_eq!(
        laptop.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        office.get("/api/v1/session/second-factor").await.body,
        json!({ "enabled": true, "recovery_codes_left": 10 })
    );
    assert_eq!(
        office
            .post("/api/v1/session/second-factor/enrolment")
            .await
            .status,
        StatusCode::CONFLICT
    );

    // A right password now starts no session: no cookie until the second step.
    let mut phone = operator.at("office.test");
    let pending = pending_from(
        &phone
            .json("POST", "/api/v1/session", credentials.clone())
            .await,
    );
    assert_eq!(
        phone.get("/api/v1/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    // A wrong code, and the very code that turned it on, are 403 and set no cookie. The code that
    // turned it on is the one sent then: recomputed from the clock, it is a fresh one once the
    // 30-second step has changed.
    for wrong in [code_in(&secret, 600), confirming] {
        let refused = phone
            .json(
                "POST",
                "/api/v1/session/second-factor",
                json!({ "pending": pending, "code": wrong }),
            )
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
        assert_eq!(error_code(&refused), "second_factor");
        assert_eq!(refused.set_cookie, None);
    }
    // One kind of code at a time.
    for body in [
        json!({ "pending": pending }),
        json!({ "pending": pending, "code": code_in(&secret, 30), "recovery_code": codes[0] }),
    ] {
        assert_eq!(
            phone
                .json("POST", "/api/v1/session/second-factor", body)
                .await
                .status,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    // Another organisation's hostname does not know this pending sign-in, and the operator address has
    // no such route.
    let elsewhere = other
        .json(
            "POST",
            "/api/v1/session/second-factor",
            json!({ "pending": pending, "code": code_in(&secret, 30) }),
        )
        .await;
    assert_eq!(
        elsewhere.status,
        StatusCode::FORBIDDEN,
        "{}",
        elsewhere.body
    );
    assert_eq!(error_code(&elsewhere), "sign_in_again");
    assert_eq!(
        operator
            .json(
                "POST",
                "/api/v1/session/second-factor",
                json!({ "pending": pending, "code": code_in(&secret, 30) }),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // The next step's code signs in, answered like a sign-in.
    let signed_in = phone
        .json(
            "POST",
            "/api/v1/session/second-factor",
            json!({ "pending": pending, "code": code_in(&secret, 30) }),
        )
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert!(
        signed_in
            .set_cookie
            .as_deref()
            .is_some_and(|cookie| cookie.starts_with("siphon_pbx_session="))
    );
    assert_eq!(signed_in.body["user"]["email"], "admin@example.com");
    assert_eq!(signed_in.body["organisation"]["name"], "Example Office");
    assert_eq!(phone.get("/api/v1/extensions").await.status, StatusCode::OK);

    // A recovery code works once.
    let mut tablet = operator.at("office.test");
    let pending = pending_from(
        &tablet
            .json("POST", "/api/v1/session", credentials.clone())
            .await,
    );
    let recovered = tablet
        .json(
            "POST",
            "/api/v1/session/second-factor",
            json!({ "pending": pending, "recovery_code": codes[0] }),
        )
        .await;
    assert_eq!(recovered.status, StatusCode::OK, "{}", recovered.body);
    assert!(recovered.set_cookie.is_some());
    let mut again = operator.at("office.test");
    let pending = pending_from(
        &again
            .json("POST", "/api/v1/session", credentials.clone())
            .await,
    );
    let second_step = json!({ "pending": pending, "recovery_code": codes[0] });
    let reused = again
        .json("POST", "/api/v1/session/second-factor", second_step.clone())
        .await;
    assert_eq!(reused.status, StatusCode::FORBIDDEN, "{}", reused.body);
    assert_eq!(error_code(&reused), "second_factor");

    // Five wrong codes end the pending sign-in: the fifth, and any code after it, says to sign in again.
    for attempt in 2..=4 {
        let refused = again
            .json("POST", "/api/v1/session/second-factor", second_step.clone())
            .await;
        assert_eq!(error_code(&refused), "second_factor", "attempt {attempt}");
    }
    let ended = again
        .json("POST", "/api/v1/session/second-factor", second_step)
        .await;
    assert_eq!(ended.status, StatusCode::FORBIDDEN, "{}", ended.body);
    assert_eq!(error_code(&ended), "sign_in_again");
    let late = again
        .json(
            "POST",
            "/api/v1/session/second-factor",
            json!({ "pending": pending, "recovery_code": codes[1] }),
        )
        .await;
    assert_eq!(error_code(&late), "sign_in_again");
    assert_eq!(late.set_cookie, None);
    assert_eq!(
        office.get("/api/v1/session/second-factor").await.body["recovery_codes_left"],
        9
    );

    // New recovery codes and turning it off take the password; a wrong one is 403.
    let refused = office
        .json(
            "POST",
            "/api/v1/session/second-factor/recovery-codes",
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    let renewed = office
        .json(
            "POST",
            "/api/v1/session/second-factor/recovery-codes",
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
    assert_eq!(renewed.cache_control.as_deref(), Some("no-store"));
    let renewed: Vec<String> = renewed.body["recovery_codes"]
        .as_array()
        .expect("recovery codes")
        .iter()
        .map(|code| code.as_str().expect("a code").to_owned())
        .collect();
    assert_eq!(renewed.len(), 10);
    let refused = office
        .json(
            "DELETE",
            "/api/v1/session/second-factor",
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    let off = office
        .json(
            "DELETE",
            "/api/v1/session/second-factor",
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(off.status, StatusCode::NO_CONTENT, "{}", off.body);
    assert_eq!(
        office.get("/api/v1/session/second-factor").await.body,
        json!({ "enabled": false, "recovery_codes_left": 0 })
    );
    let plain = operator
        .at("office.test")
        .json("POST", "/api/v1/session", credentials)
        .await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
    assert!(plain.set_cookie.is_some());

    // What happened is in the organisation's log, and no secret or code is anywhere in the log.
    let log = office.get("/api/v1/audit?limit=4").await;
    let actions: Vec<&str> = log
        .body
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["action"].as_str().expect("action"))
        .collect();
    assert_eq!(
        actions,
        vec![
            "second_factor.disabled",
            "recovery_codes.regenerated",
            "recovery_code.used",
            "second_factor.enabled",
        ]
    );
    let everything = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    assert!(!everything.contains(&totp::base32(&secret)));
    for code in codes.iter().chain(&renewed) {
        assert!(
            !everything.contains(code.as_str()) && !everything.contains(&code.replace('-', ""))
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_signs_in_in_two_steps_once_a_second_factor_is_on() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let credentials = json!({ "email": "operator@example.com", "password": PASSWORD });
    assert_eq!(
        operator
            .get("/api/v1/operator/session/second-factor")
            .await
            .body,
        json!({ "enabled": false, "recovery_codes_left": 0 })
    );
    // Each site has its own routes: an operator's are not on an organisation's hostname, nor the other
    // way round.
    assert_eq!(
        office
            .post("/api/v1/operator/session/second-factor/enrolment")
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator
            .post("/api/v1/session/second-factor/enrolment")
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let (secret, uri, codes, _) = turn_on(&mut operator, "/api/v1/operator/session").await;
    assert!(
        uri.starts_with("otpauth://totp/SIPhon%20PBX:operator%40example.com?secret="),
        "{uri}"
    );
    let mut laptop = operator.at("pbx.test");
    let pending = pending_from(
        &laptop
            .json("POST", "/api/v1/operator/session", credentials.clone())
            .await,
    );
    assert_eq!(
        laptop.get("/api/v1/operator/organisations").await.status,
        StatusCode::UNAUTHORIZED
    );
    // An operator's pending sign-in is not an organisation's.
    let elsewhere = office
        .json(
            "POST",
            "/api/v1/session/second-factor",
            json!({ "pending": pending, "code": code_in(&secret, 30) }),
        )
        .await;
    assert_eq!(error_code(&elsewhere), "sign_in_again");
    let wrong = laptop
        .json(
            "POST",
            "/api/v1/operator/session/second-factor",
            json!({ "pending": pending, "code": code_in(&secret, 600) }),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN, "{}", wrong.body);
    assert_eq!(error_code(&wrong), "second_factor");
    let signed_in = laptop
        .json(
            "POST",
            "/api/v1/operator/session/second-factor",
            json!({ "pending": pending, "code": code_in(&secret, 30) }),
        )
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert!(
        signed_in
            .set_cookie
            .as_deref()
            .is_some_and(|cookie| cookie.starts_with("siphon_pbx_operator="))
    );
    assert_eq!(signed_in.body["operator"]["email"], "operator@example.com");
    assert_eq!(
        laptop.get("/api/v1/operator/organisations").await.status,
        StatusCode::OK
    );

    let mut tablet = operator.at("pbx.test");
    let pending = pending_from(
        &tablet
            .json("POST", "/api/v1/operator/session", credentials.clone())
            .await,
    );
    let recovered = tablet
        .json(
            "POST",
            "/api/v1/operator/session/second-factor",
            json!({ "pending": pending, "recovery_code": codes[0] }),
        )
        .await;
    assert_eq!(recovered.status, StatusCode::OK, "{}", recovered.body);
    assert_eq!(
        operator
            .get("/api/v1/operator/session/second-factor")
            .await
            .body,
        json!({ "enabled": true, "recovery_codes_left": 9 })
    );

    let refused = operator
        .json(
            "POST",
            "/api/v1/operator/session/second-factor/recovery-codes",
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(error_code(&refused), "password");
    let renewed = operator
        .json(
            "POST",
            "/api/v1/operator/session/second-factor/recovery-codes",
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", renewed.body);
    assert_eq!(renewed.cache_control.as_deref(), Some("no-store"));
    let refused = operator
        .json(
            "DELETE",
            "/api/v1/operator/session/second-factor",
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(error_code(&refused), "password");
    assert_eq!(
        operator
            .json(
                "DELETE",
                "/api/v1/operator/session/second-factor",
                json!({ "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let plain = operator
        .at("pbx.test")
        .json("POST", "/api/v1/operator/session", credentials)
        .await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
    assert!(plain.set_cookie.is_some());
    // The organisation's administrator, whose password is the same text, never had a second step.
    let administrator = operator
        .at("office.test")
        .json(
            "POST",
            "/api/v1/session",
            json!({ "email": "admin@example.com", "password": PASSWORD }),
        )
        .await;
    assert!(administrator.set_cookie.is_some(), "{}", administrator.body);

    let log = operator.get("/api/v1/operator/audit?limit=4").await;
    let entries: Vec<(&str, &Value)> = log
        .body
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["action"].as_str().expect("action"),
                &entry["organisation"],
            )
        })
        .collect();
    assert_eq!(
        entries,
        vec![
            ("second_factor.disabled", &Value::Null),
            ("recovery_codes.regenerated", &Value::Null),
            ("recovery_code.used", &Value::Null),
            ("second_factor.enabled", &Value::Null),
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn without_a_master_key_nothing_is_enrolled_and_a_second_step_says_the_key_is_missing() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, mut office) = onboard(&test).await;
    // Another server on the same database, started without the master key.
    let keyless = App::serving_with(&test, OPERATOR_URL, "office.test", None);
    let mut keyless_office = keyless.at("office.test");
    keyless_office.cookie = office.cookie.clone();
    let mut keyless_operator = keyless.at("pbx.test");
    keyless_operator.cookie = operator.cookie.clone();

    for (app, path) in [
        (
            &mut keyless_office,
            "/api/v1/session/second-factor/enrolment",
        ),
        (
            &mut keyless_operator,
            "/api/v1/operator/session/second-factor/enrolment",
        ),
    ] {
        let refused = app.post(path).await;
        assert_eq!(
            refused.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            refused.body
        );
        assert_eq!(error_code(&refused), "master_key");
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("the master key is missing")),
            "{}",
            refused.body
        );
    }
    assert_eq!(
        office.get("/api/v1/session/second-factor").await.body["enabled"],
        false
    );

    // Turned on where the key is, the account signs in no further than its password where it is not.
    let (secret, _, codes, _) = turn_on(&mut office, "/api/v1/session").await;
    let mut browser = keyless.at("office.test");
    let pending = pending_from(
        &browser
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "admin@example.com", "password": PASSWORD }),
            )
            .await,
    );
    for second_step in [
        json!({ "pending": pending, "code": code_in(&secret, 30) }),
        json!({ "pending": pending, "recovery_code": codes[0] }),
    ] {
        let refused = browser
            .json("POST", "/api/v1/session/second-factor", second_step)
            .await;
        assert_eq!(
            refused.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{}",
            refused.body
        );
        assert_eq!(error_code(&refused), "master_key");
        assert_eq!(refused.set_cookie, None);
    }
    // Nothing was counted against it: the same pending sign-in completes where the key is.
    let completed = operator
        .at("office.test")
        .json(
            "POST",
            "/api/v1/session/second-factor",
            json!({ "pending": pending, "code": code_in(&secret, 30) }),
        )
        .await;
    assert_eq!(completed.status, StatusCode::OK, "{}", completed.body);
    assert!(completed.set_cookie.is_some());
    test.finish().await.expect("cleanup");
}

/// A passkey ceremony's options, checked to be marked not to be cached.
fn options_from(reply: &Reply) -> Value {
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert_eq!(reply.cache_control.as_deref(), Some("no-store"));
    reply.body.clone()
}

/// Add a passkey named `name` through `prefix` (`/api/v1/session` or `/api/v1/operator/session`) as the
/// browser `app` at `origin` is signed in, made by `authenticator`, with the account's password at both steps:
/// the passkey as the API answers it.
async fn add_passkey(
    app: &mut App,
    prefix: &str,
    origin: &str,
    authenticator: &mut SoftwareAuthenticator,
    algorithm: Algorithm,
    name: &str,
) -> Value {
    let options = options_from(
        &app.json(
            "POST",
            &format!("{prefix}/passkeys/registration"),
            json!({ "password": PASSWORD }),
        )
        .await,
    );
    let credential = authenticator
        .register(&options, origin, algorithm)
        .expect("an answer");
    let added = app
        .json(
            "POST",
            &format!("{prefix}/passkeys"),
            json!({ "name": name, "password": PASSWORD, "credential": credential }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(added.cache_control.as_deref(), Some("no-store"));
    added.body
}

/// Sign in through `prefix` as the browser `app` at `origin`, with `authenticator`'s passkey `index`.
async fn passkey_sign_in(
    app: &mut App,
    prefix: &str,
    origin: &str,
    authenticator: &mut SoftwareAuthenticator,
    index: usize,
) -> Reply {
    let options = options_from(&app.post(&format!("{prefix}/passkey/options")).await);
    let credential = authenticator
        .sign_in_with(index, &options, origin)
        .expect("an answer");
    app.json("POST", &format!("{prefix}/passkey"), credential)
        .await
}

/// The actions of the newest entries of an audit log page.
fn actions(log: &Reply) -> Vec<String> {
    log.body
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| entry["action"].as_str().expect("action").to_owned())
        .collect()
}

#[tokio::test]
async fn a_user_adds_a_passkey_and_signs_in_with_it_on_the_organisations_hostname_without_a_second_step()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, mut office) = onboard(&test).await;
    // With an authenticator app on, a passkey still signs in on its own.
    turn_on(&mut office, "/api/v1/session").await;
    let origin = "http://office.test";

    // Asking for the options takes the password: a wrong one is 403 and starts no ceremony.
    let refused = office
        .json(
            "POST",
            "/api/v1/session/passkeys/registration",
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    assert_eq!(
        count(&test, "SELECT count(*) FROM passkey_ceremonies").await,
        0
    );
    let options = options_from(
        &office
            .json(
                "POST",
                "/api/v1/session/passkeys/registration",
                json!({ "password": PASSWORD }),
            )
            .await,
    );
    assert_eq!(
        options["rp"],
        json!({ "id": "office.test", "name": "Example Office" })
    );
    assert_eq!(options["user"]["name"], "admin@example.com");
    assert_eq!(options["user"]["displayName"], "Alex Morgan");
    assert_eq!(options["attestation"], "none");
    assert_eq!(
        options["authenticatorSelection"],
        json!({ "residentKey": "required", "requireResidentKey": true, "userVerification": "required" })
    );
    assert_eq!(
        options["pubKeyCredParams"],
        json!([
            { "type": "public-key", "alg": -7 },
            { "type": "public-key", "alg": -8 },
            { "type": "public-key", "alg": -257 }
        ])
    );
    assert_eq!(options["excludeCredentials"], json!([]));
    let mut authenticator = SoftwareAuthenticator::default();
    let credential = authenticator
        .register(&options, origin, Algorithm::Es256)
        .expect("an answer");
    // Adding it takes the password again: a wrong one is 403 and stores nothing, and the right one still
    // finds the ceremony.
    let refused = office
        .json(
            "POST",
            "/api/v1/session/passkeys",
            json!({ "name": "Laptop", "password": "not the password", "credential": credential.clone() }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    assert_eq!(office.get("/api/v1/session/passkeys").await.body, json!([]));
    let added = office
        .json(
            "POST",
            "/api/v1/session/passkeys",
            json!({ "name": "Laptop", "password": PASSWORD, "credential": credential }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(added.cache_control.as_deref(), Some("no-store"));
    assert_eq!(added.body["name"], "Laptop");
    assert_eq!(added.body["hostname"], "office.test");
    assert_eq!(added.body["last_used_at"], Value::Null);
    let id = added.body["id"].as_str().expect("an id").to_owned();
    let listed = office.get("/api/v1/session/passkeys").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body, json!([added.body]));
    // Adding another tells the browser to leave this one out.
    let options = options_from(
        &office
            .json(
                "POST",
                "/api/v1/session/passkeys/registration",
                json!({ "password": PASSWORD }),
            )
            .await,
    );
    assert_eq!(
        options["excludeCredentials"],
        json!([{
            "type": "public-key",
            "id": base64url::encode(&authenticator.credentials[0].credential_id),
            "transports": ["internal"]
        }])
    );

    // A browser without a session signs in with the passkey alone: no password, no code.
    let mut phone = operator.at("office.test");
    let options = options_from(&phone.post("/api/v1/session/passkey/options").await);
    assert_eq!(options["rpId"], "office.test");
    assert_eq!(options["allowCredentials"], json!([]));
    assert_eq!(options["userVerification"], "required");
    assert_eq!(options["timeout"], 300000);
    let credential = authenticator.sign_in(&options, origin).expect("an answer");
    let signed_in = phone
        .json("POST", "/api/v1/session/passkey", credential)
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert_eq!(signed_in.cache_control.as_deref(), Some("no-store"));
    assert!(
        signed_in
            .set_cookie
            .as_deref()
            .is_some_and(|cookie| cookie.starts_with("siphon_pbx_session="))
    );
    assert_eq!(signed_in.body["user"]["email"], "admin@example.com");
    assert_eq!(signed_in.body["organisation"]["name"], "Example Office");
    assert!(signed_in.body.get("second_factor").is_none());
    assert_eq!(phone.get("/api/v1/extensions").await.status, StatusCode::OK);

    // Renaming takes nothing more; deleting takes the password, and a wrong one keeps the passkey.
    let renamed = office
        .json(
            "PUT",
            &format!("/api/v1/session/passkeys/{id}"),
            json!({ "name": "Work laptop" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["name"], "Work laptop");
    let refused = office
        .json(
            "DELETE",
            &format!("/api/v1/session/passkeys/{id}"),
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    let deleted = office
        .json(
            "DELETE",
            &format!("/api/v1/session/passkeys/{id}"),
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(office.get("/api/v1/session/passkeys").await.body, json!([]));
    let again = office
        .json(
            "DELETE",
            &format!("/api/v1/session/passkeys/{id}"),
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);

    assert_eq!(
        actions(&office.get("/api/v1/audit?limit=4").await),
        [
            "passkey.deleted",
            "passkey.renamed",
            "passkey.signed_in",
            "passkey.added"
        ]
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_adds_a_passkey_and_signs_in_with_it_at_the_operator_address() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let origin = "http://pbx.test";
    // A wrong password is 403 when asking for the options and when adding the passkey, and neither starts a
    // ceremony or stores anything.
    let refused = operator
        .json(
            "POST",
            "/api/v1/operator/session/passkeys/registration",
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    assert_eq!(
        count(&test, "SELECT count(*) FROM operator_passkey_ceremonies").await,
        0
    );
    let options = options_from(
        &operator
            .json(
                "POST",
                "/api/v1/operator/session/passkeys/registration",
                json!({ "password": PASSWORD }),
            )
            .await,
    );
    assert_eq!(
        options["rp"],
        json!({ "id": "pbx.test", "name": "SIPhon PBX" })
    );
    assert_eq!(options["user"]["name"], "operator@example.com");
    let mut authenticator = SoftwareAuthenticator::default();
    let credential = authenticator
        .register(&options, origin, Algorithm::Ed25519)
        .expect("an answer");
    let refused = operator
        .json(
            "POST",
            "/api/v1/operator/session/passkeys",
            json!({ "name": "Console key", "password": "not the password", "credential": credential.clone() }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "password");
    assert_eq!(
        count(&test, "SELECT count(*) FROM operator_passkeys").await,
        0
    );
    let added = operator
        .json(
            "POST",
            "/api/v1/operator/session/passkeys",
            json!({ "name": "Console key", "password": PASSWORD, "credential": credential }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let added = added.body;
    assert_eq!(added["hostname"], "pbx.test");
    let id = added["id"].as_str().expect("an id").to_owned();

    let mut laptop = operator.at("pbx.test");
    let signed_in = passkey_sign_in(
        &mut laptop,
        "/api/v1/operator/session",
        origin,
        &mut authenticator,
        0,
    )
    .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert_eq!(signed_in.cache_control.as_deref(), Some("no-store"));
    assert!(
        signed_in
            .set_cookie
            .as_deref()
            .is_some_and(|cookie| cookie.starts_with("siphon_pbx_operator="))
    );
    assert_eq!(signed_in.body["operator"]["email"], "operator@example.com");
    assert_eq!(
        laptop.get("/api/v1/operator/organisations").await.status,
        StatusCode::OK
    );

    // Each site has its own routes.
    for path in [
        "/api/v1/operator/session/passkey/options",
        "/api/v1/operator/session/passkeys/registration",
    ] {
        assert_eq!(
            office.post(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    for path in [
        "/api/v1/session/passkey/options",
        "/api/v1/session/passkeys/registration",
    ] {
        assert_eq!(
            operator.post(path).await.status,
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }

    let renamed = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/session/passkeys/{id}"),
            json!({ "name": "Old console key" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let refused = operator
        .json(
            "DELETE",
            &format!("/api/v1/operator/session/passkeys/{id}"),
            json!({ "password": "not the password" }),
        )
        .await;
    assert_eq!(error_code(&refused), "password");
    let deleted = operator
        .json(
            "DELETE",
            &format!("/api/v1/operator/session/passkeys/{id}"),
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(
        operator.get("/api/v1/operator/session/passkeys").await.body,
        json!([])
    );

    let log = operator.get("/api/v1/operator/audit?limit=4").await;
    assert_eq!(
        actions(&log),
        [
            "passkey.deleted",
            "passkey.renamed",
            "passkey.signed_in",
            "passkey.added"
        ]
    );
    assert!(
        log.body
            .as_array()
            .expect("entries")
            .iter()
            .all(|entry| entry["organisation"] == Value::Null)
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn every_passkey_refusal_answers_its_own_status_and_signs_nobody_in() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let prefix = "/api/v1/session";
    let origin = "http://office.test";
    let mut authenticator = SoftwareAuthenticator::default();
    let laptop = add_passkey(
        &mut office,
        prefix,
        origin,
        &mut authenticator,
        Algorithm::Es256,
        "Laptop",
    )
    .await;

    // Adding a passkey takes a session.
    let mut browser = operator.at("office.test");
    assert_eq!(
        browser
            .post("/api/v1/session/passkeys/registration")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    // Signed for another origin: 403. The ceremony is used up, so the right answer after it is 403 too,
    // saying to start again.
    let options = options_from(&browser.post("/api/v1/session/passkey/options").await);
    let wrong_origin = authenticator
        .sign_in(&options, "https://office.test")
        .expect("an answer");
    let refused = browser
        .json("POST", "/api/v1/session/passkey", wrong_origin)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "passkey");
    assert_eq!(refused.set_cookie, None);
    let right = authenticator.sign_in(&options, origin).expect("an answer");
    let used = browser.json("POST", "/api/v1/session/passkey", right).await;
    assert_eq!(used.status, StatusCode::FORBIDDEN, "{}", used.body);
    assert_eq!(error_code(&used), "passkey_expired");
    assert_eq!(used.set_cookie, None);

    // Not a public key credential: 422. No credential at all: refused as a body.
    let options = options_from(&browser.post("/api/v1/session/passkey/options").await);
    let mut not_a_key = authenticator.sign_in(&options, origin).expect("an answer");
    not_a_key["type"] = json!("password");
    let invalid = browser
        .json("POST", "/api/v1/session/passkey", not_a_key)
        .await;
    assert_eq!(
        invalid.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        invalid.body
    );
    let shapeless = browser
        .json("POST", "/api/v1/session/passkey", json!({ "id": "AQID" }))
        .await;
    assert_eq!(
        shapeless.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        shapeless.body
    );

    // Another account's user handle: 403.
    let options = options_from(&browser.post("/api/v1/session/passkey/options").await);
    let mut someone_else = authenticator.sign_in(&options, origin).expect("an answer");
    someone_else["response"]["userHandle"] = json!(base64url::encode(&[0u8; 16]));
    let refused = browser
        .json("POST", "/api/v1/session/passkey", someone_else)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "passkey");

    // A copy of the authenticator sends a counter that does not go up: 403, and in the log.
    let signed_in = passkey_sign_in(&mut browser, prefix, origin, &mut authenticator, 0).await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    authenticator.credentials[0].sign_count -= 1;
    let mut copy = operator.at("office.test");
    let cloned = passkey_sign_in(&mut copy, prefix, origin, &mut authenticator, 0).await;
    assert_eq!(cloned.status, StatusCode::FORBIDDEN, "{}", cloned.body);
    assert_eq!(error_code(&cloned), "passkey");
    assert_eq!(cloned.set_cookie, None);
    assert_eq!(
        actions(&office.get("/api/v1/audit?limit=1").await),
        ["passkey.possible_clone"]
    );

    // Another organisation's hostname and the operator address know nothing of the office's passkey.
    let elsewhere = passkey_sign_in(
        &mut other,
        prefix,
        "http://other.test",
        &mut authenticator,
        0,
    )
    .await;
    assert_eq!(
        elsewhere.status,
        StatusCode::FORBIDDEN,
        "{}",
        elsewhere.body
    );
    assert_eq!(error_code(&elsewhere), "passkey");
    let mut console = operator.at("pbx.test");
    let at_operator = passkey_sign_in(
        &mut console,
        "/api/v1/operator/session",
        "http://pbx.test",
        &mut authenticator,
        0,
    )
    .await;
    assert_eq!(
        at_operator.status,
        StatusCode::FORBIDDEN,
        "{}",
        at_operator.body
    );
    assert_eq!(error_code(&at_operator), "passkey");
    assert_eq!(at_operator.set_cookie, None);

    // Adding one: a name it cannot have is 422 and leaves the ceremony, an answer for another origin is
    // 403 and uses it up.
    let options = options_from(
        &office
            .json(
                "POST",
                "/api/v1/session/passkeys/registration",
                json!({ "password": PASSWORD }),
            )
            .await,
    );
    let mut second = SoftwareAuthenticator::default();
    let credential = second
        .register(&options, origin, Algorithm::Es256)
        .expect("an answer");
    let unnamed = office
        .json(
            "POST",
            "/api/v1/session/passkeys",
            json!({ "name": " ", "password": PASSWORD, "credential": credential.clone() }),
        )
        .await;
    assert_eq!(
        unnamed.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        unnamed.body
    );
    let mut third = SoftwareAuthenticator::default();
    let wrong_origin = third
        .register(&options, "http://office.test:8080", Algorithm::Es256)
        .expect("an answer");
    let refused = office
        .json(
            "POST",
            "/api/v1/session/passkeys",
            json!({ "name": "Tablet", "password": PASSWORD, "credential": wrong_origin }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "passkey");
    let late = office
        .json(
            "POST",
            "/api/v1/session/passkeys",
            json!({ "name": "Tablet", "password": PASSWORD, "credential": credential }),
        )
        .await;
    assert_eq!(error_code(&late), "passkey_expired");
    // None of it signed the page out.
    assert_eq!(office.get("/api/v1/session").await.status, StatusCode::OK);

    // A passkey that is not the account's is not found.
    let laptop_id = laptop["id"].as_str().expect("an id");
    assert_eq!(
        office
            .json(
                "PUT",
                "/api/v1/session/passkeys/not-an-id",
                json!({ "name": "Mine" })
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator
            .json(
                "DELETE",
                &format!("/api/v1/operator/session/passkeys/{laptop_id}"),
                json!({ "password": PASSWORD }),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office.get("/api/v1/session/passkeys").await.body[0]["name"],
        "Laptop"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_passkeys_work_on_all_its_hostnames_and_its_first_hostname_lists_their_origins()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let office_path = format!("/api/v1/operator/organisations/{office_id}");
    // annex.test comes after office.test, though before it by name.
    for hostname in ["annex.test", "branch.test"] {
        let added = operator
            .json(
                "POST",
                &format!("{office_path}/hostnames"),
                json!({ "hostname": hostname }),
            )
            .await;
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    }
    assert_eq!(
        operator.get(&office_path).await.body["hostnames"],
        json!(["office.test", "annex.test", "branch.test"])
    );

    // The first hostname serves the related origins document: the origin of every hostname of the
    // organisation, as JSON, revalidated on every use.
    let document = operator
        .at("office.test")
        .get("/.well-known/webauthn")
        .await;
    assert_eq!(document.status, StatusCode::OK, "{}", document.body);
    assert_eq!(
        document
            .headers
            .get(header::CONTENT_TYPE)
            .map(|value| value.to_str().expect("ascii")),
        Some("application/json")
    );
    assert_eq!(document.cache_control.as_deref(), Some("no-cache"));
    assert_eq!(
        document.body,
        json!({ "origins": ["http://office.test", "http://annex.test", "http://branch.test"] })
    );
    // Another of its hostnames, the operator address and a host nobody serves have no document.
    for host in ["annex.test", "pbx.test", "unknown.test"] {
        let none = operator.at(host).get("/.well-known/webauthn").await;
        assert_eq!(none.status, StatusCode::NOT_FOUND, "{host}: {}", none.body);
        assert!(none.body.get("origins").is_none(), "{host}: {}", none.body);
    }

    // A passkey added on the second hostname is made for the first, and signs in on the third.
    let mut annex = operator.at("annex.test");
    let signed_in = annex
        .json(
            "POST",
            "/api/v1/session",
            json!({ "email": "admin@example.com", "password": PASSWORD }),
        )
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    let mut authenticator = SoftwareAuthenticator::default();
    let laptop = add_passkey(
        &mut annex,
        "/api/v1/session",
        "http://annex.test",
        &mut authenticator,
        Algorithm::Es256,
        "Laptop",
    )
    .await;
    assert_eq!(laptop["hostname"], "office.test");
    assert_eq!(laptop["usable"], true);
    let mut branch = operator.at("branch.test");
    let signed_in = passkey_sign_in(
        &mut branch,
        "/api/v1/session",
        "http://branch.test",
        &mut authenticator,
        0,
    )
    .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert_eq!(
        branch.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );

    // The first hostname cannot be taken away while the passkey is made for it: 409, naming the passkey.
    let refused = operator
        .delete(&format!("{office_path}/hostnames/office.test"))
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(error_code(&refused), "conflict");
    let reason = refused.body["error"]["message"].as_str().expect("a reason");
    assert!(reason.contains("Laptop"), "{reason}");
    assert_eq!(
        operator.get(&office_path).await.body["hostnames"],
        json!(["office.test", "annex.test", "branch.test"])
    );
    // Once the passkey is deleted it can be, and the hostname added after it is the first.
    let id = laptop["id"].as_str().expect("an id");
    let deleted = annex
        .json(
            "DELETE",
            &format!("/api/v1/session/passkeys/{id}"),
            json!({ "password": PASSWORD }),
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    let removed = operator
        .delete(&format!("{office_path}/hostnames/office.test"))
        .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let document = operator.at("annex.test").get("/.well-known/webauthn").await;
    assert_eq!(document.status, StatusCode::OK, "{}", document.body);
    assert_eq!(
        document.body,
        json!({ "origins": ["http://annex.test", "http://branch.test"] })
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_passkey_sign_in_started_on_one_hostname_is_not_found_on_another_of_the_same_organisation()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let added = operator
        .json(
            "POST",
            &format!("/api/v1/operator/organisations/{office_id}/hostnames"),
            json!({ "hostname": "annex.test" }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let mut authenticator = SoftwareAuthenticator::default();
    add_passkey(
        &mut office,
        "/api/v1/session",
        "http://office.test",
        &mut authenticator,
        Algorithm::Es256,
        "Laptop",
    )
    .await;

    // Options asked for on office.test, answered with annex.test's origin and sent to annex.test: the
    // ceremony is not found there, as if it had expired.
    let mut started_here = operator.at("office.test");
    let options = options_from(&started_here.post("/api/v1/session/passkey/options").await);
    let elsewhere = authenticator
        .sign_in(&options, "http://annex.test")
        .expect("an answer");
    let refused = operator
        .at("annex.test")
        .json("POST", "/api/v1/session/passkey", elsewhere)
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "passkey_expired");
    assert_eq!(refused.set_cookie, None);
    // It still waits on office.test, and signs in there.
    let here = authenticator
        .sign_in(&options, "http://office.test")
        .expect("an answer");
    let signed_in = started_here
        .json("POST", "/api/v1/session/passkey", here)
        .await;
    assert_eq!(signed_in.status, StatusCode::OK, "{}", signed_in.body);
    assert!(signed_in.set_cookie.is_some());
    test.finish().await.expect("cleanup");
}

/// What a `SELECT count(*)` query counts.
async fn count(test: &TestDatabase, query: &str) -> i64 {
    test.database
        .get()
        .await
        .expect("connection")
        .query_one(query, &[])
        .await
        .expect("count")
        .get(0)
}

/// Make `waiting` passkey sign-ins wait on `hostname` for the next five minutes, as if that many browsers
/// had asked for options there: on the organisation `tenant`, or with none at the operator address.
async fn wait_sign_ins(
    test: &TestDatabase,
    tenant: Option<&siphon_pbx_core::TenantId>,
    hostname: &str,
    waiting: usize,
) {
    let waiting = i64::try_from(waiting).unwrap();
    let connection = test.database.get().await.expect("connection");
    match tenant {
        Some(tenant) => {
            connection
                .execute(
                    "INSERT INTO passkey_ceremonies (challenge_hash, purpose, tenant_id, rp_id, expires_at)
                     SELECT decode(lpad(to_hex(n), 64, '0'), 'hex'), 'sign_in', $1::text::uuid, $2,
                            now() + interval '5 minutes'
                     FROM generate_series(1::bigint, $3) AS n",
                    &[&tenant.as_str(), &hostname, &waiting],
                )
                .await
        }
        None => {
            connection
                .execute(
                    "INSERT INTO operator_passkey_ceremonies (challenge_hash, purpose, rp_id, expires_at)
                     SELECT decode(lpad(to_hex(n), 64, '0'), 'hex'), 'sign_in', $1, now() + interval '5 minutes'
                     FROM generate_series(1::bigint, $2) AS n",
                    &[&hostname, &waiting],
                )
                .await
        }
    }
    .expect("sign-ins waiting");
}

#[tokio::test]
async fn passkey_sign_ins_past_the_limit_on_a_site_answer_429_until_the_waiting_ones_expire() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let limit = siphon_pbx_core::passkeys::SIGN_IN_CEREMONY_LIMIT;
    let lifetime = siphon_pbx_core::passkeys::CEREMONY_LIFETIME.as_secs();
    let office_id = tenant_of(&test, "office.test").await;
    wait_sign_ins(&test, Some(&office_id), "office.test", limit).await;

    // The next sign-in there is refused with 429, says to try again once the waiting ones have expired, and
    // writes nothing.
    let mut browser = operator.at("office.test");
    let refused = browser.post("/api/v1/session/passkey/options").await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.body
    );
    assert_eq!(error_code(&refused), "too_many_passkey_sign_ins");
    assert_eq!(retry_after(&refused), lifetime);
    assert_eq!(
        count(&test, "SELECT count(*) FROM passkey_ceremonies").await,
        i64::try_from(limit).unwrap()
    );
    // Adding a passkey is behind a session and the password, and is not held back; nor is another
    // organisation's hostname.
    options_from(
        &office
            .json(
                "POST",
                "/api/v1/session/passkeys/registration",
                json!({ "password": PASSWORD }),
            )
            .await,
    );
    options_from(&other.post("/api/v1/session/passkey/options").await);

    // The operator address has a limit of its own.
    options_from(
        &operator
            .post("/api/v1/operator/session/passkey/options")
            .await,
    );
    wait_sign_ins(&test, None, "pbx.test", limit - 1).await;
    let mut console = operator.at("pbx.test");
    let refused = console
        .post("/api/v1/operator/session/passkey/options")
        .await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.body
    );
    assert_eq!(error_code(&refused), "too_many_passkey_sign_ins");
    assert_eq!(retry_after(&refused), lifetime);
    assert_eq!(
        count(
            &test,
            "SELECT count(*) FROM operator_passkey_ceremonies WHERE purpose = 'sign_in'"
        )
        .await,
        i64::try_from(limit).unwrap()
    );
    test.finish().await.expect("cleanup");
}

/// The seconds a reply's `Retry-After` says to wait.
fn retry_after(reply: &Reply) -> u64 {
    reply
        .headers
        .get(header::RETRY_AFTER)
        .expect("a Retry-After header")
        .to_str()
        .expect("ascii")
        .parse()
        .expect("whole seconds")
}

#[tokio::test]
async fn ten_wrong_codes_in_a_row_answer_429_with_when_to_try_again_and_sign_nobody_out() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    for (app, prefix, email, audit) in [
        (
            &mut office,
            "/api/v1/session",
            "admin@example.com",
            "/api/v1/audit?limit=1",
        ),
        (
            &mut operator,
            "/api/v1/operator/session",
            "operator@example.com",
            "/api/v1/operator/audit?limit=1",
        ),
    ] {
        let (secret, _, codes, _) = turn_on(app, prefix).await;
        let credentials = json!({ "email": email, "password": PASSWORD });
        let second_step = format!("{prefix}/second-factor");
        let mut browser = app.at(&app.host);

        // Ten wrong codes over two pending sign-ins: nine answer 403, the tenth 429.
        let mut answers = Vec::new();
        let mut last = None;
        for _ in 0..2 {
            let pending = pending_from(&browser.json("POST", prefix, credentials.clone()).await);
            for _ in 0..5 {
                let reply = browser
                    .json(
                        "POST",
                        &second_step,
                        json!({ "pending": pending, "recovery_code": "0000-0000-0000-0000" }),
                    )
                    .await;
                answers.push((reply.status.as_u16(), error_code(&reply).to_owned()));
                last = Some(reply);
            }
        }
        let expected: Vec<(u16, String)> = [
            (403, "second_factor"),
            (403, "second_factor"),
            (403, "second_factor"),
            (403, "second_factor"),
            (403, "sign_in_again"),
            (403, "second_factor"),
            (403, "second_factor"),
            (403, "second_factor"),
            (403, "second_factor"),
            (429, "second_factor_locked"),
        ]
        .into_iter()
        .map(|(status, code)| (status, code.to_owned()))
        .collect();
        assert_eq!(answers, expected, "{prefix}");
        let locked = last.expect("an answer");
        assert_eq!(locked.set_cookie, None);
        let seconds = retry_after(&locked);
        assert!((840..=900).contains(&seconds), "Retry-After: {seconds}");
        assert!(
            locked.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("try again in 15 minutes")),
            "{}",
            locked.body
        );

        // While it is locked, the app's right code and an unused recovery code are refused the same way.
        for right in [
            json!({ "code": code_in(&secret, 30) }),
            json!({ "recovery_code": codes[0] }),
        ] {
            let pending = pending_from(&browser.json("POST", prefix, credentials.clone()).await);
            let mut body = right;
            body["pending"] = json!(pending);
            let refused = browser.json("POST", &second_step, body).await;
            assert_eq!(
                refused.status,
                StatusCode::TOO_MANY_REQUESTS,
                "{}",
                refused.body
            );
            assert_eq!(error_code(&refused), "second_factor_locked");
            assert!(retry_after(&refused) <= 900);
            assert_eq!(refused.set_cookie, None);
        }

        // The browser that turned it on is still signed in, and the lock is in the log.
        let status = app.get(&second_step).await;
        assert_eq!(status.status, StatusCode::OK, "{}", status.body);
        assert_eq!(status.body["recovery_codes_left"], 10);
        let log = app.get(audit).await;
        assert_eq!(
            log.body[0]["action"], "second_factor.locked",
            "{}",
            log.body
        );
        assert_eq!(log.body[0]["subject"], email);
    }
    test.finish().await.expect("cleanup");
}

/// Registration state no longer reaches siphon-pbx over HTTP: the routes siphon-sip's script used to push
/// it to are gone, with the right token too, answered exactly as a path that never existed is. It comes
/// over the control plane instead.
///
/// The provisioning route beside them, read with the same token, is the positive control: without it a
/// stack that mounted no internal route at all would pass.
#[tokio::test]
async fn registration_state_has_no_http_route_any_more() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut server = App::new(&test).with_registration_token("t0ken");
    let body = json!({ "aor": "sip:201@office.test", "contacts": [] });
    let never = server
        .push(
            "/internal/never-a-route",
            Some("t0ken"),
            false,
            body.clone(),
        )
        .await;
    assert!(!never.status.is_success(), "{}", never.status);
    for path in ["/internal/registrations", "/internal/trunk-registrations"] {
        let pushed = server.push(path, Some("t0ken"), false, body.clone()).await;
        assert_eq!(
            (pushed.status, &pushed.body),
            (never.status, &never.body),
            "{path} is answered differently from a path that was never a route"
        );
    }
    let served = server
        .fetch("/internal/gateways", Some("t0ken"), false)
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    test.finish().await.expect("cleanup");
}

/// A Teams SBC serves Microsoft's three proxies to siphon-sip as one `teams` group, tried in Microsoft's
/// order and probed with OPTIONS from the SBC's own FQDN; a deployment that is not one serves exactly the
/// trunks it always did, row for row.
#[tokio::test]
async fn a_teams_sbc_serves_microsofts_proxies_as_a_probed_group_beside_the_trunks() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier",
                "direction": "outbound",
                "host": "carrier.example",
                "port": 5060,
                "transport": "udp",
                "authentication": "digest",
                "username": "office-pbx",
                "password": "the carrier's shared secret",
                "realm": "carrier.example",
                "registers": false
            }),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    let trunk_id = trunk.body["id"].as_str().expect("id").to_owned();
    let trunk_row = json!({
        "group": trunk_id,
        "uri": "sip:carrier.example:5060",
        "transport": "udp",
        "username": "office-pbx",
        "password": "the carrier's shared secret",
        "enabled": true,
    });

    // Not a Teams SBC: the trunk alone, and no field it did not carry before.
    let mut without = office.with_registration_token("t0ken");
    let served = without
        .fetch("/internal/gateways", Some("t0ken"), false)
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    assert_eq!(
        served.body,
        json!({ "version": "1", "gateways": [trunk_row.clone()] })
    );

    // A Teams SBC: the same trunk row, then Microsoft's proxies, each over TLS, in their own order.
    let mut with = without.as_a_teams_sbc("sbc.example.com");
    let served = with.fetch("/internal/gateways", Some("t0ken"), false).await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let teams_row = |host: &str, priority: u32| {
        json!({
            "group": "teams",
            "uri": format!("sip:{host}:5061;transport=tls"),
            "transport": "tls",
            "priority": priority,
            "probe": true,
            "probe_interval_secs": 60,
            "probe_from_domain": "sbc.example.com",
            "enabled": true,
        })
    };
    assert_eq!(
        served.body,
        json!({
            "version": "1",
            "gateways": [
                trunk_row.clone(),
                teams_row("sip.pstnhub.microsoft.com", 1),
                teams_row("sip2.pstnhub.microsoft.com", 2),
                teams_row("sip3.pstnhub.microsoft.com", 3),
            ]
        })
    );
    // An SBC that names the authority Microsoft's certificates chain to has each proxy verified, probe and
    // all; the trunk's row is untouched, so verification is turned on for Microsoft and nobody else.
    let mut verifying = without
        .as_a_teams_sbc_verifying("sbc.example.com", Some("/etc/siphon/teams/microsoft.pem"));
    let served = verifying
        .fetch("/internal/gateways", Some("t0ken"), false)
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let verified_row = |host: &str, priority: u32| {
        let mut row = teams_row(host, priority);
        row["verify_server"] = json!(true);
        row
    };
    assert_eq!(
        served.body,
        json!({
            "version": "1",
            "gateways": [
                trunk_row,
                verified_row("sip.pstnhub.microsoft.com", 1),
                verified_row("sip2.pstnhub.microsoft.com", 2),
                verified_row("sip3.pstnhub.microsoft.com", 3),
            ]
        })
    );
    // The token still gates it: Microsoft's proxies are not served to a stranger either.
    assert_eq!(
        with.fetch("/internal/gateways", None, false).await.status,
        StatusCode::UNAUTHORIZED
    );
    test.finish().await.expect("cleanup");
}

/// A trunk with no port is served to siphon-sip with no port in its URIs, so SRV applies; the same
/// trunk with a port keeps it. Each half is the other's positive control.
#[tokio::test]
async fn a_trunk_with_no_port_is_served_to_siphon_sip_without_one_and_a_trunk_with_a_port_keeps_it()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let mut ids = Vec::new();
    for (name, host, port) in [
        ("Portless", "carrier.test", None),
        ("Ported", "ported.test", Some(5080)),
    ] {
        let mut body = json!({
            "name": name,
            "direction": "both",
            "host": host,
            "transport": "udp",
            "authentication": "digest",
            "username": "office-pbx",
            "password": "the carrier's shared secret",
            "realm": host,
            "registers": true
        });
        if let Some(port) = port {
            body["port"] = json!(port);
        }
        let trunk = office.json("POST", "/api/v1/trunks", body).await;
        assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
        ids.push(trunk.body["id"].as_str().expect("id").to_owned());
    }
    let mut server = office.with_registration_token("t0ken");
    server.beat_for_trunks().await;

    let gateways = server
        .fetch("/internal/gateways", Some("t0ken"), false)
        .await;
    assert_eq!(gateways.status, StatusCode::OK, "{}", gateways.body);
    let uri_of = |body: &Value, key: &str, id: &str| {
        body[key]
            .as_array()
            .expect("rows")
            .iter()
            .find(|entry| entry.get("group").map(|group| group == id).unwrap_or(false))
            .and_then(|entry| entry.get("uri").or_else(|| entry.get("registrar")))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    assert_eq!(
        uri_of(&gateways.body, "gateways", &ids[0]).as_deref(),
        Some("sip:carrier.test")
    );
    assert_eq!(
        uri_of(&gateways.body, "gateways", &ids[1]).as_deref(),
        Some("sip:ported.test:5080")
    );

    let registrants = server
        .fetch("/internal/registrants", Some("t0ken"), false)
        .await;
    assert_eq!(registrants.status, StatusCode::OK, "{}", registrants.body);
    let registrar_of = |aor: &str| {
        registrants.body["registrants"]
            .as_array()
            .expect("rows")
            .iter()
            .find(|entry| entry["aor"] == aor)
            .and_then(|entry| entry["registrar"].as_str())
            .map(str::to_owned)
    };
    assert_eq!(
        registrar_of("sip:office-pbx@carrier.test").as_deref(),
        Some("sip:carrier.test")
    );
    assert_eq!(
        registrar_of("sip:office-pbx@ported.test").as_deref(),
        Some("sip:ported.test:5080")
    );
}

/// The trunk siphon-sip registers to reaches it over the internal route, with its password in the
/// clear, and nobody else can read it.
///
/// One test covers the refusals and the success, because a refusal on its own proves nothing here: an
/// endpoint that answered `401` to everybody, or that was never mounted at all, would pass half of it.
#[tokio::test]
async fn the_trunks_to_register_to_are_served_to_siphon_sip_and_to_nobody_else() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier",
                "direction": "both",
                "host": "carrier.example",
                "port": 5060,
                "transport": "udp",
                "authentication": "digest",
                "username": "office-pbx",
                "password": "the carrier's shared secret",
                "realm": "carrier.example",
                "registers": true,
                "registration_interval_secs": 600,
                "source_networks": ["198.51.100.0/24"]
            }),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    let trunk_id = trunk.body["id"].as_str().expect("id").to_owned();

    let path = "/internal/registrants";
    let mut server = office.with_registration_token("t0ken");

    // Without the token, with the wrong one, or from a browser: refused, and the refusal carries
    // nothing of the trunk.
    for (token, origin) in [(None, false), (Some("nope"), false), (Some("t0ken"), true)] {
        let refused = server.fetch(path, token, origin).await;
        assert_eq!(
            refused.status,
            StatusCode::UNAUTHORIZED,
            "{token:?} {origin}"
        );
        assert!(
            !refused.body.to_string().contains("shared secret"),
            "a refusal carried the password: {}",
            refused.body
        );
    }

    // The same request with the token, once this node has taken its trunks: the trunk, once, in the shape
    // the contract describes.
    server.beat_for_trunks().await;
    let served = server.fetch(path, Some("t0ken"), false).await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    assert_eq!(served.body["version"], "1");
    assert_eq!(served.cache_control.as_deref(), Some("no-store"));
    let rows = served.body["registrants"]
        .as_array()
        .expect("registrants")
        .clone();
    assert_eq!(rows.len(), 1, "{}", served.body);
    let row = &rows[0];
    assert_eq!(row["aor"], "sip:office-pbx@carrier.example");
    assert_eq!(row["registrar"], "sip:carrier.example:5060");
    assert_eq!(row["username"], "office-pbx");
    assert_eq!(row["password"], "the carrier's shared secret");
    assert_eq!(row["realm"], "carrier.example");
    assert_eq!(row["interval"], 600);
    assert_eq!(row["transport"], "udp");
    assert_eq!(row["enabled"], true);
    // The contact is siphon-sip's to fill with its advertised address, and a registrant row's gateway
    // is read by nothing upstream — the link that is honoured runs the other way.
    assert!(row.get("contact").is_none(), "{row}");
    assert!(row.get("gateway").is_none(), "{row}");

    // The egress destination carries the credential itself rather than naming this registration: on a
    // node that does not register the trunk, siphon-sip would find no registration to borrow it from.
    let gateways = server
        .fetch("/internal/gateways", Some("t0ken"), false)
        .await;
    assert_eq!(gateways.status, StatusCode::OK, "{}", gateways.body);
    let destination = gateways.body["gateways"]
        .as_array()
        .expect("gateways")
        .iter()
        .find(|entry| entry["group"] == json!(trunk_id))
        .expect("the trunk's own destination")
        .clone();
    assert_eq!(destination["username"], "office-pbx");
    assert_eq!(destination["password"], "the carrier's shared secret");
    assert!(destination.get("registers").is_none(), "{destination}");

    // Turned off: the row leaves the list, which siphon-sip reconciles by de-registering it. Sending it
    // back with `enabled: false` would mean the same thing to siphon-sip, so an absent row is the one
    // way of saying it.
    let stopped = office
        .json(
            "PUT",
            &format!("/api/v1/trunks/{trunk_id}"),
            json!({
                "name": "Carrier",
                "direction": "both",
                "host": "carrier.example",
                "port": 5060,
                "transport": "udp",
                "authentication": "digest",
                "username": "office-pbx",
                "registers": false,
                "source_networks": ["198.51.100.0/24"]
            }),
        )
        .await;
    assert_eq!(stopped.status, StatusCode::OK, "{}", stopped.body);
    server.beat_for_trunks().await;
    let served = server.fetch(path, Some("t0ken"), false).await;
    assert_eq!(served.body["registrants"], json!([]), "{}", served.body);

    // On again, then deleted: gone from the list too, so the answer is the complete desired state and
    // not a delta that could quietly go stale.
    let again = office
        .json(
            "PUT",
            &format!("/api/v1/trunks/{trunk_id}"),
            json!({
                "name": "Carrier",
                "direction": "both",
                "host": "carrier.example",
                "port": 5060,
                "transport": "udp",
                "authentication": "digest",
                "username": "office-pbx",
                "registers": true,
                "source_networks": ["198.51.100.0/24"]
            }),
        )
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    server.beat_for_trunks().await;
    let served = server.fetch(path, Some("t0ken"), false).await;
    assert_eq!(served.body["registrants"].as_array().map(Vec::len), Some(1));
    let removed = office.delete(&format!("/api/v1/trunks/{trunk_id}")).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    server.beat_for_trunks().await;
    let served = server.fetch(path, Some("t0ken"), false).await;
    assert_eq!(served.body["registrants"], json!([]), "{}", served.body);

    test.finish().await.expect("cleanup");
}

/// A registering trunk, as the Trunks page creates one, named `name` with account `username`.
fn registering_account(name: &str, username: &str) -> serde_json::Value {
    json!({
        "name": name,
        "direction": "both",
        "host": "carrier.example",
        "transport": "udp",
        "authentication": "digest",
        "username": username,
        "password": "the carrier's shared secret",
        "registers": true,
        "source_networks": []
    })
}

/// The accounts a node's siphon-sip is served to register, sorted.
async fn served_accounts(server: &mut App, path: &str) -> (StatusCode, Vec<String>) {
    let served = server.fetch(path, Some("t0ken"), false).await;
    let mut accounts: Vec<String> = served.body["registrants"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|row| row["username"].as_str().expect("username").to_owned())
                .collect()
        })
        .unwrap_or_default();
    accounts.sort();
    (served.status, accounts)
}

/// Until this node has decided which trunks it owns, siphon-sip is answered `503` and keeps what it
/// registers, never an empty list: siphon-sip de-registers everything an empty answer leaves out, so the
/// first poll after every upgrade would take every trunk down.
///
/// **Remove the `has_run` refusal from `internal::registrants` and this fails**: the first fetch then
/// answers `200 []`.
#[tokio::test]
async fn a_node_that_has_not_decided_its_trunks_yet_refuses_rather_than_serving_none() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            registering_account("Carrier", "office-pbx"),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    let mut server = office.with_registration_token("t0ken");
    let early = server
        .fetch("/internal/registrants", Some("t0ken"), false)
        .await;
    assert_eq!(
        early.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        early.body
    );
    // The positive control: the same server, once it has beaten, serves the trunk.
    server.beat_for_trunks().await;
    assert_eq!(
        served_accounts(&mut server, "/internal/registrants").await,
        (StatusCode::OK, vec!["office-pbx".to_owned()])
    );
    test.finish().await.expect("cleanup");
}

/// A poll for another node's trunks is refused `409`, so a siphon-sip that reached the wrong siphon-pbx
/// keeps what it holds. A default node's own poll names no node, because a single-node deployment's
/// rendered URL is what it always was; a named node's must name it.
#[tokio::test]
async fn a_poll_naming_another_node_is_refused_and_one_naming_this_node_is_served() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            registering_account("Carrier", "office-pbx"),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);

    // The default node: served with no node named, or with its own name; refused another's.
    let mut default = office.with_registration_token("t0ken");
    default.beat_for_trunks().await;
    for path in [
        "/internal/registrants",
        "/internal/registrants?node=siphon-pbx",
    ] {
        assert_eq!(
            served_accounts(&mut default, path).await,
            (StatusCode::OK, vec!["office-pbx".to_owned()]),
            "{path}"
        );
    }
    let refused = default
        .fetch(
            "/internal/registrants?node=pbx-node-b",
            Some("t0ken"),
            false,
        )
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert!(
        !refused.body.to_string().contains("shared secret"),
        "{}",
        refused.body
    );

    // A named node: served when it is named, refused when another node or none is.
    let mut named = office
        .with_registration_token("t0ken")
        .as_node("pbx-node-a");
    named.beat_for_trunks().await;
    assert_eq!(
        served_accounts(&mut named, "/internal/registrants?node=pbx-node-a").await,
        (StatusCode::OK, vec!["office-pbx".to_owned()])
    );
    for path in [
        "/internal/registrants",
        "/internal/registrants?node=siphon-pbx",
    ] {
        let refused = named.fetch(path, Some("t0ken"), false).await;
        assert_eq!(refused.status, StatusCode::CONFLICT, "{path}");
    }
    test.finish().await.expect("cleanup");
}

/// Two nodes on one database each serve their own siphon-sip their own share of the registering trunks,
/// and between them every trunk exactly once. Every node serves every carrier to call out through, each
/// with its own credential, since a node that does not register a trunk has no registration to answer a
/// carrier's challenge from.
#[tokio::test]
async fn two_nodes_each_serve_their_own_siphon_sip_their_own_trunks_and_every_carrier() {
    use siphon_pbx_core::instances::{self, NodeId, Role};
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    for (name, account) in [
        ("One", "account-1"),
        ("Two", "account-2"),
        ("Three", "account-3"),
    ] {
        let trunk = office
            .json("POST", "/api/v1/trunks", registering_account(name, account))
            .await;
        assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    }
    // Both nodes are running and serve a siphon-sip, as the binary registers such a process.
    let role = Role {
        registers_trunks: true,
        cluster_address: None,
    };
    for node in ["pbx-node-a", "pbx-node-b"] {
        instances::register(
            &test.database,
            &NodeId::parse(node).expect("node id"),
            &role,
            "test",
            siphon_pbx_core::migrate::latest_version(),
        )
        .await
        .expect("register the node");
    }
    let mut first = office
        .with_registration_token("t0ken")
        .as_node("pbx-node-a");
    let mut second = office
        .with_registration_token("t0ken")
        .as_node("pbx-node-b");
    first.beat_for_trunks().await;
    second.beat_for_trunks().await;
    let (status, a) = served_accounts(&mut first, "/internal/registrants?node=pbx-node-a").await;
    assert_eq!(status, StatusCode::OK);
    let (status, b) = served_accounts(&mut second, "/internal/registrants?node=pbx-node-b").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((a.len(), b.len()), (2, 1), "{a:?} {b:?}");
    let mut every: Vec<String> = a.iter().chain(&b).cloned().collect();
    every.sort();
    assert_eq!(every, ["account-1", "account-2", "account-3"]);

    // The Trunks page says which node registers each.
    let listed = office.get("/api/v1/trunks").await;
    let mut owners: Vec<String> = listed
        .body
        .as_array()
        .expect("trunks")
        .iter()
        .map(|trunk| trunk["owner_node"].as_str().expect("an owner").to_owned())
        .collect();
    owners.sort();
    assert_eq!(owners, ["pbx-node-a", "pbx-node-a", "pbx-node-b"]);

    // Every carrier on the node that registers only one of them, each with its credential.
    let gateways = second
        .fetch("/internal/gateways", Some("t0ken"), false)
        .await;
    assert_eq!(gateways.status, StatusCode::OK, "{}", gateways.body);
    let rows = gateways.body["gateways"].as_array().expect("gateways");
    assert_eq!(rows.len(), 3, "{}", gateways.body);
    for row in rows {
        assert_eq!(row["password"], "the carrier's shared secret", "{row}");
        assert!(row["username"].is_string(), "{row}");
        assert!(row.get("registers").is_none(), "{row}");
    }
    test.finish().await.expect("cleanup");
}

/// A registering trunk can be pinned to a node by its id, and the pin is checked like any other setting:
/// a malformed node id, or a pin on a trunk that does not register, is refused.
#[tokio::test]
async fn a_registering_trunk_can_prefer_a_node_and_a_pin_that_means_nothing_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let mut pinned = registering_account("Carrier", "office-pbx");
    pinned["preferred_node"] = json!("pbx-node-b");
    let created = office.json("POST", "/api/v1/trunks", pinned.clone()).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["preferred_node"], "pbx-node-b");
    assert_eq!(created.body["owner_node"], serde_json::Value::Null);

    let mut malformed = pinned.clone();
    malformed["name"] = json!("Malformed");
    malformed["preferred_node"] = json!("node ${HOME}");
    let refused = office.json("POST", "/api/v1/trunks", malformed).await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );

    let mut not_registering = pinned;
    not_registering["name"] = json!("Not registering");
    not_registering["registers"] = json!(false);
    let refused = office
        .json("POST", "/api/v1/trunks", not_registering.clone())
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    // The control: the same trunk without the pin is fine.
    not_registering["preferred_node"] = serde_json::Value::Null;
    let created = office.json("POST", "/api/v1/trunks", not_registering).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    test.finish().await.expect("cleanup");
}

/// A registering trunk can send its calls out from the node that registers it; the setting is off unless
/// asked for, read back as set, and refused on a trunk that does not register, which no node owns.
#[tokio::test]
async fn a_registering_trunk_can_send_its_calls_out_from_its_owner_and_no_other_trunk_can() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let plain = office
        .json(
            "POST",
            "/api/v1/trunks",
            registering_account("Default", "office-pbx"),
        )
        .await;
    assert_eq!(plain.status, StatusCode::CREATED, "{}", plain.body);
    assert_eq!(plain.body["outbound_via_owner"], false);

    let mut via_owner = registering_account("Carrier", "office-pbx-2");
    via_owner["outbound_via_owner"] = json!(true);
    let created = office
        .json("POST", "/api/v1/trunks", via_owner.clone())
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["outbound_via_owner"], true);
    let id = created.body["id"].as_str().expect("an id").to_owned();
    let read = office.get(&format!("/api/v1/trunks/{id}")).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["outbound_via_owner"], true, "{}", read.body);

    let mut not_registering = via_owner;
    not_registering["name"] = json!("Not registering");
    not_registering["registers"] = json!(false);
    let refused = office
        .json("POST", "/api/v1/trunks", not_registering.clone())
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    // The control: the same trunk without the setting is fine.
    not_registering["outbound_via_owner"] = json!(false);
    let created = office.json("POST", "/api/v1/trunks", not_registering).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    test.finish().await.expect("cleanup");
}

/// A stack that cannot open its sealed passwords answers `503`, never an empty list: siphon-sip
/// reconciles an empty `200` by de-registering every trunk it holds, so an outage served as "no
/// trunks" would take the carriers down with it.
#[tokio::test]
async fn trunks_that_cannot_be_opened_are_refused_rather_than_served_as_none() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier",
                "direction": "both",
                "host": "carrier.example",
                "transport": "udp",
                "authentication": "digest",
                "username": "office-pbx",
                "password": "the carrier's shared secret",
                "registers": true,
                "source_networks": ["198.51.100.0/24"]
            }),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);

    // The positive control beside it: the same database and the same trunk, served by a server that
    // holds the key. Without it a `503` would read the same whether the key was missing or the route
    // was never there.
    let mut keyed = office.with_registration_token("t0ken");
    keyed.beat_for_trunks().await;
    let served = keyed
        .fetch("/internal/registrants", Some("t0ken"), false)
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    assert_eq!(served.body["registrants"].as_array().map(Vec::len), Some(1));

    let mut keyless = office.without_master_key().with_registration_token("t0ken");
    let refused = keyless
        .fetch("/internal/registrants", Some("t0ken"), false)
        .await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );

    test.finish().await.expect("cleanup");
}

/// Saving a trunk asks siphon-sip to re-read what siphon-pbx serves it, instead of leaving the change to
/// be found on the next poll.
///
/// **Delete the `refresh_soon()` call from any of the three handlers and this fails**, which is what it is
/// for: the effect is otherwise invisible from outside the process, and a test that only watched the poll
/// would pass with the whole thing removed.
#[tokio::test]
async fn saving_or_deleting_a_trunk_asks_siphon_sip_to_read_it_now() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    // Held as its own handle, so reading the count does not borrow the app the requests go through.
    let refresh = Arc::clone(&office.state.provisioning_refresh);
    let ownership = Arc::clone(&office.state.trunk_ownership);
    // Every trunk write asks for both, a re-read and a new ownership beat, and nothing else asks for either.
    let asked = || {
        assert_eq!(
            refresh.raised(),
            ownership.asked(),
            "a trunk write asked for a re-read and not for an ownership beat, or the other way round"
        );
        refresh.raised()
    };
    assert_eq!(asked(), 0);

    let settings = json!({
        "name": "Carrier",
        "direction": "both",
        "host": "carrier.example",
        "transport": "udp",
        "authentication": "digest",
        "username": "office-pbx",
        "password": "the carrier's shared secret",
        "registers": true,
        "source_networks": ["198.51.100.0/24"]
    });
    let created = office
        .json("POST", "/api/v1/trunks", settings.clone())
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(asked(), 1, "creating a trunk asked for nothing");
    let id = created.body["id"].as_str().expect("id").to_owned();

    let mut changed = settings.clone();
    changed["registers"] = json!(false);
    let updated = office
        .json("PUT", &format!("/api/v1/trunks/{id}"), changed)
        .await;
    assert_eq!(updated.status, StatusCode::OK, "{}", updated.body);
    assert_eq!(asked(), 2, "changing a trunk asked for nothing");

    let removed = office.delete(&format!("/api/v1/trunks/{id}")).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(asked(), 3, "deleting a trunk asked for nothing");

    // The control that makes the three counts mean something: a write that is not a trunk does not ask.
    // Without this the assertions above would hold just as well for a nudge raised on every request.
    let extension = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "204", "name": "Reception" }),
        )
        .await;
    assert!(
        extension.status.is_success(),
        "{} {}",
        extension.status,
        extension.body
    );
    assert_eq!(
        asked(),
        3,
        "something that is not a trunk asked for a re-read"
    );

    // And a trunk the server refused is not a change to apply either.
    let refused = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({ "name": "", "direction": "both", "host": "carrier.example",
                    "transport": "udp", "authentication": "ip", "source_networks": [] }),
        )
        .await;
    assert!(
        refused.status.is_client_error(),
        "{} {}",
        refused.status,
        refused.body
    );
    assert_eq!(asked(), 3, "a refused trunk asked for a re-read");

    test.finish().await.expect("cleanup");
}

/// Every route that changes what siphon-sip's credential view returns asks this node to flush siphon-sip's
/// cache of it once the write has committed, and nothing else asks.
///
/// **Delete the `credential_cache.changed()` call from any of these handlers and this fails by name.** The
/// change is recorded in the database as well (the core tests prove that, for every node), so a missing
/// nudge would only make this node wait out the next pass; this is what keeps "at once" true on the node
/// that took the write.
#[tokio::test]
async fn every_write_that_changes_a_sip_credential_asks_for_siphon_sips_cache_of_it_to_be_dropped()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let sync = Arc::clone(&office.state.credential_cache);
    let asked = || sync.raised();
    assert_eq!(asked(), 0);
    let office_id = tenant_of(&test, "office.test").await;

    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(asked(), 1, "setting the SIP domain asked for nothing");

    // The control that makes every count below mean something: creating an extension gives it no
    // credential, so nothing siphon-sip reads changed and nothing is asked for.
    let extension = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "204", "name": "Reception" }),
        )
        .await;
    assert!(extension.status.is_success(), "{}", extension.body);
    assert_eq!(asked(), 1, "creating an extension asked for a flush");

    let issued = office.post("/api/v1/extensions/204/credential").await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    assert_eq!(asked(), 2, "issuing a credential asked for nothing");
    let reset = office.post("/api/v1/extensions/204/credential").await;
    assert_eq!(reset.status, StatusCode::CREATED, "{}", reset.body);
    assert_eq!(asked(), 3, "resetting a credential asked for nothing");
    let revoked = office.delete("/api/v1/extensions/204/credential").await;
    assert_eq!(revoked.status, StatusCode::NO_CONTENT, "{}", revoked.body);
    assert_eq!(asked(), 4, "revoking a credential asked for nothing");
    // A revoke the server refused changed nothing.
    let refused = office.delete("/api/v1/extensions/204/credential").await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    assert_eq!(asked(), 4, "a refused revoke asked for a flush");

    office.post("/api/v1/extensions/204/credential").await;
    assert_eq!(asked(), 5);
    let deleted = office.delete("/api/v1/extensions/204").await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(asked(), 6, "deleting an extension asked for nothing");

    // An organisation created with a SIP domain takes a realm another one may have held; one created
    // without asks for nothing.
    let plain = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": "No Phones", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() }),
        )
        .await;
    assert_eq!(plain.status, StatusCode::CREATED, "{}", plain.body);
    assert_eq!(
        asked(),
        6,
        "an organisation with no SIP domain asked for a flush"
    );
    let branch = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": "Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(),
                    "sip_domain": "branch.test" }),
        )
        .await;
    assert_eq!(branch.status, StatusCode::CREATED, "{}", branch.body);
    assert_eq!(
        asked(),
        7,
        "an organisation created with a SIP domain asked for nothing"
    );

    // Disabling leaves the credential view as it was; deleting takes the realm's credentials with it.
    let branch_path = format!(
        "/api/v1/operator/organisations/{}",
        branch.body["id"].as_str().expect("id")
    );
    let disabled = operator.post(&format!("{branch_path}/disable")).await;
    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.body);
    assert_eq!(asked(), 7, "disabling an organisation asked for a flush");
    let removed = operator.delete(&branch_path).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(asked(), 8, "deleting an organisation asked for nothing");

    // The operator's server and the organisation's are one process here, sharing one nudge.
    assert!(Arc::ptr_eq(
        &operator.state.credential_cache,
        &office.state.credential_cache
    ));

    test.finish().await.expect("cleanup");
}

/// A trunk is saved whether or not siphon-sip can be told about it.
///
/// The refresh is an optimisation over the poll and never a condition of the write. These servers have no
/// admin API configured at all, which is the same position as one whose siphon-sip is restarting: the
/// write must not wait on it, must not fail because of it, and the change must still be on its way.
#[tokio::test]
async fn a_trunk_is_saved_even_though_siphon_sip_cannot_be_asked_to_read_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    assert!(
        office.state.sip_admin.is_none(),
        "this test is about there being nothing to ask"
    );

    let created = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier",
                "direction": "both",
                "host": "carrier.example",
                "transport": "udp",
                "authentication": "ip",
                "source_networks": ["198.51.100.0/24"]
            }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    // Saved, and readable back: the write completed rather than half-completing around a failed refresh.
    let listed = office.get("/api/v1/trunks").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body[0]["name"], "Carrier");
    // The ask was still raised, so the change is waiting for whoever reads it rather than being dropped.
    assert_eq!(office.state.provisioning_refresh.raised(), 1);
    // And nothing was sent: raising an ask is not making a request, which is why the handler cannot block
    // on siphon-sip or fail because of it.
    assert_eq!(office.state.provisioning_refresh.attempted(), 0);

    test.finish().await.expect("cleanup");
}

/// A binding a node's siphon-sip reported is shown to the organisation it belongs to, naming the node that
/// holds it; a deregister takes it away again. The same for a trunk's outbound registration, one entry
/// per node.
#[tokio::test]
async fn a_registration_a_node_holds_is_visible_to_the_organisation() {
    use siphon_pbx_core::instances::{self, NodeId};
    use siphon_pbx_core::registrations::{self, AorBindings, Binding, TrunkReport, TrunkState};

    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier",
                "direction": "both",
                "host": "carrier.example",
                "port": 5060,
                "transport": "udp",
                "authentication": "digest",
                "username": "office-pbx",
                "password": "the carrier's shared secret",
                "realm": "carrier.example",
                "registers": true,
                "registration_interval_secs": 600
            }),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    let database = &test.database;
    let node = NodeId::parse("pbx-node-a").expect("node id");
    instances::register(
        database,
        &node,
        &instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register the node");

    // Nothing is registered yet.
    assert!(
        office
            .get("/api/v1/extensions/registrations")
            .await
            .body
            .as_array()
            .expect("array")
            .is_empty()
    );

    let bound = |bindings: Vec<Binding>| AorBindings {
        aor: "sip:201@office.test".to_owned(),
        bindings,
    };
    registrations::record_extension(
        database,
        &node,
        &bound(vec![Binding {
            contact: "sip:201@192.0.2.50:5061;transport=tls".to_owned(),
            source: Some("sip:192.0.2.50:5061;transport=tls".to_owned()),
            expires_secs: 3600,
        }]),
    )
    .await
    .expect("record");
    let listed = office.get("/api/v1/extensions/registrations").await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body[0]["number"], "201");
    assert_eq!(
        listed.body[0]["contacts"][0]["contact"],
        "sip:201@192.0.2.50:5061;transport=tls"
    );
    assert_eq!(listed.body[0]["contacts"][0]["node"], "pbx-node-a");

    registrations::record_extension(database, &node, &bound(Vec::new()))
        .await
        .expect("deregister");
    assert!(
        office
            .get("/api/v1/extensions/registrations")
            .await
            .body
            .as_array()
            .expect("array")
            .is_empty()
    );

    registrations::record_trunk(
        database,
        &node,
        &TrunkReport {
            aor: "sip:office-pbx@carrier.example".to_owned(),
            state: Some(TrunkState::Registered),
            expires_secs: 600,
            failure_count: 0,
            status_code: None,
        },
    )
    .await
    .expect("record trunk");
    let listed = office.get("/api/v1/trunks/registrations").await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(
        listed.body[0]["trunk_id"], trunk.body["id"],
        "{}",
        listed.body
    );
    assert_eq!(listed.body[0]["state"], "registered");
    assert_eq!(listed.body[0]["node"], "pbx-node-a");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_phone_is_told_its_own_mailbox_summary_and_refused_every_other_resource() {
    use siphon_pbx_core::voicemail;
    use siphon_pbx_flow::ids::MailboxId;
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    // The mailbox extension 201 was created with. Its phone is told about that one and no other,
    // because the summary names its own account.
    let mailbox_id = office
        .get("/api/v1/extensions")
        .await
        .body
        .as_array()
        .expect("extensions")
        .iter()
        .find(|extension| extension["number"] == "201")
        .and_then(|extension| extension["mailbox"].as_str())
        .expect("extension 201 owns a mailbox")
        .to_owned();
    // An extension created without one has nothing to subscribe to at all.
    let lift = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "205", "name": "Goods lift", "voicemail": false }),
        )
        .await;
    assert_eq!(lift.status, StatusCode::CREATED, "{}", lift.body);
    assert!(lift.body["mailbox"].is_null());

    let mut ingest = office.with_registration_token("t0ken");
    let ask = |subscriber: &str, target: &str, realm: &str| json!({ "realm": realm, "subscriber": subscriber, "target": target });
    let path = "/internal/message-waiting";

    // The route is siphon-sip's alone: no token, a wrong one or a browser Origin is refused.
    for (token, origin) in [(None, false), (Some("nope"), false), (Some("t0ken"), true)] {
        let refused = ingest
            .push(path, token, origin, ask("201", "201", "office.test"))
            .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }

    // A realm no organisation has, and a phone asking for another extension or holding an identity
    // that is not an extension at all.
    let elsewhere = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "nobody.test"))
        .await;
    assert_eq!(elsewhere.status, StatusCode::NOT_FOUND);
    let watching_another = ingest
        .push(path, Some("t0ken"), false, ask("201", "202", "office.test"))
        .await;
    assert_eq!(watching_another.status, StatusCode::FORBIDDEN);
    let not_an_extension = ingest
        .push(path, Some("t0ken"), false, ask("777", "777", "office.test"))
        .await;
    assert_eq!(not_an_extension.status, StatusCode::FORBIDDEN);

    // An extension of the organisation that owns no mailbox: there is no summary to keep up to date, so
    // the subscription is refused rather than accepted with a count that never changes.
    let no_mailbox = ingest
        .push(path, Some("t0ken"), false, ask("205", "205", "office.test"))
        .await;
    assert_eq!(no_mailbox.status, StatusCode::NOT_FOUND);

    // Its own mailbox, empty: the light is out.
    let summary = |reply: &Reply| reply.body["body"].as_str().expect("a body").to_owned();
    let empty = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "office.test"))
        .await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
    assert_eq!(
        empty.body["content_type"],
        "application/simple-message-summary"
    );
    assert_eq!(
        summary(&empty),
        "Messages-Waiting: no\r\nMessage-Account: sip:201@office.test\r\nVoice-Message: 0/0 (0/0)\r\n"
    );

    // A message left in it puts the light on.
    let tenant = tenant_of(&test, "office.test").await;
    voicemail::save(
        &test.database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &MailboxId::from(mailbox_id.clone()),
            key: "message-waiting-recording",
            sip_call_id: "summary@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(),
    )
    .await
    .expect("a saved message");
    let left = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "office.test"))
        .await;
    assert!(
        summary(&left).starts_with("Messages-Waiting: yes\r\n"),
        "{}",
        left.body
    );
    assert!(
        summary(&left).contains("Voice-Message: 1/0 (0/0)\r\n"),
        "{}",
        left.body
    );

    // Playing it back counts as hearing it: the light goes out and the message counts as old.
    let messages = office
        .get(&format!("/api/v1/mailboxes/{mailbox_id}/messages"))
        .await;
    let message_id = messages.body[0]["id"]
        .as_str()
        .expect("a message")
        .to_owned();
    assert_eq!(messages.body[0]["heard"], false);
    let played = office
        .get(&format!(
            "/api/v1/mailboxes/{mailbox_id}/messages/{message_id}/audio"
        ))
        .await;
    assert_eq!(played.status, StatusCode::OK);
    assert_eq!(
        office
            .get(&format!("/api/v1/mailboxes/{mailbox_id}/messages"))
            .await
            .body[0]["heard"],
        true
    );
    let heard = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "office.test"))
        .await;
    assert!(
        summary(&heard).starts_with("Messages-Waiting: no\r\n"),
        "{}",
        heard.body
    );
    assert!(
        summary(&heard).contains("Voice-Message: 0/1 (0/0)\r\n"),
        "{}",
        heard.body
    );

    // Deleting it leaves an empty mailbox again.
    assert_eq!(
        office
            .json(
                "DELETE",
                &format!("/api/v1/mailboxes/{mailbox_id}/messages/{message_id}"),
                Value::Null
            )
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let emptied = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "office.test"))
        .await;
    assert!(
        summary(&emptied).contains("Voice-Message: 0/0 (0/0)\r\n"),
        "{}",
        emptied.body
    );

    // The light follows the mailbox: taken away, the phone has nothing to subscribe to.
    assert_eq!(
        office
            .json(
                "DELETE",
                &format!("/api/v1/mailboxes/{mailbox_id}"),
                Value::Null
            )
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    let gone = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "office.test"))
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_subscription_is_remembered_for_the_phone_and_forgotten_when_it_ends() {
    use siphon_pbx_core::message_waiting;
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    let tenant = tenant_of(&test, "office.test").await;
    let mut ingest = office.with_registration_token("t0ken");
    let subscribed = "/internal/message-waiting/subscribed";
    let ended = "/internal/message-waiting/ended";
    let accepted = json!({
        "realm": "office.test", "extension": "201", "dialog": "7f3a9c", "expires_secs": 300
    });

    // The routes are siphon-sip's alone, and a push that is not one is refused rather than stored.
    for (path, token, origin, body) in [
        (subscribed, None, false, accepted.clone()),
        (subscribed, Some("nope"), false, accepted.clone()),
        (subscribed, Some("t0ken"), true, accepted.clone()),
        (ended, None, false, accepted.clone()),
    ] {
        let refused = ingest.push(path, token, origin, body).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }
    for malformed in [
        json!({ "dialog": "7f3a9c" }),
        json!({
            "realm": "not a hostname", "extension": "201", "dialog": "7f3a9c", "expires_secs": 300
        }),
    ] {
        let refused = ingest
            .push(subscribed, Some("t0ken"), false, malformed)
            .await;
        assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    }
    // A SIP domain no organisation has is accepted and ignored, as a registration push is.
    let elsewhere = ingest
        .push(
            subscribed,
            Some("t0ken"),
            false,
            json!({ "realm": "nobody.test", "extension": "201", "dialog": "x", "expires_secs": 300 }),
        )
        .await;
    assert_eq!(elsewhere.status, StatusCode::NO_CONTENT);
    assert!(
        message_waiting::watchers(&test.database, &tenant, "201")
            .await
            .expect("watchers")
            .is_empty()
    );

    // Accepted: the dialog is remembered for that extension, and a refresh keeps it at one.
    for _ in 0..2 {
        let stored = ingest
            .push(subscribed, Some("t0ken"), false, accepted.clone())
            .await;
        assert_eq!(stored.status, StatusCode::NO_CONTENT, "{}", stored.body);
    }
    assert_eq!(
        message_waiting::watchers(&test.database, &tenant, "201")
            .await
            .expect("watchers"),
        vec!["7f3a9c".to_owned()]
    );
    // A dialog identifier that could not be part of a URL is refused, not stored.
    let unusable = ingest
        .push(
            subscribed,
            Some("t0ken"),
            false,
            json!({ "realm": "office.test", "extension": "201", "dialog": "../etc", "expires_secs": 300 }),
        )
        .await;
    assert_eq!(unusable.status, StatusCode::BAD_REQUEST);

    // Ended: forgotten, and forgetting it again is not an error.
    for _ in 0..2 {
        let forgotten = ingest
            .push(
                ended,
                Some("t0ken"),
                false,
                json!({ "realm": "office.test", "extension": "201", "dialog": "7f3a9c" }),
            )
            .await;
        assert_eq!(
            forgotten.status,
            StatusCode::NO_CONTENT,
            "{}",
            forgotten.body
        );
    }
    assert!(
        message_waiting::watchers(&test.database, &tenant, "201")
            .await
            .expect("watchers")
            .is_empty()
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_provisioning_link_sets_a_phone_up_once_and_is_worth_nothing_afterwards() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "phones.office.test" }),
        )
        .await;

    // No credential yet, so there is nothing to provision a phone with.
    let refused = office
        .json("POST", "/api/v1/extensions/201/provisioning", Value::Null)
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    let password = office
        .json("POST", "/api/v1/extensions/201/credential", Value::Null)
        .await
        .body["password"]
        .as_str()
        .expect("password")
        .to_owned();

    let issued = office
        .json("POST", "/api/v1/extensions/201/provisioning", Value::Null)
        .await;
    assert_eq!(issued.status, StatusCode::OK, "{}", issued.body);
    let url = issued.body["url"].as_str().expect("url").to_owned();
    let path = url
        .strip_prefix("http://office.test")
        .expect("on the hostname the administrator is using")
        .to_owned();
    assert!(path.starts_with("/provision/"), "{path}");
    assert_eq!(
        issued.body["linphone_url"],
        format!("linphone-config://{url}"),
        "the link that hands the URL to Linphone rather than to a browser"
    );
    assert!(issued.body["expires_at"].is_string());

    // A phone follows the link with no session at all, and gets a configuration carrying the digest
    // siphon-sip checks a REGISTER against — never the password, which nobody kept.
    let mut phone = office.at("office.test");
    let fetched = phone.get(&path).await;
    assert_eq!(fetched.status, StatusCode::OK, "{}", fetched.body);
    assert_eq!(
        fetched.headers.get(header::CONTENT_TYPE).expect("type"),
        "application/xml; charset=utf-8"
    );
    assert_eq!(fetched.cache_control.as_deref(), Some("no-store"));
    let document = fetched.body.as_str().expect("document").to_owned();
    let digest = siphon_pbx_core::sip_credentials::ha1_md5("201", "phones.office.test", &password);
    assert!(document.contains(&digest), "{document}");
    assert!(!document.contains(&password), "the password is not in it");
    assert!(
        document.contains("sip:201@phones.office.test"),
        "{document}"
    );
    assert!(
        document.contains("sip:phones.office.test:5061;transport=tls"),
        "{document}"
    );

    // Once. A second fetch is the same answer as a link that never existed.
    assert_eq!(phone.get(&path).await.status, StatusCode::NOT_FOUND);

    // A page on another site cannot quietly spend a link: a browser fetch carries an Origin, a
    // phone following a link does not.
    let second = office
        .json("POST", "/api/v1/extensions/201/provisioning", Value::Null)
        .await;
    let second_path = second.body["url"]
        .as_str()
        .expect("url")
        .strip_prefix("http://office.test")
        .expect("hostname")
        .to_owned();
    let request = phone
        .builder("GET", &second_path)
        .header(header::ORIGIN, "https://elsewhere.test")
        .body(Body::empty())
        .unwrap();
    assert_eq!(phone.send(request).await.status, StatusCode::FORBIDDEN);
    assert_eq!(
        phone.get(&second_path).await.status,
        StatusCode::OK,
        "and the link it could not spend still works"
    );

    // A link is only a link on its own organisation's hostnames.
    let third = office
        .json("POST", "/api/v1/extensions/201/provisioning", Value::Null)
        .await;
    let third_path = third.body["url"]
        .as_str()
        .expect("url")
        .strip_prefix("http://office.test")
        .expect("hostname")
        .to_owned();
    assert_eq!(
        operator.get(&third_path).await.status,
        StatusCode::NOT_FOUND,
        "not at the operator address"
    );
    assert_eq!(
        office.at("nobody.test").get(&third_path).await.status,
        StatusCode::NOT_FOUND,
        "not at a host that is no site"
    );

    // And nobody without a session issues one.
    assert_eq!(
        office
            .at("office.test")
            .json("POST", "/api/v1/extensions/201/provisioning", Value::Null)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        office
            .json("POST", "/api/v1/extensions/299/provisioning", Value::Null)
            .await
            .status,
        StatusCode::NOT_FOUND,
        "an extension that does not exist has no link"
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_sets_its_dialling_plan_and_keeps_it_to_itself() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    // It starts with the plan the operator created it with.
    let before = office.get("/api/v1/organisation/dialling-plan").await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(before.body["plan"], a_plan());

    let plan = json!({
        "country_code": "99",
        "national_prefix": "0",
        "international_prefix": "00",
        "emergency_numbers": ["112"],
        "premium_prefixes": ["90"],
    });
    let saved = office
        .json(
            "PUT",
            "/api/v1/organisation/dialling-plan",
            json!({ "plan": plan }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["plan"]["country_code"], "99");
    assert_eq!(
        office.get("/api/v1/organisation/dialling-plan").await.body["plan"]["international_prefix"],
        "00"
    );

    // A plan nothing could be dialled under is refused, and the stored one stays.
    let refused = office
        .json(
            "PUT",
            "/api/v1/organisation/dialling-plan",
            json!({ "plan": { "country_code": "abc", "national_prefix": "0",
                              "international_prefix": "00" } }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert_eq!(
        office.get("/api/v1/organisation/dialling-plan").await.body["plan"]["country_code"],
        "99"
    );

    // Once it has one, a plan is replaced, never removed: a null is refused, naming the field, and the
    // stored plan stays. (Replacing it is the control, above.)
    let removed = office
        .json(
            "PUT",
            "/api/v1/organisation/dialling-plan",
            json!({ "plan": null }),
        )
        .await;
    assert_eq!(
        removed.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        removed.body
    );
    assert_eq!(removed.body["error"]["code"], "invalid", "{}", removed.body);
    assert!(
        removed.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("plan: ")),
        "{}",
        removed.body
    );
    // A body that leaves the plan out is the same request.
    let left_out = office
        .json("PUT", "/api/v1/organisation/dialling-plan", json!({}))
        .await;
    assert_eq!(
        left_out.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        left_out.body
    );
    assert_eq!(
        office.get("/api/v1/organisation/dialling-plan").await.body["plan"]["country_code"],
        "99"
    );

    // The other organisation has its own, and never sees this one's.
    assert_eq!(
        other.get("/api/v1/organisation/dialling-plan").await.body["plan"],
        a_plan()
    );
    assert_eq!(
        office.get("/api/v1/organisation/dialling-plan").await.body["plan"]["premium_prefixes"],
        json!(["90"])
    );

    // Signed out, it is nobody's business.
    assert_eq!(
        office.delete("/api/v1/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .get("/api/v1/organisation/dialling-plan")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_flow_is_made_either_for_calls_coming_in_or_for_calls_going_out() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    // A client that says nothing still gets the inbound flow it has always got.
    let inbound = office
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await;
    assert_eq!(inbound.status, StatusCode::CREATED, "{}", inbound.body);
    assert_eq!(
        inbound.body["draft"]["nodes"][0]["block"]["type"],
        "inbound"
    );

    let outbound = office
        .json(
            "POST",
            "/api/v1/flows",
            json!({ "name": "Going out", "direction": "outbound" }),
        )
        .await;
    assert_eq!(outbound.status, StatusCode::CREATED, "{}", outbound.body);
    assert_eq!(
        outbound.body["draft"]["nodes"][0]["block"]["type"],
        "outbound"
    );
    // It claims no numbers, so unlike an inbound flow it has nothing left to ask for.
    assert_eq!(outbound.body["numbers"], json!([]));
    assert_eq!(
        outbound.body["validation"]["issues"],
        json!([]),
        "a new outbound flow is ready to publish"
    );

    // A direction that is not one of the two is refused rather than guessed at.
    let nonsense = office
        .json(
            "POST",
            "/api/v1/flows",
            json!({ "name": "Sideways", "direction": "sideways" }),
        )
        .await;
    assert_eq!(nonsense.status, StatusCode::UNPROCESSABLE_ENTITY);

    test.finish().await.expect("cleanup");
}

/// A stub speech endpoint on loopback, answering each request with `answer` and recording what it read.
/// Nothing in this suite reaches a real provider.
async fn stub_endpoint(
    answer: Vec<u8>,
    requests: usize,
) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub endpoint");
    let base_url = format!(
        "http://{}",
        listener.local_addr().expect("the stub's address")
    );
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for _ in 0..requests {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let answer = answer.clone();
            let sender = sender.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let count = match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(count) => count,
                    };
                    seen.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&seen).into_owned();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length: usize = text
                            .to_ascii_lowercase()
                            .split("content-length:")
                            .nth(1)
                            .and_then(|rest| rest.split("\r\n").next())
                            .and_then(|value| value.trim().parse().ok())
                            .unwrap_or(0);
                        if seen.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let _ = stream.write_all(&answer).await;
                let _ = stream.flush().await;
                let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
            });
        }
    });
    (base_url, receiver)
}

/// An HTTP/1.1 answer a stub endpoint gives.
fn http_answer(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut bytes = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

/// A WAV file of `milliseconds` of 8 kHz mono silence, as a provider would answer with.
fn speech_wav(milliseconds: u32) -> Vec<u8> {
    let data_len = milliseconds * 8000 / 1000 * 2;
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
    bytes.extend(std::iter::repeat_n(0u8, data_len as usize));
    bytes
}

/// An organisation configures its own providers and voices through the public API, the key it sends is
/// never answered back on any endpoint, and another organisation sees none of it.
#[tokio::test]
async fn a_provider_key_goes_in_through_the_api_and_never_comes_back_out_of_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    const SECRET: &str = "sk_the_organisations_own_key";

    // The catalogue says what this build can speak to and what each kind's form needs, so the browser
    // holds no copy of any request's shape.
    let catalogue = office.get("/api/v1/ai/provider-kinds").await;
    assert_eq!(catalogue.status, StatusCode::OK, "{}", catalogue.body);
    let kinds = catalogue.body.as_array().expect("kinds");
    assert!(!kinds.is_empty());
    for kind in kinds {
        assert!(
            kind["default_base_url"]
                .as_str()
                .expect("a base URL")
                .starts_with("https://")
        );
        // Each kind says what it serves, with the path for each and the sentence about what a call to
        // it sends off this machine. The sentence comes from here rather than from the browser so the
        // claim an administrator reads cannot drift from the code that builds the request.
        let capabilities = kind["capabilities"].as_array().expect("capabilities");
        assert!(!capabilities.is_empty(), "{kind}");
        for capability in capabilities {
            assert!(
                capability["path"]
                    .as_str()
                    .expect("a path")
                    .starts_with('/'),
                "{capability}"
            );
            let sends = capability["sends"].as_str().expect("a disclosure");
            assert!(sends.len() > 20 && sends.ends_with('.'), "{capability}");
            // Whether what goes out came off a call, which is the distinction the console styles the
            // warning on. Written as the two sets rather than as "anything but speaking": drafting a
            // flow sends the organisation's configuration and no call content at all, so the
            // not-text-to-speech shorthand that held while there were three capabilities is now wrong.
            let from_a_call = capability["sends_call_content"]
                .as_bool()
                .expect("whether it is call content");
            let expected = match capability["capability"].as_str().expect("a capability") {
                "text-to-speech" | "flow-copilot" => false,
                "speech-to-text" | "language-model" => true,
                other => panic!("a new capability needs a side of this line: {other}"),
            };
            assert_eq!(from_a_call, expected, "{capability}");
            // The narrower disclosure exists only where there is something to leave out, so a console
            // cannot offer the choice where making it would change nothing.
            assert_eq!(
                capability.get("sends_without_the_directory").is_some(),
                capability["capability"] == "flow-copilot",
                "{capability}"
            );
        }
        assert!(kind["needs_a_voice_identifier"].is_boolean());
    }

    let added = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Speech",
                "kind": "cartesia",
                "hosting": "cloud",
                "base_url": "https://api.example.com",
                "api_key": SECRET,
            }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    // A provider is an account with a service, so no answer about one may be cached.
    assert_eq!(added.cache_control.as_deref(), Some("no-store"));
    assert_eq!(added.body["has_api_key"], true);
    assert_eq!(added.body["endpoint_host"], "api.example.com");
    assert!(added.body.get("api_key").is_none(), "{}", added.body);
    assert!(!added.body.to_string().contains(SECRET), "{}", added.body);
    let id = added.body["id"].as_str().expect("an id").to_owned();

    // Nor on reading it back, nor in the list, nor in the audit log.
    for path in [
        "/api/v1/ai/providers".to_owned(),
        format!("/api/v1/ai/providers/{id}"),
        "/api/v1/audit".to_owned(),
    ] {
        let read = office.get(&path).await;
        assert_eq!(read.status, StatusCode::OK, "{path}: {}", read.body);
        assert!(
            !read.body.to_string().contains(SECRET),
            "the key leaks out of {path}: {}",
            read.body
        );
    }

    // A change that sends no key keeps the stored one rather than clearing it.
    let renamed = office
        .json(
            "PUT",
            &format!("/api/v1/ai/providers/{id}"),
            json!({
                "name": "Speech service",
                "kind": "cartesia",
                "hosting": "cloud",
                "base_url": "https://api.example.com",
            }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(renamed.body["has_api_key"], true);

    // A key over plain HTTP to a host that is not loopback is refused rather than sent in the clear.
    let unprotected = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Unprotected",
                "kind": "deepgram",
                "hosting": "local",
                "base_url": "http://speech.example.com",
                "api_key": SECRET,
            }),
        )
        .await;
    assert_eq!(
        unprotected.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        unprotected.body
    );
    let message = unprotected.body["error"]["message"]
        .as_str()
        .expect("a reason");
    assert!(message.contains("clear text"), "{message}");
    assert!(!message.contains(SECRET), "the key leaks into {message}");
    // The same endpoint without a key is accepted, so the refusal was about the key and not the address.
    let bare = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Our own box",
                "kind": "deepgram",
                "hosting": "local",
                "base_url": "http://speech.example.com",
            }),
        )
        .await;
    assert_eq!(bare.status, StatusCode::CREATED, "{}", bare.body);
    assert_eq!(bare.body["has_api_key"], false);

    // A voice on the first provider. Its kind takes an identifier beside the model.
    let voice = office
        .json(
            "POST",
            "/api/v1/ai/voices",
            json!({
                "name": "Receptionist",
                "provider_id": id,
                "model": "sonic-3.6",
                "voice": "db6b0ed5-d5d3-463d-ae85-518a07d3c2b4",
            }),
        )
        .await;
    assert_eq!(voice.status, StatusCode::CREATED, "{}", voice.body);
    assert_eq!(voice.body["provider_name"], "Speech service");
    let voice_id = voice.body["id"].as_str().expect("an id").to_owned();

    // The other organisation sees none of it, and cannot reach it by id either.
    assert_eq!(other.get("/api/v1/ai/providers").await.body, json!([]));
    assert_eq!(other.get("/api/v1/ai/voices").await.body, json!([]));
    assert_eq!(
        other
            .get(&format!("/api/v1/ai/providers/{id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        other
            .delete(&format!("/api/v1/ai/voices/{voice_id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // The operator address has no providers of its own: they belong to an organisation.
    assert_eq!(
        operator.get("/api/v1/ai/providers").await.status,
        StatusCode::NOT_FOUND
    );

    // Deleting the provider takes its voices with it.
    assert_eq!(
        office
            .delete(&format!("/api/v1/ai/providers/{id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(office.get("/api/v1/ai/voices").await.body, json!([]));

    test.finish().await.expect("cleanup");
}

/// A recogniser and a language model go on through the API, checked against what their provider's kind
/// actually serves, scoped to the organisation, and carrying what each one sends off this machine.
///
/// The pair (kind, capability) is what the API has to hold: a provider that speaks cannot recognise, and
/// a request that got that wrong would configure a feature that looks set up and cannot work.
#[tokio::test]
async fn a_recogniser_and_a_language_model_go_on_through_the_api_and_say_what_they_send() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    // One provider serving everything, which is what a self-hosted endpoint looks like, and one serving
    // only the two things a language model can be asked.
    let local = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Our own box",
                "kind": "openai-compatible",
                "hosting": "local",
                "base_url": "http://127.0.0.1:8000",
            }),
        )
        .await;
    assert_eq!(local.status, StatusCode::CREATED, "{}", local.body);
    let local_id = local.body["id"].as_str().expect("an id").to_owned();
    // The provider answer carries what its kind serves, so the console never joins it to the catalogue.
    // Asserted as the set rather than as a count: a capability added to this kind then has to be named
    // here on purpose, instead of a number quietly going up.
    assert_eq!(
        local.body["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .map(|capability| capability["capability"].clone())
            .collect::<Vec<_>>(),
        json!([
            "text-to-speech",
            "speech-to-text",
            "language-model",
            "flow-copilot"
        ])
        .as_array()
        .expect("the expected set")
        .clone()
    );
    assert_eq!(local.body["models"], json!(0));

    let reasoning = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Reasoning",
                "kind": "anthropic",
                "hosting": "cloud",
                "base_url": "https://api.example.com",
                "api_key": "sk_the_organisations_own_key",
            }),
        )
        .await;
    assert_eq!(reasoning.status, StatusCode::CREATED, "{}", reasoning.body);
    let reasoning_id = reasoning.body["id"].as_str().expect("an id").to_owned();

    // A recogniser, with the language its provider should expect.
    let recogniser = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Office recogniser",
                "capability": "speech-to-text",
                "provider_id": local_id,
                "model": "a-recognition-model",
                "language": "nl",
            }),
        )
        .await;
    assert_eq!(
        recogniser.status,
        StatusCode::CREATED,
        "{}",
        recogniser.body
    );
    assert_eq!(
        recogniser.body["endpoint_url"],
        json!("http://127.0.0.1:8000/v1/audio/transcriptions")
    );
    assert_eq!(recogniser.body["language"], json!("nl"));
    // What it sends travels with it, and for a recogniser that is the callers' own audio.
    let sends = recogniser.body["sends"].as_str().expect("a disclosure");
    assert!(sends.contains("audio"), "{sends}");
    let recogniser_id = recogniser.body["id"].as_str().expect("an id").to_owned();

    let summariser = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Office summariser",
                "capability": "language-model",
                "provider_id": reasoning_id,
                "model": "a-language-model",
            }),
        )
        .await;
    assert_eq!(
        summariser.status,
        StatusCode::CREATED,
        "{}",
        summariser.body
    );
    assert_eq!(
        summariser.body["endpoint_url"],
        json!("https://api.example.com/v1/messages")
    );
    // The provider's key never comes back out on a model either.
    let json = summariser.body.to_string();
    assert!(!json.contains("sk_the_organisations_own_key"), "{json}");
    assert!(!json.contains("api_key"), "{json}");

    // A provider that does not serve the capability asked for is refused, with both halves named.
    let refused = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Wrong way round",
                "capability": "speech-to-text",
                "provider_id": reasoning_id,
                "model": "a-recognition-model",
            }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    let message = refused.body["error"]["message"]
        .as_str()
        .expect("a message");
    assert!(message.contains("speech-to-text"), "{message}");
    assert!(message.contains("language-model"), "{message}");

    // A language belongs to a recogniser and is refused on a language model.
    let refused = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Spoken to in Dutch",
                "capability": "language-model",
                "provider_id": reasoning_id,
                "model": "a-language-model",
                "language": "nl",
            }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );

    // Changing one moves it and its capability together.
    let changed = office
        .json(
            "PUT",
            &format!("/api/v1/ai/models/{recogniser_id}"),
            json!({
                "name": "Office recogniser",
                "capability": "speech-to-text",
                "provider_id": local_id,
                "model": "another-recognition-model",
                "language": null,
            }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["model"], json!("another-recognition-model"));
    assert_eq!(changed.body["language"], json!(null));

    let listed = office.get("/api/v1/ai/models").await;
    assert_eq!(listed.status, StatusCode::OK);
    assert_eq!(listed.body.as_array().expect("models").len(), 2);
    // A provider's own count includes its models, which is what the console shows before deleting one.
    assert_eq!(
        office
            .get(&format!("/api/v1/ai/providers/{local_id}"))
            .await
            .body["models"],
        json!(1)
    );

    // The other organisation sees none of it and cannot reach any of it by id.
    assert_eq!(other.get("/api/v1/ai/models").await.body, json!([]));
    assert_eq!(
        other
            .delete(&format!("/api/v1/ai/models/{recogniser_id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // Nor put one on this organisation's provider, which is only meaningful because the owner can.
    let borrowed = other
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Borrowed",
                "capability": "speech-to-text",
                "provider_id": local_id,
                "model": "a-model",
            }),
        )
        .await;
    assert_eq!(borrowed.status, StatusCode::NOT_FOUND, "{}", borrowed.body);

    // Deleting a provider takes its models with it, the same way it takes its voices.
    assert_eq!(
        office
            .delete(&format!("/api/v1/ai/providers/{reasoning_id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .get("/api/v1/ai/models")
            .await
            .body
            .as_array()
            .expect("models")
            .len(),
        1
    );

    test.finish().await.expect("cleanup");
}

/// A prompt written as text becomes an ordinary prompt: the same row, the same audio endpoint, the same
/// entity tag. A generation that fails says why and leaves the library as it was.
#[tokio::test]
async fn a_prompt_written_as_text_becomes_an_ordinary_prompt_and_a_failure_leaves_nothing() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    let audio = speech_wav(1200);
    let (base_url, mut requests) =
        stub_endpoint(http_answer("200 OK", "audio/wav", &audio), 4).await;

    let provider = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Our own box",
                "kind": "openai-compatible",
                "hosting": "local",
                "base_url": base_url,
                "api_key": "sk-the-key",
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let voice = office
        .json(
            "POST",
            "/api/v1/ai/voices",
            json!({
                "name": "Receptionist",
                "provider_id": provider.body["id"],
                "model": "a-speech-model",
                "voice": "a-voice",
            }),
        )
        .await;
    assert_eq!(voice.status, StatusCode::CREATED, "{}", voice.body);
    let voice_id = voice.body["id"].as_str().expect("an id").to_owned();

    let generated = office
        .json(
            "POST",
            "/api/v1/prompts/from-text?name=Greeting",
            json!({ "voice_id": voice_id, "text": "Thank you for calling." }),
        )
        .await;
    assert_eq!(generated.status, StatusCode::CREATED, "{}", generated.body);
    assert_eq!(generated.body["name"], "Greeting");
    assert_eq!(generated.body["duration_ms"], 1200);
    let prompt_id = generated.body["id"].as_str().expect("an id").to_owned();

    // Only the text left the machine, and the key rode a header rather than the body.
    let sent = requests.recv().await.expect("the request the stub read");
    assert!(
        sent.contains("\"input\":\"Thank you for calling.\""),
        "{sent}"
    );
    assert!(sent.contains("authorization: Bearer sk-the-key"), "{sent}");

    // It is an ordinary prompt from here: it is in the library, and its audio comes back from the same
    // endpoint an uploaded prompt's does, with an entity tag, ready for a browser to play.
    let listed = office.get("/api/v1/prompts").await;
    assert_eq!(listed.body.as_array().expect("prompts").len(), 1);
    let request = office
        .builder("GET", &format!("/api/v1/prompts/{prompt_id}/audio"))
        .body(Body::empty())
        .unwrap();
    let played = office.send(request).await;
    assert_eq!(played.status, StatusCode::OK);
    assert_eq!(
        played
            .headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("audio/wav")
    );
    assert!(played.headers.get(header::ETAG).is_some());

    // Generating over it again keeps its id and its name, so everything that plays it plays the new
    // audio.
    let again = office
        .json(
            "PUT",
            &format!("/api/v1/prompts/{prompt_id}/audio/from-text"),
            json!({ "voice_id": voice_id, "text": "Second take." }),
        )
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body["id"], prompt_id);
    assert_eq!(again.body["name"], "Greeting");

    // Text with nothing in it is refused, and the library is unchanged.
    let empty = office
        .json(
            "POST",
            "/api/v1/prompts/from-text?name=Nothing",
            json!({ "voice_id": voice_id, "text": "   " }),
        )
        .await;
    assert_eq!(
        empty.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        empty.body
    );
    assert_eq!(
        office
            .get("/api/v1/prompts")
            .await
            .body
            .as_array()
            .expect("prompts")
            .len(),
        1
    );

    test.finish().await.expect("cleanup");
}

/// A provider that refuses is reported with its own reason, and nothing is written.
#[tokio::test]
async fn a_provider_that_refuses_is_reported_with_its_reason_and_writes_no_prompt() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_, mut office) = onboard(&test).await;
    const SECRET: &str = "sk_the_wrong_key";
    let (base_url, _requests) = stub_endpoint(
        http_answer(
            "401 Unauthorized",
            "application/json",
            br#"{"error":{"message":"Incorrect API key provided."}}"#,
        ),
        2,
    )
    .await;

    let provider = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Our own box",
                "kind": "openai-compatible",
                "hosting": "local",
                "base_url": base_url,
                "api_key": SECRET,
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let voice = office
        .json(
            "POST",
            "/api/v1/ai/voices",
            json!({
                "name": "Receptionist",
                "provider_id": provider.body["id"],
                "model": "a-speech-model",
                "voice": "a-voice",
            }),
        )
        .await;
    let voice_id = voice.body["id"].as_str().expect("an id").to_owned();

    let refused = office
        .json(
            "POST",
            "/api/v1/prompts/from-text?name=Greeting",
            json!({ "voice_id": voice_id, "text": "Thank you for calling." }),
        )
        .await;
    // The administrator's to fix, so 422 rather than a server error.
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    let message = refused.body["error"]["message"].as_str().expect("a reason");
    assert!(message.contains("Incorrect API key provided."), "{message}");
    assert!(message.contains("Our own box"), "{message}");
    assert!(!message.contains(SECRET), "the key leaks into {message}");

    // Nothing was written: no prompt row, so nothing for the prompt store to hold either.
    assert_eq!(office.get("/api/v1/prompts").await.body, json!([]));

    // A voice this organisation does not have is not found, and nothing is sent anywhere for it.
    let unknown = office
        .json(
            "POST",
            "/api/v1/prompts/from-text?name=Greeting",
            json!({
                "voice_id": "5d0e7a3c-8b1f-4c2e-9d6a-7f8e9a0b1c2d",
                "text": "Thank you for calling.",
            }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);

    // Without a master key the stored key cannot be opened, so nothing is sent bare.
    let mut keyless = office.without_master_key();
    let blocked = keyless
        .json(
            "POST",
            "/api/v1/prompts/from-text?name=Greeting",
            json!({ "voice_id": voice_id, "text": "Thank you for calling." }),
        )
        .await;
    assert_eq!(blocked.status, StatusCode::CONFLICT, "{}", blocked.body);

    test.finish().await.expect("cleanup");
}

/// The id of the one organisation on `hostname`, as the operator console names it.
async fn organisation_id(operator: &mut App, hostname: &str) -> String {
    let listed = operator.get("/api/v1/operator/organisations").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let organisations = listed.body.as_array().expect("organisations").clone();
    let wanted = organisations
        .iter()
        .find(|organisation| {
            organisation["hostnames"]
                .as_array()
                .is_some_and(|hostnames| hostnames.iter().any(|name| name == hostname))
        })
        .unwrap_or_else(|| panic!("no organisation on {hostname}: {organisations:?}"));
    wanted["id"].as_str().expect("id").to_owned()
}

/// As a signed-in operator: enter the organisation `id` on `hostname` and come back with a browser
/// holding the session inside it. The link is made at the operator address and opened there, exactly as a
/// person would follow it.
async fn enter_as_the_operator(operator: &mut App, id: &str, hostname: &str) -> App {
    let opened = operator
        .post(&format!("/api/v1/operator/organisations/{id}/view"))
        .await;
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
    assert_eq!(opened.cache_control.as_deref(), Some("no-store"));
    let link = opened.body["link"].as_str().expect("link").to_owned();
    assert!(
        link.starts_with(&format!("http://{hostname}/view?token=")),
        "{link}"
    );
    let token = link.rsplit_once("token=").expect("a token").1.to_owned();
    let mut inside = operator.at(hostname);
    let entered = inside
        .json("POST", "/api/v1/view", json!({ "token": token }))
        .await;
    assert_eq!(entered.status, StatusCode::OK, "{}", entered.body);
    assert_eq!(entered.body["view"]["operator"], "Robin Hale");
    assert!(entered.body["view"]["expires_at"].is_string());
    assert_eq!(entered.body["user"], Value::Null);
    inside
}

#[tokio::test]
async fn an_operator_enters_an_organisation_from_the_console_and_leaves_it_again() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, other_id) =
        onboard_other(&mut operator, "other.test", "other@example.com").await;
    let id = organisation_id(&mut operator, "office.test").await;

    // The link is one-time: opening it again, even on the right hostname, finds nothing.
    let opened = operator
        .post(&format!("/api/v1/operator/organisations/{id}/view"))
        .await;
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.body);
    let link = opened.body["link"].as_str().expect("link").to_owned();
    let token = link.rsplit_once("token=").expect("a token").1.to_owned();
    // And it opens only on the organisation it was made for: another organisation's hostname refuses it,
    // which is the control that makes the second refusal below about the link being spent.
    //
    // The code is asserted, not only the status: an endpoint that was never registered is also a 404, so a
    // status alone would pass with this route missing entirely. `view_link` can only come from the handler.
    let elsewhere = operator
        .at("other.test")
        .json("POST", "/api/v1/view", json!({ "token": token.clone() }))
        .await;
    assert_eq!(
        elsewhere.status,
        StatusCode::NOT_FOUND,
        "{}",
        elsewhere.body
    );
    assert_eq!(error_code(&elsewhere), "view_link");
    let mut inside = operator.at("office.test");
    assert_eq!(
        inside
            .json("POST", "/api/v1/view", json!({ "token": token.clone() }))
            .await
            .status,
        StatusCode::OK
    );
    let twice = operator
        .at("office.test")
        .json("POST", "/api/v1/view", json!({ "token": token }))
        .await;
    assert_eq!(twice.status, StatusCode::NOT_FOUND, "{}", twice.body);
    assert_eq!(error_code(&twice), "view_link");

    // Inside, the app is told whose organisation this is and when the session ends, so it can say so and
    // offer the way out. There is no user: an operator has no account here.
    let who = inside.get("/api/v1/session").await;
    assert_eq!(who.status, StatusCode::OK, "{}", who.body);
    assert_eq!(who.body["view"]["operator"], "Robin Hale");
    assert!(who.body["view"]["expires_at"].is_string());
    assert_eq!(who.body["user"], Value::Null);
    assert_eq!(who.body["organisation"]["name"], "Example Office");

    // It reads the organisation, and nothing of the other one: the cookie is bound to the hostname that
    // set it, and a session is only ever a session of its own organisation.
    for path in [
        "/api/v1/organisation",
        "/api/v1/extensions",
        "/api/v1/trunks",
        "/api/v1/flows",
        "/api/v1/calls",
        "/api/v1/captures",
        "/api/v1/mailboxes",
        "/api/v1/schedules",
        "/api/v1/queues",
        "/api/v1/toggles",
        "/api/v1/prompts",
        "/api/v1/ai/providers",
        "/api/v1/voice-bots",
        "/api/v1/audit",
        "/api/v1/system",
        "/api/v1/tokens",
    ] {
        assert_eq!(inside.get(path).await.status, StatusCode::OK, "{path}");
    }
    let elsewhere = App {
        cookie: inside.cookie.clone(),
        ..operator.at("other.test")
    };
    let mut elsewhere = elsewhere;
    assert_eq!(
        elsewhere.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED,
        "the cookie is no session of the other organisation"
    );
    let _ = other_id;

    // The organisation's own administrator is untouched throughout: still signed in, still able to change
    // things, and their own session is a user session rather than a session of the operator's.
    let theirs = office.get("/api/v1/session").await;
    assert_eq!(theirs.body["user"]["name"], "Alex Morgan");
    assert_eq!(theirs.body["view"], Value::Null);
    assert_eq!(
        office
            .json("POST", "/api/v1/mailboxes", json!({ "name": "Theirs" }))
            .await
            .status,
        StatusCode::CREATED
    );

    // Leaving ends it, and clears only the session's own cookie.
    let left = inside.delete("/api/v1/session").await;
    assert_eq!(left.status, StatusCode::NO_CONTENT);
    assert!(
        left.set_cookie
            .as_deref()
            .is_some_and(|cookie| cookie.starts_with("siphon_pbx_view=;")),
        "{:?}",
        left.set_cookie
    );
    assert_eq!(
        inside.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        office.get("/api/v1/session").await.status,
        StatusCode::OK,
        "leaving a session did not sign the organisation's own user out"
    );

    // And the operator signing out at the console ends a live session inside an organisation with it.
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    assert_eq!(
        inside.get("/api/v1/extensions").await.status,
        StatusCode::OK
    );
    assert_eq!(
        operator.delete("/api/v1/operator/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        inside.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED,
        "the operator signed out and the session inside the organisation lived on"
    );
    let _ = other.get("/api/v1/session").await;
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn what_an_operator_changes_inside_an_organisation_is_in_its_audit_log_as_the_operator() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let tenant = tenant_of(&test, "office.test").await;
    let operator_id: String = test
        .database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT id::text FROM operators", &[])
        .await
        .expect("the operator")
        .get(0);

    // The organisation's own user makes a change first, so the two kinds of entry sit side by side and one
    // can be told from the other.
    assert_eq!(
        office
            .json(
                "POST",
                "/api/v1/extensions",
                json!({ "number": "301", "name": "Theirs" })
            )
            .await
            .status,
        StatusCode::CREATED
    );

    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;

    // An operator changes the organisation's settings, and it takes effect: this is not a read-only visit.
    let renamed = inside
        .json(
            "PUT",
            "/api/v1/organisation",
            json!({ "name": "Renamed By The Operator", "time_zone": "Europe/Amsterdam" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    assert_eq!(
        office.get("/api/v1/organisation").await.body["name"],
        "Renamed By The Operator",
        "the operator's change is what the organisation now reads"
    );
    let added = inside
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "302", "name": "Added by the operator" }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);

    // The organisation's own log holds both, and says which is which.
    let log = office.get("/api/v1/audit").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    let entries = log.body.as_array().expect("entries").clone();
    let by_the_operator: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["actor_kind"] == "operator")
        .collect();
    assert!(
        by_the_operator
            .iter()
            .any(|entry| entry["action"] == "organisation.updated"),
        "the operator's rename is not in the organisation's log: {entries:?}"
    );
    assert!(
        by_the_operator
            .iter()
            .any(|entry| entry["action"] == "extension.created" && entry["subject"] == "302"),
        "the operator's extension is not in the organisation's log: {entries:?}"
    );
    for entry in &by_the_operator {
        assert_eq!(entry["actor"], "Robin Hale", "{entry:?}");
    }
    // And the organisation's own entry is still theirs, which is what makes the distinction load-bearing.
    let theirs = entries
        .iter()
        .find(|entry| entry["action"] == "extension.created" && entry["subject"] == "301")
        .expect("the organisation's own entry");
    assert_eq!(theirs["actor_kind"], "user");
    assert_eq!(theirs["actor"], "Alex Morgan");

    // The account the entry names is the operator's own, which only the stored row carries: the API answers
    // with the name, not the id.
    let rows = test
        .database
        .get()
        .await
        .expect("connection")
        .query(
            "SELECT actor_kind, actor_id::text, actor_name FROM audit_log
             WHERE tenant_id = $1::text::uuid AND action = 'organisation.updated'",
            &[&tenant.as_str()],
        )
        .await
        .expect("the stored entries");
    let stored: Vec<(String, String, String)> = rows
        .iter()
        .map(|row| (row.get(0), row.get(1), row.get(2)))
        .collect();
    assert!(
        stored.contains(&(
            "operator".to_owned(),
            operator_id.clone(),
            "Robin Hale".to_owned()
        )),
        "{stored:?}"
    );

    // The operator console's own log, which spans every organisation, shows it against this organisation.
    let console = operator.get("/api/v1/operator/audit").await;
    assert_eq!(console.status, StatusCode::OK, "{}", console.body);
    assert!(
        console
            .body
            .as_array()
            .expect("entries")
            .iter()
            .any(|entry| {
                entry["actor_kind"] == "operator"
                    && entry["action"] == "organisation.updated"
                    && entry["organisation"] == "Renamed By The Operator"
            }),
        "{}",
        console.body
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_three_carve_outs_are_refused_inside_an_operators_session_and_allowed_for_the_organisation()
 {
    use siphon_pbx_core::voicemail;
    use siphon_pbx_flow::ids::MailboxId;

    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let tenant = tenant_of(&test, "office.test").await;
    // A SIP domain, without which no extension can have a password at all: the credential carve-out has to
    // be refused where issuing one would otherwise work.
    assert_eq!(
        operator
            .json(
                "PUT",
                &format!("/api/v1/operator/organisations/{id}/sip-domain"),
                json!({ "sip_domain": "phones.office.test" }),
            )
            .await
            .status,
        StatusCode::OK
    );

    // Everything the carve-outs are about, made by the organisation itself.
    let flow = publish_closed_line(&mut office).await;
    let mailbox = office
        .json("POST", "/api/v1/mailboxes", json!({ "name": "Inbox" }))
        .await;
    assert_eq!(mailbox.status, StatusCode::CREATED, "{}", mailbox.body);
    let mailbox_id = mailbox.body["id"].as_str().expect("id").to_owned();
    voicemail::save(
        &test.database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &MailboxId::from(mailbox_id.clone()),
            key: "carve-out-recording",
            sip_call_id: "voicemail@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(),
    )
    .await
    .expect("a message in the mailbox");
    let messages = office
        .get(&format!("/api/v1/mailboxes/{mailbox_id}/messages"))
        .await;
    assert_eq!(messages.status, StatusCode::OK, "{}", messages.body);
    let message = messages.body[0]["id"].as_str().expect("id").to_owned();

    // A transcribed AND recorded call, for the other two thirds of the call-content carve-out.
    let at: jiff::Timestamp = "2026-09-28T09:00:00Z".parse().expect("timestamp");
    let sip_call_id = "carve-out@example.invalid";
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                node: siphon_pbx_flow::ids::NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call");
    // A recording of that same call, which is the third place what a caller said is kept — and the one
    // most likely to be reached for, being the conversation itself rather than a message left behind.
    {
        let recorded = siphon_pbx_core::calls::by_sip_call_id(
            &test.database,
            &siphon_pbx_core::access::Viewer::Everything(tenant.clone()),
            sip_call_id,
        )
        .await
        .expect("find the call");
        let row = recorded.first().expect("the call is there");
        siphon_pbx_core::call_recordings::store(
            &test.database,
            &tenant,
            &row.id,
            &siphon_pbx_core::call_recordings::NewPart {
                position: 1,
                started_at: at,
                key: "carve-out-call-recording",
                format: siphon_pbx_core::call_recordings::Format::Wav,
                audio: &wav(),
            },
        )
        .await
        .expect("store the recording");
    }
    siphon_pbx_core::transcripts::store(
        &test.database,
        &tenant,
        sip_call_id,
        siphon_pbx_core::ai::transcript::Transcript {
            segments: vec![siphon_pbx_core::ai::transcript::Segment {
                speaker: siphon_pbx_core::ai::transcript::Speaker::Caller,
                start_ms: 0,
                end_ms: 1_000,
                text: "Something a caller said.".to_owned(),
            }],
            language: Some("en".to_owned()),
            summary: Some("A short call.".to_owned()),
            truncated: false,
        },
    )
    .await
    .expect("store the transcript");
    let calls = office
        .get(&format!("/api/v1/calls?call_id={sip_call_id}"))
        .await;
    let call = calls.body[0]["id"].as_str().expect("a call id").to_owned();

    // A trunk with a password, and an API token to revoke.
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier", "direction": "both", "host": "registrar.example.com",
                "transport": "tls", "authentication": "digest",
                "username": "office", "password": "the carrier's secret", "registers": true
            }),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    let trunk_id = trunk.body["id"].as_str().expect("id").to_owned();
    let token = office
        .json(
            "POST",
            "/api/v1/tokens",
            json!({ "name": "Theirs", "scopes": ["flows:read"] }),
        )
        .await;
    assert_eq!(token.status, StatusCode::CREATED, "{}", token.body);
    let token_id = token.body["id"].as_str().expect("id").to_owned();
    // A provider with a key, and a voice bot with a secret: the other two records whose secret is carved
    // out while the rest of them is not.
    let provider = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Speech", "kind": "cartesia", "hosting": "cloud",
                "base_url": "https://api.example.com", "api_key": "the-organisations-key",
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let provider_id = provider.body["id"].as_str().expect("id").to_owned();
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "wss://bot.example.com/calls",
                "secret": "the-organisations-bot-secret",
            }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    let bot_id = bot.body["id"].as_str().expect("id").to_owned();

    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;

    // What an operator acting as the organisation may do, proven first: without these the refusals below
    // would pass with the whole session broken.
    for (method, path, body) in [
        (
            "PUT",
            "/api/v1/organisation".to_owned(),
            json!({ "name": "Example Office", "time_zone": "Europe/Amsterdam" }),
        ),
        (
            "POST",
            "/api/v1/mailboxes".to_owned(),
            json!({ "name": "Added by the operator" }),
        ),
        (
            "PUT",
            format!("/api/v1/mailboxes/{mailbox_id}"),
            json!({ "name": "Renamed by the operator" }),
        ),
    ] {
        let allowed = inside.json(method, &path, body).await;
        assert!(
            allowed.status.is_success(),
            "{method} {path}: {}",
            allowed.body
        );
    }
    // The metadata half of the call-content carve-out: which messages there are, and which calls, are read.
    let listed = inside
        .get(&format!("/api/v1/mailboxes/{mailbox_id}/messages"))
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body[0]["id"], message);
    assert_eq!(listed.body[0]["caller_number"], "+15550142");
    assert_eq!(inside.get("/api/v1/calls").await.status, StatusCode::OK);

    // Destroying anything is refused.
    for path in [
        format!("/api/v1/flows/{flow}"),
        format!("/api/v1/mailboxes/{mailbox_id}"),
        format!("/api/v1/mailboxes/{mailbox_id}/messages/{message}"),
        format!("/api/v1/trunks/{trunk_id}"),
        "/api/v1/extensions/201".to_owned(),
    ] {
        let refused = inside.delete(&path).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{path}: {}",
            refused.body
        );
        assert_eq!(error_code(&refused), "destructive_in_a_view", "{path}");
    }

    // Credentials and secrets are refused, whether issued, revoked, handed to a phone, or set on the way
    // through a change that is otherwise allowed.
    let issued = inside.post("/api/v1/extensions/201/credential").await;
    assert_eq!(issued.status, StatusCode::FORBIDDEN, "{}", issued.body);
    assert_eq!(error_code(&issued), "secret_in_a_view");
    let revoked = inside.delete("/api/v1/extensions/201/credential").await;
    assert_eq!(revoked.status, StatusCode::FORBIDDEN, "{}", revoked.body);
    assert_eq!(error_code(&revoked), "secret_in_a_view");
    let provisioned = inside.post("/api/v1/extensions/201/provisioning").await;
    assert_eq!(
        provisioned.status,
        StatusCode::FORBIDDEN,
        "{}",
        provisioned.body
    );
    assert_eq!(error_code(&provisioned), "secret_in_a_view");
    let token_issued = inside
        .json(
            "POST",
            "/api/v1/tokens",
            json!({ "name": "The operator's", "scopes": ["flows:read"] }),
        )
        .await;
    assert_eq!(
        token_issued.status,
        StatusCode::FORBIDDEN,
        "{}",
        token_issued.body
    );
    assert_eq!(error_code(&token_issued), "secret_in_a_view");
    let token_revoked = inside.delete(&format!("/api/v1/tokens/{token_id}")).await;
    assert_eq!(
        token_revoked.status,
        StatusCode::FORBIDDEN,
        "{}",
        token_revoked.body
    );
    assert_eq!(error_code(&token_revoked), "secret_in_a_view");
    // A record holding a secret is closed to the operator as a whole: moving it would send the stored
    // secret somewhere of the operator's choosing. Each has its own test, with the operator moving the same
    // record while it holds no secret beside it; here it is one more refusal of the family.
    for (path, body) in [
        (
            format!("/api/v1/trunks/{trunk_id}"),
            json!({
                "name": "Carrier", "direction": "both", "host": "other.registrar.example.com",
                "transport": "tls", "authentication": "digest",
                "username": "office", "registers": true
            }),
        ),
        (
            format!("/api/v1/ai/providers/{provider_id}"),
            json!({
                "name": "Speech", "kind": "cartesia", "hosting": "cloud",
                "base_url": "https://other.example.com",
            }),
        ),
        (
            format!("/api/v1/voice-bots/{bot_id}"),
            json!({ "name": "Assistant", "endpoint": "wss://bot.example.com/other-calls" }),
        ),
    ] {
        let moved = inside.json("PUT", &path, body).await;
        assert_eq!(
            moved.status,
            StatusCode::FORBIDDEN,
            "{path}: {}",
            moved.body
        );
        assert_eq!(error_code(&moved), "secret_in_a_view", "{path}");
    }
    // Nor may the password be replaced, on the very same endpoint.
    let password = inside
        .json(
            "PUT",
            &format!("/api/v1/trunks/{trunk_id}"),
            json!({
                "name": "Carrier", "direction": "both", "host": "other.registrar.example.com",
                "transport": "tls", "authentication": "digest",
                "username": "office", "password": "the operator's own", "registers": true
            }),
        )
        .await;
    assert_eq!(password.status, StatusCode::FORBIDDEN, "{}", password.body);
    assert_eq!(error_code(&password), "secret_in_a_view");
    // Nor the other way the stored one changes: moving the trunk to authentication by IP clears it, which a
    // check on the body alone would have let through.
    let cleared = inside
        .json(
            "PUT",
            &format!("/api/v1/trunks/{trunk_id}"),
            json!({
                "name": "Carrier", "direction": "both", "host": "other.registrar.example.com",
                "transport": "tls", "authentication": "ip",
                "source_networks": ["198.51.100.0/24"], "registers": false
            }),
        )
        .await;
    assert_eq!(cleared.status, StatusCode::FORBIDDEN, "{}", cleared.body);
    assert_eq!(error_code(&cleared), "secret_in_a_view");
    // And the same on the other two records whose secret is carved out while the rest is not.
    let key = inside
        .json(
            "PUT",
            &format!("/api/v1/ai/providers/{provider_id}"),
            json!({
                "name": "Speech", "kind": "cartesia", "hosting": "cloud",
                "base_url": "https://other.example.com", "api_key": "a-key-of-the-operators",
            }),
        )
        .await;
    assert_eq!(key.status, StatusCode::FORBIDDEN, "{}", key.body);
    assert_eq!(error_code(&key), "secret_in_a_view");
    let bot_secret = inside
        .json(
            "PUT",
            &format!("/api/v1/voice-bots/{bot_id}"),
            json!({
                "name": "Assistant",
                "endpoint": "wss://bot.example.com/other-calls",
                "secret": "a-secret-of-the-operators",
            }),
        )
        .await;
    assert_eq!(
        bot_secret.status,
        StatusCode::FORBIDDEN,
        "{}",
        bot_secret.body
    );
    assert_eq!(error_code(&bot_secret), "secret_in_a_view");

    // What a caller said is refused, in both the places it is kept.
    let audio = inside
        .get(&format!(
            "/api/v1/mailboxes/{mailbox_id}/messages/{message}/audio"
        ))
        .await;
    assert_eq!(audio.status, StatusCode::FORBIDDEN, "{}", audio.body);
    assert_eq!(error_code(&audio), "call_content_in_a_view");
    let transcript = inside
        .get(&format!("/api/v1/calls/{call}/transcript"))
        .await;
    assert_eq!(
        transcript.status,
        StatusCode::FORBIDDEN,
        "{}",
        transcript.body
    );
    assert_eq!(error_code(&transcript), "call_content_in_a_view");
    assert!(
        !transcript
            .body
            .to_string()
            .contains("Something a caller said"),
        "the refusal carried the transcript: {}",
        transcript.body
    );

    // A recording is the third place, and it is refused the same way.
    let recorded = inside
        .get(&format!("/api/v1/calls/{call}/recording/1"))
        .await;
    assert_eq!(recorded.status, StatusCode::FORBIDDEN, "{}", recorded.body);
    assert_eq!(error_code(&recorded), "call_content_in_a_view");
    // Deleting it is refused for the other reason and with the other code: an operator may not throw
    // away an organisation's recordings, and nobody can undo it for them afterwards.
    assert_eq!(
        error_code(
            &inside
                .delete(&format!("/api/v1/calls/{call}/recording"))
                .await
        ),
        "destructive_in_a_view"
    );
    // **And the metadata beside it is NOT carved out**, which is the line this feature draws: that a
    // call was recorded, in how many parts and of what length, an operator acting as the organisation
    // may read. Asserted here rather than left implicit, because a carve-out that quietly took the
    // metadata with it would be indistinguishable from this one in every other test.
    let listed = inside.get(&format!("/api/v1/calls/{call}/recording")).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(
        listed.body.as_array().map(Vec::len),
        Some(1),
        "the parts are listed: {}",
        listed.body
    );
    assert!(
        listed.body[0]["duration_ms"].as_i64().unwrap_or_default() > 0,
        "and say how long they play: {}",
        listed.body
    );

    // The signed-in account's own way in is a different answer again: there is no account here to change.
    let own_password = inside
        .json(
            "PUT",
            "/api/v1/session/password",
            json!({ "current_password": PASSWORD, "new_password": "another correct horse battery" }),
        )
        .await;
    assert_eq!(
        own_password.status,
        StatusCode::FORBIDDEN,
        "{}",
        own_password.body
    );
    assert_eq!(error_code(&own_password), "no_account_in_a_view");
    let passkeys = inside.get("/api/v1/session/passkeys").await;
    assert_eq!(passkeys.status, StatusCode::FORBIDDEN, "{}", passkeys.body);
    assert_eq!(error_code(&passkeys), "no_account_in_a_view");

    // Nothing was destroyed or reissued by any of that.
    assert_eq!(
        office.get(&format!("/api/v1/flows/{flow}")).await.status,
        StatusCode::OK
    );
    assert_eq!(
        office
            .get(&format!("/api/v1/mailboxes/{mailbox_id}/messages"))
            .await
            .body
            .as_array()
            .expect("messages")
            .len(),
        1
    );
    assert_eq!(
        office
            .get("/api/v1/tokens")
            .await
            .body
            .as_array()
            .expect("tokens")
            .len(),
        1
    );

    // THE POSITIVE CONTROL for every carve-out: the organisation's own user reaches each of them on the
    // same endpoint. Without this each refusal above could be an unreachable path rather than a refusal.
    let audio = office
        .get(&format!(
            "/api/v1/mailboxes/{mailbox_id}/messages/{message}/audio"
        ))
        .await;
    assert_eq!(audio.status, StatusCode::OK, "{}", audio.body);
    let theirs = office
        .get(&format!("/api/v1/calls/{call}/transcript"))
        .await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    assert_eq!(theirs.body["summary"], "A short call.");
    let played = office
        .get(&format!("/api/v1/calls/{call}/recording/1"))
        .await;
    assert_eq!(played.status, StatusCode::OK, "{}", played.body);
    assert_eq!(
        office
            .delete(&format!("/api/v1/calls/{call}/recording"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .post("/api/v1/extensions/201/credential")
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        office
            .post("/api/v1/extensions/201/provisioning")
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        office
            .delete("/api/v1/extensions/201/credential")
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .delete(&format!("/api/v1/tokens/{token_id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .json(
                "PUT",
                &format!("/api/v1/trunks/{trunk_id}"),
                json!({
                    "name": "Carrier", "direction": "both", "host": "other.registrar.example.com",
                    "transport": "tls", "authentication": "digest",
                    "username": "office", "password": "their own new secret", "registers": true
                }),
            )
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        office
            .delete(&format!(
                "/api/v1/mailboxes/{mailbox_id}/messages/{message}"
            ))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.delete(&format!("/api/v1/flows/{flow}")).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .json(
                "PUT",
                "/api/v1/session/password",
                json!({ "current_password": PASSWORD, "new_password": "another correct horse battery" }),
            )
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.get("/api/v1/session/passkeys").await.status,
        StatusCode::OK
    );
    assert_eq!(
        office
            .json(
                "PUT",
                &format!("/api/v1/ai/providers/{provider_id}"),
                json!({
                    "name": "Speech", "kind": "cartesia", "hosting": "cloud",
                    "base_url": "https://other.example.com", "api_key": "their-own-new-key",
                }),
            )
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        office
            .json(
                "PUT",
                &format!("/api/v1/voice-bots/{bot_id}"),
                json!({
                    "name": "Assistant",
                    "endpoint": "wss://bot.example.com/other-calls",
                    "secret": "their-own-new-bot-secret",
                }),
            )
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        office
            .json(
                "PUT",
                &format!("/api/v1/trunks/{trunk_id}"),
                json!({
                    "name": "Carrier", "direction": "both", "host": "other.registrar.example.com",
                    "transport": "tls", "authentication": "ip",
                    "source_networks": ["198.51.100.0/24"], "registers": false
                }),
            )
            .await
            .status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

/// Send `body` to `path` as `app` and insist it succeeded.
async fn put_succeeds(app: &mut App, path: &str, body: Value) -> Value {
    let reply = app.json("PUT", path, body).await;
    assert_eq!(reply.status, StatusCode::OK, "PUT {path}: {}", reply.body);
    reply.body
}

/// Send `body` to `path` as `app` and insist it was refused as touching a secret inside a view.
async fn put_is_refused_as_a_secret(app: &mut App, path: &str, body: Value) {
    let reply = app.json("PUT", path, body).await;
    assert_eq!(
        reply.status,
        StatusCode::FORBIDDEN,
        "PUT {path}: {}",
        reply.body
    );
    assert_eq!(error_code(&reply), "secret_in_a_view", "PUT {path}");
}

#[tokio::test]
async fn an_operator_acting_as_the_organisation_cannot_move_a_trunk_that_holds_a_password() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let settings = |host: &str, port: u16, transport: &str, name: &str| {
        json!({
            "name": name, "direction": "both", "host": host, "port": port,
            "transport": transport, "authentication": "digest",
            "username": "office", "registers": true
        })
    };

    // A trunk recognised by its source network holds no secret, so everything about it stays an operator's
    // to change: the control that shows the refusals below are about the password and nothing else.
    let created = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier", "direction": "both", "host": "registrar.example.com",
                "transport": "udp", "authentication": "ip",
                "source_networks": ["198.51.100.0/24"], "registers": false
            }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let path = format!(
        "/api/v1/trunks/{}",
        created.body["id"].as_str().expect("id")
    );
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let moved = put_succeeds(
        &mut inside,
        &path,
        json!({
            "name": "Carrier", "direction": "both", "host": "moved.example.com",
            "transport": "udp", "authentication": "ip",
            "source_networks": ["198.51.100.0/24"], "registers": false
        }),
    )
    .await;
    assert_eq!(moved["host"], "moved.example.com");

    // The organisation gives the trunk a password. From here on the trunk decides where that password is
    // sent, so an operator may change none of it.
    let mut with_password = settings("registrar.example.com", 5061, "tls", "Carrier");
    with_password["password"] = json!("the carrier's secret");
    let with_password = put_succeeds(&mut office, &path, with_password).await;
    assert_eq!(with_password["has_password"], true);

    for attempt in [
        // The host, which is the whole of the exfiltration.
        settings("collector.example.net", 5061, "tls", "Carrier"),
        // The port and the transport, which move it too: a plain transport would carry it in clear.
        settings("registrar.example.com", 5099, "tls", "Carrier"),
        settings("registrar.example.com", 5061, "udp", "Carrier"),
        // And nothing else either: the record is read-only as a whole, so no field can have been missed
        // from a list of the ones that move it.
        settings(
            "registrar.example.com",
            5061,
            "tls",
            "Renamed by the operator",
        ),
    ] {
        put_is_refused_as_a_secret(&mut inside, &path, attempt).await;
    }
    let stored = office.get(&path).await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.body["host"], "registrar.example.com");
    assert_eq!(stored.body["port"], 5061);
    assert_eq!(stored.body["transport"], "tls");
    assert_eq!(stored.body["name"], "Carrier");
    assert_eq!(stored.body["has_password"], true);

    // THE POSITIVE CONTROL, on the same trunk and the same path: the organisation's own administrator moves
    // it, keeping the password.
    let theirs = put_succeeds(
        &mut office,
        &path,
        settings("collector.example.net", 5061, "tls", "Carrier"),
    )
    .await;
    assert_eq!(theirs["host"], "collector.example.net");
    assert_eq!(theirs["has_password"], true);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_acting_as_the_organisation_cannot_move_an_ai_provider_that_holds_a_key() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let settings = |kind: &str, base_url: &str, name: &str| json!({ "name": name, "kind": kind, "hosting": "local", "base_url": base_url });

    // A provider with no key holds nothing to send anywhere, so an operator may still move it: the control
    // that shows the refusals below are about the key.
    let created = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            settings("deepgram", "https://speech.example.com", "Speech"),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["has_api_key"], false);
    let path = format!(
        "/api/v1/ai/providers/{}",
        created.body["id"].as_str().expect("id")
    );
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let moved = put_succeeds(
        &mut inside,
        &path,
        settings("deepgram", "https://moved.example.com", "Speech"),
    )
    .await;
    assert_eq!(moved["base_url"], "https://moved.example.com");

    // The organisation gives it a key. The next generation sends that key to the base URL, so an operator
    // may change nothing about the provider from here on.
    let mut keyed = settings("deepgram", "https://speech.example.com", "Speech");
    keyed["api_key"] = json!("the-organisations-key");
    let with_key = put_succeeds(&mut office, &path, keyed).await;
    assert_eq!(with_key["has_api_key"], true);

    for attempt in [
        // The base URL, which is the whole of the exfiltration.
        settings("deepgram", "https://collector.example.net", "Speech"),
        // The kind, which decides the path and the header the key goes out in.
        settings("cartesia", "https://speech.example.com", "Speech"),
        // And nothing else either: the record is read-only as a whole.
        settings(
            "deepgram",
            "https://speech.example.com",
            "Renamed by the operator",
        ),
    ] {
        put_is_refused_as_a_secret(&mut inside, &path, attempt).await;
    }
    let stored = office.get(&path).await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.body["base_url"], "https://speech.example.com");
    assert_eq!(stored.body["kind"], "deepgram");
    assert_eq!(stored.body["name"], "Speech");
    assert_eq!(stored.body["has_api_key"], true);

    // THE POSITIVE CONTROL, on the same provider and the same path: the organisation moves it, keeping the
    // key.
    let theirs = put_succeeds(
        &mut office,
        &path,
        settings("deepgram", "https://collector.example.net", "Speech"),
    )
    .await;
    assert_eq!(theirs["base_url"], "https://collector.example.net");
    assert_eq!(theirs["has_api_key"], true);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_acting_as_the_organisation_cannot_move_a_voice_bot_that_holds_a_secret() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;

    // A bot with no secret: an operator may still move it, which is the control for the refusal below.
    let created = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Assistant", "endpoint": "wss://bot.example.com/calls" }),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let bot_id = created.body["id"].as_str().expect("id").to_owned();
    let path = format!("/api/v1/voice-bots/{bot_id}");
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let moved = put_succeeds(
        &mut inside,
        &path,
        json!({ "name": "Assistant", "endpoint": "wss://moved.example.com/calls" }),
    )
    .await;
    assert_eq!(moved["endpoint"], "wss://moved.example.com/calls");

    // The organisation gives it a secret, and from then on the bot is read-only to an operator.
    let with_secret = put_succeeds(
        &mut office,
        &path,
        json!({
            "name": "Assistant", "endpoint": "wss://bot.example.com/calls",
            "secret": "the-organisations-bot-secret",
        }),
    )
    .await;
    assert_eq!(with_secret["has_secret"], true);
    put_is_refused_as_a_secret(
        &mut inside,
        &path,
        json!({ "name": "Assistant", "endpoint": "wss://collector.example.net/calls" }),
    )
    .await;
    let stored = office.get(&path).await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.body["endpoint"], "wss://bot.example.com/calls");
    assert_eq!(stored.body["has_secret"], true);

    // THE POSITIVE CONTROL, on the same path: the organisation moves its own bot and keeps the secret.
    let theirs = put_succeeds(
        &mut office,
        &path,
        json!({ "name": "Assistant", "endpoint": "wss://collector.example.net/calls" }),
    )
    .await;
    assert_eq!(theirs["endpoint"], "wss://collector.example.net/calls");
    assert_eq!(theirs["has_secret"], true);
    test.finish().await.expect("cleanup");
}

/// Set `organisation` up with an AI provider holding `key`, a language model, a recogniser and a voice on
/// it, and a hosted voice bot naming all three. Returns the bot's id.
///
/// The provider's address is loopback, which is what lets a key be stored against it at all: a credential
/// may cross TLS or loopback and nothing else.
async fn a_hosted_bot(organisation: &mut App, name: &str, key: &str, port: u16) -> String {
    let provider = organisation
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Own endpoint", "kind": "openai-compatible", "hosting": "local",
                "base_url": format!("http://127.0.0.1:{port}"), "api_key": key,
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let provider_id = provider.body["id"].as_str().expect("id").to_owned();
    let model = organisation
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Own model", "capability": "language-model",
                "provider_id": provider_id, "model": "a-small-model",
            }),
        )
        .await;
    assert_eq!(model.status, StatusCode::CREATED, "{}", model.body);
    let recogniser = organisation
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Own recogniser", "capability": "speech-to-text",
                "provider_id": provider_id, "model": "whisper-1", "language": "en",
            }),
        )
        .await;
    assert_eq!(
        recogniser.status,
        StatusCode::CREATED,
        "{}",
        recogniser.body
    );
    let voice = organisation
        .json(
            "POST",
            "/api/v1/ai/voices",
            json!({
                "name": "Own voice", "provider_id": provider_id,
                "model": "a-voice-model", "voice": "alloy",
            }),
        )
        .await;
    assert_eq!(voice.status, StatusCode::CREATED, "{}", voice.body);
    let bot = organisation
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": name, "kind": "hosted",
                "language_model": model.body["id"],
                "speech_to_text": recogniser.body["id"],
                "voice": voice.body["id"],
            }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    assert_eq!(bot.body["kind"], "hosted");
    assert_eq!(bot.body["has_secret"], false);
    assert!(bot.body.get("endpoint").is_none(), "{}", bot.body);
    bot.body["id"].as_str().expect("id").to_owned()
}

/// A brief for one live call of `bot`, opened on the instance's own session store as the live adapter does.
///
/// The receiver is named rather than left as `impl Send`: an opaque return type captures the borrow of the
/// app, and every later request in the test would then be refused as a second mutable borrow.
fn open_a_session(
    app: &App,
    token: &str,
    organisation: &str,
    bot: &str,
) -> tokio::sync::mpsc::Receiver<siphon_pbx_core::voice_sessions::VoiceReport> {
    app.state.voice_sessions.open(
        siphon_pbx_core::voice_sessions::SessionToken::new(token),
        &siphon_pbx_core::voice_sessions::SessionOwner {
            tenant: siphon_pbx_core::TenantId::new(organisation),
            bot: siphon_pbx_core::VoiceBotId::new(bot),
        },
        siphon_pbx_core::voice_sessions::SessionBrief {
            call_id: format!("b2b-{token}@example.invalid"),
            instructions: "Ask what the caller wants.".to_owned(),
            options: Vec::new(),
            deadline_secs: 30,
            media: siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
            audio: siphon_pbx_core::voice_bot_audio::effective(
                siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
                &siphon_pbx_core::voice_bot_audio::AudioSettings::default(),
            ),
            context: None,
            kind: siphon_pbx_core::voice_sessions::SessionKind::Call,
            summary: None,
        },
    )
}

/// A live consult session of `bot` for a warm transfer of one call of `organisation`.
fn open_a_consult(
    app: &App,
    token: &str,
    organisation: &str,
    bot: &str,
) -> tokio::sync::mpsc::Receiver<siphon_pbx_core::voice_sessions::VoiceReport> {
    app.state.voice_sessions.open(
        siphon_pbx_core::voice_sessions::SessionToken::new(token),
        &siphon_pbx_core::voice_sessions::SessionOwner {
            tenant: siphon_pbx_core::TenantId::new(organisation),
            bot: siphon_pbx_core::VoiceBotId::new(bot),
        },
        siphon_pbx_core::voice_sessions::SessionBrief {
            call_id: format!("consult-{token}@example.invalid"),
            instructions: "Ask whether they take the call.".to_owned(),
            options: Vec::new(),
            deadline_secs: 60,
            media: siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
            audio: siphon_pbx_core::voice_bot_audio::effective(
                siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
                &siphon_pbx_core::voice_bot_audio::AudioSettings::default(),
            ),
            context: None,
            kind: siphon_pbx_core::voice_sessions::SessionKind::Consult,
            summary: Some("wants to change an order".to_owned()),
        },
    )
}

/// A live session of `bot` for one call of `organisation`, whose brief carries `context`, and the bot's own
/// media preset and audio as the live adapter reads them: stored, through `voice_bots::reach`, then merged
/// by `voice_bot_audio::effective`.
async fn open_a_session_with_context(
    app: &App,
    token: &str,
    organisation: &str,
    bot: &str,
    context: siphon_pbx_core::call_context::CallContext,
) -> tokio::sync::mpsc::Receiver<siphon_pbx_core::voice_sessions::VoiceReport> {
    let reached = siphon_pbx_core::voice_bots::reach(
        &app.state.database,
        &siphon_pbx_core::TenantId::new(organisation),
        &siphon_pbx_core::VoiceBotId::new(bot),
    )
    .await
    .expect("read")
    .expect("the bot exists");
    app.state.voice_sessions.open(
        siphon_pbx_core::voice_sessions::SessionToken::new(token),
        &siphon_pbx_core::voice_sessions::SessionOwner {
            tenant: siphon_pbx_core::TenantId::new(organisation),
            bot: siphon_pbx_core::VoiceBotId::new(bot),
        },
        siphon_pbx_core::voice_sessions::SessionBrief {
            call_id: format!("b2b-{token}@example.invalid"),
            instructions: "Ask what the caller wants.".to_owned(),
            options: Vec::new(),
            deadline_secs: 30,
            media: reached.media,
            audio: siphon_pbx_core::voice_bot_audio::effective(reached.media, &reached.audio),
            context: Some(context),
            kind: siphon_pbx_core::voice_sessions::SessionKind::Call,
            summary: None,
        },
    )
}

/// A `full` context for one inbound call of `organisation`, as the live adapter assembles it.
fn a_full_context(
    organisation: &str,
    external_ref: Option<&str>,
) -> siphon_pbx_core::call_context::CallContext {
    use siphon_pbx_core::call_context::{
        CONTEXT_VERSION, CallContext, CalledContext, CallerContext, CallerPrivacy,
        OrganisationContext, TrunkContext,
    };
    CallContext {
        version: CONTEXT_VERSION,
        organisation: OrganisationContext {
            id: siphon_pbx_core::TenantId::new(organisation),
            external_ref: external_ref.map(str::to_owned),
            name: "Example Office".to_owned(),
            time_zone: "Europe/Amsterdam".to_owned(),
            locale: Some(siphon_pbx_core::locale::Locale::Nl),
        },
        // As the organisations the end-to-end run makes, whose dialling plan is country code 1 with a
        // national prefix of 1, so both numbers are at home and carry their national form.
        called: Some(CalledContext {
            number: Some("+15550100".to_owned()),
            national: Some("15550100".to_owned()),
            uri: "sip:+15550100@pbx.example.com;user=phone".to_owned(),
        }),
        caller: Some(CallerContext {
            number: Some("+15550142".to_owned()),
            national: Some("15550142".to_owned()),
            display_name: Some("Test Caller".to_owned()),
            privacy: CallerPrivacy::None,
        }),
        direction: Some(siphon_pbx_flow::model::FlowDirection::Inbound),
        trunk: Some(TrunkContext {
            id: siphon_pbx_core::TrunkId::new("22222222-2222-4222-8222-222222222222"),
            name: "Carrier".to_owned(),
        }),
        // One transfer destination, by name, description and modes: what a bot author writes against. Its
        // target is never in a brief.
        destinations: vec![siphon_pbx_core::transfer_destinations::BriefDestination {
            name: "support".into(),
            description: "Problems with something already bought".to_owned(),
            modes: vec![
                siphon_pbx_core::transfer_destinations::TransferMode::Cold,
                siphon_pbx_core::transfer_destinations::TransferMode::Refer,
            ],
        }],
        any_number: false,
    }
}

/// The transfer route: authenticated as a report is, held open until the call settles the transfer, and
/// answered with the call's verdict, its refusal, or why the request could not be read.
#[tokio::test]
async fn a_bots_transfer_request_is_held_until_its_verdict_and_refused_with_its_reason() {
    use siphon_pbx_core::voice_sessions::{TransferAnswer, TransferAsked, VoiceReport};
    use siphon_pbx_flow::executor::TransferVerdict;
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-assistants-own-secret",
            }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    let bot_id = bot.body["id"].as_str().expect("id").to_owned();
    let mut reports = open_a_session(&office, "00000000000000b1", &office_id, &bot_id);
    // The call's side, standing in for the call's actor: a transfer to `support` is answered with a
    // verdict, anything else is refused the way the actor refuses one the organisation does not list.
    let call = tokio::spawn(async move {
        let mut asked = Vec::new();
        while let Some(report) = reports.recv().await {
            let VoiceReport::Transfer(request) = report else {
                continue;
            };
            asked.push((request.to.clone(), request.mode, request.summary.clone()));
            let answer = match &request.to {
                TransferAsked::Destination(name) if name.as_str() == "support" => {
                    TransferAnswer::Settled {
                        verdict: TransferVerdict::NoAnswer,
                        reason: Some("nobody answered at the destination".to_owned()),
                    }
                }
                _ => TransferAnswer::Refused {
                    code: "unknown_destination",
                    message: "not a destination this call may be transferred to".to_owned(),
                },
            };
            request.reply.answer(answer);
        }
        asked
    });
    let path = "/voice/sessions/00000000000000b1/transfer";
    let secret = "the-assistants-own-secret";

    let settled = office
        .session_request(
            path,
            secret,
            Some(json!({"destination": "support", "mode": "cold", "summary": "an order"})),
            None,
        )
        .await;
    assert_eq!(settled.status, StatusCode::OK, "{}", settled.body);
    assert_eq!(settled.body["outcome"], "no_answer");
    assert_eq!(settled.body["reason"], "nobody answered at the destination");
    assert_eq!(settled.cache_control.as_deref(), Some("no-store"));

    let refused = office
        .session_request(
            path,
            secret,
            Some(json!({"destination": "billing", "mode": "cold"})),
            None,
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["reason"], "unknown_destination");

    // Warm reaches the call as every other mode does, and is answered with the call's verdict.
    let warm = office
        .session_request(
            path,
            secret,
            Some(json!({"destination": "support", "mode": "warm", "summary": "an order"})),
            None,
        )
        .await;
    assert_eq!(warm.status, StatusCode::OK, "{}", warm.body);
    assert_eq!(warm.body["outcome"], "no_answer");

    // A request naming both, or neither, is not one this can read.
    for body in [
        json!({"destination": "support", "number": "+15550142", "mode": "cold"}),
        json!({"mode": "cold"}),
        json!({"destination": "support", "mode": "sideways"}),
    ] {
        let unread = office
            .session_request(path, secret, Some(body.clone()), None)
            .await;
        assert_eq!(
            unread.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            unread.body
        );
        assert_eq!(unread.body["reason"], "bad_request");
    }

    // A wrong secret is the same 404 any other miss is, and reaches nothing.
    let wrong = office
        .session_request(
            path,
            "not-the-secret",
            Some(json!({"destination": "support", "mode": "cold"})),
            None,
        )
        .await;
    assert_eq!(wrong.status, StatusCode::NOT_FOUND);

    // Only the three well-formed, authenticated requests reached the call: the unreadable ones and the wrong
    // secret did not.
    office
        .state
        .voice_sessions
        .close(&siphon_pbx_core::voice_sessions::SessionToken::new(
            "00000000000000b1",
        ));
    let asked = call.await.expect("the call's side");
    assert_eq!(
        asked
            .iter()
            .map(|(to, _, _)| to.as_str().to_owned())
            .collect::<Vec<_>>(),
        vec![
            "support".to_owned(),
            "billing".to_owned(),
            "support".to_owned()
        ]
    );
    assert_eq!(asked[0].2, "an order");
    assert_eq!(
        asked[2].1,
        siphon_pbx_core::transfer_destinations::TransferMode::Warm
    );
    // After the session is gone, a transfer names nothing.
    let gone = office
        .session_request(
            path,
            secret,
            Some(json!({"destination": "support", "mode": "cold"})),
            None,
        )
        .await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND);
}

/// The hold prompt a warm transfer plays is one of the organisation's own: set and read back, another
/// organisation's refused as one that does not exist, and a prompt it names cannot be deleted under it.
#[tokio::test]
async fn the_hold_prompt_is_the_organisations_own_and_cannot_be_deleted_while_it_is_set() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _other_id) =
        onboard_other(&mut operator, "other.test", "them@example.com").await;
    let upload = |app: &App| {
        app.builder("POST", "/api/v1/prompts?name=Hold%20music")
            .header(header::CONTENT_TYPE, "audio/wav")
            .body(Body::from(wav()))
            .unwrap()
    };
    let ours = office.send(upload(&office)).await;
    assert_eq!(ours.status, StatusCode::CREATED, "{}", ours.body);
    let ours = ours.body["id"].as_str().expect("id").to_owned();
    let theirs = other.send(upload(&other)).await;
    let theirs = theirs.body["id"].as_str().expect("id").to_owned();
    let path = "/api/v1/settings/transfer-destinations";
    let set = |prompt: &str| json!({ "destinations": [], "allow_any_number": false, "hold_prompt": prompt });

    let written = office.json("PUT", path, set(&ours)).await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    assert_eq!(written.body["hold_prompt"], ours.as_str());
    assert_eq!(office.get(path).await.body["hold_prompt"], ours.as_str());

    // Another organisation's prompt is refused, and the setting is left as it was.
    let refused = office.json("PUT", path, set(&theirs)).await;
    assert!(refused.status.is_client_error(), "{}", refused.body);
    assert_eq!(office.get(path).await.body["hold_prompt"], ours.as_str());

    // Named by the setting, the prompt cannot be deleted; unset, it can.
    let delete = format!("/api/v1/prompts/{ours}");
    let held = office.delete(&delete).await;
    assert_eq!(held.status, StatusCode::CONFLICT, "{}", held.body);
    assert!(
        held.body.to_string().contains("hold prompt"),
        "{}",
        held.body
    );
    let unset = office
        .json(
            "PUT",
            path,
            json!({ "destinations": [], "allow_any_number": false }),
        )
        .await;
    assert_eq!(unset.body["hold_prompt"], Value::Null);
    assert!(office.delete(&delete).await.status.is_success());
}

/// A consult takes a verdict and nothing else, and a caller's session takes no verdict: `accept` and
/// `decline` reach the consult's call, a consult's transfer is refused `403 not_on_a_consult`, and a verdict
/// on a caller's own session is the `404` any report that reaches nothing gets.
#[tokio::test]
async fn a_verdict_is_taken_on_a_consult_only_and_a_consult_may_not_transfer() {
    use siphon_pbx_core::voice_sessions::VoiceReport;
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-assistants-own-secret",
            }),
        )
        .await;
    let bot_id = bot.body["id"].as_str().expect("id").to_owned();
    let secret = "the-assistants-own-secret";
    let mut consult = open_a_consult(&office, "00000000000000c1", &office_id, &bot_id);
    let mut caller = open_a_session(&office, "00000000000000c2", &office_id, &bot_id);

    // The consult's brief says what it is for.
    let brief = office
        .session_request("/voice/sessions/00000000000000c1", secret, None, None)
        .await;
    assert_eq!(brief.status, StatusCode::OK, "{}", brief.body);
    assert_eq!(brief.body["kind"], "consult");
    assert_eq!(brief.body["summary"], "wants to change an order");

    let accepted = office
        .session_request(
            "/voice/sessions/00000000000000c1/report",
            secret,
            Some(json!({"outcome": "accept"})),
            None,
        )
        .await;
    assert_eq!(accepted.status, StatusCode::NO_CONTENT);
    assert_eq!(consult.recv().await, Some(VoiceReport::Accept));
    let declined = office
        .session_request(
            "/voice/sessions/00000000000000c1/report",
            secret,
            Some(json!({"outcome": "decline", "reason": "in a meeting"})),
            None,
        )
        .await;
    assert_eq!(declined.status, StatusCode::NO_CONTENT);
    assert_eq!(
        consult.recv().await,
        Some(VoiceReport::Decline {
            reason: "in a meeting".to_owned()
        })
    );
    // A consult cannot choose, nor transfer.
    let chose = office
        .session_request(
            "/voice/sessions/00000000000000c1/report",
            secret,
            Some(json!({"outcome": "chose", "option": "sales"})),
            None,
        )
        .await;
    assert_eq!(chose.status, StatusCode::NOT_FOUND);
    let transfer = office
        .session_request(
            "/voice/sessions/00000000000000c1/transfer",
            secret,
            Some(json!({"destination": "support", "mode": "cold"})),
            None,
        )
        .await;
    assert_eq!(transfer.status, StatusCode::FORBIDDEN, "{}", transfer.body);
    assert_eq!(transfer.body["reason"], "not_on_a_consult");
    assert!(consult.try_recv().is_err());

    // The caller's own session refuses a verdict, and takes a choice: the control on the same route.
    let verdict = office
        .session_request(
            "/voice/sessions/00000000000000c2/report",
            secret,
            Some(json!({"outcome": "accept"})),
            None,
        )
        .await;
    assert_eq!(verdict.status, StatusCode::NOT_FOUND);
    assert!(caller.try_recv().is_err());
    let chose = office
        .session_request(
            "/voice/sessions/00000000000000c2/report",
            secret,
            Some(json!({"outcome": "chose", "option": "sales"})),
            None,
        )
        .await;
    assert_eq!(chose.status, StatusCode::NO_CONTENT);
    assert!(matches!(
        caller.recv().await,
        Some(VoiceReport::Chose { .. })
    ));
}

/// A transfer the call stops answering for — it ended, or left the bot — is answered `failed` rather than
/// left open until the route's own deadline.
#[tokio::test]
async fn a_transfer_whose_call_goes_away_is_answered_failed_at_once() {
    use siphon_pbx_core::voice_sessions::VoiceReport;
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-assistants-own-secret",
            }),
        )
        .await;
    let bot_id = bot.body["id"].as_str().expect("id").to_owned();
    let mut reports = open_a_session(&office, "00000000000000b2", &office_id, &bot_id);
    let call = tokio::spawn(async move {
        // The request is taken and dropped unanswered, as a call that ended mid-transfer drops it.
        if let Some(VoiceReport::Transfer(request)) = reports.recv().await {
            drop(request);
        }
    });
    let started = std::time::Instant::now();
    let answered = office
        .session_request(
            "/voice/sessions/00000000000000b2/transfer",
            "the-assistants-own-secret",
            Some(json!({"destination": "support", "mode": "cold"})),
            None,
        )
        .await;
    call.await.expect("the call's side");
    assert_eq!(answered.status, StatusCode::OK, "{}", answered.body);
    assert_eq!(answered.body["outcome"], "failed");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}

/// A brief carrying a `full` context, as a bot reads it over the route, pinned to
/// `deploy/e2e/voice-brief.fixture.json`: the live end-to-end run checks the brief a stub bot really fetched on
/// a real call against that same file, so the shape a bot author writes against is the one this server
/// emits. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn a_brief_with_a_full_context_is_the_shape_published_for_bot_authors() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-assistants-own-secret", "context": "full",
                "media": "bot_turns", "audio": { "echo_cancellation": false },
            }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    assert_eq!(bot.body["context"], "full");
    let bot_id = bot.body["id"].as_str().expect("id").to_owned();
    let _session = open_a_session_with_context(
        &office,
        "00000000000000a1",
        &office_id,
        &bot_id,
        a_full_context(&office_id, Some("CUST-0042")),
    )
    .await;
    let read = office
        .as_a_bot(
            "/voice/sessions/00000000000000a1",
            Some("the-assistants-own-secret"),
            false,
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let mut brief = read.body.clone();
    assert_eq!(brief["context"]["version"], 1);
    // The effective audio, every setting as the engine runs this bot's leg: `bot_turns` with the bot's own
    // canceller turned off.
    assert_eq!(brief["media"], "bot_turns");
    assert_eq!(brief["audio"]["echo_cancellation"], false);
    assert_eq!(brief["audio"]["ws_sample_rate"], 16000);
    assert_eq!(brief["context"]["organisation"]["id"], json!(office_id));
    // The only values that differ from run to run.
    brief["context"]["organisation"]["id"] = json!("00000000-0000-4000-8000-00000000000a");
    let expected = format!("{}\n", serde_json::to_string_pretty(&brief).expect("json"));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/e2e/voice-brief.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "deploy/e2e/voice-brief.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

/// A consult's brief, as the consult's bot reads it over the route, pinned to
/// `deploy/e2e/voice-consult-brief.fixture.json`: `kind: consult`, the summary, the caller's facts the bot's
/// setting allows and no destinations. The live run checks the brief a real consult handed the stub against
/// the same file. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn a_consult_brief_is_the_shape_published_for_bot_authors() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-assistants-own-secret", "context": "full",
            }),
        )
        .await;
    let bot_id = bot.body["id"].as_str().expect("id").to_owned();
    let mut context = a_full_context(&office_id, Some("CUST-0042"));
    // A consult is told no destinations, whatever the caller's bot was told.
    context.destinations = Vec::new();
    context.any_number = false;
    let _session = office.state.voice_sessions.open(
        siphon_pbx_core::voice_sessions::SessionToken::new("00000000000000d1"),
        &siphon_pbx_core::voice_sessions::SessionOwner {
            tenant: siphon_pbx_core::TenantId::new(&office_id),
            bot: siphon_pbx_core::VoiceBotId::new(&bot_id),
        },
        siphon_pbx_core::voice_sessions::SessionBrief {
            call_id: "consult-00000000000000d1@example.invalid".to_owned(),
            instructions: siphon_pbx_core::voice_sessions::consult_instructions("support"),
            options: Vec::new(),
            deadline_secs: u16::try_from(siphon_pbx_flow::executor::CONSULT_MS / 1000)
                .expect("seconds"),
            media: siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
            audio: siphon_pbx_core::voice_bot_audio::effective(
                siphon_pbx_core::voice_bot_media::BotMedia::EngineTurns,
                &siphon_pbx_core::voice_bot_audio::AudioSettings::default(),
            ),
            context: Some(context),
            kind: siphon_pbx_core::voice_sessions::SessionKind::Consult,
            summary: Some("wants to change an order".to_owned()),
        },
    );
    let read = office
        .as_a_bot(
            "/voice/sessions/00000000000000d1",
            Some("the-assistants-own-secret"),
            false,
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    let mut brief = read.body.clone();
    assert_eq!(brief["kind"], "consult");
    assert_eq!(brief["context"]["destinations"], json!([]));
    brief["context"]["organisation"]["id"] = json!("00000000-0000-4000-8000-00000000000a");
    let expected = format!("{}\n", serde_json::to_string_pretty(&brief).expect("json"));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../deploy/e2e/voice-consult-brief.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "deploy/e2e/voice-consult-brief.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_gives_an_organisation_an_external_reference_unique_across_the_deployment() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (_other, other_id) = onboard_other(&mut operator, "other.test", "them@example.com").await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let path = format!("/api/v1/operator/organisations/{office_id}/external-ref");

    // None until one is given.
    let read = operator
        .get(&format!("/api/v1/operator/organisations/{office_id}"))
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["external_ref"], Value::Null);

    // Set, trimmed, and read back on the organisation as the operator sees it.
    let set = operator
        .json("PUT", &path, json!({ "external_ref": "  CUST-0042 " }))
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["external_ref"], "CUST-0042");
    let listed = operator.get("/api/v1/operator/organisations").await;
    assert!(
        listed
            .body
            .as_array()
            .expect("organisations")
            .iter()
            .any(|organisation| organisation["id"] == json!(office_id)
                && organisation["external_ref"] == "CUST-0042"),
        "{}",
        listed.body
    );

    // Another organisation cannot take the same one; its own is fine.
    let taken = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{other_id}/external-ref"),
            json!({ "external_ref": "CUST-0042" }),
        )
        .await;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    let theirs = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{other_id}/external-ref"),
            json!({ "external_ref": "CUST-0043" }),
        )
        .await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);

    // Refused when it is not printable ASCII, or empty, and the stored one is left alone.
    for refused in [
        json!("CUST\n42"),
        json!("Kund\u{e9}"),
        json!("   "),
        json!("x".repeat(129)),
    ] {
        let answer = operator
            .json("PUT", &path, json!({ "external_ref": refused }))
            .await;
        assert_eq!(
            answer.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{refused}: {}",
            answer.body
        );
    }
    assert_eq!(
        operator
            .get(&format!("/api/v1/operator/organisations/{office_id}"))
            .await
            .body["external_ref"],
        "CUST-0042"
    );

    // The organisation's own administrator cannot set it: the operator address is not its site. The operator
    // succeeding on the same path just above is what makes this 404 a refusal and not a missing route.
    let theirs_to_set = office
        .json("PUT", &path, json!({ "external_ref": "MINE" }))
        .await;
    assert_eq!(theirs_to_set.status, StatusCode::NOT_FOUND);

    // Once set it stays: the same value again changes nothing, any other value or null is refused, and the
    // stored one is left alone. The first set above succeeding on this path is the control for each refusal.
    let again = operator
        .json("PUT", &path, json!({ "external_ref": " CUST-0042" }))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body["external_ref"], "CUST-0042");
    for refused in [json!("CUST-9999"), json!(null)] {
        let answer = operator
            .json("PUT", &path, json!({ "external_ref": refused }))
            .await;
        assert_eq!(
            answer.status,
            StatusCode::CONFLICT,
            "{refused}: {}",
            answer.body
        );
    }
    assert_eq!(
        operator
            .get(&format!("/api/v1/operator/organisations/{office_id}"))
            .await
            .body["external_ref"],
        "CUST-0042"
    );
    // The one change is in the organisation's own audit log against the operator, once: neither the repeat
    // nor the refusals wrote anything.
    let log = office.get("/api/v1/audit").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    let entries = log.body.as_array().expect("entries");
    let references: Vec<&Value> = entries
        .iter()
        .filter(|entry| {
            entry["action"]
                .as_str()
                .is_some_and(|action| action.starts_with("external_ref."))
        })
        .collect();
    assert_eq!(references.len(), 1, "{references:?}");
    assert_eq!(references[0]["action"], "external_ref.set");
    assert_eq!(references[0]["subject"], "CUST-0042");
    assert_eq!(references[0]["actor_kind"], "operator");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn what_a_bot_is_told_is_the_organisations_own_decision_and_not_an_operators_in_a_view() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;

    // The organisation's administrator sets it on a new bot and changes it on an existing one.
    let created = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream", "context": "organisation" }),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(created.body["context"], "organisation");
    let bot_id = created.body["id"].as_str().expect("id").to_owned();
    let bot_path = format!("/api/v1/voice-bots/{bot_id}");
    let changed = office
        .json(
            "PUT",
            &bot_path,
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream", "context": "full" }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["context"], "full");
    // Left out of a change, it keeps what it was rather than going back to `none`.
    let kept = office
        .json(
            "PUT",
            &bot_path,
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream" }),
        )
        .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["context"], "full");
    // A setting that is not one of the three is refused rather than read as `none`.
    let unknown = office
        .json(
            "PUT",
            &bot_path,
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream", "context": "everything" }),
        )
        .await;
    assert!(unknown.status.is_client_error(), "{}", unknown.body);

    let mut inside = enter_as_the_operator(&mut operator, &office_id, "office.test").await;
    // THE POSITIVE CONTROL: an operator acting as the organisation may still change this bot (it holds no
    // secret), and may write the setting it already has.
    let renamed = inside
        .json(
            "PUT",
            &bot_path,
            json!({ "name": "Front desk", "endpoint": "ws://127.0.0.1:9001/stream" }),
        )
        .await;
    assert_eq!(renamed.status, StatusCode::OK, "{}", renamed.body);
    let same = inside
        .json(
            "PUT",
            &bot_path,
            json!({ "name": "Front desk", "endpoint": "ws://127.0.0.1:9001/stream", "context": "full" }),
        )
        .await;
    assert_eq!(same.status, StatusCode::OK, "{}", same.body);
    // But not change it, either way.
    for context in ["none", "organisation"] {
        let refused = inside
            .json(
                "PUT",
                &bot_path,
                json!({ "name": "Front desk", "endpoint": "ws://127.0.0.1:9001/stream", "context": context }),
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{context}: {}",
            refused.body
        );
        assert_eq!(error_code(&refused), "disclosure_in_a_view", "{context}");
    }
    // Nor create a bot that is told anything; one told nothing is fine.
    let told = inside
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Night line", "endpoint": "ws://127.0.0.1:9002/stream", "context": "organisation" }),
        )
        .await;
    assert_eq!(told.status, StatusCode::FORBIDDEN, "{}", told.body);
    assert_eq!(error_code(&told), "disclosure_in_a_view");
    let untold = inside
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Night line", "endpoint": "ws://127.0.0.1:9002/stream" }),
        )
        .await;
    assert_eq!(untold.status, StatusCode::OK, "{}", untold.body);
    assert_eq!(untold.body["context"], "none");
    // The refused changes left the bot as the organisation set it.
    assert_eq!(office.get(&bot_path).await.body["context"], "full");
    test.finish().await.expect("cleanup");
}

/// A bot on the operator's own private network, reached over plain ws:// at an address written out: refused
/// by both routes while no network is named, accepted by both once the operator names it, and still refused
/// outside it or by name. Both routes reach the one check, so the verdicts and the words agree.
#[tokio::test]
async fn a_bot_on_a_named_private_network_is_accepted_by_both_routes_and_refused_without_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, office) = onboard(&test).await;
    const PRIVATE: &str = "ws://10.20.30.40:9001/stream";
    let organisation_bot = |endpoint: &str| json!({ "name": "Assistant", "endpoint": endpoint, "secret": "the-assistants-own-secret" });
    let operators_bot = |endpoint: &str| json!({ "name": "Receptionist", "endpoint": endpoint, "secret": "the-operators-own-secret" });

    // Nothing named: today's refusal on both routes, pointing at the setting.
    let mut refusing_office = office.allowing_voice_bots_on(&[]);
    let mut refusing_operator = operator.allowing_voice_bots_on(&[]);
    let refused = refusing_office
        .json("POST", "/api/v1/voice-bots", organisation_bot(PRIVATE))
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    let organisation_reason = refused.body["error"]["message"]
        .as_str()
        .expect("a reason")
        .to_owned();
    assert!(
        organisation_reason.contains("clear text"),
        "{organisation_reason}"
    );
    assert!(
        organisation_reason.contains("SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS"),
        "{organisation_reason}"
    );
    let refused = refusing_operator
        .json("PUT", "/api/v1/operator/voice-bot", operators_bot(PRIVATE))
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert_eq!(
        refused.body["error"]["message"].as_str(),
        Some(organisation_reason.as_str()),
        "the same words from both routes"
    );

    // The console is told whether the weaker rule is in force, and not which networks it names.
    let told = refusing_office.get("/api/v1/voice-runtime").await;
    assert_eq!(
        told.body["plain_ws_on_private_networks"], false,
        "{}",
        told.body
    );

    // Named: the same endpoint is accepted by both.
    let mut office = office.allowing_voice_bots_on(&["10.20.0.0/16"]);
    let told = office.get("/api/v1/voice-runtime").await;
    assert_eq!(
        told.body["plain_ws_on_private_networks"], true,
        "{}",
        told.body
    );
    assert!(!told.body.to_string().contains("10.20"), "{}", told.body);
    let mut operator = operator.allowing_voice_bots_on(&["10.20.0.0/16"]);
    let accepted = office
        .json("POST", "/api/v1/voice-bots", organisation_bot(PRIVATE))
        .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert_eq!(accepted.body["endpoint"], PRIVATE);
    let accepted = operator
        .json("PUT", "/api/v1/operator/voice-bot", operators_bot(PRIVATE))
        .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert_eq!(accepted.body["endpoint"], PRIVATE);

    // Outside the named network, or by name, still refused on both.
    for endpoint in [
        "ws://10.99.0.1:9001/stream",
        "ws://bot.internal.example:9001/stream",
    ] {
        let refused = operator
            .json("PUT", "/api/v1/operator/voice-bot", operators_bot(endpoint))
            .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{endpoint}: {}",
            refused.body
        );
        let refused = office
            .json(
                "POST",
                "/api/v1/voice-bots",
                json!({ "name": "Spare", "endpoint": endpoint }),
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{endpoint}: {}",
            refused.body
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operator_sets_what_the_deployments_bot_is_told_and_a_change_without_it_keeps_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let set = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({
                "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-operators-own-secret",
            }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    // Told nothing until the operator says otherwise.
    assert_eq!(set.body["context"], "none");
    let widened = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream", "context": "full" }),
        )
        .await;
    assert_eq!(widened.status, StatusCode::OK, "{}", widened.body);
    assert_eq!(widened.body["context"], "full");
    let kept = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream" }),
        )
        .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["context"], "full");
    assert_eq!(
        operator.get("/api/v1/operator/voice-bot").await.body["context"],
        "full"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hosted_bots_brief_carries_its_own_organisations_key_and_never_another_organisations() {
    // **The credential half of a bot this deployment runs, and the isolation half, in one test.** Two
    // organisations on one instance, each with its own provider account and its own key, each with a hosted
    // bot naming it. One runtime serves both, so nothing but the session token says which call is whose.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let (other, other_id) = onboard_other(&mut operator, "other.test", "them@example.com").await;
    let office_id = organisation_id(&mut operator, "office.test").await;

    let runtime_token = "0123456789abcdef0123";
    let mut office = office.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);
    let mut other = other.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);

    let ours = a_hosted_bot(&mut office, "Ours", "the-offices-own-key", 9109).await;
    let theirs = a_hosted_bot(&mut other, "Theirs", "the-other-organisations-key", 9110).await;

    let _our_session = open_a_session(&office, "0000000000000001", &office_id, &ours);
    let _their_session = open_a_session(&office, "0000000000000002", &other_id, &theirs);

    // Each brief carries its own organisation's account, and the runtime is told which providers to reach
    // rather than left to a default.
    let our_brief = office
        .as_a_bot(
            "/voice/sessions/0000000000000001",
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(our_brief.status, StatusCode::OK, "{}", our_brief.body);
    assert_eq!(our_brief.cache_control.as_deref(), Some("no-store"));
    let their_brief = office
        .as_a_bot(
            "/voice/sessions/0000000000000002",
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(their_brief.status, StatusCode::OK, "{}", their_brief.body);

    for (brief, key, port) in [
        (&our_brief.body, "the-offices-own-key", 9109),
        (&their_brief.body, "the-other-organisations-key", 9110),
    ] {
        for role in ["speech_to_text", "language_model", "text_to_speech"] {
            let configured = &brief["runtime"][role];
            assert_eq!(configured["dialect"], "openai-compatible", "{brief}");
            assert_eq!(configured["api_key"], key, "{brief}");
            assert_eq!(
                configured["base_url"],
                format!("http://127.0.0.1:{port}"),
                "{brief}"
            );
        }
        assert_eq!(
            brief["runtime"]["text_to_speech"]["voice"], "alloy",
            "{brief}"
        );
        assert_eq!(
            brief["runtime"]["speech_to_text"]["language"], "en",
            "{brief}"
        );
    }
    // **Neither brief holds a trace of the other organisation's account.** Compared as whole documents, so
    // a key appearing anywhere in one — under a role nobody read, or in a message — fails this.
    let ours_as_text = our_brief.body.to_string();
    let theirs_as_text = their_brief.body.to_string();
    assert!(
        !ours_as_text.contains("the-other-organisations-key"),
        "another organisation's key is in this brief: {ours_as_text}"
    );
    assert!(
        !theirs_as_text.contains("the-offices-own-key"),
        "another organisation's key is in this brief: {theirs_as_text}"
    );
    assert!(!ours_as_text.contains("9110"), "{ours_as_text}");
    assert!(!theirs_as_text.contains("9109"), "{theirs_as_text}");

    // And the rest of the rules these routes have, on a brief that now carries a credential: nothing for a
    // request with no credential, nothing for a wrong one, and nothing for anything sent by a page.
    for (credential, origin, what) in [
        (None, false, "no credential"),
        (Some("not-the-runtimes-token"), false, "a wrong credential"),
        (Some(runtime_token), true, "a request from a browser"),
    ] {
        let refused = office
            .as_a_bot("/voice/sessions/0000000000000001", credential, origin)
            .await;
        assert_eq!(
            refused.status,
            StatusCode::NOT_FOUND,
            "{what} was served a brief carrying a provider key"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_runtimes_token_opens_only_a_hosted_session_and_a_bot_secret_only_its_own() {
    // **The two directions of "the kind of bot decides which credential is accepted".** A deployment that
    // runs bots also holds a token that reaches briefs carrying provider keys, so that token must not be a
    // master key over every organisation's endpoint bots — and an endpoint bot's own secret, which its
    // operator typed and may have written down, must not reach a brief holding this organisation's keys.
    //
    // Swap the two arms of `authorised` in `routes/voice.rs` and both halves below fail.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let runtime_token = "0123456789abcdef0123";
    let mut office = office.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);

    let bot_secret = "the-organisations-bot-secret";
    let endpoint = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Somebody else runs this one",
                "endpoint": "wss://bot.example.com/stream",
                "secret": bot_secret,
            }),
        )
        .await;
    assert_eq!(endpoint.status, StatusCode::OK, "{}", endpoint.body);
    assert_eq!(endpoint.body["kind"], "endpoint");
    let endpoint_bot = endpoint.body["id"].as_str().expect("id").to_owned();
    let hosted_bot = a_hosted_bot(&mut office, "This PBX runs this one", "a-key", 9109).await;

    let _endpoint_session = open_a_session(&office, "0000000000000003", &office_id, &endpoint_bot);
    let _hosted_session = open_a_session(&office, "0000000000000004", &office_id, &hosted_bot);

    // THE POSITIVE CONTROLS FIRST, or the refusals below would pass with both routes broken.
    let its_own = office
        .as_a_bot("/voice/sessions/0000000000000003", Some(bot_secret), false)
        .await;
    assert_eq!(its_own.status, StatusCode::OK, "{}", its_own.body);
    // A bot somebody else runs is told the block and nothing else. It holds its own credentials and is
    // never handed this organisation's — which is the field that would leak them if it were there.
    assert!(
        its_own.body.get("runtime").is_none(),
        "an endpoint bot was handed this organisation's providers: {}",
        its_own.body
    );
    let the_runtimes = office
        .as_a_bot(
            "/voice/sessions/0000000000000004",
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(the_runtimes.status, StatusCode::OK, "{}", the_runtimes.body);
    assert_eq!(
        the_runtimes.body["runtime"]["language_model"]["api_key"],
        "a-key"
    );

    // The runtime's token is not a master key over a bot somebody else runs.
    let crossed = office
        .as_a_bot(
            "/voice/sessions/0000000000000003",
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(
        crossed.status,
        StatusCode::NOT_FOUND,
        "the runtime's token opened a session of a bot somebody else runs: {}",
        crossed.body
    );
    // And a bot secret does not reach a brief holding this organisation's provider keys.
    let reversed = office
        .as_a_bot("/voice/sessions/0000000000000004", Some(bot_secret), false)
        .await;
    assert_eq!(
        reversed.status,
        StatusCode::NOT_FOUND,
        "a bot secret opened a brief carrying this organisation's provider keys: {}",
        reversed.body
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hosted_bot_cannot_be_created_where_the_deployment_runs_none() {
    // The air-gap half, at the API. Without the voice overlay the deployment runs no bots, so a bot of that
    // kind would be one whose every call took the unavailable port: refused at the door, naming what to
    // set. A bot at an endpoint somebody else runs is unaffected either way, which is the control.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let _ = organisation_id(&mut operator, "office.test").await;

    let provider = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Own endpoint", "kind": "openai-compatible", "hosting": "local",
                "base_url": "http://127.0.0.1:9109", "api_key": "a-key",
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let model = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Own model", "capability": "language-model",
                "provider_id": provider.body["id"], "model": "a-small-model",
            }),
        )
        .await;
    assert_eq!(model.status, StatusCode::CREATED, "{}", model.body);

    let hosting = office.get("/api/v1/voice-runtime").await;
    assert_eq!(hosting.status, StatusCode::OK, "{}", hosting.body);
    assert_eq!(hosting.body["runs_bots"], false);

    let refused = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Hosted", "kind": "hosted",
                "language_model": model.body["id"], "local_speech_to_text": "small",
                "local_voice": "af_heart",
            }),
        )
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    let message = refused.body.to_string();
    assert!(message.contains("runs no voice bots"), "{message}");
    assert!(
        message.contains("SIPHON_PBX_VOICE_RUNTIME_URL"),
        "{message}"
    );

    // A bot somebody else runs is created on the same deployment, so the refusal is about the deployment's
    // own configuration and not about voice bots.
    let allowed = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Theirs", "endpoint": "wss://bot.example.com/stream" }),
        )
        .await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.body);

    // THE POSITIVE CONTROL for the refusal itself: the identical request on a deployment that runs bots is
    // accepted. Without this the assertion above would pass against a `create` that refused every hosted
    // bot for any reason at all.
    let mut running =
        office.running_voice_bots("ws://127.0.0.1:9101/voice", "0123456789abcdef0123");
    let running_hosting = running.get("/api/v1/voice-runtime").await;
    assert_eq!(running_hosting.body["runs_bots"], true);
    let accepted = running
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Hosted", "kind": "hosted",
                "language_model": model.body["id"], "local_speech_to_text": "small",
                "local_voice": "af_heart",
            }),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert_eq!(accepted.body["kind"], "hosted");
    test.finish().await.expect("cleanup");
}

/// As `administrator`: invite `email` as `role`, and come back with a browser on the same hostname
/// signed in as the person who opened the link and joined.
async fn invite_and_join(administrator: &mut App, email: &str, name: &str, role: &str) -> App {
    let invited = administrator
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": email, "role": role }),
        )
        .await;
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    assert_eq!(invited.cache_control.as_deref(), Some("no-store"));
    let link = invited.body["link"].as_str().expect("link").to_owned();
    assert!(
        link.starts_with(&format!("http://{}/join?invite=", administrator.host)),
        "{link}"
    );
    let token = invite_token(&link);
    let mut joining = administrator.at(&administrator.host.clone());
    let details = joining
        .json("POST", "/api/v1/join/invite", json!({ "invite": token }))
        .await;
    assert_eq!(details.status, StatusCode::OK, "{}", details.body);
    assert_eq!(details.body["email"], email);
    assert_eq!(details.body["role"], role);
    let joined = joining
        .json(
            "POST",
            "/api/v1/join",
            json!({ "invite": token, "name": name, "password": PASSWORD }),
        )
        .await;
    assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
    assert_eq!(joined.body["user"]["email"], email);
    assert_eq!(joined.body["user"]["role"], role);
    assert!(joining.cookie.is_some(), "joining signs the new user in");
    // Once: the same link neither reads nor joins again.
    let again = administrator
        .at(&administrator.host.clone())
        .json(
            "POST",
            "/api/v1/join",
            json!({ "invite": token, "name": name, "password": PASSWORD }),
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
    joining
}

/// The id of the user with `email`, from the organisation's list.
async fn user_id(administrator: &mut App, email: &str) -> String {
    let people = administrator.get("/api/v1/users").await;
    assert_eq!(people.status, StatusCode::OK, "{}", people.body);
    people.body["users"]
        .as_array()
        .expect("users")
        .iter()
        .find(|user| user["email"] == email)
        .unwrap_or_else(|| panic!("no {email} in {}", people.body))["id"]
        .as_str()
        .expect("id")
        .to_owned()
}

/// Every route the API mounts on an organisation's hostname, as `(method, path)` read from the router's
/// own source, with each path parameter filled in with a value that names nothing. Reading the source
/// rather than a hand-kept list is what makes a route added later part of the sweep without anybody
/// remembering to add it.
fn organisation_routes() -> Vec<(&'static str, String)> {
    const SOURCE: &str = include_str!("../src/lib.rs");
    let api = SOURCE
        .split_once("let api = Router::new()")
        .expect("the API router")
        .1
        .split_once(".fallback(api_not_found)")
        .expect("the end of the API router")
        .0;
    let mut routes = Vec::new();
    for chunk in api.split(".route(").skip(1) {
        let path = chunk
            .split('"')
            .nth(1)
            .expect("a route's path is its first string");
        if path.starts_with("/operator") {
            continue;
        }
        let filled = path
            .replace("{number}", "299")
            .replace("{version}", "1")
            .replace("{id}", "00000000-0000-4000-8000-000000000000")
            .replace("{message}", "00000000-0000-4000-8000-000000000001")
            .replace("{code}", "*999")
            .replace("{position}", "1")
            .replace("{kind}", "mark");
        assert!(!filled.contains('{'), "an unfilled parameter in {path}");
        for method in ["get", "post", "put", "delete"] {
            let call = format!("{method}(");
            let mounted = chunk.match_indices(&call).any(|(at, _)| {
                at == 0
                    || !chunk[..at]
                        .chars()
                        .next_back()
                        .is_some_and(|before| before.is_ascii_alphanumeric() || before == '_')
            });
            if mounted {
                routes.push((
                    match method {
                        "get" => "GET",
                        "post" => "POST",
                        "put" => "PUT",
                        _ => "DELETE",
                    },
                    filled.clone(),
                ));
            }
        }
    }
    routes
}

/// Whether a route answers without any session, or is about the signed-in account's own way in, which a
/// member has as much as an administrator does.
fn about_signing_in(path: &str) -> bool {
    // The brand's mark is shown on the sign-in page, so it answers without a session like the status.
    ["/status", "/brand", "/setup", "/session", "/view", "/join"]
        .iter()
        .any(|prefix| path == *prefix || path.starts_with(&format!("{prefix}/")))
}

/// The routes an organisation's members are let into, and no others.
fn member_route(method: &str, path: &str) -> bool {
    let messages = "/api/v1/mailboxes/00000000-0000-4000-8000-000000000000/messages";
    let message = format!("{messages}/00000000-0000-4000-8000-000000000001");
    match method {
        "GET" => {
            path == "/api/v1/mailboxes"
                || path == messages
                || path == format!("{message}/audio")
                || path == "/api/v1/calls"
                || path == "/api/v1/calls/00000000-0000-4000-8000-000000000000/transcript"
                // A call's recording, on the same terms as its transcript: which calls a member may
                // hear is the store's decision, and this only says the route does not turn them away
                // for being a member.
                || path == "/api/v1/calls/00000000-0000-4000-8000-000000000000/recording"
                || path == "/api/v1/calls/00000000-0000-4000-8000-000000000000/recording/1"
                // The recordings across calls, on the same terms: the list, one by id and its audio.
                || path == "/api/v1/recordings"
                || path == "/api/v1/recordings/00000000-0000-4000-8000-000000000000"
                || path == "/api/v1/recordings/00000000-0000-4000-8000-000000000000/audio"
        }
        "DELETE" => {
            path == message
                || path == "/api/v1/calls/00000000-0000-4000-8000-000000000000/recording"
        }
        _ => false,
    }
}

/// The routes a program holding an API token uses, which take no session at all.
fn token_route(method: &str, path: &str) -> bool {
    matches!(
        (method, path),
        ("POST", "/api/v1/calls") | ("GET", "/api/v1/calls/00000000-0000-4000-8000-000000000000")
    )
}

/// Send `method` to `path` with no body, as a probe: what matters is who is let past the extractor.
async fn probe(app: &mut App, method: &str, path: &str) -> Reply {
    let request = app.builder(method, path).body(Body::empty()).unwrap();
    app.send(request).await
}

#[tokio::test]
async fn a_member_is_refused_every_route_that_is_not_opted_in_while_an_administrator_is_not() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;

    let routes = organisation_routes();
    // Read from the source, so a parse that found nothing would pass vacuously: there are well over a
    // hundred, and the ones this test is about are among them.
    assert!(routes.len() > 100, "{} routes: {routes:?}", routes.len());
    for known in [
        ("GET", "/extensions"),
        ("PUT", "/users/00000000-0000-4000-8000-000000000000/role"),
        ("GET", "/mailboxes"),
        // Saying who shares a mailbox is an administrator's, while reading one is a member's too.
        (
            "PUT",
            "/mailboxes/00000000-0000-4000-8000-000000000000/members",
        ),
    ] {
        assert!(
            routes
                .iter()
                .any(|(method, path)| *method == known.0 && path == known.1),
            "{known:?} is swept"
        );
    }

    let mut refused = 0;
    let mut token_only = 0;
    for (method, path) in &routes {
        let path = format!("/api/v1{path}");
        if about_signing_in(path.trim_start_matches("/api/v1")) || member_route(method, &path) {
            continue;
        }
        // A program's routes, which take an API token and no session at all: an administrator's is refused
        // exactly as a member's is, so neither is a way in.
        if token_route(method, &path) {
            for app in [&mut member, &mut office] {
                let reply = probe(app, method, &path).await;
                assert_eq!(
                    (reply.status, error_code(&reply)),
                    (StatusCode::UNAUTHORIZED, "unauthorized"),
                    "a session reaching {method} {path}: {}",
                    reply.body
                );
            }
            token_only += 1;
            continue;
        }
        let as_member = probe(&mut member, method, &path).await;
        assert_eq!(
            (as_member.status, error_code(&as_member)),
            (StatusCode::FORBIDDEN, "admin_only"),
            "a member reaching {method} {path}: {}",
            as_member.body
        );
        // The same request as an administrator is let past the same extractor: whatever it answers, it is
        // not a refusal of who is asking.
        let as_administrator = probe(&mut office, method, &path).await;
        assert!(
            as_administrator.status != StatusCode::FORBIDDEN
                && as_administrator.status != StatusCode::UNAUTHORIZED,
            "an administrator reaching {method} {path}: {} {}",
            as_administrator.status,
            as_administrator.body
        );
        refused += 1;
    }
    assert!(refused > 90, "only {refused} routes were swept");
    assert_eq!(token_only, 2, "both of a program's routes were swept");

    // The routes a member is let into, and their own account's, never answer admin_only.
    for (method, path) in &routes {
        let path = format!("/api/v1{path}");
        if !(about_signing_in(path.trim_start_matches("/api/v1")) || member_route(method, &path))
            || (*method == "DELETE" && path == "/api/v1/session")
        {
            continue;
        }
        let as_member = probe(&mut member, method, &path).await;
        assert_ne!(
            error_code(&as_member),
            "admin_only",
            "a member reaching {method} {path}"
        );
    }
    // Still signed in after all of that: none of it was a sign-out.
    let me = member.get("/api/v1/session").await;
    assert_eq!(me.status, StatusCode::OK, "{}", me.body);
    assert_eq!(me.body["user"]["role"], "member");
    assert_eq!(me.body["user"]["extensions"], json!([]));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_member_reads_the_voicemail_of_the_extensions_they_hold_and_nobody_elses() {
    use siphon_pbx_core::voicemail;
    use siphon_pbx_flow::ids::MailboxId;
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let mut first = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let mut second = invite_and_join(&mut office, "kim@example.com", "Kim Lee", "member").await;
    let sam = user_id(&mut office, "sam@example.com").await;
    let kim = user_id(&mut office, "kim@example.com").await;
    for (number, holder) in [("201", &sam), ("202", &kim)] {
        let held = office
            .json(
                "PUT",
                &format!("/api/v1/extensions/{number}/holder"),
                json!({ "holder": holder }),
            )
            .await;
        assert_eq!(held.status, StatusCode::OK, "{}", held.body);
        assert_eq!(held.body["holder"], json!(holder));
    }
    let tenant = tenant_of(&test, "office.test").await;
    let extensions = office.get("/api/v1/extensions").await.body;
    let mailbox_of = |number: &str| {
        extensions
            .as_array()
            .expect("extensions")
            .iter()
            .find(|extension| extension["number"] == number)
            .expect("the extension")["mailbox"]
            .as_str()
            .expect("its own mailbox")
            .to_owned()
    };
    let (sams, kims) = (mailbox_of("201"), mailbox_of("202"));
    for (mailbox, key) in [(&sams, "for-sam"), (&kims, "for-kim")] {
        voicemail::save(
            &test.database,
            None,
            &voicemail::Recording {
                tenant: &tenant,
                mailbox: &MailboxId::from(mailbox.as_str()),
                key,
                sip_call_id: "test@example.invalid",
                caller_number: Some("+15550142"),
                caller_name: None,
            },
            &wav(),
        )
        .await
        .unwrap();
    }
    // Who holds what reaches the app with the session.
    assert_eq!(
        first.get("/api/v1/session").await.body["user"]["extensions"],
        json!(["201"])
    );

    let messages = |mailbox: &str| format!("/api/v1/mailboxes/{mailbox}/messages");
    let message_of = |reply: &Reply| reply.body[0]["id"].as_str().expect("a message").to_owned();

    // Each member lists only their own mailbox; the administrator lists every one.
    let listed = first.get("/api/v1/mailboxes").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(
        listed.body.as_array().expect("mailboxes").len(),
        1,
        "{}",
        listed.body
    );
    assert_eq!(listed.body[0]["id"], sams.as_str());
    assert!(
        office
            .get("/api/v1/mailboxes")
            .await
            .body
            .as_array()
            .expect("mailboxes")
            .len()
            >= 3
    );

    // Sam reads Sam's messages and audio.
    let sams_messages = first.get(&messages(&sams)).await;
    assert_eq!(
        sams_messages.status,
        StatusCode::OK,
        "{}",
        sams_messages.body
    );
    let sams_message = message_of(&sams_messages);
    let sams_audio = format!("{}/{sams_message}/audio", messages(&sams));
    assert_eq!(first.get(&sams_audio).await.status, StatusCode::OK);
    // Kim's, on the very same routes, are not found for Sam: not refused, so nothing says they exist.
    let kims_messages = second.get(&messages(&kims)).await;
    assert_eq!(
        kims_messages.status,
        StatusCode::OK,
        "{}",
        kims_messages.body
    );
    let kims_message = message_of(&kims_messages);
    let kims_audio = format!("{}/{kims_message}/audio", messages(&kims));
    assert_eq!(second.get(&kims_audio).await.status, StatusCode::OK);
    for path in [messages(&kims), kims_audio.clone()] {
        let reply = first.get(&path).await;
        assert_eq!(
            reply.status,
            StatusCode::NOT_FOUND,
            "{path}: {}",
            reply.body
        );
    }
    let kims_delete = format!("{}/{kims_message}", messages(&kims));
    assert_eq!(
        first.delete(&kims_delete).await.status,
        StatusCode::NOT_FOUND
    );
    // And Sam's for Kim.
    assert_eq!(
        second.get(&messages(&sams)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(second.get(&sams_audio).await.status, StatusCode::NOT_FOUND);

    // The administrator reads both.
    assert_eq!(office.get(&messages(&sams)).await.status, StatusCode::OK);
    assert_eq!(office.get(&kims_audio).await.status, StatusCode::OK);
    // Kim's message survived Sam's attempt to delete it, and Kim deletes it.
    assert_eq!(
        second.delete(&kims_delete).await.status,
        StatusCode::NO_CONTENT
    );
    // A member manages messages, not mailboxes: creating one is an administrator's.
    let created = first
        .json("POST", "/api/v1/mailboxes", json!({ "name": "Mine" }))
        .await;
    assert_eq!(
        (created.status, error_code(&created)),
        (StatusCode::FORBIDDEN, "admin_only")
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_acting_as_the_organisation_is_not_taken_for_a_member() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let id = organisation_id(&mut operator, "office.test").await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;

    // The operator reads what an administrator reads, the people included, where a member is refused.
    for path in ["/api/v1/users", "/api/v1/extensions", "/api/v1/mailboxes"] {
        let reply = inside.get(path).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}: {}", reply.body);
    }
    assert_eq!(error_code(&member.get("/api/v1/users").await), "admin_only");
    let people = inside.get("/api/v1/users").await;
    assert_eq!(
        people.body["users"].as_array().expect("users").len(),
        2,
        "{}",
        people.body
    );
    // An ordinary change goes through, as it does for an administrator: here, who holds an extension.
    let sam = user_id(&mut office, "sam@example.com").await;
    let held = inside
        .json(
            "PUT",
            "/api/v1/extensions/201/holder",
            json!({ "holder": sam }),
        )
        .await;
    assert_eq!(held.status, StatusCode::OK, "{}", held.body);
    // The carve-outs still hold on the routes a member was let into: the audio and deleting a message
    // stay the organisation's, whatever MembersToo lets in.
    let mailbox = office.get("/api/v1/extensions").await.body[0]["mailbox"]
        .as_str()
        .expect("201's mailbox")
        .to_owned();
    let message_path =
        format!("/api/v1/mailboxes/{mailbox}/messages/00000000-0000-4000-8000-000000000001");
    assert_eq!(
        error_code(&inside.get(&format!("{message_path}/audio")).await),
        "call_content_in_a_view"
    );
    assert_eq!(
        error_code(&inside.delete(&message_path).await),
        "destructive_in_a_view"
    );
    // A link that adds somebody is a way in that outlives the session, and removing somebody destroys.
    // With a mail server set up the link would also leave by email, so nothing may reach it either.
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    let default = operator
        .json(
            "PUT",
            "/api/v1/operator/mail",
            sink_mail(&sink, "pbx@example.com", None),
        )
        .await;
    assert_eq!(default.status, StatusCode::OK, "{}", default.body);
    let invited = inside
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "kim@example.com", "role": "admin" }),
        )
        .await;
    assert_eq!(invited.status, StatusCode::FORBIDDEN, "{}", invited.body);
    assert_eq!(error_code(&invited), "secret_in_a_view", "{}", invited.body);
    assert!(sink.sessions().is_empty(), "a refused invite was emailed");
    assert_eq!(
        error_code(&inside.delete(&format!("/api/v1/users/{sam}")).await),
        "destructive_in_a_view"
    );
    // The same two go through for the organisation's own administrator.
    let invited = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "kim@example.com", "role": "admin" }),
        )
        .await;
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
    assert_eq!(invite_mails(&sink, "kim@example.com").len(), 1);
    assert_eq!(
        office.delete(&format!("/api/v1/users/{sam}")).await.status,
        StatusCode::NO_CONTENT
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_administrator_manages_the_organisations_people_and_keeps_one_administrator() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let me = office.get("/api/v1/session").await;
    assert_eq!(me.body["user"]["role"], "admin");
    let alex = me.body["user"]["user_id"].as_str().expect("id").to_owned();

    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let sam = user_id(&mut office, "sam@example.com").await;
    // An invite is only good on its own organisation's hostnames.
    let invited = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "kim@example.com", "role": "member" }),
        )
        .await;
    let token = invite_token(invited.body["link"].as_str().expect("link"));
    let elsewhere = other
        .at("other.test")
        .json("POST", "/api/v1/join/invite", json!({ "invite": token }))
        .await;
    assert_eq!(
        elsewhere.status,
        StatusCode::NOT_FOUND,
        "{}",
        elsewhere.body
    );
    let here = office
        .at("office.test")
        .json("POST", "/api/v1/join/invite", json!({ "invite": token }))
        .await;
    assert_eq!(here.status, StatusCode::OK, "{}", here.body);
    // Open until used or withdrawn, listed with who made it, and withdrawn it opens nothing.
    let people = office.get("/api/v1/users").await;
    let open = &people.body["invites"][0];
    assert_eq!(open["email"], "kim@example.com");
    assert_eq!(open["invited_by"], "Alex Morgan");
    assert!(open.get("token").is_none() && !people.body.to_string().contains(&token));
    let invite = open["id"].as_str().expect("id").to_owned();
    assert_eq!(
        office
            .delete(&format!("/api/v1/users/invites/{invite}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .at("office.test")
            .json("POST", "/api/v1/join/invite", json!({ "invite": token }))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // An address that already has an account here is refused an invite.
    let taken = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "SAM@example.com", "role": "admin" }),
        )
        .await;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);

    // A member changes their own password, the one thing about the account that is theirs to change.
    let changed = member
        .json(
            "PUT",
            "/api/v1/session/password",
            json!({ "current_password": PASSWORD, "new_password": OTHER_PASSWORD }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::NO_CONTENT, "{}", changed.body);

    // Alone, Alex cannot step down; with Sam made an administrator, Alex can.
    let alone = office
        .json(
            "PUT",
            &format!("/api/v1/users/{alex}/role"),
            json!({ "role": "member" }),
        )
        .await;
    assert_eq!(alone.status, StatusCode::CONFLICT, "{}", alone.body);
    let promoted = office
        .json(
            "PUT",
            &format!("/api/v1/users/{sam}/role"),
            json!({ "role": "admin" }),
        )
        .await;
    assert_eq!(promoted.status, StatusCode::OK, "{}", promoted.body);
    assert_eq!(promoted.body["role"], "admin");
    // The role is read with every request: Sam, still in the same session, reaches the people now.
    assert_eq!(member.get("/api/v1/users").await.status, StatusCode::OK);
    let stepped_down = office
        .json(
            "PUT",
            &format!("/api/v1/users/{alex}/role"),
            json!({ "role": "member" }),
        )
        .await;
    assert_eq!(stepped_down.status, StatusCode::OK, "{}", stepped_down.body);
    assert_eq!(error_code(&office.get("/api/v1/users").await), "admin_only");
    // Nobody removes themselves; Sam removes Alex, and Alex's session ends with the account.
    assert_eq!(
        member.delete(&format!("/api/v1/users/{sam}")).await.status,
        StatusCode::CONFLICT
    );
    let held = member
        .json(
            "PUT",
            "/api/v1/extensions/203/holder",
            json!({ "holder": alex }),
        )
        .await;
    assert_eq!(held.status, StatusCode::OK, "{}", held.body);
    assert_eq!(
        member.delete(&format!("/api/v1/users/{alex}")).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.get("/api/v1/session").await.status,
        StatusCode::UNAUTHORIZED
    );
    let released = member.get("/api/v1/extensions").await.body;
    let extension = released
        .as_array()
        .expect("extensions")
        .iter()
        .find(|extension| extension["number"] == "203")
        .expect("203 stays");
    assert_eq!(extension["holder"], Value::Null);

    // Nobody outside the organisation reaches any of it.
    assert_eq!(
        other.get("/api/v1/users").await.body["users"]
            .as_array()
            .expect("their own users")
            .len(),
        1
    );
    let log = member.get("/api/v1/audit").await.body.to_string();
    for action in [
        "user.invited",
        "user.joined",
        "user.role_changed",
        "user.removed",
        "extension.holder_set",
    ] {
        assert!(log.contains(action), "{action} in the audit log");
    }
    test.finish().await.expect("cleanup");
}

/// The member's session as the web app reads it, pinned to `web/src/api/member-session.fixture.json`: the
/// app's tests read that same file, so the shape the app is written against is the one this server emits.
/// Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn a_members_session_is_the_shape_the_web_app_reads() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let sam = user_id(&mut office, "sam@example.com").await;
    let held = office
        .json(
            "PUT",
            "/api/v1/extensions/201/holder",
            json!({ "holder": sam }),
        )
        .await;
    assert_eq!(held.status, StatusCode::OK, "{}", held.body);
    let mut session = member.get("/api/v1/session").await.body;
    // The only value that differs from run to run.
    assert_eq!(session["user"]["user_id"], json!(sam));
    session["user"]["user_id"] = json!("00000000-0000-4000-8000-00000000000a");
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&session).expect("json")
    );
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/member-session.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/member-session.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

// ── mail ─────────────────────────────────────────────────────────────────────────────────────────────

/// A mail server setting for the sink on this machine's loopback, signing in as `user` when given.
fn sink_mail(sink: &SmtpSink, from: &str, user: Option<(&str, &str)>) -> Value {
    let mut body = json!({
        "host": "127.0.0.1",
        "port": sink.port(),
        "security": "plain",
        "from_address": from,
        "from_name": "Example Office",
    });
    if let Some((username, password)) = user {
        body["username"] = json!(username);
        body["password"] = json!(password);
    }
    body
}

#[tokio::test]
async fn an_organisations_mail_leaves_through_its_own_server_or_the_instance_default_and_never_anothers()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let instance_sink = SmtpSink::start(SinkBehaviour::default()).await;
    let office_sink = SmtpSink::start(SinkBehaviour::default()).await;
    let office_password = "the-offices-own-mail-password";
    let operator_password = "the-operators-mail-password";

    // Nothing is set up: said as it is, and nothing is sent.
    let nothing = office.get("/api/v1/mail").await;
    assert_eq!(nothing.status, StatusCode::OK, "{}", nothing.body);
    assert_eq!(nothing.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        nothing.body,
        json!({ "own": null, "instance_default": null, "leaves_through": null })
    );
    let unsent = office
        .json(
            "POST",
            "/api/v1/mail/test",
            json!({ "to": "someone@example.com" }),
        )
        .await;
    assert_eq!(unsent.status, StatusCode::CONFLICT, "{}", unsent.body);
    assert_eq!(error_code(&unsent), "mail_not_configured");
    assert!(
        unsent.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no mail server is set up")
    );

    // The operator sets the instance default, and every organisation's mail leaves through it.
    let default = operator
        .json(
            "PUT",
            "/api/v1/operator/mail",
            sink_mail(
                &instance_sink,
                "pbx@example.com",
                Some(("operator-user", operator_password)),
            ),
        )
        .await;
    assert_eq!(default.status, StatusCode::OK, "{}", default.body);
    assert_eq!(default.body["has_password"], true);
    assert_eq!(default.body["username"], "operator-user");
    assert!(!default.body.to_string().contains(operator_password));
    let read = operator.get("/api/v1/operator/mail").await;
    assert_eq!(read.body["host"], "127.0.0.1");
    assert!(!read.body.to_string().contains(operator_password));
    let seen = office.get("/api/v1/mail").await;
    assert_eq!(seen.body["leaves_through"], "instance");
    assert_eq!(seen.body["instance_default"]["host"], "127.0.0.1");
    assert_eq!(
        seen.body["instance_default"]["from_address"],
        "pbx@example.com"
    );
    // Who the operator signs in as, and whether it has a password, is not an organisation's business.
    assert!(seen.body["instance_default"].get("username").is_none());
    assert!(!seen.body.to_string().contains("operator-user"));
    let sent = office
        .json(
            "POST",
            "/api/v1/mail/test",
            json!({ "to": "admin@example.com" }),
        )
        .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.body);
    assert_eq!(sent.body["leaves_through"], "instance");
    assert_eq!(sent.body["from_address"], "pbx@example.com");
    let delivered = instance_sink.deliveries();
    assert_eq!(delivered.len(), 1);
    assert_eq!(
        delivered[0].recipients,
        vec!["admin@example.com".to_owned()]
    );
    assert_eq!(
        delivered[0].authenticated,
        Some(("operator-user".to_owned(), operator_password.to_owned()))
    );

    // The office sets its own server, which overrides the default for the office alone.
    let own = office
        .json(
            "PUT",
            "/api/v1/mail",
            sink_mail(
                &office_sink,
                "office@office.example.com",
                Some(("office-user", office_password)),
            ),
        )
        .await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.cache_control.as_deref(), Some("no-store"));
    assert_eq!(own.body["has_password"], true);
    assert!(own.body.get("password").is_none());
    assert!(!own.body.to_string().contains(office_password));
    let seen = office.get("/api/v1/mail").await;
    assert_eq!(seen.body["leaves_through"], "organisation");
    assert_eq!(
        seen.body["own"]["from_address"],
        "office@office.example.com"
    );
    assert!(!seen.body.to_string().contains(office_password));
    let sent = office
        .json(
            "POST",
            "/api/v1/mail/test",
            json!({ "to": "admin@example.com" }),
        )
        .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.body);
    assert_eq!(sent.body["leaves_through"], "organisation");
    assert_eq!(
        office_sink.deliveries()[0].authenticated,
        Some(("office-user".to_owned(), office_password.to_owned()))
    );
    assert_eq!(instance_sink.deliveries().len(), 1, "the default was used");

    // The other organisation reads nothing of the office's, and its mail still leaves through the
    // default, on the very path where the office reads its own.
    let theirs = other.get("/api/v1/mail").await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    assert_eq!(theirs.body["own"], Value::Null);
    assert_eq!(theirs.body["leaves_through"], "instance");
    assert!(!theirs.body.to_string().contains("office"));
    let sent = other
        .json(
            "POST",
            "/api/v1/mail/test",
            json!({ "to": "other@example.com" }),
        )
        .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.body);
    assert_eq!(sent.body["leaves_through"], "instance");
    assert_eq!(
        office_sink.deliveries().len(),
        1,
        "the office's server was used"
    );
    assert_eq!(instance_sink.deliveries().len(), 2);

    // The instance default is the operator's alone: not reachable on an organisation's hostname, beside
    // the operator reading it at the operator address above.
    assert_eq!(
        office.get("/api/v1/operator/mail").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office
            .json(
                "PUT",
                "/api/v1/operator/mail",
                sink_mail(&office_sink, "office@office.example.com", None)
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator.get("/api/v1/mail").await.status,
        StatusCode::NOT_FOUND
    );

    // The office removes its own and falls back to the default.
    assert_eq!(
        office.delete("/api/v1/mail").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.get("/api/v1/mail").await.body["leaves_through"],
        "instance"
    );
    assert_eq!(
        operator.delete("/api/v1/operator/mail").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        operator.get("/api/v1/operator/mail").await.body,
        Value::Null
    );

    // The audit log names each change by where mail goes, and carries neither password.
    let audit = operator.get("/api/v1/operator/audit").await;
    let text = audit.body.to_string();
    assert!(text.contains("mail_server.set"), "{text}");
    assert!(!text.contains(office_password) && !text.contains(operator_password));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_mail_server_that_refuses_is_reported_in_its_own_words_and_clear_text_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let refusing = SmtpSink::start(SinkBehaviour {
        refuse_authentication: true,
        ..SinkBehaviour::default()
    })
    .await;

    // Plain SMTP to anything but loopback is refused, beside the same settings to loopback accepted.
    let mut exposed = sink_mail(&refusing, "pbx@example.com", Some(("pbx", "wrong")));
    exposed["host"] = json!("192.0.2.10");
    let refused = operator.json("PUT", "/api/v1/operator/mail", exposed).await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert!(
        refused.body.to_string().contains("clear text"),
        "{}",
        refused.body
    );
    let accepted = operator
        .json(
            "PUT",
            "/api/v1/operator/mail",
            sink_mail(&refusing, "pbx@example.com", Some(("pbx", "wrong"))),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);

    // A test through a server that refuses says what the server said.
    for app in [&mut operator, &mut office] {
        let path = if app.host == "pbx.test" {
            "/api/v1/operator/mail/test"
        } else {
            "/api/v1/mail/test"
        };
        let failed = app
            .json("POST", path, json!({ "to": "someone@example.com" }))
            .await;
        assert_eq!(failed.status, StatusCode::BAD_GATEWAY, "{}", failed.body);
        assert_eq!(error_code(&failed), "mail_delivery_failed");
        let message = failed.body["error"]["message"].as_str().unwrap();
        assert!(message.contains("535"), "{message}");
        assert!(
            message.contains("Authentication credentials invalid"),
            "{message}"
        );
        assert!(!message.contains("wrong"), "{message}");
    }
    // A recipient that is not an address is the request's fault.
    let invalid = office
        .json("POST", "/api/v1/mail/test", json!({ "to": "nobody" }))
        .await;
    assert_eq!(
        invalid.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        invalid.body
    );
    assert!(refusing.deliveries().is_empty());
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_acting_as_an_organisation_reads_its_mail_server_and_changes_nothing_of_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    let theirs = SmtpSink::start(SinkBehaviour::default()).await;
    let password = "the-offices-own-mail-password";
    let set = office
        .json(
            "PUT",
            "/api/v1/mail",
            sink_mail(
                &sink,
                "office@office.example.com",
                Some(("office-user", password)),
            ),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);

    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    // Reading is allowed, and the password is not in it.
    let read = inside.get("/api/v1/mail").await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["own"]["has_password"], true);
    assert!(!read.body.to_string().contains(password));

    // Moving the server is refused, with the password or without it: kept, it would go to the new host.
    for body in [
        sink_mail(&theirs, "office@office.example.com", None),
        sink_mail(
            &theirs,
            "office@office.example.com",
            Some(("office-user", "")),
        ),
    ] {
        let moved = inside.json("PUT", "/api/v1/mail", body).await;
        assert_eq!(moved.status, StatusCode::FORBIDDEN, "{}", moved.body);
        assert_eq!(error_code(&moved), "secret_in_a_view");
    }
    let tested = inside
        .json(
            "POST",
            "/api/v1/mail/test",
            json!({ "to": "operator@example.com" }),
        )
        .await;
    assert_eq!(tested.status, StatusCode::FORBIDDEN, "{}", tested.body);
    assert_eq!(error_code(&tested), "secret_in_a_view");
    let removed = inside.delete("/api/v1/mail").await;
    assert_eq!(removed.status, StatusCode::FORBIDDEN, "{}", removed.body);
    assert_eq!(error_code(&removed), "destructive_in_a_view");
    assert!(sink.deliveries().is_empty() && theirs.sessions().is_empty());
    assert_eq!(
        office.get("/api/v1/mail").await.body["own"]["port"],
        sink.port()
    );

    // The organisation's own administrator does each of them on the same paths.
    let moved = office
        .json(
            "PUT",
            "/api/v1/mail",
            sink_mail(
                &theirs,
                "office@office.example.com",
                Some(("office-user", "")),
            ),
        )
        .await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    let tested = office
        .json(
            "POST",
            "/api/v1/mail/test",
            json!({ "to": "admin@example.com" }),
        )
        .await;
    assert_eq!(tested.status, StatusCode::OK, "{}", tested.body);
    assert_eq!(theirs.deliveries().len(), 1);
    assert_eq!(
        office.delete("/api/v1/mail").await.status,
        StatusCode::NO_CONTENT
    );
    test.finish().await.expect("cleanup");
}

// ── invites by email ─────────────────────────────────────────────────────────────────────────────────

/// Every mail the sink took for `address`, oldest first: its subject and its text.
fn invite_mails(sink: &SmtpSink, address: &str) -> Vec<(String, String)> {
    sink.deliveries()
        .into_iter()
        .filter(|delivery| delivery.recipients == vec![address.to_owned()])
        .map(|delivery| {
            let parts = smtp_sink::parts(&delivery.data).expect("a decodable message");
            assert_eq!(parts.len(), 1, "an invite is text and nothing else");
            assert!(
                parts[0]
                    .header("Content-Type")
                    .expect("a content type")
                    .starts_with("text/plain")
            );
            (
                smtp_sink::header(&delivery.data, "Subject").expect("a subject"),
                String::from_utf8(parts[0].body.clone()).expect("text"),
            )
        })
        .collect()
}

/// The link a mailed invite carries: the one line of it that is a URL.
fn mailed_link(text: &str) -> String {
    let links: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("http://") || line.starts_with("https://"))
        .collect();
    assert_eq!(links.len(), 1, "one link, on a line of its own: {text}");
    links[0].to_owned()
}

/// As a signed-in operator: make `sink` the instance's default mail server.
async fn instance_mail_through(operator: &mut App, sink_port: u16) {
    let set = operator
        .json(
            "PUT",
            "/api/v1/operator/mail",
            json!({
                "host": "127.0.0.1",
                "port": sink_port,
                "security": "plain",
                "from_address": "pbx@example.com",
                "from_name": "Example PBX",
            }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
}

/// An invite that was made and answered: 201, never cached, with its link. The link.
fn invite_link(invited: &Reply) -> String {
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    assert_eq!(invited.cache_control.as_deref(), Some("no-store"));
    invited.body["link"].as_str().expect("link").to_owned()
}

#[tokio::test]
async fn every_kind_of_invite_is_emailed_and_the_emailed_link_is_the_one_that_makes_the_account() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut operator = App::new(&test);
    let created = operator
        .json("POST", "/api/v1/operator/setup", operator_setup(CODE))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&mut operator, sink.port()).await;

    // An organisation's first administrator, invited by the operator.
    let (id, shown) = create_organisation(
        &mut operator,
        "Example Office",
        "office.test",
        "admin@example.com",
    )
    .await;
    let mails = invite_mails(&sink, "admin@example.com");
    assert_eq!(mails.len(), 1, "exactly one mail for one invite");
    let (subject, text) = &mails[0];
    assert_eq!(subject, "Robin Hale invited you to set up Example Office");
    assert!(text.contains("as its first administrator"), "{text}");
    assert!(text.contains("The link works once, until "), "{text}");
    assert!(text.contains("(Europe/Amsterdam)"), "{text}");
    let first_link = mailed_link(text);
    assert_eq!(first_link, shown, "the mailed link is the one shown");
    assert!(first_link.starts_with("http://office.test/setup?invite="));

    // Inviting again is how it is sent again: a new link is made and mailed, and the earlier one is void.
    let again = operator
        .json(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/invite"),
            json!({ "email": "admin@example.com" }),
        )
        .await;
    let shown = invite_link(&again);
    assert_eq!(again.body["emailed"], "sent", "{}", again.body);
    assert!(again.body.get("email_error").is_none(), "{}", again.body);
    let mails = invite_mails(&sink, "admin@example.com");
    assert_eq!(mails.len(), 2);
    let link = mailed_link(&mails[1].1);
    assert_eq!(link, shown);
    assert_ne!(link, first_link);
    let mut office = operator.at("office.test");
    let void = office
        .json(
            "POST",
            "/api/v1/setup/invite",
            json!({ "invite": invite_token(&first_link) }),
        )
        .await;
    assert_eq!(void.status, StatusCode::NOT_FOUND, "{}", void.body);
    // The token out of the mail, and nothing the API answered, sets the organisation up.
    let accepted = office
        .json(
            "POST",
            "/api/v1/setup",
            organisation_setup(&invite_token(&link)),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.body);
    assert_eq!(accepted.body["user"]["email"], "admin@example.com");

    // Somebody an administrator invites to the organisation, as a member and as an administrator.
    for (email, role, words) in [
        ("kim@example.com", "member", "as a member:"),
        ("lee@example.com", "admin", "as an administrator:"),
    ] {
        let invited = office
            .json(
                "POST",
                "/api/v1/users/invites",
                json!({ "email": email, "role": role }),
            )
            .await;
        let shown = invite_link(&invited);
        assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
        assert!(invited.body.get("email_error").is_none());
        assert_eq!(
            invited.body["email"], email,
            "the address stays where it was"
        );
        let mails = invite_mails(&sink, email);
        assert_eq!(mails.len(), 1);
        let (subject, text) = &mails[0];
        assert_eq!(subject, "Alex Morgan invited you to Example Office");
        assert!(text.contains(words), "{text}");
        assert!(text.contains("The link works once, until "), "{text}");
        assert!(text.contains("(Europe/Amsterdam)"), "{text}");
        let link = mailed_link(text);
        assert_eq!(link, shown);
        let joined = office
            .at("office.test")
            .json(
                "POST",
                "/api/v1/join",
                json!({ "invite": invite_token(&link), "name": "Kim Lee", "password": PASSWORD }),
            )
            .await;
        assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
        assert_eq!(joined.body["user"]["email"], email);
        assert_eq!(joined.body["user"]["role"], role);
    }

    // Another operator.
    let invited = operator
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": "sam@example.com" }),
        )
        .await;
    let shown = invite_link(&invited);
    assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
    let mails = invite_mails(&sink, "sam@example.com");
    assert_eq!(mails.len(), 1);
    let (subject, text) = &mails[0];
    assert_eq!(
        subject,
        "Robin Hale invited you to be an operator of this PBX"
    );
    assert!(text.contains("an operator of this PBX:"), "{text}");
    assert!(text.contains("The link works once, until "), "{text}");
    assert!(text.contains("(UTC)"), "{text}");
    let link = mailed_link(text);
    assert_eq!(link, shown);
    assert!(link.starts_with("http://pbx.test/join?invite="));
    let mut sam = join_as_operator(&operator, &link, "Sam Carter").await;
    assert_eq!(
        sam.get("/api/v1/operator/session").await.body["operator"]["email"],
        "sam@example.com"
    );

    // Nothing else was sent, each to the one address it was for, from the configured sender.
    let delivered = sink.deliveries();
    assert_eq!(delivered.len(), 5);
    for delivery in &delivered {
        assert_eq!(delivery.recipients.len(), 1);
        assert_eq!(delivery.mail_from, "pbx@example.com");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_invite_to_an_organisation_leaves_through_its_own_server_or_the_default_and_never_anothers()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let instance_sink = SmtpSink::start(SinkBehaviour::default()).await;
    let office_sink = SmtpSink::start(SinkBehaviour::default()).await;
    instance_mail_through(&mut operator, instance_sink.port()).await;
    let invite = |email: &str| json!({ "email": email, "role": "member" });

    // With no server of its own, the office's invite leaves through the instance default.
    let invited = office
        .json("POST", "/api/v1/users/invites", invite("kim@example.com"))
        .await;
    assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
    assert_eq!(invite_mails(&instance_sink, "kim@example.com").len(), 1);
    assert!(office_sink.sessions().is_empty());

    // With one, it leaves through that, and the default is not used.
    let own = office
        .json(
            "PUT",
            "/api/v1/mail",
            sink_mail(&office_sink, "office@office.example.com", None),
        )
        .await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    let invited = office
        .json("POST", "/api/v1/users/invites", invite("lee@example.com"))
        .await;
    assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
    let through_own = office_sink.deliveries();
    assert_eq!(through_own.len(), 1);
    assert_eq!(through_own[0].recipients, vec!["lee@example.com"]);
    assert_eq!(through_own[0].mail_from, "office@office.example.com");
    assert_eq!(instance_sink.deliveries().len(), 1, "the default was used");

    // The other organisation's invite never leaves through the office's server.
    let invited = other
        .json("POST", "/api/v1/users/invites", invite("pat@example.com"))
        .await;
    assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
    assert_eq!(invite_mails(&instance_sink, "pat@example.com").len(), 1);
    assert_eq!(
        office_sink.deliveries().len(),
        1,
        "the office's server sent another organisation's invite"
    );

    // What an operator issues is the operator's mail: the instance default.
    let invited = operator
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": "sam@example.com" }),
        )
        .await;
    assert_eq!(invited.body["emailed"], "sent", "{}", invited.body);
    assert_eq!(invite_mails(&instance_sink, "sam@example.com").len(), 1);
    assert_eq!(office_sink.deliveries().len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_invite_is_made_and_its_link_answered_whether_or_not_it_could_be_emailed() {
    let test = TestDatabase::migrated().await.expect("test database");
    // Onboarding itself runs with no mail server, as a new installation does.
    let (mut operator, mut office) = onboard(&test).await;
    let created = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": "Third Office", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() }),
        )
        .await;
    let third = created.body["id"].as_str().expect("id").to_owned();
    let added = operator
        .json(
            "POST",
            &format!("/api/v1/operator/organisations/{third}/hostnames"),
            json!({ "hostname": "third.test" }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let first_administrator = format!("/api/v1/operator/organisations/{third}/invite");
    let mut links = Vec::new();

    // No mail server at all: said as it is, and the invite is there.
    let user = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "kim@example.com", "role": "member" }),
        )
        .await;
    let another_operator = operator
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": "sam@example.com" }),
        )
        .await;
    let administrator = operator
        .json(
            "POST",
            &first_administrator,
            json!({ "email": "third@example.com" }),
        )
        .await;
    for invited in [&user, &another_operator, &administrator] {
        links.push(invite_link(invited));
        assert_eq!(
            invited.body["emailed"], "not_configured",
            "{}",
            invited.body
        );
        assert!(
            invited.body.get("email_error").is_none(),
            "{}",
            invited.body
        );
    }
    let read = office
        .at("office.test")
        .json(
            "POST",
            "/api/v1/join/invite",
            json!({ "invite": invite_token(&links[0]) }),
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);

    // A server that refuses every recipient: the same three invites are made all the same, each saying
    // what the server said, and each link is one that works.
    let refusing = SmtpSink::start(SinkBehaviour {
        temporarily_refuse: usize::MAX,
        ..SinkBehaviour::default()
    })
    .await;
    instance_mail_through(&mut operator, refusing.port()).await;
    let user = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "kim@example.com", "role": "member" }),
        )
        .await;
    let another_operator = operator
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": "sam@example.com" }),
        )
        .await;
    let administrator = operator
        .json(
            "POST",
            &first_administrator,
            json!({ "email": "third@example.com" }),
        )
        .await;
    for invited in [&user, &another_operator, &administrator] {
        let link = invite_link(invited);
        assert_eq!(invited.body["emailed"], "failed", "{}", invited.body);
        let error = invited.body["email_error"]
            .as_str()
            .expect("what went wrong");
        assert!(error.contains("451"), "{error}");
        assert!(error.contains("Try again later"), "{error}");
        assert!(
            !error.contains(&invite_token(&link)),
            "the error carries the token"
        );
        links.push(link);
    }
    assert_eq!(
        refusing.sessions().len(),
        3,
        "the server was asked each time"
    );
    assert!(refusing.deliveries().is_empty());
    let joined = office
        .at("office.test")
        .json(
            "POST",
            "/api/v1/join",
            json!({ "invite": invite_token(&links[3]), "name": "Kim Lee", "password": PASSWORD }),
        )
        .await;
    assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
    join_as_operator(&operator, &links[4], "Sam Carter").await;
    let mut setup = organisation_setup(&invite_token(&links[5]));
    setup["setup"]["organisation"]["name"] = json!("Third Office");
    setup["setup"]["extensions"] = Value::Null;
    let accepted = operator
        .at("third.test")
        .json("POST", "/api/v1/setup", setup)
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.body);

    // A server that is not there at all.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        listener.local_addr().expect("its address").port()
    };
    instance_mail_through(&mut operator, closed).await;
    let unreachable = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "lee@example.com", "role": "admin" }),
        )
        .await;
    let link = invite_link(&unreachable);
    assert_eq!(
        unreachable.body["emailed"], "failed",
        "{}",
        unreachable.body
    );
    let error = unreachable.body["email_error"].as_str().expect("why");
    assert!(
        error.contains(&format!("127.0.0.1:{closed}")),
        "it names the server: {error}"
    );
    let read = office
        .at("office.test")
        .json(
            "POST",
            "/api/v1/join/invite",
            json!({ "invite": invite_token(&link) }),
        )
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["email"], "lee@example.com");
    links.push(link);

    // Each invite is in the audit log, by the address it was for, and no link or token is.
    let operators_log = operator.get("/api/v1/operator/audit").await;
    let offices_log = office.get("/api/v1/audit").await;
    assert_eq!(operators_log.status, StatusCode::OK);
    assert_eq!(offices_log.status, StatusCode::OK);
    let logged = format!("{}{}", operators_log.body, offices_log.body);
    for action in ["user.invited", "operator.invited", "invite.issued"] {
        assert!(logged.contains(action), "{action} is not in {logged}");
    }
    assert!(logged.contains("kim@example.com as member"), "{logged}");
    for link in &links {
        assert!(!logged.contains(link.as_str()));
        assert!(!logged.contains(&invite_token(link)));
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_mail_server_that_has_stopped_answering_does_not_hold_the_invite_past_its_deadline() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let stalled = SmtpSink::start(SinkBehaviour {
        silent: true,
        ..SinkBehaviour::default()
    })
    .await;
    instance_mail_through(&mut operator, stalled.port()).await;
    let deadline = std::time::Duration::from_secs(1);
    // Far under the 20 s a single step with the server may take and the 60 s of an ordinary send, so a
    // request that came back in this time was cut off by the invite's own deadline and nothing else.
    let bound = std::time::Duration::from_secs(8);
    let mut office = office.emailing_invites_within(deadline);
    let mut operator = operator.emailing_invites_within(deadline);

    let started = std::time::Instant::now();
    let invited = office
        .json(
            "POST",
            "/api/v1/users/invites",
            json!({ "email": "kim@example.com", "role": "member" }),
        )
        .await;
    let took = started.elapsed();
    let link = invite_link(&invited);
    assert_eq!(invited.body["emailed"], "failed", "{}", invited.body);
    let error = invited.body["email_error"].as_str().expect("why");
    assert!(error.contains("did not answer within"), "{error}");
    assert!(
        took >= deadline,
        "the server was not waited on at all: {took:?}"
    );
    assert!(took < bound, "the request waited {took:?}");
    assert_eq!(stalled.sessions().len(), 1, "the server was never reached");

    let started = std::time::Instant::now();
    let invited = operator
        .json(
            "POST",
            "/api/v1/operator/operators/invite",
            json!({ "email": "sam@example.com" }),
        )
        .await;
    assert!(started.elapsed() < bound);
    assert_eq!(invited.body["emailed"], "failed", "{}", invited.body);
    join_as_operator(&operator, &invite_link(&invited), "Sam Carter").await;

    let joined = office
        .at("office.test")
        .json(
            "POST",
            "/api/v1/join",
            json!({ "invite": invite_token(&link), "name": "Kim Lee", "password": PASSWORD }),
        )
        .await;
    assert_eq!(joined.status, StatusCode::CREATED, "{}", joined.body);
    test.finish().await.expect("cleanup");
}

/// Every endpoint the System view uses, with the method it is reached by and a body when it takes one.
///
/// Held as one list so that a refusal test cannot drift out of step with the routes: an endpoint added to
/// the router and not to this list is one nothing below covers, and
/// `every_system_endpoint_is_covered_by_the_refusal_tests` checks the count.
fn system_endpoints() -> Vec<(&'static str, &'static str, Option<Value>)> {
    vec![
        ("GET", "/api/v1/operator/system/sip", None),
        ("GET", "/api/v1/operator/system/sip/log", None),
        ("GET", "/api/v1/operator/system/media", None),
        ("GET", "/api/v1/operator/system/pbx", None),
        ("GET", "/api/v1/operator/system/pbx/log", None),
        ("GET", "/api/v1/operator/system/registrations", None),
        (
            "DELETE",
            "/api/v1/operator/system/registrations",
            Some(json!({ "aor": "sip:201@office.test" })),
        ),
        ("GET", "/api/v1/operator/system/bans", None),
        ("DELETE", "/api/v1/operator/system/bans/192.0.2.7", None),
        ("GET", "/api/v1/operator/system/calls", None),
        (
            "POST",
            "/api/v1/operator/system/calls/hangup",
            Some(json!({ "call_id": "b2b-1@example.invalid" })),
        ),
        (
            "GET",
            "/api/v1/operator/system/series/calls_started?hours=1",
            None,
        ),
    ]
}

/// Send one of [`system_endpoints`] through `app`.
async fn hit(app: &mut App, method: &str, path: &str, body: &Option<Value>) -> Reply {
    match body {
        Some(body) => app.json(method, path, body.clone()).await,
        None if method == "DELETE" => app.delete(path).await,
        None if method == "POST" => app.post(path).await,
        None => app.get(path).await,
    }
}

#[tokio::test]
async fn the_system_view_is_the_operators_and_an_organisations_user_finds_none_of_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    // WHY THESE TWO ASSERTIONS ARE IN ONE TEST. A route that belongs to the operator address answers 404
    // anywhere else, and that 404 is byte-identical to the one an unregistered path gives: same status,
    // same `not_found` code, same "no such endpoint" message. So "an organisation's user gets 404" on its
    // own passes exactly as well when the route was never mounted at all, which would hide the whole
    // feature being absent. The operator's success on the SAME path in the SAME test is the only thing
    // that tells the guard from a missing route, and removing the guard collapses the pair together
    // rather than flipping one half of it.
    for (method, path, body) in system_endpoints() {
        let allowed = hit(&mut operator, method, path, &body).await;
        assert_ne!(
            allowed.status,
            StatusCode::NOT_FOUND,
            "the operator did not reach {method} {path}: {}",
            allowed.body
        );
        assert_ne!(
            allowed.status,
            StatusCode::UNAUTHORIZED,
            "the operator's own session was refused on {method} {path}: {}",
            allowed.body
        );

        let refused = hit(&mut office, method, path, &body).await;
        assert_eq!(
            refused.status,
            StatusCode::NOT_FOUND,
            "an organisation's user reached {method} {path}: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "not_found");
    }

    // A host that is no site at all reaches none of it either, and for a third reason: the site
    // middleware refuses everything but the status there.
    let mut stranger = operator.at("stranger.invalid");
    for (method, path, body) in system_endpoints() {
        let refused = hit(&mut stranger, method, path, &body).await;
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_system_view_needs_a_session_even_at_the_operator_address() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // Signed out, at the operator address: the site check passes and the session check does not, so this
    // is 401 rather than 404. Those two statuses are what separate "wrong place" from "no session", and a
    // guard answering 404 here would make a signed-out operator think the feature was gone.
    let mut anonymous = App::serving(&test, OPERATOR_URL, "pbx.test");
    for (method, path, body) in system_endpoints() {
        let refused = hit(&mut anonymous, method, path, &body).await;
        assert_eq!(
            refused.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path}: {}",
            refused.body
        );
    }
    // The positive control, on the same paths: with the operator's session they are not 401, so the
    // refusals above are the missing session and not the routes being unreachable.
    for (method, path, body) in system_endpoints() {
        let allowed = hit(&mut operator, method, path, &body).await;
        assert_ne!(allowed.status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_changing_system_request_needs_the_requested_with_header() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // A session cookie alone must never change anything: a page on another site can make the browser
    // send the cookie and cannot add this header.
    for (method, path, body) in system_endpoints()
        .into_iter()
        .filter(|(method, _, _)| *method != "GET")
    {
        // Built from scratch rather than through `App::builder`, which adds the header itself for a
        // changing method: adding a second one would not override it, because the middleware reads the
        // first value and the correct one would still be there. That mistake made an earlier version of
        // this test pass while asserting nothing.
        let mut raw = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, &operator.host)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(cookie) = &operator.cookie {
            raw = raw.header(header::COOKIE, cookie);
        }
        let request = raw
            .body(Body::from(
                body.clone().unwrap_or_else(|| json!({})).to_string(),
            ))
            .unwrap();
        let refused = operator.send(request).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{method} {path}: {}",
            refused.body
        );
        // The positive control: the same request with the header is not refused for that reason.
        let allowed = hit(&mut operator, method, path, &body).await;
        assert_ne!(allowed.status, StatusCode::FORBIDDEN, "{method} {path}");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn every_panel_says_a_component_is_not_configured_rather_than_reporting_zeros() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;

    // This server configures no siphon-sip, no media engine and no Prometheus, which is exactly the state
    // a plain `docker compose up` without the telephony layer is in. Each panel has to say so. A zero
    // here would read as a healthy idle component, which is the mistake this asserts against.
    let sip = operator.get("/api/v1/operator/system/sip").await;
    assert_eq!(sip.status, StatusCode::OK, "{}", sip.body);
    for panel in ["health", "draining", "metrics"] {
        assert_eq!(sip.body[panel]["configured"], json!(false), "{panel}");
        assert_eq!(sip.body[panel]["value"], Value::Null, "{panel}");
        assert_eq!(sip.body[panel]["unavailable"], Value::Null, "{panel}");
    }

    let media = operator.get("/api/v1/operator/system/media").await;
    assert_eq!(media.status, StatusCode::OK, "{}", media.body);
    assert_eq!(media.body["state"]["configured"], json!(false));
    assert_eq!(media.body["state"]["value"], Value::Null);
    // Stated by the API rather than assumed by the view: the engine has no packet counters and no log at
    // all, so those two panels have no source on any deployment.
    assert_eq!(media.body["no_packet_counters"], json!(true));
    assert_eq!(media.body["no_log_surface"], json!(true));
    // The series the media panel draws are named by the API, so a rename upstream is one absent tile.
    assert!(!media.body["shown"].as_array().expect("shown").is_empty());

    let log = operator.get("/api/v1/operator/system/sip/log").await;
    assert_eq!(log.body["records"]["configured"], json!(false));
    // The honest description of siphon-sip's log travels with it, so no view has to invent one.
    let note = log.body["note"].as_str().expect("a note");
    assert!(note.contains("warnings"), "{note}");
    assert!(!note.contains("scrollback"), "{note}");
    // Both rings: the warnings, and the levels beneath them that `retain_level: info` keeps.
    assert_eq!(
        log.body["capacity"],
        json!(
            siphon_pbx_core::siphon_sip::ADMIN_LOG_WARN_RING
                + siphon_pbx_core::siphon_sip::ADMIN_LOG_RETAIN_RING
        )
    );
    // A filter is accepted on the way in even with nothing to read, so the parameter is wired rather than
    // silently dropped by an extractor that does not take one.
    let filtered = operator
        .get("/api/v1/operator/system/sip/log?level=warn")
        .await;
    assert_eq!(filtered.status, StatusCode::OK, "{}", filtered.body);
    assert_eq!(filtered.body["records"]["configured"], json!(false));

    let series = operator
        .get("/api/v1/operator/system/series/calls_started?hours=1")
        .await;
    assert_eq!(series.status, StatusCode::OK, "{}", series.body);
    assert_eq!(series.body["configured"], json!(false));
    assert_eq!(series.body["value"], Value::Null);

    // siphon-pbx's own panel is the positive control for all of the above: it needs nothing configured,
    // being this process's own memory and database, so it reports real values. That is what shows the
    // `false`s above are components genuinely not configured rather than a field stuck at false.
    let pbx = operator.get("/api/v1/operator/system/pbx").await;
    assert_eq!(pbx.status, StatusCode::OK, "{}", pbx.body);
    assert_eq!(pbx.body["release"], json!("test"));
    assert_eq!(
        pbx.body["schema_version"],
        json!(siphon_pbx_core::migrate::latest_version())
    );
    assert_eq!(pbx.body["instances"]["configured"], json!(true));
    assert_eq!(pbx.body["counts"]["configured"], json!(true));
    // Registered on purpose, so this is a value that was read rather than an empty list that happens to
    // be right: the test harness is not the binary, so nothing registers an instance for it. That is the
    // whole distinction the `Reading` shape exists for — read-and-empty is not the same answer as
    // could-not-be-read, and neither is a zero.
    let node = siphon_pbx_core::instances::NodeId::parse("pbx-node-a").expect("node id");
    let registration = siphon_pbx_core::instances::register(
        &test.database,
        &node,
        &siphon_pbx_core::instances::Role::default(),
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register an instance");
    let pbx = operator.get("/api/v1/operator/system/pbx").await;
    assert_eq!(
        pbx.body["instances"]["value"]
            .as_array()
            .expect("instances")
            .len(),
        1
    );
    assert_eq!(pbx.body["instances"]["unavailable"], Value::Null);
    // The node it runs as, and not yet the leader: nothing has claimed the lease. That is the control for
    // the claim below, which is what makes `leader` a value read rather than a constant.
    assert_eq!(
        pbx.body["instances"]["value"][0]["node_id"],
        json!("pbx-node-a")
    );
    assert_eq!(pbx.body["instances"]["value"][0]["leader"], json!(false));
    assert_eq!(
        siphon_pbx_core::leader::claim(
            &test.database,
            &registration,
            siphon_pbx_core::leader::LEASE
        )
        .await
        .expect("claim"),
        siphon_pbx_core::leader::Lease::Held
    );
    let pbx = operator.get("/api/v1/operator/system/pbx").await;
    assert_eq!(pbx.body["instances"]["value"][0]["leader"], json!(true));
    siphon_pbx_core::instances::deregister(&test.database, &registration)
        .await
        .expect("deregister");
    assert_eq!(
        pbx.body["counts"]["value"]["schema_version"],
        pbx.body["schema_version"]
    );
    // The database server is read, not assumed: the test server is the primary of a pool of one server.
    assert_eq!(pbx.body["database"]["configured"], json!(true));
    assert_eq!(pbx.body["database"]["unavailable"], Value::Null);
    assert_eq!(pbx.body["database"]["value"]["in_recovery"], json!(false));
    assert!(
        pbx.body["database"]["value"]["port"].is_i64(),
        "{}",
        pbx.body["database"]
    );
    assert_eq!(pbx.body["database_retries"], json!(0));
    // And this process takes no live calls in a test, which it says rather than omitting.
    assert_eq!(pbx.body["live_calls"]["configured"], json!(false));
    assert_eq!(pbx.body["live_calls"]["connected"], json!(false));

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_action_on_siphon_sip_is_refused_when_no_admin_api_is_configured() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // An operator pressed a button, so this is a refusal they can act on rather than a panel that says
    // nothing. 503 with a code that names the cause: the alternative, answering 200 with nothing done, is
    // the stub shape this repository refuses.
    for (method, path, body) in system_endpoints()
        .into_iter()
        .filter(|(method, _, _)| *method != "GET")
    {
        let refused = hit(&mut operator, method, path, &body).await;
        assert_eq!(
            refused.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {path}: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "sip_admin_not_configured");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_ban_is_lifted_by_address_and_nothing_else_is_accepted_as_one() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // A ban is held against one address. A range would be a different thing, and a hostname is not
    // something siphon-sip resolves here, so both are refused by siphon-pbx with its own message rather
    // than becoming siphon-sip's 400 wrapped in ours.
    for refused in [
        "192.0.2.0%2F24",
        "office.test",
        "192.0.2.7:5060",
        "not-an-address",
        "192.0.2.256",
    ] {
        let reply = operator
            .delete(&format!("/api/v1/operator/system/bans/{refused}"))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{refused} was accepted: {}",
            reply.body
        );
    }
    // The positive control on the same path: a real address of either family gets past the check and is
    // refused for the reason that follows it, which is that no admin API is configured here. Without this
    // the refusals above would pass just as well if the route did not exist at all.
    for accepted in ["192.0.2.7", "2001:db8::1"] {
        let reply = operator
            .delete(&format!("/api/v1/operator/system/bans/{accepted}"))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{accepted}: {}",
            reply.body
        );
        assert_eq!(reply.body["error"]["code"], "sip_admin_not_configured");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_action_names_what_it_acts_on_and_a_blank_name_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    for (method, path, body) in [
        (
            "DELETE",
            "/api/v1/operator/system/registrations",
            json!({ "aor": "   " }),
        ),
        (
            "POST",
            "/api/v1/operator/system/calls/hangup",
            json!({ "call_id": "" }),
        ),
    ] {
        let refused = operator.json(method, path, body).await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{path}: {}",
            refused.body
        );
    }
    // A body with a field nobody defined is refused rather than ignored, so a client that misspells `aor`
    // is told instead of the request quietly naming nothing.
    let misspelled = operator
        .json(
            "DELETE",
            "/api/v1/operator/system/registrations",
            json!({ "address_of_record": "sip:201@office.test" }),
        )
        .await;
    assert_eq!(
        misspelled.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        misspelled.body
    );
    // The positive control: a named target gets past the check, to the configuration refusal.
    let named = operator
        .json(
            "DELETE",
            "/api/v1/operator/system/registrations",
            json!({ "aor": "sip:201@office.test" }),
        )
        .await;
    assert_eq!(
        named.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        named.body
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_graph_asks_for_one_of_a_fixed_list_of_series_over_a_bounded_window() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // The whole of this endpoint's input handling. A name resolves to an expression held in Rust or to
    // nothing, so no request can make Prometheus answer a question about anything else it has scraped —
    // which it would, cheerfully, if the expression came from the URL.
    for refused in [
        "up",
        "node_cpu_seconds_total",
        "%7B__name__%3D~%22.%2B%22%7D",
        "CALLS_STARTED",
        "calls_started%20",
    ] {
        let reply = operator
            .get(&format!("/api/v1/operator/system/series/{refused}"))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{refused} was accepted: {}",
            reply.body
        );
    }
    // A window outside the range is refused too, because the window is what decides how much Prometheus
    // is asked to read.
    for hours in ["0", "169", "100000"] {
        let reply = operator
            .get(&format!(
                "/api/v1/operator/system/series/calls_started?hours={hours}"
            ))
            .await;
        assert_eq!(
            reply.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "hours={hours}"
        );
    }
    // The positive control: every name the API offers is accepted at a legal window, so the refusals
    // above are about the name and the window and not about the route answering 400 to everything.
    for accepted in [
        "calls_started",
        "flow_errors",
        "calls_in_progress",
        "media_sessions",
        "sip_requests",
        "registrations",
    ] {
        let reply = operator
            .get(&format!(
                "/api/v1/operator/system/series/{accepted}?hours=168"
            ))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{accepted}: {}", reply.body);
        assert_eq!(reply.body["configured"], json!(false));
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn siphon_pbxs_own_log_is_read_from_the_ring_and_filtered_by_level_on_the_way_out() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    // The ring is this process's own memory, so it is filled here rather than by making the process log
    // something: what is under test is the endpoint, its bound and its filter.
    for (level, message) in [
        ("INFO", "a routine thing"),
        ("WARN", "worth a look"),
        ("ERROR", "worth acting on"),
    ] {
        operator
            .state
            .log_ring
            .push(siphon_pbx_core::system::logs::Incoming {
                timestamp_ms: 1_759_000_000_000,
                level: level.to_owned(),
                target: "siphon_pbx_api::tests".to_owned(),
                message: message.to_owned(),
                call_id: None,
                fields: Vec::new(),
            });
    }
    let all = operator.get("/api/v1/operator/system/pbx/log").await;
    assert_eq!(all.status, StatusCode::OK, "{}", all.body);
    assert_eq!(all.body["records"].as_array().expect("records").len(), 3);
    assert_eq!(
        all.body["capacity"],
        json!(siphon_pbx_core::system::logs::CAPACITY)
    );
    assert_eq!(all.body["dropped"], json!(0));

    let warnings = operator
        .get("/api/v1/operator/system/pbx/log?level=warn")
        .await;
    assert_eq!(
        warnings.body["records"].as_array().expect("records").len(),
        2
    );
    // A level nobody understands admits everything rather than nothing: the other rounding shows an empty
    // log, which reads as a healthy process.
    let nonsense = operator
        .get("/api/v1/operator/system/pbx/log?level=nonsense")
        .await;
    assert_eq!(
        nonsense.body["records"].as_array().expect("records").len(),
        3
    );
    // And the filter consumed nothing: the same ring still answers with all three.
    assert_eq!(
        operator.get("/api/v1/operator/system/pbx/log").await.body["records"]
            .as_array()
            .expect("records")
            .len(),
        3
    );
    test.finish().await.expect("cleanup");
}

#[test]
fn every_system_endpoint_is_covered_by_the_refusal_tests() {
    // `system_endpoints` is what the refusal tests above walk, and it is written by hand. This is what
    // keeps it in step with the router: the count is asserted, so an endpoint added to the router and not
    // to that list fails here rather than quietly going untested by every guard test.
    assert_eq!(system_endpoints().len(), 12);
    // Each entry is under the operator's System prefix, so none of them is a path the operator guard does
    // not cover.
    for (_, path, _) in system_endpoints() {
        assert!(
            path.starts_with("/api/v1/operator/system/"),
            "{path} is outside the System view"
        );
    }
    // And no entry reaches a drain, a script reload or a gateway action. siphon-sip serves all three;
    // siphon-pbx offers none of them, and this holds that of the HTTP surface as well as of the client
    // (`siphon_pbx_core::system::sip_admin` holds the other half).
    for (_, path, _) in system_endpoints() {
        for forbidden in ["drain", "reload", "script", "gateway", "refresh"] {
            assert!(!path.contains(forbidden), "{path} reaches {forbidden}");
        }
    }
}

#[tokio::test]
async fn the_system_view_is_not_reachable_from_inside_an_organisation_an_operator_has_entered() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;

    // A view is the one session that is an operator's and is not at the operator address, so it is the case
    // worth asserting rather than assuming: it fails twice over, on the site and on the cookie. Every number
    // in the System view is the whole machine's — one registrar, one engine session table, one control
    // connection for every organisation — so there is nothing to narrow to the organisation being viewed and
    // no read-only version of it to offer inside one.
    for (method, path, body) in system_endpoints() {
        let refused = hit(&mut inside, method, path, &body).await;
        assert_eq!(
            refused.status,
            StatusCode::NOT_FOUND,
            "a view reached {method} {path}: {}",
            refused.body
        );
    }
    // The positive control, and the reason this test is not the same as the tenant one: the same browser,
    // in the same session, DOES reach the organisation's own endpoints. So the 404s above are the System
    // view belonging to the operator address and not the view session being refused everything.
    let organisation = inside.get("/api/v1/organisation").await;
    assert_eq!(organisation.status, StatusCode::OK, "{}", organisation.body);
    assert_eq!(organisation.body["name"], "Example Office");

    // And the operator's own browser, at the operator address, still reaches all of it — which is what shows
    // the refusal is about where the request was sent and not about who sent it.
    for (method, path, body) in system_endpoints() {
        let allowed = hit(&mut operator, method, path, &body).await;
        assert_ne!(allowed.status, StatusCode::NOT_FOUND, "{method} {path}");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_change_an_operator_makes_to_the_running_stack_is_in_their_audit_log() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    // The three actions reach siphon-sip over HTTP, so there is no transaction for the entry to join and it
    // is written after the fact. What matters is that it is written at all: an action that changes the live
    // system and leaves only a line in a 500-entry ring that a restart empties is not accountable, and "who
    // ended that call" is the question asked afterwards.
    let signed_in = operator.get("/api/v1/operator/session").await;
    let who = signed_in.body["operator"]["name"]
        .as_str()
        .expect("the operator's name")
        .to_owned();
    for (action, subject) in [
        ("sip.registration.dropped", "sip:201@office.test"),
        ("sip.ban.lifted", "192.0.2.7"),
        ("sip.call.ended", "b2b-audited@example.invalid"),
    ] {
        siphon_pbx_core::audit::record_stack_change(
            &test.database,
            &operator_session(&test, &operator).await,
            action,
            subject,
        )
        .await
        .expect("record the change");
        let listed = operator.get("/api/v1/operator/audit").await;
        assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
        let entry = listed
            .body
            .as_array()
            .expect("entries")
            .iter()
            .find(|entry| entry["action"] == action)
            .unwrap_or_else(|| panic!("{action} is not in the audit log: {}", listed.body));
        assert_eq!(entry["subject"], subject);
        assert_eq!(entry["actor_kind"], "operator");
        assert_eq!(entry["actor"], who.as_str());
        // Filed under no organisation, which is what makes it the machine's own entry.
        assert_eq!(entry["organisation_id"], Value::Null);
    }

    // Filed under no organisation, because siphon-sip holds one registrar, one call store and one ban store
    // for every organisation: there is nothing to narrow it to, and filing it under a guess would put one
    // organisation's audit log in front of an act that touched all of them. So an organisation reading its
    // own log sees none of it.
    let theirs = office.get("/api/v1/audit").await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    for entry in theirs.body.as_array().expect("entries") {
        for action in [
            "sip.registration.dropped",
            "sip.ban.lifted",
            "sip.call.ended",
        ] {
            assert_ne!(entry["action"], action, "an organisation sees {action}");
        }
    }
    // The positive control: that organisation's log is not simply empty, so the absences above are the
    // entries being the machine's and not the endpoint returning nothing.
    assert!(
        !theirs.body.as_array().expect("entries").is_empty(),
        "the organisation's own audit log is empty, so this proves nothing"
    );
    test.finish().await.expect("cleanup");
}

/// The signed-in operator as the core crate sees them, for a test that records an entry directly.
async fn operator_session(
    test: &TestDatabase,
    operator: &App,
) -> siphon_pbx_core::operators::SessionOperator {
    let token = operator
        .cookie
        .as_deref()
        .and_then(|pair| pair.split_once('='))
        .map(|(_, value)| value.to_owned())
        .expect("the operator's session cookie");
    siphon_pbx_core::operators::session_operator(&test.database, &token)
        .await
        .expect("read the session")
        .expect("a signed-in operator")
}

/// Record a finished, transcribed call of `tenant`: placed by `caller_extension` if any, ringing `legs`
/// (each an extension and whether it answered), ending with `outcome`.
async fn transcribed_call(
    test: &TestDatabase,
    tenant: &siphon_pbx_core::TenantId,
    sip_call_id: &str,
    caller_extension: Option<&str>,
    legs: &[(&str, bool)],
    outcome: siphon_pbx_flow::executor::Outcome,
) {
    use siphon_pbx_core::calls::{self, CallRecord, LegEnd, LegOutcome, LegRecord};
    let started = jiff::Timestamp::now() - jiff::SignedDuration::from_mins(5);
    let ended = started + jiff::SignedDuration::from_secs(30);
    calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &CallRecord {
            details: Default::default(),
            tenant: tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: caller_extension.map(siphon_pbx_flow::ids::ExtensionId::from),
            flow_id: None,
            flow_version: 0,
            started_at: started,
            ended_at: ended,
            final_code: Some(200),
            outcome,
            trace: Vec::new(),
            legs: legs
                .iter()
                .map(|(number, answered)| LegRecord {
                    leg_id: format!("leg-{number}"),
                    sip_call_id: format!("b2b-{sip_call_id}-{number}"),
                    target: format!("sip:{number}@192.0.2.10:5060"),
                    aor: Some(format!("sip:{number}@office.test")),
                    extension_number: Some((*number).to_owned()),
                    started_at: started,
                    ended: Some(LegEnd {
                        outcome: if *answered {
                            LegOutcome::Answered
                        } else {
                            LegOutcome::Cancelled
                        },
                        code: Some(if *answered { 200 } else { 487 }),
                        reason: None,
                        at: ended,
                    }),
                })
                .collect(),
        },
    )
    .await
    .expect("record the call");
    siphon_pbx_core::transcripts::store(
        &test.database,
        tenant,
        sip_call_id,
        siphon_pbx_core::ai::transcript::Transcript {
            segments: vec![siphon_pbx_core::ai::transcript::Segment {
                speaker: siphon_pbx_core::ai::transcript::Speaker::Caller,
                start_ms: 0,
                end_ms: 1_000,
                text: "Something a caller said.".to_owned(),
            }],
            language: Some("en".to_owned()),
            summary: Some("A short call.".to_owned()),
            truncated: false,
        },
    )
    .await
    .expect("store the transcript");
}

/// The id the call log gives the call with `sip_call_id`, read as the administrator.
async fn call_id_of(administrator: &mut App, sip_call_id: &str) -> String {
    let calls = administrator
        .get(&format!("/api/v1/calls?call_id={sip_call_id}"))
        .await;
    assert_eq!(calls.status, StatusCode::OK, "{}", calls.body);
    calls.body[0]["id"].as_str().expect("a call id").to_owned()
}

/// The calls `app` is listed, as `(sip_call_id, missed)`, sorted.
async fn listed_calls(app: &mut App) -> Vec<(String, Value)> {
    let calls = app.get("/api/v1/calls").await;
    assert_eq!(calls.status, StatusCode::OK, "{}", calls.body);
    let mut listed: Vec<(String, Value)> = calls
        .body
        .as_array()
        .expect("calls")
        .iter()
        .map(|call| {
            (
                call["sip_call_id"]
                    .as_str()
                    .expect("sip_call_id")
                    .to_owned(),
                call["missed"].clone(),
            )
        })
        .collect();
    listed.sort_by(|one, other| one.0.cmp(&other.0));
    listed
}

#[tokio::test]
async fn a_member_sees_their_own_calls_and_only_the_transcripts_of_their_own_conversations() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut sam = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let mut kim = invite_and_join(&mut office, "kim@example.com", "Kim Lee", "member").await;
    let mut lee = invite_and_join(&mut office, "lee@example.com", "Lee Park", "member").await;
    for (number, email) in [
        ("201", "sam@example.com"),
        ("202", "kim@example.com"),
        ("203", "lee@example.com"),
    ] {
        let holder = user_id(&mut office, email).await;
        let held = office
            .json(
                "PUT",
                &format!("/api/v1/extensions/{number}/holder"),
                json!({ "holder": holder }),
            )
            .await;
        assert_eq!(held.status, StatusCode::OK, "{}", held.body);
    }
    let tenant = tenant_of(&test, "office.test").await;
    // Sam's phone placed a call; a carrier's call rang Sam and Kim, and Kim answered.
    transcribed_call(
        &test,
        &tenant,
        "placed@example.invalid",
        Some("201"),
        &[],
        siphon_pbx_flow::executor::Outcome::DialledOut {
            number: "+15550199".to_owned(),
        },
    )
    .await;
    transcribed_call(
        &test,
        &tenant,
        "group@example.invalid",
        None,
        &[("201", false), ("202", true)],
        siphon_pbx_flow::executor::Outcome::Answered {
            by: siphon_pbx_flow::ids::ExtensionId::from("202"),
        },
    )
    .await;
    let placed = call_id_of(&mut office, "placed@example.invalid").await;
    let group = call_id_of(&mut office, "group@example.invalid").await;
    let transcript = |call: &str| format!("/api/v1/calls/{call}/transcript");

    // Sam: both calls, the group one missed.
    assert_eq!(
        listed_calls(&mut sam).await,
        vec![
            ("group@example.invalid".to_owned(), json!(true)),
            ("placed@example.invalid".to_owned(), json!(false)),
        ]
    );
    // Kim: the answered call, not missed. Lee, beside them: neither.
    assert_eq!(
        listed_calls(&mut kim).await,
        vec![("group@example.invalid".to_owned(), json!(false))]
    );
    assert!(listed_calls(&mut lee).await.is_empty());
    // The administrator: both, missed by nobody in particular.
    assert_eq!(
        listed_calls(&mut office).await,
        vec![
            ("group@example.invalid".to_owned(), Value::Null),
            ("placed@example.invalid".to_owned(), Value::Null),
        ]
    );
    // The placed call says who placed it.
    let by_call_id = sam
        .get("/api/v1/calls?call_id=placed@example.invalid")
        .await;
    assert_eq!(by_call_id.status, StatusCode::OK, "{}", by_call_id.body);
    assert_eq!(by_call_id.body[0]["caller_extension"], "201");
    assert_eq!(
        lee.get("/api/v1/calls?call_id=placed@example.invalid")
            .await
            .body,
        json!([])
    );

    // What was said on the group call is Kim's and the administrator's, and not found for Sam, whose phone
    // only rang: the same answer as a call with no transcript at all.
    let for_sam = sam.get(&transcript(&group)).await;
    assert_eq!(for_sam.status, StatusCode::NOT_FOUND, "{}", for_sam.body);
    for app in [&mut kim, &mut office] {
        let reply = app.get(&transcript(&group)).await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(reply.body["summary"], "A short call.");
    }
    // The placed call's is Sam's; Kim and Lee get not found on it.
    assert_eq!(sam.get(&transcript(&placed)).await.status, StatusCode::OK);
    for app in [&mut kim, &mut lee] {
        assert_eq!(
            app.get(&transcript(&placed)).await.status,
            StatusCode::NOT_FOUND
        );
    }

    // An operator acting as the organisation still lists the calls and is still refused what was said.
    let id = organisation_id(&mut operator, "office.test").await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    assert_eq!(listed_calls(&mut inside).await.len(), 2);
    assert_eq!(
        error_code(&inside.get(&transcript(&group)).await),
        "call_content_in_a_view"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_administrator_gives_a_shared_mailbox_to_members_and_takes_it_back() {
    use siphon_pbx_core::voicemail;
    use siphon_pbx_flow::ids::MailboxId;
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let mut sam = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let mut lee = invite_and_join(&mut office, "lee@example.com", "Lee Park", "member").await;
    let sam_id = user_id(&mut office, "sam@example.com").await;
    let tenant = tenant_of(&test, "office.test").await;
    let created = office
        .json("POST", "/api/v1/mailboxes", json!({ "name": "Sales" }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["members"], json!([]));
    let sales = created.body["id"].as_str().expect("id").to_owned();
    voicemail::save(
        &test.database,
        None,
        &voicemail::Recording {
            tenant: &tenant,
            mailbox: &MailboxId::from(sales.as_str()),
            key: "for-sales",
            sip_call_id: "sales@example.invalid",
            caller_number: Some("+15550142"),
            caller_name: None,
        },
        &wav(),
    )
    .await
    .unwrap();
    let members = format!("/api/v1/mailboxes/{sales}/members");
    let messages = format!("/api/v1/mailboxes/{sales}/messages");

    // Before: Sam is refused it like any mailbox that is not theirs.
    assert_eq!(sam.get(&messages).await.status, StatusCode::NOT_FOUND);
    // A member cannot give it to themselves.
    let own = sam
        .json("PUT", &members, json!({ "members": [sam_id] }))
        .await;
    assert_eq!(
        (own.status, error_code(&own)),
        (StatusCode::FORBIDDEN, "admin_only")
    );

    let given = office
        .json("PUT", &members, json!({ "members": [sam_id] }))
        .await;
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(given.body["members"], json!([sam_id]));
    // Sam lists it and reads it; Lee, on the very same path, gets not found; the administrator reads it.
    let listed = sam.get("/api/v1/mailboxes").await;
    assert_eq!(listed.body[0]["id"], sales.as_str(), "{}", listed.body);
    let read = sam.get(&messages).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body.as_array().expect("messages").len(), 1);
    assert_eq!(lee.get(&messages).await.status, StatusCode::NOT_FOUND);
    assert_eq!(office.get(&messages).await.status, StatusCode::OK);

    // Taken back, Sam is refused it again.
    let taken = office.json("PUT", &members, json!({ "members": [] })).await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(sam.get(&messages).await.status, StatusCode::NOT_FOUND);
    assert_eq!(
        sam.get("/api/v1/mailboxes").await.body,
        json!([]),
        "Sam holds no extension and shares no mailbox"
    );

    // A mailbox of an extension's own takes no members: whoever holds the extension reads it.
    let personal = office.get("/api/v1/extensions").await.body[0]["mailbox"]
        .as_str()
        .expect("an extension's own mailbox")
        .to_owned();
    let refused = office
        .json(
            "PUT",
            &format!("/api/v1/mailboxes/{personal}/members"),
            json!({ "members": [sam_id] }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    // Somebody who is not a user of the organisation is refused too.
    let stranger = office
        .json(
            "PUT",
            &members,
            json!({ "members": ["00000000-0000-4000-8000-000000000000"] }),
        )
        .await;
    assert_eq!(
        stranger.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        stranger.body
    );
    test.finish().await.expect("cleanup");
}

/// A member's call log as the web app reads it, pinned to `web/src/api/member-calls.fixture.json`: one call
/// the member placed, and one that rang them in a group while a colleague answered, so the calling extension,
/// the missed mark and a member's own legs all reach the client as the server emits them.
#[tokio::test]
async fn a_members_call_log_is_the_shape_the_web_app_reads() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let sam = user_id(&mut office, "sam@example.com").await;
    let held = office
        .json(
            "PUT",
            "/api/v1/extensions/201/holder",
            json!({ "holder": sam }),
        )
        .await;
    assert_eq!(held.status, StatusCode::OK, "{}", held.body);
    let tenant = tenant_of(&test, "office.test").await;
    transcribed_call(
        &test,
        &tenant,
        "placed@example.invalid",
        Some("201"),
        &[],
        siphon_pbx_flow::executor::Outcome::DialledOut {
            number: "+15550199".to_owned(),
        },
    )
    .await;
    transcribed_call(
        &test,
        &tenant,
        "group@example.invalid",
        None,
        &[("201", false), ("202", true)],
        siphon_pbx_flow::executor::Outcome::Answered {
            by: siphon_pbx_flow::ids::ExtensionId::from("202"),
        },
    )
    .await;
    let mut calls = Vec::new();
    for sip_call_id in ["placed@example.invalid", "group@example.invalid"] {
        let reply = member
            .get(&format!("/api/v1/calls?call_id={sip_call_id}"))
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let mut call = reply.body[0].clone();
        // The only values that differ from run to run.
        call["id"] = json!(format!(
            "00000000-0000-4000-8000-00000000000{}",
            calls.len() + 1
        ));
        call["started_at"] = json!("2026-09-29T09:00:00Z");
        call["ended_at"] = json!("2026-09-29T09:00:30Z");
        for leg in call["legs"].as_array_mut().expect("legs") {
            leg["started_at"] = json!("2026-09-29T09:00:00Z");
            leg["ended_at"] = json!("2026-09-29T09:00:30Z");
        }
        calls.push(call);
    }
    // A call a voice bot ended, with every fact a call keeps for a recording's receiver set: an
    // administrator's to read, since no member placed it or rang for it. It is here so the client's reading
    // of those facts is checked against what the server emits, not only against null.
    use siphon_pbx_core::calls::{CallDetails, EndedBy};
    let at: jiff::Timestamp = "2026-09-29T09:00:00Z".parse().expect("timestamp");
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: CallDetails {
                answered_at: Some(
                    at.checked_add(jiff::SignedDuration::from_secs(2))
                        .expect("time"),
                ),
                ended_by: Some(EndedBy::Bot),
                direction: Some(siphon_pbx_flow::model::FlowDirection::Inbound),
                caller_withheld: Some(true),
                inbound_trunk: None,
                voice_bots: vec![siphon_pbx_flow::executor::VoiceBotVisit {
                    bot: siphon_pbx_flow::ids::VoiceBotId::from("front-desk"),
                    report: Some(siphon_pbx_flow::executor::BotReport::Failed {
                        reason: "the bot closed its connection".to_owned(),
                    }),
                }],
            },
            tenant: tenant.clone(),
            sip_call_id: "bot@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: String::new(),
            caller_name: String::new(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                node: siphon_pbx_flow::ids::NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the bot's call");
    let reply = office
        .get("/api/v1/calls?call_id=bot@example.invalid")
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let mut call = reply.body[0].clone();
    call["id"] = json!("00000000-0000-4000-8000-000000000003");
    call["started_at"] = json!("2026-09-29T09:00:00Z");
    call["ended_at"] = json!("2026-09-29T09:00:30Z");
    call["answered_at"] = json!("2026-09-29T09:00:02Z");
    calls.push(call);
    let expected = format!("{}\n", serde_json::to_string_pretty(&calls).expect("json"));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/member-calls.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/member-calls.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}
#[tokio::test]
async fn whether_a_mailbox_emails_new_messages_starts_off_and_is_an_administrators_to_change() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let created = office
        .json("POST", "/api/v1/mailboxes", json!({ "name": "Sales" }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["email_delivery"], "off");
    let sales = created.body["id"].as_str().expect("id").to_owned();
    let path = format!("/api/v1/mailboxes/{sales}");
    let attach = json!({ "name": "Sales", "email_delivery": "attach" });

    let refused = member.json("PUT", &path, attach.clone()).await;
    assert_eq!(
        (refused.status, error_code(&refused)),
        (StatusCode::FORBIDDEN, "admin_only")
    );
    let changed = office.json("PUT", &path, attach).await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["email_delivery"], "attach");
    let listed = office.get("/api/v1/mailboxes").await;
    let found = listed
        .body
        .as_array()
        .expect("mailboxes")
        .iter()
        .find(|mailbox| mailbox["id"] == sales.as_str())
        .expect("listed");
    assert_eq!(found["email_delivery"], "attach");

    let nonsense = office
        .json(
            "PUT",
            &path,
            json!({ "name": "Sales", "email_delivery": "sometimes" }),
        )
        .await;
    assert!(nonsense.status.is_client_error(), "{}", nonsense.body);
    let listed = office.get("/api/v1/mailboxes").await;
    assert!(
        listed
            .body
            .as_array()
            .expect("mailboxes")
            .iter()
            .any(|mailbox| mailbox["id"] == sales.as_str() && mailbox["email_delivery"] == "attach"),
        "{}",
        listed.body
    );

    let id = organisation_id(&mut operator, "office.test").await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let by_operator = inside
        .json(
            "PUT",
            &path,
            json!({ "name": "Sales", "email_delivery": "notify" }),
        )
        .await;
    assert_eq!(by_operator.status, StatusCode::OK, "{}", by_operator.body);
    assert_eq!(by_operator.body["email_delivery"], "notify");

    let left_out = office.json("PUT", &path, json!({ "name": "Sales" })).await;
    assert_eq!(left_out.status, StatusCode::OK, "{}", left_out.body);
    assert_eq!(left_out.body["email_delivery"], "off");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_phone_may_watch_an_extension_of_its_own_organisation_and_no_others() {
    // **The security test for the busy lamp, and the one thing in it that must not be got wrong.**
    //
    // Unlike message-waiting, which serves only a phone's own mailbox, a lamp exists to watch somebody
    // else — so "the subscriber is the target" cannot be the rule and the boundary moves to the
    // organisation. This deployment really does host more than one organisation, and one organisation's
    // call activity is not the other's to see.
    //
    // Every refusal below is asserted beside a success on the same path in the same test. Asserting
    // only the refusals would pass just as well for a handler that refused everybody, which is the
    // placebo shape this project has been caught by before.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);

    // A second organisation, with a SIP domain and an extension of its own. This is the party whose
    // call activity must stay invisible to the first.
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let other_id = tenant_of(&test, "other.test").await;
    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{other_id}/sip-domain"),
            json!({ "sip_domain": "other.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let theirs = other
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "301", "name": "Their desk", "voicemail": false }),
        )
        .await;
    assert_eq!(theirs.status, StatusCode::CREATED, "{}", theirs.body);

    // 202 comes with the organisation's own setup, so one of its phones already has somebody to watch.
    let ours = office.get("/api/v1/extensions").await;
    assert!(
        ours.body
            .as_array()
            .expect("extensions")
            .iter()
            .any(|extension| extension["number"] == "202"),
        "the fixture organisation has a second extension: {}",
        ours.body
    );

    let mut ingest = office.with_registration_token("t0ken");
    let ask = |subscriber: &str, target: &str, realm: &str| json!({ "realm": realm, "subscriber": subscriber, "target": target });
    let path = "/internal/dialog-state";

    // The route is siphon-sip's alone: no token, a wrong one or a browser Origin is refused.
    for (token, origin) in [(None, false), (Some("nope"), false), (Some("t0ken"), true)] {
        let refused = ingest
            .push(path, token, origin, ask("202", "201", "office.test"))
            .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }

    // **The positive control: one extension watching another of its own organisation is allowed.**
    // Everything below is a refusal, and this is what makes each of them mean something.
    let allowed = ingest
        .push(path, Some("t0ken"), false, ask("202", "201", "office.test"))
        .await;
    assert_eq!(
        allowed.status,
        StatusCode::NO_CONTENT,
        "an extension may watch another of its own organisation: {}",
        allowed.body
    );
    // Including itself, which is a lamp key a phone may legitimately have for its own line.
    let itself = ingest
        .push(path, Some("t0ken"), false, ask("201", "201", "office.test"))
        .await;
    assert_eq!(itself.status, StatusCode::NO_CONTENT, "{}", itself.body);

    // **The cross-organisation refusal, both ways round.** A phone of the second organisation reaching
    // for the first one's extension, and a phone of the first reaching for the second's. Each is
    // refused because one end is not an extension of the organisation the realm resolved to.
    let theirs_watching_ours = ingest
        .push(path, Some("t0ken"), false, ask("301", "201", "office.test"))
        .await;
    assert_eq!(
        theirs_watching_ours.status,
        StatusCode::FORBIDDEN,
        "another organisation's extension may not watch this one's"
    );
    let ours_watching_theirs = ingest
        .push(path, Some("t0ken"), false, ask("202", "301", "office.test"))
        .await;
    assert_eq!(
        ours_watching_theirs.status,
        StatusCode::FORBIDDEN,
        "this organisation's extension may not watch another's"
    );
    // And the same pair in the other organisation's realm, which is the direction a leak would take:
    // the first organisation's phone presenting itself in the second's domain.
    let in_their_realm = ingest
        .push(path, Some("t0ken"), false, ask("202", "301", "other.test"))
        .await;
    assert_eq!(
        in_their_realm.status,
        StatusCode::FORBIDDEN,
        "a subscriber that is not an extension of the realm's organisation is refused"
    );
    // The control for that one: in their own realm, their own extensions work. So the refusal above is
    // about who is asking and not about the realm being unusable.
    let theirs_in_their_realm = ingest
        .push(path, Some("t0ken"), false, ask("301", "301", "other.test"))
        .await;
    assert_eq!(
        theirs_in_their_realm.status,
        StatusCode::NO_CONTENT,
        "{}",
        theirs_in_their_realm.body
    );

    // An identity that is no extension at all, and a realm no organisation has.
    let stranger = ingest
        .push(path, Some("t0ken"), false, ask("777", "201", "office.test"))
        .await;
    assert_eq!(stranger.status, StatusCode::FORBIDDEN);
    let no_such_extension = ingest
        .push(path, Some("t0ken"), false, ask("202", "777", "office.test"))
        .await;
    assert_eq!(no_such_extension.status, StatusCode::FORBIDDEN);
    let nowhere = ingest
        .push(path, Some("t0ken"), false, ask("202", "201", "nobody.test"))
        .await;
    assert_eq!(nowhere.status, StatusCode::NOT_FOUND);

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_dialog_subscription_is_given_the_extensions_state_and_forgotten_when_it_ends() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);

    let mut ingest = office.with_registration_token("t0ken");
    let subscribed = "/internal/dialog-state/subscribed";
    let ended = "/internal/dialog-state/ended";
    let push = |dialog: &str, expires: i64| {
        json!({
            "realm": "office.test",
            "extension": "201",
            "dialog": dialog,
            "expires_secs": expires,
        })
    };

    // Recorded, and given the extension's state as it is now — which with nothing happening is an idle
    // document rather than no document, because that is what puts a lamp out.
    let first = ingest
        .push(subscribed, Some("t0ken"), false, push("sub-1", 300))
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["content_type"], "application/dialog-info+xml");
    let body = first.body["body"].as_str().expect("a body");
    assert!(
        body.contains("entity=\"sip:201@office.test\""),
        "the document names the extension: {body}"
    );
    assert!(
        body.contains("state=\"full\"") && body.contains("version=\"0\""),
        "{body}"
    );
    assert!(
        !body.contains("<dialog "),
        "nothing is happening, so no dialog is reported: {body}"
    );

    // A refresh carries on the version sequence rather than restarting it: a number going backwards
    // reads to a phone as a notification that arrived out of order.
    let refreshed = ingest
        .push(subscribed, Some("t0ken"), false, push("sub-1", 300))
        .await;
    assert_eq!(refreshed.status, StatusCode::OK, "{}", refreshed.body);
    assert!(
        refreshed.body["body"]
            .as_str()
            .expect("a body")
            .contains("version=\"1\""),
        "{}",
        refreshed.body
    );

    // A grant of nothing is not a subscription.
    let nonsense = ingest
        .push(subscribed, Some("t0ken"), false, push("sub-2", 0))
        .await;
    assert_eq!(nonsense.status, StatusCode::BAD_REQUEST);

    // Ended, and ending one twice is not an error: a phone unsubscribing, a lapse and a push that
    // found the dialog gone all race each other.
    for _ in 0..2 {
        let gone = ingest
            .push(ended, Some("t0ken"), false, push("sub-1", 300))
            .await;
        assert_eq!(gone.status, StatusCode::NO_CONTENT);
    }

    // Both routes are siphon-sip's alone, like the one that authorises.
    for path in [subscribed, ended] {
        let refused = ingest.push(path, None, false, push("sub-1", 300)).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{path}");
    }

    test.finish().await.expect("cleanup");
}

/// An organisation's own recogniser, set up over the API the way the console does it, for a transcriber
/// this deployment runs. Returns the provider's id, the recogniser's and the language model's.
async fn an_organisations_recogniser(
    organisation: &mut App,
    key: &str,
    port: u16,
) -> (String, String, String) {
    let provider = organisation
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": "Own endpoint", "kind": "openai-compatible", "hosting": "local",
                "base_url": format!("http://127.0.0.1:{port}"), "api_key": key,
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let provider_id = provider.body["id"].as_str().expect("id").to_owned();
    let recogniser = organisation
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Own recogniser", "capability": "speech-to-text",
                "provider_id": provider_id, "model": "whisper-1", "language": "en",
            }),
        )
        .await;
    assert_eq!(
        recogniser.status,
        StatusCode::CREATED,
        "{}",
        recogniser.body
    );
    let summariser = organisation
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Own model", "capability": "language-model",
                "provider_id": provider_id, "model": "a-small-model",
            }),
        )
        .await;
    assert_eq!(
        summariser.status,
        StatusCode::CREATED,
        "{}",
        summariser.body
    );
    (
        provider_id,
        recogniser.body["id"].as_str().expect("id").to_owned(),
        summariser.body["id"].as_str().expect("id").to_owned(),
    )
}

#[tokio::test]
async fn a_hosted_transcribers_brief_carries_its_own_organisations_key_and_never_another_organisations()
 {
    // **The credential half of a transcriber this deployment runs, and the isolation half, in one test.**
    // Two organisations on one instance, each with its own provider account and its own key, each with a
    // hosted transcriber naming it. One runtime serves both, so nothing but the session token says which
    // call is whose.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let (other, _) = onboard_other(&mut operator, "other.test", "them@example.com").await;
    let office_id = tenant_of(&test, "office.test").await;
    let other_id = tenant_of(&test, "other.test").await;

    let runtime_token = "0123456789abcdef0123";
    let mut office = office.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);
    let mut other = other.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);

    let (_, ours, our_summariser) =
        an_organisations_recogniser(&mut office, "the-offices-own-key", 9109).await;
    let (_, theirs, _) =
        an_organisations_recogniser(&mut other, "the-other-organisations-key", 9110).await;

    // Now the deployment runs transcription, the hosted kind is available and the console is told so.
    let hosting = office.get("/api/v1/transcriber").await;
    assert_eq!(hosting.body["runs_transcription"], true, "{}", hosting.body);

    let stored = office
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({
                "kind": "hosted",
                "speech_to_text": ours,
                "language_model": our_summariser,
            }),
        )
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.body["transcriber"]["kind"], "hosted");
    assert_eq!(stored.body["transcriber"]["has_secret"], false);
    assert_eq!(stored.body["transcriber"]["protected"], true);
    assert!(
        stored.body["transcriber"].get("endpoint").is_none(),
        "a hosted transcriber has no address of its own: {}",
        stored.body
    );
    assert_eq!(
        stored.body["transcriber"]["roles"]
            .as_array()
            .expect("roles")
            .len(),
        2
    );
    let theirs_stored = other
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"kind": "hosted", "speech_to_text": theirs}),
        )
        .await;
    assert_eq!(
        theirs_stored.status,
        StatusCode::OK,
        "{}",
        theirs_stored.body
    );

    let our_session =
        open_a_transcription(&office, &office_id, "b2b-ours@example.invalid", true).await;
    let their_session =
        open_a_transcription(&office, &other_id, "b2b-theirs@example.invalid", false).await;

    let our_brief = office
        .as_a_bot(
            &format!("/transcription/sessions/{our_session}"),
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(our_brief.status, StatusCode::OK, "{}", our_brief.body);
    assert_eq!(our_brief.cache_control.as_deref(), Some("no-store"));
    let their_brief = office
        .as_a_bot(
            &format!("/transcription/sessions/{their_session}"),
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(their_brief.status, StatusCode::OK, "{}", their_brief.body);

    // Each brief carries its own organisation's account, and the runtime is told which provider to reach
    // rather than left to a default.
    for (brief, key, port) in [
        (&our_brief.body, "the-offices-own-key", 9109),
        (&their_brief.body, "the-other-organisations-key", 9110),
    ] {
        let recogniser = &brief["runtime"]["speech_to_text"];
        assert_eq!(recogniser["dialect"], "openai-compatible", "{brief}");
        assert_eq!(recogniser["model"], "whisper-1", "{brief}");
        assert_eq!(recogniser["language"], "en", "{brief}");
        assert_eq!(recogniser["api_key"], key, "{brief}");
        assert_eq!(
            recogniser["base_url"],
            format!("http://127.0.0.1:{port}"),
            "{brief}"
        );
        // The session's own fields are unchanged by the runtime half being there: a hosted brief is the
        // endpoint brief with one more field, not a second shape.
        assert!(brief["call_id"].as_str().is_some(), "{brief}");
        assert!(brief["summarise"].is_boolean(), "{brief}");
    }
    assert_eq!(our_brief.body["summarise"], true);
    assert_eq!(their_brief.body["summarise"], false);
    // Ours names a summariser and theirs does not, so the second role is present in one and absent in the
    // other rather than null in both.
    assert_eq!(
        our_brief.body["runtime"]["language_model"]["model"],
        "a-small-model"
    );
    assert!(
        their_brief.body["runtime"].get("language_model").is_none(),
        "a summariser nobody named is in this brief: {}",
        their_brief.body
    );

    // **Neither brief holds a trace of the other organisation's account.** Compared as whole documents, so
    // a key appearing anywhere in one — under a role nobody read, or in a message — fails this.
    let ours_as_text = our_brief.body.to_string();
    let theirs_as_text = their_brief.body.to_string();
    assert!(
        !ours_as_text.contains("the-other-organisations-key"),
        "another organisation's key is in this brief: {ours_as_text}"
    );
    assert!(
        !theirs_as_text.contains("the-offices-own-key"),
        "another organisation's key is in this brief: {theirs_as_text}"
    );
    assert!(!ours_as_text.contains("9110"), "{ours_as_text}");
    assert!(!theirs_as_text.contains("9109"), "{theirs_as_text}");

    // And the rest of the rules these routes have, on a brief that now carries a credential.
    for (credential, origin, what) in [
        (None, false, "no credential"),
        (Some("not-the-runtimes-token"), false, "a wrong credential"),
        (Some(runtime_token), true, "a request from a browser"),
    ] {
        let refused = office
            .as_a_bot(
                &format!("/transcription/sessions/{our_session}"),
                credential,
                origin,
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::NOT_FOUND,
            "{what} was served a brief carrying a provider key"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_runtimes_token_opens_only_a_hosted_transcription_and_a_secret_only_an_endpoint_one() {
    // **The two directions of "the kind of transcriber decides which credential is accepted".** A
    // deployment that runs transcription holds a token that reaches briefs carrying provider keys, so that
    // token must not be a master key over every organisation's endpoint transcribers — and a transcriber
    // secret, which its operator typed and may have written down, must not reach a brief holding this
    // organisation's keys.
    //
    // Swap the two arms of `authorised` in `routes/transcription.rs` and both halves below fail.
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let runtime_token = "0123456789abcdef0123";
    let mut office = office.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);
    let (_, recogniser, _) =
        an_organisations_recogniser(&mut office, "the-offices-own-key", 9109).await;

    // First half: somebody else's transcriber, with a secret of its own. The runtime's token is not it.
    let secret = "the-organisations-transcriber-secret";
    let theirs = office
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"endpoint": "wss://transcribe.example.com/calls", "secret": secret}),
        )
        .await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    let session =
        open_a_transcription(&office, &office_id, "b2b-theirs@example.invalid", false).await;
    assert_eq!(
        office
            .as_a_bot(
                &format!("/transcription/sessions/{session}"),
                Some(runtime_token),
                false
            )
            .await
            .status,
        StatusCode::NOT_FOUND,
        "the deployment's runtime token opened a session of a transcriber somebody else runs"
    );
    // THE POSITIVE CONTROL, on the same path and the same session: its own secret does open it, and the
    // brief it gets carries no provider configuration at all.
    let served = office
        .as_a_bot(
            &format!("/transcription/sessions/{session}"),
            Some(secret),
            false,
        )
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    assert!(
        served.body.get("runtime").is_none(),
        "a transcriber somebody else runs was handed this organisation's providers: {}",
        served.body
    );

    // Second half: a transcriber this deployment runs. The secret above is not a credential for it — and
    // nothing of its own is, because the database refuses to store one.
    let ours = office
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"kind": "hosted", "speech_to_text": recogniser}),
        )
        .await;
    assert_eq!(ours.status, StatusCode::OK, "{}", ours.body);
    let session =
        open_a_transcription(&office, &office_id, "b2b-ours@example.invalid", false).await;
    assert_eq!(
        office
            .as_a_bot(
                &format!("/transcription/sessions/{session}"),
                Some(secret),
                false
            )
            .await
            .status,
        StatusCode::NOT_FOUND,
        "a transcriber secret opened a session of one this deployment runs, and that brief holds keys"
    );
    // THE POSITIVE CONTROL: the runtime's own token does open it, and is given what it needs.
    let served = office
        .as_a_bot(
            &format!("/transcription/sessions/{session}"),
            Some(runtime_token),
            false,
        )
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    assert_eq!(
        served.body["runtime"]["speech_to_text"]["api_key"],
        "the-offices-own-key"
    );

    // And a transcript posted as the runtime lands on the call, which is the other route the same
    // credential has to open — a brief it can read and a transcript it cannot post would be half a feature.
    let at = jiff::Timestamp::now();
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: office_id.clone(),
            sip_call_id: "b2b-ours@example.invalid".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at,
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::Answered {
                by: siphon_pbx_flow::ids::ExtensionId::from("201"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call");
    let posted = office
        .as_a_transcriber(
            &format!("/transcription/sessions/{session}/transcript"),
            Some(runtime_token),
            json!({
                "segments": [
                    {"speaker": "caller", "start_ms": 0, "end_ms": 900, "text": "Hello."},
                    {"speaker": "callee", "start_ms": 900, "end_ms": 1800, "text": "Hello to you."},
                ],
                "language": "en",
            }),
        )
        .await;
    assert_eq!(posted.status, StatusCode::NO_CONTENT, "{}", posted.body);
    let listed = office
        .get("/api/v1/calls?call_id=b2b-ours@example.invalid")
        .await;
    let call = listed.body[0]["id"].as_str().expect("a call id").to_owned();
    let kept = office
        .get(&format!("/api/v1/calls/{call}/transcript"))
        .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["segments"].as_array().expect("segments").len(), 2);

    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_hosted_transcriber_is_refused_where_the_deployment_runs_none() {
    // The refusal names what to deploy rather than only refusing, and the console is told the kind is
    // unavailable so it never offers a save that cannot work.
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let (_, recogniser, _) =
        an_organisations_recogniser(&mut office, "the-offices-own-key", 9109).await;

    let read = office.get("/api/v1/transcriber").await;
    assert_eq!(read.body["runs_transcription"], false, "{}", read.body);

    let refused = office
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"kind": "hosted", "speech_to_text": recogniser.clone()}),
        )
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert!(
        refused.body.to_string().contains("runs no transcription"),
        "{}",
        refused.body
    );

    // **THE POSITIVE CONTROL**: the same organisation, the same recogniser, on a deployment that does run
    // one. Without it this test would pass against a build that refused every hosted transcriber there is.
    let mut running =
        office.running_voice_bots("ws://127.0.0.1:9101/voice", "0123456789abcdef0123");
    let accepted = running
        .json(
            "PUT",
            "/api/v1/transcriber",
            json!({"kind": "hosted", "speech_to_text": recogniser}),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert_eq!(accepted.body["transcriber"]["kind"], "hosted");

    test.finish().await.expect("cleanup");
}

/// A stub endpoint that answers each connection with the next of `answers`, so a repair loop can be
/// driven turn by turn. Nothing in this suite reaches a real provider.
async fn stub_endpoint_answering(
    answers: Vec<Vec<u8>>,
) -> (String, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the stub endpoint");
    let base_url = format!(
        "http://{}",
        listener.local_addr().expect("the stub's address")
    );
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        for answer in answers {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let sender = sender.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buffer = [0u8; 8192];
                loop {
                    let count = match stream.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(count) => count,
                    };
                    seen.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&seen).into_owned();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length: usize = text
                            .to_ascii_lowercase()
                            .split("content-length:")
                            .nth(1)
                            .and_then(|rest| rest.split("\r\n").next())
                            .and_then(|value| value.trim().parse().ok())
                            .unwrap_or(0);
                        if seen.len() >= head_end + 4 + length {
                            break;
                        }
                    }
                }
                let _ = stream.write_all(&answer).await;
                let _ = stream.flush().await;
                let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
            });
        }
    });
    (base_url, receiver)
}

/// One answer in the `v1/chat/completions` shape, carrying `content` as the model's text.
fn chat_answer(content: &str) -> Vec<u8> {
    let body = json!({
        "choices": [ { "index": 0, "message": { "role": "assistant", "content": content } } ]
    });
    http_answer("200 OK", "application/json", body.to_string().as_bytes())
}

/// Set a copilot model up on a provider at `base_url`. Answers the provider's id, so a second model can
/// be added to the same provider.
async fn copilot_model_at(office: &mut App, base_url: &str, name: &str) -> String {
    let provider = office
        .json(
            "POST",
            "/api/v1/ai/providers",
            json!({
                "name": format!("Drafting for {name}"),
                "kind": "openai-compatible",
                // Loopback written out, which is the one address a key may cross in the clear.
                "base_url": base_url,
                "hosting": "local",
                "api_key": COPILOT_KEY,
            }),
        )
        .await;
    assert_eq!(provider.status, StatusCode::CREATED, "{}", provider.body);
    let provider_id = provider.body["id"].as_str().expect("an id").to_owned();
    let model = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": name,
                "capability": "flow-copilot",
                "provider_id": provider_id,
                "model": "a-drafting-model",
            }),
        )
        .await;
    assert_eq!(model.status, StatusCode::CREATED, "{}", model.body);
    assert_eq!(model.body["capability"], "flow-copilot");
    provider_id
}

/// The key the stub provider is given. Never answered back on any route, and it goes out in a header.
const COPILOT_KEY: &str = "sk_the_organisations_own_drafting_key";

/// With nothing set up the copilot is absent rather than broken, and the page that offers to set one up
/// still says what using it would send.
#[tokio::test]
async fn the_copilot_is_absent_rather_than_broken_and_says_what_using_one_would_send() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    // The ordinary state of an organisation that has configured nothing.
    let empty = office.get("/api/v1/flows/copilot").await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
    assert_eq!(empty.cache_control.as_deref(), Some("no-store"));
    assert_eq!(empty.body["available"], false);
    assert!(
        empty.body["unavailable_because"]
            .as_str()
            .expect("a reason")
            .contains("AI providers"),
        "{}",
        empty.body
    );
    assert!(empty.body.get("model").is_none(), "{}", empty.body);

    // The disclosure is here with nothing configured, so a console cannot show the copilot, or the
    // offer to set one up, without saying what using it sends.
    let sends = empty.body["sends"]
        .as_str()
        .expect("a disclosure")
        .to_owned();
    let narrower = empty.body["sends_without_the_directory"]
        .as_str()
        .expect("the narrower disclosure")
        .to_owned();
    assert!(sends.contains("extension numbers"), "{sends}");
    assert!(sends.contains("trunk names"), "{sends}");
    assert!(sends.contains("never reads a call"), "{sends}");
    assert!(narrower.contains("placeholders"), "{narrower}");
    assert_ne!(sends, narrower);
    // The bound on attempts travels with it, so the page can say how many times it will ask rather
    // than implying it keeps going.
    assert!(empty.body["attempts"].as_u64().expect("the bound") >= 1);
    assert!(
        empty.body["max_brief_characters"]
            .as_u64()
            .expect("the ceiling")
            > 100
    );

    // The copilot's disclosure is not the prompt generator's: writing a prompt sends one sentence an
    // administrator typed, and this sends the shape of their business. A wording that covered both
    // would read fine on the page and mislead.
    let kinds = office.get("/api/v1/ai/provider-kinds").await;
    let speaking = kinds
        .body
        .as_array()
        .expect("kinds")
        .iter()
        .flat_map(|kind| kind["capabilities"].as_array().expect("capabilities"))
        .find(|capability| capability["capability"] == "text-to-speech")
        .expect("a speaking capability")["sends"]
        .as_str()
        .expect("a disclosure")
        .to_owned();
    assert_ne!(sends, speaking);
    assert!(
        !sends.contains("No caller's audio, no call detail and no phone numbers"),
        "the copilot must not borrow the prompt disclosure: {sends}"
    );

    // Drafting with nothing set up is refused in words, and nothing is drawn.
    let refused = office
        .json(
            "POST",
            "/api/v1/flows/draft",
            json!({ "brief": "Ring reception." }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );

    // The positive control, in the same test: with exactly one model set up it IS available, so the
    // assertions above are about having none rather than about a route that answers false for anybody.
    let (base_url, _requests) = stub_endpoint_answering(Vec::new()).await;
    let provider_id = copilot_model_at(&mut office, &base_url, "Copilot").await;
    let ready = office.get("/api/v1/flows/copilot").await;
    assert_eq!(ready.body["available"], true, "{}", ready.body);
    assert_eq!(ready.body["model"]["name"], "Copilot");
    assert_eq!(ready.body["model"]["endpoint_host"], "127.0.0.1");
    assert!(
        ready.body.get("unavailable_because").is_none(),
        "{}",
        ready.body
    );
    // The key never comes back on this route either.
    assert!(
        !ready.body.to_string().contains(COPILOT_KEY),
        "{}",
        ready.body
    );

    // Two is ambiguous rather than "the first by name", for the same reason a Transcribe step's
    // recogniser is: a draft sent to a model nobody chose is worse than a button that says why not.
    let second = office
        .json(
            "POST",
            "/api/v1/ai/models",
            json!({
                "name": "Another copilot",
                "capability": "flow-copilot",
                "provider_id": provider_id,
                "model": "another-drafting-model",
            }),
        )
        .await;
    assert_eq!(second.status, StatusCode::CREATED, "{}", second.body);
    let ambiguous = office.get("/api/v1/flows/copilot").await;
    assert_eq!(ambiguous.body["available"], false, "{}", ambiguous.body);
    assert!(
        ambiguous.body["unavailable_because"]
            .as_str()
            .expect("a reason")
            .contains("ambiguous"),
        "{}",
        ambiguous.body
    );

    test.finish().await.expect("cleanup");
}

/// The whole loop over the public API: the model's first answer is graded by the validator, its errors go
/// back to it, the second answer settles, the draft is offered with a simulation of it working — and no
/// flow is saved and nothing is published.
#[tokio::test]
async fn a_drafting_is_graded_repaired_simulated_and_never_saved() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;

    // An extension of the organisation's own, which is what the draft names and what the disclosure
    // says goes out.
    let extensions = office.get("/api/v1/extensions").await;
    assert_eq!(extensions.status, StatusCode::OK, "{}", extensions.body);
    let extension = extensions
        .body
        .as_array()
        .expect("extensions")
        .first()
        .expect("onboarding creates one")["number"]
        .as_str()
        .expect("a number")
        .to_owned();

    let flow_with = |all_ports: bool| {
        let mut edges = vec![
            json!({ "from": "arrives", "port": "next", "to": "reception" }),
            json!({ "from": "reception", "port": "no_answer", "to": "bye" }),
        ];
        if all_ports {
            edges.push(json!({ "from": "reception", "port": "busy", "to": "bye" }));
            edges.push(json!({ "from": "reception", "port": "unavailable", "to": "bye" }));
        }
        json!({
            "name": "Main line",
            "nodes": [
                { "id": "arrives", "block": { "type": "inbound", "numbers": ["+15550100"] } },
                {
                    "id": "reception",
                    "block": {
                        "type": "ring_extension",
                        "extension": extension,
                        "timeout_secs": 20
                    }
                },
                { "id": "bye", "block": { "type": "hang_up" } }
            ],
            "edges": edges
        })
    };

    // The model's first answer leaves two of the ring block's ports unconnected, which is a thing only
    // the validator knows. Its second answer, after the repair turn, wires them.
    let mut phones = serde_json::Map::new();
    phones.insert(extension.clone(), json!({ "state": "unavailable" }));
    let wrong = json!({
        "flow": flow_with(false),
        "notes": "A call rings reception and hangs up if nobody answers."
    });
    let right = json!({
        "flow": flow_with(true),
        "notes": "Corrected: busy and unavailable now lead somewhere too.",
        "demonstration": {
            "local_time": "2026-09-16T10:00:00",
            "caller_number": "+15550142",
            "phones": phones
        }
    });
    let (base_url, mut requests) = stub_endpoint_answering(vec![
        chat_answer(&wrong.to_string()),
        chat_answer(&right.to_string()),
    ])
    .await;
    copilot_model_at(&mut office, &base_url, "Copilot").await;

    let before = office.get("/api/v1/flows").await;
    let flows_before = before.body.as_array().expect("flows").len();

    let drafted = office
        .json(
            "POST",
            "/api/v1/flows/draft",
            json!({
                "brief": "Calls to the main number should ring reception, and hang up if nobody answers."
            }),
        )
        .await;
    assert_eq!(drafted.status, StatusCode::OK, "{}", drafted.body);
    assert_eq!(drafted.cache_control.as_deref(), Some("no-store"));

    // It took two attempts, and the answer says so rather than hiding the repair.
    assert_eq!(drafted.body["asked"], 2, "{}", drafted.body);
    assert_eq!(drafted.body["settled"], true, "{}", drafted.body);
    assert_eq!(
        drafted.body["validation"]["issues"],
        json!([]),
        "the settled draft validates: {}",
        drafted.body
    );
    assert!(
        drafted.body["notes"]
            .as_str()
            .expect("the notes")
            .contains("Corrected"),
        "{}",
        drafted.body
    );
    // The disclosure travels with the draft, not only with the empty form.
    assert!(
        drafted.body["sends"]
            .as_str()
            .expect("a disclosure")
            .contains("extension numbers"),
        "{}",
        drafted.body
    );

    // And the draft is shown WORKING: the call the model itself proposed, run through the real
    // simulator. This is the half that makes the feature worth having, so it is asserted on the path
    // rather than on the simulation merely being present.
    let demonstration = &drafted.body["demonstration"];
    assert_eq!(
        demonstration["path"],
        json!(["arrives", "reception", "bye"]),
        "the draft is offered with a simulation of it working: {}",
        drafted.body
    );
    assert!(
        demonstration["validation"]["issues"] == json!([]),
        "{demonstration}"
    );
    assert!(drafted.body.get("demonstration_problem").is_none());

    // What actually went out: two requests, the second carrying the validator's own codes back to the
    // model. This is the grading loop on the wire rather than in a unit test's imagination.
    let first_request = requests.recv().await.expect("the first request");
    let second_request = requests.recv().await.expect("the repair request");
    assert!(
        first_request.contains("POST /v1/chat/completions"),
        "{first_request}"
    );
    // The organisation's own directory went with it, which is exactly what the disclosure claims.
    assert!(
        first_request.contains(&extension),
        "the directory goes out: {first_request}"
    );
    assert!(
        second_request.contains("unconnected_port"),
        "the repair carries the validator's own codes: {second_request}"
    );
    assert!(
        second_request.contains("the whole corrected JSON object"),
        "{second_request}"
    );
    // The key went in a header. It is in the request because that is where a credential goes; what
    // matters is that no route answers it back, which the test above asserts.
    assert!(
        first_request
            .to_ascii_lowercase()
            .contains("authorization: bearer "),
        "{first_request}"
    );

    // NOTHING WAS SAVED. A draft is a draft: no flow was created, and nothing was published.
    let after = office.get("/api/v1/flows").await;
    assert_eq!(
        after.body.as_array().expect("flows").len(),
        flows_before,
        "a drafting must not create a flow: {}",
        after.body
    );
    for flow in after.body.as_array().expect("flows") {
        assert_eq!(
            flow["live_version"],
            json!(null),
            "a drafting must not publish anything: {flow}"
        );
    }

    test.finish().await.expect("cleanup");
}

/// A model that never settles: the draft comes back labelled unsettled, with its errors, and is NOT
/// shown running — because a path through a flow nobody can publish is not evidence of anything.
#[tokio::test]
async fn a_draft_that_never_settles_comes_back_with_its_errors_and_is_not_demonstrated() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let extensions = office.get("/api/v1/extensions").await;
    let extension = extensions
        .body
        .as_array()
        .expect("extensions")
        .first()
        .expect("onboarding creates one")["number"]
        .as_str()
        .expect("a number")
        .to_owned();

    // The same wrong answer every time: two of the ring block's ports left unconnected. It also
    // proposes a demonstration, which is what makes this a test of the refusal to run one rather than
    // of there being none to run.
    let wrong = json!({
        "flow": {
            "name": "Main line",
            "nodes": [
                { "id": "arrives", "block": { "type": "inbound", "numbers": ["+15550100"] } },
                {
                    "id": "reception",
                    "block": {
                        "type": "ring_extension",
                        "extension": extension,
                        "timeout_secs": 20
                    }
                },
                { "id": "bye", "block": { "type": "hang_up" } }
            ],
            "edges": [
                { "from": "arrives", "port": "next", "to": "reception" },
                { "from": "reception", "port": "no_answer", "to": "bye" }
            ]
        },
        "notes": "A call rings reception and hangs up if nobody answers.",
        "demonstration": {
            "local_time": "2026-09-16T10:00:00",
            "caller_number": "+15550142"
        }
    });
    let answer = chat_answer(&wrong.to_string());
    // One more answer than the bound, so running out of attempts is the reason it stops rather than
    // running out of answers.
    let (base_url, _requests) =
        stub_endpoint_answering(vec![answer.clone(), answer.clone(), answer.clone(), answer]).await;
    copilot_model_at(&mut office, &base_url, "Copilot").await;

    let drafted = office
        .json(
            "POST",
            "/api/v1/flows/draft",
            json!({ "brief": "Ring reception, and hang up if nobody answers." }),
        )
        .await;
    // Answered, not failed: the draft is real work and its issues are the thing to show.
    assert_eq!(drafted.status, StatusCode::OK, "{}", drafted.body);
    assert_eq!(drafted.body["settled"], false, "{}", drafted.body);
    let attempts = office.get("/api/v1/flows/copilot").await.body["attempts"]
        .as_u64()
        .expect("the bound");
    assert_eq!(
        drafted.body["asked"].as_u64().expect("the attempts"),
        attempts,
        "it stopped at the bound: {}",
        drafted.body
    );

    // It is never offered as though it validated: the issues travel with it, and they are the real ones.
    let issues = drafted.body["validation"]["issues"]
        .as_array()
        .expect("issues");
    assert!(!issues.is_empty(), "{}", drafted.body);
    assert!(
        issues
            .iter()
            .all(|issue| issue["code"] == "unconnected_port"),
        "{issues:?}"
    );

    // And it is NOT shown running, with a reason that says why rather than an empty pane.
    assert!(
        drafted.body.get("demonstration").is_none() || drafted.body["demonstration"].is_null(),
        "a draft with errors must not be simulated: {}",
        drafted.body
    );
    assert!(
        drafted.body["demonstration_problem"]
            .as_str()
            .expect("a reason")
            .contains("errors"),
        "{}",
        drafted.body
    );

    test.finish().await.expect("cleanup");
}

// ── branding ─────────────────────────────────────────────────────────────────────────────────────────

/// A brand an operator might set.
fn example_brand() -> Value {
    json!({
        "product_name": "Example Voice",
        "accent": "#0f766e",
        "accent_dark": "#5eead4",
        "gradient_start": "#14b8a6",
        "gradient_end": "#0f766e",
        "sip_product": "Example-Voice/1.0 (office)",
        "show_release": false,
    })
}

/// A small SVG mark.
const EXAMPLE_MARK: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 24 24\"><circle cx=\"12\" cy=\"12\" r=\"10\" fill=\"#0f766e\"/></svg>\n";

impl App {
    /// A changing request with a raw body, sent as `content_type`.
    async fn raw(&mut self, method: &str, path: &str, content_type: &str, body: Vec<u8>) -> Reply {
        let request = self
            .builder(method, path)
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap();
        self.send(request).await
    }
}

/// Every way to change the brand, by someone who may not: each answer, in order.
async fn branding_writes(app: &mut App) -> Vec<StatusCode> {
    vec![
        app.get("/api/v1/operator/branding").await.status,
        app.json("PUT", "/api/v1/operator/branding", example_brand())
            .await
            .status,
        app.raw(
            "PUT",
            "/api/v1/operator/branding/mark",
            "image/svg+xml",
            EXAMPLE_MARK.as_bytes().to_vec(),
        )
        .await
        .status,
        app.delete("/api/v1/operator/branding/mark").await.status,
    ]
}

/// The `WWW-Authenticate` an MCP request without a token is refused with at `app`'s host.
async fn mcp_challenge(app: &mut App) -> String {
    let request = mcp_request(app, &[], &discover_body());
    let refused = app.send(request).await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.body);
    refused.headers[header::WWW_AUTHENTICATE]
        .to_str()
        .expect("ascii")
        .to_owned()
}

#[tokio::test]
async fn the_mcp_server_names_itself_and_its_realm_by_the_brand() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (token, _) = mcp_token(&mut office, "Assistant").await;
    let bearer = format!("Bearer {token}");
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": { "name": "ExampleClient", "version": "1.0.0" }
        }
    });
    let server_names = |office: &App| {
        let initialized = mcp_request(
            office,
            &[
                ("authorization", bearer.as_str()),
                ("mcp-protocol-version", "2025-11-25"),
            ],
            &initialize.to_string(),
        );
        let discovered = mcp_request(
            office,
            &[
                ("authorization", bearer.as_str()),
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "server/discover"),
            ],
            &discover_body(),
        );
        (initialized, discovered)
    };

    // Unbranded: the stock name, in the answer and in the challenge.
    let (initialized, discovered) = server_names(&office);
    let initialized = office.send(initialized).await;
    assert_eq!(initialized.status, StatusCode::OK, "{}", initialized.body);
    assert_eq!(
        initialized.body["result"]["serverInfo"]["name"],
        "SIPhon PBX"
    );
    let discovered = office.send(discovered).await;
    assert_eq!(
        discovered.body["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "SIPhon PBX",
        "{}",
        discovered.body
    );
    assert_eq!(
        mcp_challenge(&mut office).await,
        r#"Bearer realm="SIPhon PBX""#
    );

    let saved = operator
        .json("PUT", "/api/v1/operator/branding", example_brand())
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);

    let (initialized, discovered) = server_names(&office);
    let initialized = office.send(initialized).await;
    assert_eq!(
        initialized.body["result"]["serverInfo"]["name"], "Example Voice",
        "{}",
        initialized.body
    );
    let discovered = office.send(discovered).await;
    assert_eq!(
        discovered.body["result"]["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "Example Voice",
        "{}",
        discovered.body
    );
    assert_eq!(
        mcp_challenge(&mut office).await,
        r#"Bearer realm="Example Voice""#
    );
    // The resources keep their scheme: it identifies them, it is not a name anyone reads.
    let request = mcp_request(
        &office,
        &[
            ("authorization", bearer.as_str()),
            ("mcp-protocol-version", "2025-11-25"),
        ],
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }).to_string(),
    );
    let listed = office.send(request).await;
    assert_eq!(
        listed.body["result"]["resources"][0]["uri"], "siphon-pbx://block-catalogue",
        "{}",
        listed.body
    );

    // A name with a quote in it stays one quoted realm.
    let mut quoted = example_brand();
    quoted["product_name"] = json!(r#"Example "Voice" \ Office"#);
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", quoted)
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        mcp_challenge(&mut office).await,
        r#"Bearer realm="Example \"Voice\" \\ Office""#
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_host_that_is_no_site_learns_neither_the_stock_name_nor_the_brand() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", example_brand())
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    // The positive control: the brand is set, and a site shows it.
    assert_eq!(
        office.get("/api/v1/status").await.body["brand"]["product_name"],
        "Example Voice"
    );

    let mut nowhere = office.at("nowhere.test").with_registration_token("t0ken");
    let refused = nowhere.get("/api/v1/flows").await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND);
    assert_eq!(refused.body["error"]["code"], "unknown_site");
    // The internal routes are not resolved to a site, so a host that is none reaches their challenge.
    let challenged = nowhere.fetch("/internal/gateways", None, false).await;
    assert_eq!(challenged.status, StatusCode::UNAUTHORIZED);
    let challenge = challenged.headers[header::WWW_AUTHENTICATE]
        .to_str()
        .expect("ascii")
        .to_owned();
    assert_eq!(challenge, r#"Bearer realm="internal""#);
    // A changing request without X-Requested-With is refused before the site is resolved, so a host that
    // is none reads that refusal too.
    let unmarked = Request::builder()
        .method("POST")
        .uri("/api/v1/flows")
        .header(header::HOST, "nowhere.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let unmarked = nowhere.send(unmarked).await;
    assert_eq!(unmarked.status, StatusCode::FORBIDDEN, "{}", unmarked.body);
    assert_eq!(
        unmarked.body["error"]["message"],
        "changing requests must carry the X-Requested-With header"
    );
    for said in [
        refused.body.to_string(),
        challenge,
        unmarked.body.to_string(),
    ] {
        assert!(!said.to_lowercase().contains("siphon"), "{said}");
        assert!(!said.contains("Example Voice"), "{said}");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn only_an_operator_sets_the_brand_and_a_user_or_nobody_is_refused_on_the_same_paths() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_cookie = office.cookie.clone().expect("office session");

    // Refused: nobody at the operator address, the office's user on its own hostname, and the office's
    // session presented at the operator address under the operator cookie's name.
    let mut nobody = operator.at("pbx.test");
    let mut office_at_operator = office.at("pbx.test");
    office_at_operator.cookie =
        Some(office_cookie.replacen("siphon_pbx_session=", "siphon_pbx_operator=", 1));
    let unauthorised = vec![StatusCode::UNAUTHORIZED; 4];
    assert_eq!(branding_writes(&mut nobody).await, unauthorised);
    assert_eq!(branding_writes(&mut office_at_operator).await, unauthorised);
    assert_eq!(
        branding_writes(&mut office).await,
        vec![StatusCode::NOT_FOUND; 4]
    );
    // None of them changed anything.
    assert_eq!(
        office.get("/api/v1/status").await.body["brand"]["revision"],
        0
    );

    // The positive control: the operator, on the same paths.
    let read = operator.get("/api/v1/operator/branding").await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body["product_name"], "SIPhon PBX");
    assert_eq!(read.body["defaults"]["product_name"], "SIPhon PBX");
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", example_brand())
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["product_name"], "Example Voice");
    assert_eq!(saved.body["revision"], 1);
    let marked = operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/mark",
            "application/octet-stream",
            EXAMPLE_MARK.as_bytes().to_vec(),
        )
        .await;
    assert_eq!(marked.status, StatusCode::OK, "{}", marked.body);
    assert_eq!(marked.body["mark"]["content_type"], "image/svg+xml");
    assert_eq!(marked.body["revision"], 2);
    let cleared = operator.delete("/api/v1/operator/branding/mark").await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(cleared.body["mark"], Value::Null);

    // The refused are still refused once a brand exists, and still change nothing.
    assert_eq!(branding_writes(&mut nobody).await, unauthorised);
    assert_eq!(
        branding_writes(&mut office).await,
        vec![StatusCode::NOT_FOUND; 4]
    );
    let status = office.get("/api/v1/status").await.body;
    assert_eq!(status["brand"]["revision"], 3);
    assert_eq!(status["brand"]["product_name"], "Example Voice");

    // A refused brand is refused with the reason, and the brand stays as it was.
    let mut unreadable = example_brand();
    unreadable["accent"] = json!("#fbbf24");
    let refused = operator
        .json("PUT", "/api/v1/operator/branding", unreadable)
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("darker accent")),
        "{}",
        refused.body
    );
    let mut dim = example_brand();
    dim["accent_dark"] = json!("#0f766e");
    let refused = operator.json("PUT", "/api/v1/operator/branding", dim).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("lighter dark accent")),
        "{}",
        refused.body
    );
    let mut scanner = example_brand();
    scanner["sip_product"] = json!("friendly-scanner/1");
    assert_eq!(
        operator
            .json("PUT", "/api/v1/operator/branding", scanner)
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        office.get("/api/v1/status").await.body["brand"]["revision"],
        3
    );

    // The operator's changes are in the machine's own audit log.
    let audit = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    for action in ["branding.set", "branding.mark_set", "branding.mark_removed"] {
        assert!(audit.contains(action), "{action} in {audit}");
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_status_carries_the_brand_on_the_operator_address_and_a_hostname_and_nothing_elsewhere()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", example_brand())
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let expected = json!({
        "product_name": "Example Voice",
        "accent": "#0f766e",
        "accent_dark": "#5eead4",
        "gradient_start": "#14b8a6",
        "gradient_end": "#0f766e",
        "has_mark": false,
        "assets": [],
        "radius": "default",
        "support_url": null,
        "docs_url": null,
        "revision": 1,
        "show_release": false,
    });
    assert_eq!(operator.get("/api/v1/status").await.body["brand"], expected);
    assert_eq!(office.get("/api/v1/status").await.body["brand"], expected);
    // A client that sends no dark accent, as one written before it existed, leaves the dark theme to derive
    // one, and the status says so with a null rather than leaving the field out.
    let mut without = example_brand();
    without
        .as_object_mut()
        .expect("an object")
        .remove("accent_dark");
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", without)
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["accent_dark"], Value::Null);
    assert_eq!(
        office.get("/api/v1/status").await.body["brand"]["accent_dark"],
        Value::Null
    );
    // A host that is no site is told nothing, the brand included, and gets no mark either.
    let mut elsewhere = operator.at("elsewhere.test");
    assert_eq!(
        elsewhere.get("/api/v1/status").await.body,
        json!({ "site": "unknown" })
    );
    let marked = operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/mark",
            "image/svg+xml",
            EXAMPLE_MARK.as_bytes().to_vec(),
        )
        .await;
    assert_eq!(marked.status, StatusCode::OK, "{}", marked.body);
    assert_eq!(
        office.get("/api/v1/brand/mark").await.status,
        StatusCode::OK
    );
    assert_eq!(
        elsewhere.get("/api/v1/brand/mark").await.status,
        StatusCode::NOT_FOUND
    );
    let favicon = elsewhere.get("/favicon.svg").await;
    assert_ne!(favicon.body, Value::String(EXAMPLE_MARK.to_owned()));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_mark_is_served_sandboxed_as_its_bytes_say_and_html_named_as_svg_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    assert_eq!(
        office.get("/api/v1/brand/mark").await.status,
        StatusCode::NOT_FOUND,
        "no mark while the stock one applies"
    );

    // An HTML page sent as an SVG is refused whatever it claims to be, and stores nothing.
    let page = b"<!doctype html><html><body><script>alert(document.cookie)</script></body></html>";
    let refused = operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/mark",
            "image/svg+xml",
            page.to_vec(),
        )
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        office.get("/api/v1/brand/mark").await.status,
        StatusCode::NOT_FOUND
    );
    // Too large: past the body limit, and just under it but over the mark's own limit.
    let mut large = b"\x89PNG\r\n\x1a\n".to_vec();
    large.resize(300 * 1024, 0);
    assert_eq!(
        operator
            .raw("PUT", "/api/v1/operator/branding/mark", "image/png", large)
            .await
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut over = b"\x89PNG\r\n\x1a\n".to_vec();
    over.resize(256 * 1024 + 1, 0);
    let over = operator
        .raw("PUT", "/api/v1/operator/branding/mark", "image/png", over)
        .await;
    assert_eq!(
        over.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        over.body
    );

    // An SVG sent as HTML is an SVG: the type comes from the bytes.
    let stored = operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/mark",
            "text/html",
            EXAMPLE_MARK.as_bytes().to_vec(),
        )
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    let sha256 = stored.body["mark"]["sha256"]
        .as_str()
        .expect("a digest")
        .to_owned();

    // Served without a session, under a policy no script runs under even opened on its own.
    for path in ["/api/v1/brand/mark", "/favicon.svg"] {
        let served = office.at("office.test").get(path).await;
        assert_eq!(served.status, StatusCode::OK, "{path}");
        assert_eq!(
            served.body,
            Value::String(EXAMPLE_MARK.to_owned()),
            "{path}"
        );
        assert_eq!(
            served.headers[header::CONTENT_TYPE],
            "image/svg+xml",
            "{path}"
        );
        assert_eq!(
            served.headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            "{path}"
        );
        assert_eq!(served.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(
            served.headers[header::ETAG].to_str().expect("ascii"),
            format!("\"{sha256}\"")
        );
        assert_eq!(served.cache_control.as_deref(), Some("no-cache"));
    }
    // Every other response keeps the app's own policy.
    let status = office.get("/api/v1/status").await;
    assert!(
        status.headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .expect("ascii")
            .starts_with("default-src 'self'")
    );
    // A browser holding it is told so.
    let revalidated = office
        .send(
            office
                .builder("GET", "/api/v1/brand/mark")
                .header(header::IF_NONE_MATCH, format!("\"{sha256}\""))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(revalidated.status, StatusCode::NOT_MODIFIED);
    assert_eq!(revalidated.body, Value::Null);
    test.finish().await.expect("cleanup");
}

/// A file of each kind's first type, small enough for any limit: a PNG for an image, an ICO for a favicon,
/// a WOFF2 header for a font.
fn sample_asset(kind: &str) -> Vec<u8> {
    match kind {
        "favicon" | "favicon_dark" => [
            vec![0, 0, 1, 0, 1, 0],
            vec![16, 16, 0, 0, 1, 0, 32, 0],
            vec![0; 8],
        ]
        .concat(),
        "font_body" | "font_display" => [b"wOF2".to_vec(), vec![0; 44]].concat(),
        _ => {
            let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            png.extend_from_slice(kind.as_bytes());
            png
        }
    }
}

/// Every kind of file a brand holds.
const ASSET_KINDS: [&str; 7] = [
    "mark",
    "logo_light",
    "logo_dark",
    "favicon",
    "favicon_dark",
    "font_body",
    "font_display",
];

/// Setting and removing the file of `kind`, by someone who may not: each answer, in order.
async fn asset_writes(app: &mut App, kind: &str) -> Vec<StatusCode> {
    let path = format!("/api/v1/operator/branding/assets/{kind}");
    vec![
        app.raw("PUT", &path, "application/octet-stream", sample_asset(kind))
            .await
            .status,
        app.delete(&path).await.status,
    ]
}

#[tokio::test]
async fn only_an_operator_sets_each_of_the_brands_files_and_a_user_or_nobody_is_refused_on_the_same_path()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_cookie = office.cookie.clone().expect("office session");
    let mut nobody = operator.at("pbx.test");
    let mut office_at_operator = office.at("pbx.test");
    office_at_operator.cookie =
        Some(office_cookie.replacen("siphon_pbx_session=", "siphon_pbx_operator=", 1));

    for kind in ASSET_KINDS {
        let path = format!("/api/v1/operator/branding/assets/{kind}");
        // Refused, and nothing changed.
        assert_eq!(
            asset_writes(&mut nobody, kind).await,
            vec![StatusCode::UNAUTHORIZED; 2],
            "{kind}"
        );
        assert_eq!(
            asset_writes(&mut office_at_operator, kind).await,
            vec![StatusCode::UNAUTHORIZED; 2],
            "{kind}"
        );
        assert_eq!(
            asset_writes(&mut office, kind).await,
            vec![StatusCode::NOT_FOUND; 2],
            "{kind}"
        );
        assert_eq!(
            office.get(&format!("/api/v1/brand/{kind}")).await.status,
            StatusCode::NOT_FOUND,
            "{kind}"
        );

        // The positive control: the operator, on the same path.
        let set = operator
            .raw("PUT", &path, "application/octet-stream", sample_asset(kind))
            .await;
        assert_eq!(set.status, StatusCode::OK, "{kind}: {}", set.body);
        assert!(
            set.body["assets"]
                .as_array()
                .is_some_and(|assets| assets.iter().any(|asset| asset["kind"] == kind)),
            "{kind}: {}",
            set.body
        );
        assert!(
            office.get("/api/v1/status").await.body["brand"]["assets"]
                .as_array()
                .is_some_and(|assets| assets.contains(&json!(kind))),
            "{kind}"
        );
        let served = office.get(&format!("/api/v1/brand/{kind}")).await;
        assert_eq!(served.status, StatusCode::OK, "{kind}");
        assert_eq!(
            served.body,
            Value::String(String::from_utf8_lossy(&sample_asset(kind)).into_owned()),
            "{kind}"
        );

        // Still refused once it is set, and the refused cannot remove it.
        assert_eq!(
            asset_writes(&mut nobody, kind).await,
            vec![StatusCode::UNAUTHORIZED; 2]
        );
        assert_eq!(
            asset_writes(&mut office, kind).await,
            vec![StatusCode::NOT_FOUND; 2]
        );
        assert_eq!(
            office.get(&format!("/api/v1/brand/{kind}")).await.status,
            StatusCode::OK,
            "{kind} survives the refused removals"
        );

        let removed = operator.delete(&path).await;
        assert_eq!(removed.status, StatusCode::OK, "{kind}: {}", removed.body);
        assert_eq!(
            office.get(&format!("/api/v1/brand/{kind}")).await.status,
            StatusCode::NOT_FOUND,
            "{kind}"
        );
    }

    // Each set and each removal is the operator's, in the machine's own audit log.
    let audit = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    for kind in ASSET_KINDS {
        for action in [
            format!("branding.{kind}_set"),
            format!("branding.{kind}_removed"),
        ] {
            assert!(audit.contains(&action), "{action} in {audit}");
        }
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn each_file_is_served_sandboxed_as_its_bytes_say_and_one_of_the_wrong_kind_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let put = |kind: &str| format!("/api/v1/operator/branding/assets/{kind}");

    // A font offered as a logo, a logo offered as a font, and HTML offered as a favicon: each refused with
    // what the kind has to be, and nothing stored.
    for (kind, bytes, says) in [
        ("logo_light", sample_asset("font_body"), "PNG, WebP or SVG"),
        ("font_body", sample_asset("mark"), "WOFF2"),
        (
            "favicon",
            b"<!doctype html><script>alert(document.cookie)</script>".to_vec(),
            "ICO, PNG or SVG",
        ),
    ] {
        let refused = operator
            .raw("PUT", &put(kind), "image/svg+xml", bytes)
            .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY, "{kind}");
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains(says)),
            "{kind}: {}",
            refused.body
        );
        assert_eq!(
            office.get(&format!("/api/v1/brand/{kind}")).await.status,
            StatusCode::NOT_FOUND
        );
    }
    // Sizes: a font may be a mebibyte, an image a quarter of one; past the route's limit is refused before
    // it is read.
    let mut font = sample_asset("font_body");
    font.resize(1024 * 1024 + 1, 0);
    let over = operator
        .raw("PUT", &put("font_body"), "font/woff2", font)
        .await;
    assert_eq!(
        over.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        over.body
    );
    let mut font = sample_asset("font_body");
    font.resize(1024 * 1024, 0);
    assert_eq!(
        operator
            .raw("PUT", &put("font_body"), "font/woff2", font)
            .await
            .status,
        StatusCode::OK
    );
    let mut huge = sample_asset("font_body");
    huge.resize(2 * 1024 * 1024, 0);
    assert_eq!(
        operator
            .raw("PUT", &put("font_display"), "font/woff2", huge)
            .await
            .status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut image = sample_asset("logo_dark");
    image.resize(256 * 1024 + 1, 0);
    assert_eq!(
        operator
            .raw("PUT", &put("logo_dark"), "image/png", image)
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // A kind nobody serves is no route to set, and nothing to read.
    assert_eq!(
        operator
            .raw("PUT", &put("wallpaper"), "image/png", sample_asset("mark"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office.get("/api/v1/brand/wallpaper").await.status,
        StatusCode::NOT_FOUND
    );

    // Each type served as itself, whatever it was sent as, under the policy nothing runs under.
    let icon = operator
        .raw("PUT", &put("favicon"), "text/html", sample_asset("favicon"))
        .await;
    assert_eq!(icon.status, StatusCode::OK, "{}", icon.body);
    for (kind, content_type) in [("favicon", "image/x-icon"), ("font_body", "font/woff2")] {
        let served = office.get(&format!("/api/v1/brand/{kind}")).await;
        assert_eq!(served.status, StatusCode::OK, "{kind}");
        assert_eq!(served.headers[header::CONTENT_TYPE], content_type, "{kind}");
        assert_eq!(
            served.headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'; sandbox"
        );
        assert_eq!(served.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        let tag = served.headers[header::ETAG]
            .to_str()
            .expect("ascii")
            .to_owned();
        let again = office
            .send(
                office
                    .builder("GET", &format!("/api/v1/brand/{kind}"))
                    .header(header::IF_NONE_MATCH, tag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(again.status, StatusCode::NOT_MODIFIED, "{kind}");
    }
    // A host that is no site reads none of them.
    let mut elsewhere = operator.at("elsewhere.test");
    for kind in ["favicon", "font_body"] {
        assert_eq!(
            elsewhere.get(&format!("/api/v1/brand/{kind}")).await.status,
            StatusCode::NOT_FOUND,
            "{kind}"
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_tab_icon_is_the_favicon_then_the_mark_then_the_stock_arch_and_never_the_brands_elsewhere()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut elsewhere = operator.at("elsewhere.test");
    let lossy = |bytes: &[u8]| Value::String(String::from_utf8_lossy(bytes).into_owned());
    let stock = office.get("/favicon.ico").await;
    if siphon_pbx_api::ui_is_built() {
        // Unbranded: the stock arch, as the SVG it is, by either name.
        assert_eq!(stock.status, StatusCode::OK);
        assert_eq!(stock.headers[header::CONTENT_TYPE], "image/svg+xml");
        assert_eq!(office.get("/favicon.svg").await.body, stock.body);
    }

    // A PNG mark is the icon by both names, as a PNG.
    let mark = sample_asset("mark");
    operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/assets/mark",
            "image/png",
            mark.clone(),
        )
        .await;
    for path in ["/favicon.ico", "/favicon.svg"] {
        let served = office.get(path).await;
        assert_eq!(served.status, StatusCode::OK, "{path}");
        assert_eq!(served.headers[header::CONTENT_TYPE], "image/png", "{path}");
        assert_eq!(served.body, lossy(&mark), "{path}");
        assert_eq!(
            served.headers[header::CONTENT_SECURITY_POLICY],
            "default-src 'none'; style-src 'unsafe-inline'; sandbox"
        );
    }
    // A favicon comes before it.
    let favicon = sample_asset("favicon");
    operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/assets/favicon",
            "image/png",
            favicon.clone(),
        )
        .await;
    for path in ["/favicon.ico", "/favicon.svg"] {
        let served = office.get(path).await;
        assert_eq!(
            served.headers[header::CONTENT_TYPE],
            "image/x-icon",
            "{path}"
        );
        assert_eq!(served.body, lossy(&favicon), "{path}");
    }
    // A host that is no site gets neither, whatever the brand holds.
    for path in ["/favicon.ico", "/favicon.svg"] {
        let served = elsewhere.get(path).await;
        assert_ne!(served.body, lossy(&favicon), "{path}");
        assert_ne!(served.body, lossy(&mark), "{path}");
        if siphon_pbx_api::ui_is_built() {
            assert_eq!(
                served.headers[header::CONTENT_TYPE],
                "image/svg+xml",
                "{path}"
            );
        }
    }
    // Removing the favicon falls back to the mark, and removing that to the arch.
    operator
        .delete("/api/v1/operator/branding/assets/favicon")
        .await;
    assert_eq!(office.get("/favicon.ico").await.body, lossy(&mark));
    operator.delete("/api/v1/operator/branding/mark").await;
    let back = office.get("/favicon.ico").await;
    assert_ne!(back.body, lossy(&mark));
    if siphon_pbx_api::ui_is_built() {
        assert_eq!(back.body, stock.body);
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_corners_and_the_links_are_set_with_the_brand_and_a_link_that_runs_something_is_refused()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut brand = example_brand();
    brand["radius"] = json!("round");
    brand["support_url"] = json!("mailto:help@example.com");
    brand["docs_url"] = json!("https://docs.example.com/pbx");
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", brand.clone())
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let status = office.get("/api/v1/status").await.body;
    assert_eq!(status["brand"]["radius"], "round");
    assert_eq!(status["brand"]["support_url"], "mailto:help@example.com");
    assert_eq!(status["brand"]["docs_url"], "https://docs.example.com/pbx");

    for (field, link) in [
        ("support_url", "javascript:alert(document.cookie)"),
        ("support_url", "http://help.example.com"),
        ("docs_url", "data:text/html,<script>alert(1)</script>"),
        ("docs_url", "mailto:docs@example.com"),
    ] {
        let mut refused = brand.clone();
        refused[field] = json!(link);
        let answer = operator
            .json("PUT", "/api/v1/operator/branding", refused)
            .await;
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY, "{link}");
    }
    let mut pill = brand.clone();
    pill["radius"] = json!("pill");
    assert_eq!(
        operator
            .json("PUT", "/api/v1/operator/branding", pill)
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    // None of them changed anything.
    assert_eq!(office.get("/api/v1/status").await.body, status);

    // An empty link is none, and a client that sends neither field keeps the stock corners and no links.
    brand["support_url"] = json!("");
    let emptied = operator
        .json("PUT", "/api/v1/operator/branding", brand)
        .await;
    assert_eq!(emptied.body["support_url"], Value::Null);
    let older = operator
        .json("PUT", "/api/v1/operator/branding", example_brand())
        .await;
    assert_eq!(older.status, StatusCode::OK, "{}", older.body);
    assert_eq!(older.body["radius"], "default");
    assert_eq!(older.body["docs_url"], Value::Null);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_brands_default_theme_is_set_with_the_brand_and_opens_its_pages_in_it() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut elsewhere = operator.at("elsewhere.test");
    let page = |reply: &Reply| reply.body.as_str().unwrap_or_default().to_owned();
    let stock_page = page(&office.get("/").await);
    assert!(!stock_page.contains("data-theme"), "{stock_page}");

    let mut brand = example_brand();
    brand["default_theme"] = json!("light");
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", brand.clone())
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["default_theme"], "light");
    assert_eq!(
        operator.get("/api/v1/operator/branding").await.body["default_theme"],
        "light"
    );
    if siphon_pbx_api::ui_is_built() {
        for site in [&mut office, &mut operator] {
            let shell = page(&site.get("/").await);
            assert!(shell.contains("data-theme=\"light\""), "{shell}");
        }
        // A host that is no site is never given the brand's default.
        let nowhere = page(&elsewhere.get("/").await);
        assert!(!nowhere.contains("data-theme"), "{nowhere}");
    }

    // A theme the release does not know is refused, and changes nothing.
    let mut refused = brand.clone();
    refused["default_theme"] = json!("auto");
    assert_eq!(
        operator
            .json("PUT", "/api/v1/operator/branding", refused)
            .await
            .status,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        operator.get("/api/v1/operator/branding").await.body["default_theme"],
        "light"
    );

    // Back to the system's, the page is the stock page again, attribute and all.
    brand["default_theme"] = json!("system");
    let back = operator
        .json("PUT", "/api/v1/operator/branding", brand)
        .await;
    assert_eq!(back.body["default_theme"], "system");
    let shell = page(&office.get("/").await);
    assert!(!shell.contains("data-theme"), "{shell}");
    // Recorded with the brand.
    let audit = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    assert!(audit.contains("branding.set"), "{audit}");
    test.finish().await.expect("cleanup");
}

/// The status and the operator's branding as the web app reads them, pinned to
/// `web/src/api/branding.fixture.json`: the app's tests read that same file, so the types the app is
/// written against are the shape this server emits. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn the_brand_is_the_shape_the_web_app_reads() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    // Every field set, so the app reads each in the shape it has when it is not empty.
    let mut brand = example_brand();
    brand["radius"] = json!("round");
    brand["default_theme"] = json!("light");
    brand["support_url"] = json!("mailto:help@example.com");
    brand["docs_url"] = json!("https://docs.example.com/pbx");
    let saved = operator
        .json("PUT", "/api/v1/operator/branding", brand)
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    operator
        .raw(
            "PUT",
            "/api/v1/operator/branding/mark",
            "image/svg+xml",
            EXAMPLE_MARK.as_bytes().to_vec(),
        )
        .await;
    let mut operator_status = operator.get("/api/v1/status").await.body;
    let mut organisation_status = office.get("/api/v1/status").await.body;
    // The only value that changes from one release to the next.
    for status in [&mut operator_status, &mut organisation_status] {
        assert_eq!(
            status["schema_version"],
            json!(siphon_pbx_core::migrate::latest_version())
        );
        status["schema_version"] = json!(1);
    }
    let fixture = json!({
        "operator_status": operator_status,
        "organisation_status": organisation_status,
        "operator_branding": operator.get("/api/v1/operator/branding").await.body,
    });
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("json")
    );
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/branding.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/branding.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn each_person_chooses_their_own_language_and_an_administrator_the_organisations() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;

    // Nobody has chosen yet, and the session says so rather than claiming English.
    let session = office.get("/api/v1/session").await;
    assert_eq!(session.status, StatusCode::OK, "{}", session.body);
    assert_eq!(session.body["locale"], Value::Null);
    assert_eq!(session.body["default_locale"], Value::Null);

    // A user of either role chooses their own, and it is theirs alone.
    for person in [&mut office, &mut member] {
        let chosen = person
            .json("PUT", "/api/v1/session/locale", json!({ "locale": "nl" }))
            .await;
        assert_eq!(chosen.status, StatusCode::OK, "{}", chosen.body);
        assert_eq!(chosen.body["locale"], "nl");
    }
    let cleared = member
        .json("PUT", "/api/v1/session/locale", json!({ "locale": null }))
        .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(office.get("/api/v1/session").await.body["locale"], "nl");
    assert_eq!(
        member.get("/api/v1/session").await.body["locale"],
        Value::Null
    );
    // A language the app has no text for is refused, and the choice stays as it was.
    let unknown = office
        .json("PUT", "/api/v1/session/locale", json!({ "locale": "fr" }))
        .await;
    assert!(unknown.status.is_client_error(), "{}", unknown.body);
    assert_eq!(office.get("/api/v1/session").await.body["locale"], "nl");

    // The organisation's default is an administrator's. A member is refused on the very path the
    // administrator then uses, so the refusal is not a route that does not exist.
    let refused = member
        .json(
            "PUT",
            "/api/v1/organisation/default-locale",
            json!({ "locale": "nl" }),
        )
        .await;
    assert_eq!(
        (refused.status, error_code(&refused)),
        (StatusCode::FORBIDDEN, "admin_only")
    );
    let set = office
        .json(
            "PUT",
            "/api/v1/organisation/default-locale",
            json!({ "locale": "nl" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["locale"], "nl");
    // Every one of its people now reads it from their session, the member included.
    assert_eq!(
        member.get("/api/v1/session").await.body["default_locale"],
        "nl"
    );

    // An operator chooses their own at the operator address, apart from anybody's in an organisation.
    assert_eq!(
        operator.get("/api/v1/operator/session").await.body["locale"],
        Value::Null
    );
    let mine = operator
        .json(
            "PUT",
            "/api/v1/operator/session/locale",
            json!({ "locale": "en" }),
        )
        .await;
    assert_eq!(mine.status, StatusCode::OK, "{}", mine.body);
    assert_eq!(
        operator.get("/api/v1/operator/session").await.body["locale"],
        "en"
    );
    assert_eq!(office.get("/api/v1/session").await.body["locale"], "nl");

    // Acting as the organisation, the operator has no account in it to choose for, while the
    // organisation's default stays an ordinary change they may make, recorded against them.
    let id = organisation_id(&mut operator, "office.test").await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let own = inside
        .json("PUT", "/api/v1/session/locale", json!({ "locale": "en" }))
        .await;
    assert_eq!(
        (own.status, error_code(&own)),
        (StatusCode::FORBIDDEN, "no_account_in_a_view")
    );
    let viewed = inside.get("/api/v1/session").await;
    assert_eq!(viewed.body["locale"], Value::Null);
    assert_eq!(viewed.body["default_locale"], "nl");
    let changed = inside
        .json(
            "PUT",
            "/api/v1/organisation/default-locale",
            json!({ "locale": null }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(
        office.get("/api/v1/session").await.body["default_locale"],
        Value::Null
    );
    test.finish().await.expect("cleanup");
}

/// **An operator binds an organisation's extension to an IMS public identity; the organisation cannot.**
///
/// The binding decides whose flow a call for the identity runs, so the routes are the operator's. The
/// organisation's own administrator, signed in on its own hostname, is shown to be refused the same
/// request the operator makes, beside the operator's success.
#[tokio::test]
async fn an_operator_binds_an_extension_to_an_ims_identity_and_an_organisation_cannot() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let lines = format!("/api/v1/operator/organisations/{office_id}/ims-lines");

    let refused = office
        .json(
            "PUT",
            &format!("{lines}/201"),
            json!({ "impu": "sip:+15550101@ims.example.test" }),
        )
        .await;
    // Not served on an organisation's hostname at all: the operator console lives at the operator address.
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);

    let bound = operator
        .json(
            "PUT",
            &format!("{lines}/201"),
            json!({ "impu": "<sip:+15550101@IMS.example.test>;user=phone" }),
        )
        .await;
    assert_eq!(bound.status, StatusCode::OK, "{}", bound.body);
    assert_eq!(
        bound.body.clone(),
        json!({ "extension": "201", "impu": "sip:+15550101@ims.example.test", "msisdn": "+15550101",
                "desk_impi": "+15550101@ims.example.test", "desk_impi_derived": true })
    );
    // The desk phone's own private identity rides the same binding.
    let desk = operator
        .json(
            "PUT",
            &format!("{lines}/201"),
            json!({ "impu": "sip:+15550101@ims.example.test", "desk_impi": "15550101-desk@ims.example.test" }),
        )
        .await;
    assert_eq!(desk.status, StatusCode::OK, "{}", desk.body);
    assert_eq!(
        desk.body["desk_impi"],
        json!("15550101-desk@ims.example.test")
    );
    assert_eq!(desk.body["desk_impi_derived"], json!(false));
    let bound = desk;
    let listed = operator.get(&lines).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body, json!([bound.body.clone()]));

    // Not an identity, and not an extension of the organisation: refused, nothing stored.
    let malformed = operator
        .json(
            "PUT",
            &format!("{lines}/202"),
            json!({ "impu": "tel:+15550102" }),
        )
        .await;
    assert_eq!(
        malformed.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        malformed.body
    );
    let missing = operator
        .json(
            "PUT",
            &format!("{lines}/299"),
            json!({ "impu": "sip:+15550109@ims.example.test" }),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    // The same identity on a second extension is somebody else's already.
    let taken = operator
        .json(
            "PUT",
            &format!("{lines}/202"),
            json!({ "impu": "sip:+15550101@ims.example.test" }),
        )
        .await;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);

    let domain = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/ims-domain"),
            json!({ "ims_domain": "ims.example.test" }),
        )
        .await;
    assert_eq!(domain.status, StatusCode::OK, "{}", domain.body);
    assert_eq!(domain.body["ims_domain"], json!("ims.example.test"));
    let pcscf = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/ims-pcscf"),
            json!({ "ims_pcscf": "pcscf.ims.example.test" }),
        )
        .await;
    assert_eq!(pcscf.status, StatusCode::OK, "{}", pcscf.body);
    assert_eq!(pcscf.body["ims_pcscf"], json!("pcscf.ims.example.test"));

    let unbound = operator.delete(&format!("{lines}/201")).await;
    assert_eq!(unbound.status, StatusCode::NO_CONTENT, "{}", unbound.body);
    assert_eq!(operator.get(&lines).await.body, json!([]));
    test.finish().await.expect("cleanup");
}

// ── Microsoft Teams ──────────────────────────────────────────────────────────────────────────────────

/// **An operator gives an organisation its Teams subdomain label, on a deployment that is a Teams SBC and
/// nowhere else; the organisation cannot.**
///
/// A label on a deployment that is no SBC would be a setting that does nothing, so it is refused, beside
/// the same request succeeding on an SBC. A label another organisation holds is refused, beside a different
/// one being taken.
#[tokio::test]
async fn an_operator_gives_an_organisation_a_teams_label_only_on_a_teams_sbc() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut plain_operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let label_path = format!("/api/v1/operator/organisations/{office_id}/teams-label");

    // The deployment as the console reads it: no SBC here.
    let status = plain_operator.get("/api/v1/operator/teams").await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(
        status.body,
        json!({ "enabled": false, "sbc_fqdn": null, "port": 5068 })
    );
    let refused = plain_operator
        .json("PUT", &label_path, json!({ "teams_label": "office" }))
        .await;
    assert_eq!(
        (refused.status, error_code(&refused)),
        (StatusCode::CONFLICT, "teams_not_enabled"),
        "{}",
        refused.body
    );

    let mut operator = plain_operator.as_a_teams_sbc("sbc.example.com");
    let status = operator.get("/api/v1/operator/teams").await;
    assert_eq!(
        status.body,
        json!({ "enabled": true, "sbc_fqdn": "sbc.example.com", "port": 5068 })
    );
    // Not served on an organisation's hostname at all, whoever asks.
    let mut office_at_the_sbc = office.as_a_teams_sbc("sbc.example.com");
    let theirs = office_at_the_sbc
        .json("PUT", &label_path, json!({ "teams_label": "office" }))
        .await;
    assert_eq!(theirs.status, StatusCode::NOT_FOUND, "{}", theirs.body);

    let set = operator
        .json("PUT", &label_path, json!({ "teams_label": " Office " }))
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["teams_label"], json!("office"));
    assert_eq!(
        operator
            .get(&format!("/api/v1/operator/organisations/{office_id}"))
            .await
            .body["teams_label"],
        json!("office")
    );

    // Not a label: refused, nothing changed.
    let invalid = operator
        .json(
            "PUT",
            &label_path,
            json!({ "teams_label": "office.example.com" }),
        )
        .await;
    assert_eq!(
        invalid.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        invalid.body
    );

    // Another organisation is refused the same label, and takes another.
    let (_other, other_id) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let other_path = format!("/api/v1/operator/organisations/{other_id}/teams-label");
    let taken = operator
        .json("PUT", &other_path, json!({ "teams_label": "office" }))
        .await;
    assert_eq!(
        (taken.status, error_code(&taken)),
        (StatusCode::CONFLICT, "conflict"),
        "{}",
        taken.body
    );
    assert!(
        taken.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("another organisation")),
        "{}",
        taken.body
    );
    let own = operator
        .json("PUT", &other_path, json!({ "teams_label": "branch" }))
        .await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);

    // Cleared, and clearing stays possible on a deployment that is no longer an SBC: taking a setting
    // away is never a setting that does nothing.
    let cleared = plain_operator.delete(&other_path).await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(cleared.body["teams_label"], Value::Null);
    let cleared = operator.delete(&label_path).await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(cleared.body["teams_label"], Value::Null);
    test.finish().await.expect("cleanup");
}

/// **An organisation's administrator binds its own extensions to Teams users once the operator has
/// connected it, and a member cannot.**
///
/// Each refusal is beside the same request succeeding: an unconnected organisation is refused, then
/// connected and allowed; a member is refused the path the administrator then uses; an organisation on a
/// deployment that is no SBC is refused, beside the SBC. An operator acting as the organisation may bind
/// and unbind, recorded against them.
///
/// What `GET /teams` and `GET /operator/teams` answer is pinned to `web/src/api/teams.fixture.json`, which
/// the web app's tests read. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn an_administrator_binds_their_own_extensions_to_teams_users_once_connected() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (plain_operator, plain_office) = onboard(&test).await;
    let mut operator = plain_operator.as_a_teams_sbc("sbc.example.com");
    let mut office = plain_office.as_a_teams_sbc("sbc.example.com");
    let office_id = tenant_of(&test, "office.test").await;
    let line_201 = "/api/v1/teams/lines/201";

    let unconnected = office.get("/api/v1/teams").await;
    assert_eq!(unconnected.status, StatusCode::OK, "{}", unconnected.body);
    assert_eq!(
        unconnected.body,
        json!({ "enabled": true, "sbc_fqdn": "sbc.example.com", "port": 5068, "label": null,
                "fqdn": null, "lines": [] })
    );
    let refused = office
        .json("PUT", line_201, json!({ "number": "+15550101" }))
        .await;
    assert_eq!(
        (refused.status, error_code(&refused)),
        (StatusCode::CONFLICT, "teams_not_connected"),
        "{}",
        refused.body
    );

    let connected = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/teams-label"),
            json!({ "teams_label": "office" }),
        )
        .await;
    assert_eq!(connected.status, StatusCode::OK, "{}", connected.body);

    // A member is refused the very request the administrator then makes.
    let mut member = invite_and_join(&mut office, "sam@example.com", "Sam Carter", "member").await;
    let as_member = member
        .json("PUT", line_201, json!({ "number": "+15550101" }))
        .await;
    assert_eq!(
        (as_member.status, error_code(&as_member)),
        (StatusCode::FORBIDDEN, "admin_only"),
        "{}",
        as_member.body
    );
    let read_as_member = member.get("/api/v1/teams").await;
    assert_eq!(
        (read_as_member.status, error_code(&read_as_member)),
        (StatusCode::FORBIDDEN, "admin_only")
    );

    let bound = office
        .json("PUT", line_201, json!({ "number": "+1-555-0101" }))
        .await;
    assert_eq!(bound.status, StatusCode::OK, "{}", bound.body);
    assert_eq!(
        bound.body,
        json!({ "extension": "201", "number": "+15550101" })
    );

    // The same organisation on a deployment that is no SBC: its label is there, and still nothing could
    // reach the line, so the binding is refused.
    let mut office_without = office.at("office.test");
    office_without.router = router(AppState {
        teams: Arc::default(),
        ..office.state.clone()
    });
    office_without.cookie = office.cookie.clone();
    let not_enabled = office_without
        .json(
            "PUT",
            "/api/v1/teams/lines/202",
            json!({ "number": "+15550102" }),
        )
        .await;
    assert_eq!(
        (not_enabled.status, error_code(&not_enabled)),
        (StatusCode::CONFLICT, "teams_not_enabled"),
        "{}",
        not_enabled.body
    );

    // Not an extension, not a number, and a number another extension has.
    let missing = office
        .json(
            "PUT",
            "/api/v1/teams/lines/299",
            json!({ "number": "+15550109" }),
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    let malformed = office
        .json(
            "PUT",
            "/api/v1/teams/lines/202",
            json!({ "number": "15550102" }),
        )
        .await;
    assert_eq!(
        malformed.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        malformed.body
    );
    let taken = office
        .json(
            "PUT",
            "/api/v1/teams/lines/202",
            json!({ "number": "+15550101" }),
        )
        .await;
    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);

    // An operator acting as the organisation may bind and unbind: an ordinary change, recorded against
    // them in the organisation's own log.
    let id = organisation_id(&mut operator, "office.test").await;
    let entered = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let mut inside = entered.as_a_teams_sbc("sbc.example.com");
    let by_operator = inside
        .json(
            "PUT",
            "/api/v1/teams/lines/202",
            json!({ "number": "+15550102" }),
        )
        .await;
    assert_eq!(by_operator.status, StatusCode::OK, "{}", by_operator.body);
    let log = office.get("/api/v1/audit").await;
    assert!(
        log.body.as_array().expect("a log").iter().any(|entry| {
            entry["action"] == "teams_line.bound"
                && entry["subject"] == "202 +15550102"
                && entry["actor_kind"] == "operator"
        }),
        "{}",
        log.body
    );

    let connection = office.get("/api/v1/teams").await;
    assert_eq!(connection.status, StatusCode::OK, "{}", connection.body);
    assert_eq!(
        connection.body,
        json!({ "enabled": true, "sbc_fqdn": "sbc.example.com", "port": 5068, "label": "office",
                "fqdn": "office.sbc.example.com",
                "lines": [{ "extension": "201", "number": "+15550101" },
                          { "extension": "202", "number": "+15550102" }] })
    );
    let deployment = operator.get("/api/v1/operator/teams").await;
    let pinned = json!({ "organisation": connection.body, "operator": deployment.body });
    let expected = format!("{}\n", serde_json::to_string_pretty(&pinned).expect("json"));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/teams.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/teams.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );

    let unbound_by_operator = inside.delete("/api/v1/teams/lines/202").await;
    assert_eq!(
        unbound_by_operator.status,
        StatusCode::NO_CONTENT,
        "{}",
        unbound_by_operator.body
    );
    let unbound = office.delete(line_201).await;
    assert_eq!(unbound.status, StatusCode::NO_CONTENT, "{}", unbound.body);
    let again = office.delete(line_201).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
    assert_eq!(office.get("/api/v1/teams").await.body["lines"], json!([]));
    test.finish().await.expect("cleanup");
}

/// **An IMS subscriber's message-summary subscription is trusted by the S-CSCF's address and is its own
/// mailbox's only; once recorded, the mailbox's changes reach it in its own IMS domain.**
///
/// Every refusal is beside the success it refuses: the same served user from the S-CSCF is answered, from
/// anywhere else is `403`; its own identity as the resource is answered, a colleague's is `403`.
#[tokio::test]
async fn an_ims_subscriber_watches_its_own_mailbox_through_the_s_cscf_and_nothing_else() {
    use siphon_pbx_core::message_waiting;
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    for (extension, impu) in [
        ("201", "sip:+15550101@ims.example.test"),
        ("202", "sip:+15550102@ims.example.test"),
    ] {
        let bound = operator
            .json(
                "PUT",
                &format!("/api/v1/operator/organisations/{office_id}/ims-lines/{extension}"),
                json!({ "impu": impu }),
            )
            .await;
        assert_eq!(bound.status, StatusCode::OK, "{}", bound.body);
    }
    let path = "/internal/message-waiting/ims";
    let ask = |source: &str, resource: &str| {
        json!({
            "source": source,
            "served_user": "sip:+15550101@ims.example.test",
            "resource": resource,
        })
    };

    // No S-CSCF configured: refused whatever it says.
    let mut untrusting = office.with_registration_token("t0ken");
    let refused = untrusting
        .push(
            path,
            Some("t0ken"),
            false,
            ask("192.0.2.30", "sip:+15550101@ims.example.test"),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);

    let mut ingest = office
        .with_registration_token("t0ken")
        .trusting_an_s_cscf_at("192.0.2.30");
    let unauthenticated = ingest
        .push(
            path,
            None,
            false,
            ask("192.0.2.30", "sip:+15550101@ims.example.test"),
        )
        .await;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);

    // ── THE POSITIVE CONTROL: from the S-CSCF, its own identity, as a SIP or a tel URI.
    for resource in ["<sip:+15550101@ims.example.test>", "tel:+15550101"] {
        let answered = ingest
            .push(path, Some("t0ken"), false, ask("192.0.2.30", resource))
            .await;
        assert_eq!(
            answered.status,
            StatusCode::OK,
            "{resource}: {}",
            answered.body
        );
        assert_eq!(answered.body["organisation"], json!(office_id.as_str()));
        assert_eq!(answered.body["extension"], json!("201"));
        assert_eq!(answered.body["realm"], json!("ims.example.test"));
        assert_eq!(
            answered.body["content_type"],
            json!("application/simple-message-summary")
        );
        assert!(
            answered.body["body"]
                .as_str()
                .is_some_and(|body| body.contains("Message-Account: sip:201@ims.example.test")),
            "{}",
            answered.body
        );
    }

    // From anywhere else, or for a colleague's mailbox: refused.
    let stranger = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("203.0.113.66", "sip:+15550101@ims.example.test"),
        )
        .await;
    assert_eq!(stranger.status, StatusCode::FORBIDDEN, "{}", stranger.body);
    let colleague = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("192.0.2.30", "sip:+15550102@ims.example.test"),
        )
        .await;
    assert_eq!(
        colleague.status,
        StatusCode::FORBIDDEN,
        "{}",
        colleague.body
    );
    let unknown = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            json!({
                "source": "192.0.2.30",
                "served_user": "sip:+15550177@ims.example.test",
                "resource": "sip:+15550177@ims.example.test",
            }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);

    // Recorded under the organisation the answer named, though it has no SIP domain at all.
    let stored = ingest
        .push(
            "/internal/message-waiting/subscribed",
            Some("t0ken"),
            false,
            json!({
                "realm": "ims.example.test",
                "organisation": office_id.as_str(),
                "extension": "201",
                "dialog": "ims-7f3a9c",
                "expires_secs": 300,
            }),
        )
        .await;
    assert_eq!(stored.status, StatusCode::NO_CONTENT, "{}", stored.body);
    assert_eq!(
        message_waiting::watching(&test.database, &office_id, "201")
            .await
            .expect("watching"),
        [("ims-7f3a9c".to_owned(), "ims.example.test".to_owned())]
    );
    test.finish().await.expect("cleanup");
}

// ── the voice bot the operator provides ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_operator_sets_the_deployment_voice_bot_and_an_organisation_sees_its_name_and_nothing_else()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let secret = "the-operators-bot-secret";

    assert_eq!(
        operator.get("/api/v1/operator/voice-bot").await.body,
        Value::Null
    );
    let none = office.get("/api/v1/provided-voice-bot").await;
    assert_eq!(none.status, StatusCode::OK, "{}", none.body);
    assert_eq!(none.body, Value::Null);

    // The first time, a secret is required.
    let unsecured = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream" }),
        )
        .await;
    assert_eq!(
        unsecured.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        unsecured.body
    );
    let stored = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream", "secret": secret }),
        )
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.cache_control.as_deref(), Some("no-store"));
    assert_eq!(stored.body["has_secret"], true);
    assert_eq!(stored.body["endpoint_host"], "bot.example.com");
    assert!(stored.body.get("secret").is_none());
    assert!(!stored.body.to_string().contains(secret));
    let read = operator.get("/api/v1/operator/voice-bot").await;
    assert_eq!(read.body["name"], "Receptionist");
    assert!(!read.body.to_string().contains(secret));

    // The organisation sees the name, and that is all: not where it is, not its id, not whether it has a
    // secret. And its own list of bots is untouched, since nothing in it is the organisation's.
    let seen = office.get("/api/v1/provided-voice-bot").await;
    assert_eq!(seen.status, StatusCode::OK, "{}", seen.body);
    assert_eq!(seen.cache_control.as_deref(), Some("no-store"));
    assert_eq!(
        seen.body,
        json!({ "name": "Receptionist", "organisations_may_add_bots": true })
    );
    let own = office.get("/api/v1/voice-bots").await;
    assert_eq!(own.body, json!([]));

    // The setting is the operator's alone: refused on an organisation's hostname, on the very paths the
    // operator used above. The refusal is the one an unknown route gets, so the positive control beside it
    // (the operator's reads and writes above, and the one below) is what makes it mean something.
    assert_eq!(
        office.get("/api/v1/operator/voice-bot").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office
            .json(
                "PUT",
                "/api/v1/operator/voice-bot",
                json!({ "name": "Mine", "endpoint": "wss://elsewhere.example.com/stream", "secret": "an-organisations-guess-at-it" }),
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        office.delete("/api/v1/operator/voice-bot").await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        operator.get("/api/v1/operator/voice-bot").await.body["endpoint"],
        "wss://bot.example.com/stream"
    );
    // And the organisation's read is not the operator's.
    assert_eq!(
        operator.get("/api/v1/provided-voice-bot").await.status,
        StatusCode::NOT_FOUND
    );

    // Changed without a secret, it keeps the one it has.
    let moved = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Front desk", "endpoint": "wss://desk.example.com/stream" }),
        )
        .await;
    assert_eq!(moved.status, StatusCode::OK, "{}", moved.body);
    assert_eq!(moved.body["id"], stored.body["id"]);
    assert_eq!(
        office.get("/api/v1/provided-voice-bot").await.body,
        json!({ "name": "Front desk", "organisations_may_add_bots": true })
    );

    assert_eq!(
        operator.delete("/api/v1/operator/voice-bot").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office.get("/api/v1/provided-voice-bot").await.body,
        Value::Null
    );
    let audit = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    assert!(audit.contains("deployment_voice_bot.set"), "{audit}");
    assert!(audit.contains("deployment_voice_bot.removed"), "{audit}");
    assert!(!audit.contains(secret));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn with_organisation_bots_locked_an_organisation_is_refused_a_bot_of_its_own_and_told_who_decides()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let add = |name: &str| json!({ "name": name, "endpoint": format!("wss://{}.example.com/calls", name.to_lowercase()) });

    let stored = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream", "secret": "the-operators-bot-secret" }),
        )
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.body["organisations_may_add_bots"], true);
    // The positive control: with the setting on, the organisation adds a bot.
    let first = office
        .json("POST", "/api/v1/voice-bots", add("Assistant"))
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);

    // Off, by the operator's session: the same request is refused with its own code naming the setting.
    let locked = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream", "organisations_may_add_bots": false }),
        )
        .await;
    assert_eq!(locked.status, StatusCode::OK, "{}", locked.body);
    assert_eq!(locked.body["organisations_may_add_bots"], false);
    let seen = office.get("/api/v1/provided-voice-bot").await;
    assert_eq!(
        seen.body,
        json!({ "name": "Receptionist", "organisations_may_add_bots": false })
    );
    let refused = office
        .json("POST", "/api/v1/voice-bots", add("Second"))
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(
        refused.body["error"]["code"],
        "organisation_bots_not_allowed"
    );
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("organisations may add their own voice bot"),
        "{}",
        refused.body
    );
    // The organisation's bot stays stored.
    assert_eq!(
        office
            .get("/api/v1/voice-bots")
            .await
            .body
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    // Removing the operator's bot is refused while it is the only one allowed.
    assert_eq!(
        operator.delete("/api/v1/operator/voice-bot").await.status,
        StatusCode::CONFLICT
    );

    // On again, by an operator token with voice-bot:write: the same path, the same result as the session.
    let (token, _) = operator_token(&mut operator, "Provisioning", &["voice-bot:write"]).await;
    let unlocked = operator
        .as_a_program(
            "PUT",
            "/api/v1/operator/voice-bot",
            &token,
            Some(json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream", "organisations_may_add_bots": true })),
        )
        .await;
    assert_eq!(unlocked.status, StatusCode::OK, "{}", unlocked.body);
    assert_eq!(unlocked.body["organisations_may_add_bots"], true);
    let second = office
        .json("POST", "/api/v1/voice-bots", add("Second"))
        .await;
    assert_eq!(second.status, StatusCode::OK, "{}", second.body);
    // And off again by the token, so both ways are proven on it.
    let relocked = operator
        .as_a_program(
            "PUT",
            "/api/v1/operator/voice-bot",
            &token,
            Some(json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream", "organisations_may_add_bots": false })),
        )
        .await;
    assert_eq!(relocked.status, StatusCode::OK, "{}", relocked.body);
    assert_eq!(
        office
            .json("POST", "/api/v1/voice-bots", add("Third"))
            .await
            .status,
        StatusCode::CONFLICT
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_session_of_the_operators_bot_opens_only_with_its_secret_and_an_organisations_only_with_its_own()
 {
    // Session isolation between the operator's bot and an organisation's, both ways, at the route a bot reads
    // its brief on. Every refusal is the single 404, and every refusal has its positive control on the same
    // session.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let (mut other, other_id) =
        onboard_other(&mut operator, "other.test", "them@example.com").await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let runtime_token = "0123456789abcdef0123";
    let mut office = office.running_voice_bots("ws://127.0.0.1:9101/voice", runtime_token);

    let provided_secret = "the-operators-bot-secret";
    let provided = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream", "secret": provided_secret }),
        )
        .await;
    assert_eq!(provided.status, StatusCode::OK, "{}", provided.body);
    let provided_id = provided.body["id"].as_str().expect("id").to_owned();

    let their_secret = "the-other-organisations-secret";
    let theirs = other
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Theirs", "endpoint": "wss://theirs.example.com/stream", "secret": their_secret }),
        )
        .await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    let their_bot = theirs.body["id"].as_str().expect("id").to_owned();
    let our_secret = "the-offices-own-bot-secret";
    let ours = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Ours", "endpoint": "wss://ours.example.com/stream", "secret": our_secret }),
        )
        .await;
    assert_eq!(ours.status, StatusCode::OK, "{}", ours.body);
    let our_bot = ours.body["id"].as_str().expect("id").to_owned();

    // A session of the operator's bot on the office's call, as the live adapter mints one; one of the other
    // organisation's own bot; and one of the office's own bot.
    let _provided_session = open_a_session(&office, "0000000000000011", &office_id, &provided_id);
    let _their_session = open_a_session(&office, "0000000000000012", &other_id, &their_bot);
    let _our_session = open_a_session(&office, "0000000000000013", &office_id, &our_bot);

    // THE POSITIVE CONTROLS FIRST: each session opens with its own bot's secret.
    let its_own = read_session(&mut office, "0000000000000011", provided_secret).await;
    assert_eq!(its_own.status, StatusCode::OK, "{}", its_own.body);
    assert!(
        its_own.body.get("runtime").is_none(),
        "the operator's bot was handed an organisation's providers: {}",
        its_own.body
    );
    assert_eq!(
        read_session(&mut office, "0000000000000012", their_secret)
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        read_session(&mut office, "0000000000000013", our_secret)
            .await
            .status,
        StatusCode::OK
    );

    // The operator's secret opens no organisation's session, theirs or the office's own.
    for token in ["0000000000000012", "0000000000000013"] {
        let crossed = read_session(&mut office, token, provided_secret).await;
        assert_eq!(
            crossed.status,
            StatusCode::NOT_FOUND,
            "the operator's bot secret opened an organisation bot's session {token}: {}",
            crossed.body
        );
    }
    // And no organisation's secret, nor the deployment's voice-runtime token, opens the operator's bot's.
    for credential in [
        their_secret,
        our_secret,
        runtime_token,
        "not-a-secret-of-anything",
    ] {
        let crossed = read_session(&mut office, "0000000000000011", credential).await;
        assert_eq!(
            crossed.status,
            StatusCode::NOT_FOUND,
            "a credential that is not the operator's bot's opened its session: {}",
            crossed.body
        );
    }
    test.finish().await.expect("cleanup");
}

/// A voice session's brief, read as a bot reads it, with `credential`.
async fn read_session(app: &mut App, token: &str, credential: &str) -> Reply {
    app.as_a_bot(&format!("/voice/sessions/{token}"), Some(credential), false)
        .await
}

#[tokio::test]
async fn an_organisation_created_with_the_setting_on_starts_with_an_editable_flow_to_the_operators_bot()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let flows_before = office.get("/api/v1/flows").await.body;

    // Set without the setting: it reads back off, and an organisation created now starts with nothing.
    let stored = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream",
                    "secret": "the-operators-bot-secret" }),
        )
        .await;
    assert_eq!(stored.status, StatusCode::OK, "{}", stored.body);
    assert_eq!(stored.body["default_flow_for_new_organisations"], false);
    let (mut quiet, _) = onboard_other(&mut operator, "quiet.test", "quiet@example.com").await;
    assert_eq!(quiet.get("/api/v1/flows").await.body, json!([]));

    // Turned on, leaving the bot's secret as it is.
    let on = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "wss://bot.example.com/stream",
                    "default_flow_for_new_organisations": true }),
        )
        .await;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(on.body["default_flow_for_new_organisations"], true);
    assert_eq!(
        operator.get("/api/v1/operator/voice-bot").await.body["default_flow_for_new_organisations"],
        true
    );

    // The organisations that already existed are as they were.
    assert_eq!(office.get("/api/v1/flows").await.body, flows_before);
    assert_eq!(quiet.get("/api/v1/flows").await.body, json!([]));

    // The positive control: the next one starts with one published flow claiming its catch-all.
    let (mut fresh, _) = onboard_other(&mut operator, "fresh.test", "fresh@example.com").await;
    let listed = fresh.get("/api/v1/flows").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let flows = listed.body.as_array().expect("a list");
    assert_eq!(flows.len(), 1, "{}", listed.body);
    let flow = &flows[0];
    assert_eq!(flow["name"], "Every call to the voice bot");
    assert_eq!(flow["live_version"], 1);
    assert_eq!(flow["catch_all"], true);
    assert_eq!(flow["numbers"], json!([]));
    assert_eq!(flow["draft_changed"], false);
    let id = flow["id"].as_str().expect("id").to_owned();

    // And it is the organisation's to change like any flow: a new draft publishes as version 2.
    let record = fresh.get(&format!("/api/v1/flows/{id}")).await;
    assert_eq!(record.status, StatusCode::OK, "{}", record.body);
    let mut draft = record.body["draft"].clone();
    draft["name"] = json!("Reception");
    let saved = fresh
        .json(
            "PUT",
            &format!("/api/v1/flows/{id}/draft"),
            json!({ "revision": record.body["revision"], "flow": draft }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    let published = fresh
        .json(
            "POST",
            &format!("/api/v1/flows/{id}/publish"),
            json!({ "revision": saved.body["revision"] }),
        )
        .await;
    assert_eq!(published.status, StatusCode::OK, "{}", published.body);
    assert_eq!(published.body["result"], "published");
    assert_eq!(published.body["version"], 2);

    let audit = operator
        .get("/api/v1/operator/audit")
        .await
        .body
        .to_string();
    assert!(
        audit.contains("deployment_voice_bot.default_flow_for_new_organisations"),
        "{audit}"
    );
    test.finish().await.expect("cleanup");
}

/// What each `context` setting sends, as both consoles read it, pinned to
/// `web/src/api/voice-bot-contexts.fixture.json`: the app's tests read that same file, so the sentences the
/// console prints are the ones this server emits and are written nowhere else. Regenerate with
/// SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn what_each_context_setting_sends_is_served_and_is_the_text_the_console_prints() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let served = office.get("/api/v1/voice-bot-contexts").await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    // The operator address serves the same catalogue for the deployment's bot.
    let at_the_operator = operator.get("/api/v1/operator/voice-bot-contexts").await;
    assert_eq!(
        at_the_operator.status,
        StatusCode::OK,
        "{}",
        at_the_operator.body
    );
    assert_eq!(served.body, at_the_operator.body);
    assert_eq!(
        served.body,
        serde_json::to_value(siphon_pbx_core::call_context::descriptions()).expect("json")
    );
    // A stored bot carries the sentence for its own setting, so a console cannot show the setting alone.
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream", "context": "full" }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    assert_eq!(bot.body["context_sends"], served.body[2]["sends"]);
    let provided = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({
                "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-operators-own-secret", "context": "organisation",
            }),
        )
        .await;
    assert_eq!(provided.status, StatusCode::OK, "{}", provided.body);
    assert_eq!(provided.body["context_sends"], served.body[1]["sends"]);

    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&served.body).expect("json")
    );
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/voice-bot-contexts.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/voice-bot-contexts.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

/// **A bot's `media` setting is set, kept and refused the same way through both consoles' routes**, and
/// what each setting does is served from one catalogue, pinned to `web/src/api/voice-bot-media.fixture.json`
/// so the console prints this server's sentences. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn a_bots_media_setting_is_set_kept_and_refused_through_both_routes() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    // The organisation's bot: defaulted, set, kept when left out, and refused when it is not a setting.
    let bot = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream" }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    assert_eq!(bot.body["media"], "engine_turns");
    let id = bot.body["id"].as_str().expect("id").to_owned();
    let path = format!("/api/v1/voice-bots/{id}");
    let changed = office
        .json(
            "PUT",
            &path,
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream", "media": "bot_turns" }),
        )
        .await;
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(changed.body["media"], "bot_turns");
    let kept = office
        .json(
            "PUT",
            &path,
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream" }),
        )
        .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(
        kept.body["media"], "bot_turns",
        "left out keeps the stored value"
    );
    let refused = office
        .json(
            "PUT",
            &path,
            json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream", "media": "quiet" }),
        )
        .await;
    assert!(
        refused.status.is_client_error(),
        "{}: {}",
        refused.status,
        refused.body
    );
    assert_eq!(
        office.get(&path).await.body["media"],
        "bot_turns",
        "a refusal wrote"
    );

    // The operator's bot: the same three answers.
    let provided = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({
                "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-operators-own-secret", "media": "raw",
            }),
        )
        .await;
    assert_eq!(provided.status, StatusCode::OK, "{}", provided.body);
    assert_eq!(provided.body["media"], "raw");
    let kept = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream" }),
        )
        .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(kept.body["media"], "raw", "left out keeps the stored value");
    let refused = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({ "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream", "media": "quiet" }),
        )
        .await;
    assert!(
        refused.status.is_client_error(),
        "{}: {}",
        refused.status,
        refused.body
    );
    assert_eq!(
        operator.get("/api/v1/operator/voice-bot").await.body["media"],
        "raw",
        "a refusal wrote"
    );

    // The catalogue, the same at both addresses, and carried by each stored bot for its own setting.
    let served = office.get("/api/v1/voice-bot-media").await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let at_the_operator = operator.get("/api/v1/operator/voice-bot-media").await;
    assert_eq!(
        at_the_operator.status,
        StatusCode::OK,
        "{}",
        at_the_operator.body
    );
    assert_eq!(served.body, at_the_operator.body);
    assert_eq!(
        served.body,
        serde_json::to_value(siphon_pbx_core::voice_bot_media::descriptions()).expect("json")
    );
    assert_eq!(kept.body["media_describes"], served.body[2]["describes"]);
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&served.body).expect("json")
    );
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/voice-bot-media.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&fixture, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&fixture).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/voice-bot-media.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

/// **A bot's `audio` is set, kept, cleared and refused by name the same way through both consoles' routes**,
/// and the settings are served from one catalogue, pinned to `web/src/api/voice-bot-audio.fixture.json` so
/// the console offers what this server checks. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
#[tokio::test]
async fn a_bots_audio_is_set_kept_cleared_and_refused_by_name_through_both_routes() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    let created = office
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream",
                "media": "bot_turns", "audio": { "echo_cancellation": false },
            }),
        )
        .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    assert_eq!(created.body["audio"], json!({ "echo_cancellation": false }));
    let id = created.body["id"].as_str().expect("id").to_owned();
    let path = format!("/api/v1/voice-bots/{id}");
    let body = |audio: Option<serde_json::Value>| {
        let mut body = json!({ "name": "Assistant", "endpoint": "ws://127.0.0.1:9001/stream" });
        if let Some(audio) = audio {
            body["audio"] = audio;
        }
        body
    };
    let kept = office.json("PUT", &path, body(None)).await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert_eq!(
        kept.body["audio"],
        json!({ "echo_cancellation": false }),
        "left out keeps the stored settings"
    );
    // Refused with 400, the setting named and what it takes, and nothing written; for a value out of range,
    // a key the engine does not name and a null alike.
    for (audio, field) in [
        (json!({ "ws_sample_rate": 44100 }), "ws_sample_rate"),
        (json!({ "received_from": true }), "received_from"),
        (json!({ "echo_cancellation": null }), "echo_cancellation"),
    ] {
        let refused = office.json("PUT", &path, body(Some(audio.clone()))).await;
        assert_eq!(
            refused.status,
            StatusCode::BAD_REQUEST,
            "{audio}: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "invalid_audio_setting");
        assert_eq!(refused.body["error"]["field"], field, "{}", refused.body);
        assert!(
            refused.body["error"]["allowed"]
                .as_str()
                .is_some_and(|allowed| !allowed.is_empty()),
            "{}",
            refused.body
        );
    }
    assert_eq!(
        office.get(&path).await.body["audio"],
        json!({ "echo_cancellation": false }),
        "a refusal wrote"
    );
    let cleared = office.json("PUT", &path, body(Some(json!({})))).await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert_eq!(cleared.body["audio"], json!({}), "`{{}}` clears");

    // The operator's bot: the same answers.
    let provided = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            json!({
                "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream",
                "secret": "the-operators-own-secret", "audio": { "ws_vad_hangover_ms": 300 },
            }),
        )
        .await;
    assert_eq!(provided.status, StatusCode::OK, "{}", provided.body);
    assert_eq!(provided.body["audio"], json!({ "ws_vad_hangover_ms": 300 }));
    let at_the_operator = |audio: Option<serde_json::Value>| {
        let mut body = json!({ "name": "Receptionist", "endpoint": "ws://127.0.0.1:9001/stream" });
        if let Some(audio) = audio {
            body["audio"] = audio;
        }
        body
    };
    let kept = operator
        .json("PUT", "/api/v1/operator/voice-bot", at_the_operator(None))
        .await;
    assert_eq!(kept.body["audio"], json!({ "ws_vad_hangover_ms": 300 }));
    let refused = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            at_the_operator(Some(json!({ "ws_vad_hangover_ms": 5000 }))),
        )
        .await;
    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(refused.body["error"]["field"], "ws_vad_hangover_ms");
    let cleared = operator
        .json(
            "PUT",
            "/api/v1/operator/voice-bot",
            at_the_operator(Some(json!({}))),
        )
        .await;
    assert_eq!(cleared.body["audio"], json!({}));

    // The catalogue, the same at both addresses.
    let served = office.get("/api/v1/voice-bot-audio").await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let at_the_operator = operator.get("/api/v1/operator/voice-bot-audio").await;
    assert_eq!(
        at_the_operator.status,
        StatusCode::OK,
        "{}",
        at_the_operator.body
    );
    assert_eq!(served.body, at_the_operator.body);
    assert_eq!(
        served.body,
        serde_json::to_value(siphon_pbx_core::voice_bot_audio::catalogue()).expect("json")
    );
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&served.body).expect("json")
    );
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/voice-bot-audio.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&fixture, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&fixture).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/voice-bot-audio.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

/// **A third-party REGISTER from the S-CSCF shows the organisation and the operator which devices of an IMS
/// line are registered; from anywhere else it is refused and changes nothing.**
///
/// The mobile and the desk phone register under the line's one public identity; the user's REGISTER in
/// the body says which device it is and over which access. `Expires: 0` ends the registration of both.
#[tokio::test]
async fn an_s_cscfs_third_party_register_shows_the_lines_devices_and_a_strangers_changes_nothing() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let bound = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/ims-lines/201"),
            json!({ "impu": "sip:+15550101@ims.example.test" }),
        )
        .await;
    assert_eq!(bound.status, StatusCode::OK, "{}", bound.body);
    let path = "/internal/ims-registrations";
    let user_register = |contact: &str, identity: &str, access: &str| {
        format!(
            "REGISTER sip:ims.example.test SIP/2.0\r\n\
             From: <sip:+15550101@ims.example.test>;tag=1\r\n\
             To: <sip:+15550101@ims.example.test>\r\n\
             Contact: {contact}\r\n\
             Authorization: Digest username=\"{identity}\", realm=\"ims.example.test\"\r\n\
             {access}Content-Length: 0\r\n\r\n"
        )
    };
    let mobile = user_register(
        "<sip:001010000000001@192.0.2.10:6886>;+sip.instance=\"<urn:gsma:imei:35-209900-176148-1>\"",
        "001010000000001@ims.example.test",
        "P-Access-Network-Info: 3GPP-E-UTRAN-FDD; utran-cell-id-3gpp=0010100010019B01\r\n",
    );
    let desk = user_register(
        "<sip:+15550101@198.51.100.7:5061;transport=tls>;+sip.instance=\"<urn:uuid:desk>\"",
        "+15550101@ims.example.test",
        "",
    );
    // A handset without an ISIM registers an identity made from its IMSI; the line's identity is in the
    // implicit registration set the S-CSCF lists beside it.
    let push = |source: &str, expires: &str, body: Option<&str>| {
        json!({
            "source": source,
            "to": "<sip:001010000000001@ims.example.test>",
            "associated": "<sip:001010000000001@ims.example.test>, <sip:+15550101@ims.example.test>, <tel:+15550101>",
            "expires": expires,
            "body": body,
        })
    };
    let registrations = "/api/v1/extensions/ims-registrations";
    let operator_view = format!("/api/v1/operator/organisations/{office_id}/ims-registrations");
    let mut office = office;

    let mut ingest = office
        .with_registration_token("t0ken")
        .trusting_an_s_cscf_at("192.0.2.30");
    let unauthenticated = ingest
        .push(path, None, false, push("192.0.2.30", "3600", Some(&mobile)))
        .await;
    assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);

    // From a source that is not the S-CSCF: refused, and nothing shows.
    let stranger = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            push("203.0.113.66", "3600", Some(&mobile)),
        )
        .await;
    assert_eq!(stranger.status, StatusCode::FORBIDDEN, "{}", stranger.body);
    let shown = office.get(registrations).await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
    assert_eq!(shown.body[0]["extension"], json!("201"));
    assert_eq!(shown.body[0]["registered"], json!(false));
    assert_eq!(shown.body[0]["devices"], json!([]));

    // ── THE POSITIVE CONTROL: the same from the S-CSCF, for the mobile and then the desk phone.
    for body in [&mobile, &desk] {
        let answered = ingest
            .push(
                path,
                Some("t0ken"),
                false,
                push("192.0.2.30", "3600", Some(body)),
            )
            .await;
        assert_eq!(answered.status, StatusCode::OK, "{}", answered.body);
        assert_eq!(answered.body["organisation"], json!(office_id.as_str()));
        assert_eq!(answered.body["extension"], json!("201"));
    }
    let shown = office.get(registrations).await;
    assert_eq!(shown.body[0]["registered"], json!(true), "{}", shown.body);
    let devices = shown.body[0]["devices"]
        .as_array()
        .expect("devices")
        .clone();
    assert_eq!(devices.len(), 2, "{}", shown.body);
    let by_kind = |kind: &str| {
        devices
            .iter()
            .find(|device| device["kind"] == json!(kind))
            .unwrap_or_else(|| panic!("no {kind} in {devices:?}"))
            .clone()
    };
    assert_eq!(by_kind("mobile")["state"], json!("registered"));
    assert_eq!(by_kind("mobile")["access"], json!("3GPP-E-UTRAN-FDD"));
    assert_eq!(
        by_kind("mobile")["device"],
        json!("urn:gsma:imei:35-209900-176148-1")
    );
    assert_eq!(by_kind("desk")["state"], json!("registered"));
    assert_eq!(by_kind("desk")["access"], Value::Null);
    // No private identity leaves the server: the kind is what the console needs.
    assert!(by_kind("mobile").get("private_identity").is_none());

    // The operator reads the same, read-only.
    let operated = operator.get(&operator_view).await;
    assert_eq!(operated.status, StatusCode::OK, "{}", operated.body);
    assert_eq!(operated.body, shown.body);

    // An identity nobody has bound, alone or with a set that names no line either, is not this PBX's.
    for associated in [
        Value::Null,
        json!("<sip:001010000000177@ims.example.test>, <tel:+15550177>"),
    ] {
        let unknown = ingest
            .push(
                path,
                Some("t0ken"),
                false,
                json!({
                    "source": "192.0.2.30",
                    "to": "<sip:+15550177@ims.example.test>",
                    "associated": associated,
                    "expires": "3600",
                    "body": mobile,
                }),
            )
            .await;
        assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
    }
    // Without an Expires it is no third-party REGISTER.
    let malformed = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            json!({ "source": "192.0.2.30", "to": "<sip:+15550101@ims.example.test>" }),
        )
        .await;
    assert_eq!(
        malformed.status,
        StatusCode::BAD_REQUEST,
        "{}",
        malformed.body
    );

    // A stranger's Expires 0 changes nothing; the S-CSCF's ends the registration of both devices.
    let refused = ingest
        .push(path, Some("t0ken"), false, push("203.0.113.66", "0", None))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(
        office.get(registrations).await.body[0]["registered"],
        json!(true)
    );
    let ended = ingest
        .push(path, Some("t0ken"), false, push("192.0.2.30", "0", None))
        .await;
    assert_eq!(ended.status, StatusCode::OK, "{}", ended.body);
    let shown = office.get(registrations).await;
    assert_eq!(shown.body[0]["registered"], json!(false), "{}", shown.body);
    assert!(
        shown.body[0]["devices"]
            .as_array()
            .expect("devices")
            .iter()
            .all(|device| device["state"] == json!("deregistered")),
        "{}",
        shown.body
    );
    test.finish().await.expect("cleanup");
}

// ── operator tokens ──────────────────────────────────────────────────────────────────────────────────────

/// An operator token issued at the console by `operator`'s session with `scopes`: the token and its id.
async fn operator_token(operator: &mut App, name: &str, scopes: &[&str]) -> (String, String) {
    let issued = operator
        .json(
            "POST",
            "/api/v1/operator/tokens",
            json!({ "name": name, "scopes": scopes }),
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    (
        issued.body["token"].as_str().expect("token").to_owned(),
        issued.body["id"].as_str().expect("id").to_owned(),
    )
}

/// Every scope an operator token can carry.
const EVERY_OPERATOR_SCOPE: [&str; 3] = [
    "organisations:read",
    "organisations:write",
    "voice-bot:write",
];

/// The operator audit log's entries for `action`, newest first.
async fn operator_audit(operator: &mut App, action: &str) -> Vec<Value> {
    let log = operator.get("/api/v1/operator/audit?limit=500").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    log.body
        .as_array()
        .expect("entries")
        .iter()
        .filter(|entry| entry["action"] == action)
        .cloned()
        .collect()
}

#[tokio::test]
async fn an_operator_issues_lists_and_revokes_operator_tokens_at_the_console() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    let issued = operator
        .json(
            "POST",
            "/api/v1/operator/tokens",
            json!({ "name": "Provisioning", "scopes": ["organisations:write", "organisations:read"], "expires_in_days": 30 }),
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    assert_eq!(issued.cache_control.as_deref(), Some("no-store"));
    let token = issued.body["token"].as_str().expect("token").to_owned();
    assert!(token.starts_with("spbx_op_"), "{token}");
    assert_eq!(
        issued.body["scopes"],
        json!(["organisations:read", "organisations:write"])
    );
    assert_eq!(issued.body["created_by"], "Robin Hale");
    assert_eq!(issued.body["revoked_at"], Value::Null);
    let id = issued.body["id"].as_str().expect("id").to_owned();

    // A scope nothing has a model for is refused rather than stored; so is an organisation token's.
    for refused in ["numbers:write", "flows:read"] {
        let answer = operator
            .json(
                "POST",
                "/api/v1/operator/tokens",
                json!({ "name": refused, "scopes": [refused] }),
            )
            .await;
        assert!(
            answer.status.is_client_error(),
            "{refused}: {}",
            answer.body
        );
    }

    // Listed by its last characters, never with the token.
    let listed = operator.get("/api/v1/operator/tokens").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(listed.body.as_array().expect("tokens").len(), 1);
    assert_eq!(listed.body[0]["hint"], token[token.len() - 4..]);
    assert!(!listed.body.to_string().contains(&token["spbx_op_".len()..]));

    // An organisation's hostname has no operator tokens; the operator address listing them just above is what
    // makes this 404 a refusal and not a route that is missing everywhere.
    assert_eq!(
        office.get("/api/v1/operator/tokens").await.status,
        StatusCode::NOT_FOUND
    );

    // The token itself cannot issue another, list them or revoke one; the session beside it does all three.
    for (method, path, body) in [
        (
            "POST",
            "/api/v1/operator/tokens".to_owned(),
            Some(json!({ "name": "Minted", "scopes": ["organisations:read"] })),
        ),
        ("GET", "/api/v1/operator/tokens".to_owned(), None),
        ("DELETE", format!("/api/v1/operator/tokens/{id}"), None),
    ] {
        let refused = operator.as_a_program(method, &path, &token, body).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{method} {path}: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "session_only");
    }

    // Revoked, it stays listed as revoked, and is used no more.
    assert_eq!(
        operator
            .delete(&format!("/api/v1/operator/tokens/{id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        operator
            .delete(&format!("/api/v1/operator/tokens/{id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let listed = operator.get("/api/v1/operator/tokens").await;
    assert!(listed.body[0]["revoked_at"].is_string(), "{}", listed.body);
    // The name is free again once its token is revoked.
    let again = operator_token(&mut operator, "Provisioning", &["organisations:read"]).await;
    assert_ne!(again.1, id);

    for action in ["operator_token.issued", "operator_token.revoked"] {
        let entries = operator_audit(&mut operator, action).await;
        assert!(
            entries
                .iter()
                .any(|entry| entry["subject"] == "Provisioning" && entry["actor"] == "Robin Hale"),
            "{action}: {entries:?}"
        );
    }

    // What the console reads a token as, kept for the web client's own tests to read.
    let mut shown = issued.body.clone();
    for (field, placeholder) in [
        ("id", json!("00000000-0000-4000-8000-0000000000a1")),
        ("operator_id", json!("00000000-0000-4000-8000-0000000000a2")),
        (
            "token",
            json!(format!("spbx_op_{}", "0".repeat(60) + "c0de")),
        ),
        ("hint", json!("c0de")),
        ("created_at", json!("2026-10-01T09:00:00Z")),
        ("expires_at", json!("2026-10-31T09:00:00Z")),
    ] {
        shown[field] = placeholder;
    }
    let expected = format!("{}\n", serde_json::to_string_pretty(&shown).expect("json"));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/operator-token.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/operator-token.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_token_acts_as_its_operator_and_is_answered_as_the_console_is() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let (token, _) = operator_token(
        &mut operator,
        "Provisioning",
        &["organisations:read", "organisations:write"],
    )
    .await;

    // The same answer as the console's, byte for byte.
    let by_session = operator.get("/api/v1/operator/organisations").await;
    let by_token = operator
        .as_a_program("GET", "/api/v1/operator/organisations", &token, None)
        .await;
    assert_eq!(by_session.status, StatusCode::OK);
    assert_eq!(by_token.status, StatusCode::OK, "{}", by_token.body);
    assert_eq!(by_token.body, by_session.body);

    // A change, with no X-Requested-With and no cookie: what a program sends.
    let created = operator
        .as_a_program(
            "POST",
            "/api/v1/operator/organisations",
            &token,
            Some(json!({ "name": "Example Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() })),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let id = created.body["id"].as_str().expect("id").to_owned();
    let hostname = operator
        .as_a_program(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/hostnames"),
            &token,
            Some(json!({ "hostname": "branch.test" })),
        )
        .await;
    assert_eq!(hostname.status, StatusCode::CREATED, "{}", hostname.body);
    let invited = operator
        .as_a_program(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/invite"),
            &token,
            Some(json!({ "email": "branch@example.com" })),
        )
        .await;
    assert_eq!(invited.status, StatusCode::CREATED, "{}", invited.body);
    assert!(
        invited.body["link"]
            .as_str()
            .is_some_and(|link| link.contains("invite="))
    );

    // Recorded against the operator the token acts as and the token, in the organisation's own log too.
    for (action, subject) in [
        ("organisation.created", "Example Branch"),
        ("hostname.added", "branch.test"),
    ] {
        let entries = operator_audit(&mut operator, action).await;
        let entry = entries
            .iter()
            .find(|entry| entry["subject"] == subject)
            .unwrap_or_else(|| panic!("no {action} for {subject}: {entries:?}"));
        assert_eq!(entry["actor_kind"], "operator");
        assert_eq!(entry["actor"], "Robin Hale");
        assert_eq!(entry["token"], "Provisioning");
        assert_eq!(entry["organisation_id"], json!(id));
    }
    // The control: a change made in the session names no token.
    let in_session = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{id}/sip-domain"),
            json!({ "sip_domain": "branch.example.com" }),
        )
        .await;
    assert_eq!(in_session.status, StatusCode::OK, "{}", in_session.body);
    let entries = operator_audit(&mut operator, "sip_domain.set").await;
    assert_eq!(entries[0]["token"], Value::Null, "{entries:?}");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_token_without_the_scope_a_route_needs_is_refused_and_the_refusal_recorded() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let (reader, _) = operator_token(&mut operator, "Reader", &["organisations:read"]).await;
    let (writer, _) = operator_token(&mut operator, "Writer", &["organisations:write"]).await;
    let body = json!({ "name": "Example Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() });

    let refused = operator
        .as_a_program(
            "POST",
            "/api/v1/operator/organisations",
            &reader,
            Some(body.clone()),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "missing_scope");
    // Nothing was made.
    assert!(
        !operator
            .get("/api/v1/operator/organisations")
            .await
            .body
            .to_string()
            .contains("Example Branch")
    );
    // The same request with the scope succeeds, which is what makes the refusal about the scope.
    let created = operator
        .as_a_program(
            "POST",
            "/api/v1/operator/organisations",
            &writer,
            Some(body),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    // And write does not imply read: each scope is its own.
    let unread = operator
        .as_a_program("GET", "/api/v1/operator/organisations", &writer, None)
        .await;
    assert_eq!(unread.status, StatusCode::FORBIDDEN, "{}", unread.body);
    let read = operator
        .as_a_program("GET", "/api/v1/operator/organisations", &reader, None)
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);

    let entries = operator_audit(&mut operator, "operator_token.refused").await;
    let subjects: Vec<&str> = entries
        .iter()
        .map(|entry| entry["subject"].as_str().unwrap_or_default())
        .collect();
    assert!(
        subjects.contains(&"POST /operator/organisations: needs organisations:write"),
        "{subjects:?}"
    );
    assert!(
        subjects.contains(&"GET /operator/organisations: needs organisations:read"),
        "{subjects:?}"
    );
    assert!(
        entries
            .iter()
            .all(|entry| entry["actor"] == "Robin Hale" && entry["token"].is_string()),
        "{entries:?}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_revoked_an_expired_or_an_unknown_operator_token_is_answered_401() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let (working, _) = operator_token(&mut operator, "Working", &["organisations:read"]).await;
    let (revoked, revoked_id) =
        operator_token(&mut operator, "Revoked", &["organisations:read"]).await;
    let (expired, expired_id) =
        operator_token(&mut operator, "Expired", &["organisations:read"]).await;
    let path = "/api/v1/operator/organisations";

    // Each worked before, on the very path it is refused on below.
    for token in [&working, &revoked, &expired] {
        assert_eq!(
            operator.as_a_program("GET", path, token, None).await.status,
            StatusCode::OK
        );
    }
    assert_eq!(
        operator
            .delete(&format!("/api/v1/operator/tokens/{revoked_id}"))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    test.database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE operator_tokens SET expires_at = now() - interval '1 minute' WHERE id = $1::text::uuid",
            &[&expired_id],
        )
        .await
        .expect("expire");

    let unknown = format!("spbx_op_{}", "0".repeat(64));
    for (label, token) in [
        ("revoked", revoked.as_str()),
        ("expired", expired.as_str()),
        ("unknown", unknown.as_str()),
        ("an organisation token's shape", "spbx_00ff"),
    ] {
        let answer = operator.as_a_program("GET", path, token, None).await;
        assert_eq!(
            answer.status,
            StatusCode::UNAUTHORIZED,
            "{label}: {}",
            answer.body
        );
        assert_eq!(answer.body["error"]["code"], "invalid_token", "{label}");
    }
    // A header that is not one bearer credential is no token either, and never falls back to the cookie.
    let mut malformed = operator
        .builder("GET", path)
        .header(header::AUTHORIZATION, "Basic c3BieF9vcF8=")
        .body(Body::empty())
        .unwrap();
    malformed.headers_mut().remove(header::ORIGIN);
    assert_eq!(
        operator.send(malformed).await.status,
        StatusCode::UNAUTHORIZED
    );
    // The working one still works, alongside.
    assert_eq!(
        operator
            .as_a_program("GET", path, &working, None)
            .await
            .status,
        StatusCode::OK
    );

    // The revoked and the expired one are recorded as theirs; the unknown one is nobody's to record against.
    let subjects: Vec<(String, String)> = operator_audit(&mut operator, "operator_token.refused")
        .await
        .iter()
        .map(|entry| {
            (
                entry["token"].as_str().unwrap_or_default().to_owned(),
                entry["subject"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    assert!(
        subjects.contains(&(
            "Revoked".to_owned(),
            "GET /operator/organisations: revoked".to_owned()
        )),
        "{subjects:?}"
    );
    assert!(
        subjects.contains(&(
            "Expired".to_owned(),
            "GET /operator/organisations: expired".to_owned()
        )),
        "{subjects:?}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn every_operator_route_answers_a_token_as_its_entry_in_the_table_says() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let (every, _) = operator_token(&mut operator, "Every scope", &EVERY_OPERATOR_SCOPE).await;
    let mut alone = std::collections::HashMap::new();
    let mut without = std::collections::HashMap::new();
    for scope in EVERY_OPERATOR_SCOPE {
        alone.insert(
            scope,
            operator_token(&mut operator, &format!("Only {scope}"), &[scope])
                .await
                .0,
        );
        let others: Vec<&str> = EVERY_OPERATOR_SCOPE
            .into_iter()
            .filter(|other| *other != scope)
            .collect();
        without.insert(
            scope,
            operator_token(&mut operator, &format!("All but {scope}"), &others)
                .await
                .0,
        );
    }
    // A body every JSON route refuses for its unknown field, so walking a write route changes nothing.
    let refused_body = json!({ "walked_by_a_test": true });
    let concrete = |path: &str| {
        format!("/api/v1{path}")
            .replace("{id}", &office_id)
            .replace("{hostname}", "nothing.test")
            .replace("{extension}", "999")
            .replace("{external_ref}", "WALK-REF")
            .replace("{kind}", "logo")
            .replace("{name}", "calls")
            .replace("{address}", "192.0.2.1")
    };
    // Reached its handler: neither the token refusals, nor 401, nor the answer an unmounted route gets.
    let reached = |reply: &Reply| {
        reply.status != StatusCode::UNAUTHORIZED
            && !matches!(
                reply.body["error"]["code"].as_str(),
                Some("session_only" | "missing_scope" | "invalid_token")
            )
            && reply.body["error"]["message"] != "no such endpoint"
    };
    let mut walked = 0;
    for route in siphon_pbx_api::OPERATOR_ROUTES {
        let path = concrete(route.path);
        let body = (!matches!(route.method, "GET" | "DELETE")).then(|| refused_body.clone());
        match route.access {
            siphon_pbx_api::OperatorAccess::Open => continue,
            siphon_pbx_api::OperatorAccess::Session => {
                let refused = operator
                    .as_a_program(route.method, &path, &every, body.clone())
                    .await;
                assert_eq!(
                    (refused.status, refused.body["error"]["code"].clone()),
                    (StatusCode::FORBIDDEN, json!("session_only")),
                    "{} {path}: {}",
                    route.method,
                    refused.body
                );
            }
            siphon_pbx_api::OperatorAccess::Token(scope) => {
                let name = scope.as_str();
                let refused = operator
                    .as_a_program(route.method, &path, &without[name], body.clone())
                    .await;
                assert_eq!(
                    (refused.status, refused.body["error"]["code"].clone()),
                    (StatusCode::FORBIDDEN, json!("missing_scope")),
                    "{} {path} without {name}: {}",
                    route.method,
                    refused.body
                );
                let allowed = operator
                    .as_a_program(route.method, &path, &alone[name], body.clone())
                    .await;
                assert!(
                    reached(&allowed),
                    "{} {path} with {name} alone: {} {}",
                    route.method,
                    allowed.status,
                    allowed.body
                );
            }
        }
        // The control on the same path: the console's session reaches the handler.
        let request = match &body {
            Some(body) => operator
                .builder(route.method, &path)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => operator.builder(route.method, &path).body(Body::empty()),
        }
        .unwrap();
        let cookie = operator.cookie.clone();
        let control = operator.send(request).await;
        operator.cookie = cookie;
        assert!(
            reached(&control),
            "{} {path} in a session: {} {}",
            route.method,
            control.status,
            control.body
        );
        walked += 1;
    }
    assert!(walked > 50, "walked only {walked} routes");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_token_cannot_enter_an_organisation_read_its_calls_or_set_its_secrets() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let (token, _) = operator_token(&mut operator, "Every scope", &EVERY_OPERATOR_SCOPE).await;

    // Entering the organisation to act as it: refused to the token, made by the session on the same path.
    let view = format!("/api/v1/operator/organisations/{office_id}/view");
    let refused = operator.as_a_program("POST", &view, &token, None).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "session_only");
    assert_eq!(operator.post(&view).await.status, StatusCode::CREATED);

    // A token beside a valid session cookie is still the token's request: the cookie is never consulted.
    let mut both = operator
        .builder("POST", &view)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    assert!(both.headers().contains_key(header::COOKIE));
    both.headers_mut().remove(header::ORIGIN);
    let cookie = operator.cookie.clone();
    let both = operator.send(both).await;
    operator.cookie = cookie;
    assert_eq!(both.status, StatusCode::FORBIDDEN, "{}", both.body);
    assert_eq!(both.body["error"]["code"], "session_only");

    // On the organisation's own hostname a token is nobody: its calls, its secrets and its tokens are its
    // administrator's, who reaches each of them on the same paths.
    let mut program = operator.at("office.test");
    for (method, path, body) in [
        ("GET", "/api/v1/calls", None),
        ("GET", "/api/v1/mailboxes", None),
        (
            "POST",
            "/api/v1/tokens",
            Some(json!({ "name": "Flow builder", "scopes": ["flows:read"] })),
        ),
        (
            "PUT",
            "/api/v1/transcriber",
            Some(
                json!({ "endpoint": "wss://transcriber.example.com/stream", "secret": "s3cret-value-for-tests" }),
            ),
        ),
    ] {
        let answer = program
            .as_a_program(method, path, &token, body.clone())
            .await;
        assert_eq!(
            answer.status,
            StatusCode::UNAUTHORIZED,
            "{method} {path}: {}",
            answer.body
        );
        let control = match body {
            Some(body) => office.json(method, path, body).await,
            None => office.get(path).await,
        };
        assert!(
            control.status.is_success(),
            "{method} {path} as the administrator: {} {}",
            control.status,
            control.body
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_request_needs_no_requested_with_header_unless_a_cookie_or_an_origin_rides_with_it()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let (token, _) = operator_token(&mut operator, "Provisioning", &["organisations:write"]).await;
    let path = "/api/v1/operator/organisations";
    let body = |name: &str| {
        json!({ "name": name, "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() })
            .to_string()
    };
    let request = |extra: &[(header::HeaderName, String)], requested_with: bool, name: &str| {
        let mut builder = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::HOST, "pbx.test")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        for (header_name, value) in extra {
            builder = builder.header(header_name, value);
        }
        if requested_with {
            builder = builder.header(REQUESTED_WITH, REQUESTED_WITH_VALUE);
        }
        builder.body(Body::from(body(name))).unwrap()
    };
    let cookie = operator.cookie.clone().expect("the operator's cookie");

    // A program: no cookie, no Origin, no X-Requested-With.
    let plain = operator.send(request(&[], false, "Program")).await;
    assert_eq!(plain.status, StatusCode::CREATED, "{}", plain.body);

    // With a cookie beside it, the request is something a browser could have sent, and needs the header.
    let with_cookie = operator
        .send(request(
            &[(header::COOKIE, cookie.clone())],
            false,
            "Cookie",
        ))
        .await;
    assert_eq!(
        with_cookie.status,
        StatusCode::FORBIDDEN,
        "{}",
        with_cookie.body
    );
    assert_eq!(with_cookie.body["error"]["code"], "forbidden");
    let with_cookie_marked = operator
        .send(request(
            &[(header::COOKIE, cookie.clone())],
            true,
            "Cookie marked",
        ))
        .await;
    assert_eq!(
        with_cookie_marked.status,
        StatusCode::CREATED,
        "{}",
        with_cookie_marked.body
    );

    // With an Origin it is a browser's, which no token is for, header or not.
    let origin = (header::ORIGIN, "https://attacker.test".to_owned());
    let from_page = operator
        .send(request(std::slice::from_ref(&origin), false, "Origin"))
        .await;
    assert_eq!(
        from_page.status,
        StatusCode::FORBIDDEN,
        "{}",
        from_page.body
    );
    assert_eq!(from_page.body["error"]["code"], "forbidden");
    let from_page_marked = operator
        .send(request(&[origin], true, "Origin marked"))
        .await;
    assert_eq!(
        from_page_marked.status,
        StatusCode::FORBIDDEN,
        "{}",
        from_page_marked.body
    );
    assert_eq!(
        from_page_marked.body["error"]["code"],
        "token_from_a_browser"
    );

    // The gate itself still stands for a session: the same change without the header is refused.
    let mut session_only = operator
        .builder("POST", path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body("Session")))
        .unwrap();
    session_only.headers_mut().remove(REQUESTED_WITH);
    assert_eq!(
        operator.send(session_only).await.status,
        StatusCode::FORBIDDEN
    );
    test.finish().await.expect("cleanup");
}

// ── provisioning by external reference ───────────────────────────────────────────────────────────────────

/// The body a provisioning system sends to make sure an organisation exists, everything in one request.
fn branch_body(name: &str, hostname: &str) -> Value {
    json!({
        "name": name,
        "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(),
        "hostname": hostname,
        "sip_domain": hostname,
        "ims_domain": "ims.example.com",
        "invite": { "email": "branch@example.com", "locale": "nl" },
    })
}

/// How many organisations the operator sees.
async fn organisation_count(operator: &mut App) -> usize {
    operator
        .get("/api/v1/operator/organisations")
        .await
        .body
        .as_array()
        .expect("organisations")
        .len()
}

#[tokio::test]
async fn an_organisation_is_provisioned_by_reference_once_with_everything_in_one_request() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let (token, _) = operator_token(
        &mut operator,
        "Provisioning",
        &["organisations:read", "organisations:write"],
    )
    .await;
    let path = "/api/v1/operator/organisations/by-ref/CUST-0100";

    let created = operator
        .as_a_program(
            "PUT",
            path,
            &token,
            Some(branch_body("Example Branch", "branch.test")),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.cache_control.as_deref(), Some("no-store"));
    let id = created.body["id"].as_str().expect("id").to_owned();
    assert_eq!(created.body["external_ref"], "CUST-0100");
    assert_eq!(created.body["hostnames"], json!(["branch.test"]));
    assert_eq!(created.body["sip_domain"], "branch.test");
    assert_eq!(created.body["ims_domain"], "ims.example.com");
    assert_eq!(created.body["open_invite"]["email"], "branch@example.com");
    let link = created.body["invitation"]["link"]
        .as_str()
        .expect("the invite's link, this once")
        .to_owned();
    assert!(
        link.starts_with("http://branch.test/setup?invite="),
        "{link}"
    );

    // Again, with a body that says something else: the same organisation, unchanged, and no invite at all,
    // neither shown again nor issued again.
    let replayed = operator
        .as_a_program(
            "PUT",
            path,
            &token,
            Some(branch_body("Renamed Branch", "elsewhere.test")),
        )
        .await;
    assert_eq!(replayed.status, StatusCode::OK, "{}", replayed.body);
    assert_eq!(replayed.body["id"], json!(id));
    assert_eq!(replayed.body["name"], "Example Branch");
    assert_eq!(replayed.body["hostnames"], json!(["branch.test"]));
    assert!(
        replayed.body.get("invitation").is_none(),
        "{}",
        replayed.body
    );
    assert!(!replayed.body.to_string().contains(&invite_token(&link)));
    let issued: Vec<Value> = operator_audit(&mut operator, "invite.issued")
        .await
        .into_iter()
        .filter(|entry| entry["organisation_id"] == json!(id))
        .collect();
    assert_eq!(issued.len(), 1, "{issued:?}");
    assert_eq!(issued[0]["token"], "Provisioning");

    // Found by its reference, read as a reference is read; nothing for one nobody has.
    let found = operator
        .as_a_program(
            "GET",
            "/api/v1/operator/organisations?external_ref=%20CUST-0100",
            &token,
            None,
        )
        .await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.body);
    assert_eq!(
        found.body.as_array().map(Vec::len),
        Some(1),
        "{}",
        found.body
    );
    assert_eq!(found.body[0]["id"], json!(id));
    let nobody = operator
        .as_a_program(
            "GET",
            "/api/v1/operator/organisations?external_ref=CUST-9999",
            &token,
            None,
        )
        .await;
    assert_eq!(nobody.body, json!([]));
    let invalid = operator
        .as_a_program(
            "GET",
            "/api/v1/operator/organisations?external_ref=%E2%80%AE",
            &token,
            None,
        )
        .await;
    assert_eq!(
        invalid.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        invalid.body
    );
    // And without the filter, every organisation, as before.
    assert_eq!(organisation_count(&mut operator).await, 2);

    // The link sets the organisation up on the hostname the same request gave it, and its administrator
    // starts in the language the invite named.
    let mut branch = operator.at("branch.test");
    let accepted = branch
        .json(
            "POST",
            "/api/v1/setup",
            json!({
                "invite": invite_token(&link),
                "setup": {
                    "organisation": { "name": "Example Branch", "time_zone": "Europe/Amsterdam" },
                    "administrator": { "name": "Kim Lee", "password": PASSWORD }
                }
            }),
        )
        .await;
    assert_eq!(accepted.status, StatusCode::CREATED, "{}", accepted.body);
    assert_eq!(branch.get("/api/v1/session").await.body["locale"], "nl");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_part_of_a_one_request_create_that_fails_creates_nothing() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let before = organisation_count(&mut operator).await;

    for (label, body, status) in [
        (
            "a hostname another organisation has",
            branch_body("Example Branch", "office.test"),
            StatusCode::CONFLICT,
        ),
        (
            "an invite with no hostname to accept it on",
            json!({ "name": "Example Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(),
                    "invite": { "email": "branch@example.com" } }),
            StatusCode::CONFLICT,
        ),
        (
            "an invite to something that is no address",
            json!({ "name": "Example Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(), "hostname": "branch.test",
                    "invite": { "email": "nobody" } }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "a SIP domain that is an address",
            json!({ "name": "Example Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(), "hostname": "branch.test",
                    "sip_domain": "192.0.2.10" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (
            "a field nobody reads",
            json!({ "name": "Example Branch", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(), "plan": "gold" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
    ] {
        for (method, path) in [
            ("POST", "/api/v1/operator/organisations"),
            ("PUT", "/api/v1/operator/organisations/by-ref/CUST-0200"),
        ] {
            let refused = operator.json(method, path, body.clone()).await;
            assert_eq!(
                refused.status, status,
                "{label} at {path}: {}",
                refused.body
            );
            assert_eq!(
                organisation_count(&mut operator).await,
                before,
                "{label} at {path} left an organisation behind"
            );
        }
    }
    // Nothing took the reference either.
    assert_eq!(
        operator
            .get("/api/v1/operator/organisations?external_ref=CUST-0200")
            .await
            .body,
        json!([])
    );
    // The control: the same request with every part right creates it, through either route.
    let posted = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            branch_body("Example Branch", "branch.test"),
        )
        .await;
    assert_eq!(posted.status, StatusCode::CREATED, "{}", posted.body);
    assert!(
        posted.body["invitation"]["link"].is_string(),
        "{}",
        posted.body
    );
    let put = operator
        .json(
            "PUT",
            "/api/v1/operator/organisations/by-ref/CUST-0200",
            branch_body("Example Annex", "annex.test"),
        )
        .await;
    assert_eq!(put.status, StatusCode::CREATED, "{}", put.body);
    // A create with only a name answers as it always did: the organisation, and no invitation key.
    let bare = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": "Example Bare", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() }),
        )
        .await;
    assert_eq!(bare.status, StatusCode::CREATED, "{}", bare.body);
    assert!(bare.body.get("invitation").is_none(), "{}", bare.body);
    assert_eq!(organisation_count(&mut operator).await, before + 3);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn two_provisions_racing_with_one_reference_make_one_organisation() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let (token, _) = operator_token(&mut operator, "Provisioning", &["organisations:write"]).await;
    let before = organisation_count(&mut operator).await;
    let body = json!({ "name": "Example Race", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan() });
    let mut first = operator.at("pbx.test");
    let mut second = operator.at("pbx.test");
    for round in 0..5 {
        let path = format!("/api/v1/operator/organisations/by-ref/CUST-RACE-{round}");
        let (one, two) = tokio::join!(
            first.as_a_program("PUT", &path, &token, Some(body.clone())),
            second.as_a_program("PUT", &path, &token, Some(body.clone())),
        );
        let mut statuses = [one.status.as_u16(), two.status.as_u16()];
        statuses.sort_unstable();
        assert_eq!(
            statuses,
            [200, 201],
            "round {round}: {} {}",
            one.body,
            two.body
        );
        assert_eq!(one.body["id"], two.body["id"], "round {round}");
    }
    assert_eq!(organisation_count(&mut operator).await, before + 5);
    test.finish().await.expect("cleanup");
}

// ── calls placed through the API ─────────────────────────────────────────────────────────────────────

/// A placer that takes every call it is asked for, or refuses them all the one way it is told to, and keeps
/// what it was asked.
#[derive(Default)]
struct RecordingPlacer {
    asked: std::sync::Mutex<Vec<siphon_pbx_core::originate::Request>>,
    refusal: std::sync::Mutex<Option<siphon_pbx_core::originate::Refusal>>,
}

impl RecordingPlacer {
    fn asked(&self) -> Vec<siphon_pbx_core::originate::Request> {
        self.asked.lock().unwrap().clone()
    }
}

impl siphon_pbx_core::originate::Originate for RecordingPlacer {
    fn place(
        &self,
        request: siphon_pbx_core::originate::Request,
    ) -> Result<(), siphon_pbx_core::originate::Refusal> {
        if let Some(refusal) = *self.refusal.lock().unwrap() {
            return Err(refusal);
        }
        self.asked.lock().unwrap().push(request);
        Ok(())
    }

    fn in_progress(&self, tenant: &siphon_pbx_core::TenantId, call_id: &str) -> bool {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .any(|request| &request.tenant == tenant && request.call_id == call_id)
    }

    fn calls_in_progress(&self, tenant: &siphon_pbx_core::TenantId) -> usize {
        self.asked
            .lock()
            .unwrap()
            .iter()
            .filter(|request| &request.tenant == tenant)
            .count()
    }
}

impl App {
    /// This browser, at a server that places the calls API tokens ask for with `placer`.
    fn placing_calls(&self, placer: Arc<RecordingPlacer>) -> Self {
        let state = AppState {
            originate: Some(placer),
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// This browser, at a server that takes no calls and so places none.
    fn not_placing_calls(&self) -> Self {
        let state = AppState {
            originate: None,
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// A request from a program holding `token`: no cookie and no `X-Requested-With`, as an organisation's
    /// own backend sends it.
    async fn as_a_backend(
        &mut self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, &self.host);
        if let Some(token) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let body = match body {
            Some(body) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        self.send(builder.body(body).unwrap()).await
    }
}

/// A token of `app`'s organisation with `scopes`.
async fn token_with(app: &mut App, name: &str, scopes: Value) -> String {
    let issued = app
        .json(
            "POST",
            "/api/v1/tokens",
            json!({ "name": name, "scopes": scopes }),
        )
        .await;
    assert_eq!(issued.status, StatusCode::CREATED, "{}", issued.body);
    issued.body["token"].as_str().expect("token").to_owned()
}

/// A voice bot of `app`'s organisation; its id.
async fn a_voice_bot(app: &mut App, name: &str) -> String {
    let bot = app
        .json(
            "POST",
            "/api/v1/voice-bots",
            json!({
                "name": name, "endpoint": "wss://bot.example.com/calls",
                "secret": "the-organisations-bot-secret",
            }),
        )
        .await;
    assert_eq!(bot.status, StatusCode::OK, "{}", bot.body);
    bot.body["id"].as_str().expect("id").to_owned()
}

#[tokio::test]
async fn a_token_that_may_place_calls_asks_for_one_to_its_own_bot_or_extension_and_no_other() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let (mut other, other_id) =
        onboard_other(&mut operator, "other.test", "other@example.com").await;
    let placer = Arc::new(RecordingPlacer::default());
    let mut office = office.placing_calls(Arc::clone(&placer));

    let bot = a_voice_bot(&mut office, "Assistant").await;
    let their_bot = a_voice_bot(&mut other, "Theirs").await;
    assert_eq!(
        other
            .json(
                "POST",
                "/api/v1/extensions",
                json!({ "number": "205", "name": "Their Desk", "voicemail": false }),
            )
            .await
            .status,
        StatusCode::CREATED
    );
    let token = token_with(&mut office, "Backend", json!(["calls:originate"])).await;
    let their_token = token_with(&mut other, "Their backend", json!(["calls:originate"])).await;

    // The organisation's own bot: accepted, and the request names the call by the id it is answered with.
    let placed = office
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some(&token),
            Some(json!({
                "to": "+15550100",
                "destination": { "voice_bot": bot, "instructions": "Confirm the delivery." }
            })),
        )
        .await;
    assert_eq!(placed.status, StatusCode::ACCEPTED, "{}", placed.body);
    let call_id = placed.body["id"].as_str().expect("id").to_owned();
    assert!(siphon_pbx_core::is_uuid(&call_id), "{call_id}");
    assert_eq!(placed.body["state"], "in_progress");
    let asked = placer.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].call_id, call_id);
    assert_eq!(asked[0].to, "+15550100");
    assert_ne!(asked[0].tenant.as_str(), other_id, "the office's own call");
    assert_eq!(asked[0].token.name, "Backend");
    assert_eq!(
        asked[0].destination,
        siphon_pbx_core::originate::Destination::VoiceBot {
            bot: siphon_pbx_core::VoiceBotId::new(&bot),
            instructions: "Confirm the delivery.".to_owned(),
        }
    );
    // Audited with the token, under the administrator who issued it, the way an operator token's changes
    // are recorded under the operator.
    let log = office.get("/api/v1/audit?limit=1").await;
    assert_eq!(log.body[0]["action"], "call.originated", "{}", log.body);
    assert_eq!(log.body[0]["token"], "Backend");
    assert_eq!(log.body[0]["actor_kind"], "user");
    assert_eq!(log.body[0]["actor"], "Alex Morgan");

    // Its own extension: accepted too.
    let from_desk = office
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some(&token),
            Some(json!({ "to": "+15550100", "destination": { "extension": "201" } })),
        )
        .await;
    assert_eq!(from_desk.status, StatusCode::ACCEPTED, "{}", from_desk.body);

    // The other organisation's bot and extension are not this organisation's to name, and nothing more is
    // placed.
    for destination in [
        json!({ "voice_bot": their_bot }),
        json!({ "extension": "205" }),
    ] {
        let refused = office
            .as_a_backend(
                "POST",
                "/api/v1/calls",
                Some(&token),
                Some(json!({ "to": "+15550100", "destination": destination })),
            )
            .await;
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    }
    // And the other organisation's token is not a token at all on this organisation's hostname.
    let theirs_here = office
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some(&their_token),
            Some(json!({ "to": "+15550100", "destination": { "voice_bot": bot } })),
        )
        .await;
    assert_eq!(
        theirs_here.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        theirs_here.body
    );
    // The office's token on the other organisation's hostname, naming the office's bot, is refused too.
    let mut elsewhere = office.at("other.test");
    let ours_there = elsewhere
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some(&token),
            Some(json!({ "to": "+15550100", "destination": { "voice_bot": bot } })),
        )
        .await;
    assert_eq!(
        ours_there.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        ours_there.body
    );
    // The positive control on that hostname: their own token and their own bot are placed, for them.
    let theirs_there = elsewhere
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some(&their_token),
            Some(json!({ "to": "+15550100", "destination": { "voice_bot": their_bot } })),
        )
        .await;
    assert_eq!(
        theirs_there.status,
        StatusCode::ACCEPTED,
        "{}",
        theirs_there.body
    );
    let asked = placer.asked();
    assert_eq!(asked.len(), 3, "only the three accepted calls were placed");
    assert_eq!(asked[2].tenant.as_str(), other_id);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn placing_a_call_needs_a_token_with_the_scope_and_the_number_and_one_destination() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, office) = onboard(&test).await;
    let placer = Arc::new(RecordingPlacer::default());
    let mut office = office.placing_calls(Arc::clone(&placer));
    let bot = a_voice_bot(&mut office, "Assistant").await;
    let reader = token_with(&mut office, "Reader", json!(["flows:read"])).await;
    let token = token_with(&mut office, "Backend", json!(["calls:originate"])).await;
    let good = json!({ "to": "+15550100", "destination": { "voice_bot": bot } });

    // No token at all is a changing request with nothing to vouch for it, refused before the route.
    let missing = office
        .as_a_backend("POST", "/api/v1/calls", None, Some(good.clone()))
        .await;
    assert_eq!(missing.status, StatusCode::FORBIDDEN, "{}", missing.body);
    let unknown = office
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some("spbx_0000000000000000"),
            Some(good.clone()),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::UNAUTHORIZED, "{}", unknown.body);
    let read_only = office
        .as_a_backend("POST", "/api/v1/calls", Some(&reader), Some(good.clone()))
        .await;
    assert_eq!(
        read_only.status,
        StatusCode::FORBIDDEN,
        "{}",
        read_only.body
    );
    assert_eq!(read_only.body["error"]["code"], "insufficient_scope");
    // A session is not a way in either, however signed in: this is a program's endpoint.
    let by_session = office.json("POST", "/api/v1/calls", good.clone()).await;
    assert_eq!(
        by_session.status,
        StatusCode::UNAUTHORIZED,
        "{}",
        by_session.body
    );

    for (body, why) in [
        (
            json!({ "to": "+15550100", "from": "+15550199", "destination": { "voice_bot": bot } }),
            "a from the outbound flow would not honour",
        ),
        (
            json!({ "to": "sip:someone@example.com", "destination": { "voice_bot": bot } }),
            "a to that is not a number",
        ),
        (
            json!({ "to": "+15550100", "destination": {} }),
            "no destination",
        ),
        (
            json!({ "to": "+15550100", "destination": { "voice_bot": bot, "extension": "201" } }),
            "two destinations",
        ),
        (
            json!({ "to": "+15550100", "destination": { "extension": "201", "instructions": "hi" } }),
            "instructions for a person",
        ),
    ] {
        let refused = office
            .as_a_backend("POST", "/api/v1/calls", Some(&token), Some(body))
            .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{why}: {}",
            refused.body
        );
    }
    assert!(placer.asked().is_empty(), "nothing refused was placed");

    // A request a browser sent is refused, the same token and body notwithstanding.
    let from_a_page = office
        .builder("POST", "/api/v1/calls")
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::ORIGIN, "http://office.test")
        .header(header::CONTENT_TYPE, "application/json");
    let page = office
        .send(from_a_page.body(Body::from(good.to_string())).unwrap())
        .await;
    assert_eq!(page.status, StatusCode::FORBIDDEN, "{}", page.body);
    // A cookie beside the token makes it a request a browser could have sent, so it needs the
    // X-Requested-With header like any changing request a browser sends: the one rule for every token.
    let with_a_cookie = Request::builder()
        .method("POST")
        .uri("/api/v1/calls")
        .header(header::HOST, &office.host)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(
            header::COOKIE,
            office.cookie.clone().expect("the administrator's cookie"),
        )
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(good.to_string()))
        .unwrap();
    let cookie = office.send(with_a_cookie).await;
    assert_eq!(
        (cookie.status, error_code(&cookie)),
        (StatusCode::FORBIDDEN, "forbidden"),
        "{}",
        cookie.body
    );

    // The positive control for all of the above: the same token, the same body, from a program.
    let placed = office
        .as_a_backend("POST", "/api/v1/calls", Some(&token), Some(good))
        .await;
    assert_eq!(placed.status, StatusCode::ACCEPTED, "{}", placed.body);
    assert_eq!(placer.asked().len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_call_the_placer_cannot_take_is_answered_with_why_and_when_to_try_again() {
    use siphon_pbx_core::originate::Refusal;

    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, office) = onboard(&test).await;
    let placer = Arc::new(RecordingPlacer::default());
    let mut office = office.placing_calls(Arc::clone(&placer));
    let bot = a_voice_bot(&mut office, "Assistant").await;
    let token = token_with(&mut office, "Backend", json!(["calls:originate"])).await;
    let body = json!({ "to": "+15550100", "destination": { "voice_bot": bot } });

    for (refusal, status, code, retry_after) in [
        (
            Refusal::AtCapacity { limit: 5 },
            StatusCode::TOO_MANY_REQUESTS,
            "at_capacity",
            Some("1"),
        ),
        (
            Refusal::TooManyRequests {
                limit: 20,
                retry_after: std::time::Duration::from_millis(41_500),
            },
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            Some("42"),
        ),
        (
            Refusal::NotConnected,
            StatusCode::SERVICE_UNAVAILABLE,
            "not_connected",
            None,
        ),
    ] {
        *placer.refusal.lock().unwrap() = Some(refusal);
        let refused = office
            .as_a_backend("POST", "/api/v1/calls", Some(&token), Some(body.clone()))
            .await;
        assert_eq!(refused.status, status, "{refusal:?}: {}", refused.body);
        assert_eq!(refused.body["error"]["code"], code);
        assert_eq!(
            refused
                .headers
                .get(header::RETRY_AFTER)
                .map(|value| value.to_str().unwrap()),
            retry_after
        );
    }
    // A refused call is not audited as placed.
    let log = office.get("/api/v1/audit?limit=1").await;
    assert_ne!(log.body[0]["action"], "call.originated", "{}", log.body);

    // And a server that takes no calls at all says so.
    let mut without = office.not_placing_calls();
    let unavailable = without
        .as_a_backend("POST", "/api/v1/calls", Some(&token), Some(body))
        .await;
    assert_eq!(
        unavailable.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        unavailable.body
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_reads_back_only_the_calls_it_placed_and_the_history_says_which_were() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, office) = onboard(&test).await;
    let placer = Arc::new(RecordingPlacer::default());
    let mut office = office.placing_calls(Arc::clone(&placer));
    let bot = a_voice_bot(&mut office, "Assistant").await;
    let token = token_with(&mut office, "Backend", json!(["calls:originate"])).await;
    let other_token = token_with(&mut office, "Another backend", json!(["calls:originate"])).await;

    let placed = office
        .as_a_backend(
            "POST",
            "/api/v1/calls",
            Some(&token),
            Some(json!({ "to": "+15550100", "destination": { "voice_bot": bot } })),
        )
        .await;
    assert_eq!(placed.status, StatusCode::ACCEPTED, "{}", placed.body);
    let call_id = placed.body["id"].as_str().expect("id").to_owned();
    let path = format!("/api/v1/calls/{call_id}");
    // While the placer says it is in progress, that is the answer.
    let polled = office.as_a_backend("GET", &path, Some(&token), None).await;
    assert_eq!(polled.status, StatusCode::OK, "{}", polled.body);
    assert_eq!(polled.body["state"], "in_progress");

    // The call ends: the live adapter writes its record, the way it does.
    let request = placer.asked().remove(0);
    let trunk = office
        .json(
            "POST",
            "/api/v1/trunks",
            json!({
                "name": "Carrier", "direction": "outbound", "host": "192.0.2.40", "port": 5060,
                "transport": "udp", "authentication": "ip", "source_networks": ["192.0.2.40"]
            }),
        )
        .await;
    assert_eq!(trunk.status, StatusCode::CREATED, "{}", trunk.body);
    let trunk_id = trunk.body["id"].as_str().expect("id").to_owned();
    let now = jiff::Timestamp::now();
    siphon_pbx_core::calls::record_originated(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: request.tenant.clone(),
            sip_call_id: "placed-1@siphon".to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: String::new(),
            caller_name: String::new(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: now,
            ended_at: now,
            final_code: Some(486),
            outcome: siphon_pbx_flow::executor::Outcome::Relayed {
                number: "+15550100".to_owned(),
                code: 486,
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
        &siphon_pbx_core::calls::Origination {
            id: call_id.clone(),
            token: request.token.id.clone(),
            token_name: request.token.name.clone(),
            trunk: Some(trunk_id.clone()),
        },
    )
    .await
    .expect("recorded");
    // No longer in progress for the placer: what the token reads back now is the record.
    placer.asked.lock().unwrap().clear();
    let ended = office.as_a_backend("GET", &path, Some(&token), None).await;
    assert_eq!(ended.status, StatusCode::OK, "{}", ended.body);
    assert_eq!(ended.body["state"], "ended");
    assert_eq!(ended.body["id"], call_id);
    assert_eq!(ended.body["final_code"], 486);
    assert_eq!(ended.body["outcome"]["outcome"], "relayed");
    assert_eq!(ended.body["origin"], "api");
    assert_eq!(ended.body["api_token"]["name"], "Backend");
    assert_eq!(ended.body["trunk_id"], trunk_id);
    assert_eq!(ended.body["trunk_name"], "Carrier");

    // Another token of the same organisation did not place it, so it is not found for that token.
    let not_theirs = office
        .as_a_backend("GET", &path, Some(&other_token), None)
        .await;
    assert_eq!(
        not_theirs.status,
        StatusCode::NOT_FOUND,
        "{}",
        not_theirs.body
    );

    // The administrator's call log shows it as placed through the API, by which token, and through which
    // trunk; a call that arrived over SIP says so too.
    let log = office.get("/api/v1/calls").await;
    assert_eq!(log.status, StatusCode::OK, "{}", log.body);
    let listed = log
        .body
        .as_array()
        .expect("calls")
        .iter()
        .find(|call| call["id"] == call_id)
        .expect("the placed call is in the history")
        .clone();
    assert_eq!(listed["origin"], "api");
    assert_eq!(listed["api_token"]["name"], "Backend");
    assert_eq!(listed["trunk_name"], "Carrier");
    test.finish().await.expect("cleanup");
}

// ── disabling and deleting an organisation ───────────────────────────────────────────────────────────

/// A 2026-07-28 MCP discover with `token`, at `app`'s host.
async fn mcp_discover(app: &mut App, token: &str) -> Reply {
    let bearer = format!("Bearer {token}");
    let request = mcp_request(
        app,
        &[
            ("authorization", bearer.as_str()),
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "server/discover"),
        ],
        &discover_body(),
    );
    app.send(request).await
}

#[tokio::test]
async fn a_disabled_organisation_is_closed_on_its_hostnames_to_everyone_and_opens_again_when_enabled()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let id = tenant_of(&test, "office.test").await.as_str().to_owned();
    let (token, _) = mcp_token(&mut office, "Assistant").await;
    let (theirs, _) = mcp_token(&mut other, "Theirs").await;
    let (reader, _) = operator_token(&mut operator, "Reader", &["organisations:read"]).await;
    let (writer, _) = operator_token(&mut operator, "Provisioning", &EVERY_OPERATOR_SCOPE).await;
    let sign_in = json!({ "email": "admin@example.com", "password": PASSWORD });

    // Everything works while it is enabled: the controls for every refusal below, on the same paths.
    assert_eq!(office.get("/api/v1/session").await.status, StatusCode::OK);
    assert_eq!(
        mcp_discover(&mut office, &token).await.status,
        StatusCode::OK
    );
    let status = office.get("/api/v1/status").await;
    assert_eq!(status.body["disabled"], false, "{}", status.body);
    let fresh = office
        .at("office.test")
        .json("POST", "/api/v1/session", sign_in.clone())
        .await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    assert_ne!(
        office.at("office.test").get("/provision/0000").await.body["error"]["code"],
        "organisation_disabled"
    );

    // A token without the write scope may not disable it, and nothing changes.
    let refused = operator
        .as_a_program(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/disable"),
            &reader,
            None,
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "missing_scope");
    assert_eq!(office.get("/api/v1/session").await.status, StatusCode::OK);

    let disabled = operator
        .as_a_program(
            "POST",
            &format!("/api/v1/operator/organisations/{id}/disable"),
            &writer,
            None,
        )
        .await;
    assert_eq!(disabled.status, StatusCode::OK, "{}", disabled.body);
    let since = disabled.body["disabled_at"]
        .as_str()
        .expect("since when")
        .to_owned();
    // Twice is the same answer, and the same instant.
    let again = operator
        .post(&format!("/api/v1/operator/organisations/{id}/disable"))
        .await;
    assert_eq!(again.status, StatusCode::OK, "{}", again.body);
    assert_eq!(again.body["disabled_at"], since);
    // The list says so too.
    let listed = operator.get("/api/v1/operator/organisations").await;
    let row = listed
        .body
        .as_array()
        .expect("organisations")
        .iter()
        .find(|row| row["id"] == id.as_str())
        .expect("listed");
    assert_eq!(row["disabled_at"], since);

    // Its session, a fresh sign-in, its API token, a provisioning link and the passkey document are all
    // refused with one answer that says why, never a 401 that would send them to a sign-in.
    let closed = [
        office.get("/api/v1/session").await,
        office
            .at("office.test")
            .json("POST", "/api/v1/session", sign_in.clone())
            .await,
        office.get("/api/v1/flows").await,
        mcp_discover(&mut office, &token).await,
        office.at("office.test").get("/provision/0000").await,
        office.at("office.test").get("/.well-known/webauthn").await,
    ];
    for reply in &closed {
        assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
        assert_eq!(
            reply.body["error"]["code"], "organisation_disabled",
            "{}",
            reply.body
        );
    }
    // The page can still learn why, and show the brand while it says so.
    let status = office.get("/api/v1/status").await;
    assert_eq!(status.status, StatusCode::OK);
    assert_eq!(status.body["site"], "organisation");
    assert_eq!(status.body["disabled"], true, "{}", status.body);
    // The other organisation is untouched on the very same routes.
    assert_eq!(other.get("/api/v1/session").await.status, StatusCode::OK);
    assert_eq!(
        mcp_discover(&mut other, &theirs).await.status,
        StatusCode::OK
    );
    assert_eq!(other.get("/api/v1/status").await.body["disabled"], false);

    // Enabled again, the same session works again: nothing was deleted.
    let enabled = operator
        .post(&format!("/api/v1/operator/organisations/{id}/enable"))
        .await;
    assert_eq!(enabled.status, StatusCode::OK, "{}", enabled.body);
    assert_eq!(enabled.body["disabled_at"], Value::Null);
    assert_eq!(office.get("/api/v1/session").await.status, StatusCode::OK);
    assert_eq!(
        mcp_discover(&mut office, &token).await.status,
        StatusCode::OK
    );
    assert_eq!(
        operator
            .post(&format!("/api/v1/operator/organisations/{id}/enable"))
            .await
            .status,
        StatusCode::OK
    );

    // One entry for each change in the organisation's own log, none for the repeats.
    let disables = operator_audit(&mut operator, "organisation.disabled").await;
    let enables = operator_audit(&mut operator, "organisation.enabled").await;
    assert_eq!((disables.len(), enables.len()), (1, 1));
    assert_eq!(disables[0]["organisation_id"], id.as_str());
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_is_deleted_only_once_disabled_and_free_of_numbers_and_its_reference_is_free_again()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let id = tenant_of(&test, "office.test").await.as_str().to_owned();
    let (writer, _) = operator_token(&mut operator, "Provisioning", &EVERY_OPERATOR_SCOPE).await;
    let (reader, _) = operator_token(&mut operator, "Reader", &["organisations:read"]).await;
    let path = format!("/api/v1/operator/organisations/{id}");
    let referenced = operator
        .json(
            "PUT",
            &format!("{path}/external-ref"),
            json!({ "external_ref": "CUST-0700" }),
        )
        .await;
    assert_eq!(referenced.status, StatusCode::OK, "{}", referenced.body);
    let flow = publish_closed_line(&mut office).await;

    // Enabled: refused, saying to disable it first.
    let enabled = operator.as_a_program("DELETE", &path, &writer, None).await;
    assert_eq!(enabled.status, StatusCode::CONFLICT, "{}", enabled.body);
    assert!(
        enabled.body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("disable it first"),
        "{}",
        enabled.body
    );
    assert_eq!(
        operator.post(&format!("{path}/disable")).await.status,
        StatusCode::OK
    );
    // Disabled, but a carrier still delivers its number here: refused, naming it.
    let numbered = operator.as_a_program("DELETE", &path, &writer, None).await;
    assert_eq!(numbered.status, StatusCode::CONFLICT, "{}", numbered.body);
    assert!(
        numbered.body["error"]["message"]
            .as_str()
            .expect("message")
            .contains("1 number"),
        "{}",
        numbered.body
    );
    // Its administrator releases the number, which takes enabling it for a moment.
    operator.post(&format!("{path}/enable")).await;
    assert_eq!(
        office.delete(&format!("/api/v1/flows/{flow}")).await.status,
        StatusCode::NO_CONTENT
    );
    operator.post(&format!("{path}/disable")).await;
    // A token that may only read may not delete it.
    let read_only = operator.as_a_program("DELETE", &path, &reader, None).await;
    assert_eq!(
        read_only.status,
        StatusCode::FORBIDDEN,
        "{}",
        read_only.body
    );
    assert_eq!(read_only.body["error"]["code"], "missing_scope");

    let deleted = operator.as_a_program("DELETE", &path, &writer, None).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(operator.get(&path).await.status, StatusCode::NOT_FOUND);
    // Its hostname is nobody's now, so nothing is served there; the other organisation carries on.
    let gone = office.get("/api/v1/session").await;
    assert_eq!(gone.status, StatusCode::NOT_FOUND, "{}", gone.body);
    assert_eq!(gone.body["error"]["code"], "unknown_site");
    assert_eq!(other.get("/api/v1/session").await.status, StatusCode::OK);
    assert_eq!(
        operator
            .as_a_program("DELETE", &path, &writer, None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // The operator's log keeps the deletion, under no organisation: the organisation's own went with it.
    let entries = operator_audit(&mut operator, "organisation.deleted").await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["organisation_id"], Value::Null);
    assert!(
        entries[0]["subject"]
            .as_str()
            .expect("subject")
            .contains("CUST-0700"),
        "{entries:?}"
    );

    // Provisioning under its reference creates a new organisation, not the deleted one.
    let recreated = operator
        .as_a_program(
            "PUT",
            "/api/v1/operator/organisations/by-ref/CUST-0700",
            &writer,
            Some(json!({ "name": "Example Office", "time_zone": "Europe/Amsterdam", "dialling_plan": a_plan(), "hostname": "office.test" })),
        )
        .await;
    assert_eq!(recreated.status, StatusCode::CREATED, "{}", recreated.body);
    assert_ne!(recreated.body["id"], id.as_str());
    assert_eq!(recreated.body["disabled_at"], Value::Null);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_is_created_only_with_a_usable_dialling_plan_by_either_route() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let count = |list: &Value| list.as_array().expect("a list").len();
    let before = count(&operator.get("/api/v1/operator/organisations").await.body);

    for (method, path) in [
        ("POST", "/api/v1/operator/organisations"),
        ("PUT", "/api/v1/operator/organisations/by-ref/CUST-0800"),
    ] {
        // No plan at all: refused as the body is read, naming the field.
        let without = operator
            .json(
                method,
                path,
                json!({ "name": "Planless Branch", "time_zone": "Europe/Amsterdam" }),
            )
            .await;
        assert_eq!(
            without.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method} {path}: {}",
            without.body
        );
        assert!(
            without.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("dialling_plan")),
            "{method} {path}: {}",
            without.body
        );

        // A plan nothing could be dialled under: refused before anything is written, naming the field.
        let mut unusable = a_plan();
        unusable["international_prefix"] = json!("");
        let refused = operator
            .json(
                method,
                path,
                json!({ "name": "Planless Branch", "time_zone": "Europe/Amsterdam",
                        "dialling_plan": unusable }),
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{method} {path}: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "invalid", "{}", refused.body);
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.starts_with("dialling_plan: ")),
            "{method} {path}: {}",
            refused.body
        );
        assert_eq!(
            count(&operator.get("/api/v1/operator/organisations").await.body),
            before,
            "{method} {path} left an organisation behind"
        );
    }

    // The control: the same two requests with a usable plan create the organisation, carrying it.
    let mut created = Vec::new();
    for (method, path) in [
        ("POST", "/api/v1/operator/organisations"),
        ("PUT", "/api/v1/operator/organisations/by-ref/CUST-0800"),
    ] {
        let answer = operator
            .json(
                method,
                path,
                json!({ "name": "Planned Branch", "time_zone": "Europe/Amsterdam",
                        "dialling_plan": a_plan() }),
            )
            .await;
        assert_eq!(
            answer.status,
            StatusCode::CREATED,
            "{method} {path}: {}",
            answer.body
        );
        assert_eq!(answer.body["dialling_plan"], a_plan());
        created.push(answer.body["id"].as_str().expect("id").to_owned());
    }
    assert_eq!(
        count(&operator.get("/api/v1/operator/organisations").await.body),
        before + 2
    );
    for id in created {
        assert_eq!(
            operator
                .get(&format!("/api/v1/operator/organisations/{id}"))
                .await
                .body["dialling_plan"],
            a_plan()
        );
    }
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_built_in_dialling_plans_are_read_by_an_operator_and_by_an_organisation() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    let mut lists = Vec::new();
    for (app, path) in [
        (&mut operator, "/api/v1/operator/dialling-plans"),
        (&mut office, "/api/v1/organisation/dialling-plans"),
    ] {
        let answer = app.get(path).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        lists.push(answer.body);
    }
    assert_eq!(lists[0], lists[1], "one table, read through two routes");
    // Pinned to `web/src/api/dialling-plans.fixture.json`, which the web app's tests read, so the shape the
    // create form is written against is the one this server emits. Regenerate with
    // SIPHON_PBX_WRITE_FIXTURES=1.
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&lists[0]).expect("json")
    );
    let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/dialling-plans.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&fixture, &expected).expect("write fixture");
    }
    assert!(
        std::fs::read_to_string(&fixture).unwrap_or_default() == expected,
        "web/src/api/dialling-plans.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1"
    );
    let netherlands = lists[0]
        .as_array()
        .expect("a list")
        .iter()
        .find(|country| country["code"] == "NL")
        .expect("NL is listed");
    assert_eq!(netherlands["plan"]["country_code"], "31");
    assert!(
        netherlands["time_zones"]
            .as_array()
            .expect("zones")
            .contains(&json!("Europe/Amsterdam"))
    );
    // What the table hands out is what creating an organisation takes, as it is.
    let created = operator
        .json(
            "POST",
            "/api/v1/operator/organisations",
            json!({ "name": "Dutch Branch", "time_zone": "Europe/Amsterdam",
                    "dialling_plan": netherlands["plan"] }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);

    // Signed out, neither answers.
    assert_eq!(
        office.delete("/api/v1/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        office
            .get("/api/v1/organisation/dialling-plans")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        operator.delete("/api/v1/operator/session").await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        operator.get("/api/v1/operator/dialling-plans").await.status,
        StatusCode::UNAUTHORIZED
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_emergency_number_is_never_an_extension_however_it_is_made() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;

    // Made one at a time: refused naming the field, with the next number along as the control.
    let refused = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "112", "name": "Front desk", "voicemail": false }),
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("number: 112 ")),
        "{}",
        refused.body
    );
    let created = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "113", "name": "Front desk", "voicemail": false }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);

    // Made by the setup's range: a range running over 112 is refused, naming the field, and the invite is
    // not used up; the same setup with a range clear of it then goes through.
    let (_, link) = create_organisation(
        &mut operator,
        "Branch Office",
        "branch.test",
        "branch@example.com",
    )
    .await;
    let mut branch = operator.at("branch.test");
    let mut setup = organisation_setup(&invite_token(&link));
    setup["setup"]["extensions"] = json!({ "first": "110", "count": 5, "names": [] });
    let over_it = branch.json("POST", "/api/v1/setup", setup.clone()).await;
    assert_eq!(
        over_it.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        over_it.body
    );
    assert!(
        over_it.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("extensions: 112 ")),
        "{}",
        over_it.body
    );
    setup["setup"]["extensions"] = json!({ "first": "201", "count": 5, "names": [] });
    let clear = branch.json("POST", "/api/v1/setup", setup).await;
    assert_eq!(clear.status, StatusCode::CREATED, "{}", clear.body);

    // And the other way round: a plan that would make an existing extension an emergency number.
    let mut plan = a_plan();
    plan["emergency_numbers"] = json!(["112", "113"]);
    let colliding = office
        .json(
            "PUT",
            "/api/v1/organisation/dialling-plan",
            json!({ "plan": plan }),
        )
        .await;
    assert_eq!(
        colliding.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        colliding.body
    );
    assert!(
        colliding.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("extension 113")),
        "{}",
        colliding.body
    );
    test.finish().await.expect("cleanup");
}

/// `request`, sent by this browser as though it connected from `address`.
async fn from_address(app: &mut App, mut request: Request<Body>, address: &str) -> Reply {
    let address: std::net::IpAddr = address.parse().expect("address");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(address, 40002)));
    app.send(request).await
}

async fn get_from(app: &mut App, path: &str, address: &str) -> Reply {
    let request = app.builder("GET", path).body(Body::empty()).unwrap();
    from_address(app, request, address).await
}

async fn json_from(app: &mut App, method: &str, path: &str, body: Value, address: &str) -> Reply {
    let request = app
        .builder(method, path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    from_address(app, request, address).await
}

async fn delete_from(app: &mut App, path: &str, address: &str) -> Reply {
    let request = app.builder("DELETE", path).body(Body::empty()).unwrap();
    from_address(app, request, address).await
}

fn access_rule(action: &str, network: &str, note: &str) -> Value {
    json!({ "action": action, "network": network, "note": note })
}

#[tokio::test]
async fn an_organisations_deny_rule_refuses_an_address_on_its_own_hostnames_and_no_other_organisations()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "admin@other.test").await;
    let guest = "198.51.100.7";

    // Before any rule, the address is served on both organisations' hostnames: what follows is the rule's.
    let before = get_from(&mut office, "/api/v1/organisation", guest).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);

    let added = json_from(
        &mut office,
        "POST",
        "/api/v1/settings/access",
        access_rule("deny", "198.51.100.0/24", "guest network"),
        "192.0.2.10",
    )
    .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(added.body["network"], "198.51.100.0/24");

    // Refused on the organisation's own hostname at once, signed in or not, with its own code.
    let refused = get_from(&mut office, "/api/v1/organisation", guest).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "access_refused");
    let signing_in = sign_in_from(
        &mut office.at("office.test"),
        "/api/v1/session",
        guest,
        None,
        "admin@example.com",
        PASSWORD,
    )
    .await;
    assert_eq!(signing_in.status, StatusCode::FORBIDDEN);
    assert_eq!(signing_in.body["error"]["code"], "access_refused");
    // A trusted proxy naming the address is refused the same way: the rule is about the client.
    let mut proxied = office
        .builder("GET", "/api/v1/organisation")
        .header(siphon_pbx_api::FORWARDED_FOR, guest)
        .body(Body::empty())
        .unwrap();
    proxied
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new([127, 0, 0, 2].into(), 40003)));
    assert_eq!(office.send(proxied).await.status, StatusCode::FORBIDDEN);
    // The status stays open and says why, so the page can.
    let status = get_from(&mut office, "/api/v1/status", guest).await;
    assert_eq!(status.status, StatusCode::OK, "{}", status.body);
    assert_eq!(status.body["access_refused"], true);

    // The positive controls, through the same router: another address on the same hostname is served...
    let served = get_from(&mut office, "/api/v1/organisation", "203.0.113.5").await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let open = get_from(&mut office, "/api/v1/status", "203.0.113.5").await;
    assert_eq!(open.body["access_refused"], false);
    // ...and the denied address is served on the other organisation's hostname and at the operator address.
    // Asked of a server that reads the rules afresh for every request: the other organisation was just set
    // up, so this server's own copy of its (empty) rules is still fresh, and would answer the same whether or
    // not the office's rule reached it.
    let mut uncached_office = office.deciding_access_from_the_database();
    let mut uncached_other = other.deciding_access_from_the_database();
    let refused_there = get_from(&mut uncached_office, "/api/v1/organisation", guest).await;
    assert_eq!(
        refused_there.status,
        StatusCode::FORBIDDEN,
        "the uncached server enforces at all"
    );
    for app in [&mut other, &mut uncached_other] {
        let elsewhere = get_from(app, "/api/v1/organisation", guest).await;
        assert_eq!(elsewhere.status, StatusCode::OK, "{}", elsewhere.body);
        assert_eq!(elsewhere.body["name"], "Other Office");
        let elsewhere_status = get_from(app, "/api/v1/status", guest).await;
        assert_eq!(elsewhere_status.body["access_refused"], false);
    }
    let console = get_from(&mut operator, "/api/v1/operator/organisations", guest).await;
    assert_eq!(console.status, StatusCode::OK, "{}", console.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_allow_list_serves_only_its_networks_and_never_one_that_shuts_out_the_writer() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let desk = "192.0.2.10";

    // A first allow rule that does not hold the writer's own address is refused, saying why...
    let lockout = json_from(
        &mut office,
        "POST",
        "/api/v1/settings/access",
        access_rule("allow", "203.0.113.0/24", ""),
        desk,
    )
    .await;
    assert_eq!(lockout.status, StatusCode::CONFLICT, "{}", lockout.body);
    assert_eq!(lockout.body["error"]["code"], "access_would_refuse_you");
    assert!(
        lockout.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains(desk)),
        "{}",
        lockout.body
    );
    // ...and so is a deny rule over it.
    let deny_self = json_from(
        &mut office,
        "POST",
        "/api/v1/settings/access",
        access_rule("deny", "192.0.2.0/24", ""),
        desk,
    )
    .await;
    assert_eq!(deny_self.body["error"]["code"], "access_would_refuse_you");
    let listed = office.get("/api/v1/settings/access").await;
    assert_eq!(listed.body, json!([]), "a refused write stores nothing");

    // The positive control beside it: the allow rule that holds the writer is taken, and then the other one.
    for (network, note) in [("192.0.2.0/24", "office"), ("2001:db8::/32", "office v6")] {
        let added = json_from(
            &mut office,
            "POST",
            "/api/v1/settings/access",
            access_rule("allow", network, note),
            desk,
        )
        .await;
        assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    }
    let printer = json_from(
        &mut office,
        "POST",
        "/api/v1/settings/access",
        access_rule("deny", "192.0.2.66", "the shared kiosk"),
        desk,
    )
    .await;
    assert_eq!(printer.status, StatusCode::CREATED, "{}", printer.body);
    assert_eq!(printer.body["network"], "192.0.2.66/32");

    // Only the allowed networks are served; deny wins inside one; everything else is refused.
    for (address, expected) in [
        (desk, StatusCode::OK),
        ("2001:db8::7", StatusCode::OK),
        ("::ffff:192.0.2.11", StatusCode::OK),
        ("192.0.2.66", StatusCode::FORBIDDEN),
        ("203.0.113.9", StatusCode::FORBIDDEN),
        ("::ffff:203.0.113.9", StatusCode::FORBIDDEN),
        ("127.0.0.1", StatusCode::FORBIDDEN),
    ] {
        let reply = get_from(&mut office, "/api/v1/organisation", address).await;
        assert_eq!(reply.status, expected, "{address}: {}", reply.body);
    }

    // Removing the one allow rule the writer is in, while another remains, would refuse it: refused.
    let listed = get_from(&mut office, "/api/v1/settings/access", desk).await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let rules = listed.body.as_array().expect("rules").clone();
    let id_of = |network: &str| {
        rules
            .iter()
            .find(|rule| rule["network"] == network)
            .and_then(|rule| rule["id"].as_str())
            .expect("rule")
            .to_owned()
    };
    let office_rule = id_of("192.0.2.0/24");
    let kept = delete_from(
        &mut office,
        &format!("/api/v1/settings/access/{office_rule}"),
        desk,
    )
    .await;
    assert_eq!(kept.status, StatusCode::CONFLICT, "{}", kept.body);
    assert_eq!(kept.body["error"]["code"], "access_would_refuse_you");
    // The control: removing the other one is taken, and the address it named is refused from then on.
    let v6_rule = id_of("2001:db8::/32");
    let removed = delete_from(
        &mut office,
        &format!("/api/v1/settings/access/{v6_rule}"),
        desk,
    )
    .await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "2001:db8::7")
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // What the app's tests read, from what was answered here.
    let mut fixture_rules = rules.clone();
    for rule in &mut fixture_rules {
        rule["id"] = json!("00000000-0000-4000-8000-000000000000");
        rule["created_at"] = json!("2026-10-23T09:00:00Z");
    }
    let fixture = json!({
        "rules": fixture_rules,
        "refused": { "status": kept.status.as_u16(), "error": kept.body["error"] },
    });
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("json")
    );
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/access.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/access.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_acting_as_an_organisation_is_held_to_its_rules_and_clears_them_from_the_console()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;
    let away = "198.51.100.7";

    // An operator inside the organisation may add a rule, and cannot remove one, as with anything else.
    let added = json_from(
        &mut inside,
        "POST",
        "/api/v1/settings/access",
        access_rule("deny", "198.51.100.0/24", "from the console"),
        "192.0.2.10",
    )
    .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let rule = added.body["id"].as_str().expect("id").to_owned();
    let removing = delete_from(
        &mut inside,
        &format!("/api/v1/settings/access/{rule}"),
        "192.0.2.10",
    )
    .await;
    assert_eq!(removing.body["error"]["code"], "destructive_in_a_view");

    // The view session is refused from a denied address exactly as the organisation's own user is...
    let refused = get_from(&mut inside, "/api/v1/organisation", away).await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "access_refused");
    let user_refused = get_from(&mut office, "/api/v1/organisation", away).await;
    assert_eq!(user_refused.status, StatusCode::FORBIDDEN);
    // ...and served from any other, which is the positive control.
    let served = get_from(&mut inside, "/api/v1/organisation", "203.0.113.5").await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);

    // The organisation's own administrator reads the rule the operator added.
    let own = office.get("/api/v1/settings/access").await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.body[0]["note"], "from the console");

    // The console reads the rules and clears them, from any address of the operator's.
    let read = get_from(
        &mut operator,
        &format!("/api/v1/operator/organisations/{id}/access"),
        away,
    )
    .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body[0]["network"], "198.51.100.0/24");
    let missing = operator
        .get("/api/v1/operator/organisations/00000000-0000-4000-8000-000000000000/access")
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    let cleared = delete_from(
        &mut operator,
        &format!("/api/v1/operator/organisations/{id}/access"),
        away,
    )
    .await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT, "{}", cleared.body);
    let back = get_from(&mut office, "/api/v1/organisation", away).await;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    let audit = office.get("/api/v1/audit").await;
    let actions: Vec<&str> = audit.body["entries"]
        .as_array()
        .or_else(|| audit.body.as_array())
        .expect("entries")
        .iter()
        .filter_map(|entry| entry["action"].as_str())
        .collect();
    assert!(actions.contains(&"access-rule.added"), "{actions:?}");
    assert!(actions.contains(&"access-rule.cleared"), "{actions:?}");
    test.finish().await.expect("cleanup");
}

/// **A REGISTER is refused by its own organisation's rules and by no other organisation's.** siphon-sip's
/// script asks this once the digest has passed, naming the realm the digest was verified under, so the realm's
/// organisation is the only one whose rules are read. Each refusal stands beside the same question answered
/// `204`: before the rule, from a source the rule does not name, and from the denied source in the other
/// organisation's realm. Asked of a server that reads the rules afresh, so no copy cached before a rule was
/// written answers for it.
#[tokio::test]
async fn a_registration_is_refused_by_its_own_organisations_rules_and_never_by_another_organisations()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (_other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let other_id = tenant_of(&test, "other.test").await;
    let office_id = tenant_of(&test, "office.test").await;
    for (id, domain) in [(&office_id, "office.test"), (&other_id, "other.test")] {
        let set = operator
            .json(
                "PUT",
                &format!("/api/v1/operator/organisations/{id}/sip-domain"),
                json!({ "sip_domain": domain }),
            )
            .await;
        assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    }
    let mut ingest = office
        .deciding_access_from_the_database()
        .with_registration_token("t0ken");
    let path = "/internal/registration-access";
    let ask = |realm: &str, source: &str| json!({ "realm": realm, "source": source });
    let denied = "198.51.100.7";

    // siphon-sip's alone: no token, a wrong one or a browser Origin is refused.
    for (token, origin) in [(None, false), (Some("nope"), false), (Some("t0ken"), true)] {
        let refused = ingest
            .push(path, token, origin, ask("office.test", denied))
            .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    }
    // No rules: the address may register in both realms.
    for realm in ["office.test", "other.test"] {
        let before = ingest
            .push(path, Some("t0ken"), false, ask(realm, denied))
            .await;
        assert_eq!(
            before.status,
            StatusCode::NO_CONTENT,
            "{realm}: {}",
            before.body
        );
    }

    let added = json_from(
        &mut office,
        "POST",
        "/api/v1/settings/access",
        access_rule("deny", "198.51.100.0/24", "guest network"),
        "192.0.2.10",
    )
    .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);

    let refused = ingest
        .push(path, Some("t0ken"), false, ask("office.test", denied))
        .await;
    assert_eq!(
        refused.status,
        StatusCode::FORBIDDEN,
        "the organisation's own rule did not refuse the registration"
    );
    // An IPv4 address written as IPv6 is the same address, and refused the same way.
    let mapped = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("office.test", "::ffff:198.51.100.7"),
        )
        .await;
    assert_eq!(mapped.status, StatusCode::FORBIDDEN);
    // The positive control: a source the rule does not name registers.
    let elsewhere = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("office.test", "203.0.113.5"),
        )
        .await;
    assert_eq!(
        elsewhere.status,
        StatusCode::NO_CONTENT,
        "{}",
        elsewhere.body
    );
    // **The blackhole pair:** the address the office denies registers with the other organisation.
    let theirs = ingest
        .push(path, Some("t0ken"), false, ask("other.test", denied))
        .await;
    assert_eq!(
        theirs.status,
        StatusCode::NO_CONTENT,
        "one organisation's rule refused a registration to another: {}",
        theirs.body
    );
    // What the script reads as no answer, and so registers the phone anyway: a realm nobody has, a source
    // that is no address, a body it did not mean.
    let nobody = ingest
        .push(path, Some("t0ken"), false, ask("nobody.test", denied))
        .await;
    assert_eq!(nobody.status, StatusCode::NOT_FOUND);
    let garbled = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("office.test", "not an address"),
        )
        .await;
    assert_eq!(garbled.status, StatusCode::BAD_REQUEST);
    let extra = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            json!({ "realm": "office.test", "source": denied, "organisation": other_id }),
        )
        .await;
    assert_eq!(
        extra.status,
        StatusCode::BAD_REQUEST,
        "a request naming its own organisation is refused rather than believed"
    );
    test.finish().await.expect("cleanup");
}

// ── voice sessions held by another node ─────────────────────────────────────────────────────────────────

/// The cluster network of the forwarding tests: loopback, where every node of these tests listens.
const CLUSTER_NETWORK: &str = "127.0.0.0/8";

impl App {
    /// This browser, at a server that runs as node `node` with a cluster address: its tokens name it, and a
    /// session request it does not hold is handed to the node the token names, on `peer_port` at that
    /// node's registered address, provided it is inside `network`.
    fn as_a_node(&self, node: &str, peer_port: u16, network: &str) -> Self {
        let node = siphon_pbx_core::instances::NodeId::parse(node).expect("a node id");
        let state = AppState {
            voice_sessions: Arc::new(siphon_pbx_core::voice_sessions::VoiceSessions::for_node(
                Some(node.clone()),
            )),
            voice_forwarding: Some(Arc::new(
                siphon_pbx_core::session_forwarding::Forwarding::new(
                    node.clone(),
                    peer_port,
                    vec![
                        siphon_pbx_core::trunks::SourceNetwork::parse_deployment_network(network)
                            .expect("a network"),
                    ],
                ),
            )),
            node,
            ..self.state.clone()
        };
        Self {
            router: router(state.clone()),
            state,
            host: self.host.clone(),
            cookie: self.cookie.clone(),
        }
    }

    /// A session request as a bot sends it, with `forwarded_by` as the forwarded header when given.
    async fn session_request(
        &mut self,
        path: &str,
        credential: &str,
        body: Option<Value>,
        forwarded_by: Option<&str>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri(path)
            .header(header::HOST, &self.host)
            .header(header::AUTHORIZATION, format!("Bearer {credential}"));
        if let Some(by) = forwarded_by {
            builder = builder.header(siphon_pbx_core::session_forwarding::FORWARDED_HEADER, by);
        }
        let body = match body {
            Some(body) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(body.to_string())
            }
            None => Body::empty(),
        };
        self.send(builder.body(body).unwrap()).await
    }
}

/// Register `node` as a live member reached at `address`.
async fn a_live_member(test: &TestDatabase, node: &str, address: &str) {
    siphon_pbx_core::instances::register(
        &test.database,
        &siphon_pbx_core::instances::NodeId::parse(node).expect("a node id"),
        &siphon_pbx_core::instances::Role {
            registers_trunks: true,
            cluster_address: Some(address.parse().expect("an address")),
        },
        "test",
        siphon_pbx_core::migrate::latest_version(),
    )
    .await
    .expect("register");
}

/// A session of `bot` on `app`, under a token `app` minted, as the live adapter opens one.
fn a_minted_session(
    app: &App,
    organisation: &str,
    bot: &str,
) -> (
    String,
    tokio::sync::mpsc::Receiver<siphon_pbx_core::voice_sessions::VoiceReport>,
) {
    let token = app.state.voice_sessions.mint().expect("minted");
    let reports = open_a_session(app, token.as_str(), organisation, bot);
    (token.as_str().to_owned(), reports)
}

/// Serve `router` on a loopback port of its own, as a node's listener does; its port.
async fn listening(router: Router) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("address").port();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    port
}

/// A node that answers every session request with `status` and records what it was sent: the method, the
/// path and every header, so a test can see what a forward carries and count whether one was made at all.
#[derive(Clone, Default)]
struct RecordingPeer {
    seen: Arc<std::sync::Mutex<Vec<SeenRequest>>>,
}

/// One request a [`RecordingPeer`] was sent: its method, path, headers and body.
type SeenRequest = (String, String, header::HeaderMap, String);

impl RecordingPeer {
    async fn serving(&self) -> u16 {
        let seen = Arc::clone(&self.seen);
        let answer = move |request: Request<Body>| {
            let seen = Arc::clone(&seen);
            async move {
                let method = request.method().to_string();
                let path = request.uri().path().to_owned();
                let headers = request.headers().clone();
                let body = to_bytes(request.into_body(), 64 * 1024)
                    .await
                    .expect("body");
                seen.lock().unwrap().push((
                    method.clone(),
                    path,
                    headers,
                    String::from_utf8_lossy(&body).into_owned(),
                ));
                if method == "POST" {
                    axum::response::Response::builder()
                        .status(StatusCode::NO_CONTENT)
                        .body(Body::empty())
                        .unwrap()
                } else {
                    axum::response::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(r#"{"call_id":"held-by-the-peer"}"#))
                        .unwrap()
                }
            }
        };
        listening(Router::new().fallback(answer)).await
    }

    fn count(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

#[tokio::test]
async fn a_bots_request_reaching_the_wrong_node_is_served_by_the_node_holding_its_session() {
    // Two nodes on one database. Node A holds the call's session and is reached at its cluster address on a
    // listener of its own, serving what a node serves the others there; node B is where the bot's request
    // lands. Nothing is faked between them: B reads the membership from the database and sends A the
    // request over the network, and A authenticates it as it would a direct one.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let mut office = office;
    let bot = a_voice_bot(&mut office, "Assistant").await;

    let node_a = office.as_a_node("node-a", 0, CLUSTER_NETWORK);
    let port = listening(siphon_pbx_api::cluster_router(node_a.state.clone())).await;
    let mut node_b = office.as_a_node("node-b", port, CLUSTER_NETWORK);
    a_live_member(&test, "node-a", "127.0.0.1").await;
    a_live_member(&test, "node-b", "127.0.0.1").await;

    let (token, mut reports) = a_minted_session(&node_a, &office_id, &bot);
    assert!(token.ends_with(".node-a"), "{token}");
    assert!(
        node_b
            .state
            .voice_sessions
            .owner(&siphon_pbx_core::voice_sessions::SessionToken::new(&token))
            .is_none()
    );

    // The brief, from node A, through node B.
    let brief = node_b
        .session_request(
            &format!("/voice/sessions/{token}"),
            "the-organisations-bot-secret",
            None,
            None,
        )
        .await;
    assert_eq!(brief.status, StatusCode::OK, "{}", brief.body);
    assert_eq!(brief.cache_control.as_deref(), Some("no-store"));
    assert_eq!(brief.body["instructions"], "Ask what the caller wants.");
    assert_eq!(
        brief.body["call_id"],
        format!("b2b-{token}@example.invalid")
    );

    // The report, to node A's waiting call, through node B.
    let reported = node_b
        .session_request(
            &format!("/voice/sessions/{token}/report"),
            "the-organisations-bot-secret",
            Some(json!({ "outcome": "chose", "option": "sales" })),
            None,
        )
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT, "{}", reported.body);
    assert_eq!(
        reports
            .try_recv()
            .expect("the report reached node A's call"),
        siphon_pbx_core::voice_sessions::VoiceReport::Chose {
            option: "sales".to_owned()
        }
    );

    // **Node A still authorises.** A wrong secret through node B is refused by node A, the way it is
    // refused there directly, and says nothing more than an unknown token does.
    let wrong = node_b
        .session_request(
            &format!("/voice/sessions/{token}"),
            "not-the-secret",
            None,
            None,
        )
        .await;
    assert_eq!(wrong.status, StatusCode::NOT_FOUND, "{}", wrong.body);
    assert_eq!(wrong.body, Value::Null);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_forward_carries_the_bots_credential_names_its_sender_and_happens_once_to_a_live_member()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, office) = onboard(&test).await;
    let peer = RecordingPeer::default();
    let port = peer.serving().await;
    let mut node_a = office.as_a_node("node-a", port, CLUSTER_NETWORK);
    a_live_member(&test, "node-a", "127.0.0.1").await;
    a_live_member(&test, "node-b", "127.0.0.1").await;
    let elsewhere = "0123456789abcdef0123456789abcdef.node-b";

    // THE POSITIVE CONTROL: a token naming node B, a live member, is handed to it once, with the bot's own
    // credential and this node's name, and its answer comes back.
    let brief = node_a
        .session_request(
            &format!("/voice/sessions/{elsewhere}"),
            "the-bots-secret",
            None,
            None,
        )
        .await;
    assert_eq!(brief.status, StatusCode::OK, "{}", brief.body);
    assert_eq!(brief.body["call_id"], "held-by-the-peer");
    assert_eq!(brief.cache_control.as_deref(), Some("no-store"));
    let reported = node_a
        .session_request(
            &format!("/voice/sessions/{elsewhere}/report"),
            "the-bots-secret",
            Some(json!({ "outcome": "finished" })),
            None,
        )
        .await;
    assert_eq!(reported.status, StatusCode::NO_CONTENT, "{}", reported.body);
    {
        let seen = peer.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let (method, path, headers, _) = &seen[0];
        assert_eq!(method, "GET");
        assert_eq!(path, &format!("/voice/sessions/{elsewhere}"));
        assert_eq!(headers[header::AUTHORIZATION], "Bearer the-bots-secret");
        assert_eq!(
            headers[siphon_pbx_core::session_forwarding::FORWARDED_HEADER],
            "node-a"
        );
        let (method, path, headers, body) = &seen[1];
        assert_eq!(method, "POST");
        assert_eq!(path, &format!("/voice/sessions/{elsewhere}/report"));
        assert_eq!(headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_str::<Value>(body).expect("json"),
            json!({ "outcome": "finished" })
        );
    }

    // **The loop guard.** The same request, already forwarded once, is answered here and never sent on.
    let looped = node_a
        .session_request(
            &format!("/voice/sessions/{elsewhere}"),
            "the-bots-secret",
            None,
            Some("node-b"),
        )
        .await;
    assert_eq!(looped.status, StatusCode::NOT_FOUND, "{}", looped.body);
    assert_eq!(peer.count(), 2, "a forwarded request was forwarded again");

    // A token naming no node, this node, or a node that is not a member is answered here.
    for token in [
        "0123456789abcdef0123456789abcdef",
        "0123456789abcdef0123456789abcdef.node-a",
        "0123456789abcdef0123456789abcdef.node-c",
    ] {
        let missed = node_a
            .session_request(
                &format!("/voice/sessions/{token}"),
                "the-bots-secret",
                None,
                None,
            )
            .await;
        assert_eq!(missed.status, StatusCode::NOT_FOUND, "{token}");
        assert_eq!(peer.count(), 2, "{token} was forwarded");
    }

    // A member whose cluster address is outside the cluster network is not sent the bot's credential.
    let mut narrow = office.as_a_node("node-a", port, "198.51.100.0/24");
    let outside = narrow
        .session_request(
            &format!("/voice/sessions/{elsewhere}"),
            "the-bots-secret",
            None,
            None,
        )
        .await;
    assert_eq!(outside.status, StatusCode::NOT_FOUND);
    assert_eq!(
        peer.count(),
        2,
        "a credential was sent outside the cluster network"
    );

    // A node without a cluster address forwards nothing, as a single node never did.
    let mut single = office;
    let alone = single
        .session_request(
            &format!("/voice/sessions/{elsewhere}"),
            "the-bots-secret",
            None,
            None,
        )
        .await;
    assert_eq!(alone.status, StatusCode::NOT_FOUND);
    assert_eq!(peer.count(), 2, "a node with no cluster address forwarded");

    // **The live-member check, on the database's own clock.** Node B stops beating: its row ages out of
    // membership, and the same request that was handed to it above is now answered here.
    test.database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE instances SET last_seen = now() - interval '1 hour' WHERE node_id = 'node-b'",
            &[],
        )
        .await
        .expect("aged");
    let lapsed = node_a
        .session_request(
            &format!("/voice/sessions/{elsewhere}"),
            "the-bots-secret",
            None,
            None,
        )
        .await;
    assert_eq!(lapsed.status, StatusCode::NOT_FOUND);
    assert_eq!(
        peer.count(),
        2,
        "a node that is no longer a member was forwarded to"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_minted_before_node_suffixes_existed_still_opens_its_session_on_a_clustered_node() {
    // A rolling upgrade: a call answered by the old release holds a token with no suffix. The node that holds
    // it serves it as it always did, and a node that does not answers 404 without asking anybody.
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let mut office = office;
    let bot = a_voice_bot(&mut office, "Assistant").await;
    let peer = RecordingPeer::default();
    let port = peer.serving().await;
    let mut node_a = office.as_a_node("node-a", port, CLUSTER_NETWORK);
    a_live_member(&test, "node-a", "127.0.0.1").await;
    let _session = open_a_session(&node_a, "0123456789abcdef", &office_id, &bot);
    let served = node_a
        .session_request(
            "/voice/sessions/0123456789abcdef",
            "the-organisations-bot-secret",
            None,
            None,
        )
        .await;
    assert_eq!(served.status, StatusCode::OK, "{}", served.body);
    let missed = node_a
        .session_request(
            "/voice/sessions/fedcba9876543210",
            "the-organisations-bot-secret",
            None,
            None,
        )
        .await;
    assert_eq!(missed.status, StatusCode::NOT_FOUND);
    assert_eq!(peer.count(), 0);
    test.finish().await.expect("cleanup");
}

// ── the deployment's own country and network rules ─────────────────────────────────────────────────────

/// The geo test databases: 192.0.2.0/24 is NL and AS64496, 198.51.100.0/24 DE and AS64497, 203.0.113.0/24
/// RU and AS64511, and nothing else is placed.
fn geo_fixture() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/e2e/fixtures/geoip")
}

fn geo_rules(countries_allow: &[&str], asns_deny: &[Value]) -> Value {
    json!({
        "countries": { "allow": countries_allow, "deny": [] },
        "asns": { "allow": [], "deny": asns_deny },
    })
}

#[tokio::test]
async fn the_deployments_geo_rules_refuse_a_place_on_every_site_and_leave_the_status_open() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, office) = onboard(&test).await;
    let mut console = operator.placing_addresses_with(Some(geo_fixture()));
    let mut office = office.placing_addresses_with(Some(geo_fixture()));
    let netherlands = "192.0.2.10";
    let germany = "198.51.100.7";

    // The state before any rule: both databases loaded, nothing ignored.
    let before = get_from(&mut console, "/api/v1/operator/security/geo", netherlands).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(before.body["configured"], true);
    assert_eq!(before.body["country"]["state"], "loaded");
    assert_eq!(before.body["country"]["database_type"], "GeoLite2-Country");
    assert_eq!(before.body["asn"]["state"], "loaded");
    assert_eq!(before.body["asn"]["build_epoch"], 1_792_800_000_u64);
    // And the address is served on both sites before the rule: what follows is the rule's.
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", germany)
            .await
            .status,
        StatusCode::OK
    );

    let set = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[]),
        netherlands,
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["rules"]["countries"]["allow"], json!(["NL"]));

    // A tenant site and the console alike: NL served, DE refused with the same code an organisation's
    // refusal has and a message that says whose rules they are.
    for (site, path) in [
        (&mut office, "/api/v1/organisation"),
        (&mut console, "/api/v1/operator/security/geo"),
    ] {
        let served = get_from(site, path, netherlands).await;
        assert_eq!(
            served.status,
            StatusCode::OK,
            "{path} from NL: {}",
            served.body
        );
        let refused = get_from(site, path, germany).await;
        assert_eq!(
            refused.status,
            StatusCode::FORBIDDEN,
            "{path} from DE: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "access_refused");
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("operator of this service")),
            "{}",
            refused.body
        );
    }
    // An IPv4 address written as IPv6 is the address it is.
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "::ffff:198.51.100.7")
            .await
            .status,
        StatusCode::FORBIDDEN
    );

    // The status stays open, and says so: on the console for the operator, on the organisation's
    // hostname with whose rules they are.
    let console_status = get_from(&mut console, "/api/v1/status", germany).await;
    assert_eq!(
        console_status.status,
        StatusCode::OK,
        "{}",
        console_status.body
    );
    assert_eq!(console_status.body["access_refused"], true);
    let office_status = get_from(&mut office, "/api/v1/status", germany).await;
    assert_eq!(
        office_status.status,
        StatusCode::OK,
        "{}",
        office_status.body
    );
    assert_eq!(office_status.body["access_refused"], true);
    assert_eq!(office_status.body["refused_by_deployment"], true);
    // The positive control for the flag: from NL it is false.
    let allowed_status = get_from(&mut office, "/api/v1/status", netherlands).await;
    assert_eq!(allowed_status.body["access_refused"], false);
    assert_eq!(allowed_status.body["refused_by_deployment"], false);
    // The brand's files stay open (no mark is set, so 404, never the refusal).
    assert_eq!(
        get_from(&mut office, "/api/v1/brand/mark", germany)
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    // Cleared, everyone is served again.
    let cleared = delete_from(&mut console, "/api/v1/operator/security/geo", netherlands).await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT, "{}", cleared.body);
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", germany)
            .await
            .status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_denied_network_and_unk_are_refused_and_their_neighbours_are_not() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, office) = onboard(&test).await;
    let mut console = operator.placing_addresses_with(Some(geo_fixture()));
    let mut office = office.placing_addresses_with(Some(geo_fixture()));
    let set = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&[], &[json!(64511), json!("UNK")]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["rules"]["asns"]["deny"], json!([64511, "UNK"]));
    for (address, expected) in [
        ("203.0.113.9", StatusCode::FORBIDDEN),
        // Loopback is placed nowhere, so it is UNK, which is denied by name.
        ("127.0.0.1", StatusCode::FORBIDDEN),
        ("198.51.100.7", StatusCode::OK),
        ("192.0.2.10", StatusCode::OK),
    ] {
        let reply = get_from(&mut office, "/api/v1/organisation", address).await;
        assert_eq!(reply.status, expected, "{address}: {}", reply.body);
    }
    // Allowing UNK by name lets it in under a country allow list that names nothing else it is in.
    let unk = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL", "UNK"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(unk.status, StatusCode::OK, "{}", unk.body);
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "127.0.0.1")
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "198.51.100.7")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_geo_rule_that_would_refuse_the_operator_making_it_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let mut console = operator.placing_addresses_with(Some(geo_fixture()));
    // From DE, an NL allow list would shut the operator out: refused, and nothing is stored.
    let refused = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[]),
        "198.51.100.7",
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "access_would_refuse_you");
    let state = get_from(
        &mut console,
        "/api/v1/operator/security/geo",
        "198.51.100.7",
    )
    .await;
    assert_eq!(state.status, StatusCode::OK, "{}", state.body);
    assert_eq!(state.body["rules"]["countries"]["allow"], json!([]));
    // A network deny that names the operator's own network is refused the same way.
    let own_network = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&[], &[json!(64497)]),
        "198.51.100.7",
    )
    .await;
    assert_eq!(
        own_network.status,
        StatusCode::CONFLICT,
        "{}",
        own_network.body
    );
    // The positive control: the same rules from NL are taken.
    let taken = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);

    // What the console's tests read, from what was answered here.
    let fixture = json!({ "status": taken.body, "refused": { "status": refused.status.as_u16(), "error": refused.body["error"] } });
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("json")
    );
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/geo.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/geo.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn without_a_database_a_geo_rule_is_refused_and_stored_rules_are_ignored_and_said_so() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, office) = onboard(&test).await;
    let mut without = operator.placing_addresses_with(None);
    let state = get_from(&mut without, "/api/v1/operator/security/geo", "192.0.2.10").await;
    assert_eq!(state.status, StatusCode::OK, "{}", state.body);
    assert_eq!(state.body["configured"], false);
    assert_eq!(state.body["country"]["state"], "absent");
    let refused = json_from(
        &mut without,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "geo_database_missing");

    // Written where the databases are, then read where they are not (a file removed later): the rules are
    // ignored, every address is served, and the state names what is ignored.
    let mut with = operator.placing_addresses_with(Some(geo_fixture()));
    let set = json_from(
        &mut with,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[json!(64511)]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    assert_eq!(set.body["ignored"], json!([]));
    let mut office_with = office.placing_addresses_with(Some(geo_fixture()));
    let mut office_without = office.placing_addresses_with(None);
    // The positive control: where the databases are loaded, DE is refused.
    assert_eq!(
        get_from(&mut office_with, "/api/v1/organisation", "198.51.100.7")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        get_from(&mut office_without, "/api/v1/organisation", "198.51.100.7")
            .await
            .status,
        StatusCode::OK
    );
    let ignored = get_from(
        &mut without,
        "/api/v1/operator/security/geo",
        "198.51.100.7",
    )
    .await;
    assert_eq!(ignored.status, StatusCode::OK, "{}", ignored.body);
    assert_eq!(ignored.body["ignored"], json!(["country", "asn"]));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_registration_from_a_place_the_geo_rules_refuse_is_refused_whatever_the_realm() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, office) = onboard(&test).await;
    let office_id = tenant_of(&test, "office.test").await;
    let set = operator
        .json(
            "PUT",
            &format!("/api/v1/operator/organisations/{office_id}/sip-domain"),
            json!({ "sip_domain": "office.test" }),
        )
        .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    let mut console = operator.placing_addresses_with(Some(geo_fixture()));
    let mut ingest = office
        .placing_addresses_with(Some(geo_fixture()))
        .with_registration_token("t0ken");
    let path = "/internal/registration-access";
    let ask = |realm: &str, source: &str| json!({ "realm": realm, "source": source });
    let rules = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(rules.status, StatusCode::OK, "{}", rules.body);
    let refused = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("office.test", "198.51.100.7"),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    // A realm no organisation has is no way around them: refused before the realm is looked at.
    let nobody = ingest
        .push(
            path,
            Some("t0ken"),
            false,
            ask("nobody.test", "198.51.100.7"),
        )
        .await;
    assert_eq!(nobody.status, StatusCode::FORBIDDEN);
    // The positive controls: from NL the realm registers, and a realm nobody has is still 404.
    let allowed = ingest
        .push(path, Some("t0ken"), false, ask("office.test", "192.0.2.10"))
        .await;
    assert_eq!(allowed.status, StatusCode::NO_CONTENT, "{}", allowed.body);
    let unknown = ingest
        .push(path, Some("t0ken"), false, ask("nobody.test", "192.0.2.10"))
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_geo_rule_saved_here_counts_at_once_though_this_server_keeps_a_copy_of_the_rules() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, office) = onboard(&test).await;
    // One copy, kept for its usual five seconds, shared by both sites as a running server shares it.
    let geo = Arc::new(siphon_pbx_core::geo::Geo::new(Arc::new(
        siphon_pbx_core::geo::GeoDatabases::new(Some(geo_fixture())),
    )));
    let state = AppState {
        geo,
        ..operator.state.clone()
    };
    let mut console = App {
        router: router(state.clone()),
        state: state.clone(),
        host: operator.host.clone(),
        cookie: operator.cookie.clone(),
    };
    let mut office = App {
        router: router(state.clone()),
        state,
        host: office.host.clone(),
        cookie: office.cookie.clone(),
    };
    // Served before any rule, which fills the copy with no rules.
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "198.51.100.7")
            .await
            .status,
        StatusCode::OK
    );
    let set = json_from(
        &mut console,
        "PUT",
        "/api/v1/operator/security/geo",
        geo_rules(&["NL"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(set.status, StatusCode::OK, "{}", set.body);
    // Refused straight away: the write forgot the copy, so the rule is not left waiting for it to run out.
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "198.51.100.7")
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let cleared = delete_from(&mut console, "/api/v1/operator/security/geo", "192.0.2.10").await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT);
    assert_eq!(
        get_from(&mut office, "/api/v1/organisation", "198.51.100.7")
            .await
            .status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

// ── the deployment's own address rules, which the TLS proxy enforces ──────────────────────────────────────

/// A stand-in for Caddy's admin API on the socket of a scratch proxy directory: it answers every load with
/// the status it is told to, and keeps what each load posted.
struct StandInCaddy {
    directory: siphon_pbx_core::caddy::ProxyDirectory,
    status: Arc<std::sync::atomic::AtomicU16>,
    loads: Arc<std::sync::Mutex<Vec<String>>>,
    /// Refuse by quoting the whole load back, the way a DNS provider plugin quotes a credential it refuses.
    echo: Arc<std::sync::atomic::AtomicBool>,
}

impl StandInCaddy {
    fn start(name: &str) -> Self {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let path =
            std::env::temp_dir().join(format!("pbx-api-proxy-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch directory");
        let directory = siphon_pbx_core::caddy::ProxyDirectory::new(path).expect("a plain path");
        let listener =
            tokio::net::UnixListener::bind(directory.admin_socket()).expect("bind the socket");
        let status = Arc::new(std::sync::atomic::AtomicU16::new(200));
        let loads = Arc::new(std::sync::Mutex::new(Vec::new()));
        let echo = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (answering, keeping, echoing) = (status.clone(), loads.clone(), echo.clone());
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 8192];
                while let Ok(count) = stream.read(&mut buffer).await {
                    if count == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length: usize = text[..end]
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse().ok())?
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let body = text.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                keeping.lock().unwrap().push(body.to_owned());
                let status = answering.load(std::sync::atomic::Ordering::SeqCst);
                let reply = if status == 200 {
                    String::new()
                } else if echoing.load(std::sync::atomic::Ordering::SeqCst) {
                    // Quoting the lines that carry a credential, as a DNS provider plugin quotes the token
                    // it refuses.
                    let quoted: Vec<&str> = body
                        .lines()
                        .map(str::trim)
                        .filter(|line| {
                            line.starts_with("api_token ") || line.starts_with("secret_access_key ")
                        })
                        .collect();
                    json!({ "error": format!("loading new config: refused: {}", quoted.join("; ")) })
                        .to_string()
                } else {
                    r#"{"error":"loading new config: refused by the stand-in"}"#.to_owned()
                };
                let answer = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        Self {
            directory,
            status,
            loads,
            echo,
        }
    }

    fn echo_refusals(&self) {
        self.echo.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn answer(&self, status: u16) {
        self.status
            .store(status, std::sync::atomic::Ordering::SeqCst);
    }

    fn loads(&self) -> Vec<String> {
        self.loads.lock().unwrap().clone()
    }
}

impl Drop for StandInCaddy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.directory.path());
    }
}

fn address_rules(allow: &[&str], deny: &[&str], console_allow: &[&str]) -> Value {
    json!({ "allow": allow, "deny": deny, "console_allow": console_allow })
}

const ADDRESSES: &str = "/api/v1/operator/security/addresses";

#[tokio::test]
async fn the_deployments_address_rules_are_loaded_into_the_proxy_as_they_are_saved() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("saved");
    let mut console = operator.with_a_proxy(&caddy);
    let operator_address = "192.0.2.10";

    let before = get_from(&mut console, ADDRESSES, operator_address).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(before.body["configured"], true);
    assert_eq!(before.body["console_host"], "pbx.test");
    assert_eq!(before.body["your_address"], operator_address);
    assert_eq!(
        before.body["rules"],
        json!({ "allow": [], "deny": [], "console_allow": [], "rate_limit": null })
    );
    assert!(caddy.loads().is_empty());

    let saved = json_from(
        &mut console,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["203.0.113.0/24"], &["192.0.2.0/24"]),
        operator_address,
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(
        saved.body["rules"],
        json!({ "allow": [], "deny": ["203.0.113.0/24"], "console_allow": ["192.0.2.0/24"], "rate_limit": null })
    );
    // What the proxy was given: the deny everywhere, and the console's list at the operator host.
    let loads = caddy.loads();
    assert_eq!(loads.len(), 1);
    assert!(
        loads[0].contains("\t@address_denied remote_ip 203.0.113.0/24\n"),
        "{}",
        loads[0]
    );
    assert!(
        loads[0].contains("\t\thost pbx.test\n\t\tnot remote_ip 192.0.2.0/24\n"),
        "{}",
        loads[0]
    );
    assert_eq!(
        std::fs::read_to_string(caddy.directory.config_file()).expect("the file"),
        loads[0]
    );

    // A network that holds every address is refused before the proxy is touched.
    let everything = json_from(
        &mut console,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["0.0.0.0/0"], &[]),
        operator_address,
    )
    .await;
    assert!(
        everything.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("holds every address")),
        "{}",
        everything.body
    );
    assert_eq!(
        everything.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        everything.body
    );
    assert_eq!(caddy.loads().len(), 1);

    // Reloading loads the stored rules again.
    let reloaded = json_from(
        &mut console,
        "POST",
        "/api/v1/operator/security/addresses/apply",
        json!({}),
        operator_address,
    )
    .await;
    assert_eq!(reloaded.status, StatusCode::OK, "{}", reloaded.body);
    assert_eq!(caddy.loads().len(), 2);
    assert_eq!(caddy.loads()[1], loads[0]);

    // Cleared, the proxy is given the default render.
    let cleared = delete_from(&mut console, ADDRESSES, operator_address).await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT, "{}", cleared.body);
    assert_eq!(
        caddy.loads().last().map(String::as_str),
        Some(
            include_str!("../../../deploy/caddy/Caddyfile")
                .replace(
                    "unix//proxy/",
                    &format!("unix/{}/", caddy.directory.path().display())
                )
                .as_str()
        )
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn address_rules_the_proxy_refuses_are_not_kept_and_say_why() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("refused");
    let mut console = operator.with_a_proxy(&caddy);
    let kept = address_rules(&[], &["203.0.113.0/24"], &[]);
    let saved = json_from(&mut console, "PUT", ADDRESSES, kept, "192.0.2.10").await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);

    caddy.answer(400);
    let refused = json_from(
        &mut console,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["198.51.100.0/24"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(refused.status, StatusCode::BAD_GATEWAY, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "proxy_refused");
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("refused by the stand-in")),
        "{}",
        refused.body
    );
    let state = get_from(&mut console, ADDRESSES, "192.0.2.10").await;
    assert_eq!(state.body["rules"]["deny"], json!(["203.0.113.0/24"]));
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn address_rules_that_would_shut_the_operator_out_of_the_console_are_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("lockout");
    let mut console = operator.with_a_proxy(&caddy);
    let from = "198.51.100.7";
    let mut first_refusal = None;
    for shutting_out in [
        address_rules(&[], &["198.51.100.0/24"], &[]),
        address_rules(&["192.0.2.0/24"], &[], &[]),
        address_rules(&[], &[], &["192.0.2.10"]),
    ] {
        let refused = json_from(&mut console, "PUT", ADDRESSES, shutting_out.clone(), from).await;
        assert_eq!(
            refused.status,
            StatusCode::CONFLICT,
            "{shutting_out}: {}",
            refused.body
        );
        assert_eq!(refused.body["error"]["code"], "access_would_refuse_you");
        first_refusal.get_or_insert(refused);
    }
    assert!(caddy.loads().is_empty());
    // The positive control: the console list that names the operator's own address is taken from it.
    let taken = json_from(
        &mut console,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["203.0.113.0/24"], &["198.51.100.0/24"]),
        from,
    )
    .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(caddy.loads().len(), 1);

    // A rate limit beside the lists, which the console's tests read too.
    let mut limited = address_rules(&[], &["203.0.113.0/24"], &["198.51.100.0/24"]);
    limited["rate_limit"] = json!({ "events": 300, "window_seconds": 60 });
    let taken = json_from(&mut console, "PUT", ADDRESSES, limited, from).await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);

    // What the console's tests read, from what was answered here.
    let refused = first_refusal.expect("a refusal");
    let fixture = json!({ "status": taken.body, "refused": { "status": refused.status.as_u16(), "error": refused.body["error"] } });
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("json")
    );
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/addresses.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/addresses.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_rate_limit_is_loaded_into_the_proxy_and_one_too_low_for_the_console_is_refused() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("limit");
    let mut console = operator.with_a_proxy(&caddy);
    let from = "192.0.2.10";
    let with_limit = |events: u32, window_seconds: u32| {
        let mut rules = address_rules(&[], &[], &[]);
        rules["rate_limit"] = json!({ "events": events, "window_seconds": window_seconds });
        rules
    };

    // Below the floor, in the window or a minute: refused, saying why, and the proxy is not touched.
    for (events, window_seconds) in [(99, 60), (100, 120)] {
        let refused = json_from(
            &mut console,
            "PUT",
            ADDRESSES,
            with_limit(events, window_seconds),
            from,
        )
        .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{events}/{window_seconds}: {}",
            refused.body
        );
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("at least 100")),
            "{}",
            refused.body
        );
    }
    // A field the limit does not have is refused rather than ignored.
    let mut unknown = with_limit(100, 60);
    unknown["rate_limit"]["burst"] = json!(5);
    let refused = json_from(&mut console, "PUT", ADDRESSES, unknown, from).await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert!(caddy.loads().is_empty());

    // The positive control: the floor itself is taken, stored and loaded into the proxy.
    let taken = json_from(&mut console, "PUT", ADDRESSES, with_limit(100, 60), from).await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(
        taken.body["rules"]["rate_limit"],
        json!({ "events": 100, "window_seconds": 60 })
    );
    assert_eq!(taken.body["rate_limit_bounds"]["min_events"], 100);
    assert_eq!(taken.body["rate_limit_bounds"]["ipv6_prefix"], 64);
    let loads = caddy.loads();
    assert_eq!(loads.len(), 1);
    assert!(
        loads[0].contains("\t\trate_limit {\n\t\t\tzone per_address {\n\t\t\t\tkey {remote_host}\n\t\t\t\tevents 100\n\t\t\t\twindow 60s\n"),
        "{}",
        loads[0]
    );
    let state = get_from(&mut console, ADDRESSES, from).await;
    assert_eq!(state.body["rules"]["rate_limit"]["events"], 100);

    // Clearing the rules removes the limit too, and the proxy is given the default render.
    let cleared = delete_from(&mut console, ADDRESSES, from).await;
    assert_eq!(cleared.status, StatusCode::NO_CONTENT, "{}", cleared.body);
    assert!(!caddy.loads().last().expect("a load").contains("rate_limit"));
    let state = get_from(&mut console, ADDRESSES, from).await;
    assert_eq!(state.body["rules"]["rate_limit"], Value::Null);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn without_a_proxy_the_address_rules_are_read_and_not_changed() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, _office) = onboard(&test).await;
    let state = get_from(&mut operator, ADDRESSES, "192.0.2.10").await;
    assert_eq!(state.status, StatusCode::OK, "{}", state.body);
    assert_eq!(state.body["configured"], false);
    for (method, path, body) in [
        (
            "PUT",
            ADDRESSES,
            Some(address_rules(&[], &["203.0.113.0/24"], &[])),
        ),
        ("DELETE", ADDRESSES, None),
        (
            "POST",
            "/api/v1/operator/security/addresses/apply",
            Some(json!({})),
        ),
    ] {
        let answer = match body {
            Some(body) => json_from(&mut operator, method, path, body, "192.0.2.10").await,
            None => delete_from(&mut operator, path, "192.0.2.10").await,
        };
        assert_eq!(
            answer.status,
            StatusCode::CONFLICT,
            "{method} {path}: {}",
            answer.body
        );
        assert_eq!(answer.body["error"]["code"], "proxy_not_configured");
    }
    // The positive control: the same write is taken by a server with a proxy.
    let caddy = StandInCaddy::start("none");
    let mut with = operator.with_a_proxy(&caddy);
    let taken = json_from(
        &mut with,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["203.0.113.0/24"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisation_cannot_read_or_change_the_deployments_address_rules() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, office) = onboard(&test).await;
    let caddy = StandInCaddy::start("tenant");
    let mut office = office.with_a_proxy(&caddy);
    let refused = json_from(
        &mut office,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["203.0.113.0/24"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    assert!(caddy.loads().is_empty());
    // The positive control, the same path on the same server: at the console it is taken.
    let mut console = operator.with_a_proxy(&caddy);
    let taken = json_from(
        &mut console,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["203.0.113.0/24"], &[]),
        "192.0.2.10",
    )
    .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(caddy.loads().len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn publishing_a_flow_that_claims_an_emergency_number_is_refused_with_the_reason() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    // 112 and 911, refused for everyone; 101, an ordinary number for this organisation; and the control.
    for (number, expected) in [
        ("112", "refused"),
        ("911", "refused"),
        ("101", "published"),
        ("+15550100", "published"),
    ] {
        let created = office
            .json(
                "POST",
                "/api/v1/flows",
                json!({ "name": format!("Line {number}") }),
            )
            .await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        let id = created.body["id"].as_str().expect("id").to_owned();
        let mut flow = closed_line();
        flow["name"] = json!(format!("Line {number}"));
        flow["nodes"][0]["block"]["numbers"] = json!([number]);
        let saved = office
            .json(
                "PUT",
                &format!("/api/v1/flows/{id}/draft"),
                json!({ "revision": 1, "flow": flow }),
            )
            .await;
        assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
        // The draft already says so, which is what the editor shows.
        let claimed = saved.body["validation"]["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue["code"] == "emergency_number_claimed");
        assert_eq!(claimed, expected == "refused", "{number}: {}", saved.body);
        let published = office
            .json(
                "POST",
                &format!("/api/v1/flows/{id}/publish"),
                json!({ "revision": 2 }),
            )
            .await;
        assert_eq!(
            published.body["result"], expected,
            "{number}: {}",
            published.body
        );
    }
    test.finish().await.expect("cleanup");
}

// ── recordings across calls ─────────────────────────────────────────────────────────────────────────

impl App {
    /// A GET of audio: its status, its content type and its bytes exactly, which `Reply` does not keep.
    /// With `token`, shaped as a program sends it (no cookie); without, as this browser does.
    async fn audio_bytes(
        &mut self,
        path: &str,
        token: Option<&str>,
    ) -> (StatusCode, String, Vec<u8>) {
        let request = match token {
            Some(token) => Request::builder()
                .method("GET")
                .uri(path)
                .header(header::HOST, &self.host)
                .header(header::AUTHORIZATION, format!("Bearer {token}")),
            None => self.builder("GET", path),
        }
        .body(Body::empty())
        .unwrap();
        let response = self
            .router
            .clone()
            .oneshot(connected(request))
            .await
            .expect("response");
        let status = response.status();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .map(|value| value.to_str().expect("ascii").to_owned())
            .unwrap_or_default();
        let bytes = to_bytes(response.into_body(), 16 * 1024 * 1024)
            .await
            .expect("body")
            .to_vec();
        (status, content_type, bytes)
    }
}

/// A finished call of `tenant`'s, started at `at`, with a recording stored as its first part. Answers the
/// call's id.
async fn a_recorded_call(
    test: &TestDatabase,
    tenant: &siphon_pbx_core::TenantId,
    sip_call_id: &str,
    at: jiff::Timestamp,
) -> String {
    let call_id = siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::instances::NodeId::default(),
        &siphon_pbx_core::calls::CallRecord {
            details: Default::default(),
            tenant: tenant.clone(),
            sip_call_id: sip_call_id.to_owned(),
            dialled_number: "+15550100".to_owned(),
            caller_number: "+15550142".to_owned(),
            caller_name: "Test Caller".to_owned(),
            caller_extension: None,
            flow_id: None,
            flow_version: 0,
            started_at: at,
            ended_at: at + jiff::SignedDuration::from_secs(30),
            final_code: Some(200),
            outcome: siphon_pbx_flow::executor::Outcome::HungUp {
                node: siphon_pbx_flow::ids::NodeId::from("bye"),
            },
            trace: Vec::new(),
            legs: Vec::new(),
        },
    )
    .await
    .expect("record the call");
    siphon_pbx_core::call_recordings::store(
        &test.database,
        tenant,
        &call_id,
        &siphon_pbx_core::call_recordings::NewPart {
            position: 1,
            started_at: at,
            key: &format!("key-{sip_call_id}"),
            format: siphon_pbx_core::call_recordings::Format::Wav,
            audio: &wav(),
        },
    )
    .await
    .expect("store the recording");
    call_id
}

/// Every recording id `app` lists, a page of `limit` at a time, following `next` to the end.
async fn every_recording(app: &mut App, limit: i64, filter: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..50 {
        let path = match &cursor {
            Some(cursor) => format!("/api/v1/recordings?limit={limit}{filter}&cursor={cursor}"),
            None => format!("/api/v1/recordings?limit={limit}{filter}"),
        };
        let page = app.get(&path).await;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        let items = page.body["recordings"]
            .as_array()
            .expect("recordings")
            .clone();
        assert!(items.len() <= usize::try_from(limit).expect("small"));
        ids.extend(
            items
                .iter()
                .map(|item| item["id"].as_str().expect("id").to_owned()),
        );
        match page.body["next"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => return ids,
        }
    }
    panic!("the list never ended");
}

#[tokio::test]
async fn recordings_are_listed_across_calls_paged_filtered_and_served_with_their_content_type() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let tenant = tenant_of(&test, "office.test").await;
    let their_tenant = tenant_of(&test, "other.test").await;
    let base: jiff::Timestamp = "2026-10-20T09:00:00Z".parse().expect("timestamp");
    let mut calls = Vec::new();
    for index in 0..5 {
        calls.push(
            a_recorded_call(
                &test,
                &tenant,
                &format!("listed-{index}@example.invalid"),
                base + jiff::SignedDuration::from_mins(index),
            )
            .await,
        );
    }
    let theirs = a_recorded_call(&test, &their_tenant, "theirs@example.invalid", base).await;

    let whole = office.get("/api/v1/recordings").await;
    assert_eq!(whole.status, StatusCode::OK, "{}", whole.body);
    let items = whole.body["recordings"]
        .as_array()
        .expect("recordings")
        .clone();
    assert_eq!(items.len(), 5, "the office's own five: {}", whole.body);
    assert_eq!(whole.body["next"], Value::Null);
    // Newest first, each with its call's facts and what it is.
    let newest = &items[0];
    assert_eq!(newest["call"]["id"], json!(calls[4]));
    assert_eq!(newest["call"]["sip_call_id"], "listed-4@example.invalid");
    assert_eq!(newest["call"]["caller_number"], "+15550142");
    assert_eq!(newest["call"]["called_number"], "+15550100");
    assert_eq!(newest["call"]["direction"], "inbound");
    assert_eq!(newest["call"]["duration_ms"], 30_000);
    assert!(newest["call"]["started_at"].is_string());
    assert_eq!(newest["source"], "own");
    assert_eq!(newest["format"], "wav");
    assert_eq!(newest["channels"], 1);
    assert_eq!(newest["position"], 1);
    assert_eq!(newest["duration_ms"], 1500);
    // Nothing the API cannot fill yet is in the answer.
    assert!(newest.get("transcript").is_none() && newest.get("summary").is_none());

    // Paged one, two and three at a time: the same recordings in the same order, each once.
    let in_order: Vec<String> = items
        .iter()
        .map(|item| item["id"].as_str().expect("id").to_owned())
        .collect();
    for limit in [1, 2, 3] {
        assert_eq!(
            every_recording(&mut office, limit, "").await,
            in_order,
            "pages of {limit}"
        );
    }

    // From is inclusive and to exclusive; source narrows by where the audio came from.
    let window = office
        .get("/api/v1/recordings?from=2026-10-20T09:01:00Z&to=2026-10-20T09:03:00Z")
        .await;
    assert_eq!(window.status, StatusCode::OK, "{}", window.body);
    let windowed: Vec<&str> = window.body["recordings"]
        .as_array()
        .expect("recordings")
        .iter()
        .map(|item| item["call"]["sip_call_id"].as_str().expect("call"))
        .collect();
    assert_eq!(
        windowed,
        vec!["listed-2@example.invalid", "listed-1@example.invalid"]
    );
    assert_eq!(
        every_recording(&mut office, 2, "&source=own").await.len(),
        5
    );
    assert!(
        every_recording(&mut office, 2, "&source=siprec")
            .await
            .is_empty()
    );
    for refused in [
        "/api/v1/recordings?source=elsewhere",
        "/api/v1/recordings?from=yesterday",
        "/api/v1/recordings?from=2026-10-20T10:00:00Z&to=2026-10-20T09:00:00Z",
        "/api/v1/recordings?limit=0",
        "/api/v1/recordings?limit=201",
        "/api/v1/recordings?cursor=not-a-cursor",
        "/api/v1/recordings?colour=blue",
    ] {
        assert!(
            office.get(refused).await.status.is_client_error(),
            "{refused} is refused"
        );
    }

    // One by id, and its audio: the same bytes the call's own route serves, as audio/wav.
    let id = newest["id"].as_str().expect("id").to_owned();
    let one = office.get(&format!("/api/v1/recordings/{id}")).await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    assert_eq!(&one.body, newest);
    let (status, content_type, bytes) = office
        .audio_bytes(&format!("/api/v1/recordings/{id}/audio"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "audio/wav");
    let (_, per_call_type, per_call) = office
        .audio_bytes(&format!("/api/v1/calls/{}/recording/1", calls[4]), None)
        .await;
    assert_eq!(bytes, per_call, "the same bytes by id as through the call");
    assert_eq!(per_call_type, "audio/wav");
    assert!(bytes.starts_with(b"RIFF"));

    // A recording stored as Ogg Opus is served as one, on both routes.
    {
        let connection = test.database.get().await.expect("connection");
        connection
            .execute(
                "UPDATE call_recordings SET format = 'ogg_opus' WHERE id = $1::text::uuid",
                &[&id],
            )
            .await
            .expect("an ogg recording");
    }
    let (_, ogg, _) = office
        .audio_bytes(&format!("/api/v1/recordings/{id}/audio"), None)
        .await;
    assert_eq!(ogg, "audio/ogg; codecs=opus");
    let (_, ogg_per_call, _) = office
        .audio_bytes(&format!("/api/v1/calls/{}/recording/1", calls[4]), None)
        .await;
    assert_eq!(ogg_per_call, "audio/ogg; codecs=opus");
    // The call's own list of parts says how each is encoded, so the console names a download for what it
    // is. Read after the row was changed above, so the answer follows the stored format; the call's other
    // routes were `wav` a moment ago, which is the control.
    let parts = office
        .get(&format!("/api/v1/calls/{}/recording", calls[4]))
        .await;
    assert_eq!(parts.status, StatusCode::OK, "{}", parts.body);
    assert_eq!(parts.body[0]["format"], "ogg_opus");
    assert_eq!(
        parts.body[0]["channels"], 1,
        "the channel count is the WAV's own"
    );
    assert_eq!(
        office.get(&format!("/api/v1/recordings/{id}")).await.body["format"],
        "ogg_opus"
    );

    // The other organisation lists only its own, and finds none of the office's by id.
    let their_list = other.get("/api/v1/recordings").await;
    let their_items = their_list.body["recordings"]
        .as_array()
        .expect("recordings")
        .clone();
    assert_eq!(their_items.len(), 1, "{}", their_list.body);
    assert_eq!(their_items[0]["call"]["id"], json!(theirs));
    assert_eq!(
        other.get(&format!("/api/v1/recordings/{id}")).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        other
            .audio_bytes(&format!("/api/v1/recordings/{id}/audio"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    // THE POSITIVE CONTROL: its own recording by id, which the office does not find either.
    let their_id = their_items[0]["id"].as_str().expect("id").to_owned();
    assert_eq!(
        other
            .get(&format!("/api/v1/recordings/{their_id}"))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        other
            .audio_bytes(&format!("/api/v1/recordings/{their_id}/audio"), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        office
            .get(&format!("/api/v1/recordings/{their_id}"))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // Without a session, nothing.
    assert_eq!(
        office
            .at("office.test")
            .get("/api/v1/recordings")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_token_with_recordings_read_lists_and_downloads_recordings_and_one_without_it_is_refused()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let tenant = tenant_of(&test, "office.test").await;
    let at: jiff::Timestamp = "2026-10-20T09:00:00Z".parse().expect("timestamp");
    let call = a_recorded_call(&test, &tenant, "for-a-receiver@example.invalid", at).await;
    let reader = token_with(&mut office, "Receiver", json!(["recordings:read"])).await;
    let flows_only = token_with(&mut office, "Flows", json!(["flows:read"])).await;
    let placer = token_with(&mut office, "Placer", json!(["calls:originate"])).await;
    let theirs = token_with(&mut other, "Theirs", json!(["recordings:read"])).await;
    // The scope reads back on the token list as it was issued.
    let listed = office.get("/api/v1/tokens").await;
    assert!(
        listed
            .body
            .as_array()
            .expect("tokens")
            .iter()
            .any(|token| token["name"] == "Receiver"
                && token["scopes"] == json!(["recordings:read"])),
        "{}",
        listed.body
    );

    let mut program = office.at("office.test");
    let page = program
        .as_a_backend("GET", "/api/v1/recordings", Some(&reader), None)
        .await;
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let items = page.body["recordings"]
        .as_array()
        .expect("recordings")
        .clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["call"]["id"], json!(call));
    let id = items[0]["id"].as_str().expect("id").to_owned();
    let one = program
        .as_a_backend(
            "GET",
            &format!("/api/v1/recordings/{id}"),
            Some(&reader),
            None,
        )
        .await;
    assert_eq!(one.status, StatusCode::OK, "{}", one.body);
    let (status, content_type, bytes) = program
        .audio_bytes(&format!("/api/v1/recordings/{id}/audio"), Some(&reader))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "audio/wav");
    let (_, _, through_the_session) = office
        .audio_bytes(&format!("/api/v1/recordings/{id}/audio"), None)
        .await;
    assert_eq!(bytes, through_the_session);

    // Tokens of the organisation without the scope are refused on every one of the three routes, with
    // the code that says why — beside the token with it succeeding on the same routes above.
    for token in [&flows_only, &placer] {
        for path in [
            "/api/v1/recordings".to_owned(),
            format!("/api/v1/recordings/{id}"),
            format!("/api/v1/recordings/{id}/audio"),
        ] {
            let refused = program.as_a_backend("GET", &path, Some(token), None).await;
            assert_eq!(
                refused.status,
                StatusCode::FORBIDDEN,
                "{path}: {}",
                refused.body
            );
            assert_eq!(error_code(&refused), "insufficient_scope");
        }
    }
    // An unknown token, and the other organisation's token on the office's hostname, are no token here.
    for token in ["spbx_0000000000000000", theirs.as_str()] {
        let refused = program
            .as_a_backend("GET", "/api/v1/recordings", Some(token), None)
            .await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{}", refused.body);
    }
    // The office's token on the other organisation's hostname is no token there; theirs is, and lists
    // nothing of the office's.
    let mut elsewhere = office.at("other.test");
    assert_eq!(
        elsewhere
            .as_a_backend("GET", "/api/v1/recordings", Some(&reader), None)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let their_page = elsewhere
        .as_a_backend("GET", "/api/v1/recordings", Some(&theirs), None)
        .await;
    assert_eq!(their_page.status, StatusCode::OK, "{}", their_page.body);
    assert_eq!(their_page.body["recordings"], json!([]));
    assert_eq!(
        elsewhere
            .as_a_backend(
                "GET",
                &format!("/api/v1/recordings/{id}"),
                Some(&theirs),
                None
            )
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // A token sent by a page in a browser is refused.
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/recordings")
        .header(header::HOST, "office.test")
        .header(header::AUTHORIZATION, format!("Bearer {reader}"))
        .header(header::ORIGIN, "http://office.test")
        .body(Body::empty())
        .unwrap();
    assert_eq!(program.send(request).await.status, StatusCode::FORBIDDEN);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_operator_acting_as_the_organisation_lists_recordings_but_cannot_hear_them() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = organisation_id(&mut operator, "office.test").await;
    let tenant = tenant_of(&test, "office.test").await;
    let at: jiff::Timestamp = "2026-10-20T09:00:00Z".parse().expect("timestamp");
    a_recorded_call(&test, &tenant, "carved-out@example.invalid", at).await;
    let mut inside = enter_as_the_operator(&mut operator, &id, "office.test").await;

    // The metadata is not carved out: which recordings there are, and of what.
    let listed = inside.get("/api/v1/recordings").await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let recording = listed.body["recordings"][0]["id"]
        .as_str()
        .expect("a recording")
        .to_owned();
    assert_eq!(
        inside
            .get(&format!("/api/v1/recordings/{recording}"))
            .await
            .status,
        StatusCode::OK
    );
    // The audio is.
    let refused = inside
        .get(&format!("/api/v1/recordings/{recording}/audio"))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(error_code(&refused), "call_content_in_a_view");
    // THE POSITIVE CONTROL: the organisation's own administrator hears it on the same route.
    let (status, _, bytes) = office
        .audio_bytes(&format!("/api/v1/recordings/{recording}/audio"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.starts_with(b"RIFF"));
    test.finish().await.expect("cleanup");
}

/// A page of recordings as the web app reads it, pinned to `web/src/api/recordings.fixture.json`: one
/// recording of two, so the page carries a `next`, and every field of a recording and its call reaches the
/// client as the server emits it.
#[tokio::test]
async fn a_page_of_recordings_is_the_shape_the_web_app_reads() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let tenant = tenant_of(&test, "office.test").await;
    let at: jiff::Timestamp = "2026-10-20T09:00:00Z".parse().expect("timestamp");
    a_recorded_call(&test, &tenant, "older@example.invalid", at).await;
    a_recorded_call(
        &test,
        &tenant,
        "newer@example.invalid",
        at + jiff::SignedDuration::from_mins(1),
    )
    .await;
    let reply = office.get("/api/v1/recordings?limit=1").await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let mut page = reply.body.clone();
    assert!(page["next"].is_string(), "{page}");
    // The only values that differ from run to run.
    page["next"] = json!("CURSOR");
    page["recordings"][0]["id"] = json!("00000000-0000-4000-8000-000000000001");
    page["recordings"][0]["call"]["id"] = json!("00000000-0000-4000-8000-000000000002");
    let expected = format!("{}\n", serde_json::to_string_pretty(&page).expect("json"));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/recordings.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/recordings.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );
    test.finish().await.expect("cleanup");
}

// ── an organisation's dialling plan, set by the operator ─────────────────────────────────────────────────────

/// Take `hostname`'s organisation back to having no dialling plan, as one created before a plan was required
/// has. No route can do it: that is the point of the refusal to remove one.
async fn without_a_plan(test: &TestDatabase, hostname: &str) -> String {
    let tenant = tenant_of(test, hostname).await;
    test.database
        .get()
        .await
        .expect("connection")
        .execute(
            "UPDATE tenants SET dialling_plan = NULL WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await
        .expect("plan cleared");
    tenant.as_str().to_owned()
}

#[tokio::test]
async fn an_operator_token_with_the_write_scope_gives_an_organisation_without_a_plan_one() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = without_a_plan(&test, "office.test").await;
    let (writer, _) = operator_token(
        &mut operator,
        "Provisioning",
        &["organisations:read", "organisations:write"],
    )
    .await;
    let (reader, _) = operator_token(&mut operator, "Reader", &["organisations:read"]).await;
    let path = format!("/api/v1/operator/organisations/{id}/dialling-plan");

    // The list flags it, for the console and for a program alike.
    let listed = operator
        .as_a_program("GET", "/api/v1/operator/organisations", &reader, None)
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let row = listed
        .body
        .as_array()
        .expect("organisations")
        .iter()
        .find(|row| row["id"] == id.as_str())
        .expect("the organisation is listed")
        .clone();
    assert_eq!(row["dialling_plan"], Value::Null, "{row}");

    // Read with the read scope, in exactly the organisation route's shape.
    let before = operator.as_a_program("GET", &path, &reader, None).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(before.body, json!({ "plan": null }));
    assert_eq!(
        office.get("/api/v1/organisation/dialling-plan").await.body,
        before.body
    );

    // A token that may only read may not set it, and nothing changes.
    let refused = operator
        .as_a_program("PUT", &path, &reader, Some(json!({ "plan": a_plan() })))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "missing_scope");
    assert_eq!(
        operator.get(&path).await.body,
        json!({ "plan": null }),
        "the refused write changed nothing"
    );

    // The same request with the write scope sets it: the control that makes the refusal about the scope.
    let saved = operator
        .as_a_program("PUT", &path, &writer, Some(json!({ "plan": a_plan() })))
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body, json!({ "plan": a_plan() }));
    // The organisation sees it, and its row in the list carries it.
    assert_eq!(
        office.get("/api/v1/organisation/dialling-plan").await.body,
        json!({ "plan": a_plan() })
    );
    assert_eq!(
        operator
            .get(&format!("/api/v1/operator/organisations/{id}"))
            .await
            .body["dialling_plan"],
        a_plan()
    );

    // Recorded in the organisation's own log as the operator, naming the token.
    let entries = operator_audit(&mut operator, "organisation.dialling_plan_updated").await;
    let entry = entries
        .iter()
        .find(|entry| entry["organisation_id"] == id.as_str() && entry["token"].is_string())
        .unwrap_or_else(|| panic!("no entry by the token: {entries:?}"));
    assert_eq!(entry["actor_kind"], "operator", "{entry}");
    assert_eq!(entry["actor"], "Robin Hale", "{entry}");
    assert_eq!(entry["token"], "Provisioning", "{entry}");
    assert_eq!(entry["subject"], "99", "{entry}");
    let own = office.get("/api/v1/audit").await;
    assert_eq!(own.status, StatusCode::OK, "{}", own.body);
    assert_eq!(own.body[0]["action"], "organisation.dialling_plan_updated");
    assert_eq!(own.body[0]["actor_kind"], "operator");
    assert_eq!(own.body[0]["token"], "Provisioning", "{}", own.body);

    // In the console's own session it is recorded naming no token.
    let mut replaced = a_plan();
    replaced["country_code"] = json!("98");
    let in_session = operator
        .json("PUT", &path, json!({ "plan": replaced }))
        .await;
    assert_eq!(in_session.status, StatusCode::OK, "{}", in_session.body);
    let entries = operator_audit(&mut operator, "organisation.dialling_plan_updated").await;
    assert_eq!(entries[0]["subject"], "98", "{entries:?}");
    assert_eq!(entries[0]["token"], Value::Null, "{entries:?}");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operator_route_refuses_a_dialling_plan_exactly_as_the_organisation_route_does() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let id = tenant_of(&test, "office.test").await.as_str().to_owned();
    let path = format!("/api/v1/operator/organisations/{id}/dialling-plan");
    // An extension 113, so a plan naming 113 an emergency number collides with it.
    let extension = office
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": "113", "name": "Front desk", "voicemail": false }),
        )
        .await;
    assert_eq!(extension.status, StatusCode::CREATED, "{}", extension.body);
    let mut colliding = a_plan();
    colliding["emergency_numbers"] = json!(["112", "113"]);

    for body in [
        json!({ "plan": null }),
        json!({}),
        json!({ "plan": { "country_code": "abc", "national_prefix": "0", "international_prefix": "00" } }),
        json!({ "plan": colliding }),
        json!({ "plan": a_plan(), "extra": true }),
    ] {
        let theirs = office
            .json("PUT", "/api/v1/organisation/dialling-plan", body.clone())
            .await;
        let ours = operator.json("PUT", &path, body.clone()).await;
        assert!(
            theirs.status.is_client_error(),
            "{body}: {} {}",
            theirs.status,
            theirs.body
        );
        assert_eq!(ours.status, theirs.status, "{body}: {}", ours.body);
        assert_eq!(ours.body, theirs.body, "{body}");
    }
    // Nothing was written by any of them: the plan the organisation was created with stands.
    assert_eq!(operator.get(&path).await.body, json!({ "plan": a_plan() }));
    // And a usable plan is taken by both: the control on the loop above.
    let mut usable = a_plan();
    usable["country_code"] = json!("98");
    assert_eq!(
        operator
            .json("PUT", &path, json!({ "plan": usable }))
            .await
            .status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn an_organisations_dialling_plan_at_the_operator_address_is_the_operators_alone() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (_other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;
    let other_id = tenant_of(&test, "other.test").await.as_str().to_owned();
    let path = format!("/api/v1/operator/organisations/{other_id}/dialling-plan");

    // The control: the operator reads and sets it.
    assert_eq!(operator.get(&path).await.status, StatusCode::OK);
    // Another organisation's administrator, at their own address, reaches nothing there: answered as a route
    // that does not exist, so the answer says nothing about the organisation.
    for reply in [
        office.get(&path).await,
        office.json("PUT", &path, json!({ "plan": a_plan() })).await,
    ] {
        assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
        assert_eq!(reply.body["error"]["code"], "not_found", "{}", reply.body);
    }
    // An organisation that does not exist, and an id that is no id, are not found, as on the sibling routes.
    for missing in ["00000000-0000-4000-8000-000000000000", "not-an-id"] {
        let path = format!("/api/v1/operator/organisations/{missing}/dialling-plan");
        let read = operator.get(&path).await;
        assert_eq!(read.status, StatusCode::NOT_FOUND, "{}", read.body);
        let written = operator
            .json("PUT", &path, json!({ "plan": a_plan() }))
            .await;
        assert_eq!(written.status, StatusCode::NOT_FOUND, "{}", written.body);
        let sibling = operator
            .json(
                "PUT",
                &format!("/api/v1/operator/organisations/{missing}/sip-domain"),
                json!({ "sip_domain": "missing.example.com" }),
            )
            .await;
        assert_eq!(written.body, sibling.body, "{missing}");
    }
    test.finish().await.expect("cleanup");
}

// ── the deployment's wildcard certificate, which the TLS proxy obtains through a DNS provider ──────────────

const CERTIFICATE: &str = "/api/v1/operator/security/certificate";

/// Visibly fake credentials of each provider's form.
const FAKE_CLOUDFLARE_TOKEN: &str = "cfut_FAKEtokenFORtestsONLYnotREAL0123456789";
const FAKE_SECRET_ACCESS_KEY: &str = "FAKEsecretFORtestsONLYnotREAL0000000000+/";

fn cloudflare_wildcard(base: &str) -> Value {
    json!({ "base": base, "provider": "cloudflare", "api_token": FAKE_CLOUDFLARE_TOKEN })
}

#[tokio::test]
async fn the_wildcard_certificate_is_loaded_into_the_proxy_and_its_credential_never_comes_back() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("wildcard");
    let mut console = operator.with_a_proxy(&caddy);
    let from = "192.0.2.10";

    let before = get_from(&mut console, CERTIFICATE, from).await;
    assert_eq!(before.status, StatusCode::OK, "{}", before.body);
    assert_eq!(before.body["wildcard"], Value::Null);
    assert_eq!(before.body["issuer"], "acme");

    let saved = json_from(
        &mut console,
        "PUT",
        CERTIFICATE,
        cloudflare_wildcard("wild.test"),
        from,
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    assert_eq!(saved.body["wildcard"]["site"], "*.wild.test");
    assert_eq!(saved.body["wildcard"]["secret_stored"], true);
    // The proxy was given the wildcard's site, credential and all, and the file it restarts on says the same.
    let loads = caddy.loads();
    assert_eq!(loads.len(), 1);
    assert!(loads[0].contains("\n*.wild.test {\n"), "{}", loads[0]);
    assert!(loads[0].contains(&format!("api_token {FAKE_CLOUDFLARE_TOKEN}")));
    // Never sent back, in the answer to the write or to a read.
    let read = get_from(&mut console, CERTIFICATE, from).await;
    for body in [&saved.body, &read.body] {
        assert!(!body.to_string().contains(FAKE_CLOUDFLARE_TOKEN), "{body}");
    }
    // The positive control: the read is the stored setting.
    assert_eq!(read.body["wildcard"]["base"], "wild.test");

    // An address-rule write restates the wildcard, since a load replaces the whole configuration.
    let ruled = json_from(
        &mut console,
        "PUT",
        ADDRESSES,
        address_rules(&[], &["203.0.113.0/24"], &[]),
        from,
    )
    .await;
    assert_eq!(ruled.status, StatusCode::OK, "{}", ruled.body);
    let last = caddy.loads().last().cloned().expect("a load");
    assert!(last.contains("\n*.wild.test {\n"), "{last}");
    assert!(
        last.contains("@address_denied remote_ip 203.0.113.0/24"),
        "{last}"
    );

    // A write with no token keeps the stored one.
    let kept = json_from(
        &mut console,
        "PUT",
        CERTIFICATE,
        json!({ "base": "wild.test", "provider": "cloudflare" }),
        from,
    )
    .await;
    assert_eq!(kept.status, StatusCode::OK, "{}", kept.body);
    assert!(
        caddy
            .loads()
            .last()
            .is_some_and(|load| load.contains(&format!("api_token {FAKE_CLOUDFLARE_TOKEN}")))
    );

    // Removed, the proxy is given the render without it.
    let removed = delete_from(&mut console, CERTIFICATE, from).await;
    assert_eq!(removed.status, StatusCode::NO_CONTENT, "{}", removed.body);
    let last = caddy.loads().last().cloned().expect("a load");
    assert!(!last.contains("wild.test"), "{last}");
    assert!(!last.contains(FAKE_CLOUDFLARE_TOKEN), "{last}");
    let again = delete_from(&mut console, CERTIFICATE, from).await;
    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_proxy_refusal_that_quotes_a_credential_is_answered_without_it_and_keeps_nothing() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("wildcard-refused");
    let mut console = operator.with_a_proxy(&caddy);
    caddy.echo_refusals();
    caddy.answer(400);
    for (written, secret) in [
        (cloudflare_wildcard("wild.test"), FAKE_CLOUDFLARE_TOKEN),
        (
            json!({
                "base": "wild.test", "provider": "route53", "region": "eu-central-1",
                "access_key_id": "AKIAFAKEFORTESTS0000", "secret_access_key": FAKE_SECRET_ACCESS_KEY,
            }),
            FAKE_SECRET_ACCESS_KEY,
        ),
    ] {
        let refused = json_from(&mut console, "PUT", CERTIFICATE, written, "192.0.2.10").await;
        assert_eq!(refused.status, StatusCode::BAD_GATEWAY, "{}", refused.body);
        assert_eq!(refused.body["error"]["code"], "proxy_refused");
        let message = refused.body["error"]["message"]
            .as_str()
            .expect("a message");
        assert!(!message.contains(secret), "{message}");
        // The positive control: the stand-in did quote the load, and the credential was in it.
        assert!(
            message.contains(&format!(
                "refused: {} {}",
                if secret == FAKE_CLOUDFLARE_TOKEN {
                    "api_token"
                } else {
                    "secret_access_key"
                },
                siphon_pbx_core::caddy::REDACTED
            )),
            "{message}"
        );
        assert!(
            caddy
                .loads()
                .last()
                .is_some_and(|load| load.contains(secret))
        );
    }
    let state = get_from(&mut console, CERTIFICATE, "192.0.2.10").await;
    assert_eq!(state.body["wildcard"], Value::Null, "{}", state.body);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_malformed_credential_is_refused_without_being_repeated_before_the_proxy_is_touched() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("wildcard-malformed");
    let mut console = operator.with_a_proxy(&caddy);
    let malformed = "FAKE-but-malformed {token}";
    let refused = json_from(
        &mut console,
        "PUT",
        CERTIFICATE,
        json!({ "base": "wild.test", "provider": "cloudflare", "api_token": malformed }),
        "192.0.2.10",
    )
    .await;
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    assert!(!refused.body.to_string().contains("FAKE-but-malformed"));
    assert!(caddy.loads().is_empty());
    // The positive control: the same write with a token of the form is taken and loaded. Its base sits under
    // the console, pbx.test, which is allowed: only a base the console sits one label under is refused.
    let taken = json_from(
        &mut console,
        "PUT",
        CERTIFICATE,
        cloudflare_wildcard("tenants.pbx.test"),
        "192.0.2.10",
    )
    .await;
    assert_eq!(taken.status, StatusCode::OK, "{}", taken.body);
    assert_eq!(caddy.loads().len(), 1);
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_name_the_wildcard_covers_gets_no_certificate_of_its_own_and_a_name_outside_it_still_does()
 {
    let test = TestDatabase::migrated().await.expect("test database");
    let (operator, _office) = onboard(&test).await;
    let caddy = StandInCaddy::start("wildcard-gate");
    let mut console = operator.with_a_proxy(&caddy);
    let organisation = tenant_of(&test, "office.test").await;
    let added = console
        .json(
            "POST",
            &format!(
                "/api/v1/operator/organisations/{}/hostnames",
                organisation.as_str()
            ),
            json!({ "hostname": "team.wild.test" }),
        )
        .await;
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    // Before the wildcard: the organisation's name under the base is issued on demand, as any hostname is.
    assert_eq!(
        certificate_allowed(&console, "?domain=team.wild.test").await,
        StatusCode::OK
    );
    let saved = json_from(
        &mut console,
        "PUT",
        CERTIFICATE,
        cloudflare_wildcard("wild.test"),
        "192.0.2.10",
    )
    .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    // Under the base: never a certificate of its own, so never in the transparency logs.
    assert_eq!(
        certificate_allowed(&console, "?domain=team.wild.test").await,
        StatusCode::NOT_FOUND
    );
    // Outside it, exactly as before: the organisation's other hostname, and the console.
    assert_eq!(
        certificate_allowed(&console, "?domain=office.test").await,
        StatusCode::OK
    );
    assert_eq!(
        certificate_allowed(&console, "?domain=pbx.test").await,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

// ── transfer destinations ───────────────────────────────────────────────────────────────────────────

fn transfer_settings(destinations: Value, allow_any_number: bool) -> Value {
    json!({ "destinations": destinations, "allow_any_number": allow_any_number })
}

async fn create_extension(app: &mut App, number: &str) {
    let created = app
        .json(
            "POST",
            "/api/v1/extensions",
            json!({ "number": number, "name": format!("Desk {number}"), "voicemail": false }),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
}

/// A draft whose one voice block narrows its bot to `destinations`, saved over the API as the editor saves
/// one. The saved draft's validation, as the editor reads it.
async fn save_a_voice_draft(app: &mut App, destinations: Value) -> Value {
    let name = format!("Assistant line {destinations}");
    let created = app
        .json("POST", "/api/v1/flows", json!({ "name": name }))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let flow_id = created.body["id"].as_str().expect("id").to_owned();
    let flow = json!({
        "name": name,
        "nodes": [
            { "id": "inbound", "position": { "x": 0, "y": 0 }, "block": { "type": "inbound", "numbers": ["+15550109"] } },
            { "id": "bot", "position": { "x": 200, "y": 0 }, "block": { "type": "voice_bot",
                "instructions": "Help the caller.", "max_secs": 300, "destinations": destinations } },
            { "id": "bye", "position": { "x": 400, "y": 0 }, "block": { "type": "hang_up" } }
        ],
        "edges": [
            { "from": "inbound", "port": "next", "to": "bot" },
            { "from": "bot", "port": "completed", "to": "bye" },
            { "from": "bot", "port": "unavailable", "to": "bye" }
        ]
    });
    let saved = app
        .json(
            "PUT",
            &format!("/api/v1/flows/{flow_id}/draft"),
            json!({ "revision": 1, "flow": flow }),
        )
        .await;
    assert_eq!(saved.status, StatusCode::OK, "{}", saved.body);
    saved.body["validation"].clone()
}

fn issue_codes(validation: &Value) -> Vec<String> {
    validation["issues"]
        .as_array()
        .expect("issues")
        .iter()
        .map(|issue| issue["code"].as_str().expect("code").to_owned())
        .collect()
}

#[tokio::test]
async fn an_administrator_sets_transfer_destinations_checked_against_its_own_directory() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _other_id) =
        onboard_other(&mut operator, "other.test", "them@example.com").await;
    create_extension(&mut office, "301").await;
    create_extension(&mut office, "303").await;
    create_extension(&mut other, "302").await;
    let path = "/api/v1/settings/transfer-destinations";

    // Nothing until one is set, and the operator does not forbid any number.
    let empty = office.get(path).await;
    assert_eq!(empty.status, StatusCode::OK, "{}", empty.body);
    assert_eq!(
        empty.body,
        json!({
            "destinations": [], "allow_any_number": false, "any_number_permitted": true,
            "hold_prompt": null
        })
    );

    // Another organisation's extension is not a target this one may name, nor is one nobody has.
    for target in [
        json!({ "extension": "302" }),
        json!({ "ring_group": ["301", "302"] }),
        json!({ "extension": "999" }),
        json!({ "number": "call me" }),
    ] {
        let refused = office
            .json(
                "PUT",
                path,
                transfer_settings(
                    json!([{ "name": "support", "description": "Support", "target": target, "modes": ["cold"] }]),
                    false,
                ),
            )
            .await;
        assert_eq!(
            refused.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{target}: {}",
            refused.body
        );
    }
    // The positive control: the organisation's own extension, a number and its own ring.
    let settings = transfer_settings(
        json!([
            { "name": "support", "description": "Problems with something already bought",
              "target": { "extension": "301" }, "modes": ["warm", "cold"] },
            { "name": "sales", "description": "Buying something new",
              "target": { "number": "+15550188" }, "modes": ["cold"] },
            { "name": "desks", "description": "Anyone at the front desk",
              "target": { "ring_group": ["301", "303"] }, "modes": ["cold", "refer"] }
        ]),
        true,
    );
    let written = office.json("PUT", path, settings).await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    // Modes come back as a set in one order, whatever order they were written in.
    assert_eq!(
        written.body["destinations"][0]["modes"],
        json!(["cold", "warm"])
    );
    assert_eq!(written.body["allow_any_number"], true);
    let read = office.get(path).await;
    assert_eq!(read.body, written.body);

    // Another organisation reads its own, empty, list: nothing of the office's.
    let theirs = other.get(path).await;
    assert_eq!(theirs.status, StatusCode::OK, "{}", theirs.body);
    assert_eq!(theirs.body["destinations"], json!([]));
    assert!(
        !theirs.body.to_string().contains("support"),
        "{}",
        theirs.body
    );

    // In the organisation's own audit log, by name and never by number.
    let log = office.get("/api/v1/audit?limit=1").await;
    assert_eq!(log.body[0]["action"], "transfer-destinations.replaced");
    assert_eq!(log.body[0]["actor"], "Alex Morgan");
    let subject = log.body[0]["subject"].as_str().expect("subject");
    assert!(subject.contains("support (cold/warm)"), "{subject}");
    assert!(!subject.contains("5550188"), "{subject}");

    // An extension a destination leads to cannot be deleted from under it; one none leads to can.
    create_extension(&mut office, "304").await;
    let held = office.delete("/api/v1/extensions/303").await;
    assert_eq!(held.status, StatusCode::CONFLICT, "{}", held.body);
    assert!(
        held.body.to_string().contains("transfer destination"),
        "{}",
        held.body
    );
    let free = office.delete("/api/v1/extensions/304").await;
    assert!(free.status.is_success(), "{}", free.body);

    // A flow names its block's destinations: a listed name validates, one the organisation does not list does
    // not, and removing a destination a draft names is refused.
    let named = save_a_voice_draft(&mut office, json!(["support"])).await;
    assert!(
        !issue_codes(&named).contains(&"unknown_transfer_destination".to_owned()),
        "{named}"
    );
    let unknown = save_a_voice_draft(&mut office, json!(["billing"])).await;
    assert!(
        issue_codes(&unknown).contains(&"unknown_transfer_destination".to_owned()),
        "{unknown}"
    );
    let dropped = office
        .json(
            "PUT",
            path,
            transfer_settings(
                json!([{ "name": "sales", "description": "Buying something new",
                         "target": { "number": "+15550188" }, "modes": ["cold"] }]),
                false,
            ),
        )
        .await;
    assert_eq!(dropped.status, StatusCode::CONFLICT, "{}", dropped.body);
    assert!(
        dropped.body.to_string().contains("support"),
        "{}",
        dropped.body
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn the_operator_forbids_any_number_for_every_organisation_and_its_named_destinations_stay() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let path = "/api/v1/settings/transfer-destinations";
    // One of each kind of target the app draws, on the extensions every new organisation starts with.
    let some_number = |allow: bool| {
        transfer_settings(
            json!([
                { "name": "sales", "description": "Buying something new",
                  "target": { "number": "+15550188" }, "modes": ["cold"] },
                { "name": "support", "description": "Problems with something already bought",
                  "target": { "extension": "201" }, "modes": ["cold", "warm"] },
                { "name": "desks", "description": "Anyone at the front desk",
                  "target": { "ring_group": ["201", "202"] }, "modes": ["refer"] }
            ]),
            allow,
        )
    };
    // Allowed by default: the organisation turns it on.
    assert_eq!(
        operator.get("/api/v1/operator/transfer-policy").await.body,
        json!({ "organisations_may_allow_any_number": true })
    );
    let on = office.json("PUT", path, some_number(true)).await;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);

    // The operator forbids it.
    let forbidden = operator
        .json(
            "PUT",
            "/api/v1/operator/transfer-policy",
            json!({ "organisations_may_allow_any_number": false }),
        )
        .await;
    assert_eq!(forbidden.status, StatusCode::OK, "{}", forbidden.body);
    let entries = operator_audit(
        &mut operator,
        "transfer_policy.organisations_may_allow_any_number",
    )
    .await;
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["subject"], "off");

    // What the organisation had stays stored, read as not permitted.
    let read = office.get(path).await;
    assert_eq!(read.body["allow_any_number"], true);
    assert_eq!(read.body["any_number_permitted"], false);
    // It cannot be turned on while forbidden...
    let refused = office.json("PUT", path, some_number(true)).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "any_number_not_allowed");
    // ...while the same destinations with it off are taken.
    let off = office.json("PUT", path, some_number(false)).await;
    assert_eq!(off.status, StatusCode::OK, "{}", off.body);
    assert_eq!(off.body["destinations"][0]["name"], "sales");

    // The fixture the app's tests read: a set of settings and the refusal, as answered here.
    let fixture = json!({
        "settings": on.body,
        "forbidden": off.body,
        "refused": { "status": refused.status.as_u16(), "error": refused.body["error"] },
    });
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&fixture).expect("json")
    );
    let fixture_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../web/src/api/transfer-destinations.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&fixture_path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&fixture_path).unwrap_or_default();
    assert!(
        actual == expected,
        "web/src/api/transfer-destinations.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
    );

    // Allowed again, the organisation turns it on again.
    let allowed = operator
        .json(
            "PUT",
            "/api/v1/operator/transfer-policy",
            json!({ "organisations_may_allow_any_number": true }),
        )
        .await;
    assert_eq!(allowed.status, StatusCode::OK, "{}", allowed.body);
    assert_eq!(
        office.json("PUT", path, some_number(true)).await.status,
        StatusCode::OK
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_provisioning_token_sets_an_organisations_destinations_recorded_in_the_organisations_log()
{
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let office_id = organisation_id(&mut operator, "office.test").await;
    let (writer, _) = operator_token(&mut operator, "Provisioning", &["organisations:write"]).await;
    let (reader, _) = operator_token(&mut operator, "Reader", &["organisations:read"]).await;
    let path = format!("/api/v1/operator/organisations/{office_id}/transfer-destinations");
    let body = transfer_settings(
        json!([{ "name": "sales", "description": "Buying something new",
                 "target": { "number": "+15550188" }, "modes": ["cold", "warm"] }]),
        false,
    );

    // A token that only reads cannot write them...
    let refused = operator
        .as_a_program("PUT", &path, &reader, Some(body.clone()))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(refused.body["error"]["code"], "missing_scope");
    // ...and the one with the write scope does.
    let written = operator
        .as_a_program("PUT", &path, &writer, Some(body))
        .await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    assert_eq!(written.body["destinations"][0]["name"], "sales");
    let read = operator.as_a_program("GET", &path, &reader, None).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.body, written.body);
    // The organisation reads them as its own, and its own audit log says the operator set them.
    let own = office.get("/api/v1/settings/transfer-destinations").await;
    assert_eq!(own.body, written.body);
    let log = office.get("/api/v1/audit?limit=1").await;
    assert_eq!(
        log.body[0]["action"], "transfer-destinations.replaced",
        "{}",
        log.body
    );
    assert_eq!(log.body[0]["actor_kind"], "operator", "{}", log.body);

    // The deployment-wide policy is not a token's to change.
    let policy = operator
        .as_a_program(
            "PUT",
            "/api/v1/operator/transfer-policy",
            &writer,
            Some(json!({ "organisations_may_allow_any_number": false })),
        )
        .await;
    assert_eq!(policy.status, StatusCode::FORBIDDEN, "{}", policy.body);
    assert_eq!(policy.body["error"]["code"], "session_only");
    // An organisation that does not exist is a 404, not an empty list.
    let missing = operator
        .as_a_program(
            "GET",
            "/api/v1/operator/organisations/00000000-0000-4000-8000-000000000000/transfer-destinations",
            &reader,
            None,
        )
        .await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    test.finish().await.expect("cleanup");
}

/// A stand-in for siphon-sip's admin API that answers every request with `status` and `body`, on a real
/// socket. Returns its base URL.
fn fake_admin(status: u16, body: String) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
    let base_url = format!("http://{}", listener.local_addr().expect("its address"));
    std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(1) => head.push(byte[0]),
                    _ => break,
                }
            }
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    base_url
}

fn gateway_group(name: &str, up: u32, total: u32, missed: u32) -> Value {
    json!({
        "name": name,
        "algorithm": "weighted",
        "up": up,
        "total": total,
        "failure_threshold": 3,
        "inbound_limit": null,
        "destinations": (0..total).map(|_| json!({
            "uri": "sip:192.0.2.10:5060",
            "address": "192.0.2.10:5060",
            "transport": "UDP",
            "healthy": up > 0,
            "checks_missed": missed,
            "weight": 1,
            "priority": 1,
            "attrs": {}
        })).collect::<Vec<_>>()
    })
}

#[tokio::test]
async fn trunk_health_reports_each_state_and_only_the_organisations_own_groups() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (mut operator, mut office) = onboard(&test).await;
    let (mut other, _) = onboard_other(&mut operator, "other.test", "other@example.com").await;

    let mut ids = std::collections::HashMap::new();
    for (name, direction, network) in [
        ("Healthy", "outbound", "198.51.100.0/26"),
        ("Down", "both", "198.51.100.64/26"),
        ("Unresolved", "outbound", "198.51.100.128/26"),
        ("Missing", "both", "198.51.100.192/26"),
        ("Inbound", "inbound", "203.0.113.0/26"),
    ] {
        let mut settings = address_trunk(name, &[network]);
        settings["direction"] = json!(direction);
        let created = office.json("POST", "/api/v1/trunks", settings).await;
        assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
        ids.insert(name, created.body["id"].as_str().expect("id").to_owned());
    }
    let theirs = other
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Theirs", &["203.0.113.64/26"]),
        )
        .await;
    assert_eq!(theirs.status, StatusCode::CREATED, "{}", theirs.body);
    let theirs = theirs.body["id"].as_str().expect("id").to_owned();

    // One admin answer holding the office's groups, another organisation's, the Teams group, and a group
    // for the inbound-only trunk that siphon-sip would never really report.
    let admin = fake_admin(
        200,
        json!([
            gateway_group(&ids["Down"], 0, 2, 2),
            gateway_group(&ids["Healthy"], 1, 1, 0),
            gateway_group(&ids["Unresolved"], 0, 0, 0),
            gateway_group(&theirs, 1, 1, 0),
            gateway_group(&ids["Inbound"], 1, 1, 0),
            gateway_group(siphon_pbx_core::config::TEAMS_GATEWAY_GROUP, 1, 3, 0),
        ])
        .to_string(),
    );
    let mut reading_office = office.reading_siphon_sip_at(&admin);
    let health = reading_office.get("/api/v1/trunks/health").await;
    assert_eq!(health.status, StatusCode::OK, "{}", health.body);
    assert_eq!(health.cache_control.as_deref(), Some("no-store"));
    assert_eq!(health.body["configured"], json!(true));
    let entries = health.body["value"].as_array().expect("a list");
    let of = |name: &str| {
        entries
            .iter()
            .find(|entry| entry["trunk_id"] == json!(ids[name]))
            .unwrap_or_else(|| panic!("no entry for {name}: {entries:?}"))
    };
    assert_eq!(of("Healthy")["state"], "healthy");
    assert_eq!(of("Healthy")["up"], 1);
    assert_eq!(of("Down")["state"], "down");
    assert_eq!(of("Down")["checks_missed"], 2);
    assert_eq!(of("Down")["failure_threshold"], 3);
    assert_eq!(of("Unresolved")["state"], "no_address");
    assert_eq!(of("Missing")["state"], "no_address");
    assert_eq!(of("Missing")["total"], Value::Null);
    assert_eq!(of("Inbound")["state"], "not_served");
    // Exactly the five trunks of this organisation: neither the other organisation's trunk nor the Teams
    // group is in the answer, while the office's own are (the positive control above).
    assert_eq!(entries.len(), 5, "{entries:?}");
    assert!(
        !entries
            .iter()
            .any(|entry| entry["trunk_id"] == json!(theirs)),
        "another organisation's trunk is listed"
    );

    // And the other organisation, against the same admin answer, sees its own and none of the office's.
    let mut reading_other = other.reading_siphon_sip_at(&admin);
    let health = reading_other.get("/api/v1/trunks/health").await;
    let entries = health.body["value"].as_array().expect("a list");
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_eq!(entries[0]["trunk_id"], json!(theirs));
    assert_eq!(entries[0]["state"], "healthy");
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn trunk_health_says_so_when_siphon_sip_cannot_be_asked() {
    let test = TestDatabase::migrated().await.expect("test database");
    let (_operator, mut office) = onboard(&test).await;
    let created = office
        .json(
            "POST",
            "/api/v1/trunks",
            address_trunk("Carrier", &["198.51.100.0/24"]),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);

    // No admin API configured: said as itself, with no value.
    let none = office.get("/api/v1/trunks/health").await;
    assert_eq!(none.status, StatusCode::OK, "{}", none.body);
    assert_eq!(none.body["configured"], json!(false));
    assert_eq!(none.body["value"], Value::Null);

    // Configured and refusing: unavailable with a reason, still a 200 reading and no value.
    let mut refusing =
        office.reading_siphon_sip_at(&fake_admin(500, r#"{"error":"boom"}"#.to_owned()));
    let broken = refusing.get("/api/v1/trunks/health").await;
    assert_eq!(broken.status, StatusCode::OK, "{}", broken.body);
    assert_eq!(broken.body["configured"], json!(true));
    assert!(
        broken.body["unavailable"].as_str().is_some(),
        "{}",
        broken.body
    );
    assert_eq!(broken.body["value"], Value::Null);

    // The positive control: the same trunk, asked of an admin API that answers, has a value.
    let mut answering = office.reading_siphon_sip_at(&fake_admin(200, "[]".to_owned()));
    let read = answering.get("/api/v1/trunks/health").await;
    assert_eq!(read.body["unavailable"], Value::Null, "{}", read.body);
    assert_eq!(read.body["value"].as_array().map(Vec::len), Some(1));
    test.finish().await.expect("cleanup");
}
