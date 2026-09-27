//! The AI providers an organisation configures, and what siphon-pbx does with them.
//!
//! Today that is one thing: a prompt written as text instead of recorded ([`speech`]). The audio lands
//! in the announcement library as an ordinary prompt, so nothing about playing a prompt changes and a
//! prompt already in the library plays with no network at all.
//!
//! The parts, and why they are separate:
//!
//!   * [`providers`] stores a provider — a kind, a base URL and a sealed key — and the voices set up on
//!     it. A provider row is about the *connection* rather than about speech, so recognising speech or
//!     asking a language model later adds a child table beside the voices rather than a second provider
//!     to configure and a second key to rotate.
//!   * [`speech`] builds the one call each kind takes and reads its answer, including the provider's own
//!     reason for a refusal.
//!   * [`https`] is the outbound client all of it goes over: one request, one connection, a deadline and
//!     a response ceiling, and a credential that is never logged.
//!
//! **What leaves the machine, precisely.** For a generated prompt, the prompt text and nothing else. No
//! caller's audio, no call detail, no identity. Keeping that statement narrow is the point: the features
//! this is a foundation for — recognising what a caller said, answering them, transcribing a call —
//! would send a caller's *voice* off the machine, which is a materially different thing for an
//! organisation to agree to. None of that is built here, and the console says only what is true today.
//!
//! **Optional, always.** No provider configured is the normal state and nothing depends on reaching the
//! internet. A PBX with no provider records and uploads prompts exactly as it did before.

pub mod https;
pub mod providers;
pub mod speech;
