//! The remote-provisioning document Linphone fetches, so a softphone is set up by opening a link
//! instead of by typing a server, a transport, a username and a password into six fields.
//!
//! Linphone reads an XML rendering of its own configuration file: named sections of named entries,
//! each marked `overwrite` so it replaces whatever the phone had rather than being ignored. What
//! goes in it here is one account: where to register (the organisation's SIP domain, over TLS),
//! who as (the extension), and what with.
//!
//! What it is set up with is the MD5 HA1 the PBX already stores, never a password. Linphone's
//! `auth_info` takes `ha1` in place of `passwd` and answers a digest challenge with it, so a phone
//! can be provisioned long after its password was shown once and thrown away. An HA1 still
//! authenticates as the extension, so the document is a credential in its own right: it is served
//! once, to whoever holds an unused token, and never again (see [`crate::provisioning`]).
//!
//! `transient_provisioning` is set so Linphone applies the document once rather than keeping the
//! URL and fetching it at every start, which would be a failing request for ever after: the token
//! is spent by the time the phone has read it.
//!
//! Checked with an independent parser rather than by reading back what we wrote: a document with a
//! display name full of markup was put through `xmllint --noout` (well-formed) and then through a
//! parser that walked the sections and printed each entry, which read the identity back as
//! `"Sales & \"Support\" <x>" <sip:201@pbx.example.com>` — the SIP quoting intact underneath the
//! XML escaping. The tests below assert the escaped form, so a change that breaks either layer
//! fails without the tools being present.

use crate::provisioning::{Account, Profile};
use crate::trunks::DEFAULT_TLS_PORT;

/// How often a phone re-registers, in seconds.
const REGISTER_EXPIRES: u32 = 3600;

/// The media type the document is served as.
pub const CONTENT_TYPE: &str = "application/xml; charset=utf-8";

/// The provisioning document for `profile`, as Linphone's remote provisioning reads it.
pub fn document(profile: &Profile) -> String {
    match &profile.account {
        Account::Pbx {
            sip_domain,
            realm,
            ha1_md5,
        } => {
            let number = profile.number.as_str();
            let address = format!("sip:{number}@{sip_domain}");
            render(
                profile,
                sip_domain,
                &address,
                realm,
                vec![
                    ("username", number),
                    ("userid", number),
                    ("realm", realm.as_str()),
                    ("domain", sip_domain.as_str()),
                    ("ha1", ha1_md5.as_str()),
                    ("algorithm", "MD5"),
                ],
            )
        }
        // An IMS subscriber's desk phone (TS 24.229 §5.1.1.2): it registers the user's public
        // identity through the organisation's internet P-CSCF over TLS, and answers the challenge as
        // its own private identity. `username` is the user part of the identity, which is how
        // Linphone finds an account's credentials; `userid` is what goes in the digest. No `ha1` and
        // no `passwd`: the subscriber's credential is provisioned in the home subscriber server.
        Account::Ims {
            impu,
            impi,
            home_domain,
            pcscf,
        } => {
            let user = impu
                .split_once(':')
                .and_then(|(_, rest)| rest.split_once('@'))
                .map_or("", |(user, _)| user);
            render(
                profile,
                pcscf,
                impu,
                home_domain,
                vec![
                    ("username", user),
                    ("userid", impi.as_str()),
                    ("realm", home_domain.as_str()),
                    ("domain", home_domain.as_str()),
                ],
            )
        }
    }
}

/// The document itself: one account registering `address` through `proxy_host` over TLS, with the
/// `auth_info` entries given.
fn render(
    profile: &Profile,
    proxy_host: &str,
    address: &str,
    realm: &str,
    auth_info: Vec<(&str, &str)>,
) -> String {
    // The port is explicit: `sip:` defaults to 5060 whatever the transport parameter says (RFC 3261
    // section 19.1.2), and plain SIP is not served at all.
    let proxy = format!("<sip:{proxy_host}:{DEFAULT_TLS_PORT};transport=tls>");
    let identity = match sip_display_name(&profile.name) {
        Some(name) => format!("{name} <{address}>"),
        None => address.to_owned(),
    };
    let expires = REGISTER_EXPIRES.to_string();

    let sections: [(&str, Vec<(&str, &str)>); 5] = [
        (
            "misc",
            // Applied once: the token this was fetched with is spent, so there is nothing to come
            // back to.
            vec![("transient_provisioning", "1")],
        ),
        (
            "sip",
            vec![
                ("default_proxy", "0"),
                // The registration travels over TLS and the media over SRTP, but not at the cost of
                // a call: a leg that cannot negotiate it still goes through.
                ("media_encryption", "srtp"),
                ("media_encryption_mandatory", "0"),
            ],
        ),
        ("auth_info_0", auth_info),
        (
            "proxy_0",
            vec![
                ("reg_proxy", proxy.as_str()),
                // Everything the phone sends goes through the PBX (or, for an IMS subscriber, the
                // P-CSCF), not straight to whoever it is calling.
                ("reg_route", proxy.as_str()),
                ("reg_identity", identity.as_str()),
                ("realm", realm),
                ("reg_expires", expires.as_str()),
                ("reg_sendregister", "1"),
                // Neither is served yet: presence would be published to nothing, and AVPF needs the
                // far end to have agreed to it.
                ("publish", "0"),
                ("avpf", "0"),
            ],
        ),
        ("net", vec![("dns_srv_enabled", "1")]),
    ];

    let mut document = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    document.push_str(
        "<config xmlns=\"http://www.linphone.org/xsds/lpconfig.xsd\"\n        \
         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\"\n        \
         xsi:schemaLocation=\"http://www.linphone.org/xsds/lpconfig.xsd lpconfig.xsd\">\n",
    );
    for (section, entries) in sections {
        document.push_str(&format!("  <section name=\"{section}\">\n"));
        for (name, value) in entries {
            document.push_str(&format!(
                "    <entry name=\"{name}\" overwrite=\"true\">{}</entry>\n",
                escape(value)
            ));
        }
        document.push_str("  </section>\n");
    }
    document.push_str("</config>\n");
    document
}

