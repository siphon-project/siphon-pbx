//! The RFC 4825 section 6.3 node selector, the subset siphon-pbx serves, evaluated over an
//! [`Element`] tree with the PUT and DELETE rules of sections 8.2 and 8.4.
//!
//! **Supported:** steps that are a QName (`communication-diversion`, `cp:rule`), with a position
//! `[2]`, an attribute test `[@id="rule1"]`, or both in that order (`[2][@id="x"]`), and a final
//! `@attribute`. Prefixes are bound by the request's query component, `?xmlns(p=urn:ns)`, and the
//! unprefixed names of the simservs usage are in its default namespace. `cp` and `ss` are taken as
//! the common-policy and simservs namespaces when the query does not bind them, because the clients
//! this serves write `cp:rule` without ever declaring it in the URI.
//!
//! **Refused, as an error rather than a guess:** the wildcard step `*`, the `namespace::*` terminal and
//! RFC 4825's extension selectors, and any other unbound prefix.
//!
//! The input is the selector after percent-decoding: the HTTP layer decodes, this parses.

use super::xml::{Element, QualifiedName};

/// The default namespace of the simservs XCAP application usage (TS 24.623).
pub const DEFAULT_NAMESPACE: &str = "http://uri.etsi.org/ngn/params/xml/simservs/xcap";

/// The common-policy namespace (RFC 4745), `cp` in every simservs document.
pub const COMMON_POLICY_NAMESPACE: &str = "urn:ietf:params:xml:ns:common-policy";

/// A selector that does not parse, or uses something this server does not serve.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SelectorError {
    /// There is nothing to select.
    #[error("the node selector is empty")]
    Empty,
    /// The text does not follow the RFC 4825 grammar.
    #[error("the node selector is not valid: {0}")]
    Syntax(String),
    /// A prefix is used that neither the query nor the usage binds.
    #[error("the prefix `{0}` is not bound by the query and is not a well-known one")]
    UnboundPrefix(String),
    /// A valid RFC 4825 selector this server does not serve.
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    /// A `xmlns(...)` binding in the query is malformed.
    #[error("the namespace binding `{0}` is not valid")]
    Binding(String),
}

/// Why a selector chose no single node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SelectError {
    /// Nothing matched.
    #[error("the selector matches nothing")]
    NoMatch,
    /// A step matched more than one element, which RFC 4825 makes invalid.
    #[error("the selector matches more than one element")]
    Ambiguous,
}

/// Why a PUT could not be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PutError {
    /// The parent the node would go in is not there (RFC 4825 `no-parent`).
    #[error("the parent of the selected node does not exist")]
    NoParent,
    /// The node cannot be put there so that the selector would then find it (`cannot-insert`).
    #[error("{0}")]
    CannotInsert(String),
}

/// Why a DELETE could not be applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeleteError {
    /// There is no such node.
    #[error("the selector matches nothing")]
    NotFound,
    /// The delete would not be idempotent (RFC 4825 `cannot-delete`).
    #[error("{0}")]
    CannotDelete(String),
}

/// Whether a PUT made a node or replaced one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    /// The node was not there and now is.
    Created,
    /// The node was there and now has the new content.
    Replaced,
}

/// What a selector chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Selected<'a> {
    /// An element.
    Element(&'a Element),
    /// The value of an attribute.
    Attribute(&'a str),
}

/// One step of an element selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// The element name, with the namespace already resolved.
    pub name: QualifiedName,
    /// `[n]`, counted from 1 among the children with this name.
    pub position: Option<usize>,
    /// `[@name="value"]`.
    pub attribute: Option<(QualifiedName, String)>,
}

/// A parsed node selector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    steps: Vec<Step>,
    attribute: Option<QualifiedName>,
}

/// The `prefix = namespace` bindings of a query component.
fn parse_bindings(query: &str) -> Result<Vec<(String, String)>, SelectorError> {
    let mut bindings = Vec::new();
    let mut rest = query.trim();
    while !rest.is_empty() {
        let end = rest
            .find(')')
            .ok_or_else(|| SelectorError::Binding(rest.to_owned()))?;
        let part = &rest[..=end];
        rest = rest[end + 1..].trim_start();
        // RFC 4825 6.4: anything that is not the xmlns() scheme is ignored.
        let Some(inner) = part
            .strip_prefix("xmlns(")
            .and_then(|inner| inner.strip_suffix(')'))
        else {
            continue;
        };
        let (prefix, namespace) = inner
            .split_once('=')
            .ok_or_else(|| SelectorError::Binding(part.to_owned()))?;
        let prefix = prefix.trim();
        let namespace = namespace.trim();
        if !is_ncname(prefix) || namespace.is_empty() {
            return Err(SelectorError::Binding(part.to_owned()));
        }
        bindings.push((prefix.to_owned(), namespace.to_owned()));
    }
    Ok(bindings)
}

fn is_name_start(character: char) -> bool {
    character.is_alphabetic() || character == '_'
}

fn is_name_character(character: char) -> bool {
    character.is_alphanumeric() || matches!(character, '_' | '-' | '.')
}

