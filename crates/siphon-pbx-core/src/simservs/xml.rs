//! A small owned XML element tree with namespaces already resolved, read through quick-xml.
//!
//! This is the only XML reader the PBX has, and what it reads is attacker-shaped: the body of a write
//! that arrives over the network. So it is deliberately narrow.
//!
//! - **No DOCTYPE, ever.** Any `<!DOCTYPE ...>` is refused, which removes external entities, parameter
//!   entities and every entity-expansion attack (a billion-laughs document cannot be written without
//!   one). Only the five predefined entities and character references are understood; any other
//!   `&name;` is an error rather than text.
//! - **UTF-8 only.** The bytes must be valid UTF-8 and a declaration may only name UTF-8.
//! - **Bounded.** At most [`MAXIMUM_BYTES`] bytes and [`MAXIMUM_DEPTH`] levels of nesting, checked before
//!   the tree grows, so a hostile document costs a bounded amount of memory.
//!
//! Comments and processing instructions are dropped. Text is flattened per element (the text nodes
//! of an element joined, in order), which is all any document this module reads uses it for, and the
//! whitespace between the children of an element is dropped.

use std::fmt::Write as _;

use quick_xml::XmlVersion;
use quick_xml::events::Event;
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;

/// The largest document read, in bytes.
pub const MAXIMUM_BYTES: usize = 64 * 1024;

/// The deepest nesting read: the root element is depth 1.
pub const MAXIMUM_DEPTH: usize = 32;

/// Why a document was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// The input is bigger than [`MAXIMUM_BYTES`].
    #[error("the document is {bytes} bytes, over the {MAXIMUM_BYTES} byte limit")]
    TooLarge {
        /// How many bytes were offered.
        bytes: usize,
    },
    /// The input is not UTF-8, or a declaration names another encoding.
    #[error("the document is not UTF-8")]
    NotUtf8,
    /// The document has a DOCTYPE, which is never accepted.
    #[error("a DOCTYPE is not accepted")]
    DocumentType,
    /// Elements are nested deeper than [`MAXIMUM_DEPTH`].
    #[error("elements are nested deeper than {MAXIMUM_DEPTH} levels")]
    TooDeep,
    /// The document is not well-formed XML (or uses a prefix that is not declared, an entity that is
    /// not predefined, a character XML forbids, or has no single root element).
    #[error("the document is not well-formed: {0}")]
    NotWellFormed(String),
}

/// An expanded name: a namespace (or none) and a local name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct QualifiedName {
    /// The namespace URI, or `None` for a name in no namespace.
    pub namespace: Option<String>,
    /// The local part, without a prefix.
    pub local: String,
}

impl QualifiedName {
    /// A name in `namespace`.
    pub fn new(namespace: &str, local: &str) -> Self {
        Self {
            namespace: Some(namespace.to_owned()),
            local: local.to_owned(),
        }
    }

    /// A name in no namespace, which is what an unprefixed attribute has.
    pub fn unqualified(local: &str) -> Self {
        Self {
            namespace: None,
            local: local.to_owned(),
        }
    }

    /// Whether this is `local` in `namespace`.
    pub fn is(&self, namespace: &str, local: &str) -> bool {
        self.local == local && self.namespace.as_deref() == Some(namespace)
    }
}

/// An attribute of an [`Element`]. Namespace declarations are not attributes here: they are resolved
/// into the names and then gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    /// The expanded name.
    pub name: QualifiedName,
    /// The value, with references resolved.
    pub value: String,
}

/// An element: its name, attributes, child elements and text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// The expanded name.
    pub name: QualifiedName,
    /// The attributes, in document order.
    pub attributes: Vec<Attribute>,
    /// The child elements, in document order.
    pub children: Vec<Element>,
    /// The element's own text nodes joined; references resolved, CDATA included.
    pub text: String,
}

impl Element {
    /// An element with no attributes, children or text.
    pub fn new(namespace: &str, local: &str) -> Self {
        Self {
            name: QualifiedName::new(namespace, local),
            attributes: Vec::new(),
            children: Vec::new(),
            text: String::new(),
        }
    }

    /// This element with an unqualified attribute added.
    #[must_use]
    pub fn with_attribute(mut self, local: &str, value: &str) -> Self {
        self.attributes.push(Attribute {
            name: QualifiedName::unqualified(local),
            value: value.to_owned(),
        });
        self
    }

