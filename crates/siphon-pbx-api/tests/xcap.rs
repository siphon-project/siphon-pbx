//! The XCAP listener as the IMS front-end uses it: who may call, which line the asserted identities name,
//! and the HTTP semantics of RFC 4825 over the simservs document. Every refusal sits beside the request that
//! is the same but for the thing refused, which succeeds.
//!
//! Needs the `postgres-tests` feature and SIPHON_PBX_TEST_DATABASE_URL.

#![cfg(feature = "postgres-tests")]
// Test helpers unwrap: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use siphon_pbx_api::{XCAP_MAX_BODY_BYTES, XcapState, xcap_router};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::extensions::{self, NewExtension};
use siphon_pbx_core::ims_lines::{self, NewImsLine};
use siphon_pbx_core::operators::{self, NewOperator, SessionOperator};
use siphon_pbx_core::organisation::Organisation;
use siphon_pbx_core::tenants;
use siphon_pbx_core::testing::TestDatabase;
use siphon_pbx_core::trunks::SourceNetwork;
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;
use tower::ServiceExt;

const TOKEN: &str = "3f9a0c5e7b1d4a6e8f20c1d3b5a79e46";
const TRUSTED: &str = "198.51.100.0/24";
/// A front-end inside the trusted network.
const FRONT_END: IpAddr = IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7));
/// An address outside it.
const STRANGER: IpAddr = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 9));

const DOCUMENT: &str = "application/vnd.etsi.simservs+xml";
const ELEMENT: &str = "application/xcap-el+xml";
const ATTRIBUTE: &str = "application/xcap-att+xml";

/// 201's public identity, and the tel form of the same number.
const IMPU_201: &str = "sip:+15550101@ims.example.test";
const TEL_201: &str = "tel:+15550101";
const IMPU_202: &str = "sip:+15550102@ims.example.test";
/// What a handset without an ISIM uses as its XUI: a temporary public identity bound to no line.
const TEMPORARY: &str = "sip:001010000000001@ims.mnc001.mcc001.3gppnetwork.org";

const RULES_PATH: &str = "simservs/communication-diversion/cp:ruleset";

struct Server {
    test: TestDatabase,
    tenant: TenantId,
    router: Router,
}

async fn set_up() -> Server {
    let test = TestDatabase::migrated().await.expect("test database");
    let database = &test.database;
    let operator = SessionOperator {
        operator_id: operators::create_first(
            database,
            &NewOperator {
                name: "Robin Hale".to_owned(),
                email: "operator@example.com".to_owned(),
                password: "correct horse battery staple".to_owned(),
            },
        )
        .await
        .expect("operator"),
        name: "Robin Hale".to_owned(),
        email: "operator@example.com".to_owned(),
        via_token: None,
    };
    let tenant = tenants::create(
        database,
        &operator,
        &Organisation {
            name: "Example Office".to_owned(),
            time_zone: ZoneName::new("Europe/Amsterdam").unwrap(),
        },
        &NumberPlan {
            country_code: "99".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        },
    )
    .await
    .expect("organisation");
    for (number, impu) in [("201", IMPU_201), ("202", IMPU_202)] {
        extensions::create(
            database,
            Actor::Operator(&operator),
            &tenant,
            &NewExtension {
                number: ExtensionId::from(number),
                name: format!("Desk {number}"),
                voicemail: false,
            },
        )
        .await
        .expect("extension");
        ims_lines::bind(
            database,
            &operator,
            &tenant,
            number,
            &NewImsLine {
                impu: impu.to_owned(),
                msisdn: None,
                desk_impi: None,
            },
        )
        .await
        .expect("bind");
    }
    let state = XcapState::new(
        database.clone(),
        TOKEN,
        vec![SourceNetwork::parse_deployment_network(TRUSTED).unwrap()],
    );
    Server {
        test,
        tenant,
        router: xcap_router(state),
    }
}

impl Server {
    async fn forwarding(&self, number: &str) -> siphon_pbx_core::extensions::CallForwarding {
        extensions::get(
            &self.test.database,
            &self.tenant,
            &ExtensionId::from(number),
        )
        .await
        .expect("extension")
        .forwarding
    }

    async fn withholds(&self, number: &str) -> bool {
        extensions::get(
            &self.test.database,
            &self.tenant,
            &ExtensionId::from(number),
        )
        .await
        .expect("extension")
        .withhold_caller_id
    }

    async fn rejects_anonymous(&self, number: &str) -> bool {
        extensions::get(
            &self.test.database,
            &self.tenant,
            &ExtensionId::from(number),
        )
        .await
        .expect("extension")
        .reject_anonymous
    }

