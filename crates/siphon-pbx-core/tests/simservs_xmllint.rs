//! The documents and error bodies we emit, read back by a validator that is not ours.
//!
//! A round trip through our own parser proves the writer and the reader agree, not that either is
//! right. `xmllint` (libxml2) is a separate implementation, so it is the third party here, in the way
//! Wireshark is for the SIP bodies.
//!
//! **Two tiers, and the second is conditional on files that are not in the repository.**
//!
//! 1. *Always:* `xmllint` checks that every rendered document and every error body is well-formed. A
//!    missing `xmllint` FAILS the test and names the package, the same rule as the Wireshark-validated
//!    tests: a check that silently does not run reports `ok` for nothing.
//! 2. *When the schemas are available locally:* the documents are validated against the XSDs.
//!    `SIPHON_PBX_SIMSERVS_XSD_DIR` (or `tests/fixtures/simservs/xsd/`) is searched for
//!    `xcap-error.xsd` (RFC 4825 section 11.2), `common-policy.xsd` (RFC 4745 section 13) and
//!    `simservs.xsd` (the ETSI schema). None is committed: the RFC schemas are IETF Trust text and the
//!    ETSI schema is ETSI's, and neither licence has been cleared for this repository. Each absent
//!    schema prints a line saying its checks did not run, so a run without them cannot be read as a
//!    run with them. Every schema check carries a negative control: a document that must be rejected.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use siphon_pbx_core::simservs::error::XcapError;
use siphon_pbx_core::simservs::model::{
    AnonymousRule, CommunicationDiversion, DiversionCondition, DiversionRule, IdentityRestriction,
    IncomingBarring, PresentationBehaviour, Simservs,
};
use siphon_pbx_core::simservs::render;

const INSTALL: &str = "install it with: sudo apt-get install -y libxml2-utils";

fn require_xmllint() {
    match Command::new("xmllint").arg("--version").output() {
        Ok(output) if output.status.success() || !output.stderr.is_empty() => {}
        Ok(_) | Err(_) => panic!(
            "`xmllint` is not runnable, so the independent well-formedness and schema checks cannot run \
             and this test does not pass without it; {INSTALL}"
        ),
    }
}

/// Run `xmllint` over `document` on stdin; `Ok` when it accepted it, else its complaint.
fn xmllint(arguments: &[&str], document: &str) -> Result<(), String> {
    let mut child = Command::new("xmllint")
        .args(arguments)
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("xmllint starts");
    child
        .stdin
        .take()
        .expect("xmllint stdin")
        .write_all(document.as_bytes())
        .expect("write the document to xmllint");
    let output = child.wait_with_output().expect("xmllint finishes");
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).into_owned())
    }
}

fn schema_directory() -> PathBuf {
    std::env::var_os("SIPHON_PBX_SIMSERVS_XSD_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/simservs/xsd")
        })
}

/// The schema file, or `None` after saying that the checks that need it did not run.
fn schema(name: &str) -> Option<String> {
    let path = schema_directory().join(name);
    if path.is_file() {
        Some(path.to_string_lossy().into_owned())
    } else {
        eprintln!(
            "NOT RUN: {name} is not at {}; the schema checks that need it did not run \
             (set SIPHON_PBX_SIMSERVS_XSD_DIR to a directory holding it)",
            path.display()
        );
        None
    }
}

fn rule(
    identifier: &str,
    condition: DiversionCondition,
    deactivated: bool,
    audio_only: bool,
    target: &str,
) -> DiversionRule {
    DiversionRule {
        identifier: identifier.to_owned(),
        condition,
        deactivated,
        audio_only,
        target: target.to_owned(),
    }
}

fn models() -> Vec<Simservs> {
    let full = Simservs {
        communication_diversion: CommunicationDiversion {
            active: false,
            no_reply_timer_seconds: 180,
            rules: vec![
                rule(
                    "u",
                    DiversionCondition::Unconditional,
                    true,
                    false,
                    "tel:+15550100",
                ),
                rule("b", DiversionCondition::Busy, false, true, "0101"),
                rule(
                    "n",
                    DiversionCondition::NoAnswer,
                    false,
                    false,
                    "sip:+15550102@pbx.example.test;user=phone",
                ),
                rule(
                    "r",
                    DiversionCondition::NotReachable,
                    false,
                    false,
                    "sip:+15550102@pbx.example.test;user=phone",
                ),
                rule(
                    "g",
                    DiversionCondition::NotRegistered,
                    false,
                    false,
                    "sip:+15550102@pbx.example.test;user=phone",
                ),
            ],
        },
        identity_restriction: IdentityRestriction {
            active: true,
            default_behaviour: PresentationBehaviour::Restricted,
        },
        incoming_barring: IncomingBarring {
            active: true,
            reject_anonymous: Some(AnonymousRule {
                identifier: "acr".to_owned(),
                deactivated: true,
            }),
        },
    };
    let hostile = Simservs {
        communication_diversion: CommunicationDiversion {
            rules: vec![rule(
                "cfb-1.a_b",
                DiversionCondition::Busy,
                false,
                false,
                "sip:a&b@example.test",
            )],
            ..CommunicationDiversion::default()
        },
        ..Simservs::default()
    };
    vec![Simservs::default(), full, hostile]
}

