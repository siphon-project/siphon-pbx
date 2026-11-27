//! The simservs document (TS 24.623) behind the XCAP server.
//!
//! - [`xml`]: a bounded, DOCTYPE-free, namespace-resolved element tree over quick-xml.
//! - [`selector`]: the RFC 4825 node-selector subset, with PUT and DELETE over the tree.
//! - [`model`]: the supported subset of the document as typed data, and the refusal of the rest.
//! - [`render`]: the canonical document, and the comparison that makes "nothing accepted and ignored"
//!   checkable.
//! - [`error`]: `application/xcap-error+xml` bodies.
//! - [`store`]: reading and changing an IMS line's document in the database, in one locked transaction.
//!
//! Everything but [`store`] is pure; the HTTP listener is separate work.

pub mod error;
pub mod model;
pub mod render;
pub mod selector;
pub mod store;
pub mod xml;

use error::XcapError;
use model::Simservs;
use xml::Element;

/// The media type of a whole simservs document.
pub const CONTENT_TYPE: &str = "application/vnd.etsi.simservs+xml";

/// The media type of one element, in a request or response about a node selector.
pub const ELEMENT_CONTENT_TYPE: &str = "application/xcap-el+xml";

/// The media type of one attribute value.
pub const ATTRIBUTE_CONTENT_TYPE: &str = "application/xcap-att+xml";

/// A document read in full: the tree as written, and what the PBX makes of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// The tree, which is what a selector is applied to and what the canonical comparison reads.
    pub tree: Element,
    /// The supported subset.
    pub model: Simservs,
}

impl Document {
    /// Parse and map a document body, with every refusal already an [`XcapError`].
    pub fn read(body: &[u8]) -> Result<Self, XcapError> {
        let tree = Element::parse(body)?;
        let model = Simservs::from_tree(&tree)?;
        Ok(Self { tree, model })
    }
}
