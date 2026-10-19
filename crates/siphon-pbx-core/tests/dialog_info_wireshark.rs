//! The dialog-info body read back by decoders that are not ours.
//!
//! The body is protocol-facing, so a round trip of our own code proves nothing: a builder and a reader
//! that share a mistake agree with each other. This test emits the bytes [`dialog_info::document`]
//! produces and hands them to two decoders that do not share our mistakes, because **neither one alone
//! is enough** — that is a measurement, not a precaution:
//!
//! - **An XML parser** (`xmllint`, else Python's expat) for well-formedness. This is the only one of the
//!   two that catches an **unbalanced element**.
//! - **`tshark`** for the SIP-level facts an XML parser cannot see — that the body is framed correctly in
//!   a real NOTIFY, that `Content-Type` routes it to a dissector at all, and that Wireshark's own XML
//!   parser reads back the fields we intended. Wireshark 4.6.4 does not know
//!   `application/dialog-info+xml`, so `tests/fixtures/dialog_info_xml.lua` registers it; without that
//!   the body is shown as undissected text and asserting on it would be the round trip again.
//!
//! **Measured: an unclosed `<dialog>` is byte-identical to the good body in Wireshark's output** — same
//! tag count, same attributes, same text, no expert note — while `xmllint` and expat both reject it. So
//! "validated through Wireshark" would have been a false claim for this body, and
//! [`a_malformed_body_is_refused_by_the_parser_even_where_wireshark_cannot_see_it`] pins that asymmetry
//! so nobody drops the XML parser believing tshark covers it.
//!
//! **It carries its own positive controls.** Each malformed body a bad encoder would plausibly emit must
//! be visibly refused, so a green run on the real body means the checks can tell the two apart rather
//! than passing on anything at all.
//!
//! Without the tools the decodes cannot run, and then the test FAILS, naming the tool and how to
//! install it (`support/wireshark.rs`). It used to print a line and return, which `cargo test` reports
//! as `ok`, so on a machine without Wireshark every check here passed without being made.

// Test code unwraps: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/wireshark.rs"]
mod wireshark;

use siphon_pbx_core::dialog_info::{
    self, CONTENT_TYPE, Dialog, DialogDirection, DialogIdentity, DialogState,
};

/// The extension being watched, in the documentation range.
const ENTITY: &str = "sip:201@pbx.example.test";

/// One ringing dialog, with a display name carrying every character that has to be escaped — so the
/// decoders are asked about escaping on the ordinary path rather than only in a malformed case.
fn ringing() -> Dialog {
    Dialog {
        id: "leg-7a1c".to_owned(),
        call_id: "b2b-9f21@siphon.invalid".to_owned(),
        local_tag: None,
        remote_tag: Some("551cd3".to_owned()),
        direction: DialogDirection::Recipient,
        state: DialogState::Early,
        remote: DialogIdentity {
            uri: "sip:+15550199@carrier.example.test".to_owned(),
            display_name: Some("Sales & \"Support\" <ops>".to_owned()),
        },
    }
}

/// A NOTIFY carrying `body`, as siphon-sip sends one on a dialog subscription.
///
/// Everything but the body is this test's own scaffolding: siphon-sip builds the request line, the Via,
/// the Subscription-State and the framing. What is under test is the body siphon-pbx hands it, and the
/// one framing fact worth asserting here is that a correct `Content-Length` and `Content-Type` get it to
/// a dissector at all.
fn notify(body: &str) -> Vec<u8> {
    let mut message = String::new();
    for line in [
        "NOTIFY sip:201@192.0.2.20:5060 SIP/2.0".to_owned(),
        "Via: SIP/2.0/UDP 192.0.2.10:5060;branch=z9hG4bK-dialog-1".to_owned(),
        "Max-Forwards: 70".to_owned(),
        format!("From: <{ENTITY}>;tag=notifier1"),
        format!("To: <{ENTITY}>;tag=watcher1"),
        "Call-ID: dialog-subscription-1@example.invalid".to_owned(),
        "CSeq: 2 NOTIFY".to_owned(),
        "Contact: <sip:192.0.2.10:5060>".to_owned(),
        format!("Event: {}", dialog_info::EVENT_PACKAGE),
        "Subscription-State: active;expires=300".to_owned(),
        format!("Content-Type: {CONTENT_TYPE}"),
        format!("Content-Length: {}", body.len()),
    ] {
        message.push_str(&line);
        message.push_str("\r\n");
    }
    message.push_str("\r\n");
    message.push_str(body);
    message.into_bytes()
}

