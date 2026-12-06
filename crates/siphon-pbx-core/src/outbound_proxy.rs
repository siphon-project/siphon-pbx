//! A trunk's outbound proxy: the SIP URI every request of the trunk is sent to, while the trunk's host
//! stays the registrar and address-of-record domain.
//!
//! For a carrier whose domain has no DNS record, or whose requests must reach its SBC: the REGISTER's
//! Request-URI is the registrar (the domain), To and From are the address-of-record, and the datagram goes
//! to the proxy. A call out over the trunk is the same: the Request-URI names the domain, the next hop is
//! the proxy. siphon-sip does the sending; this is only what a proxy may be, so what siphon-sip is handed is
//! always a URI it accepts (`sip:host[:port][;transport=udp|tcp|tls]`, `sips:` meaning TLS).

use std::net::Ipv6Addr;

use crate::error::{Error, Result};
use crate::hostnames::Hostname;

/// The longest proxy URI accepted, which migration 0130's CHECK also holds the column to.
pub const MAX_LENGTH: usize = 255;

/// A proxy as typed into a trunk's settings: none if left blank, else the URI normalised (scheme and host in
/// lower case, a transport only where it says something the scheme does not).
pub fn checked(text: Option<&str>) -> Result<Option<String>> {
    let Some(text) = text.map(str::trim).filter(|text| !text.is_empty()) else {
        return Ok(None);
    };
    let refused = |why: &str| {
        Error::Invalid(format!(
            "{text:?} is not an outbound proxy: {why}. Give a SIP URI such as sip:sbc.example.com:5060;transport=udp"
        ))
    };
    if text.len() > MAX_LENGTH {
        return Err(refused(&format!("at most {MAX_LENGTH} characters")));
    }
    let (secure, rest) =
        split_scheme(text).ok_or_else(|| refused("it starts with sip: or sips:"))?;
    if rest.contains('?') {
        return Err(refused("it takes no headers"));
    }
    let mut parts = rest.split(';');
    let authority = parts.next().unwrap_or_default();
    if authority.contains('@') {
        return Err(refused("it takes no user part"));
    }
    let (host, port) = split_authority(authority).map_err(|why| refused(&why))?;
    let mut transport: Option<&'static str> = None;
    for parameter in parts {
        let (name, value) = parameter.split_once('=').unwrap_or((parameter, ""));
        if !name.eq_ignore_ascii_case("transport") {
            return Err(refused(&format!(
                "the only parameter it takes is transport, not {name:?}"
            )));
        }
        if transport.is_some() {
            return Err(refused("transport is given once"));
        }
        transport = Some(match value.to_ascii_lowercase().as_str() {
            "udp" => "udp",
            "tcp" => "tcp",
            "tls" => "tls",
            _ => return Err(refused("the transport is udp, tcp or tls")),
        });
    }
    if secure && matches!(transport, Some("udp" | "tcp")) {
        return Err(refused(
            "sips: is TLS, so it cannot also say transport=udp or transport=tcp",
        ));
    }
    let mut uri = format!("{}:{host}", if secure { "sips" } else { "sip" });
    if let Some(port) = port {
        uri.push_str(&format!(":{port}"));
    }
    // `sips:` already says TLS, so a transport it agrees with adds nothing.
    if let Some(transport) = transport.filter(|_| !secure) {
        uri.push_str(&format!(";transport={transport}"));
    }
    Ok(Some(uri))
}

