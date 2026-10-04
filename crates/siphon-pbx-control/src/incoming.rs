//! What siphon-sip says about a call it hands over, read into what a flow routes on.
//!
//! The `StasisStart` payload carries the INVITE as siphon-sip received it (`invite.ruri` and every
//! header, in order), so the dialled number is the user part of the Request-URI and the caller is the
//! From header. Nothing is normalised here: a number is matched exactly as it arrived.

use std::net::IpAddr;

use crate::diversion::Received as Diverted;

/// Where a call came from, in the two shapes the lookups it feeds need.
///
/// One fact in two forms, because neither serves for both questions. The binding is the string the
/// registrar records a contact's source as, which is how a call is matched to the connection a phone
/// registered on. The address alone is what a trunk is recognised by — the address its SIP is already
/// sent to, or a source network an operator declared for it — and it cannot be read back out of the
/// binding, whose `ip:port` shape an IPv6 address does not survive.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallSource<'a> {
    pub binding: Option<&'a str>,
    pub address: Option<IpAddr>,
}

/// The parts of a handed-over call a flow needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingCall {
    /// The user part of the Request-URI; none when the URI has no user part.
    pub dialled_number: Option<String>,
    /// The host part of the Request-URI (the domain the call was placed to), lower-cased; none when
    /// the URI has no host. It is how an internal call to an extension finds the organisation.
    pub dialled_domain: Option<String>,
    /// The user part of the From URI, empty when it has none.
    pub caller_number: String,
    /// The From display name, empty when none was sent.
    pub caller_name: String,
    /// Where the INVITE came from, written the way the registrar records a binding's source
    /// (`sip:<ip>:<port>;transport=<proto>`), so a call can be matched to the connection a phone
    /// registered on. `None` when the handover did not say.
    pub source: Option<String>,
    /// The address the INVITE came from, as the handover gave it, kept beside [`Self::source`]
    /// because that string's shape cannot be parsed back into one. `None` when the handover did not
    /// say.
    pub source_address: Option<IpAddr>,
    /// What the INVITE already said about the call having been diverted, if anything. A flow that
    /// diverts it again appends to this rather than replacing it, so a call forwarded twice arrives at
    /// the far end carrying both hops.
    pub diverted: Diverted,
}

impl IncomingCall {
    /// Where the call came from, for the lookups that settle who is calling.
    pub fn source(&self) -> CallSource<'_> {
        CallSource {
            binding: self.source.as_deref(),
            address: self.source_address,
        }
    }
}

/// Why a `StasisStart` payload could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IncomingError {
    #[error("the handover carries no INVITE")]
    NoInvite,
    #[error("the request URI {0:?} is not a sip, sips or tel URI")]
    UnsupportedUri(String),
    #[error("the INVITE has no From header")]
    NoFrom,
}

/// Read a `StasisStart` payload.
pub fn parse(payload: &serde_json::Value) -> Result<IncomingCall, IncomingError> {
    let invite = payload.get("invite").ok_or(IncomingError::NoInvite)?;
    let ruri = invite
        .get("ruri")
        .and_then(serde_json::Value::as_str)
        .ok_or(IncomingError::NoInvite)?;
    let dialled_number =
        uri_user(ruri).ok_or_else(|| IncomingError::UnsupportedUri(ruri.to_owned()))?;
    let from = invite
        .get("headers")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|header| {
            let pair = header.as_array()?;
            let name = pair.first()?.as_str()?;
            let value = pair.get(1)?.as_str()?;
            // RFC 3261 §7.3.3: `f` is the compact form of From.
            (name.eq_ignore_ascii_case("from") || name.eq_ignore_ascii_case("f")).then_some(value)
        })
        .ok_or(IncomingError::NoFrom)?;
    let (caller_name, from_uri) = name_addr(from);
    Ok(IncomingCall {
        diverted: Diverted::from_headers(header_pairs(invite)),
        dialled_number,
        dialled_domain: uri_host(ruri),
        caller_number: uri_user(from_uri).flatten().unwrap_or_default(),
        caller_name,
        source: source_of(payload),
        source_address: source_address_of(payload),
    })
}

/// Every `[name, value]` header pair the handover carries, in the order they arrived. siphon-sip emits
/// one pair per header field value, so a header written twice arrives twice.
fn header_pairs(invite: &serde_json::Value) -> impl Iterator<Item = (&str, &str)> {
    invite
        .get("headers")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|header| {
            let pair = header.as_array()?;
            Some((pair.first()?.as_str()?, pair.get(1)?.as_str()?))
        })
}

/// The address the handover says the INVITE came from. Read from the same field [`source_of`] uses
/// rather than out of the string it builds: `sip:<ip>:<port>` is ambiguous for an IPv6 address, and
/// an address is the form every peer lookup that is not the registrar's wants.
fn source_address_of(payload: &serde_json::Value) -> Option<IpAddr> {
    payload
        .get("source_ip")
        .and_then(serde_json::Value::as_str)?
        .parse()
        .ok()
}