/// `text2pcap`'s input format: an offset, then the bytes of that line in hex.
fn hex_dump(message: &[u8]) -> String {
    let mut dump = String::new();
    for (index, chunk) in message.chunks(16).enumerate() {
        dump.push_str(&format!("{:06x} ", index * 16));
        for byte in chunk {
            dump.push_str(&format!(" {byte:02x}"));
        }
        dump.push('\n');
    }
    dump
}

fn tool_available(tool: &str, version_flag: &str) -> bool {
    Command::new(tool)
        .arg(version_flag)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Fail unless the decoder is there and the Lua fixture takes effect, so a missing tool or a script
/// tshark did not load is reported as itself rather than as an empty dissection. The probe is an idle
/// document, which Wireshark leaves undissected unless the fixture registered its media type.
///
/// The probe goes in a subdirectory of the calling test's own directory: tests run in parallel in one
/// process, so a directory named by the process id alone is shared, and one test's cleanup deleted
/// another's probe capture mid-read.
fn require_wireshark(directory: &Path) {
    wireshark::require_decoder();
    let probe = directory.join("probe");
    std::fs::create_dir_all(&probe).expect("a probe directory");
    let capture = capture_of(&probe, &notify(&dialog_info::document(ENTITY, 0, &[])));
    let script = wireshark::script_for_tshark(&lua_script(), &probe);
    wireshark::require_lua_dissects(&script, &capture, "xml.tag");
    std::fs::remove_dir_all(&probe).ok();
}

/// A directory of this test's own, removed by the test that made it.
fn work_directory(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("siphon-pbx-dialog-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a working directory");
    wireshark::share(&directory);
    directory
}

/// Where the Lua that registers the media type lives, beside this test.
fn lua_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dialog_info_xml.lua")
}

/// What one NOTIFY's body dissects to.
struct Dissection {
    /// The element names Wireshark's XML parser found, as `<tag ...>` strings.
    tags: String,
    /// The attributes it parsed, each as `name="value"`.
    attributes: String,
    /// The element text it parsed.
    text: String,
    /// Its own complaint when the markup did not close properly.
    unopened: String,
    /// The whole verbose dissection, for the expert-note check.
    verbose: String,
}

/// Write `message` as a one-packet capture. RFC 5737 addresses, UDP 5060 so the SIP dissector claims it
/// without being told to.
fn capture_of(directory: &Path, message: &[u8]) -> PathBuf {
    let dump = directory.join("notify.txt");
    let capture = directory.join("notify.pcap");
    std::fs::write(&dump, hex_dump(message)).expect("write the hex dump");
    let converted = Command::new("text2pcap")
        .args([
            "-q",
            "-i",
            "17",
            "-4",
            "192.0.2.10,192.0.2.20",
            "-u",
            "5060,5060",
        ])
        .arg(&dump)
        .arg(&capture)
        .output()
        .expect("run text2pcap");
    assert!(
        converted.status.success(),
        "text2pcap failed: {}",
        String::from_utf8_lossy(&converted.stderr)
    );
    // Read by a tshark that may have dropped to `nobody` (see `wireshark::tshark_with_lua`).
    wireshark::share(directory);
    wireshark::share(&capture);
    capture
}

/// Dissect `message` with the media type registered.
fn dissect(directory: &Path, message: &[u8]) -> Dissection {
    let capture = capture_of(directory, message);
    let script = wireshark::script_for_tshark(&lua_script(), directory);

    let field = |name: &str| {
        let read = wireshark::output(
            wireshark::tshark_with_lua()
                .arg("-r")
                .arg(&capture)
                .args(["-T", "fields", "-E", "aggregator=|", "-e", name])
                .arg("-X")
                .arg(format!("lua_script:{}", script.display())),
        );
        assert!(
            read.status.success(),
            "tshark failed for {name}: {}",
            String::from_utf8_lossy(&read.stderr)
        );
        String::from_utf8_lossy(&read.stdout).trim_end().to_owned()
    };

    let verbose = wireshark::output(
        wireshark::tshark_with_lua()
            .arg("-r")
            .arg(&capture)
            .arg("-V")
            .arg("-X")
            .arg(format!("lua_script:{}", script.display())),
    );

    Dissection {
        tags: field("xml.tag"),
        attributes: field("xml.attribute"),
        text: field("xml.cdata"),
        unopened: field("xml.closing_unopened_tag"),
        verbose: String::from_utf8_lossy(&verbose.stdout).into_owned(),
    }
}

