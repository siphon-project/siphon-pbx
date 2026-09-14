//! The JSON Schema of a flow document (draft 2020-12), for clients that write flows without the editor.
//! It describes what the model accepts and, where the validator is stricter, the validator's limits
//! too: the ranges of timeouts and counts, and the characters a number, a key or a variable name may
//! have. The flow contract test holds it to the model.

/// The schema, as JSON text.
pub const FLOW_SCHEMA: &str = include_str!("../schema/flow.schema.json");
