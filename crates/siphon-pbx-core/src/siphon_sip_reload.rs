//! Asking a running siphon-sip to read its configuration file again, instead of restarting it.
//!
//! Since 1.15.0 siphon-sip serves `POST /admin/config/reload`. It reads the file it was started with,
//! validates it exactly as startup does, and answers per top-level section whether the section is
//! `unchanged`, was `applied` there and then, or has a change that takes effect only on a
//! `restart_required`, naming each such field by its dotted path. An invalid file is `422` with nothing
//! changed; a node started from a configuration string has no file and answers `501`.
//!
//! What 1.15.0 applies at runtime is short: `server.server_header` and `server.user_agent_header` (the
//! brand's SIP product) and, in `security`, `trusted_cidrs`, `rate_limit`, `scanner_block`,
//! `failed_auth_ban` and the parameters of an `apiban` block that was there at start. Everything else
//! is reported as needing a restart — `advertised_address` on purpose, since moving it under live calls
//! would change the address dialogs in progress were set up on — and keeps being reported on every
//! reload until the process restarts, because siphon-sip moves its running baseline only for what it
//! applied.
//!
//! This module reads the answer and decides from it; `siphon-pbx apply-telephony` does the restarting.
//! A restart is the fallback for everything this cannot prove was applied: a field named as needing
//! one, any answer but `200` and `422`, an answer this cannot read, or no answer at all. A `422` is the
//! one answer that must never be followed by a restart, because the file it refused is the file the
//! restarted process would read, and it would not start on it.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use serde::Deserialize;

use crate::https::{self, Limits, Request};

/// The route, as siphon-sip 1.15.0 registers it (`src/admin/mod.rs`): a `POST`, so behind the bearer
/// gate whatever `protect_reads` says.
pub const RELOAD_PATH: &str = "/admin/config/reload";

/// How long siphon-sip has to answer. The hop is loopback and a reload reads one small file; anything
/// slower is something wrong, and the fallback is a restart, not a longer wait.
const DEADLINE: Duration = Duration::from_secs(10);

/// The largest answer read. A report is one line per top-level section and a few dotted paths.
const MAX_ANSWER_BYTES: usize = 256 * 1024;

/// Where siphon-sip's admin API listens and the token it takes, as the rendered configuration says.
///
/// Read from the very file being applied rather than configured beside it, so the two cannot disagree.
/// That also makes a rotated admin token come out right: the running siphon-sip still holds the old
/// token, refuses the new one with `401`, and the restart that follows is what installs it.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminAccess {
    /// `http://127.0.0.1:9093`, no trailing slash.
    pub base_url: String,
    token: String,
}

/// The token is never printed.
impl std::fmt::Debug for AdminAccess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdminAccess")
            .field("base_url", &self.base_url)
            .field("token", &"(not shown)")
            .finish()
    }
}

#[derive(Deserialize)]
struct Rendered {
    admin: Option<RenderedAdmin>,
}

#[derive(Deserialize)]
struct RenderedAdmin {
    listen: Option<String>,
    auth: Option<RenderedAuth>,
}

#[derive(Deserialize)]
struct RenderedAuth {
    token: Option<String>,
}

/// The admin API's address and token from a rendered `siphon.yaml`.
///
/// A listener on every address (`0.0.0.0`, `::`) is reached on loopback of the same family, which is
/// where a process sharing its namespace finds it.
pub fn admin_access(rendered: &str) -> Result<AdminAccess, String> {
    let document: Rendered = serde_saphyr::from_str(rendered)
        .map_err(|error| format!("the configuration file is not YAML this can read: {error}"))?;
    let admin = document
        .admin
        .ok_or("the configuration file has no admin block, so siphon-sip serves no admin API")?;
    let listen = admin
        .listen
        .filter(|listen| !listen.trim().is_empty())
        .ok_or("the configuration file gives siphon-sip's admin API no listen address")?;
    let mut address: SocketAddr = listen.trim().parse().map_err(|error| {
        format!("siphon-sip's admin listen address {listen:?} is not an address and port: {error}")
    })?;
    if address.ip().is_unspecified() {
        address.set_ip(match address.ip() {
            IpAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
        });
    }
    let token = admin
        .auth
        .and_then(|auth| auth.token)
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty())
        .ok_or("the configuration file gives siphon-sip's admin API no token")?;
    Ok(AdminAccess {
        base_url: format!("http://{address}"),
        token,
    })
}

/// What became of one top-level section, in siphon-sip's words.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionStatus {
    Unchanged,
    Applied,
    RestartRequired,
}

/// One section's outcome. The same shape for every status.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SectionReport {
    pub status: SectionStatus,
    pub applied: Vec<String>,
    pub restart_required: Vec<String>,
}

