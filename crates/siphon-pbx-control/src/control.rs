//! The seam between a call's actor and the control plane.
//!
//! The verbs a call needs are a trait, so the actor is tested against a fake and only `live.rs` talks
//! to the control-plane client. The SDK's own transport abstraction is private to it, which is why
//! the seam lives here.

use std::future::Future;
use std::pin::Pin;

/// Why a verb did not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerbError {
    /// The call is already gone on siphon-sip: the caller hung up, or siphon-sip's handoff deadline
    /// answered it first.
    #[error("the call is already gone")]
    Gone,
    /// siphon-sip refused the verb.
    #[error("siphon-sip refused it ({code}): {message}")]
    Refused { code: String, message: String },
    /// The control connection failed before a reply arrived.
    #[error("the control connection failed: {0}")]
    Connection(String),
}

/// A verb's reply, once it arrives.
pub type VerbFuture<'a> = Pin<Box<dyn Future<Output = Result<(), VerbError>> + Send + 'a>>;

/// What the adapter can do to one handed-over call.
pub trait CallControl: Send + Sync + 'static {
    /// End the unanswered call with this final response.
    fn reject(&self, code: u16, phrase: &'static str) -> VerbFuture<'_>;
}