fn is_ncname(text: &str) -> bool {
    let mut characters = text.chars();
    characters.next().is_some_and(is_name_start) && characters.all(is_name_character)
}

/// The XML AttValue references the selector grammar allows inside a quoted value.
fn unescape_attribute_value(raw: &str) -> Result<String, SelectorError> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(index) = rest.find('&') {
        out.push_str(&rest[..index]);
        let after = &rest[index + 1..];
        let end = after.find(';').ok_or_else(|| {
            SelectorError::Syntax("an unterminated `&` in an attribute value".into())
        })?;
        let reference = &after[..end];
        let character = match reference {
            "lt" => '<',
            "gt" => '>',
            "amp" => '&',
            "quot" => '"',
            "apos" => '\'',
            number => {
                let code = if let Some(hexadecimal) = number.strip_prefix("#x") {
                    u32::from_str_radix(hexadecimal, 16).ok()
                } else if let Some(decimal) = number.strip_prefix('#') {
                    decimal.parse::<u32>().ok()
                } else {
                    None
                };
                code.and_then(char::from_u32).ok_or_else(|| {
                    SelectorError::Syntax(format!("the reference `&{number};` is not valid"))
                })?
            }
        };
        out.push(character);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

struct Parser<'a> {
    text: &'a str,
    position: usize,
    bindings: Vec<(String, String)>,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.text[self.position..].chars().next()
    }

    fn bump(&mut self) {
        if let Some(character) = self.peek() {
            self.position += character.len_utf8();
        }
    }

    fn expect(&mut self, wanted: char) -> Result<(), SelectorError> {
        if self.peek() == Some(wanted) {
            self.bump();
            Ok(())
        } else {
            Err(SelectorError::Syntax(format!(
                "expected `{wanted}` at offset {}",
                self.position
            )))
        }
    }

    fn ncname(&mut self) -> Result<&'a str, SelectorError> {
        let start = self.position;
        if !self.peek().is_some_and(is_name_start) {
            return Err(SelectorError::Syntax(format!(
                "expected a name at offset {start}"
            )));
        }
        while self.peek().is_some_and(is_name_character) {
            self.bump();
        }
        Ok(&self.text[start..self.position])
    }

    /// A QName as `(prefix, local)`.
    fn qname(&mut self) -> Result<(Option<&'a str>, &'a str), SelectorError> {
        let first = self.ncname()?;
        if self.peek() == Some(':') {
            self.bump();
            let local = self.ncname()?;
            Ok((Some(first), local))
        } else {
            Ok((None, first))
        }
    }

    fn namespace_for(&self, prefix: &str) -> Result<String, SelectorError> {
        if let Some((_, namespace)) = self.bindings.iter().find(|(bound, _)| bound == prefix) {
            return Ok(namespace.clone());
        }
        match prefix {
            "cp" => Ok(COMMON_POLICY_NAMESPACE.to_owned()),
            "ss" => Ok(DEFAULT_NAMESPACE.to_owned()),
            other => Err(SelectorError::UnboundPrefix(other.to_owned())),
        }
    }

    fn element_name(&mut self) -> Result<QualifiedName, SelectorError> {
        if self.peek() == Some('*') {
            return Err(SelectorError::Unsupported("a wildcard step"));
        }
        let (prefix, local) = self.qname()?;
        let namespace = match prefix {
            Some(prefix) => self.namespace_for(prefix)?,
            None => DEFAULT_NAMESPACE.to_owned(),
        };
        Ok(QualifiedName {
            namespace: Some(namespace),
            local: local.to_owned(),
        })
    }

    /// An attribute name: an unprefixed one is in no namespace (RFC 4825 6.3).
    fn attribute_name(&mut self) -> Result<QualifiedName, SelectorError> {
        let (prefix, local) = self.qname()?;
        let namespace = match prefix {
            Some(prefix) => Some(self.namespace_for(prefix)?),
            None => None,
        };
        Ok(QualifiedName {
            namespace,
            local: local.to_owned(),
        })
    }

    fn step(&mut self) -> Result<Step, SelectorError> {
        let name = self.element_name()?;
        let mut position = None;
        let mut attribute = None;
        while self.peek() == Some('[') {
            self.bump();
            match self.peek() {
                Some(digit) if digit.is_ascii_digit() => {
                    if position.is_some() || attribute.is_some() {
                        return Err(SelectorError::Syntax(
                            "a position must come once, before the attribute test".into(),
                        ));
                    }
                    let start = self.position;
                    while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                        self.bump();
                    }
                    let number: usize = self.text[start..self.position].parse().map_err(|_| {
                        SelectorError::Syntax("the position is out of range".into())
                    })?;
                    if number == 0 {
                        return Err(SelectorError::Syntax("positions count from 1".into()));
                    }
                    position = Some(number);
                }
                Some('@') => {
                    if attribute.is_some() {
                        return Err(SelectorError::Syntax(
                            "only one attribute test is allowed in a step".into(),
                        ));
                    }
                    self.bump();
                    let name = self.attribute_name()?;
                    self.expect('=')?;
                    let quote = match self.peek() {
                        Some(quote @ ('"' | '\'')) => quote,
                        _ => {
                            return Err(SelectorError::Syntax(
                                "an attribute value must be quoted".into(),
                            ));
                        }
                    };
                    self.bump();
                    let start = self.position;
                    while self.peek().is_some_and(|c| c != quote) {
                        self.bump();
                    }
                    let raw = &self.text[start..self.position];
                    self.expect(quote)?;
                    attribute = Some((name, unescape_attribute_value(raw)?));
                }
                _ => {
                    return Err(SelectorError::Syntax(
                        "a predicate is a position or `@name=\"value\"`".into(),
                    ));
                }
            }
            self.expect(']')?;
        }
        Ok(Step {
            name,
            position,
            attribute,
        })
    }
}