fn error_bodies() -> Vec<XcapError> {
    let phrase = "a \"quoted\" <tag> & incoming communication barring is not supported".to_owned();
    vec![
        XcapError::NotWellFormed { phrase: None },
        XcapError::NotWellFormed {
            phrase: Some(phrase.clone()),
        },
        XcapError::NotUtf8 {
            phrase: Some(phrase.clone()),
        },
        XcapError::NotXmlFragment { phrase: None },
        XcapError::NotXmlAttributeValue { phrase: None },
        XcapError::NoParent {
            phrase: None,
            ancestor: None,
        },
        XcapError::NoParent {
            phrase: Some(phrase.clone()),
            ancestor: Some(
                "/simservs.ngn.etsi.org/users/sip:a@example.test/simservs.xml".to_owned(),
            ),
        },
        XcapError::SchemaValidation {
            phrase: phrase.clone(),
        },
        XcapError::CannotInsert {
            phrase: phrase.clone(),
        },
        XcapError::ConstraintFailure {
            phrase: phrase.clone(),
        },
        XcapError::CannotDelete { phrase },
    ]
}

#[test]
fn xmllint_accepts_every_rendered_document_and_every_error_body() {
    require_xmllint();
    for model in models() {
        let document = render::document(&model);
        xmllint(&["--noout"], &document)
            .unwrap_or_else(|complaint| panic!("xmllint refused:\n{document}\n{complaint}"));
    }
    for error in error_bodies() {
        let body = error.document();
        xmllint(&["--noout"], &body)
            .unwrap_or_else(|complaint| panic!("xmllint refused:\n{body}\n{complaint}"));
    }
}

#[test]
fn xmllint_refuses_the_bodies_a_broken_writer_would_emit() {
    require_xmllint();
    let good = render::document(&Simservs::default());
    // Positive control first, so the three below are refused for what they are.
    assert!(xmllint(&["--noout"], &good).is_ok());
    for (case, broken) in [
        (
            "unclosed element",
            good.replacen("</communication-diversion>", "", 1),
        ),
        ("unescaped ampersand", good.replacen("20", "2&0", 1)),
        (
            "mismatched end tag",
            good.replacen("</simservs>", "</simservs2>", 1),
        ),
    ] {
        assert!(
            xmllint(&["--noout"], &broken).is_err(),
            "{case} must be refused"
        );
    }
}

#[test]
fn the_error_bodies_validate_against_the_xcap_error_schema() {
    require_xmllint();
    let Some(xsd) = schema("xcap-error.xsd") else {
        return;
    };
    for error in error_bodies() {
        let body = error.document();
        xmllint(&["--noout", "--schema", &xsd], &body).unwrap_or_else(|complaint| {
            panic!("not valid against xcap-error.xsd:\n{body}\n{complaint}")
        });
    }
    // Negative controls: the schema must be able to say no.
    let valid = XcapError::CannotInsert {
        phrase: "x".to_owned(),
    }
    .document();
    for (case, broken) in [
        (
            "an element the schema does not define",
            valid.replace("cannot-insert", "cannot-frobnicate"),
        ),
        (
            "the wrong namespace",
            valid.replace("urn:ietf:params:xml:ns:xcap-error", "urn:example:other"),
        ),
        (
            "two conditions",
            valid.replace("</xcap-error>", "<not-utf-8/></xcap-error>"),
        ),
    ] {
        assert!(
            xmllint(&["--noout", "--schema", &xsd], &broken).is_err(),
            "{case} must not validate"
        );
    }
}

#[test]
fn the_rendered_rulesets_validate_against_the_common_policy_schema() {
    require_xmllint();
    let Some(xsd) = schema("common-policy.xsd") else {
        return;
    };
    for model in models() {
        let tree = model.to_tree();
        let diversion = tree
            .children
            .iter()
            .find(|child| child.name.local == "communication-diversion")
            .expect("the diversion service is always written");
        let ruleset = diversion
            .children
            .iter()
            .find(|child| child.name.local == "ruleset")
            .expect("the ruleset is always written");
        // Write the ruleset on its own, with the common-policy namespace as its default, which is the
        // form the schema's global `ruleset` element validates.
        let mut standalone = ruleset.clone();
        let text = standalone.to_document(&[]);
        xmllint(&["--noout", "--schema", &xsd], &text).unwrap_or_else(|complaint| {
            panic!("not valid against common-policy.xsd:\n{text}\n{complaint}")
        });
        // Negative control: a rule without its required id.
        if let Some(first) = standalone.children.first_mut() {
            first.attributes.clear();
            let broken = standalone.to_document(&[]);
            assert!(
                xmllint(&["--noout", "--schema", &xsd], &broken).is_err(),
                "a rule with no id must not validate:\n{broken}"
            );
        }
    }
}

#[test]
fn the_rendered_documents_validate_against_the_etsi_simservs_schema() {
    require_xmllint();
    let Some(xsd) = schema("simservs.xsd") else {
        return;
    };
    for model in models() {
        let document = render::document(&model);
        xmllint(&["--noout", "--schema", &xsd], &document).unwrap_or_else(|complaint| {
            panic!("not valid against simservs.xsd:\n{document}\n{complaint}")
        });
    }
    let broken = render::document(&Simservs::default())
        .replace("communication-diversion", "communication-diversions");
    assert!(xmllint(&["--noout", "--schema", &xsd], &broken).is_err());
}
