//! The simservs model against fixture documents.
//!
//! Two kinds of fixture, told apart by the comment at the head of each file:
//!
//! - **Verbatim** RFC text (`rfc4825_*`, `rfc4745_*`): known answers from the standard itself. The
//!   selectors the RFC says select a node are asserted to do so, and the insertion examples are asserted
//!   to land where the RFC puts them.
//! - **Constructed** per a 3GPP clause (`ts246*`): written from the element names and structure of the
//!   ETSI simservs schema as understood, because the spec text was not at hand to copy. They say so.
//!   What they pin is the PBX's own contract (which of them map, which are refused and with what
//!   phrase); the independent check on the element structure is the `simservs_xmllint` test, which
//!   validates against the ETSI schema when it is available locally.
//!
//! Every refusal sits beside a positive control that is accepted.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use siphon_pbx_core::simservs::Document;
use siphon_pbx_core::simservs::error::XcapError;
use siphon_pbx_core::simservs::model::{DiversionCondition, PresentationBehaviour, Simservs};
use siphon_pbx_core::simservs::render::{self, equivalent};
use siphon_pbx_core::simservs::selector::{DEFAULT_NAMESPACE, PutOutcome, Selected, Selector};
use siphon_pbx_core::simservs::xml::Element;

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/simservs")
        .join(name)
}

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).expect("a fixture file")
}

fn read(name: &str) -> Result<Document, XcapError> {
    Document::read(&fixture(name))
}

fn mapped(name: &str) -> Simservs {
    read(name)
        .unwrap_or_else(|error| panic!("{name} should map: {error}"))
        .model
}

fn cannot_insert_phrase(name: &str) -> String {
    match read(name) {
        Err(XcapError::CannotInsert { phrase }) => phrase,
        other => panic!("{name} should be refused with cannot-insert, got {other:?}"),
    }
}

/// A fixture that maps comes back, rendered, as the same document, and rendering is a fixed point.
fn assert_renders_back(name: &str) {
    let document = read(name).unwrap();
    let rendered = render::document(&document.model);
    let reparsed = Element::parse(rendered.as_bytes()).unwrap();
    assert!(
        equivalent(&document.tree, &reparsed),
        "{name} is not equivalent to its own rendering:\n{rendered}"
    );
    let again = Simservs::from_tree(&reparsed).unwrap();
    assert_eq!(
        render::document(&again),
        rendered,
        "{name} render is not a fixed point"
    );
}

#[test]
fn the_cdiv_fixtures_map_and_render_back_as_the_same_document() {
    let cfu = mapped("ts24604_cdiv_cfu.xml").communication_diversion;
    assert_eq!(cfu.rules.len(), 1);
    assert_eq!(cfu.rules[0].condition, DiversionCondition::Unconditional);
    assert_eq!(
        cfu.rules[0].target,
        "sip:+15550100@pbx.example.test;user=phone"
    );
    assert_eq!(cfu.no_reply_timer_seconds, 20);

    let pair = mapped("ts24604_cdiv_cfb_cfnr_timer.xml").communication_diversion;
    assert_eq!(pair.no_reply_timer_seconds, 30);
    let conditions: Vec<_> = pair.rules.iter().map(|rule| rule.condition).collect();
    assert_eq!(
        conditions,
        [DiversionCondition::Busy, DiversionCondition::NoAnswer]
    );

    let all = mapped("ts24604_cdiv_cfnrc_cfnl.xml").communication_diversion;
    assert_eq!(all.rules.len(), 3);
    assert!(all.rules.iter().all(|rule| rule.target == "tel:+15550102"));

    let deactivated = mapped("ts24604_cdiv_deactivated_audio.xml").communication_diversion;
    assert!(!deactivated.active);
    assert!(deactivated.rules[0].deactivated && deactivated.rules[0].audio_only);

    let flags = mapped("ts24604_cdiv_flags_at_defaults.xml").communication_diversion;
    assert_eq!(flags.rules[0].target, "0102");

    for name in [
        "ts24604_cdiv_cfu.xml",
        "ts24604_cdiv_cfb_cfnr_timer.xml",
        "ts24604_cdiv_cfnrc_cfnl.xml",
        "ts24604_cdiv_deactivated_audio.xml",
        "ts24604_cdiv_flags_at_defaults.xml",
        "ts24623_simservs_document.xml",
        "ts24607_oip.xml",
        "ts24607_oir_restricted.xml",
        "ts24607_oir_not_restricted.xml",
        "ts24611_acr_rule.xml",
    ] {
        assert_renders_back(name);
    }
}