    /// This element with a child appended.
    #[must_use]
    pub fn with_child(mut self, child: Element) -> Self {
        self.children.push(child);
        self
    }

    /// This element with its text set.
    #[must_use]
    pub fn with_text(mut self, text: &str) -> Self {
        self.text = text.to_owned();
        self
    }

    /// The value of the attribute `name`, if present.
    pub fn attribute(&self, name: &QualifiedName) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attribute| &attribute.name == name)
            .map(|attribute| attribute.value.as_str())
    }

    /// The value of the unqualified attribute `local`, if present.
    pub fn plain_attribute(&self, local: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|attribute| attribute.name.namespace.is_none() && attribute.name.local == local)
            .map(|attribute| attribute.value.as_str())
    }

    /// Whether the text is nothing but whitespace.
    pub fn has_no_text(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// Read one document. See the module notes for what is refused and why.
    pub fn parse(input: &[u8]) -> Result<Element, ParseError> {
        if input.len() > MAXIMUM_BYTES {
            return Err(ParseError::TooLarge { bytes: input.len() });
        }
        let text = std::str::from_utf8(input).map_err(|_| ParseError::NotUtf8)?;
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        Builder::default().read(text)
    }

    /// Write this element as a document fragment, without an XML declaration.
    ///
    /// `prefixes` pairs a namespace URI with the prefix to use for it. Every hinted namespace that is
    /// used anywhere in the tree is declared once on this element; any other namespace becomes a
    /// default-namespace declaration where it first applies (elements) or a generated `ns<N>` prefix
    /// on the element that carries the attribute. Everything is escaped by hand.
    pub fn to_xml(&self, prefixes: &[(&str, &str)]) -> String {
        let mut used: Vec<&str> = Vec::new();
        self.collect_namespaces(&mut used);
        let declarations: Vec<(&str, &str)> = prefixes
            .iter()
            .filter(|(namespace, _)| used.contains(namespace))
            .copied()
            .collect();
        let mut out = String::new();
        self.write(&mut out, 0, None, prefixes, &declarations);
        out
    }

    /// Write this element as a standalone UTF-8 document, with an XML declaration.
    pub fn to_document(&self, prefixes: &[(&str, &str)]) -> String {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
        out.push_str(&self.to_xml(prefixes));
        out.push('\n');
        out
    }

    fn collect_namespaces<'a>(&'a self, used: &mut Vec<&'a str>) {
        let names = std::iter::once(&self.name).chain(self.attributes.iter().map(|a| &a.name));
        for name in names {
            if let Some(namespace) = name.namespace.as_deref()
                && !used.contains(&namespace)
            {
                used.push(namespace);
            }
        }
        for child in &self.children {
            child.collect_namespaces(used);
        }
    }

    fn write(
        &self,
        out: &mut String,
        depth: usize,
        default_namespace: Option<&str>,
        prefixes: &[(&str, &str)],
        declarations: &[(&str, &str)],
    ) {
        let prefix_of = |namespace: &str| {
            prefixes
                .iter()
                .find(|(candidate, _)| *candidate == namespace)
                .map(|(_, prefix)| *prefix)
        };
        let indent = "  ".repeat(depth);
        let mut extra = String::new();
        let mut child_default = default_namespace;
        let tag = match self.name.namespace.as_deref() {
            Some(namespace) => match prefix_of(namespace) {
                Some(prefix) => format!("{prefix}:{}", self.name.local),
                None => {
                    if default_namespace != Some(namespace) {
                        let _ = write!(extra, " xmlns=\"{}\"", escape_attribute(namespace));
                        child_default = Some(namespace);
                    }
                    self.name.local.clone()
                }
            },
            None => {
                if default_namespace.is_some() {
                    extra.push_str(" xmlns=\"\"");
                    child_default = None;
                }
                self.name.local.clone()
            }
        };
        for (namespace, prefix) in declarations {
            let _ = write!(extra, " xmlns:{prefix}=\"{}\"", escape_attribute(namespace));
        }
        let mut generated = 0usize;
        let mut rendered_attributes = String::new();
        for attribute in &self.attributes {
            let name = match attribute.name.namespace.as_deref() {
                None => attribute.name.local.clone(),
                Some(namespace) => {
                    let prefix = match prefix_of(namespace) {
                        Some(prefix) => prefix.to_owned(),
                        None => {
                            let prefix = format!("ns{generated}");
                            generated += 1;
                            let _ = write!(
                                extra,
                                " xmlns:{prefix}=\"{}\"",
                                escape_attribute(namespace)
                            );
                            prefix
                        }
                    };
                    format!("{prefix}:{}", attribute.name.local)
                }
            };
            let _ = write!(
                rendered_attributes,
                " {name}=\"{}\"",
                escape_attribute(&attribute.value)
            );
        }
        let _ = write!(out, "{indent}<{tag}{extra}{rendered_attributes}");
        if self.children.is_empty() {
            if self.text.is_empty() {
                out.push_str("/>");
            } else {
                let _ = write!(out, ">{}</{tag}>", escape_text(&self.text));
            }
            return;
        }
        out.push_str(">\n");
        if !self.has_no_text() {
            let _ = writeln!(out, "{indent}  {}", escape_text(self.text.trim()));
        }
        for child in &self.children {
            child.write(out, depth + 1, child_default, prefixes, &[]);
            out.push('\n');
        }
        let _ = write!(out, "{indent}</{tag}>");
    }
}

