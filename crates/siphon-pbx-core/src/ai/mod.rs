//! The AI providers an organisation configures, and what siphon-pbx does with them.
//!
//! A provider is a **kind and a capability**: the kind says which dialect an endpoint speaks, the base URL
//! says where it is, and the capability says what it is set up to do. The pair decides the path a call goes
//! to and — the part that matters to whoever agrees to it — what leaves this machine.
//!
//! The parts, and why they are separate:
//!
//!   * [`providers`] stores a provider — a kind, a base URL and one sealed key — along with the voices set
//!     up on it for speaking and the models set up on it for recognising speech and for asking a language
//!     model. A provider row is about the *connection*, which is why one account can serve several
//!     capabilities without a second provider to configure or a second key to rotate.
//!   * [`speech`] turns a prompt's text into audio: it builds the one call each kind takes and reads its
//!     answer, including the provider's own reason for a refusal.
//!   * [`copilot`] drafts a call flow from a description an administrator writes, graded by the flow
//!     validator and repaired a bounded number of times. The second capability carried out in this
//!     process, and the only one that sends the organisation's own *configuration* anywhere.
//!   * `refusal` reads the provider's own reason out of a non-2xx. Shared by the two capabilities above
//!     rather than copied into each, because the field a provider names its message in is a property of
//!     the dialect and not of what was asked for.
//!   * [`transcript`] is the shape of a call's transcript and the bounds on one. The recognising and the
//!     summarising happen outside this process, in the transcription service the media engine streams a
//!     copy of a call's audio to; what is here is what may be stored as a transcript, treated as untrusted
//!     input because that is exactly what it is.
//!   * `crate::https` is the outbound client the speech calls go over: one request, one connection, a deadline
//!     and a response ceiling, and a credential that is never logged.
//!
//! **What leaves the machine is not one sentence, and this is where it is written down.** Each capability
//! sends something different, and [`providers::Capability::sends`] is the single definition the console
//! prints:
//!
//!   * **speaking** sends the text an administrator typed for a prompt — no caller's audio, no call detail,
//!     no numbers;
//!   * **recognising speech** sends the recorded audio of a call, which is the callers' own voices, both
//!     sides of the conversation;
//!   * **a language model** sends the text of a call's transcript, which is what was said on the call;
//!   * **drafting a call flow** sends what an administrator typed in the copilot *together with the
//!     organisation's own directory* — its extension numbers and names, trunk names, prompt names,
//!     voicemail boxes, schedules, toggles and queues. Nothing off a call, and nothing a caller said.
//!
//! Those are four different things for an organisation to agree to, so they are never collapsed into one
//! claim. The sentences live beside the code that builds the request rather than in the browser, because a
//! disclosure that has drifted from what is actually sent is worse than none at all.
//!
//! **Drafting is a capability of its own although it goes to the same route as the language model**, and
//! that is the clearest case for why a capability is "what leaves this machine" rather than "which
//! endpoint is called". The two send entirely different things, so one word for both would have printed a
//! false sentence for one of them — and it keeps consent per capability: an organisation that set a
//! language model up to summarise its transcripts has not thereby agreed to send its directory anywhere.
//!
//! **Nothing here transcribes anything by itself.** A call is transcribed only where the flow it ran
//! through has a Transcribe step in it, and putting that step in a flow is the consent — for that flow and
//! no other. There is no organisation-wide setting that turns it on, and a call whose flow does not reach
//! the step sends nothing anywhere.
//!
//! **Optional, always.** No provider configured is the normal state and nothing depends on reaching the
//! internet. A PBX with no provider records and uploads prompts exactly as it did before, and a prompt that
//! was written rather than recorded is an ordinary prompt afterwards, so it plays with no network at all.

pub mod copilot;
pub mod providers;
mod refusal;
pub mod speech;
pub mod transcript;