#[test]
fn the_oip_and_oir_fixtures_map_with_both_default_behaviours() {
    assert_eq!(mapped("ts24607_oip.xml"), Simservs::default());
    assert_eq!(
        mapped("ts24607_oir_restricted.xml")
            .identity_restriction
            .default_behaviour,
        PresentationBehaviour::Restricted
    );
    assert_eq!(
        mapped("ts24607_oir_not_restricted.xml")
            .identity_restriction
            .default_behaviour,
        PresentationBehaviour::NotRestricted
    );
}

#[test]
fn the_whole_document_fixture_carries_all_three_services() {
    let model = mapped("ts24623_simservs_document.xml");
    assert_eq!(model.communication_diversion.rules.len(), 3);
    assert_eq!(model.communication_diversion.no_reply_timer_seconds, 25);
}

#[test]
fn the_anonymous_communication_rejection_fixture_maps_and_the_barring_one_beside_it_does_not() {
    let barring = mapped("ts24611_acr_rule.xml").incoming_barring;
    assert!(barring.rejects_anonymous());
    assert_eq!(
        barring.reject_anonymous.map(|rule| rule.identifier),
        Some("rule-acr".to_owned())
    );
    // The control: incoming barring of an identity, in the same element, is still refused.
    assert!(read("ts24611_icb.xml").is_err());
}

#[test]
fn barring_and_rejection_fixtures_are_refused_with_the_reason() {
    assert_eq!(
        cannot_insert_phrase("ts24611_icb.xml"),
        "incoming communication barring is not supported"
    );
    assert_eq!(
        cannot_insert_phrase("ts24611_ocb.xml"),
        "outgoing communication barring is not supported"
    );
    assert_eq!(
        cannot_insert_phrase("ts24611_acr.xml"),
        "anonymous communication rejection is not supported"
    );
    // Positive control: a fixture of the same shape that the PBX does support is accepted.
    assert!(read("ts24604_cdiv_cfu.xml").is_ok());
}

#[test]
fn identity_and_presence_condition_fixtures_are_refused_with_the_reason() {
    assert_eq!(
        cannot_insert_phrase("ts24604_cdiv_identity_condition.xml"),
        "conditions on the caller's identity are not supported"
    );
    assert_eq!(
        cannot_insert_phrase("ts24604_cdiv_presence_condition.xml"),
        "presence conditions are not supported"
    );
    // Positive control: the same rule shape with a supported condition.
    assert!(read("ts24604_cdiv_cfb_cfnr_timer.xml").is_ok());
}

#[test]
fn a_refusal_is_a_valid_409_body_that_names_the_reason() {
    let error = read("ts24611_icb.xml").unwrap_err();
    assert_eq!(error.status(), 409);
    let body = Element::parse(error.document().as_bytes()).unwrap();
    assert_eq!(body.name.local, "xcap-error");
    assert_eq!(body.children[0].name.local, "cannot-insert");
    assert_eq!(
        body.children[0].plain_attribute("phrase"),
        Some("incoming communication barring is not supported")
    );
}

#[test]
fn rfc_4825_6_3_selects_the_first_watcher_by_its_id() {
    let tree = Element::parse(&fixture("rfc4825_6_3_watcherinfo.xml")).unwrap();
    let selector = Selector::parse(
        r#"w:watcherinfo/w:watcher-list/w:watcher[@id="8ajksjda7s"]"#,
        Some("xmlns(w=urn:ietf:params:xml:ns:watcherinfo)"),
    )
    .unwrap();
    let Selected::Element(watcher) = selector.select(&tree).unwrap() else {
        panic!("an element was expected");
    };
    assert_eq!(watcher.text, "sip:userA@example.net");
    assert_eq!(watcher.plain_attribute("status"), Some("active"));
    assert_eq!(watcher.plain_attribute("duration-subscribed"), Some("509"));
    // Positive control for the negative: a wrong id selects nothing rather than something.
    let wrong = Selector::parse(
        r#"w:watcherinfo/w:watcher-list/w:watcher[@id="nobody"]"#,
        Some("xmlns(w=urn:ietf:params:xml:ns:watcherinfo)"),
    )
    .unwrap();
    assert!(wrong.select(&tree).is_err());
}

