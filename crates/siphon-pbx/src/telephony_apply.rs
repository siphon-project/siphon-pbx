//! `siphon-pbx apply-telephony <config dir>`: bring the running siphon-sip onto the configuration
//! init-telephony rendered when, and only when, that file is newer than the siphon-sip process: by a
//! reload where siphon-sip can take every change that way, and by a restart where it cannot.
//!
//! The compose stack used to get a restart from Compose itself (`depends_on: init-telephony: restart:
//! true`), which restarted siphon-sip whenever init-telephony's container was recreated: on every
//! deploy, since every deploy brings a new image, whether the file had changed or not. Each of those
//! restarts drops every registration siphon-sip holds in memory and every call in progress, for nothing.
//!
//! This decides from the two facts that matter instead: when the file was last written, and when the
//! siphon-sip process started. A process that started after the file was written has read it, and is
//! left alone. One that started before has not, and is first asked to read it again through
//! `POST /admin/config/reload` ([`siphon_pbx_core::siphon_sip_reload`]). When siphon-sip reports every
//! change applied, that is the end of it: no restart and no registration lost. The brand's SIP product
//! and the abuse controls' settings are of that kind.
//!
//! Otherwise (a change siphon-sip applies only on a restart, such as the advertised address, a listener
//! or the header policy; an answer that is not a clean report; or no answer at all) it is sent SIGTERM,
//! which is what `docker stop` sends: it de-registers its trunks, drains for its configured drain time
//! and exits, and its restart policy brings it back on the new file. Then this waits until a siphon-sip
//! that started after the file is running, so a readiness probe ordered after it sees the new process
//! and not the old one. The one answer that is neither is a refusal of the file itself: siphon-sip would
//! not start on it either, so that is an error, and the running siphon-sip is left as it is.
//!
//! A reload leaves the process older than the file, so a later run finds it stale again and asks again.
//! siphon-sip then reports nothing changed, which is a reload that does nothing, not a restart.
//!
//! To see siphon-sip's process and signal it, this shares a PID namespace with siphon-sip (one the pause
//! container holds, so siphon-sip exiting does not end the namespace and this with it), with every
//! capability dropped but `CAP_KILL`. To reach the admin API it shares siphon-sip's network namespace,
//! where that API listens on loopback, and reads the address and token from the file it applies. No
//! container socket.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use siphon_pbx_core::siphon_sip_reload::Verdict;

/// The name of siphon-sip's executable, as its image starts it (`/usr/local/bin/siphon`).
pub const SIPHON_SIP_EXECUTABLE: &str = "siphon";

/// What `/proc/<pid>/stat` counts a process's start time in, per second. `USER_HZ`, which the kernel fixes
/// at 100 in its user-space ABI on every architecture this image is built for. Checked against this
/// process's own start before it is relied on (see [`check_tick_rate`]).
const TICKS_PER_SECOND: u64 = 100;

/// How long a restarted siphon-sip may take to be running again: its drain (30 s by default), its
/// teardown of the calls the drain left (5 s), and its restart.
pub const RESTART_DEADLINE: Duration = Duration::from_secs(90);

/// How far this process's own computed start may be from now before the tick rate is not believed.
const SELF_CHECK_TOLERANCE: Duration = Duration::from_secs(30);

/// Whether the running siphon-sip has read the configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// It started after the file was last written, so it read this file.
    Current,
    /// It started before, so it is running on whatever the file said then.
    Stale,
}

/// Compare the file's last write with the process's start.
pub fn freshness(written: SystemTime, started: SystemTime) -> Freshness {
    if started >= written {
        Freshness::Current
    } else {
        Freshness::Stale
    }
}

/// The start time from a `/proc/<pid>/stat` line, in ticks since boot: its 22nd field. The second field
/// is the executable's name in parentheses and may itself hold spaces and parentheses, so the fields are
/// counted from the last `)`.
pub fn start_ticks(stat: &str) -> Result<u64, String> {
    let after_name = stat
        .rfind(')')
        .map(|index| &stat[index + 1..])
        .ok_or_else(|| format!("not a process status line: {stat:?}"))?;
    // After the name come the state (field 3) and onwards, so field 22 is the 20th from here.
    after_name
        .split_whitespace()
        .nth(19)
        .ok_or_else(|| format!("a process status line with no start time: {stat:?}"))?
        .parse()
        .map_err(|error| format!("a process start time that is not a number: {error}"))
}

