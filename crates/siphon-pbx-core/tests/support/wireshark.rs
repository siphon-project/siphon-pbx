//! The preconditions every Wireshark-validated test shares: the decoder has to be there, and so does
//! any Lua dissector a test registers.
//!
//! **A missing decoder FAILS the test, it never skips it.** These tests exist because a round trip of our
//! own encoder proves nothing; a test that returns early when `tshark` is absent reports `ok` for a check
//! it did not make, and nothing in `cargo test`'s output (without `--nocapture`) tells the two apart. That
//! is how these tests ran vacuously on CI. There is deliberately no environment variable to switch this
//! off: a developer without Wireshark installs it, as the failure message says how.
//!
//! Shared between crates by `#[path]`, so there is one copy of the rule rather than one per test file.

use std::path::{Path, PathBuf};
use std::process::Command;

/// How to get the tools, named in every failure so the reader does not have to go looking.
///
/// The preseed answers the "should non-superusers capture packets" prompt, which otherwise stops a
/// non-interactive install. `text2pcap` ships in `wireshark-common`, which `tshark` depends on.
pub const INSTALL: &str = "install it with: echo 'wireshark-common wireshark-common/install-setuid \
     boolean false' | sudo debconf-set-selections; sudo DEBIAN_FRONTEND=noninteractive apt-get install \
     -y tshark (text2pcap comes with it, in wireshark-common)";

/// Panic, naming the tool and how to install it, unless `tool --version` runs and succeeds.
pub fn require(tool: &str) {
    match Command::new(tool).arg("--version").output() {
        Ok(output) if output.status.success() => {}
        Ok(output) => panic!(
            "`{tool} --version` exited {}, so the independent decode cannot run and this test does not \
             pass without it; {INSTALL}. stderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ),
        Err(error) => panic!(
            "`{tool}` is not runnable ({error}), so the independent decode cannot run and this test does \
             not pass without it; {INSTALL}"
        ),
    }
}

/// Panic unless both `text2pcap` and `tshark` are runnable.
pub fn require_decoder() {
    require("text2pcap");
    require("tshark");
}

/// The uid and gid `tshark` runs as when a test that needs Lua runs as root: `nobody`.
const UNPRIVILEGED: &str = "65534";

fn running_as_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|output| String::from_utf8_lossy(&output.stdout).trim() == "0")
}

/// A `tshark` command that will load a `-X lua_script:`, whoever runs the test.
///
/// tshark loads no command-line Lua when it starts with special privileges, and says nothing about it.
/// `epan/wslua/init_wslua.c` (same in 4.2.2 and 4.6.4) wraps the `lua_script` loop in
/// `if (!started_with_special_privs() || run_anyway)`, and `run_anyway` comes only from a
/// `run_user_scripts_when_superuser` Lua global. 4.2.2 as packaged ships no `init.lua` to set it. CI runs
/// jobs as root, so there tshark runs as `nobody` through `setpriv` (util-linux), and Wireshark's guard
/// stays as written. Whatever tshark reads must then be readable by `nobody`, see `share`.
// Only the dialog-info test registers a Lua dissector, so the diversion test leaves these unused.
#[allow(dead_code)]
pub fn tshark_with_lua() -> Command {
    if running_as_root() {
        let mut command = Command::new("setpriv");
        command
            .args([
                "--reuid",
                UNPRIVILEGED,
                "--regid",
                UNPRIVILEGED,
                "--clear-groups",
            ])
            .args(["--", "tshark"])
            // Root's HOME is not nobody's to read; somewhere it can, so tshark does not complain about it.
            .env("HOME", std::env::temp_dir());
        command
    } else {
        Command::new("tshark")
    }
}

/// Make `path` readable by anyone (a directory also traversable), so a `tshark` that dropped to
/// `nobody` can open it whatever the umask was.
#[allow(dead_code)]
pub fn share(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if path.is_dir() { 0o755 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .unwrap_or_else(|error| panic!("cannot make {} readable: {error}", path.display()));
}

/// The path to hand `tshark_with_lua` for `script`: always a copy inside `directory`, which the test
/// makes under the system temp directory and removes afterwards.
///
/// Ubuntu's AppArmor profile for `tshark` lets it read tmp and a few system paths, and nothing else, so
/// it cannot open a Lua script in the checkout (on a hosted runner, or inside a worktree): the kernel
/// denies the open, tshark exits 0 and loads nothing. As root the copy also has to be readable by
/// `nobody`, see `share`.
#[allow(dead_code)]
pub fn script_for_tshark(script: &Path, directory: &Path) -> PathBuf {
    let name = script
        .file_name()
        .unwrap_or_else(|| panic!("{} names no file", script.display()));
    let copy = directory.join(name);
    std::fs::copy(script, &copy)
        .unwrap_or_else(|error| panic!("cannot copy {} for tshark: {error}", script.display()));
    share(directory);
    share(&copy);
    copy
}

/// Run `command`, failing with what was missing if it could not start at all.
#[allow(dead_code)]
pub fn output(command: &mut Command) -> std::process::Output {
    command.output().unwrap_or_else(|error| {
        let program = command.get_program().to_string_lossy().into_owned();
        if program == "setpriv" {
            panic!(
                "this test runs as root, where tshark loads no Lua script, so it runs tshark as nobody \
                 through `setpriv`, which is not runnable ({error}); install util-linux"
            )
        }
        panic!("`{program}` is not runnable ({error}); {INSTALL}")
    })
}

/// Panic unless `tshark`, given `script`, dissects `capture` into at least one `field`.
///
/// `capture` is a probe the caller knows needs the script, so an empty field means the script did not
/// take effect. The test then stops with tshark's own words instead of failing later on an empty string
/// with a message about the encoder. The dissection itself is the probe because nothing cheaper works
/// on every version: tshark exits 0 when it cannot load a script (it says so only on stderr), and
/// `-G decodes` cannot see a script on 4.2, where `-G` must come first and a `-X` after it is not
/// loaded. Checked on 4.2.2 and 4.6.4, against a control capture dissected without the script.
#[allow(dead_code)]
pub fn require_lua_dissects(script: &Path, capture: &Path, field: &str) {
    if let Err(error) = std::fs::File::open(script) {
        panic!(
            "the Lua dissector {} cannot be opened by this test ({error}), so tshark would dissect nothing",
            script.display()
        );
    }
    let read = output(
        tshark_with_lua()
            .arg("-r")
            .arg(capture)
            .arg("-X")
            .arg(format!("lua_script:{}", script.display()))
            .args(["-T", "fields", "-e", field]),
    );
    let stderr = String::from_utf8_lossy(&read.stderr);
    let printed = if stderr.trim().is_empty() {
        "nothing on stderr".to_owned()
    } else {
        format!("on stderr: {}", stderr.trim_end())
    };
    assert!(
        read.status.success() && !String::from_utf8_lossy(&read.stdout).trim().is_empty(),
        "tshark given the Lua dissector {} read no `{field}` from a probe capture that needs it (tshark \
         {}), so the script was not loaded or registered nothing, and every field this test reads would \
         come back empty. tshark printed {printed}",
        script.display(),
        read.status
    );
}