    async fn send(&self, call: Call) -> Reply {
        let mut builder = Request::builder().method(call.method).uri(call.uri);
        if let Some(token) = &call.token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        if let Some(asserted) = &call.asserted {
            builder = builder.header("x-3gpp-asserted-identity", asserted);
        }
        if let Some(content_type) = call.content_type {
            builder = builder.header(header::CONTENT_TYPE, content_type);
        }
        for (name, value) in &call.headers {
            builder = builder.header(*name, value);
        }
        let mut request = builder.body(Body::from(call.body)).expect("request");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(call.peer, 40000)));
        let response = self
            .router
            .clone()
            .oneshot(request)
            .await
            .expect("response");
        let (parts, body) = response.into_parts();
        Reply {
            status: parts.status,
            headers: parts.headers,
            body: String::from_utf8(to_bytes(body, usize::MAX).await.expect("body").to_vec())
                .expect("utf-8"),
        }
    }

    async fn finish(self) {
        self.test.finish().await.expect("cleanup");
    }
}

struct Reply {
    status: StatusCode,
    headers: header::HeaderMap,
    body: String,
}

impl Reply {
    fn etag(&self) -> String {
        self.headers
            .get(header::ETAG)
            .expect("an ETag")
            .to_str()
            .unwrap()
            .to_owned()
    }

    fn header(&self, name: header::HeaderName) -> Option<&str> {
        self.headers.get(name).map(|value| value.to_str().unwrap())
    }
}

