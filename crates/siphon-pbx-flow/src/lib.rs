//! Call-flow graph model, validator, executor and deterministic simulator.
//!
//! A call flow is versioned data: nodes (blocks such as a time schedule, an IVR menu or a queue)
//! with typed output ports, and edges connecting a port to the next node. The same model and the
//! same validator serve the visual editor, the simulator, the flow copilot and the live executor,
//! so there is exactly one definition of what a valid flow is and what it does.
//!
//! This crate performs no I/O and has no dependency on the SIP stack. The executor and the queue
//! engine take timestamped events and answer with commands: the live adapter maps those onto
//! siphon-sip's control plane, the simulator plays them against a scripted world on a logical
//! clock, so schedules, timeouts and queue behaviour are deterministic under test.

pub mod catalogue;
pub mod countries;
pub mod directory;
pub mod distribution;
pub mod executor;
pub mod hold;
pub mod ids;
pub mod model;
pub mod numbers;
pub mod path;
pub mod queue;
pub mod schedule;
pub mod schema;
pub mod sim;
pub mod validate;
