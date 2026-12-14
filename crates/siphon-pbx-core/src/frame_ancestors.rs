//! The origins allowed to frame the web interface (`SIPHON_PBX_FRAME_ANCESTORS`).
//!
//! Each entry is one exact origin, `scheme://host[:port]`, and is kept in the form a browser serialises an
//! origin in (lower case, no default port, no trailing slash). That form is what goes into the content
//! security policy's `frame-ancestors`, and it is also what a page compares a message's `origin` against,
//! so the two can never disagree about which parent is allowed.
//!
//! The keyword `'self'` (with its quotes, as in a content security policy) is accepted next to the origins: the
//! framing page and this interface then share the origin the browser sees, which no fixed origin can name for
//! a deployment reached under more than one host. It is kept as written, in lower case.
//!
//! Wildcards are refused. A wildcard origin would let any subdomain frame the interface, and it cannot be
//! compared exactly against a message's origin.

/// The keyword that names the origin the interface itself is served from.
pub const SELF_KEYWORD: &str = "'self'";

/// Parse every listed origin into its serialised form, refusing the first that is not one. The keyword
/// `'self'` passes as it is. Duplicates after normalising are listed once, in the order first given.
pub fn parse(entries: &[String]) -> Result<Vec<String>, String> {
    let mut origins: Vec<String> = Vec::with_capacity(entries.len());
    for entry in entries {
        let origin = if entry.trim().eq_ignore_ascii_case(SELF_KEYWORD) {
            SELF_KEYWORD.to_owned()
        } else {
            parse_origin(entry)?
        };
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    Ok(origins)
}

/// One origin, `https://host[:port]` or `http://host[:port]`, in serialised form.
pub fn parse_origin(text: &str) -> Result<String, String> {
    let trimmed = text.trim();
    let refused = |why: &str| format!("{trimmed:?} is not an origin: {why}");
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(refused("it must start with https:// or http://"));
    };
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return Err(refused("it must start with https:// or http://")),
    };
    // A browser's origin has no path; one trailing slash is the common way to write it and is dropped.
    let authority = rest.strip_suffix('/').unwrap_or(rest);
    if authority.contains(['/', '?', '#']) {
        return Err(refused("an origin has no path, query or fragment"));
    }
    if authority.contains('@') {
        return Err(refused("an origin names no user"));
    }
    if authority.contains('*') {
        return Err(refused(
            "wildcards are not allowed: name each origin that may frame the interface",
        ));
    }
    let (host, port) = split_port(authority).map_err(refused)?;
    let host = check_host(host).map_err(refused)?;
    match port {
        Some(port) if port != default_port => Ok(format!("{scheme}://{host}:{port}")),
        _ => Ok(format!("{scheme}://{host}")),
    }
}

/// The host and the port, if one is named. A bracketed IPv6 literal keeps its brackets.
fn split_port(authority: &str) -> Result<(&str, Option<u16>), &'static str> {
    let (host, port) = if authority.starts_with('[') {
        let Some(end) = authority.find(']') else {
            return Err("an IPv6 address must be closed with ]");
        };
        let (host, after) = authority.split_at(end + 1);
        match after.strip_prefix(':') {
            Some(port) => (host, Some(port)),
            None if after.is_empty() => (host, None),
            None => return Err("only a port may follow the host"),
        }
    } else {
        match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let port = match port {
        None => None,
        Some(digits) => {
            if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("the port must be a number");
            }
            match digits.parse::<u16>() {
                Ok(0) | Err(_) => return Err("the port must be 1 to 65535"),
                Ok(port) => Some(port),
            }
        }
    };
    Ok((host, port))
}