/// The `200` answer. Every field siphon-sip 1.15.0 sends is required except `warnings`, so a report
/// missing one is unreadable, and an unreadable report is a restart rather than a guess.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ReloadReport {
    pub sections: BTreeMap<String, SectionReport>,
    pub applied: Vec<String>,
    pub restart_required: Vec<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// What the reload answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadAnswer {
    /// `200`: the file validated, and this is what became of it.
    Report(ReloadReport),
    /// `422`: the file did not read, parse or validate, and nothing changed.
    Invalid(String),
    /// Any other status, with siphon-sip's own reason.
    Refused { status: u16, reason: String },
    /// A `200` whose body this cannot read.
    Unreadable(String),
    /// Nothing answered.
    Unreachable(String),
}

/// What to do about the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Every change took effect; leave siphon-sip running. `applied` may be empty: a file rewritten
    /// with nothing siphon-sip compares as different, or one whose changes an earlier reload applied.
    Applied {
        applied: Vec<String>,
        warnings: Vec<String>,
    },
    /// Restart siphon-sip, for this reason.
    Restart { reason: String },
    /// The file is invalid: neither reload nor restart can take it.
    Invalid { reason: String },
}

/// Decide from what the reload answered.
pub fn verdict(answer: ReloadAnswer) -> Verdict {
    match answer {
        ReloadAnswer::Report(report) => {
            // Every place the report can name a field needing a restart, so a report that disagreed with
            // itself still errs towards the restart.
            let mut waiting: Vec<String> = report.restart_required.clone();
            for (name, section) in &report.sections {
                waiting.extend(section.restart_required.iter().cloned());
                if section.status == SectionStatus::RestartRequired
                    && section.restart_required.is_empty()
                {
                    waiting.push(name.clone());
                }
            }
            waiting.sort();
            waiting.dedup();
            if waiting.is_empty() {
                Verdict::Applied {
                    applied: report.applied,
                    warnings: report.warnings,
                }
            } else {
                Verdict::Restart {
                    reason: format!(
                        "siphon-sip applies these only on a restart: {}",
                        waiting.join(", ")
                    ),
                }
            }
        }
        ReloadAnswer::Invalid(reason) => Verdict::Invalid { reason },
        ReloadAnswer::Refused { status, reason } => Verdict::Restart {
            reason: format!("siphon-sip answered the reload {status}: {reason}"),
        },
        ReloadAnswer::Unreadable(reason) => Verdict::Restart {
            reason: format!("siphon-sip's answer to the reload is not one this can read: {reason}"),
        },
        ReloadAnswer::Unreachable(reason) => Verdict::Restart {
            reason: format!("siphon-sip's admin API could not be reached to reload: {reason}"),
        },
    }
}

/// Read an answer's status and body into a [`ReloadAnswer`].
pub fn read_answer(status: u16, body: &[u8]) -> ReloadAnswer {
    match status {
        200 => match serde_json::from_slice::<ReloadReport>(body) {
            Ok(report) => ReloadAnswer::Report(report),
            Err(error) => ReloadAnswer::Unreadable(error.to_string()),
        },
        422 => ReloadAnswer::Invalid(reason_in(body)),
        status => ReloadAnswer::Refused {
            status,
            reason: reason_in(body),
        },
    }
}

/// `error`, with `detail` after it, from an answer that is not a report.
fn reason_in(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Problem {
        error: Option<String>,
        detail: Option<String>,
    }
    match serde_json::from_slice::<Problem>(body) {
        Ok(Problem {
            error: Some(error),
            detail: Some(detail),
        }) => format!("{error} ({detail})"),
        Ok(Problem {
            error: Some(error),
            detail: None,
        }) => error,
        _ => "it gave no reason".to_owned(),
    }
}