/// The proxy as siphon-sip is told it: the stored URI with its port written out. siphon-sip resolves a proxy
/// host by A/AAAA only, never SRV or NAPTR, so a URI with no port is given the default of its transport,
/// 5060 for UDP and TCP and 5061 for TLS (`sips:` or `transport=tls`). A URI that has a port is returned as
/// it is. What is stored stays what was given.
pub fn rendered(stored: &str) -> String {
    let (head, parameters) = match stored.split_once(';') {
        Some((head, parameters)) => (head, Some(parameters)),
        None => (stored, None),
    };
    let (secure, authority) = match split_scheme(head) {
        Some(parts) => parts,
        None => return stored.to_owned(),
    };
    let has_port = match authority.strip_prefix('[') {
        Some(inside) => inside
            .split_once(']')
            .is_some_and(|(_, after)| !after.is_empty()),
        None => authority.contains(':'),
    };
    if has_port {
        return stored.to_owned();
    }
    let tls = secure
        || parameters.is_some_and(|parameters| {
            parameters
                .split(';')
                .any(|parameter| parameter.eq_ignore_ascii_case("transport=tls"))
        });
    let port = if tls { 5061 } else { 5060 };
    match parameters {
        Some(parameters) => format!("{head}:{port};{parameters}"),
        None => format!("{head}:{port}"),
    }
}

/// The proxy as the control plane's `next_hop` of a call out: [`rendered`], as a `sip:` URI that always
/// names its transport, `sips:` becoming `sip:` with `transport=tls`, and a URI that names none taking the
/// trunk's own (`trunk_transport`, the word the trunk stores).
pub fn next_hop(stored: &str, trunk_transport: &str) -> String {
    let full = rendered(stored);
    let (head, parameters) = match full.split_once(';') {
        Some((head, parameters)) => (head, Some(parameters)),
        None => (full.as_str(), None),
    };
    let (secure, authority) = match split_scheme(head) {
        Some(parts) => parts,
        None => return full,
    };
    let transport = match parameters.and_then(|parameters| parameters.strip_prefix("transport=")) {
        Some(named) => named.to_owned(),
        None if secure => "tls".to_owned(),
        None => trunk_transport.to_owned(),
    };
    format!("sip:{authority};transport={transport}")
}

/// The host of a stored proxy (lower case, an IPv6 address in brackets): the address its trunk's requests
/// go to, and so the one the carrier's own requests for the trunk come from. `None` for a value that is not
/// a proxy [`checked`] would have stored.
pub fn host(stored: &str) -> Option<String> {
    let head = stored.split(';').next()?;
    let (_, authority) = split_scheme(head)?;
    split_authority(authority).ok().map(|(host, _)| host)
}

/// Whether the scheme is `sips:`, and what follows it; none for any other scheme.
fn split_scheme(text: &str) -> Option<(bool, &str)> {
    let colon = text.find(':')?;
    let (scheme, rest) = (&text[..colon], &text[colon + 1..]);
    if scheme.eq_ignore_ascii_case("sip") {
        Some((false, rest))
    } else if scheme.eq_ignore_ascii_case("sips") {
        Some((true, rest))
    } else {
        None
    }
}

