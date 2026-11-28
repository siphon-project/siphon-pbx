#![no_main]
//! The flow document as the API takes it as a draft: parse it as JSON into the graph model, validate it
//! against an empty directory, and write it back. Any input may be refused; none may panic.

use libfuzzer_sys::fuzz_target;
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::validate::validate;

fuzz_target!(|data: &[u8]| {
    let Ok(flow) = serde_json::from_slice::<Flow>(data) else {
        return;
    };
    let _ = validate(&flow, &StaticDirectory::new());
    let _ = serde_json::to_vec(&flow);
});
