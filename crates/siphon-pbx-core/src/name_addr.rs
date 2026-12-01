//! A SIP address as a header or a peer writes it: a name-addr (`"Alice" <sip:alice@example.com>`) or a bare
//! addr-spec (RFC 3261 section 20.10 and 25.1).
//!
//! One reading for every place siphon-pbx meets one: the From of an incoming call, and the participants a
//! recording client names in its SIPREC metadata. RFC 7865 asks for a bare URI in `nameID aor`, but a client
//! that writes a name-addr there still names a party, so it is read the same way a From is.

/// Split `value` into its display name and its URI. The name is empty when there is none; the URI runs to
/// the closing `>` of a name-addr, or to the first header parameter of an addr-spec.
pub fn split(value: &str) -> (String, &str) {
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

/// A quoted string's content up to its closing quote, with backslash escapes undone, and what follows it.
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

#[cfg(test)]
mod tests {
    use super::split;

    #[test]
    fn a_bare_uri_has_no_name_and_stops_at_a_header_parameter() {
        assert_eq!(
            split("sip:610@192.0.2.1;tag=1"),
            (String::new(), "sip:610@192.0.2.1")
        );
    }

    #[test]
    fn a_name_addr_without_a_name_yields_the_uri_inside_the_brackets() {
        assert_eq!(
            split("  <sip:610@192.0.2.1> "),
            (String::new(), "sip:610@192.0.2.1")
        );
    }

    #[test]
    fn a_quoted_name_is_unescaped_and_kept() {
        assert_eq!(
            split(r#""Alice \"A\" Smith" <sip:+15550100001@example.test>;tag=x"#),
            (
                r#"Alice "A" Smith"#.to_owned(),
                "sip:+15550100001@example.test"
            )
        );
    }

    #[test]
    fn an_unquoted_name_is_trimmed() {
        assert_eq!(
            split("Reception <sip:200@example.test>"),
            ("Reception".to_owned(), "sip:200@example.test")
        );
    }

    #[test]
    fn nothing_at_all_is_an_empty_name_and_an_empty_uri() {
        assert_eq!(split("   "), (String::new(), ""));
    }
}