/// Ask siphon-sip to reload, once. No retry: siphon-sip scores a refused admin token toward an
/// auto-ban, and the fallback for anything but a clean answer is a restart anyway.
pub async fn reload(access: &AdminAccess) -> ReloadAnswer {
    let url = format!("{}{RELOAD_PATH}", access.base_url);
    let request = match Request::post_empty(&url).and_then(|request| {
        request.secret_header("authorization", &format!("Bearer {}", access.token))
    }) {
        Ok(request) => request,
        Err(error) => return ReloadAnswer::Unreachable(error.to_string()),
    };
    match https::send(
        request,
        Limits {
            deadline: DEADLINE,
            max_response_bytes: MAX_ANSWER_BYTES,
        },
    )
    .await
    {
        Ok(response) => read_answer(response.status, &response.body),
        Err(error) => ReloadAnswer::Unreachable(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// siphon-sip 1.15.0's own example answer (`docs/cookbook/monitoring.md`), a field needing a restart
    /// beside one applied.
    const A_RESTART: &str = r#"{
      "sections": {
        "advertised_address": { "status": "restart_required", "applied": [], "restart_required": ["advertised_address"] },
        "listen": { "status": "unchanged", "applied": [], "restart_required": [] },
        "server": { "status": "applied", "applied": ["server.server_header"], "restart_required": [] }
      },
      "applied": ["server.server_header"],
      "restart_required": ["advertised_address"],
      "warnings": []
    }"#;

    /// The same answer with only the server header changed: what a new brand's SIP product produces.
    const ALL_APPLIED: &str = r#"{
      "sections": {
        "advertised_address": { "status": "unchanged", "applied": [], "restart_required": [] },
        "listen": { "status": "unchanged", "applied": [], "restart_required": [] },
        "server": { "status": "applied", "applied": ["server.server_header", "server.user_agent_header"], "restart_required": [] }
      },
      "applied": ["server.server_header", "server.user_agent_header"],
      "restart_required": [],
      "warnings": []
    }"#;

    fn verdict_of(status: u16, body: &str) -> Verdict {
        verdict(read_answer(status, body.as_bytes()))
    }

    #[test]
    fn a_report_where_everything_was_applied_leaves_siphon_sip_running() {
        assert_eq!(
            verdict_of(200, ALL_APPLIED),
            Verdict::Applied {
                applied: vec![
                    "server.server_header".to_owned(),
                    "server.user_agent_header".to_owned()
                ],
                warnings: vec![]
            }
        );
    }

    #[test]
    fn a_report_naming_a_field_that_needs_a_restart_restarts_and_says_which() {
        // The control for the one above: the same shape, one section different.
        let verdict = verdict_of(200, A_RESTART);
        assert!(
            matches!(&verdict, Verdict::Restart { reason } if reason.contains("advertised_address")),
            "{verdict:?}"
        );
    }

    #[test]
    fn a_section_marked_for_a_restart_restarts_even_when_the_lists_are_empty() {
        let disagreeing = r#"{"sections":{"b2bua":{"status":"restart_required","applied":[],"restart_required":[]}},
            "applied":[],"restart_required":[]}"#;
        let verdict = verdict_of(200, disagreeing);
        assert!(
            matches!(&verdict, Verdict::Restart { reason } if reason.contains("b2bua")),
            "{verdict:?}"
        );
        // Positive control: the same section unchanged is no restart.
        let unchanged = r#"{"sections":{"b2bua":{"status":"unchanged","applied":[],"restart_required":[]}},
            "applied":[],"restart_required":[]}"#;
        assert_eq!(
            verdict_of(200, unchanged),
            Verdict::Applied {
                applied: vec![],
                warnings: vec![]
            }
        );
    }

    #[test]
    fn a_changed_log_format_or_cdr_block_restarts_siphon_sip_and_a_changed_security_key_does_not() {
        // siphon-sip's reloader (v1.18.0, `server/config_reload.rs`) lists the fields it applies live in
        // `HOT_APPLIERS`: the server headers and `security.*`. `log` and `cdr` are in none, so a reload that
        // sees either changed reports the whole section as `restart_required`, as below.
        for section in ["log", "cdr"] {
            let report = format!(
                r#"{{"sections":{{"{section}":{{"status":"restart_required","applied":[],"restart_required":["{section}"]}}}},
                "applied":[],"restart_required":["{section}"]}}"#
            );
            let verdict = verdict_of(200, &report);
            assert!(
                matches!(&verdict, Verdict::Restart { reason } if reason.contains(section)),
                "{section}: {verdict:?}"
            );
        }
        // The positive control: a reloadable key in the same kind of report is applied, no restart.
        let security = r#"{"sections":{"security":{"status":"applied","applied":["security.trusted_cidrs"],"restart_required":[]}},
            "applied":["security.trusted_cidrs"],"restart_required":[]}"#;
        assert!(matches!(verdict_of(200, security), Verdict::Applied { .. }));
    }

    #[test]
    fn an_invalid_file_is_refused_and_never_a_restart() {
        let verdict = verdict_of(
            422,
            r#"{"error":"listen.udp: not an address","detail":"nothing was changed"}"#,
        );
        assert_eq!(
            verdict,
            Verdict::Invalid {
                reason: "listen.udp: not an address (nothing was changed)".to_owned()
            }
        );
    }

    #[test]
    fn any_other_status_falls_back_to_a_restart_with_siphon_sips_reason() {
        for (status, body) in [
            (401, r#"{"error":"unauthorized"}"#),
            (
                501,
                r#"{"error":"this node was not started from a config file, so there is nothing to reload"}"#,
            ),
            (500, ""),
            (404, ""),
        ] {
            let verdict = verdict_of(status, body);
            assert!(
                matches!(&verdict, Verdict::Restart { reason } if reason.contains(&status.to_string())),
                "{status}: {verdict:?}"
            );
        }
    }

    #[test]
    fn a_report_this_cannot_read_falls_back_to_a_restart() {
        for body in [
            "not json",
            r#"{"sections":{}}"#,
            r#"{"sections":{"server":{"status":"half_applied","applied":[],"restart_required":[]}},"applied":[],"restart_required":[]}"#,
        ] {
            let verdict = verdict_of(200, body);
            assert!(
                matches!(&verdict, Verdict::Restart { reason } if reason.contains("not one this can read")),
                "{body}: {verdict:?}"
            );
        }
    }

    #[test]
    fn no_answer_falls_back_to_a_restart() {
        let verdict = verdict(ReloadAnswer::Unreachable("connection refused".to_owned()));
        assert!(
            matches!(&verdict, Verdict::Restart { reason } if reason.contains("connection refused")),
            "{verdict:?}"
        );
    }

    #[test]
    fn the_admin_api_is_read_from_the_rendered_file() {
        let access = admin_access(
            "listen:\n  udp: [\"0.0.0.0:5060\"]\nadmin:\n  listen: 127.0.0.1:9093\n  auth:\n    token: s3cret\n    protect_reads: true\n",
        )
        .expect("the admin API");
        assert_eq!(access.base_url, "http://127.0.0.1:9093");
        assert_eq!(access.token, "s3cret");
        assert!(!format!("{access:?}").contains("s3cret"));
    }

    #[test]
    fn a_listener_on_every_address_is_reached_on_loopback() {
        let v4 =
            admin_access("admin:\n  listen: 0.0.0.0:9093\n  auth:\n    token: t\n").expect("v4");
        assert_eq!(v4.base_url, "http://127.0.0.1:9093");
        let v6 =
            admin_access("admin:\n  listen: \"[::]:9093\"\n  auth:\n    token: t\n").expect("v6");
        assert_eq!(v6.base_url, "http://[::1]:9093");
    }

    #[test]
    fn a_file_with_no_admin_api_or_no_token_is_an_error() {
        assert!(admin_access("listen: {}\n").is_err());
        assert!(admin_access("admin:\n  listen: 127.0.0.1:9093\n").is_err());
        assert!(
            admin_access("admin:\n  listen: 127.0.0.1:9093\n  auth:\n    token: \"\"\n").is_err()
        );
        assert!(admin_access("admin:\n  auth:\n    token: t\n").is_err());
        assert!(admin_access("admin:\n  listen: nowhere\n  auth:\n    token: t\n").is_err());
    }

    /// A stand-in for siphon-sip's admin API on a real socket, answering once.
    fn serving(status: u16, body: &'static str) -> (String, Arc<Mutex<String>>) {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let base_url = format!("http://{}", listener.local_addr().expect("its address"));
        let head: Arc<Mutex<String>> = Arc::default();
        let recorded = Arc::clone(&head);
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut bytes = Vec::new();
            let mut byte = [0u8; 1];
            while !bytes.ends_with(b"\r\n\r\n") {
                match stream.read(&mut byte) {
                    Ok(1) => bytes.push(byte[0]),
                    _ => break,
                }
            }
            *recorded.lock().expect("the head") = String::from_utf8_lossy(&bytes).into_owned();
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
            let _ = stream.flush();
        });
        (base_url, head)
    }

    #[tokio::test]
    async fn the_reload_is_a_post_to_the_route_with_the_bearer_token() {
        let (base_url, head) = serving(200, ALL_APPLIED);
        let access = AdminAccess {
            base_url,
            token: "s3cret".to_owned(),
        };
        let answer = reload(&access).await;
        assert!(matches!(answer, ReloadAnswer::Report(_)), "{answer:?}");
        let head = head.lock().expect("the head").clone();
        assert!(
            head.starts_with("POST /admin/config/reload HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("\r\nauthorization: bearer s3cret\r\n"),
            "{head}"
        );
    }

    #[tokio::test]
    async fn a_refused_file_comes_back_as_invalid_over_the_wire() {
        let (base_url, _) = serving(422, r#"{"error":"bad","detail":"nothing was changed"}"#);
        let access = AdminAccess {
            base_url,
            token: "t".to_owned(),
        };
        assert_eq!(
            reload(&access).await,
            ReloadAnswer::Invalid("bad (nothing was changed)".to_owned())
        );
    }

    #[tokio::test]
    async fn nothing_listening_is_unreachable() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("a port");
        let base_url = format!("http://{}", listener.local_addr().expect("its address"));
        drop(listener);
        let access = AdminAccess {
            base_url,
            token: "t".to_owned(),
        };
        assert!(matches!(
            reload(&access).await,
            ReloadAnswer::Unreachable(_)
        ));
    }
}
