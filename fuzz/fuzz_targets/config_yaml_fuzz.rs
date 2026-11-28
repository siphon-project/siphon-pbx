#![no_main]
//! The YAML configuration file, read by `Config::load` as the binary reads it, with no environment. Any
//! input may be refused with an error; none may panic. The file goes to a name of this process's own.

use libfuzzer_sys::fuzz_target;
use siphon_pbx_core::config::Config;
use std::path::PathBuf;
use std::sync::OnceLock;

fn path() -> &'static PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        std::env::temp_dir().join(format!(
            "siphon-pbx-config-fuzz-{}.yaml",
            std::process::id()
        ))
    })
}

fuzz_target!(|data: &[u8]| {
    if std::fs::write(path(), data).is_err() {
        return;
    }
    let _ = Config::load(Some(path()), |_| None);
});
