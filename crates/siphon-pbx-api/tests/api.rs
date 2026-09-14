//! The API as a browser uses it: setup with the one-time code, a session cookie, the changing-request
//! header, configuration, and a flow from draft to a simulated call.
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
use siphon_pbx_core::testing::TestDatabase;
use tower::ServiceExt;

const CODE: &str = "0123456789abcdef";

struct App {
    router: Router,
    state: AppState,
    cookie: Option<String>,
}

struct Reply {
    status: StatusCode,
    set_cookie: Option<String>,
    body: Value,
}

impl App {
    fn new(test: &TestDatabase) -> Self {
        let state = AppState {
            database: test.database.clone(),
            setup: Arc::new(SetupGate::open(CODE.to_owned())),
            secure_cookies: false,
            release: "test",
            metrics: Arc::new(Metrics::default()),
            live_calls: Arc::new(siphon_pbx_core::live_calls::LiveCalls::default()),
        };
        Self {
            router: router(state.clone()),
            state,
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
        let set_cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .map(|value| value.to_str().expect("ascii").to_owned());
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
            body,
        }
    }

    fn builder(&self, method: &str, path: &str) -> axum::http::request::Builder {
        let mut builder = Request::builder().method(method).uri(path);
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

fn setup_body(code: &str) -> Value {
    json!({
        "code": code,
        "setup": {
            "organisation": { "name": "Example Office", "time_zone": "Europe/Amsterdam" },
            "administrator": { "name": "Alex Morgan", "email": "admin@example.com", "password": "correct horse battery staple" },
            "extensions": { "first": "201", "count": 3, "names": ["Alex Morgan", "Sam Carter", "Reception"] }
        }
    })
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
async fn setup_needs_the_code_and_the_header_and_happens_once() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut app = App::new(&test);
    let status = app.get("/api/v1/status").await;
    assert_eq!(status.body["setup_required"], true);

    let no_header = Request::builder()
        .method("POST")
        .uri("/api/v1/setup")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(setup_body(CODE).to_string()))
        .unwrap();
    assert_eq!(app.send(no_header).await.status, StatusCode::FORBIDDEN);

    let wrong = app
        .json("POST", "/api/v1/setup", setup_body("ffffffffffffffff"))
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    assert_eq!(wrong.body["error"]["code"], "setup_code");

    let done = app.json("POST", "/api/v1/setup", setup_body(CODE)).await;
    assert_eq!(done.status, StatusCode::CREATED, "{}", done.body);
    let cookie = done.set_cookie.expect("session cookie");
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert_eq!(done.body["user"]["name"], "Alex Morgan");
    assert_eq!(done.body["organisation"]["time_zone"], "Europe/Amsterdam");

    let again = app.json("POST", "/api/v1/setup", setup_body(CODE)).await;
    assert_eq!(again.status, StatusCode::FORBIDDEN, "the code works once");
    assert_eq!(
        app.get("/api/v1/status").await.body["setup_required"],
        false
    );

    let extensions = app.get("/api/v1/extensions").await;
    assert_eq!(extensions.status, StatusCode::OK);
    assert_eq!(extensions.body.as_array().expect("list").len(), 3);

    let out = app.delete("/api/v1/session").await;
    assert_eq!(out.status, StatusCode::NO_CONTENT);
    assert_eq!(
        app.get("/api/v1/extensions").await.status,
        StatusCode::UNAUTHORIZED
    );
    let wrong_password = app
        .json(
            "POST",
            "/api/v1/session",
            json!({ "email": "admin@example.com", "password": "nope" }),
        )
        .await;
    assert_eq!(wrong_password.status, StatusCode::UNAUTHORIZED);
    let back = app
        .json(
            "POST",
            "/api/v1/session",
            json!({ "email": "admin@example.com", "password": "correct horse battery staple" }),
        )
        .await;
    assert_eq!(back.status, StatusCode::OK);
    assert_eq!(
        app.get("/api/v1/system").await.body["schema_version"],
        siphon_pbx_core::migrate::latest_version(),
        "the API reports the schema this release is at"
    );
    test.finish().await.expect("cleanup");
}

#[tokio::test]
async fn a_flow_is_built_published_and_simulated_over_the_api() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut app = App::new(&test);
    assert_eq!(
        app.json("POST", "/api/v1/setup", setup_body(CODE))
            .await
            .status,
        StatusCode::CREATED
    );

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
    let mut app = App::new(&test);
    assert_eq!(
        app.json("POST", "/api/v1/setup", setup_body(CODE))
            .await
            .status,
        StatusCode::CREATED
    );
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
        json!({ "email": "admin@example.com", "password": "correct horse battery staple" }),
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

#[tokio::test]
async fn a_finished_call_is_read_back_by_its_call_id() {
    let test = TestDatabase::migrated().await.expect("test database");
    let mut app = App::new(&test);
    assert_eq!(
        app.json("POST", "/api/v1/setup", setup_body(CODE))
            .await
            .status,
        StatusCode::CREATED
    );
    assert_eq!(
        app.get("/api/v1/system").await.body["live_calls"],
        json!({ "configured": false, "connected": false })
    );

    let created = app
        .json("POST", "/api/v1/flows", json!({ "name": "Main line" }))
        .await;
    assert!(created.status.is_success(), "{}", created.body);
    let flow_id = created.body["id"].as_str().expect("flow id").to_owned();
    let tenant: String = test
        .database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT id::text FROM tenants", &[])
        .await
        .expect("tenant")
        .get(0);
    let at: jiff::Timestamp = "2026-09-16T15:28:00Z".parse().expect("timestamp");
    siphon_pbx_core::calls::record(
        &test.database,
        &siphon_pbx_core::calls::CallRecord {
            tenant: siphon_pbx_core::TenantId::new(tenant),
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
    use siphon_pbx_core::{capture, hostnames, invites, operators, organisation, setup, tenants};

    let test = TestDatabase::migrated().await.expect("test database");
    let mut office = App::new(&test);
    assert_eq!(
        office
            .json("POST", "/api/v1/setup", setup_body(CODE))
            .await
            .status,
        StatusCode::CREATED
    );
    let database = &test.database;
    let office_tenant: String = database
        .get()
        .await
        .expect("connection")
        .query_one("SELECT id::text FROM tenants", &[])
        .await
        .expect("the one organisation so far")
        .get(0);

    // A second organisation, set up in storage, whose administrator signs in over the API.
    let issuer = operators::create_first(
        database,
        &operators::NewOperator {
            name: "Robin Hale".to_owned(),
            email: "operator@example.com".to_owned(),
            password: "correct horse battery staple".to_owned(),
        },
    )
    .await
    .expect("operator");
    let other_organisation = organisation::Organisation {
        name: "Other Office".to_owned(),
        time_zone: siphon_pbx_flow::schedule::ZoneName::new("Europe/Amsterdam").expect("zone"),
    };
    let other = tenants::create(database, &other_organisation)
        .await
        .expect("second organisation");
    hostnames::add(
        database,
        &other,
        &hostnames::Hostname::parse("other.test").expect("hostname"),
        &hostnames::Hostname::parse("pbx.test").expect("hostname"),
    )
    .await
    .expect("hostname");
    let invite = invites::issue(database, &other, "other@example.com", &issuer)
        .await
        .expect("invite");
    invites::accept(
        database,
        &other,
        &invite.token,
        &setup::TenantSetup {
            organisation: other_organisation,
            administrator: setup::InvitedAdministrator {
                name: "Sam Carter".to_owned(),
                password: "correct horse battery staple".to_owned(),
            },
            extensions: None,
        },
    )
    .await
    .expect("accept");
    let mut other_office = App::new(&test);
    assert!(
        other_office
            .json(
                "POST",
                "/api/v1/session",
                json!({ "email": "other@example.com", "password": "correct horse battery staple" }),
            )
            .await
            .status
            .is_success()
    );

    // One call, captured and claimed by the first organisation.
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
            &siphon_pbx_core::TenantId::new(office_tenant),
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