/// Where the handover says the INVITE came from, written the way the registrar records a binding's
/// source, so the two can be compared without either side guessing at the other's format.
fn source_of(payload: &serde_json::Value) -> Option<String> {
    let ip = payload
        .get("source_ip")
        .and_then(serde_json::Value::as_str)?;
    let port = payload
        .get("source_port")
        .and_then(serde_json::Value::as_u64)?;
    let transport = payload
        .get("transport")
        .and_then(serde_json::Value::as_str)?
        .to_ascii_lowercase();
    Some(format!("sip:{ip}:{port};transport={transport}"))
}

/// The host part of a sip or sips URI — the domain a call is going to — lower-cased, without a port or
/// parameters. `None` for a tel URI, another scheme, or a URI with no host.
fn uri_host(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once(':')?;
    if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
        return None;
    }
    let before_headers = rest.split('?').next().unwrap_or(rest);
    let hostport = match before_headers.split_once('@') {
        Some((_userinfo, hostport)) => hostport,
        None => before_headers,
    };
    let host = hostport.split([':', ';']).next().unwrap_or_default();
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The user part of a sip, sips or tel URI: `Some(None)` when the URI has none, `None` when it is a
/// URI of another kind.
///
/// Shared with [`crate::transfer`], which reads a `Refer-To` with it: a transfer target is named the
/// same way a dialled number is, and reading it a second way is how the two would come to disagree
/// about a percent-encoded `+` or a user parameter.
pub(crate) fn uri_user(uri: &str) -> Option<Option<String>> {
    let (scheme, rest) = uri.split_once(':')?;
    if scheme.eq_ignore_ascii_case("tel") {
        let number = rest.split(';').next().unwrap_or_default();
        return Some((!number.is_empty()).then(|| percent_decode(number)));
    }
    if !(scheme.eq_ignore_ascii_case("sip") || scheme.eq_ignore_ascii_case("sips")) {
        return None;
    }
    let before_headers = rest.split('?').next().unwrap_or(rest);
    let Some((userinfo, _host)) = before_headers.split_once('@') else {
        return Some(None);
    };
    // RFC 3261 §19.1.1: userinfo is the user, then an optional `:password`; a telephone-subscriber
    // user carries its own `;` parameters.
    let user = userinfo.split([';', ':']).next().unwrap_or_default();
    Some((!user.is_empty()).then(|| percent_decode(user)))
}

/// Split a From value into its display name and URI (RFC 3261 §20.10: name-addr or addr-spec).
fn name_addr(value: &str) -> (String, &str) {
    let value = value.trim();
    let (name, rest) = match value.strip_prefix('"') {
        Some(quoted) => quoted_string(quoted),
        None => match value.find('<') {
            Some(open) => (value[..open].trim().to_owned(), &value[open..]),
            // An addr-spec: the URI runs to the first header parameter.
            None => return (String::new(), value.split(';').next().unwrap_or(value)),
        },
    };
    let rest = rest.trim_start();
    match rest.strip_prefix('<') {
        Some(inner) => (name, inner.split('>').next().unwrap_or(inner)),
        None => (name, rest.split(';').next().unwrap_or(rest)),
    }
}