/// Escape character data: `&`, `<` and `>`.
pub(crate) fn escape_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\r' => out.push_str("&#13;"),
            other => out.push(other),
        }
    }
    out
}

/// Escape an attribute value for a double-quoted attribute, keeping tab, newline and carriage return
/// as character references so they survive attribute-value normalisation on the way back in.
pub(crate) fn escape_attribute(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            other => out.push(other),
        }
    }
    out
}

/// Whether XML 1.0 allows `character` in a document (the `Char` production).
pub(crate) fn is_xml_character(character: char) -> bool {
    matches!(character,
        '\t' | '\n' | '\r'
        | '\u{20}'..='\u{D7FF}'
        | '\u{E000}'..='\u{FFFD}'
        | '\u{10000}'..='\u{10FFFF}')
}

fn malformed(detail: impl std::fmt::Display) -> ParseError {
    ParseError::NotWellFormed(detail.to_string())
}

fn check_characters(text: &str) -> Result<(), ParseError> {
    match text.chars().find(|character| !is_xml_character(*character)) {
        Some(character) => Err(malformed(format!(
            "the character U+{:04X} is not allowed in XML",
            u32::from(character)
        ))),
        None => Ok(()),
    }
}

#[derive(Default)]
struct Builder {
    stack: Vec<Element>,
    root: Option<Element>,
}