/// The host in lower case: a DNS name of letters, digits, hyphens and dots, or an IPv6 literal in
/// brackets. Anything else (spaces, quotes, semicolons, non-ASCII) is refused: it would either break the
/// header it is written into or never equal the origin a browser reports.
fn check_host(host: &str) -> Result<String, &'static str> {
    if host.is_empty() {
        return Err("it names no host");
    }
    if let Some(inner) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        if inner.is_empty()
            || !inner
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b':' || byte == b'.')
        {
            return Err("the IPv6 address holds characters an address cannot");
        }
        return Ok(host.to_ascii_lowercase());
    }
    if !host.is_ascii() {
        return Err("write an international domain name in its xn-- form");
    }
    if !host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
    {
        return Err("the host holds characters a host name cannot");
    }
    if host.split('.').any(str::is_empty) {
        return Err("the host has an empty label");
    }
    Ok(host.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_origin_is_kept_in_the_form_a_browser_reports_it() {
        for (given, expected) in [
            ("https://console.example.com", "https://console.example.com"),
            (
                " HTTPS://Console.Example.COM/ ",
                "https://console.example.com",
            ),
            (
                "https://console.example.com:443",
                "https://console.example.com",
            ),
            (
                "http://console.example.com:80",
                "http://console.example.com",
            ),
            (
                "https://console.example.com:8443",
                "https://console.example.com:8443",
            ),
            ("http://192.0.2.10:8080", "http://192.0.2.10:8080"),
            ("https://[2001:DB8::1]:8443", "https://[2001:db8::1]:8443"),
            ("https://[2001:db8::1]", "https://[2001:db8::1]"),
            (
                "https://xn--bcher-kva.example",
                "https://xn--bcher-kva.example",
            ),
        ] {
            assert_eq!(parse_origin(given).as_deref(), Ok(expected), "{given}");
        }
    }

    #[test]
    fn what_is_not_one_exact_origin_is_refused() {
        for refused in [
            "",
            "*",
            "'self'",
            "'none'",
            "console.example.com",
            "ftp://console.example.com",
            "https://*.example.com",
            "https://console.example.com/embed",
            "https://console.example.com/?a=b",
            "https://console.example.com#top",
            "https://user@console.example.com",
            "https://console.example.com:0",
            "https://console.example.com:65536",
            "https://console.example.com:",
            "https://console.example.com:+443",
            "https://",
            "https://console..example.com",
            "https://console example.com",
            "https://console.example.com;script-src",
            "https://console.example.com'",
            "https://b\u{fc}cher.example",
            "https://[2001:db8::1",
            "https://[2001:db8::1]x",
            "https://[not-an-address]",
        ] {
            let message = parse_origin(refused).expect_err(refused);
            assert!(message.contains("is not an origin"), "{refused}: {message}");
        }
    }

    #[test]
    fn a_list_is_normalised_and_its_duplicates_kept_once_in_order() {
        let listed = [
            "https://b.example.com".to_owned(),
            "https://A.example.com:443".to_owned(),
            "https://b.example.com/".to_owned(),
        ];
        assert_eq!(
            parse(&listed),
            Ok(vec![
                "https://b.example.com".to_owned(),
                "https://a.example.com".to_owned(),
            ])
        );
    }

    #[test]
    fn a_list_with_one_bad_entry_is_refused_naming_it() {
        let listed = [
            "https://a.example.com".to_owned(),
            "https://*.example.com".to_owned(),
        ];
        let message = parse(&listed).expect_err("refused");
        assert!(message.contains("https://*.example.com"), "{message}");
    }

    #[test]
    fn the_self_keyword_passes_as_a_keyword_next_to_origins() {
        let listed = [
            " 'SELF' ".to_owned(),
            "https://a.example.com".to_owned(),
            "'self'".to_owned(),
        ];
        assert_eq!(
            parse(&listed),
            Ok(vec![
                "'self'".to_owned(),
                "https://a.example.com".to_owned()
            ])
        );
        // Only that keyword: the others, and the bare word, are not origins.
        for refused in ["self", "'none'", "'unsafe-inline'", "'self' 'none'", "*"] {
            let listed = [refused.to_owned()];
            assert!(parse(&listed).is_err(), "{refused}");
        }
    }
}