/// The time since boot from `/proc/uptime` (its first field, in seconds with a fraction).
pub fn uptime(text: &str) -> Result<Duration, String> {
    let seconds = text
        .split_whitespace()
        .next()
        .ok_or_else(|| format!("an empty uptime: {text:?}"))?;
    let seconds: f64 = seconds
        .parse()
        .map_err(|error| format!("an uptime that is not a number ({seconds:?}): {error}"))?;
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(format!("an uptime that cannot be: {seconds}"));
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// When a process started, given its start in ticks since boot, the time since boot and the time now,
/// both read at one moment.
pub fn started_at(ticks: u64, since_boot: Duration, now: SystemTime) -> Result<SystemTime, String> {
    let booted = now
        .checked_sub(since_boot)
        .ok_or("the time since boot is longer than the clock has run")?;
    let after_boot = Duration::from_millis(ticks.saturating_mul(1000) / TICKS_PER_SECOND);
    booted
        .checked_add(after_boot)
        .ok_or_else(|| "a process start past the end of time".to_owned())
}

/// Refuse to decide anything when this process's own start, computed the same way, is not close to now:
/// the one assumption here that is not read off the system is the tick rate, and a wrong one would make
/// every start time wrong by the same factor.
pub fn check_tick_rate(own_start: SystemTime, now: SystemTime) -> Result<(), String> {
    let distance = match now.duration_since(own_start) {
        Ok(behind) => behind,
        Err(ahead) => ahead.duration(),
    };
    if distance > SELF_CHECK_TOLERANCE {
        return Err(format!(
            "this process appears to have started {distance:?} from now, so process start times cannot \
             be read on this system and whether siphon-sip has read its configuration cannot be told"
        ));
    }
    Ok(())
}

/// Whether a process's command line (`/proc/<pid>/cmdline`, arguments separated by NUL) is siphon-sip's.
pub fn is_siphon_sip(cmdline: &[u8]) -> bool {
    let program = cmdline.split(|byte| *byte == 0).next().unwrap_or_default();
    Path::new(std::str::from_utf8(program).unwrap_or_default())
        .file_name()
        .is_some_and(|name| name == SIPHON_SIP_EXECUTABLE)
}

/// The siphon-sip processes under `proc` (a `/proc`), by process id.
pub fn siphon_sip_processes(proc: &Path) -> Result<Vec<u32>, String> {
    let entries = std::fs::read_dir(proc)
        .map_err(|error| format!("cannot list {}: {error}", proc.display()))?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        // A process that ends between the listing and the read is simply not there any more.
        if let Ok(cmdline) = std::fs::read(entry.path().join("cmdline"))
            && is_siphon_sip(&cmdline)
        {
            found.push(pid);
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// Where to look: the file and the process table, and how to tell the time.
pub struct Sight {
    pub config_file: PathBuf,
    pub proc: PathBuf,
}

impl Sight {
    /// When the process `pid` started, or `None` if it has gone.
    fn started(&self, pid: u32) -> Result<Option<SystemTime>, String> {
        let stat = match std::fs::read_to_string(self.proc.join(pid.to_string()).join("stat")) {
            Ok(stat) => stat,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("cannot read process {pid}'s status: {error}")),
        };
        let since_boot = self.since_boot()?;
        let now = SystemTime::now();
        started_at(start_ticks(&stat)?, since_boot, now).map(Some)
    }

    fn since_boot(&self) -> Result<Duration, String> {
        let path = self.proc.join("uptime");
        uptime(
            &std::fs::read_to_string(&path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))?,
        )
    }

    fn written(&self) -> Result<SystemTime, String> {
        std::fs::metadata(&self.config_file)
            .and_then(|metadata| metadata.modified())
            .map_err(|error| {
                format!(
                    "cannot tell when {} was written (init-telephony renders it): {error}",
                    self.config_file.display()
                )
            })
    }

    /// The one running siphon-sip, if there is one.
    fn siphon_sip(&self) -> Result<Option<u32>, String> {
        match siphon_sip_processes(&self.proc)?.as_slice() {
            [] => Ok(None),
            [pid] => Ok(Some(*pid)),
            several => Err(format!(
                "more than one siphon-sip process is visible ({several:?}); this must share a process \
                 namespace with exactly one"
            )),
        }
    }
}

/// What became of the running siphon-sip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// None is running: whichever starts next reads the file as it is.
    NotRunning,
    /// It has read the file already, and was left alone.
    Current,
    /// It had not, read it again on being asked, and applied every change in it: left running.
    /// `applied` names what changed, and is empty when an earlier reload had applied it already.
    Reloaded {
        applied: Vec<String>,
        warnings: Vec<String>,
    },
    /// It could not take the file by a reload, for `reason`, so it was restarted, and one that has read
    /// the file is running now.
    Restarted { reason: String },
}