/// Whether an XML parser that is not ours accepts `body`, and which one answered.
///
/// `xmllint` is libxml2 and Python's is expat — two separate implementations, either of which will do.
/// Neither being runnable fails the test: a check that cannot run is not a check that passed.
fn well_formed(directory: &Path, body: &str) -> (bool, &'static str) {
    let path = directory.join("body.xml");
    std::fs::write(&path, body).expect("write the body");
    if tool_available("xmllint", "--version") {
        let checked = Command::new("xmllint")
            .arg("--noout")
            .arg(&path)
            .output()
            .expect("run xmllint");
        return (checked.status.success(), "xmllint (libxml2)");
    }
    if tool_available("python3", "--version") {
        let checked = Command::new("python3")
            .args([
                "-c",
                "import sys,xml.etree.ElementTree as E; E.parse(sys.argv[1])",
            ])
            .arg(&path)
            .output()
            .expect("run python3");
        return (checked.status.success(), "python3 (expat)");
    }
    panic!(
        "neither xmllint nor python3 is runnable, so well-formedness cannot be checked and this test \
         does not pass without one; install libxml2-utils or python3"
    )
}

#[test]
fn wireshark_reads_back_the_dialog_a_ringing_extension_is_reported_with() {
    let body = dialog_info::document(ENTITY, 7, &[ringing()]);

    let directory = work_directory("ringing");
    require_wireshark(&directory);
    let read = dissect(&directory, &notify(&body));

    // The dissector reached the body at all: without the Lua registration this is empty and every
    // assertion below would be on text nobody parsed.
    assert!(
        read.tags.contains("dialog-info"),
        "the body was not dissected as XML — is the media type registered? tags={:?}",
        read.tags
    );

    // Wireshark's own reading of the document's structure.
    for tag in ["<dialog-info", "<dialog ", "<state>", "<local>", "<remote>"] {
        assert!(
            read.tags.contains(tag),
            "{tag} is not among the elements Wireshark parsed: {:?}",
            read.tags
        );
    }

    // The facts a lamp acts on, as Wireshark parsed them rather than as we wrote them.
    for attribute in [
        "xmlns=\"urn:ietf:params:xml:ns:dialog-info\"",
        "state=\"full\"",
        "version=\"7\"",
        "entity=\"sip:201@pbx.example.test\"",
        "id=\"leg-7a1c\"",
        "call-id=\"b2b-9f21@siphon.invalid\"",
        "remote-tag=\"551cd3\"",
        "direction=\"recipient\"",
    ] {
        assert!(
            read.attributes.contains(attribute),
            "{attribute} is not among the attributes Wireshark parsed: {:?}",
            read.attributes
        );
    }

    // A tag that is not known yet must be absent, not empty. Asserted against the decoder's reading, so
    // an encoder that wrote `local-tag=""` would fail here and not only in our own unit test.
    assert!(
        !read.attributes.contains("local-tag"),
        "a tag nobody knows yet reached the wire: {:?}",
        read.attributes
    );

    // The state and the identities, as text the parser separated from the markup.
    assert!(read.text.contains("early"), "state: {:?}", read.text);
    assert!(
        read.text.contains(ENTITY),
        "local identity: {:?}",
        read.text
    );
    assert!(
        read.text.contains("sip:+15550199@carrier.example.test"),
        "remote identity: {:?}",
        read.text
    );

    // **Measured: tshark does not resolve entity references.** It reports the attribute with the escapes
    // intact, so it cannot say that `&amp;` means `&` — that half is asserted by the XML parser in
    // `the_escaped_display_name_means_what_it_stood_for`, which does resolve them.
    //
    // What tshark *can* prove here, and an XML parser cannot: the `"` inside the display name did not
    // terminate the attribute early. Had the escaper missed it, the parser would have ended `display`
    // at that quote and read the rest as further attributes, so the count would change and the value
    // would be truncated. One attribute carrying the whole escaped string is that check.
    assert!(
        read.attributes
            .contains("display=\"Sales &amp; &quot;Support&quot; &lt;ops&gt;\""),
        "the display name was not carried as one escaped attribute: {:?}",
        read.attributes
    );

    assert!(
        read.unopened.is_empty(),
        "Wireshark reported unclosed markup: {:?}",
        read.unopened
    );
    assert!(
        !read.verbose.contains("[Malformed")
            && !read.verbose.contains("[Unknown")
            && !read.verbose.contains("Expert Info"),
        "the dissection carries a note against it"
    );

    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn the_escaped_display_name_means_what_it_stood_for() {
    // The half tshark cannot do: it echoes `&amp;` without resolving it, so only a parser that resolves
    // entity references can say the escaping is *correct* rather than merely balanced. Our escaper wrote
    // `&amp;` and expat is what says that is a single `&` again.
    //
    // This is the assertion a round trip cannot make at all: our own unescaper would agree with our own
    // escaper whatever either of them did.
    let caller = "Sales & \"Support\" <ops>";
    let mut dialog = ringing();
    dialog.remote.display_name = Some(caller.to_owned());
    let body = dialog_info::document(ENTITY, 1, &[dialog]);
    let directory = work_directory("escaping");

    assert!(
        tool_available("python3", "--version"),
        "python3 is not runnable, so the entity references cannot be resolved and this test does not \
         pass without it; install python3"
    );
    let path = directory.join("body.xml");
    std::fs::write(&path, &body).expect("write the body");
    let read = Command::new("python3")
        .args([
            "-c",
            // Reads the display attribute of the remote identity and prints it resolved. Namespaced,
            // because the document declares a default namespace and an unqualified path finds nothing —
            // which would make this pass vacuously by printing an empty string.
            "import sys,xml.etree.ElementTree as E\n\
             ns={'d':'urn:ietf:params:xml:ns:dialog-info'}\n\
             root=E.parse(sys.argv[1]).getroot()\n\
             found=root.findall('./d:dialog/d:remote/d:identity',ns)\n\
             assert len(found)==1, f'expected one remote identity, found {len(found)}'\n\
             sys.stdout.write(found[0].attrib['display'])",
        ])
        .arg(&path)
        .output()
        .expect("run python3");
    assert!(
        read.status.success(),
        "expat could not read the document back: {}",
        String::from_utf8_lossy(&read.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&read.stdout),
        caller,
        "the display name did not survive escaping"
    );

    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn an_idle_extension_dissects_as_a_document_with_no_dialog_in_it() {
    // The lamp going out is a document, so it has to survive the wire as one.
    let body = dialog_info::document(ENTITY, 8, &[]);

    let directory = work_directory("idle");
    let (accepted, parser) = well_formed(&directory, &body);
    assert!(accepted, "{parser} rejected the idle document");

    require_wireshark(&directory);
    let read = dissect(&directory, &notify(&body));
    assert!(read.tags.contains("dialog-info"), "tags={:?}", read.tags);
    assert!(
        !read.tags.contains("<dialog "),
        "an idle extension reported a dialog: {:?}",
        read.tags
    );
    assert!(read.attributes.contains("version=\"8\""));
    assert!(read.unopened.is_empty());

    std::fs::remove_dir_all(&directory).ok();
}

#[test]
fn a_malformed_body_is_refused_by_the_parser_even_where_wireshark_cannot_see_it() {
    // The positive controls, and the measurement behind this test's whole shape.
    //
    // Each case is what a plausibly-wrong encoder emits. The XML parser must refuse every one. Wireshark
    // refuses two of the three — and the third, an element nobody closed, it reads as though nothing
    // were wrong. That is why both decoders are here, and this test is what stops someone dropping the
    // XML parser on the belief that tshark covers it.
    let good = dialog_info::document(ENTITY, 1, &[ringing()]);
    let directory = work_directory("malformed");

    let cases: [(&str, String, bool); 3] = [
        // A builder that forgot a closing tag on one path. Invisible to Wireshark.
        (
            "an unclosed element",
            good.replace("  </dialog>\n", ""),
            false,
        ),
        // Text written through without escaping — the bug the escaper exists to stop.
        (
            "an unescaped ampersand",
            good.replace("Sales &amp;", "Sales &"),
            true,
        ),
        // An attribute value whose closing quote is missing.
        (
            "an attribute left open",
            good.replace("id=\"leg-7a1c\"", "id=\"leg-7a1c"),
            true,
        ),
    ];

    // The control for the controls: the real body must be accepted by the same parser, in this same
    // test, or "the parser refuses the bad ones" would hold just as well for a parser that refuses
    // everything.
    let (accepted, parser) = well_formed(&directory, &good);
    assert!(accepted, "{parser} rejected the body we actually emit");
    for (what, body, _) in &cases {
        let (accepted, parser) = well_formed(&directory, body);
        assert!(!accepted, "{parser} accepted {what}");
    }

    require_wireshark(&directory);

    // What Wireshark makes of the good body, to compare each malformed one against.
    let sound = dissect(&directory, &notify(&good));
    for (what, body, wireshark_sees_it) in &cases {
        let read = dissect(&directory, &notify(body));
        let differs = read.tags != sound.tags
            || read.attributes != sound.attributes
            || !read.unopened.is_empty();
        assert_eq!(
            differs,
            *wireshark_sees_it,
            "{what}: Wireshark's reading {} from the sound body, which is not what this test \
             measured — if the dissector has changed, re-measure before trusting either decoder alone \
             (tags={:?} attributes={:?} unopened={:?})",
            if differs {
                "differs"
            } else {
                "does not differ"
            },
            read.tags,
            read.attributes,
            read.unopened
        );
    }

    std::fs::remove_dir_all(&directory).ok();
}