impl Builder {
    fn read(mut self, text: &str) -> Result<Element, ParseError> {
        let mut reader = NsReader::from_str(text);
        reader.config_mut().expand_empty_elements = true;
        loop {
            let (resolved, event) = reader.read_resolved_event().map_err(malformed)?;
            let namespace = match resolved {
                ResolveResult::Unbound => None,
                ResolveResult::Bound(namespace) => Some(namespace.into_inner().to_owned()),
                ResolveResult::Unknown(prefix) => {
                    return Err(malformed(format!(
                        "the prefix `{prefix}` is not bound to a namespace"
                    )));
                }
            };
            match event {
                Event::Start(start) => {
                    if self.stack.len() + 1 > MAXIMUM_DEPTH {
                        return Err(ParseError::TooDeep);
                    }
                    if self.stack.is_empty() && self.root.is_some() {
                        return Err(malformed("more than one root element"));
                    }
                    let local = start.local_name().into_inner().to_owned();
                    let mut attributes: Vec<Attribute> = Vec::new();
                    for attribute in start.attributes() {
                        let attribute = attribute.map_err(malformed)?;
                        if attribute.key.as_namespace_binding().is_some() {
                            continue;
                        }
                        let (resolved, local) = reader.resolver().resolve_attribute(attribute.key);
                        let attribute_namespace = match resolved {
                            ResolveResult::Unbound => None,
                            ResolveResult::Bound(namespace) => {
                                Some(namespace.into_inner().to_owned())
                            }
                            ResolveResult::Unknown(prefix) => {
                                return Err(malformed(format!(
                                    "the prefix `{prefix}` is not bound to a namespace"
                                )));
                            }
                        };
                        let name = QualifiedName {
                            namespace: attribute_namespace,
                            local: local.into_inner().to_owned(),
                        };
                        if attributes.iter().any(|existing| existing.name == name) {
                            return Err(malformed(format!(
                                "the attribute `{}` appears twice",
                                name.local
                            )));
                        }
                        let value = attribute
                            .normalized_value(XmlVersion::Implicit1_0)
                            .map_err(malformed)?
                            .into_owned();
                        check_characters(&value)?;
                        attributes.push(Attribute { name, value });
                    }
                    self.stack.push(Element {
                        name: QualifiedName { namespace, local },
                        attributes,
                        children: Vec::new(),
                        text: String::new(),
                    });
                }
                Event::End(_) => {
                    let Some(mut element) = self.stack.pop() else {
                        return Err(malformed("an end tag with no start tag"));
                    };
                    // Indentation between child elements is layout, not content.
                    if !element.children.is_empty() && element.has_no_text() {
                        element.text.clear();
                    }
                    match self.stack.last_mut() {
                        Some(parent) => parent.children.push(element),
                        None => self.root = Some(element),
                    }
                }
                Event::Empty(_) => {
                    // `expand_empty_elements` turns every empty tag into Start and End.
                    return Err(malformed("an unexpected empty element event"));
                }
                Event::Text(content) => {
                    let content = content.xml10_content();
                    check_characters(&content)?;
                    self.add_text(&content)?;
                }
                Event::CData(content) => {
                    let content = content.xml10_content();
                    check_characters(&content)?;
                    self.add_text(&content)?;
                }
                Event::GeneralRef(reference) => {
                    let character = match reference.resolve_char_ref() {
                        Ok(Some(character)) => character,
                        Ok(None) => match &*reference {
                            "lt" => '<',
                            "gt" => '>',
                            "amp" => '&',
                            "quot" => '"',
                            "apos" => '\'',
                            other => {
                                return Err(malformed(format!(
                                    "the entity `&{other};` is not one of the five predefined ones"
                                )));
                            }
                        },
                        Err(error) => return Err(malformed(error)),
                    };
                    if !is_xml_character(character) {
                        return Err(malformed(format!(
                            "the character reference U+{:04X} is not allowed in XML",
                            u32::from(character)
                        )));
                    }
                    let mut buffer = [0u8; 4];
                    self.add_text(character.encode_utf8(&mut buffer))?;
                }
                Event::Decl(declaration) => {
                    if let Some(encoding) = declaration.encoding() {
                        let encoding = encoding.map_err(malformed)?;
                        if !encoding.eq_ignore_ascii_case("utf-8") {
                            return Err(ParseError::NotUtf8);
                        }
                    }
                }
                Event::DocType(_) => return Err(ParseError::DocumentType),
                Event::Comment(_) | Event::PI(_) => {}
                Event::Eof => break,
            }
        }
        if !self.stack.is_empty() {
            return Err(malformed("an element is not closed"));
        }
        self.root
            .ok_or_else(|| malformed("the document has no root element"))
    }

