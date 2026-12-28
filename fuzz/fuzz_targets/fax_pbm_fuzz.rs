#![no_main]
//! Pages as the fax rasteriser hands them back: read by `fax::pbm::parse_all`. The bytes cross a process
//! boundary from a sidecar that parses uploaded documents, so any input may be refused; none may panic or
//! allocate beyond the bitmap and page caps.

use libfuzzer_sys::fuzz_target;
use siphon_pbx_core::fax::pbm;

fuzz_target!(|data: &[u8]| {
    let Ok(pages) = pbm::parse_all(data) else {
        return;
    };
    for page in &pages {
        let _ = (page.width(), page.height(), page.packed().len());
    }
});