/// A quoted string's content up to its closing quote, with backslash escapes undone, and what
/// follows it.
fn quoted_string(text: &str) -> (String, &str) {
    let mut name = String::new();
    let mut characters = text.char_indices();
    while let Some((index, character)) = characters.next() {
        match character {
            '\\' => {
                if let Some((_, escaped)) = characters.next() {
                    name.push(escaped);
                }
            }
            '"' => return (name, &text[index + 1..]),
            other => name.push(other),
        }
    }
    (name, "")
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(index + 1).and_then(hex_value),
                bytes.get(index + 2).and_then(hex_value),
            )
        {
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: &u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn payload_with_headers(ruri: &str, headers: Vec<serde_json::Value>) -> serde_json::Value {
        json!({
            "invite": { "method": "INVITE", "ruri": ruri, "headers": headers, "body": null },
            "source_ip": "192.0.2.10",
            "source_port": 5060,
            "transport": "udp",
            "vars": {}
        })
    }

    fn payload(ruri: &str, from: &str) -> serde_json::Value {
        payload_with_headers(
            ruri,
            vec![
                json!(["Via", "SIP/2.0/UDP 192.0.2.10:5060;branch=z9hG4bK-1"]),
                json!(["From", from]),
                json!(["To", format!("<{ruri}>")]),
            ],
        )
    }

    const FROM: &str = "<sip:+15550142@example.com>;tag=1";

    #[test]
    fn the_dialled_number_is_the_user_part_of_the_request_uri() {
        let call = parse(&payload(
            "sip:+15550100@pbx.example.com;transport=udp",
            FROM,
        ))
        .expect("parse");
        assert_eq!(call.dialled_number.as_deref(), Some("+15550100"));
    }

    #[test]
    fn the_dialled_domain_is_the_host_of_the_request_uri_lower_cased_without_a_port() {
        for (ruri, expected) in [
            ("sip:202@Office.Test;transport=udp", Some("office.test")),
            ("sips:202@pbx.example.com:5061", Some("pbx.example.com")),
            ("sip:pbx.example.com", Some("pbx.example.com")),
            ("tel:+15550100", None),
        ] {
            let call = parse(&payload(ruri, FROM)).expect("parse");
            assert_eq!(call.dialled_domain.as_deref(), expected, "{ruri}");
        }
    }

    #[test]
    fn sips_uris_user_parameters_ports_and_percent_encoding_are_understood() {
        for (ruri, expected) in [
            ("sips:204@pbx.example.com", "204"),
            ("sip:+15550100;npdi@pbx.example.com", "+15550100"),
            ("sip:%2B15550100@pbx.example.com", "+15550100"),
            ("SIP:0201@pbx.example.com:5080", "0201"),
        ] {
            let call = parse(&payload(ruri, FROM)).expect("parse");
            assert_eq!(call.dialled_number.as_deref(), Some(expected), "{ruri}");
        }
    }

    #[test]
    fn a_tel_uri_gives_its_subscriber_number() {
        let call = parse(&payload("tel:+15550100;phone-context=example.com", FROM)).expect("parse");
        assert_eq!(call.dialled_number.as_deref(), Some("+15550100"));
    }

    #[test]
    fn a_request_uri_without_a_user_part_dials_nothing() {
        let call = parse(&payload("sip:pbx.example.com", FROM)).expect("parse");
        assert_eq!(call.dialled_number, None);
    }

    #[test]
    fn other_uri_schemes_are_refused() {
        assert_eq!(
            parse(&payload("urn:service:sos", FROM)),
            Err(IncomingError::UnsupportedUri("urn:service:sos".to_owned()))
        );
    }

    #[test]
    fn the_caller_is_the_from_header_with_its_display_name() {
        for (from, number, name) in [
            (
                "\"Test Caller\" <sip:+15550142@example.com>;tag=abc",
                "+15550142",
                "Test Caller",
            ),
            (
                "Test Caller <sip:+15550142@example.com>;tag=abc",
                "+15550142",
                "Test Caller",
            ),
            ("<sips:alice@example.com>;tag=abc", "alice", ""),
            ("sip:+15550142@example.com;tag=abc", "+15550142", ""),
            (
                "\"Say \\\"hi\\\"\" <tel:+15550142>",
                "+15550142",
                "Say \"hi\"",
            ),
            ("<sip:example.com>;tag=abc", "", ""),
        ] {
            let call = parse(&payload("sip:+15550100@pbx.example.com", from)).expect("parse");
            assert_eq!(call.caller_number, number, "{from}");
            assert_eq!(call.caller_name, name, "{from}");
        }
    }

    #[test]
    fn header_names_match_whatever_their_case_and_the_compact_form_counts() {
        for name in ["from", "FROM", "f"] {
            let call = parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                vec![json!([name, FROM])],
            ))
            .expect("parse");
            assert_eq!(call.caller_number, "+15550142", "{name}");
        }
    }

    #[test]
    fn the_source_is_read_as_both_a_registrar_binding_and_an_address() {
        let call = parse(&payload("sip:+15550100@pbx.example.com", FROM)).expect("parse");
        assert_eq!(
            call.source.as_deref(),
            Some("sip:192.0.2.10:5060;transport=udp")
        );
        assert_eq!(
            call.source(),
            CallSource {
                binding: Some("sip:192.0.2.10:5060;transport=udp"),
                address: Some("192.0.2.10".parse().expect("address")),
            }
        );
    }

    #[test]
    fn an_ipv6_source_gives_an_address_the_binding_string_could_not_be_parsed_back_into() {
        let mut payload = payload("sip:+15550100@pbx.example.com", FROM);
        payload["source_ip"] = json!("2001:db8::10");
        let call = parse(&payload).expect("parse");
        assert_eq!(
            call.source_address,
            Some("2001:db8::10".parse::<IpAddr>().expect("address"))
        );
    }

    #[test]
    fn a_handover_that_says_nothing_about_its_source_gives_neither_shape() {
        let mut payload = payload("sip:+15550100@pbx.example.com", FROM);
        payload
            .as_object_mut()
            .expect("object")
            .remove("source_ip")
            .expect("source_ip");
        let call = parse(&payload).expect("parse");
        assert_eq!(call.source(), CallSource::default());
    }

    #[test]
    fn a_handover_without_an_invite_or_a_from_header_is_refused() {
        assert_eq!(parse(&json!({ "vars": {} })), Err(IncomingError::NoInvite));
        assert_eq!(
            parse(&payload_with_headers(
                "sip:+15550100@pbx.example.com",
                vec![json!(["To", "<sip:+15550100@pbx.example.com>"])],
            )),
            Err(IncomingError::NoFrom)
        );
    }
}