/// Check the running siphon-sip against the file. When it has not read it, `reload` asks it to and says
/// what to do about the answer; `signal` sends SIGTERM to a process id when that is a restart.
pub fn apply(
    sight: &Sight,
    reload: impl FnOnce() -> Verdict,
    signal: impl Fn(u32) -> Result<(), String>,
    deadline: Duration,
) -> Result<Outcome, String> {
    let own = sight
        .started(std::process::id())?
        .ok_or("this process cannot find itself in the process table")?;
    check_tick_rate(own, SystemTime::now())?;

    let written = sight.written()?;
    let Some(pid) = sight.siphon_sip()? else {
        return Ok(Outcome::NotRunning);
    };
    let Some(started) = sight.started(pid)? else {
        // It ended between being found and being read, so whichever comes back reads the file.
        return Ok(Outcome::NotRunning);
    };
    if freshness(written, started) == Freshness::Current {
        return Ok(Outcome::Current);
    }
    let reason = match reload() {
        Verdict::Applied { applied, warnings } => {
            return Ok(Outcome::Reloaded { applied, warnings });
        }
        // Never a restart: the restarted process would read the same file and not start on it.
        Verdict::Invalid { reason } => {
            return Err(format!(
                "siphon-sip refused {} as invalid, so it was neither reloaded nor restarted and runs on \
                 what it read before: {reason}",
                sight.config_file.display()
            ));
        }
        Verdict::Restart { reason } => reason,
    };
    signal(pid)?;
    let give_up = std::time::Instant::now() + deadline;
    loop {
        if let Some(pid) = sight.siphon_sip()?
            && let Some(started) = sight.started(pid)?
            && freshness(written, started) == Freshness::Current
        {
            return Ok(Outcome::Restarted { reason });
        }
        if std::time::Instant::now() >= give_up {
            return Err(format!(
                "siphon-sip was asked to restart onto its new configuration ({reason}) and no siphon-sip \
                 that has read it was running {deadline:?} later; check `docker compose logs siphon-sip`"
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// Send SIGTERM to `pid`. The standard library has no way to signal a process it did not start, and the
/// image's shell has `kill` built in, so it is asked to.
pub fn terminate(pid: u32) -> Result<(), String> {
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", "kill -TERM \"$1\"", "kill", &pid.to_string()])
        .status()
        .map_err(|error| format!("cannot run the shell to signal siphon-sip: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "siphon-sip (process {pid}) could not be signalled ({status}); this needs CAP_KILL and its \
             process namespace"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A `/proc` of our own making: an uptime, this process, and whichever siphon-sips a test puts there.
    struct FakeSystem {
        root: PathBuf,
        since_boot: Duration,
    }

    impl FakeSystem {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("siphon-pbx-apply-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("proc")).expect("scratch proc");
            std::fs::create_dir_all(root.join("config")).expect("scratch config");
            let system = Self {
                root,
                since_boot: Duration::from_secs(86_400),
            };
            std::fs::write(
                system.proc().join("uptime"),
                format!("{}.00 12345.67\n", system.since_boot.as_secs()),
            )
            .expect("uptime");
            // This process, started just now, which is what the tick rate is checked against.
            system.process(
                std::process::id(),
                "siphon-pbx\0apply-telephony\0",
                Duration::ZERO,
            );
            system
        }

        fn proc(&self) -> PathBuf {
            self.root.join("proc")
        }

        fn config_file(&self) -> PathBuf {
            self.root.join("config").join("siphon.yaml")
        }

        fn sight(&self) -> Sight {
            Sight {
                config_file: self.config_file(),
                proc: self.proc(),
            }
        }

        /// A process that started `age` ago, with that command line.
        fn process(&self, pid: u32, cmdline: &str, age: Duration) {
            let after_boot = self.since_boot - age;
            let ticks = after_boot.as_secs() * TICKS_PER_SECOND
                + u64::from(after_boot.subsec_millis()) * TICKS_PER_SECOND / 1000;
            let directory = self.proc().join(pid.to_string());
            std::fs::create_dir_all(&directory).expect("process directory");
            std::fs::write(directory.join("cmdline"), cmdline).expect("cmdline");
            // A name with a space and a parenthesis in it, as a real one may have.
            let fields_before_start = "S 1 1 1 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0";
            std::fs::write(
                directory.join("stat"),
                format!("{pid} (odd) name) {fields_before_start} {ticks} 1000 10 4096\n"),
            )
            .expect("stat");
        }

        fn end(&self, pid: u32) {
            std::fs::remove_dir_all(self.proc().join(pid.to_string())).expect("end the process");
        }

        /// The configuration file, last written `age` ago.
        fn written(&self, age: Duration) {
            std::fs::write(self.config_file(), "server: {}\n").expect("config");
            let file = std::fs::File::options()
                .write(true)
                .open(self.config_file())
                .expect("open config");
            file.set_modified(SystemTime::now() - age)
                .expect("set the write time");
        }
    }

    impl Drop for FakeSystem {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    const SIPHON_SIP: &str = "/usr/local/bin/siphon\0--config\0/etc/siphon/pbx/siphon.yaml\0";

    const RESTART_REASON: &str = "siphon-sip applies these only on a restart: b2bua";

    /// A reload whose answer names a field that needs a restart.
    fn needs_a_restart() -> Verdict {
        Verdict::Restart {
            reason: RESTART_REASON.to_owned(),
        }
    }

    #[test]
    fn a_siphon_sip_started_after_the_file_was_written_is_left_alone() {
        let system = FakeSystem::new("current");
        system.written(Duration::from_secs(600));
        system.process(40, SIPHON_SIP, Duration::from_secs(300));
        let signalled = RefCell::new(Vec::new());
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |pid| {
                signalled.borrow_mut().push(pid);
                Ok(())
            },
            Duration::from_secs(1),
        );
        assert_eq!(outcome, Ok(Outcome::Current));
        assert!(signalled.borrow().is_empty());
    }

    #[test]
    fn a_siphon_sip_started_before_the_file_was_written_is_restarted_onto_it() {
        // The other side of the test above, with only the order of the two moments swapped.
        let system = FakeSystem::new("stale");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let signalled = RefCell::new(Vec::new());
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |pid| {
                signalled.borrow_mut().push(pid);
                // What the restart policy does with a siphon-sip that exits: another one, started now.
                system.end(pid);
                system.process(41, SIPHON_SIP, Duration::ZERO);
                Ok(())
            },
            Duration::from_secs(5),
        );
        assert_eq!(
            outcome,
            Ok(Outcome::Restarted {
                reason: RESTART_REASON.to_owned()
            })
        );
        assert_eq!(*signalled.borrow(), vec![40]);
    }

    #[test]
    fn a_stale_siphon_sip_that_applies_every_change_on_reload_is_not_restarted() {
        // The test above with only the reload's answer changed: the same stale process, no signal.
        let system = FakeSystem::new("reloaded");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let signalled = RefCell::new(Vec::new());
        let asked = RefCell::new(0);
        let outcome = apply(
            &system.sight(),
            || {
                *asked.borrow_mut() += 1;
                Verdict::Applied {
                    applied: vec!["server.server_header".to_owned()],
                    warnings: vec![],
                }
            },
            |pid| {
                signalled.borrow_mut().push(pid);
                Ok(())
            },
            Duration::from_secs(1),
        );
        assert_eq!(
            outcome,
            Ok(Outcome::Reloaded {
                applied: vec!["server.server_header".to_owned()],
                warnings: vec![]
            })
        );
        assert_eq!(*asked.borrow(), 1);
        assert!(signalled.borrow().is_empty());
    }

    #[test]
    fn a_file_siphon_sip_refuses_as_invalid_is_an_error_and_never_a_restart() {
        let system = FakeSystem::new("invalid");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let signalled = RefCell::new(Vec::new());
        let outcome = apply(
            &system.sight(),
            || Verdict::Invalid {
                reason: "listen.udp: not an address (nothing was changed)".to_owned(),
            },
            |pid| {
                signalled.borrow_mut().push(pid);
                Ok(())
            },
            Duration::from_secs(1),
        );
        assert!(
            matches!(&outcome, Err(message) if message.contains("neither reloaded nor restarted")
                && message.contains("listen.udp: not an address")),
            "{outcome:?}"
        );
        assert!(signalled.borrow().is_empty());
    }

    #[test]
    fn a_siphon_sip_that_has_read_the_file_is_not_even_asked_to_reload() {
        let system = FakeSystem::new("not-asked");
        system.written(Duration::from_secs(600));
        system.process(40, SIPHON_SIP, Duration::from_secs(300));
        let asked = RefCell::new(0);
        let outcome = apply(
            &system.sight(),
            || {
                *asked.borrow_mut() += 1;
                needs_a_restart()
            },
            |_| Ok(()),
            Duration::from_secs(1),
        );
        assert_eq!(outcome, Ok(Outcome::Current));
        assert_eq!(*asked.borrow(), 0);
    }

    #[test]
    fn a_restart_that_never_brings_a_siphon_sip_back_is_an_error_not_a_success() {
        let system = FakeSystem::new("never-back");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |pid| {
                system.end(pid);
                Ok(())
            },
            Duration::from_millis(300),
        );
        assert!(
            matches!(&outcome, Err(message) if message.contains("no siphon-sip that has read it")),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_siphon_sip_still_draining_is_not_taken_for_the_restarted_one() {
        // It has not exited yet (it drains its calls first), so the old process is still the one in
        // sight: the wait goes on and ends at the deadline rather than calling it restarted.
        let system = FakeSystem::new("draining");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |_| Ok(()),
            Duration::from_millis(300),
        );
        assert!(
            matches!(&outcome, Err(message) if message.contains("no siphon-sip that has read it")),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_signal_that_cannot_be_sent_is_an_error() {
        let system = FakeSystem::new("refused");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |_| Err("operation not permitted".to_owned()),
            Duration::from_secs(1),
        );
        assert_eq!(outcome, Err("operation not permitted".to_owned()));
    }

    #[test]
    fn no_siphon_sip_running_needs_nothing_done() {
        let system = FakeSystem::new("none");
        system.written(Duration::from_secs(300));
        // The pause process that holds the namespace is not siphon-sip, nor is the media engine.
        system.process(1, "/pause\0", Duration::from_secs(900));
        system.process(
            7,
            "/usr/local/bin/siphon-rtp\0--control\0",
            Duration::from_secs(900),
        );
        assert_eq!(
            apply(
                &system.sight(),
                needs_a_restart,
                |_| Ok(()),
                Duration::from_secs(1)
            ),
            Ok(Outcome::NotRunning)
        );
    }

    #[test]
    fn two_siphon_sips_in_sight_are_refused_rather_than_guessed_between() {
        let system = FakeSystem::new("two");
        system.written(Duration::from_secs(300));
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        system.process(41, SIPHON_SIP, Duration::from_secs(600));
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |_| Ok(()),
            Duration::from_secs(1),
        );
        assert!(
            matches!(&outcome, Err(message) if message.contains("more than one")),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_missing_configuration_file_is_an_error() {
        let system = FakeSystem::new("no-file");
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |_| Ok(()),
            Duration::from_secs(1),
        );
        assert!(
            matches!(&outcome, Err(message) if message.contains("init-telephony renders it")),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_tick_rate_this_process_contradicts_stops_the_decision() {
        let system = FakeSystem::new("ticks");
        system.written(Duration::from_secs(300));
        // This process claims to have started an hour ago: start times are not being read right.
        system.process(
            std::process::id(),
            "siphon-pbx\0",
            Duration::from_secs(3600),
        );
        system.process(40, SIPHON_SIP, Duration::from_secs(600));
        let outcome = apply(
            &system.sight(),
            needs_a_restart,
            |_| Ok(()),
            Duration::from_secs(1),
        );
        assert!(
            matches!(&outcome, Err(message) if message.contains("cannot be read on this system")),
            "{outcome:?}"
        );
    }

    #[test]
    fn the_start_time_is_the_twenty_second_field_counted_past_the_name() {
        let stat = "40 (a) b (c) S 1 1 1 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";
        assert_eq!(start_ticks(stat), Ok(987_654));
        assert!(start_ticks("40 (siphon) S 1").is_err());
        assert!(start_ticks("no name here").is_err());
    }

    #[test]
    fn the_uptime_is_its_first_field() {
        assert_eq!(
            uptime("350735.47 234388.90\n"),
            Ok(Duration::from_secs_f64(350_735.47))
        );
        assert!(uptime("").is_err());
        assert!(uptime("-1 0").is_err());
    }

    #[test]
    fn siphon_sip_is_told_apart_by_its_executable_name() {
        assert!(is_siphon_sip(SIPHON_SIP.as_bytes()));
        assert!(is_siphon_sip(b"siphon\0"));
        assert!(!is_siphon_sip(b"/usr/local/bin/siphon-rtp\0--control\0"));
        assert!(!is_siphon_sip(
            b"siphon-pbx\0apply-telephony\0/siphon-sip\0"
        ));
        assert!(!is_siphon_sip(b"/pause\0"));
        assert!(!is_siphon_sip(b""));
    }

    #[test]
    fn a_start_and_a_write_at_the_same_moment_count_as_read() {
        let moment = SystemTime::now();
        assert_eq!(freshness(moment, moment), Freshness::Current);
        assert_eq!(
            freshness(moment, moment - Duration::from_millis(10)),
            Freshness::Stale
        );
    }
}
