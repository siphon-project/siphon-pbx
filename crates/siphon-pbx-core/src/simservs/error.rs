//! `application/xcap-error+xml` bodies (RFC 4825 section 11).
//!
//! Every conflict RFC 4825 describes is a 409 with one of these as its body, and the `phrase`
//! attribute is the place for the reason a person can read. A client that cannot map a document is
//! told which feature, not just that it was refused.

use super::model::MapError;
use super::selector::{DeleteError, PutError};
use super::xml::{Element, ParseError};

/// The media type of the body.
pub const CONTENT_TYPE: &str = "application/xcap-error+xml";

/// The namespace of the body's elements.
pub const NAMESPACE: &str = "urn:ietf:params:xml:ns:xcap-error";

/// One conflict, as RFC 4825 section 11.1 names them. Every one is answered with a 409.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XcapError {
    /// The body is not well-formed XML.
    NotWellFormed {
        /// A reason for a person.
        phrase: Option<String>,
    },
    /// The body is not UTF-8.
    NotUtf8 {
        /// A reason for a person.
        phrase: Option<String>,
    },
    /// The body of an element PUT is not one element.
    NotXmlFragment {
        /// A reason for a person.
        phrase: Option<String>,
    },
    /// The body of an attribute PUT is not an attribute value.
    NotXmlAttributeValue {
        /// A reason for a person.
        phrase: Option<String>,
    },
    /// The element or document the node would go in does not exist.
    NoParent {
        /// A reason for a person.
        phrase: Option<String>,
        /// The URI of the closest ancestor that does exist.
        ancestor: Option<String>,
    },
    /// The result would not be a valid simservs document.
    SchemaValidation {
        /// A reason for a person.
        phrase: String,
    },
    /// A GET after this PUT would not return what was put: the PBX cannot do what the document says.
    CannotInsert {
        /// A reason for a person, such as "incoming communication barring is not supported".
        phrase: String,
    },
    /// A value is out of range.
    ConstraintFailure {
        /// A reason for a person.
        phrase: String,
    },
    /// The DELETE would not be idempotent.
    CannotDelete {
        /// A reason for a person.
        phrase: String,
    },
}

impl XcapError {
    /// The RFC 4825 element name.
    pub fn element_name(&self) -> &'static str {
        match self {
            Self::NotWellFormed { .. } => "not-well-formed",
            Self::NotUtf8 { .. } => "not-utf-8",
            Self::NotXmlFragment { .. } => "not-xml-frag",
            Self::NotXmlAttributeValue { .. } => "not-xml-att-value",
            Self::NoParent { .. } => "no-parent",
            Self::SchemaValidation { .. } => "schema-validation-error",
            Self::CannotInsert { .. } => "cannot-insert",
            Self::ConstraintFailure { .. } => "constraint-failure",
            Self::CannotDelete { .. } => "cannot-delete",
        }
    }

    /// The reason for a person, if there is one.
    pub fn phrase(&self) -> Option<&str> {
        match self {
            Self::NotWellFormed { phrase }
            | Self::NotUtf8 { phrase }
            | Self::NotXmlFragment { phrase }
            | Self::NotXmlAttributeValue { phrase }
            | Self::NoParent { phrase, .. } => phrase.as_deref(),
            Self::SchemaValidation { phrase }
            | Self::CannotInsert { phrase }
            | Self::ConstraintFailure { phrase }
            | Self::CannotDelete { phrase } => Some(phrase),
        }
    }

    /// The HTTP status RFC 4825 gives every one of these.
    pub fn status(&self) -> u16 {
        409
    }

    /// The `xcap-error` document, ready to be a response body of type [`CONTENT_TYPE`].
    pub fn document(&self) -> String {
        let mut element = Element::new(NAMESPACE, self.element_name());
        if let Some(phrase) = self.phrase() {
            element = element.with_attribute("phrase", phrase);
        }
        if let Self::NoParent {
            ancestor: Some(ancestor),
            ..
        } = self
        {
            element = element.with_child(Element::new(NAMESPACE, "ancestor").with_text(ancestor));
        }
        Element::new(NAMESPACE, "xcap-error")
            .with_child(element)
            .to_document(&[])
    }
}

impl std::fmt::Display for XcapError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.phrase() {
            Some(phrase) => write!(formatter, "{}: {phrase}", self.element_name()),
            None => formatter.write_str(self.element_name()),
        }
    }
}

impl std::error::Error for XcapError {}

impl From<ParseError> for XcapError {
    fn from(error: ParseError) -> Self {
        let phrase = Some(error.to_string());
        match error {
            ParseError::NotUtf8 => Self::NotUtf8 { phrase },
            ParseError::TooLarge { .. }
            | ParseError::DocumentType
            | ParseError::TooDeep
            | ParseError::NotWellFormed(_) => Self::NotWellFormed { phrase },
        }
    }
}

impl From<MapError> for XcapError {
    fn from(error: MapError) -> Self {
        let phrase = error.phrase();
        match error {
            MapError::Unsupported(_) => Self::CannotInsert { phrase },
            MapError::Constraint(_) => Self::ConstraintFailure { phrase },
            MapError::Schema(_) => Self::SchemaValidation { phrase },
        }
    }
}

