//! Call-flow graph model, validator, executor and deterministic simulator.
//!
//! A call flow is versioned data: nodes (blocks such as a time schedule, an IVR menu or a queue)
//! with typed output ports, and edges connecting a port to the next node. The same model and the
//! same validator serve the visual editor, the simulator, the flow copilot and the live executor,
//! so there is exactly one definition of what a valid flow is and what it does.
//!
//! This crate performs no I/O and has no dependency on the SIP stack. The executor drives a call
//! through a backend trait: the live backend (in `siphon-pbx-sip`) issues real call-control
//! actions, the simulated backend runs on a logical clock so schedules, timeouts and queue
//! behaviour are deterministic under test.

pub mod directory;
pub mod executor;
pub mod ids;
pub mod model;
pub mod queue;
pub mod schedule;
pub mod sim;
pub mod validate;