/// A request as the front-end sends it, until a test changes one thing about it.
struct Call {
    method: &'static str,
    uri: String,
    token: Option<String>,
    asserted: Option<String>,
    peer: IpAddr,
    content_type: Option<&'static str>,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

fn document_uri(xui: &str) -> String {
    format!("/simservs.ngn.etsi.org/users/{}/simservs.xml", encoded(xui))
}

fn node_uri(xui: &str, selector: &str) -> String {
    format!(
        "{}/~~/{}?xmlns(cp=urn:ietf:params:xml:ns:common-policy)",
        document_uri(xui),
        // The selector as the front-end forwards it: slashes and brackets stay, the rest is escaped.
        encoded(selector)
            .replace("%2F", "/")
            .replace("%5B", "[")
            .replace("%5D", "]")
    )
}

fn quoted_set(identities: &[&str]) -> String {
    identities
        .iter()
        .map(|identity| format!("\"{identity}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Call {
    fn to(method: &'static str, uri: String) -> Self {
        Self {
            method,
            uri,
            token: Some(TOKEN.to_owned()),
            asserted: Some(quoted_set(&[IMPU_201, TEL_201])),
            peer: FRONT_END,
            content_type: None,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// A GET of 201's whole document.
    fn get() -> Self {
        Self::to("GET", document_uri(IMPU_201))
    }

    /// A PUT of `body` as 201's whole document.
    fn put(body: &str) -> Self {
        Self::to("PUT", document_uri(IMPU_201)).with_body(DOCUMENT, body)
    }

    fn with_body(mut self, content_type: &'static str, body: &str) -> Self {
        self.content_type = Some(content_type);
        self.body = body.as_bytes().to_vec();
        self
    }

    fn asserting(mut self, identities: &[&str]) -> Self {
        self.asserted = Some(quoted_set(identities));
        self
    }

    fn from(mut self, peer: IpAddr) -> Self {
        self.peer = peer;
        self
    }

    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }
}

fn document(timer: u32, rules: &str) -> String {
    format!(
        r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><communication-diversion active="true"><NoReplyTimer>{timer}</NoReplyTimer><cp:ruleset>{rules}</cp:ruleset></communication-diversion></simservs>"#
    )
}

fn rule(id: &str, condition: &str, target: &str) -> String {
    format!(
        r#"<cp:rule id="{id}"><cp:conditions>{condition}</cp:conditions><cp:actions><forward-to><target>{target}</target></forward-to></cp:actions></cp:rule>"#
    )
}

fn always_to(target: &str) -> String {
    document(20, &rule("a", "", target))
}

#[tokio::test]
async fn the_asserted_identities_must_name_the_documents_line_and_the_line_alone_decides_the_tenant()
 {
    let server = set_up().await;
    // The refusal: 202 asserted on 201's document.
    let refused = server
        .send(Call::put(&always_to("tel:+15550177")).asserting(&[IMPU_202]))
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.body, "");
    assert_eq!(server.forwarding("201").await.always, None);
    assert_eq!(server.forwarding("202").await.always, None);
    // The positive control: the same request asserted as 201 goes through, and the forward changed.
    let written = server.send(Call::put(&always_to("tel:+15550177"))).await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    assert_eq!(
        server.forwarding("201").await.always.as_deref(),
        Some("+15550177")
    );
    assert_eq!(server.forwarding("202").await.always, None);
    server.finish().await;
}

#[tokio::test]
async fn a_temporary_identity_is_a_valid_xui_when_the_set_it_is_asserted_in_names_one_line() {
    let server = set_up().await;
    let temporary_set = [TEMPORARY, IMPU_201];
    let read = server
        .send(Call::to("GET", document_uri(TEMPORARY)).asserting(&temporary_set))
        .await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(read.header(header::CONTENT_TYPE), Some(DOCUMENT));
    // The document is 201's: a write through the temporary XUI lands on 201.
    let written = server
        .send(
            Call::to("PUT", document_uri(TEMPORARY))
                .asserting(&temporary_set)
                .with_body(DOCUMENT, &always_to("tel:+15550177")),
        )
        .await;
    assert_eq!(written.status, StatusCode::OK, "{}", written.body);
    assert_eq!(
        server.forwarding("201").await.always.as_deref(),
        Some("+15550177")
    );
    // An XUI that is not one of the asserted identities is refused, bound to a line or not.
    for xui in [
        "sip:001010000000002@ims.mnc001.mcc001.3gppnetwork.org",
        IMPU_202,
    ] {
        let stranger = server
            .send(Call::to("GET", document_uri(xui)).asserting(&temporary_set))
            .await;
        assert_eq!(stranger.status, StatusCode::FORBIDDEN, "{xui}");
    }
    // A set that binds two different lines is refused, whichever of them is the XUI.
    let two_lines = [IMPU_201, IMPU_202];
    for xui in [IMPU_201, IMPU_202] {
        let ambiguous = server
            .send(Call::to("GET", document_uri(xui)).asserting(&two_lines))
            .await;
        assert_eq!(ambiguous.status, StatusCode::FORBIDDEN, "{xui}");
    }
    // A set that binds no line at all is refused.
    let unbound = server
        .send(Call::to("GET", document_uri(TEMPORARY)).asserting(&[TEMPORARY]))
        .await;
    assert_eq!(unbound.status, StatusCode::FORBIDDEN);
    // The tel and the sip form of one number are one line: that set is accepted.
    let one_line = server
        .send(Call::get().asserting(&[IMPU_201, TEL_201]))
        .await;
    assert_eq!(one_line.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn the_intended_identity_header_is_never_read() {
    let server = set_up().await;
    // The refusal: 202 asserted, 201 intended. The intended identity does not turn the assertion into one.
    let refused = server
        .send(
            Call::get()
                .asserting(&[IMPU_202])
                .header("x-3gpp-intended-identity", IMPU_201),
        )
        .await;
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    // The control: 201 asserted, 202 intended, still 201's document.
    let own = server
        .send(Call::get().header("x-3gpp-intended-identity", IMPU_202))
        .await;
    assert_eq!(own.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn an_asserted_identity_header_that_is_missing_repeated_or_malformed_is_refused() {
    let server = set_up().await;
    let mut none = Call::get();
    none.asserted = None;
    assert_eq!(server.send(none).await.status, StatusCode::FORBIDDEN);
    let twice = Call::get().header("x-3gpp-asserted-identity", &quoted_set(&[IMPU_201]));
    assert_eq!(server.send(twice).await.status, StatusCode::FORBIDDEN);
    for malformed in [
        IMPU_201.to_owned(),
        format!("<{IMPU_201}>"),
        "\"http://example.com/\"".to_owned(),
        String::new(),
    ] {
        let mut call = Call::get();
        call.asserted = Some(malformed.clone());
        assert_eq!(
            server.send(call).await.status,
            StatusCode::FORBIDDEN,
            "{malformed}"
        );
    }
    assert_eq!(server.send(Call::get()).await.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn a_source_outside_the_trusted_networks_is_refused_before_anything_else() {
    let server = set_up().await;
    let outside = server.send(Call::get().from(STRANGER)).await;
    assert_eq!(
        (outside.status, outside.body.as_str()),
        (StatusCode::FORBIDDEN, "")
    );
    // Even a request with a wrong token is a 403 from there, not a 401 that says a token would do.
    let mut wrong = Call::get().from(STRANGER);
    wrong.token = Some("wrong".to_owned());
    assert_eq!(server.send(wrong).await.status, StatusCode::FORBIDDEN);
    // The control: from inside, the same request is served.
    assert_eq!(server.send(Call::get()).await.status, StatusCode::OK);
    // An address written as IPv4-mapped IPv6 is the IPv4 address it maps.
    let mapped = Call::get().from("::ffff:198.51.100.7".parse().unwrap());
    assert_eq!(server.send(mapped).await.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn a_missing_or_wrong_token_is_a_401_with_a_challenge_and_the_right_one_is_served() {
    let server = set_up().await;
    let mut none = Call::get();
    none.token = None;
    let missing = server.send(none).await;
    assert_eq!(missing.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        missing.header(header::WWW_AUTHENTICATE),
        Some(r#"Bearer realm="xcap""#)
    );
    let mut wrong = Call::get();
    wrong.token = Some(format!("{TOKEN}0"));
    assert_eq!(server.send(wrong).await.status, StatusCode::UNAUTHORIZED);
    let mut other_scheme = Call::get();
    other_scheme.token = None;
    let other_scheme = other_scheme.header("authorization", &format!("Basic {TOKEN}"));
    assert_eq!(
        server.send(other_scheme).await.status,
        StatusCode::UNAUTHORIZED
    );
    // Two Authorization headers, one of them right, is not one Bearer.
    let twice = Call::get().header("authorization", &format!("Bearer {TOKEN}"));
    assert_eq!(server.send(twice).await.status, StatusCode::UNAUTHORIZED);
    assert_eq!(server.send(Call::get()).await.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn an_origin_header_is_refused_and_the_same_request_without_one_is_served() {
    let server = set_up().await;
    let browser = server
        .send(Call::get().header("origin", "https://example.com"))
        .await;
    assert_eq!(browser.status, StatusCode::FORBIDDEN);
    assert_eq!(server.send(Call::get()).await.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn a_stale_if_match_is_a_412_and_a_fresh_one_writes() {
    let server = set_up().await;
    let read = server.send(Call::get()).await;
    assert_eq!(read.status, StatusCode::OK);
    let etag = read.etag();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
    let body = always_to("tel:+15550177");
    let stale = server
        .send(Call::put(&body).header("if-match", "\"0000\""))
        .await;
    assert_eq!(stale.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(stale.etag(), etag, "the 412 names the current ETag");
    assert_eq!(server.forwarding("201").await.always, None);
    let fresh = server
        .send(Call::put(&body).header("if-match", &etag))
        .await;
    assert_eq!(fresh.status, StatusCode::OK, "{}", fresh.body);
    assert_ne!(fresh.etag(), etag);
    assert_eq!(
        server.forwarding("201").await.always.as_deref(),
        Some("+15550177")
    );
    // The new ETag is what a GET now carries, and If-None-Match with it is a 304 with no body.
    let again = server.send(Call::get()).await;
    assert_eq!(again.etag(), fresh.etag());
    let unchanged = server
        .send(Call::get().header("if-none-match", &fresh.etag()))
        .await;
    assert_eq!(unchanged.status, StatusCode::NOT_MODIFIED);
    assert_eq!(unchanged.body, "");
    let changed = server
        .send(Call::get().header("if-none-match", "\"0000\""))
        .await;
    assert_eq!(changed.status, StatusCode::OK);
    server.finish().await;
}

#[tokio::test]
async fn a_no_reply_timer_past_180_seconds_is_a_409_and_180_is_written() {
    let server = set_up().await;
    let over = server
        .send(Call::put(&document(181, &rule("a", "", "tel:+15550177"))))
        .await;
    assert_eq!(over.status, StatusCode::CONFLICT);
    assert_eq!(
        over.header(header::CONTENT_TYPE),
        Some("application/xcap-error+xml")
    );
    assert!(over.body.contains("constraint-failure"), "{}", over.body);
    assert!(over.body.contains("between 5 and 180"), "{}", over.body);
    assert_eq!(server.forwarding("201").await.always, None);
    let at_the_limit = server
        .send(Call::put(&document(180, &rule("a", "", "tel:+15550177"))))
        .await;
    assert_eq!(at_the_limit.status, StatusCode::OK, "{}", at_the_limit.body);
    assert_eq!(server.forwarding("201").await.no_answer_seconds, 180);
    server.finish().await;
}

#[tokio::test]
async fn an_emergency_target_is_a_409_and_an_ordinary_one_is_written() {
    let server = set_up().await;
    let emergency = server.send(Call::put(&always_to("tel:112"))).await;
    assert_eq!(emergency.status, StatusCode::CONFLICT, "{}", emergency.body);
    assert_eq!(server.forwarding("201").await.always, None);
    let ordinary = server.send(Call::put(&always_to("tel:+15550177"))).await;
    assert_eq!(ordinary.status, StatusCode::OK, "{}", ordinary.body);
    server.finish().await;
}

#[tokio::test]
async fn an_unsupported_condition_is_a_409_and_the_etag_does_not_move() {
    let server = set_up().await;
    let accepted = server.send(Call::put(&always_to("tel:+15550177"))).await;
    assert_eq!(accepted.status, StatusCode::OK);
    let before = server.send(Call::get()).await;
    let refused = server
        .send(Call::put(&document(
            20,
            &rule("x", "<roaming/>", "tel:+15550188"),
        )))
        .await;
    assert_eq!(refused.status, StatusCode::CONFLICT);
    assert!(refused.body.contains("cannot-insert"), "{}", refused.body);
    assert!(refused.body.contains("roaming"), "{}", refused.body);
    let after = server.send(Call::get()).await;
    assert_eq!(after.etag(), before.etag());
    assert_eq!(after.body, before.body);
    // The same rule without the condition is accepted.
    let without = server
        .send(Call::put(&document(20, &rule("x", "", "tel:+15550188"))))
        .await;
    assert_eq!(without.status, StatusCode::OK, "{}", without.body);
    server.finish().await;
}

#[tokio::test]
async fn a_restricted_default_is_a_200_that_sets_the_line_and_a_get_shows_it() {
    let server = set_up().await;
    let restriction = |behaviour: &str| {
        format!(
            r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap"><originating-identity-presentation-restriction active="true"><default-behaviour>{behaviour}</default-behaviour></originating-identity-presentation-restriction></simservs>"#
        )
    };
    let restricted = server
        .send(Call::put(&restriction("presentation-restricted")))
        .await;
    assert_eq!(restricted.status, StatusCode::OK, "{}", restricted.body);
    assert!(server.withholds("201").await);
    assert!(!server.withholds("202").await);
    let shown = server.send(Call::get()).await;
    assert!(
        shown
            .body
            .contains("<default-behaviour>presentation-restricted</default-behaviour>"),
        "{}",
        shown.body
    );
    // Switching the service off says something the line cannot keep: refused, and the default stays.
    let off = server
        .send(Call::put(
            r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap"><originating-identity-presentation-restriction active="false"/></simservs>"#,
        ))
        .await;
    assert_eq!(off.status, StatusCode::CONFLICT, "{}", off.body);
    assert!(server.withholds("201").await);
    // The control: the other default clears it.
    let cleared = server
        .send(Call::put(&restriction("presentation-not-restricted")))
        .await;
    assert_eq!(cleared.status, StatusCode::OK, "{}", cleared.body);
    assert!(!server.withholds("201").await);
    server.finish().await;
}

/// Incoming barring of one identity, which the PBX does not have.
const BARRING_BY_IDENTITY: &str = r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><incoming-communication-barring active="true"><cp:ruleset><cp:rule id="by-identity"><cp:conditions><cp:identity><cp:one id="sip:+15550123@example.test"/></cp:identity></cp:conditions><cp:actions><allow>false</allow></cp:actions></cp:rule></cp:ruleset></incoming-communication-barring></simservs>"#;

/// The anonymous communication rejection rule of TS 24.611, with `conditions` beside `<anonymous/>`.
fn rejecting_anonymous(conditions: &str) -> String {
    format!(
        r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy"><incoming-communication-barring active="true"><cp:ruleset><cp:rule id="rule1"><cp:conditions><anonymous/>{conditions}</cp:conditions><cp:actions><allow>false</allow></cp:actions></cp:rule></cp:ruleset></incoming-communication-barring></simservs>"#
    )
}

#[tokio::test]
async fn an_anonymous_rejection_rule_is_a_200_that_sets_the_line_and_a_get_shows_it() {
    let server = set_up().await;
    assert!(!server.rejects_anonymous("201").await);
    let accepted = server.send(Call::put(&rejecting_anonymous(""))).await;
    assert_eq!(accepted.status, StatusCode::OK, "{}", accepted.body);
    assert!(server.rejects_anonymous("201").await);
    // The neighbour is untouched.
    assert!(!server.rejects_anonymous("202").await);
    let shown = server.send(Call::get()).await;
    assert!(
        shown.body.contains("<cp:rule id=\"rule1\">") && shown.body.contains("<anonymous/>"),
        "{}",
        shown.body
    );
    // Barring anything else is a 409 that says why, and the setting stays: the rule above is its control.
    let by_identity = server.send(Call::put(BARRING_BY_IDENTITY)).await;
    assert_eq!(
        by_identity.status,
        StatusCode::CONFLICT,
        "{}",
        by_identity.body
    );
    assert!(
        by_identity
            .body
            .contains("incoming communication barring is not supported"),
        "{}",
        by_identity.body
    );
    let with_roaming = server
        .send(Call::put(&rejecting_anonymous("<roaming/>")))
        .await;
    assert_eq!(
        with_roaming.status,
        StatusCode::CONFLICT,
        "{}",
        with_roaming.body
    );
    assert!(server.rejects_anonymous("201").await);
    // DELETE of the rule clears it.
    let rule_uri = node_uri(
        IMPU_201,
        r#"simservs/incoming-communication-barring/cp:ruleset/cp:rule[@id="rule1"]"#,
    );
    let deleted = server.send(Call::to("DELETE", rule_uri)).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert!(!server.rejects_anonymous("201").await);
    server.finish().await;
}

#[tokio::test]
async fn barring_is_a_409_that_says_why_and_the_document_without_it_is_written() {
    let server = set_up().await;
    let barring = server.send(Call::put(BARRING_BY_IDENTITY)).await;
    assert_eq!(barring.status, StatusCode::CONFLICT);
    assert_eq!(
        barring.header(header::CONTENT_TYPE),
        Some("application/xcap-error+xml")
    );
    assert!(
        barring.body.contains("<cannot-insert phrase=\""),
        "{}",
        barring.body
    );
    assert!(barring.body.contains("barring"), "{}", barring.body);
    let plain = server
        .send(Call::put(
            r#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap"/>"#,
        ))
        .await;
    assert_eq!(plain.status, StatusCode::OK, "{}", plain.body);
    server.finish().await;
}

#[tokio::test]
async fn a_body_whose_content_type_is_not_the_nodes_is_a_415_and_the_right_one_is_written() {
    let server = set_up().await;
    let body = always_to("tel:+15550177");
    for wrong in [ELEMENT, ATTRIBUTE, "text/plain", "application/xml"] {
        let refused = server
            .send(Call::to("PUT", document_uri(IMPU_201)).with_body(wrong, &body))
            .await;
        assert_eq!(
            refused.status,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "{wrong}"
        );
    }
    let mut none = Call::put(&body);
    none.content_type = None;
    assert_eq!(
        server.send(none).await.status,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(server.forwarding("201").await.always, None);
    // Parameters and case do not matter.
    let right = server
        .send(
            Call::to("PUT", document_uri(IMPU_201))
                .with_body("Application/Vnd.Etsi.Simservs+XML; charset=utf-8", &body),
        )
        .await;
    assert_eq!(right.status, StatusCode::OK, "{}", right.body);
    // An element takes the element type and an attribute the attribute type, and each refuses the other's.
    let timer = node_uri(IMPU_201, "simservs/communication-diversion/NoReplyTimer");
    let as_attribute = server
        .send(Call::to("PUT", timer.clone()).with_body(
            ATTRIBUTE,
            "<NoReplyTimer xmlns=\"http://uri.etsi.org/ngn/params/xml/simservs/xcap\">45</NoReplyTimer>",
        ))
        .await;
    assert_eq!(as_attribute.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let as_element = server
        .send(Call::to("PUT", timer).with_body(
            ELEMENT,
            "<NoReplyTimer xmlns=\"http://uri.etsi.org/ngn/params/xml/simservs/xcap\">45</NoReplyTimer>",
        ))
        .await;
    assert_eq!(as_element.status, StatusCode::OK, "{}", as_element.body);
    assert_eq!(server.forwarding("201").await.no_answer_seconds, 45);
    server.finish().await;
}

#[tokio::test]
async fn deleting_the_whole_document_is_a_405_that_allows_get_and_put() {
    let server = set_up().await;
    let refused = server
        .send(Call::to("DELETE", document_uri(IMPU_201)))
        .await;
    assert_eq!(refused.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(refused.header(header::ALLOW), Some("GET, PUT"));
    // The control: the same method on a node (a rule) is served.
    server.send(Call::put(&always_to("tel:+15550177"))).await;
    let rule_uri = node_uri(IMPU_201, &format!(r#"{RULES_PATH}/cp:rule[@id="a"]"#));
    let deleted = server.send(Call::to("DELETE", rule_uri)).await;
    assert_eq!(deleted.status, StatusCode::OK, "{}", deleted.body);
    assert_eq!(server.forwarding("201").await.always, None);
    // Another method is refused on both.
    let patched = server.send(Call::to("PATCH", document_uri(IMPU_201))).await;
    assert_eq!(patched.status, StatusCode::METHOD_NOT_ALLOWED);
    server.finish().await;
}

#[tokio::test]
async fn only_the_users_simservs_tree_is_served() {
    let server = set_up().await;
    let served = server.send(Call::get()).await;
    assert_eq!(served.status, StatusCode::OK);
    for path in [
        "/",
        "/xcap-caps/global/index",
        "/simservs.ngn.etsi.org/global/simservs.xml",
        "/simservs.ngn.etsi.org/users/",
        "/org.openmobilealliance.pres-rules/users/x/pres-rules",
        "/api/v1/status",
    ] {
        let missing = server.send(Call::to("GET", path.to_owned())).await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND, "{path}");
    }
    // Authentication comes first: a stranger learns nothing about which paths exist.
    let stranger = server
        .send(Call::to("GET", "/xcap-caps/global/index".to_owned()).from(STRANGER))
        .await;
    assert_eq!(stranger.status, StatusCode::FORBIDDEN);
    server.finish().await;
}

#[tokio::test]
async fn elements_and_attributes_are_read_created_replaced_and_deleted_with_their_types() {
    let server = set_up().await;
    server.send(Call::put(&always_to("tel:+15550177"))).await;
    let id = node_uri(IMPU_201, &format!(r#"{RULES_PATH}/cp:rule[@id="a"]/@id"#));
    let attribute = server.send(Call::to("GET", id)).await;
    assert_eq!(attribute.status, StatusCode::OK);
    assert_eq!(attribute.header(header::CONTENT_TYPE), Some(ATTRIBUTE));
    assert_eq!(attribute.body, "a");
    let timer = node_uri(IMPU_201, "simservs/communication-diversion/NoReplyTimer");
    let element = server.send(Call::to("GET", timer)).await;
    assert_eq!(element.header(header::CONTENT_TYPE), Some(ELEMENT));
    assert!(element.body.contains(">20<"), "{}", element.body);
    let missing = node_uri(IMPU_201, &format!(r#"{RULES_PATH}/cp:rule[@id="zzz"]"#));
    assert_eq!(
        server.send(Call::to("GET", missing.clone())).await.status,
        StatusCode::NOT_FOUND
    );
    // A new rule is a 201, the same rule put again a 200.
    let busy = rule("b", "<busy/>", "tel:+15550178").replace(
        "<cp:rule ",
        r#"<cp:rule xmlns:cp="urn:ietf:params:xml:ns:common-policy" xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" "#,
    );
    let at = node_uri(IMPU_201, &format!(r#"{RULES_PATH}/cp:rule[@id="b"]"#));
    let created = server
        .send(Call::to("PUT", at.clone()).with_body(ELEMENT, &busy))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(
        server.forwarding("201").await.busy.as_deref(),
        Some("+15550178")
    );
    let replaced = server
        .send(Call::to("PUT", at.clone()).with_body(ELEMENT, &busy))
        .await;
    assert_eq!(replaced.status, StatusCode::OK, "{}", replaced.body);
    // Deleting a node that is not there is a 404, and one that is there is a 200.
    assert_eq!(
        server.send(Call::to("DELETE", missing)).await.status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        server.send(Call::to("DELETE", at)).await.status,
        StatusCode::OK
    );
    assert_eq!(server.forwarding("201").await.busy, None);
    server.finish().await;
}

#[tokio::test]
async fn a_body_over_64_kib_is_refused_and_one_under_it_is_read() {
    let server = set_up().await;
    let padding = |bytes: usize| format!("<!-- {} -->", "x".repeat(bytes));
    let under = always_to("tel:+15550177") + &padding(1024);
    assert!(under.len() < XCAP_MAX_BODY_BYTES);
    let big = always_to("tel:+15550177") + &padding(XCAP_MAX_BODY_BYTES);
    assert_eq!(
        server.send(Call::put(&big)).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(server.forwarding("201").await.always, None);
    // The control: a small document with the same content is not refused for its size.
    assert_ne!(
        server.send(Call::put(&under)).await.status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    server.finish().await;
}

/// TLS and mutual TLS on the listener, over real sockets. The certificates are test-only fixtures from
/// `siphon-pbx-core/tests/fixtures/xcap-tls`.
mod over_tls {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use siphon_pbx_api::{XcapState, serve_xcap_accepted};
    use siphon_pbx_core::trunks::SourceNetwork;
    use siphon_pbx_core::xcap_tls;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio_rustls::TlsConnector;
    use tokio_rustls::rustls::crypto::ring::default_provider;
    use tokio_rustls::rustls::pki_types::pem::PemObject;
    use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
    use tokio_rustls::rustls::{ClientConfig, RootCertStore};

    use super::{IMPU_201, TEL_201, TOKEN, document_uri, quoted_set, set_up};

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../siphon-pbx-core/tests/fixtures/xcap-tls")
            .join(name)
    }

    /// Serve the XCAP router over TLS on loopback, trusting loopback as the front-end. Returns the port.
    async fn serve(
        database: siphon_pbx_core::db::Database,
        client_ca: Option<&str>,
    ) -> std::net::SocketAddr {
        let config = xcap_tls::server_config(
            &fixture("server.crt"),
            &fixture("server.key"),
            client_ca.map(fixture).as_deref(),
        )
        .expect("tls settings");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let state = XcapState::new(
            database,
            TOKEN,
            vec![SourceNetwork::parse_deployment_network("127.0.0.1").expect("network")],
        );
        let connections = xcap_tls::accept(listener, Arc::new(config));
        tokio::spawn(serve_xcap_accepted(connections, address, state));
        address
    }

    fn request(token: Option<&str>) -> String {
        let mut text = format!(
            "GET {} HTTP/1.1\r\nHost: xcap.test\r\nConnection: close\r\nX-3GPP-Asserted-Identity: {}\r\n",
            document_uri(IMPU_201),
            quoted_set(&[IMPU_201, TEL_201])
        );
        if let Some(token) = token {
            text.push_str(&format!("Authorization: Bearer {token}\r\n"));
        }
        text.push_str("\r\n");
        text
    }

    fn client_config(client: Option<(&str, &str)>) -> ClientConfig {
        let mut roots = RootCertStore::empty();
        for authority in CertificateDer::pem_file_iter(fixture("ca.crt")).expect("ca") {
            roots.add(authority.expect("ca certificate")).expect("root");
        }
        let builder = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .expect("versions")
            .with_root_certificates(roots);
        match client {
            None => builder.with_no_client_auth(),
            Some((certificate, key)) => builder
                .with_client_auth_cert(
                    CertificateDer::pem_file_iter(fixture(certificate))
                        .expect("client certificate")
                        .collect::<Result<Vec<_>, _>>()
                        .expect("pem"),
                    PrivateKeyDer::from_pem_file(fixture(key)).expect("client key"),
                )
                .expect("client auth"),
        }
    }

    /// The status line the listener answers with, or the error that stopped the exchange: a refused
    /// handshake surfaces at the handshake or, under TLS 1.3, at the first read.
    async fn status(
        address: std::net::SocketAddr,
        client: Option<(&str, &str)>,
        token: Option<&str>,
    ) -> Result<String, String> {
        let stream = TcpStream::connect(address)
            .await
            .map_err(|e| e.to_string())?;
        let connector = TlsConnector::from(Arc::new(client_config(client)));
        let name = ServerName::try_from("127.0.0.1").expect("name");
        let mut stream = connector
            .connect(name, stream)
            .await
            .map_err(|e| e.to_string())?;
        stream
            .write_all(request(token).as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut reply = Vec::new();
        stream
            .read_to_end(&mut reply)
            .await
            .map_err(|e| e.to_string())?;
        let reply = String::from_utf8_lossy(&reply).into_owned();
        reply
            .lines()
            .next()
            .map(str::to_owned)
            .ok_or_else(|| "no reply".to_owned())
    }

    const OK: &str = "HTTP/1.1 200 OK";

    #[tokio::test]
    async fn a_tls_listener_serves_a_client_that_trusts_it_and_refuses_plain_text() {
        let server = set_up().await;
        let address = serve(server.test.database.clone(), None).await;
        assert_eq!(status(address, None, Some(TOKEN)).await, Ok(OK.to_owned()));
        // The same request in plain text is not answered as HTTP.
        let mut plain = TcpStream::connect(address).await.expect("connect");
        plain
            .write_all(request(Some(TOKEN)).as_bytes())
            .await
            .expect("write");
        let mut reply = Vec::new();
        let _ = plain.read_to_end(&mut reply).await;
        assert!(
            !reply.starts_with(b"HTTP/"),
            "{:?}",
            String::from_utf8_lossy(&reply)
        );
        server.finish().await;
    }

    #[tokio::test]
    async fn a_client_ca_makes_a_certificate_from_that_authority_mandatory() {
        let server = set_up().await;
        let address = serve(server.test.database.clone(), Some("ca.crt")).await;
        // The control: a certificate chaining to the configured authority is served.
        assert_eq!(
            status(address, Some(("client.crt", "client.key")), Some(TOKEN)).await,
            Ok(OK.to_owned())
        );
        // No certificate, and a certificate from another authority, never reach HTTP.
        assert!(status(address, None, Some(TOKEN)).await.is_err());
        assert!(
            status(
                address,
                Some(("other-client.crt", "other-client.key")),
                Some(TOKEN)
            )
            .await
            .is_err()
        );
        server.finish().await;
    }

    #[tokio::test]
    async fn with_mutual_tls_on_the_bearer_token_is_still_required() {
        let server = set_up().await;
        let address = serve(server.test.database.clone(), Some("ca.crt")).await;
        let client = Some(("client.crt", "client.key"));
        assert_eq!(
            status(address, client, Some("wrong-token")).await,
            Ok("HTTP/1.1 401 Unauthorized".to_owned())
        );
        assert_eq!(
            status(address, client, None).await,
            Ok("HTTP/1.1 401 Unauthorized".to_owned())
        );
        // The control: the right token, over the same connection settings, is served.
        assert_eq!(
            status(address, client, Some(TOKEN)).await,
            Ok(OK.to_owned())
        );
        server.finish().await;
    }

    #[tokio::test]
    async fn with_tls_on_a_source_outside_the_trusted_networks_is_still_refused() {
        let server = set_up().await;
        let config = xcap_tls::server_config(&fixture("server.crt"), &fixture("server.key"), None)
            .expect("tls settings");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        // The listener trusts a network the loopback client is not in.
        let state = XcapState::new(
            server.test.database.clone(),
            TOKEN,
            vec![SourceNetwork::parse_deployment_network("198.51.100.0/24").expect("network")],
        );
        let connections = xcap_tls::accept(listener, Arc::new(config));
        tokio::spawn(serve_xcap_accepted(connections, address, state));
        assert_eq!(
            status(address, None, Some(TOKEN)).await,
            Ok("HTTP/1.1 403 Forbidden".to_owned())
        );
        // The control is the first test: the same request from a trusted source is a 200.
        server.finish().await;
    }
}