impl From<PutError> for XcapError {
    fn from(error: PutError) -> Self {
        match error {
            PutError::NoParent => Self::NoParent {
                phrase: Some(error.to_string()),
                ancestor: None,
            },
            PutError::CannotInsert(phrase) => Self::CannotInsert { phrase },
        }
    }
}

impl From<DeleteError> for XcapError {
    fn from(error: DeleteError) -> Self {
        match error {
            DeleteError::CannotDelete(phrase) => Self::CannotDelete { phrase },
            // A node that is not there is a 404, which has no xcap-error body; reaching this is a
            // caller that forgot to answer 404 first, so say so rather than invent a conflict.
            DeleteError::NotFound => Self::CannotDelete {
                phrase: "the selector matches nothing".to_owned(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cannot_insert_body_carries_its_phrase_in_the_rfc_4825_shape() {
        let error = XcapError::CannotInsert {
            phrase: "incoming communication barring is not supported".to_owned(),
        };
        assert_eq!(
            error.document(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <xcap-error xmlns=\"urn:ietf:params:xml:ns:xcap-error\">\n  \
             <cannot-insert phrase=\"incoming communication barring is not supported\"/>\n\
             </xcap-error>\n"
        );
        assert_eq!(error.status(), 409);
    }

    #[test]
    fn every_kind_names_its_rfc_element_and_a_phrase_is_escaped() {
        let cases = [
            (XcapError::NotWellFormed { phrase: None }, "not-well-formed"),
            (XcapError::NotUtf8 { phrase: None }, "not-utf-8"),
            (XcapError::NotXmlFragment { phrase: None }, "not-xml-frag"),
            (
                XcapError::NotXmlAttributeValue { phrase: None },
                "not-xml-att-value",
            ),
            (
                XcapError::NoParent {
                    phrase: None,
                    ancestor: None,
                },
                "no-parent",
            ),
            (
                XcapError::SchemaValidation { phrase: "x".into() },
                "schema-validation-error",
            ),
            (
                XcapError::CannotInsert { phrase: "x".into() },
                "cannot-insert",
            ),
            (
                XcapError::ConstraintFailure { phrase: "x".into() },
                "constraint-failure",
            ),
            (
                XcapError::CannotDelete { phrase: "x".into() },
                "cannot-delete",
            ),
        ];
        for (error, name) in cases {
            assert_eq!(error.element_name(), name);
            let document = Element::parse(error.document().as_bytes()).unwrap();
            assert_eq!(document.name.local, "xcap-error");
            assert_eq!(
                document.children[0].name.namespace.as_deref(),
                Some(NAMESPACE)
            );
            assert_eq!(document.children[0].name.local, name);
        }
        let hostile = XcapError::ConstraintFailure {
            phrase: "a \"quoted\" <tag> & more".to_owned(),
        };
        let parsed = Element::parse(hostile.document().as_bytes()).unwrap();
        assert_eq!(
            parsed.children[0].plain_attribute("phrase"),
            Some("a \"quoted\" <tag> & more")
        );
        assert!(!hostile.document().contains("<tag>"));
    }

    #[test]
    fn no_parent_can_carry_the_closest_ancestor() {
        let error = XcapError::NoParent {
            phrase: None,
            ancestor: Some(
                "/simservs.ngn.etsi.org/users/sip:a@example.test/simservs.xml".to_owned(),
            ),
        };
        let document = Element::parse(error.document().as_bytes()).unwrap();
        let no_parent = &document.children[0];
        assert_eq!(no_parent.children[0].name.local, "ancestor");
        assert!(no_parent.children[0].text.ends_with("simservs.xml"));
    }

    #[test]
    fn refusals_map_to_their_xcap_kind() {
        use super::super::model::Unsupported;
        assert_eq!(
            XcapError::from(ParseError::NotUtf8).element_name(),
            "not-utf-8"
        );
        for error in [
            ParseError::DocumentType,
            ParseError::TooDeep,
            ParseError::TooLarge { bytes: 70_000 },
            ParseError::NotWellFormed("x".into()),
        ] {
            let mapped = XcapError::from(error);
            assert_eq!(mapped.element_name(), "not-well-formed");
            assert!(mapped.phrase().is_some());
        }
        let barring = XcapError::from(MapError::Unsupported(Unsupported::IncomingBarring));
        assert_eq!(barring.element_name(), "cannot-insert");
        assert_eq!(
            barring.phrase(),
            Some("incoming communication barring is not supported")
        );
        assert_eq!(
            XcapError::from(MapError::Constraint("range".into())).element_name(),
            "constraint-failure"
        );
        assert_eq!(
            XcapError::from(MapError::Schema("root".into())).element_name(),
            "schema-validation-error"
        );
        assert_eq!(
            XcapError::from(PutError::NoParent).element_name(),
            "no-parent"
        );
        assert_eq!(
            XcapError::from(PutError::CannotInsert("x".into())).element_name(),
            "cannot-insert"
        );
        assert_eq!(
            XcapError::from(DeleteError::CannotDelete("x".into())).element_name(),
            "cannot-delete"
        );
    }
}