/// The children of `siblings` a step matches, as indices.
fn apply_step(step: &Step, siblings: &[Element]) -> Vec<usize> {
    let mut matches: Vec<usize> = siblings
        .iter()
        .enumerate()
        .filter(|(_, element)| element.name == step.name)
        .map(|(index, _)| index)
        .collect();
    if let Some(position) = step.position {
        matches = matches.get(position - 1).copied().into_iter().collect();
    }
    if let Some((name, value)) = &step.attribute {
        matches.retain(|index| siblings[*index].attribute(name) == Some(value.as_str()));
    }
    matches
}

fn element_at<'a>(root: &'a Element, path: &[usize]) -> &'a Element {
    path.iter()
        .fold(root, |element, index| &element.children[*index])
}

fn element_at_mut<'a>(root: &'a mut Element, path: &[usize]) -> &'a mut Element {
    path.iter()
        .fold(root, |element, index| &mut element.children[*index])
}

impl Selector {
    /// Parse `expression` (percent-decoded) with the namespace bindings in `query`, the part of the
    /// URI after `?`, also percent-decoded.
    pub fn parse(expression: &str, query: Option<&str>) -> Result<Self, SelectorError> {
        if expression.is_empty() {
            return Err(SelectorError::Empty);
        }
        let bindings = match query {
            Some(query) => parse_bindings(query)?,
            None => Vec::new(),
        };
        let mut parser = Parser {
            text: expression,
            position: 0,
            bindings,
        };
        let mut steps = Vec::new();
        let mut attribute = None;
        loop {
            if parser.text[parser.position..].starts_with("namespace::") {
                return Err(SelectorError::Unsupported("the namespace::* selector"));
            }
            if parser.peek() == Some('@') {
                if steps.is_empty() {
                    return Err(SelectorError::Syntax(
                        "an attribute selector must follow an element".into(),
                    ));
                }
                parser.bump();
                attribute = Some(parser.attribute_name()?);
                if parser.peek().is_some() {
                    return Err(SelectorError::Syntax(
                        "nothing may follow an attribute selector".into(),
                    ));
                }
                break;
            }
            steps.push(parser.step()?);
            match parser.peek() {
                None => break,
                Some('/') => parser.bump(),
                Some(_) => {
                    return Err(SelectorError::Syntax(format!(
                        "unexpected character at offset {}",
                        parser.position
                    )));
                }
            }
        }
        Ok(Self { steps, attribute })
    }

    /// The element steps.
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    /// The final `@attribute`, if the selector names one.
    pub fn attribute(&self) -> Option<&QualifiedName> {
        self.attribute.as_ref()
    }

    /// The child-index path to the element the steps choose; empty is the root itself.
    fn locate_steps(&self, root: &Element, count: usize) -> Result<Vec<usize>, SelectError> {
        let mut path: Vec<usize> = Vec::new();
        for (index, step) in self.steps[..count].iter().enumerate() {
            let matches = if index == 0 {
                apply_step(step, std::slice::from_ref(root))
            } else {
                apply_step(step, &element_at(root, &path).children)
            };
            match matches.as_slice() {
                [] => return Err(SelectError::NoMatch),
                [only] => {
                    if index > 0 {
                        path.push(*only);
                    }
                }
                _ => return Err(SelectError::Ambiguous),
            }
        }
        Ok(path)
    }

    fn locate(&self, root: &Element) -> Result<Vec<usize>, SelectError> {
        self.locate_steps(root, self.steps.len())
    }