/// The host (lower case, an IPv6 address in brackets) and the port of `host[:port]`.
fn split_authority(authority: &str) -> std::result::Result<(String, Option<u16>), String> {
    let (host_text, port_text) = match authority.strip_prefix('[') {
        Some(inside) => {
            let (address, after) = inside
                .split_once(']')
                .ok_or_else(|| "an IPv6 address closes its bracket".to_owned())?;
            address
                .parse::<Ipv6Addr>()
                .map_err(|_| "the bracketed host is not an IPv6 address".to_owned())?;
            let port = match after {
                "" => None,
                other => Some(
                    other
                        .strip_prefix(':')
                        .ok_or_else(|| "only a port follows the host".to_owned())?,
                ),
            };
            (format!("[{address}]"), port)
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host.to_owned(), Some(port)),
            None => (authority.to_owned(), None),
        },
    };
    let host = Hostname::parse(&host_text)
        .map_err(|_| "it needs a host that is a DNS name or an IP address".to_owned())?;
    let port = match port_text {
        None => None,
        Some(digits) => {
            let port = digits
                .parse::<u16>()
                .ok()
                .filter(|port| *port != 0 && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .ok_or_else(|| "the port is between 1 and 65535".to_owned())?;
            Some(port)
        }
    };
    Ok((host.as_str().to_owned(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepted(text: &str) -> String {
        checked(Some(text))
            .expect("accepted")
            .expect("a proxy is kept")
    }

    fn refusal(text: &str) -> String {
        match checked(Some(text)) {
            Err(Error::Invalid(message)) => message,
            other => panic!("{text:?} should be refused, got {other:?}"),
        }
    }

    #[test]
    fn blank_or_absent_is_no_proxy() {
        assert_eq!(checked(None).expect("none"), None);
        assert_eq!(checked(Some("")).expect("empty"), None);
        assert_eq!(checked(Some("   ")).expect("blank"), None);
    }

    #[test]
    fn accepted_forms_are_normalised() {
        assert_eq!(accepted("sip:sbc.example.com"), "sip:sbc.example.com");
        assert_eq!(
            accepted("  SIP:SBC.Example.COM:5060;Transport=UDP "),
            "sip:sbc.example.com:5060;transport=udp"
        );
        assert_eq!(
            accepted("sip:192.0.2.10:5080;transport=tcp"),
            "sip:192.0.2.10:5080;transport=tcp"
        );
        assert_eq!(
            accepted("sip:198.51.100.7;transport=tls"),
            "sip:198.51.100.7;transport=tls"
        );
        assert_eq!(
            accepted("sips:sbc.example.com:5061"),
            "sips:sbc.example.com:5061"
        );
        assert_eq!(
            accepted("SIPS:sbc.example.com;transport=tls"),
            "sips:sbc.example.com"
        );
        assert_eq!(
            accepted("sip:[2001:DB8::1]:5060;transport=udp"),
            "sip:[2001:db8::1]:5060;transport=udp"
        );
        assert_eq!(accepted("sip:[2001:db8::1]"), "sip:[2001:db8::1]");
        assert_eq!(accepted("sip:sbc.invalid:65535"), "sip:sbc.invalid:65535");
    }

    #[test]
    fn a_proxy_is_refused_for_each_way_it_is_not_one() {
        for (text, fragment) in [
            ("sbc.example.com", "starts with sip: or sips:"),
            ("tel:+15550100", "starts with sip: or sips:"),
            ("http://sbc.example.com", "starts with sip: or sips:"),
            ("sip:", "needs a host"),
            ("sip:;transport=udp", "needs a host"),
            ("sip:user@sbc.example.com", "no user part"),
            ("sip:sbc.example.com:0", "between 1 and 65535"),
            ("sip:sbc.example.com:65536", "between 1 and 65535"),
            ("sip:sbc.example.com:50x0", "between 1 and 65535"),
            ("sip:sbc.example.com:", "between 1 and 65535"),
            ("sip:sbc.example.com;transport=sctp", "udp, tcp or tls"),
            ("sip:sbc.example.com;transport=", "udp, tcp or tls"),
            ("sip:sbc.example.com;lr", "only parameter"),
            ("sip:sbc.example.com;transport=udp;lr", "only parameter"),
            (
                "sip:sbc.example.com;transport=udp;transport=tcp",
                "given once",
            ),
            ("sip:sbc.example.com?subject=x", "no headers"),
            ("sip:[2001:db8::1", "closes its bracket"),
            ("sip:[sbc]:5060", "not an IPv6 address"),
            ("sip:[2001:db8::1]x", "only a port follows"),
            ("sip:bad_host.example.com", "needs a host"),
            ("sip:${HOME}", "needs a host"),
        ] {
            let message = refusal(text);
            assert!(
                message.contains(fragment),
                "{text:?} was refused with {message:?}, which does not say {fragment:?}"
            );
        }
    }

    #[test]
    fn rendering_writes_out_the_default_port_of_the_transport_and_keeps_a_given_one() {
        for (stored, rendered_as) in [
            ("sip:sbc.example.com", "sip:sbc.example.com:5060"),
            (
                "sip:sbc.example.com;transport=udp",
                "sip:sbc.example.com:5060;transport=udp",
            ),
            (
                "sip:sbc.example.com;transport=tcp",
                "sip:sbc.example.com:5060;transport=tcp",
            ),
            (
                "sip:sbc.example.com;transport=tls",
                "sip:sbc.example.com:5061;transport=tls",
            ),
            ("sips:sbc.example.com", "sips:sbc.example.com:5061"),
            ("sip:192.0.2.10", "sip:192.0.2.10:5060"),
            ("sip:[2001:db8::1]", "sip:[2001:db8::1]:5060"),
            ("sips:[2001:db8::1]", "sips:[2001:db8::1]:5061"),
            // A port that was given stays, whatever the transport's default is.
            ("sip:sbc.example.com:5080", "sip:sbc.example.com:5080"),
            (
                "sip:sbc.example.com:5060;transport=tcp",
                "sip:sbc.example.com:5060;transport=tcp",
            ),
            ("sips:sbc.example.com:5099", "sips:sbc.example.com:5099"),
            (
                "sip:[2001:db8::1]:5080;transport=udp",
                "sip:[2001:db8::1]:5080;transport=udp",
            ),
            (
                "sip:sbc.example.com:5061;transport=tls",
                "sip:sbc.example.com:5061;transport=tls",
            ),
        ] {
            assert_eq!(rendered(stored), rendered_as, "{stored}");
        }
    }

    #[test]
    fn the_control_plane_hop_always_names_its_transport() {
        for (stored, trunk_transport, hop) in [
            (
                "sip:sbc.example.com",
                "udp",
                "sip:sbc.example.com:5060;transport=udp",
            ),
            (
                "sip:sbc.example.com",
                "tcp",
                "sip:sbc.example.com:5060;transport=tcp",
            ),
            (
                "sip:sbc.example.com;transport=tcp",
                "udp",
                "sip:sbc.example.com:5060;transport=tcp",
            ),
            (
                "sip:sbc.example.com;transport=tls",
                "udp",
                "sip:sbc.example.com:5061;transport=tls",
            ),
            (
                "sips:sbc.example.com",
                "udp",
                "sip:sbc.example.com:5061;transport=tls",
            ),
            (
                "sips:sbc.example.com:5099",
                "tcp",
                "sip:sbc.example.com:5099;transport=tls",
            ),
            (
                "sip:[2001:db8::1]:5080",
                "udp",
                "sip:[2001:db8::1]:5080;transport=udp",
            ),
        ] {
            assert_eq!(next_hop(stored, trunk_transport), hop, "{stored}");
        }
    }

    #[test]
    fn sips_with_a_cleartext_transport_is_refused_and_with_tls_is_not() {
        assert!(refusal("sips:sbc.example.com;transport=udp").contains("sips: is TLS"));
        assert!(refusal("sips:sbc.example.com;transport=tcp").contains("sips: is TLS"));
        assert_eq!(
            accepted("sips:sbc.example.com;transport=tls"),
            "sips:sbc.example.com"
        );
    }

    #[test]
    fn a_proxy_over_the_length_is_refused_and_a_long_one_under_it_is_not() {
        let label = "a".repeat(60);
        let under = format!("sip:{label}.{label}.{label}.example.com:5060");
        assert!(under.len() < MAX_LENGTH);
        assert!(checked(Some(&under)).expect("under the limit").is_some());
        let over = format!("sip:{label}.{label}.{label}.{label}.{label}.example.com");
        assert!(over.len() > MAX_LENGTH);
        assert!(refusal(&over).contains("at most 255"));
    }

    #[test]
    fn the_host_of_a_stored_proxy_is_its_name_or_address_alone() {
        assert_eq!(
            host("sip:sbc.example.com:5060;transport=udp").as_deref(),
            Some("sbc.example.com")
        );
        assert_eq!(host("sip:192.0.2.10").as_deref(), Some("192.0.2.10"));
        assert_eq!(
            host("sip:[2001:db8::7]:5070;transport=tcp").as_deref(),
            Some("[2001:db8::7]")
        );
        assert_eq!(
            host("sips:sbc.example.com:5061").as_deref(),
            Some("sbc.example.com")
        );
        // What `checked` would never have stored has no host.
        assert_eq!(host("mailto:sbc@example.com"), None);
        assert_eq!(host("sbc.example.com"), None);
    }
}
