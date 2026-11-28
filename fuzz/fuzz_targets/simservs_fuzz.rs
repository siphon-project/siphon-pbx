#![no_main]
//! The simservs document a phone writes over XCAP: read and mapped by `Document::read`, then rendered back
//! the two ways the server answers a GET. Any input may be refused; none may panic.

use libfuzzer_sys::fuzz_target;
use siphon_pbx_core::simservs::{render, Document};

fuzz_target!(|data: &[u8]| {
    let Ok(document) = Document::read(data) else {
        return;
    };
    let _ = render::document(&document.model);
    let _ = render::fragment(&document.tree);
    let _ = render::canonical(&document.tree);
});