/// `name` as the display name of a SIP address, quoted and with what a quoted string cannot hold
/// escaped (RFC 3261 section 25.1). `None` where there is nothing worth showing.
fn sip_display_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let escaped: String = trimmed
        .chars()
        // A quoted string holds neither a raw quote nor a raw backslash, and a control character
        // has no business in a display name at all.
        .filter(|character| !character.is_control())
        .flat_map(|character| {
            match character {
                '"' | '\\' => Some('\\'),
                _ => None,
            }
            .into_iter()
            .chain(std::iter::once(character))
        })
        .collect();
    Some(format!("\"{escaped}\""))
}

/// `text` with the five characters XML reserves written as entities, so a name with an ampersand in
/// it cannot end the entry early or turn into markup.
fn escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(name: &str) -> Profile {
        Profile {
            number: "201".to_owned(),
            name: name.to_owned(),
            account: Account::Pbx {
                sip_domain: "pbx.example.com".to_owned(),
                realm: "pbx.example.com".to_owned(),
                ha1_md5: "0123456789abcdef0123456789abcdef".to_owned(),
            },
        }
    }

    fn ims_profile() -> Profile {
        Profile {
            number: "201".to_owned(),
            name: "Reception".to_owned(),
            account: Account::Ims {
                impu: "sip:+15550101@ims.example.com".to_owned(),
                impi: "desk-201@ims.example.com".to_owned(),
                home_domain: "ims.example.com".to_owned(),
                pcscf: "pcscf.ims.example.com".to_owned(),
            },
        }
    }

    #[test]
    fn an_ims_desk_phone_registers_its_public_identity_through_the_internet_p_cscf_over_tls() {
        let document = super::document(&ims_profile());
        assert_eq!(
            entry(&document, "proxy_0", "reg_proxy").as_deref(),
            Some("&lt;sip:pcscf.ims.example.com:5061;transport=tls&gt;")
        );
        assert_eq!(
            entry(&document, "proxy_0", "reg_route"),
            entry(&document, "proxy_0", "reg_proxy"),
            "every request goes through the P-CSCF, its outbound proxy"
        );
        assert_eq!(
            entry(&document, "proxy_0", "reg_identity").as_deref(),
            Some("&quot;Reception&quot; &lt;sip:+15550101@ims.example.com&gt;"),
            "the identity it registers is the user's IMS public identity, not the extension"
        );
        assert_eq!(
            entry(&document, "proxy_0", "realm").as_deref(),
            Some("ims.example.com")
        );
    }

    #[test]
    fn an_ims_desk_phone_authenticates_as_its_own_private_identity_and_is_given_no_credential() {
        let document = super::document(&ims_profile());
        assert_eq!(
            entry(&document, "auth_info_0", "userid").as_deref(),
            Some("desk-201@ims.example.com"),
            "the digest username is the desk phone's private identity, not the mobile's"
        );
        // Linphone finds an account's credentials by the user part of its identity.
        assert_eq!(
            entry(&document, "auth_info_0", "username").as_deref(),
            Some("+15550101")
        );
        assert_eq!(
            entry(&document, "auth_info_0", "realm").as_deref(),
            Some("ims.example.com")
        );
        // The credential is the home subscriber server's. The PBX never held it, so the phone asks
        // its user for the password on the first challenge.
        assert_eq!(entry(&document, "auth_info_0", "ha1"), None);
        assert!(!document.contains("passwd"));
        // The positive control: the same document for a phone registered here does carry its digest.
        assert!(
            entry(
                &super::document(&profile("Reception")),
                "auth_info_0",
                "ha1"
            )
            .is_some()
        );
    }

    /// The text of `<entry name="...">` inside `<section name="...">`, found the way an XML reader
    /// would rather than by trusting the order the document is written in.
    fn entry(document: &str, section: &str, name: &str) -> Option<String> {
        let start = document.find(&format!("<section name=\"{section}\">"))?;
        let rest = document.get(start..)?;
        let end = rest.find("</section>")?;
        let body = rest.get(..end)?;
        let opening = format!("<entry name=\"{name}\" overwrite=\"true\">");
        let at = body.find(&opening)? + opening.len();
        let value = body.get(at..)?;
        Some(value.get(..value.find("</entry>")?)?.to_owned())
    }

    #[test]
    fn the_phone_is_told_to_register_in_the_organisations_sip_domain_over_tls() {
        let document = super::document(&profile("Reception"));
        // The port is spelled out: a sip: URI is 5060 by default however the transport parameter
        // reads, and 5060 is not served.
        assert_eq!(
            entry(&document, "proxy_0", "reg_proxy").as_deref(),
            Some("&lt;sip:pbx.example.com:5061;transport=tls&gt;")
        );
        assert_eq!(
            entry(&document, "proxy_0", "reg_route"),
            entry(&document, "proxy_0", "reg_proxy"),
            "every request the phone sends goes through the PBX"
        );
        assert_eq!(
            entry(&document, "proxy_0", "reg_identity").as_deref(),
            Some("&quot;Reception&quot; &lt;sip:201@pbx.example.com&gt;")
        );
        assert_eq!(
            entry(&document, "proxy_0", "reg_sendregister").as_deref(),
            Some("1")
        );
        assert_eq!(
            entry(&document, "proxy_0", "reg_expires").as_deref(),
            Some("3600")
        );
    }

    #[test]
    fn the_credential_is_the_stored_digest_and_there_is_no_password_in_the_document() {
        let document = super::document(&profile("Reception"));
        assert_eq!(
            entry(&document, "auth_info_0", "ha1").as_deref(),
            Some("0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            entry(&document, "auth_info_0", "algorithm").as_deref(),
            Some("MD5"),
            "the digest is an MD5 HA1, so the phone must not offer another algorithm with it"
        );
        assert_eq!(
            entry(&document, "auth_info_0", "username").as_deref(),
            Some("201")
        );
        assert_eq!(
            entry(&document, "auth_info_0", "userid").as_deref(),
            Some("201"),
            "the authentication username, which a phone with an empty one fails to register with"
        );
        assert_eq!(
            entry(&document, "auth_info_0", "realm").as_deref(),
            Some("pbx.example.com"),
            "the realm the digest was made for, or it answers no challenge"
        );
        assert!(
            !document.contains("passwd"),
            "there is no password to put in: only its digest was ever stored"
        );
    }

    #[test]
    fn the_document_is_applied_once_rather_than_fetched_again_at_every_start() {
        // The token in the URL is spent by the time the phone has read this, so a phone that kept
        // the URL would fail that request for ever.
        let document = super::document(&profile("Reception"));
        assert_eq!(
            entry(&document, "misc", "transient_provisioning").as_deref(),
            Some("1")
        );
    }

    #[test]
    fn media_is_encrypted_where_the_far_end_agrees_and_the_call_still_goes_through_where_it_does_not()
     {
        let document = super::document(&profile("Reception"));
        assert_eq!(
            entry(&document, "sip", "media_encryption").as_deref(),
            Some("srtp")
        );
        assert_eq!(
            entry(&document, "sip", "media_encryption_mandatory").as_deref(),
            Some("0")
        );
    }

    #[test]
    fn a_name_with_markup_in_it_cannot_escape_its_entry() {
        let document = super::document(&profile("Sales & \"Support\" <x>"));
        let identity = entry(&document, "proxy_0", "reg_identity").expect("identity");
        // Quoted for SIP first (the backslashes), then escaped for XML (the entities), so neither
        // layer can be broken out of.
        assert_eq!(
            identity,
            "&quot;Sales &amp; \\&quot;Support\\&quot; &lt;x&gt;&quot; &lt;sip:201@pbx.example.com&gt;"
        );
        assert!(
            !document.contains("<x>"),
            "no raw markup reaches the document"
        );
    }

    #[test]
    fn a_control_character_in_a_name_is_dropped_rather_than_written_into_the_document() {
        // XML 1.0 cannot carry most control characters at all, escaped or not.
        let document = super::document(&profile("Front\u{0}Desk\u{7}"));
        let identity = entry(&document, "proxy_0", "reg_identity").expect("identity");
        assert_eq!(
            identity,
            "&quot;FrontDesk&quot; &lt;sip:201@pbx.example.com&gt;"
        );
        assert!(
            !document
                .chars()
                .any(|character| character.is_control() && character != '\n')
        );
    }

    #[test]
    fn an_extension_with_no_name_gets_a_bare_address() {
        let document = super::document(&profile("   "));
        assert_eq!(
            entry(&document, "proxy_0", "reg_identity").as_deref(),
            Some("sip:201@pbx.example.com")
        );
    }

    #[test]
    fn the_document_is_the_xml_linphones_provisioning_expects() {
        let document = super::document(&profile("Reception"));
        assert!(document.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert!(document.contains("xmlns=\"http://www.linphone.org/xsds/lpconfig.xsd\""));
        assert!(document.ends_with("</config>\n"));
        // Every entry says it replaces what the phone had; without it Linphone keeps the old value.
        let entries = document.matches("<entry name=").count();
        assert_eq!(document.matches("overwrite=\"true\"").count(), entries);
        assert_eq!(CONTENT_TYPE, "application/xml; charset=utf-8");
    }
}