    /// What the selector chooses in `root`.
    pub fn select<'a>(&self, root: &'a Element) -> Result<Selected<'a>, SelectError> {
        let element = element_at(root, &self.locate(root)?);
        match &self.attribute {
            None => Ok(Selected::Element(element)),
            Some(name) => element
                .attribute(name)
                .map(Selected::Attribute)
                .ok_or(SelectError::NoMatch),
        }
    }

    /// PUT an element (RFC 4825 8.2.3 and 8.2.4): replace the chosen element, or insert one where the
    /// selector would find it. `root` is left untouched on an error.
    pub fn put_element(
        &self,
        root: &mut Element,
        element: Element,
    ) -> Result<PutOutcome, PutError> {
        if self.attribute.is_some() {
            return Err(PutError::CannotInsert(
                "the selector names an attribute, not an element".to_owned(),
            ));
        }
        let mut candidate = root.clone();
        let (path, outcome) = if self.steps.len() == 1 {
            let step = &self.steps[0];
            if apply_step(step, std::slice::from_ref(&candidate)).len() != 1 {
                return Err(PutError::CannotInsert(
                    "a document has one root element and the selector does not choose it"
                        .to_owned(),
                ));
            }
            candidate = element;
            (Vec::new(), PutOutcome::Replaced)
        } else {
            let parent_path = self
                .locate_steps(&candidate, self.steps.len() - 1)
                .map_err(|_| PutError::NoParent)?;
            let step = &self.steps[self.steps.len() - 1];
            let parent = element_at_mut(&mut candidate, &parent_path);
            let matches = apply_step(step, &parent.children);
            let (index, outcome) = match matches.as_slice() {
                [existing] => {
                    parent.children[*existing] = element;
                    (*existing, PutOutcome::Replaced)
                }
                [] => {
                    let same: Vec<usize> = parent
                        .children
                        .iter()
                        .enumerate()
                        .filter(|(_, child)| child.name == step.name)
                        .map(|(index, _)| index)
                        .collect();
                    let index = match step.position {
                        None => same.last().map_or(parent.children.len(), |last| last + 1),
                        Some(1) => same.first().copied().unwrap_or(parent.children.len()),
                        Some(position) => match same.get(position - 2) {
                            Some(before) => before + 1,
                            None => {
                                return Err(PutError::CannotInsert(format!(
                                    "position {position} is beyond the existing elements"
                                )));
                            }
                        },
                    };
                    parent.children.insert(index, element);
                    (index, PutOutcome::Created)
                }
                _ => {
                    return Err(PutError::CannotInsert(
                        "the selector matches more than one element".to_owned(),
                    ));
                }
            };
            let mut path = parent_path;
            path.push(index);
            (path, outcome)
        };
        // RFC 4825 8.2.3: a GET of the selector afterwards has to return what was put.
        match self.locate(&candidate) {
            Ok(found) if found == path => {
                *root = candidate;
                Ok(outcome)
            }
            _ => Err(PutError::CannotInsert(
                "the element would not be found at the selector it was put at".to_owned(),
            )),
        }
    }

    /// PUT an attribute value (RFC 4825 8.2.3 and 8.2.4). `root` is left untouched on an error.
    pub fn put_attribute(&self, root: &mut Element, value: &str) -> Result<PutOutcome, PutError> {
        let Some(name) = &self.attribute else {
            return Err(PutError::CannotInsert(
                "the selector names an element, not an attribute".to_owned(),
            ));
        };
        let path = self.locate(root).map_err(|_| PutError::NoParent)?;
        let mut candidate = root.clone();
        let element = element_at_mut(&mut candidate, &path);
        let outcome = match element.attributes.iter_mut().find(|a| &a.name == name) {
            Some(existing) => {
                existing.value = value.to_owned();
                PutOutcome::Replaced
            }
            None => {
                element.attributes.push(super::xml::Attribute {
                    name: name.clone(),
                    value: value.to_owned(),
                });
                PutOutcome::Created
            }
        };
        // RFC 4825 7.7: the new value must not take the element out of the selector's own predicates.
        match self.locate(&candidate) {
            Ok(found) if found == path => {
                *root = candidate;
                Ok(outcome)
            }
            _ => Err(PutError::CannotInsert(
                "the new value would stop the selector finding the element".to_owned(),
            )),
        }
    }

    /// DELETE the chosen element or attribute (RFC 4825 8.4). `root` is left untouched on an error.
    pub fn delete(&self, root: &mut Element) -> Result<(), DeleteError> {
        let path = self.locate(root).map_err(|_| DeleteError::NotFound)?;
        let mut candidate = root.clone();
        match &self.attribute {
            Some(name) => {
                let element = element_at_mut(&mut candidate, &path);
                let before = element.attributes.len();
                element
                    .attributes
                    .retain(|attribute| &attribute.name != name);
                if element.attributes.len() == before {
                    return Err(DeleteError::NotFound);
                }
            }
            None => {
                let Some((last, parent_path)) = path.split_last() else {
                    return Err(DeleteError::CannotDelete(
                        "the root element is the document and is not deleted as an element"
                            .to_owned(),
                    ));
                };
                element_at_mut(&mut candidate, parent_path)
                    .children
                    .remove(*last);
                // RFC 4825 8.4: if the selector now finds another element, a repeat of this
                // request would delete that one too, so it is not idempotent.
                if !matches!(self.locate(&candidate), Err(SelectError::NoMatch)) {
                    return Err(DeleteError::CannotDelete(
                        "the selector would choose a different element once this one is gone"
                            .to_owned(),
                    ));
                }
            }
        }
        *root = candidate;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WATCHERINFO: &str = r#"<?xml version="1.0"?>
<watcherinfo xmlns="urn:ietf:params:xml:ns:watcherinfo" version="0" state="full">
  <watcher-list resource="sip:professor@example.net" package="presence">
    <watcher status="active" id="8ajksjda7s" duration-subscribed="509" event="approved">sip:userA@example.net</watcher>
    <watcher status="pending" id="hh8juja87s997-ass7" display-name="Mr. Subscriber" event="subscribe">sip:userB@example.org</watcher>
  </watcher-list>
</watcherinfo>"#;

    fn parse(expression: &str) -> Selector {
        Selector::parse(expression, None).unwrap()
    }

    fn name(local: &str) -> QualifiedName {
        QualifiedName::new(DEFAULT_NAMESPACE, local)
    }

    #[test]
    fn parses_names_positions_attribute_tests_and_a_terminal_attribute() {
        let selector =
            parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[2][@id="rule 1"]/@id"#);
        let steps = selector.steps();
        assert_eq!(steps.len(), 4);
        assert_eq!(steps[0].name, name("simservs"));
        assert_eq!(
            steps[2].name,
            QualifiedName::new(COMMON_POLICY_NAMESPACE, "ruleset")
        );
        assert_eq!(steps[3].position, Some(2));
        assert_eq!(
            steps[3].attribute,
            Some((QualifiedName::unqualified("id"), "rule 1".to_owned()))
        );
        assert_eq!(
            selector.attribute(),
            Some(&QualifiedName::unqualified("id"))
        );
    }

    #[test]
    fn a_slash_or_a_bracket_inside_a_quoted_value_is_part_of_the_value() {
        let selector = parse(r#"a/b[@v="x/y]z"]/c[@w='q"r']"#);
        assert_eq!(selector.steps().len(), 3);
        assert_eq!(selector.steps()[1].attribute.as_ref().unwrap().1, "x/y]z");
        assert_eq!(selector.steps()[2].attribute.as_ref().unwrap().1, "q\"r");
        let escaped = parse(r#"a[@v="&lt;&#x41;&amp;"]"#);
        assert_eq!(escaped.steps()[0].attribute.as_ref().unwrap().1, "<A&");
    }

    #[test]
    fn query_bindings_resolve_prefixes_and_override_the_well_known_ones() {
        let selector = Selector::parse(
            "foo/a:bar/b:baz",
            Some("xmlns(a=urn:test:namespace1-uri)xmlns(b=urn:test:namespace2-uri)"),
        )
        .unwrap();
        assert_eq!(
            selector.steps()[1].name,
            QualifiedName::new("urn:test:namespace1-uri", "bar")
        );
        assert_eq!(
            selector.steps()[2].name,
            QualifiedName::new("urn:test:namespace2-uri", "baz")
        );
        // Whitespace between bindings, and a part that is not xmlns() is ignored (RFC 4825 6.4).
        let spaced = Selector::parse(
            "a:x",
            Some("xmlns(a=urn:one) element(/1/2) xmlns(b=urn:two)"),
        )
        .unwrap();
        assert_eq!(spaced.steps()[0].name, QualifiedName::new("urn:one", "x"));
        let overridden = Selector::parse("cp:x", Some("xmlns(cp=urn:mine)")).unwrap();
        assert_eq!(
            overridden.steps()[0].name,
            QualifiedName::new("urn:mine", "x")
        );
        let attribute = Selector::parse("a/@p:flag", Some("xmlns(p=urn:attr)")).unwrap();
        assert_eq!(
            attribute.attribute(),
            Some(&QualifiedName::new("urn:attr", "flag"))
        );
    }

    #[test]
    fn well_known_prefixes_work_unbound_and_others_are_errors() {
        assert_eq!(parse("ss:simservs").steps()[0].name, name("simservs"));
        assert_eq!(
            Selector::parse("zz:simservs", None),
            Err(SelectorError::UnboundPrefix("zz".to_owned()))
        );
        assert_eq!(
            Selector::parse("a/b/@zz:attr", None),
            Err(SelectorError::UnboundPrefix("zz".to_owned()))
        );
    }

    #[test]
    fn malformed_and_unsupported_selectors_are_errors_not_guesses() {
        for expression in [
            "a//b",
            "a/",
            "/a",
            "a[",
            "a[1",
            "a[x]",
            "a[@id=rule1]",
            "a[@id=\"x]",
            "a[0]",
            "a[1][2]",
            "a[@x=\"1\"][2]",
            "a[@x=\"1\"][@y=\"2\"]",
            "a/@b/c",
            "@id",
            "a b",
            "1a",
            "a[@v=\"&bogus;\"]",
            "a[@v=\"&\"]",
        ] {
            assert!(
                matches!(
                    Selector::parse(expression, None),
                    Err(SelectorError::Syntax(_))
                ),
                "{expression}: {:?}",
                Selector::parse(expression, None)
            );
        }
        assert_eq!(Selector::parse("", None), Err(SelectorError::Empty));
        assert!(matches!(
            Selector::parse("a/*", None),
            Err(SelectorError::Unsupported(_))
        ));
        assert!(matches!(
            Selector::parse("a/namespace::*", None),
            Err(SelectorError::Unsupported(_))
        ));
        for query in ["xmlns(a)", "xmlns(=urn:x)", "xmlns(a=)", "xmlns(a=urn:x"] {
            assert!(
                matches!(
                    Selector::parse("a", Some(query)),
                    Err(SelectorError::Binding(_))
                ),
                "{query}"
            );
        }
        // Positive control for the same shapes written correctly.
        assert!(Selector::parse("a[1][@x=\"1\"]/b/@c", None).is_ok());
    }

    #[test]
    fn rfc_4825_section_6_3_selects_a_watcher_by_attribute() {
        let document = Element::parse(WATCHERINFO.as_bytes()).unwrap();
        let namespace = "urn:ietf:params:xml:ns:watcherinfo";
        // Section 6.3 has no query, so its default document namespace is the usage's; here the
        // usage is the watcherinfo one, so bind it explicitly with a prefix instead.
        let selector = Selector::parse(
            r#"w:watcherinfo/w:watcher-list/w:watcher[@id="8ajksjda7s"]"#,
            Some(&format!("xmlns(w={namespace})")),
        )
        .unwrap();
        let Selected::Element(watcher) = selector.select(&document).unwrap() else {
            panic!("an element was expected");
        };
        assert_eq!(watcher.text, "sip:userA@example.net");
        assert_eq!(watcher.plain_attribute("event"), Some("approved"));
    }

    const NAMESPACES: &str = r#"<?xml version="1.0"?>
<foo xmlns="urn:test:default-namespace">
  <ns1:bar xmlns:ns1="urn:test:namespace1-uri" xmlns="urn:test:namespace1-uri">
    <baz/>
    <ns2:baz xmlns:ns2="urn:test:namespace2-uri"/>
  </ns1:bar>
  <ns3:hi xmlns:ns3="urn:test:namespace3-uri">
    <there/>
  </ns3:hi>
</foo>"#;

    #[test]
    fn rfc_4825_section_6_4_selects_the_first_and_second_baz_by_namespace() {
        let document = Element::parse(NAMESPACES.as_bytes()).unwrap();
        let first = Selector::parse(
            "d:foo/a:bar/b:baz",
            Some("xmlns(a=urn:test:namespace1-uri)xmlns(b=urn:test:namespace1-uri)xmlns(d=urn:test:default-namespace)"),
        )
        .unwrap();
        let Selected::Element(first) = first.select(&document).unwrap() else {
            panic!("an element was expected");
        };
        assert_eq!(
            first.name,
            QualifiedName::new("urn:test:namespace1-uri", "baz")
        );
        let second = Selector::parse(
            "d:foo/a:bar/b:baz",
            Some("xmlns(a=urn:test:namespace1-uri)xmlns(b=urn:test:namespace2-uri)xmlns(d=urn:test:default-namespace)"),
        )
        .unwrap();
        let Selected::Element(second) = second.select(&document).unwrap() else {
            panic!("an element was expected");
        };
        assert_eq!(
            second.name,
            QualifiedName::new("urn:test:namespace2-uri", "baz")
        );
    }

    fn simservs_document() -> Element {
        Element::parse(
            br#"<simservs xmlns="http://uri.etsi.org/ngn/params/xml/simservs/xcap" xmlns:cp="urn:ietf:params:xml:ns:common-policy">
  <communication-diversion active="true">
    <NoReplyTimer>20</NoReplyTimer>
    <cp:ruleset>
      <cp:rule id="a"><cp:conditions><busy/></cp:conditions></cp:rule>
      <cp:rule id="b"><cp:conditions><no-answer/></cp:conditions></cp:rule>
    </cp:ruleset>
  </communication-diversion>
</simservs>"#,
        )
        .unwrap()
    }

    #[test]
    fn selects_elements_by_position_attribute_and_terminal_attribute() {
        let document = simservs_document();
        let Selected::Element(rule) =
            parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[2]"#)
                .select(&document)
                .unwrap()
        else {
            panic!("an element was expected");
        };
        assert_eq!(rule.plain_attribute("id"), Some("b"));
        assert_eq!(
            parse(r#"simservs/communication-diversion/@active"#).select(&document),
            Ok(Selected::Attribute("true"))
        );
        assert_eq!(
            parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[@id="b"]/@id"#)
                .select(&document),
            Ok(Selected::Attribute("b"))
        );
        assert_eq!(
            parse(r#"simservs/communication-diversion/NoReplyTimer"#)
                .select(&document)
                .map(|selected| matches!(selected, Selected::Element(e) if e.text == "20")),
            Ok(true)
        );
    }

    #[test]
    fn a_selector_that_chooses_nothing_or_many_says_so() {
        let document = simservs_document();
        for (expression, expected) in [
            ("simservs/missing", SelectError::NoMatch),
            ("other", SelectError::NoMatch),
            (
                "simservs/communication-diversion/@nothing",
                SelectError::NoMatch,
            ),
            (
                r#"simservs/communication-diversion/cp:ruleset/cp:rule[@id="zz"]"#,
                SelectError::NoMatch,
            ),
            (
                "simservs/communication-diversion/cp:ruleset/cp:rule[3]",
                SelectError::NoMatch,
            ),
            (
                "simservs/communication-diversion/cp:ruleset/cp:rule",
                SelectError::Ambiguous,
            ),
        ] {
            assert_eq!(
                parse(expression).select(&document),
                Err(expected),
                "{expression}"
            );
        }
    }

    // RFC 4825 8.2.3: the insertion examples.
    const INSERTION: &str = r#"<root>
 <el1 att="first"/>
 <el1 att="second"/>
 <!-- comment -->
 <el2 att="first"/>
</root>"#;

    fn insertion_root() -> Element {
        Element::parse(INSERTION.as_bytes()).unwrap()
    }

    fn outline(element: &Element) -> Vec<String> {
        element
            .children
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

    /// Put the RFC's namespace-free examples into the usage's default namespace so the same
    /// selectors apply.
    fn namespaced(expression: &str) -> Selector {
        parse(expression)
    }

    fn namespaced_element(body: &str) -> Element {
        fn lift(element: &mut Element) {
            element.name.namespace = Some(DEFAULT_NAMESPACE.to_owned());
            element.children.iter_mut().for_each(lift);
        }
        let mut element = Element::parse(body.as_bytes()).unwrap();
        lift(&mut element);
        element
    }

    fn lifted_insertion_root() -> Element {
        let mut root = insertion_root();
        fn lift(element: &mut Element) {
            element.name.namespace = Some(DEFAULT_NAMESPACE.to_owned());
            element.children.iter_mut().for_each(lift);
        }
        lift(&mut root);
        root
    }

    fn put_lifted(expression: &str, body: &str) -> (Result<PutOutcome, PutError>, Vec<String>) {
        let mut root = lifted_insertion_root();
        let result = namespaced(expression).put_element(&mut root, namespaced_element(body));
        (result, outline(&root))
    }

    #[test]
    fn rfc_4825_8_2_3_insertion_examples_place_the_element_where_the_rfc_says() {
        // el1[@att="third"] goes after the last el1.
        for expression in [r#"root/el1[@att="third"]"#, r#"root/el1[3][@att="third"]"#] {
            let (result, children) = put_lifted(expression, r#"<el1 att="third"/>"#);
            assert_eq!(result, Ok(PutOutcome::Created), "{expression}");
            assert_eq!(
                children,
                ["el1:first", "el1:second", "el1:third", "el2:first"],
                "{expression}"
            );
        }
        // el3 has no siblings of its name, so it goes last of all.
        let (result, children) = put_lifted("root/el3", r#"<el3 att="first"/>"#);
        assert_eq!(result, Ok(PutOutcome::Created));
        assert_eq!(
            children,
            ["el1:first", "el1:second", "el2:first", "el3:first"]
        );
        // el2[@att="2"] goes after the existing el2.
        for expression in [r#"root/el2[@att="2"]"#, r#"root/el2[2][@att="2"]"#] {
            let (result, children) = put_lifted(expression, r#"<el2 att="2"/>"#);
            assert_eq!(result, Ok(PutOutcome::Created), "{expression}");
            assert_eq!(
                children,
                ["el1:first", "el1:second", "el2:first", "el2:2"],
                "{expression}"
            );
        }
        // el2[1][@att="2"] goes just before the existing first el2.
        let (result, children) = put_lifted(r#"root/el2[1][@att="2"]"#, r#"<el2 att="2"/>"#);
        assert_eq!(result, Ok(PutOutcome::Created));
        assert_eq!(children, ["el1:first", "el1:second", "el2:2", "el2:first"]);
    }

    #[test]
    fn put_replaces_an_element_that_is_there_and_reports_it() {
        let (result, children) = put_lifted(r#"root/el1[@att="second"]"#, r#"<el1 att="second"/>"#);
        assert_eq!(result, Ok(PutOutcome::Replaced));
        assert_eq!(children, ["el1:first", "el1:second", "el2:first"]);
    }

    #[test]
    fn put_that_the_selector_would_not_find_again_is_cannot_insert_and_leaves_the_tree_alone() {
        // RFC 4825 7.4: a body whose name or attribute is not what the selector describes.
        for (expression, body) in [
            (r#"root/el1[@att="third"]"#, r#"<el1 att="other"/>"#),
            (r#"root/el1[@att="third"]"#, r#"<el1/>"#),
            ("root/el3", r#"<el4/>"#),
            (r#"root/el1[@att="first"]"#, r#"<el2 att="first"/>"#),
            ("root/el2[5]", r#"<el2 att="x"/>"#),
            ("root", r#"<other/>"#),
        ] {
            let mut root = lifted_insertion_root();
            let before = root.clone();
            let result = namespaced(expression).put_element(&mut root, namespaced_element(body));
            assert!(
                matches!(result, Err(PutError::CannotInsert(_))),
                "{expression} {body}: {result:?}"
            );
            assert_eq!(root, before, "{expression}");
        }
        // Positive control: the same selector with a body it describes is accepted.
        let (result, _) = put_lifted(r#"root/el1[@att="third"]"#, r#"<el1 att="third"/>"#);
        assert_eq!(result, Ok(PutOutcome::Created));
    }

    #[test]
    fn put_without_a_parent_is_no_parent() {
        let mut root = lifted_insertion_root();
        let before = root.clone();
        let result =
            namespaced("root/missing/child").put_element(&mut root, namespaced_element("<child/>"));
        assert_eq!(result, Err(PutError::NoParent));
        assert_eq!(root, before);
        // Positive control: a parent that exists.
        assert_eq!(
            namespaced("root/el1[1]/child").put_element(&mut root, namespaced_element("<child/>")),
            Ok(PutOutcome::Created)
        );
    }

    #[test]
    fn put_on_the_root_step_replaces_the_root_only_when_it_is_chosen() {
        let mut root = lifted_insertion_root();
        let replacement = namespaced_element("<root><el1 att=\"only\"/></root>");
        assert_eq!(
            namespaced("root").put_element(&mut root, replacement),
            Ok(PutOutcome::Replaced)
        );
        assert_eq!(outline(&root), ["el1:only"]);
        let result =
            namespaced("elsewhere").put_element(&mut root, namespaced_element("<elsewhere/>"));
        assert!(matches!(result, Err(PutError::CannotInsert(_))));
    }

    #[test]
    fn put_element_through_an_attribute_selector_is_refused() {
        let mut root = lifted_insertion_root();
        let result =
            namespaced("root/el1[1]/@att").put_element(&mut root, namespaced_element("<el1/>"));
        assert!(matches!(result, Err(PutError::CannotInsert(_))));
    }

    #[test]
    fn put_attribute_creates_replaces_and_refuses_a_value_that_loses_the_element() {
        let mut root = simservs_document();
        let active = parse("simservs/communication-diversion/@active");
        assert_eq!(
            active.put_attribute(&mut root, "false"),
            Ok(PutOutcome::Replaced)
        );
        assert_eq!(active.select(&root), Ok(Selected::Attribute("false")));
        let note = parse("simservs/communication-diversion/@note");
        assert_eq!(note.put_attribute(&mut root, "x"), Ok(PutOutcome::Created));
        assert_eq!(note.select(&root), Ok(Selected::Attribute("x")));
        // RFC 4825 7.7: changing the attribute the selector's own predicate tests.
        let by_id = parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[@id="a"]/@id"#);
        let before = root.clone();
        let result = by_id.put_attribute(&mut root, "renamed");
        assert!(
            matches!(result, Err(PutError::CannotInsert(_))),
            "{result:?}"
        );
        assert_eq!(root, before);
        // Positive control: the same value through a selector that does not test that attribute.
        let by_position = parse("simservs/communication-diversion/cp:ruleset/cp:rule[1]/@id");
        assert_eq!(
            by_position.put_attribute(&mut root, "renamed"),
            Ok(PutOutcome::Replaced)
        );
        assert_eq!(
            parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[@id="renamed"]"#)
                .select(&root)
                .map(|s| matches!(s, Selected::Element(_))),
            Ok(true)
        );
        // An attribute whose element is not there has no parent; an element selector is refused.
        assert_eq!(
            parse("simservs/missing/@x").put_attribute(&mut root, "1"),
            Err(PutError::NoParent)
        );
        assert!(matches!(
            parse("simservs").put_attribute(&mut root, "1"),
            Err(PutError::CannotInsert(_))
        ));
    }

    #[test]
    fn delete_removes_an_element_or_an_attribute() {
        let mut root = simservs_document();
        parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[@id="a"]"#)
            .delete(&mut root)
            .unwrap();
        assert_eq!(
            parse("simservs/communication-diversion/cp:ruleset/cp:rule")
                .select(&root)
                .map(|s| matches!(s, Selected::Element(e) if e.plain_attribute("id") == Some("b"))),
            Ok(true)
        );
        parse("simservs/communication-diversion/@active")
            .delete(&mut root)
            .unwrap();
        assert_eq!(
            parse("simservs/communication-diversion/@active").select(&root),
            Err(SelectError::NoMatch)
        );
    }

    #[test]
    fn delete_that_is_not_idempotent_or_not_there_is_refused_and_leaves_the_tree_alone() {
        let mut root = simservs_document();
        let before = root.clone();
        // Positional: after removing rule[1], rule[1] would choose the other rule.
        let result =
            parse("simservs/communication-diversion/cp:ruleset/cp:rule[1]").delete(&mut root);
        assert!(
            matches!(result, Err(DeleteError::CannotDelete(_))),
            "{result:?}"
        );
        assert_eq!(root, before);
        // The root element is the document.
        assert!(matches!(
            parse("simservs").delete(&mut root),
            Err(DeleteError::CannotDelete(_))
        ));
        // Not there at all, element and attribute alike.
        assert_eq!(
            parse("simservs/missing").delete(&mut root),
            Err(DeleteError::NotFound)
        );
        assert_eq!(
            parse("simservs/communication-diversion/@missing").delete(&mut root),
            Err(DeleteError::NotFound)
        );
        assert_eq!(root, before);
        // Positive control: the attribute-test form of the same rule is idempotent and accepted.
        assert_eq!(
            parse(r#"simservs/communication-diversion/cp:ruleset/cp:rule[@id="a"]"#)
                .delete(&mut root),
            Ok(())
        );
    }
}
