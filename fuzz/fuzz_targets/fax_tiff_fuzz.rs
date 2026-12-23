#![no_main]
//! A fax file as the media engine hands it over: read by `fax::tiff::read`. The file comes off a call, so
//! any input may be refused; none may panic, loop or allocate beyond the page caps.

use libfuzzer_sys::fuzz_target;
use siphon_pbx_core::fax::tiff;

fuzz_target!(|data: &[u8]| {
    let Ok(pages) = tiff::read(data) else {
        return;
    };
    for page in &pages {
        let _ = page.dots_per_inch();
    }
});