    fn add_text(&mut self, text: &str) -> Result<(), ParseError> {
        match self.stack.last_mut() {
            Some(element) => {
                element.text.push_str(text);
                Ok(())
            }
            None if text.trim().is_empty() => Ok(()),
            None => Err(malformed("text outside the root element")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = "urn:example:test";

    #[test]
    fn resolves_default_and_prefixed_namespaces_on_elements_and_attributes() {
        let element = Element::parse(
            br#"<a xmlns="urn:one" xmlns:p="urn:two" p:flag="x" plain="y"><p:b/><c xmlns="urn:three"/><d xmlns=""/></a>"#,
        )
        .unwrap();
        assert_eq!(element.name, QualifiedName::new("urn:one", "a"));
        assert_eq!(
            element.attribute(&QualifiedName::new("urn:two", "flag")),
            Some("x")
        );
        assert_eq!(element.plain_attribute("plain"), Some("y"));
        assert_eq!(element.children[0].name, QualifiedName::new("urn:two", "b"));
        assert_eq!(
            element.children[1].name,
            QualifiedName::new("urn:three", "c")
        );
        assert_eq!(element.children[2].name, QualifiedName::unqualified("d"));
        assert!(element.attributes.iter().all(|a| a.name.local != "xmlns"));
    }

    #[test]
    fn keeps_the_five_predefined_entities_and_character_references_as_text() {
        let element =
            Element::parse(b"<a>&lt;&gt;&amp;&quot;&apos;&#65;&#x42;<![CDATA[<c>]]></a>").unwrap();
        assert_eq!(element.text, "<>&\"'AB<c>");
        let element = Element::parse(br#"<a v="&lt;&#x41;&quot;"/>"#).unwrap();
        assert_eq!(element.plain_attribute("v"), Some("<A\""));
    }

    #[test]
    fn refuses_an_entity_that_is_not_predefined_in_text_and_in_attributes() {
        let in_text = Element::parse(b"<a>&nbsp;</a>").unwrap_err();
        assert!(matches!(in_text, ParseError::NotWellFormed(_)), "{in_text}");
        let in_attribute = Element::parse(br#"<a v="&nbsp;"/>"#).unwrap_err();
        assert!(
            matches!(in_attribute, ParseError::NotWellFormed(_)),
            "{in_attribute}"
        );
    }

    #[test]
    fn refuses_any_doctype_including_an_internal_subset() {
        for document in [
            &b"<!DOCTYPE a><a/>"[..],
            b"<?xml version=\"1.0\"?>\n<!DOCTYPE a SYSTEM \"file:///etc/passwd\"><a/>",
            b"<!DOCTYPE a [<!ENTITY x SYSTEM \"file:///etc/passwd\">]><a>&x;</a>",
        ] {
            assert_eq!(
                Element::parse(document),
                Err(ParseError::DocumentType),
                "{}",
                String::from_utf8_lossy(document)
            );
        }
    }

    #[test]
    fn a_billion_laughs_document_is_refused_before_anything_expands() {
        let mut document = String::from("<?xml version=\"1.0\"?>\n<!DOCTYPE lolz [\n");
        document.push_str("<!ENTITY lol \"lol\">\n");
        for level in 1..=9 {
            let previous = if level == 1 {
                "lol".to_owned()
            } else {
                format!("lol{}", level - 1)
            };
            document.push_str(&format!(
                "<!ENTITY lol{level} \"{}\">\n",
                format!("&{previous};").repeat(10)
            ));
        }
        document.push_str("]>\n<lolz>&lol9;</lolz>");
        assert_eq!(
            Element::parse(document.as_bytes()),
            Err(ParseError::DocumentType)
        );
        // The same body without the DOCTYPE is refused too: the entity is not one of the five.
        let bare = Element::parse(b"<lolz>&lol9;</lolz>").unwrap_err();
        assert!(matches!(bare, ParseError::NotWellFormed(_)));
    }

    #[test]
    fn refuses_bytes_that_are_not_utf8_and_a_declaration_naming_another_encoding() {
        assert_eq!(Element::parse(b"<a>\xff\xfe</a>"), Err(ParseError::NotUtf8));
        // A UTF-16 document starts with a byte order mark and has NULs between the ASCII.
        assert_eq!(
            Element::parse(b"\xff\xfe<\0a\0/\0>\0"),
            Err(ParseError::NotUtf8)
        );
        assert_eq!(
            Element::parse(b"<?xml version=\"1.0\" encoding=\"ISO-8859-1\"?><a/>"),
            Err(ParseError::NotUtf8)
        );
        // Positive controls: the same document in UTF-8, declared and not, with a byte order mark.
        assert!(Element::parse(b"<?xml version=\"1.0\" encoding=\"UTF-8\"?><a/>").is_ok());
        assert!(Element::parse(b"<?xml version=\"1.0\" encoding=\"utf-8\"?><a/>").is_ok());
        assert!(Element::parse(b"\xef\xbb\xbf<a/>").is_ok());
        assert_eq!(
            Element::parse("<a>caf\u{e9}</a>".as_bytes()).unwrap().text,
            "caf\u{e9}"
        );
    }

    #[test]
    fn the_size_limit_is_exact() {
        let body = |length: usize| {
            let mut document = String::from("<a>");
            document.push_str(&"x".repeat(length - "<a></a>".len()));
            document.push_str("</a>");
            document
        };
        assert!(Element::parse(body(MAXIMUM_BYTES).as_bytes()).is_ok());
        assert_eq!(
            Element::parse(body(MAXIMUM_BYTES + 1).as_bytes()),
            Err(ParseError::TooLarge {
                bytes: MAXIMUM_BYTES + 1
            })
        );
    }

    #[test]
    fn the_depth_limit_is_exact() {
        let nested = |depth: usize| format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth));
        assert!(Element::parse(nested(MAXIMUM_DEPTH).as_bytes()).is_ok());
        assert_eq!(
            Element::parse(nested(MAXIMUM_DEPTH + 1).as_bytes()),
            Err(ParseError::TooDeep)
        );
    }

    #[test]
    fn refuses_what_is_not_well_formed() {
        for (document, why) in [
            (&b"<a><b></a>"[..], "mismatched end tag"),
            (b"<a>", "unclosed element"),
            (b"<a/><b/>", "two roots"),
            (b"", "no root"),
            (b"text", "text only"),
            (b"<a/>trailing", "text after the root"),
            (b"<p:a/>", "undeclared element prefix"),
            (br#"<a p:x="1"/>"#, "undeclared attribute prefix"),
            (br#"<a x="1" x="2"/>"#, "duplicate attribute"),
            (b"<a>\x01</a>", "a control character"),
            (b"<a>&#1;</a>", "a control character reference"),
            (b"<a>&#0;</a>", "a NUL reference"),
            (b"<a", "a truncated start tag"),
        ] {
            let result = Element::parse(document);
            assert!(
                matches!(result, Err(ParseError::NotWellFormed(_))),
                "{why}: {result:?}"
            );
        }
    }

    #[test]
    fn comments_and_processing_instructions_are_dropped_and_text_nodes_join() {
        let element =
            Element::parse(b"<?pi x?><!-- c --><a>one<!-- c -->two<b/>three<?pi?></a><!-- end -->")
                .unwrap();
        assert_eq!(element.text, "onetwothree");
        assert_eq!(element.children.len(), 1);
    }

    #[test]
    fn writes_namespaces_with_hinted_prefixes_and_escapes_by_hand() {
        let tree = Element::new(NS, "root")
            .with_attribute("note", "a<b>&\"c\"\n")
            .with_child(Element::new("urn:hinted", "item").with_text("1 < 2 & 3 > 2"))
            .with_child(Element::new("urn:other", "more"))
            .with_child(Element::new(NS, "same"));
        let xml = tree.to_xml(&[("urn:hinted", "h")]);
        assert_eq!(
            xml,
            "<root xmlns=\"urn:example:test\" xmlns:h=\"urn:hinted\" note=\"a&lt;b&gt;&amp;&quot;c&quot;&#10;\">\n  \
             <h:item>1 &lt; 2 &amp; 3 &gt; 2</h:item>\n  \
             <more xmlns=\"urn:other\"/>\n  \
             <same/>\n</root>"
        );
        // And an independent reader (ours is the only one in the unit tests) agrees on the content.
        let back = Element::parse(xml.as_bytes()).unwrap();
        assert_eq!(back, tree);
    }

    #[test]
    fn a_namespaced_attribute_gets_a_generated_prefix_and_an_unqualified_child_resets_the_default()
    {
        let mut tree = Element::new(NS, "root").with_child(Element {
            name: QualifiedName::unqualified("plain"),
            attributes: vec![Attribute {
                name: QualifiedName::new("urn:attr", "flag"),
                value: "1".to_owned(),
            }],
            children: Vec::new(),
            text: String::new(),
        });
        let xml = tree.to_xml(&[]);
        assert_eq!(
            xml,
            "<root xmlns=\"urn:example:test\">\n  \
             <plain xmlns=\"\" xmlns:ns0=\"urn:attr\" ns0:flag=\"1\"/>\n</root>"
        );
        assert_eq!(Element::parse(xml.as_bytes()).unwrap(), tree);
        tree.children.clear();
        assert_eq!(tree.to_xml(&[]), "<root xmlns=\"urn:example:test\"/>");
    }

    #[test]
    fn to_document_has_a_declaration_the_parser_accepts() {
        let tree = Element::new(NS, "root");
        let document = tree.to_document(&[]);
        assert!(document.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        assert_eq!(Element::parse(document.as_bytes()).unwrap(), tree);
    }
}