#[test]
fn rfc_4825_6_4_selects_the_first_and_the_second_baz() {
    let tree = Element::parse(&fixture("rfc4825_6_4_namespaces.xml")).unwrap();
    let query = |second: &str| {
        format!(
            "xmlns(a=urn:test:namespace1-uri)xmlns(b={second})xmlns(d=urn:test:default-namespace)"
        )
    };
    let first =
        Selector::parse("d:foo/a:bar/b:baz", Some(&query("urn:test:namespace1-uri"))).unwrap();
    let second =
        Selector::parse("d:foo/a:bar/b:baz", Some(&query("urn:test:namespace2-uri"))).unwrap();
    let namespace_of = |selector: &Selector| match selector.select(&tree).unwrap() {
        Selected::Element(element) => element.name.namespace.clone().unwrap(),
        Selected::Attribute(_) => panic!("an element was expected"),
    };
    assert_eq!(namespace_of(&first), "urn:test:namespace1-uri");
    assert_eq!(namespace_of(&second), "urn:test:namespace2-uri");
    // The RFC's own note: the prefix `d` is needed because the default namespace is the usage's.
    assert!(
        Selector::parse("foo/a:bar/b:baz", Some(&query("urn:test:namespace1-uri")))
            .unwrap()
            .select(&tree)
            .is_err()
    );
}

#[test]
fn rfc_4825_8_2_3_insertion_examples_land_where_the_rfc_puts_them() {
    fn lift(element: &mut Element) {
        element.name.namespace = Some(DEFAULT_NAMESPACE.to_owned());
        element.children.iter_mut().for_each(lift);
    }
    fn outline(root: &Element) -> Vec<String> {
        root.children
            .iter()
            .map(|child| {
                format!(
                    "{}:{}",
                    child.name.local,
                    child.plain_attribute("att").unwrap_or("")
                )
            })
            .collect()
    }
    let original = {
        let mut root = Element::parse(&fixture("rfc4825_8_2_3_insertion.xml")).unwrap();
        lift(&mut root);
        root
    };
    assert_eq!(outline(&original), ["el1:first", "el1:second", "el2:first"]);
    let put = |selector: &str, body: &str| {
        let mut root = original.clone();
        let mut element = Element::parse(body.as_bytes()).unwrap();
        lift(&mut element);
        let outcome = Selector::parse(selector, None)
            .unwrap()
            .put_element(&mut root, element);
        (outcome, outline(&root))
    };
    let (outcome, children) = put(r#"root/el1[@att="third"]"#, r#"<el1 att="third"/>"#);
    assert_eq!(outcome, Ok(PutOutcome::Created));
    assert_eq!(
        children,
        ["el1:first", "el1:second", "el1:third", "el2:first"]
    );
    let (_, children) = put("root/el3", r#"<el3 att="first"/>"#);
    assert_eq!(
        children,
        ["el1:first", "el1:second", "el2:first", "el3:first"]
    );
    let (_, children) = put(r#"root/el2[@att="2"]"#, r#"<el2 att="2"/>"#);
    assert_eq!(children, ["el1:first", "el1:second", "el2:first", "el2:2"]);
    let (_, children) = put(r#"root/el2[1][@att="2"]"#, r#"<el2 att="2"/>"#);
    assert_eq!(children, ["el1:first", "el1:second", "el2:2", "el2:first"]);
}

#[test]
fn the_rfc_fixtures_that_are_not_simservs_are_refused_by_the_model_not_the_parser() {
    // The common-policy example is well-formed XML, and a document, but not a simservs one.
    let tree = Element::parse(&fixture("rfc4745_12_common_policy_rule.xml")).unwrap();
    assert!(Simservs::from_tree(&tree).is_err());
    let error = Document::read(&fixture("rfc4745_12_common_policy_rule.xml")).unwrap_err();
    assert_eq!(error.element_name(), "schema-validation-error");
}

#[test]
fn the_rfc_error_example_is_an_xcap_error_document_in_the_error_namespace() {
    let tree = Element::parse(&fixture("rfc4825_11_1_uniqueness_failure.xml")).unwrap();
    assert!(
        tree.name
            .is("urn:ietf:params:xml:ns:xcap-error", "xcap-error")
    );
    assert_eq!(tree.children[0].name.local, "uniqueness-failure");
}
