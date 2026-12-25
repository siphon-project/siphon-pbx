//! The live adapter: calls siphon-sip hands over on its control plane, run through the flow engine.
//!
//! siphon-pbx's only interface to siphon-sip is the control plane (`siphon-control.v1`). A call
//! arrives as a `StasisStart`; its dialled number picks the live version of a flow; the flow's
//! executor turns what happens into commands, and this crate carries each command out with a control
//! verb, or reports honestly that the connected siphon-sip cannot, which ends the call as a flow
//! error rather than leaving it with nothing driving it.

pub mod actor;
pub mod announcements;
pub mod bot_transfer;
pub mod call_events;
pub mod call_handling;
pub mod clock;
pub mod cluster;
pub mod consult;
pub mod control;
pub mod diversion;
pub mod extension_reach;
#[cfg(test)]
mod fake_pools;
pub mod history;
pub mod ims;
pub mod incoming;
pub mod legs;
pub mod live;
pub mod mapping;
pub mod media_intent;
pub mod originate;
pub mod overrides;
pub mod pickup;
pub mod prepare;
pub mod presence;
pub mod prompts;
pub mod queues;
pub mod reattachable;
pub mod recordings;
pub mod registration_sync;
pub mod resolve;
pub mod ringing;
pub mod siprec;
pub mod supervisor;
pub mod transcription;
pub mod transfer;
pub mod transfer_route;
pub mod translation;
pub mod trunk_slots;
pub mod unroutable;
pub mod web_call;
pub mod whatsapp_dial;
