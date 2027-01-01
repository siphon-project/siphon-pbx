//! siphon-pbx.
//!
//! ```text
//! siphon-pbx [--config <file>]               run the server (API and UI)
//! siphon-pbx init-secrets [--key-owner <uid>] <dir>
//!                                            create the secrets a compose stack needs, if missing
//! siphon-pbx init-telephony <secrets> <dir>  write siphon-sip's configuration for the telephony stack
//! siphon-pbx apply-telephony <dir>           reload siphon-sip, or restart it where a reload cannot
//!                                            take the change, if it started before <dir>/siphon.yaml
//!                                            was written
//! siphon-pbx init-proxy <dir>                write the TLS proxy's Caddyfile into <dir>
//! siphon-pbx proxy apply <dir>               load a fresh render into the running TLS proxy
//! siphon-pbx proxy reset --as <operator email>
//!                                            remove the deployment's address rules and rate limit
//!                                            and load the render without them into the TLS proxy
//! siphon-pbx probe [--wait <secs>] <url>...  wait until every http URL answers 200
//! siphon-pbx reset-password --operator <email>
//! siphon-pbx reset-password --organisation <hostname> <email>
//!                                            reset a forgotten password and end the account's sessions
//! siphon-pbx reset-sign-in-methods --organisation <hostname> --as <operator email>
//!                                            allow every way in again for an organisation that allows
//!                                            its identity provider only, which is down
//! siphon-pbx operator reset-second-factor (--operator <email> | --organisation <hostname> <email>)
//!                                            --as <operator email>
//!                                            remove an account's second factor and passkeys and end its
//!                                            sessions, for one that lost its device
//! siphon-pbx brand apply <dir> --as <operator email> [--check]
//!                                            apply the deployment's brand from <dir>/brand.yaml
//! siphon-pbx voice-bot apply <dir> --as <operator email> [--check]
//!                                            set the voice bot the deployment provides from
//!                                            <dir>/voice-bot.yaml
//! siphon-pbx announcement-endpoint apply <dir> --as <operator email> [--check]
//!                                            set the announcement endpoint the deployment provides
//!                                            from <dir>/announcement-endpoint.yaml
//! siphon-pbx recording-delivery apply <dir> --as <operator email> [--check]
//!                                            set the receiver of every organisation's recorded
//!                                            calls from <dir>/recording-delivery.yaml
//! siphon-pbx cdr-delivery apply <dir> --as <operator email> [--check]
//!                                            set the receiver of every organisation's call detail
//!                                            records from <dir>/cdr-delivery.yaml
//! siphon-pbx retention apply <dir> --as <operator email> [--check]
//!                                            set how long each kind of data is kept from
//!                                            <dir>/retention.yaml, the whole policy
//! siphon-pbx operator create --email <address> [--name <name>]
//!                                            create an operator with no password, to own tokens
//! siphon-pbx operator-token issue --as <operator email> --scope <scope> [--scope ...]
//!                                 [--expires <days>] [--name <name>] --out <file>
//!                                            issue an operator token, written to <file> only
//! siphon-pbx --version
//! ```
//!
//! On start it reads the master key when one is configured, waits for Postgres, applies migrations
//! (waiting, rather than breaking an older release still running next to it during a rolling
//! upgrade), registers itself in the instance registry and serves. Until the first operator exists
//! it prints a one-time link to create one, at the operator address. When siphon-sip's control plane
//! is configured it also takes the calls siphon-sip hands over.

mod announcement_endpoint;
mod apply_security;
mod brand;
mod capture;
mod cdr_delivery;
mod fax_rasteriser;
mod geo;
mod init_database;
mod log_ring;
mod logging;
mod one_shot;
mod operator_create;
mod operator_token;
mod probe;
mod proxy;
mod recording_delivery;
mod recording_retention;
mod require_second_factor;
mod reset;
mod reset_second_factor;
mod reset_sign_in;
mod retention;
mod secrets;
mod telephony;
mod telephony_apply;
mod voice_bot;
mod web_call_sweep;

/// The volume the media engine writes recordings onto and this process reads them from.
///
/// One definition, because two halves of this process need it — the call-taking half, which imports a
/// finished recording, and the retention sweep, which clears the ones no import came back for — and two
/// copies of the default is how they come to point at different directories.
fn recordings_directory() -> std::path::PathBuf {
    std::env::var_os("SIPHON_PBX_RECORDINGS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/recordings".into())
}

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use siphon_pbx_api::{AppState, ClusterBusyView, Metrics, SetupGate};
use siphon_pbx_control::actor::Services;
use siphon_pbx_control::clock::SystemClock;
use siphon_pbx_control::history::DatabaseHistory;
use siphon_pbx_control::prompts::DatabasePrompts;
use siphon_pbx_control::resolve::DatabaseResolver;
use siphon_pbx_control::supervisor::{self, Settings};
use siphon_pbx_core::config::{Config, environment};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::live_calls::LiveCalls;
use siphon_pbx_core::migrate::{MIGRATIONS, MigrationError, latest_version, migrate};
use siphon_pbx_core::{
    branding, database_roles, hostnames, instances, leader, message_waiting, operators, password,
    siphon_sip_reload, siprec, system, trunk_hosts, trunk_ownership, trunks, voicemail_email,
};
use tokio::sync::watch;
use tracing_subscriber::EnvFilter;

const RELEASE: &str = env!("CARGO_PKG_VERSION");
/// How long to keep trying to reach Postgres at start: a minute.
const DATABASE_ATTEMPTS: u32 = 30;
/// How often to retry a migration that an older running release is in the way of.
const MIGRATION_RETRY: Duration = Duration::from_secs(10);

const USAGE: &str = "\
usage:
  siphon-pbx [--config <file>]               run the server
  siphon-pbx init-secrets [--key-owner <uid>] <dir>
                                             create the compose stack's secrets in <dir> if missing,
                                             the master key owned by <uid> (default 10001)
  siphon-pbx init-telephony <secrets> <dir>  write siphon-sip's siphon.yaml into <dir>
  siphon-pbx init-database                   as SIPHON_PBX_DATABASE_ADMIN_URL's role, set up the roles
                                             and grants siphon-pbx needs, so it can start as the
                                             SIPHON_PBX_DATABASE_URL role without CREATEROLE; reads the
                                             server's configuration and SIPHON_PBX_SIP_AUTH_PASSWORD_FILE
  siphon-pbx apply-telephony <dir>           if the siphon-sip in this process namespace started
                                             before <dir>/siphon.yaml was written, ask it to reload
                                             the file, and restart it (waiting until one that has
                                             read it is running) where a reload cannot take it
  siphon-pbx init-proxy <dir>                make <dir> the TLS proxy's volume (root and the proxy
                                             group, setgid) and write its Caddyfile there, with the
                                             deployment's address rules read from the database; reads
                                             the server's configuration
  siphon-pbx proxy apply <dir>               render the TLS proxy's Caddyfile from the stored address
                                             rules, load it into the Caddy whose admin socket is
                                             <dir>/admin.sock, and once Caddy has taken it write it to
                                             <dir>/Caddyfile; a render Caddy refuses changes nothing;
                                             reads the server's configuration
  siphon-pbx proxy reset --as <operator email>
                                             remove every one of the deployment's address rules and
                                             its rate limit, for an operator they now shut out of the
                                             console, recorded
                                             against that operator, and load the render without them
                                             into the proxy in SIPHON_PBX_PROXY_DIR; reads the
                                             server's configuration
  siphon-pbx fax-rasteriser serve --socket <path>
                                             draw PDFs into fax pages for siphon-pbx, on a Unix socket
  siphon-pbx probe [--wait <secs>] <url>...  wait until every http://<ip>:<port>/ URL answers 200
  siphon-pbx reset-password --operator <email>
  siphon-pbx reset-password --organisation <hostname> <email>
                                             give a forgotten password up for a new one, shown once,
                                             and end the account's sessions; reads the server's
                                             configuration
  siphon-pbx reset-sign-in-methods --organisation <hostname> --as <operator email>
                                             for an organisation that allows its identity provider only
                                             while the provider is down, allow every way in again
                                             (passwords and passkeys work once more); changes that one
                                             setting only, recorded against that operator; reads the
                                             server's configuration
  siphon-pbx brand apply <dir> --as <operator email> [--check]
                                             apply the deployment's brand from <dir>/brand.yaml and
                                             the files it names, recorded against that operator;
                                             --check writes nothing and says what would change;
                                             reads the server's configuration
  siphon-pbx voice-bot apply <dir> --as <operator email> [--check]
                                             set the voice bot the deployment provides for every
                                             organisation from <dir>/voice-bot.yaml, its secret read
                                             from the file that names, recorded against that
                                             operator; --check writes nothing and says what would
                                             change; reads the server's configuration and master key
  siphon-pbx announcement-endpoint apply <dir> --as <operator email> [--check]
                                             set the announcement endpoint the deployment provides for
                                             every organisation from <dir>/announcement-endpoint.yaml,
                                             its signing secret read from the file that names, recorded
                                             against that operator; --check writes nothing and says what
                                             would change; reads the server's configuration and master key
  siphon-pbx recording-delivery apply <dir> --as <operator email> [--check]
                                             set the receiver every organisation's recorded calls are
                                             sent to from <dir>/recording-delivery.yaml, its token and
                                             signing secret read from the files that names, recorded
                                             against that operator; --check writes nothing and says
                                             what would change; reads the server's configuration and
                                             master key
  siphon-pbx cdr-delivery apply <dir> --as <operator email> [--check]
                                             set the receiver every organisation's call detail records
                                             are sent to from <dir>/cdr-delivery.yaml, its token and
                                             signing secret read from the files that names, recorded
                                             against that operator; --check writes nothing and says
                                             what would change; reads the server's configuration and
                                             master key
  siphon-pbx retention apply <dir> --as <operator email> [--check]
                                             set how long each kind of data is kept from
                                             <dir>/retention.yaml, which is the whole policy: a kind it
                                             does not list has its rule removed; recorded against that
                                             operator; --check writes nothing and says what would
                                             change; reads the server's configuration
  siphon-pbx operator reset-second-factor (--operator <email> | --organisation <hostname> <email>)
                                             --as <operator email>
                                             remove the account's authenticator app, recovery codes and
                                             passkeys and end its sessions, recorded against the
                                             operator --as names; where a second factor is required,
                                             the account signs in and enrols again; reads the server's
                                             configuration
  siphon-pbx operator create --email <address> [--name <name>]
                                             create an operator with no password, for a deployment
                                             without a console (SIPHON_PBX_SINGLE_ORGANISATION) or one
                                             a playbook provisions; it owns operator tokens and cannot
                                             sign in until reset-password gives it a password; one that
                                             exists is left as it is; recorded in the audit log; reads
                                             the server's configuration
  siphon-pbx operator-token issue --as <operator email> --scope <scope> [--scope ...]
                                  [--expires <days>] [--name <name>] --out <file>
                                             issue an operator token acting as that operator, with
                                             those scopes (organisations:read, organisations:write,
                                             voice-bot:write, trunks:read, trunks:write,
                                             trunks:secrets, extensions:read, extensions:write,
                                             extensions:credentials, numbers:read, numbers:write,
                                             flows:write), and write it to <file>, made new with
                                             mode 0600; an existing file is refused, and the token is
                                             never printed; reads the server's configuration
  siphon-pbx geo clear --as <operator email>
                                             remove every one of the deployment's country and network
                                             rules, for an operator they now refuse, recorded against
                                             that operator; reads the server's configuration
  siphon-pbx --version

The configuration file is optional (YAML); SIPHON_PBX_CONFIG names one too. Environment variables
override it: SIPHON_PBX_LISTEN, SIPHON_PBX_PUBLIC_URL, SIPHON_PBX_DATABASE_URL,
SIPHON_PBX_DATABASE_PASSWORD_FILE, SIPHON_PBX_MASTER_KEY_FILE, and for live calls
SIPHON_PBX_CONTROL_URL, SIPHON_PBX_CONTROL_APP and SIPHON_PBX_CONTROL_TOKEN_FILE. Logging follows
RUST_LOG (default: info). init-telephony reads SIPHON_PBX_SIP_ADDRESS, the address phones and trunks
reach this machine at.";

#[derive(Debug)]
enum Command {
    Serve { config: Option<PathBuf> },
    InitSecrets { directory: PathBuf, key_owner: u32 },
    InitTelephony { secrets: PathBuf, config: PathBuf },
    InitDatabase,
    ApplyTelephony { config: PathBuf },
    InitProxy { directory: PathBuf },
    ProxyApply { directory: PathBuf },
    ProxyReset { operator: String },
    Probe { wait: Duration, urls: Vec<String> },
    ResetPassword(reset::Account),
    ResetSignInMethods(reset_sign_in::Reset),
    BrandApply(brand::Apply),
    VoiceBotApply(voice_bot::Apply),
    AnnouncementEndpointApply(announcement_endpoint::Apply),
    RecordingDeliveryApply(recording_delivery::Apply),
    CdrDeliveryApply(cdr_delivery::Apply),
    RetentionApply(retention::Apply),
    OperatorCreate(operator_create::Create),
    OperatorResetSecondFactor(reset_second_factor::Reset),
    OperatorTokenIssue(operator_token::Issue),
    GeoClear { operator: String },
    FaxRasteriser { socket: PathBuf },
    Version,
    Help,
}

fn parse(arguments: &[String]) -> Result<Command, String> {
    match arguments {
        [] => Ok(Command::Serve { config: None }),
        [flag, path] if flag == "--config" => Ok(Command::Serve {
            config: Some(PathBuf::from(path)),
        }),
        [command, directory] if command == "init-secrets" && !directory.starts_with('-') => {
            Ok(Command::InitSecrets {
                directory: PathBuf::from(directory),
                key_owner: secrets::DEFAULT_KEY_OWNER,
            })
        }
        [command, flag, owner, directory] if command == "init-secrets" && flag == "--key-owner" => {
            Ok(Command::InitSecrets {
                directory: PathBuf::from(directory),
                key_owner: owner
                    .parse()
                    .map_err(|_| format!("--key-owner takes a numeric uid, not {owner:?}"))?,
            })
        }
        [command, secrets, config] if command == "init-telephony" => Ok(Command::InitTelephony {
            secrets: PathBuf::from(secrets),
            config: PathBuf::from(config),
        }),
        [command] if command == "init-database" => Ok(Command::InitDatabase),
        [command, config] if command == "apply-telephony" && !config.starts_with('-') => {
            Ok(Command::ApplyTelephony {
                config: PathBuf::from(config),
            })
        }
        [command, directory] if command == "init-proxy" && !directory.starts_with('-') => {
            Ok(Command::InitProxy {
                directory: PathBuf::from(directory),
            })
        }
        [command, subcommand, directory]
            if command == "proxy" && subcommand == "apply" && !directory.starts_with('-') =>
        {
            Ok(Command::ProxyApply {
                directory: PathBuf::from(directory),
            })
        }
        [command, subcommand, rest @ ..] if command == "proxy" && subcommand == "reset" => {
            Ok(Command::ProxyReset {
                operator: proxy::parse_reset(rest)?,
            })
        }
        [command, rest @ ..] if command == "probe" => {
            let (wait, urls) = match rest {
                [flag, seconds, urls @ ..] if flag == "--wait" => (
                    seconds
                        .parse()
                        .map(Duration::from_secs)
                        .map_err(|_| format!("--wait takes whole seconds, not {seconds:?}"))?,
                    urls,
                ),
                urls => (probe::DEFAULT_WAIT, urls),
            };
            if urls.is_empty() {
                return Err("probe needs at least one URL".to_owned());
            }
            Ok(Command::Probe {
                wait,
                urls: urls.to_vec(),
            })
        }
        [command, flag, email]
            if command == "reset-password" && flag == "--operator" && !email.starts_with('-') =>
        {
            Ok(Command::ResetPassword(reset::Account::Operator {
                email: email.clone(),
            }))
        }
        [command, flag, hostname, email]
            if command == "reset-password"
                && flag == "--organisation"
                && !email.starts_with('-') =>
        {
            Ok(Command::ResetPassword(reset::Account::User {
                hostname: hostnames::Hostname::parse(hostname).map_err(|error| {
                    format!("--organisation takes one of the organisation's hostnames: {error}")
                })?,
                email: email.clone(),
            }))
        }
        [command, rest @ ..] if command == "reset-sign-in-methods" => {
            Ok(Command::ResetSignInMethods(reset_sign_in::parse(rest)?))
        }
        [command, subcommand, rest @ ..] if command == "brand" && subcommand == "apply" => {
            Ok(Command::BrandApply(brand::parse_apply(rest)?))
        }
        [command, subcommand, rest @ ..] if command == "voice-bot" && subcommand == "apply" => {
            Ok(Command::VoiceBotApply(voice_bot::parse_apply(rest)?))
        }
        [command, subcommand, rest @ ..]
            if command == "announcement-endpoint" && subcommand == "apply" =>
        {
            Ok(Command::AnnouncementEndpointApply(
                announcement_endpoint::parse_apply(rest)?,
            ))
        }
        [command, subcommand, rest @ ..]
            if command == "recording-delivery" && subcommand == "apply" =>
        {
            Ok(Command::RecordingDeliveryApply(
                recording_delivery::parse_apply(rest)?,
            ))
        }
        [command, subcommand, rest @ ..] if command == "cdr-delivery" && subcommand == "apply" => {
            Ok(Command::CdrDeliveryApply(cdr_delivery::parse_apply(rest)?))
        }
        [command, subcommand, rest @ ..] if command == "retention" && subcommand == "apply" => {
            Ok(Command::RetentionApply(retention::parse_apply(rest)?))
        }
        [command, subcommand, rest @ ..] if command == "geo" && subcommand == "clear" => {
            Ok(Command::GeoClear {
                operator: geo::parse_clear(rest)?,
            })
        }
        [command, subcommand, rest @ ..] if command == "operator" && subcommand == "create" => Ok(
            Command::OperatorCreate(operator_create::parse_create(rest)?),
        ),
        [command, subcommand, rest @ ..]
            if command == "operator" && subcommand == "reset-second-factor" =>
        {
            Ok(Command::OperatorResetSecondFactor(
                reset_second_factor::parse(rest)?,
            ))
        }
        [command, subcommand, rest @ ..]
            if command == "operator-token" && subcommand == "issue" =>
        {
            Ok(Command::OperatorTokenIssue(operator_token::parse_issue(
                rest,
            )?))
        }
        [command, serve, flag, socket]
            if command == "fax-rasteriser" && serve == "serve" && flag == "--socket" =>
        {
            Ok(Command::FaxRasteriser {
                socket: PathBuf::from(socket),
            })
        }
        [flag] if flag == "--version" || flag == "-V" => Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => Ok(Command::Help),
        _ => Err(format!("unrecognised arguments: {}", arguments.join(" "))),
    }
}

/// Run an `apply` command to completion and print what it says, the last line being the one a playbook
/// reads; or print why it refused, and fail.
fn print_lines(
    command: impl std::future::Future<Output = Result<Vec<String>, String>>,
) -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("cannot start the async runtime: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(command) {
        Ok(lines) => {
            for line in lines {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let command = match parse(&arguments) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match command {
        Command::Version => {
            println!("siphon-pbx {RELEASE}");
            ExitCode::SUCCESS
        }
        Command::Help => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        Command::InitSecrets {
            directory,
            key_owner,
        } => match secrets::init(&directory, key_owner).and_then(|created| {
            let present = std::env::var(secrets::TLS_PROXY_LAYER_VARIABLE)
                .is_ok_and(|value| !value.trim().is_empty());
            secrets::mark_tls_proxy_layer(&directory, present).map(|()| created)
        }) {
            Ok(created) => {
                for name in created {
                    println!("created {}", directory.join(name).display());
                }
                ExitCode::SUCCESS
            }
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
        Command::InitTelephony { secrets, config } => {
            let address = std::env::var("SIPHON_PBX_SIP_ADDRESS").unwrap_or_default();
            // Reading the trunk networks and the brand is best-effort: it must never stop the base
            // configuration from rendering. On a fresh database neither table exists yet (this runs
            // before migrations), and the database may be unreachable; either way, render no trunk
            // networks and the stock SIP product.
            let stored = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime.block_on(stored_rendering_inputs()),
                Err(error) => {
                    eprintln!(
                        "cannot start a runtime to read the trunk networks and the brand, so the abuse \
                         controls will not exempt the carriers and siphon-sip is rendered with the stock \
                         SIP product: {error}"
                    );
                    StoredRenderingInputs::default()
                }
            };
            // Which networks may name a phone's real address on the proxy's hop. Not best-effort: a
            // wrong or missing answer here is a TLS listener that refuses the proxy, so no phone
            // registers at all.
            let proxy_cidrs = match telephony::sip_tls_proxy_cidrs(&secrets) {
                Ok(cidrs) => cidrs,
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::FAILURE;
                }
            };
            // The S-CSCFs that hand calls over on ISC are exempt from the abuse controls for the reason a
            // carrier is: a peer that never presents a digest can never clear a score, so any signal
            // against it would build until it was banned and every IMS call stopped. Read from the
            // process configuration, not the database, so it renders whatever the database's state.
            let mut exempt_networks = stored.trunk_networks;
            // The same sources also make this PBX an IMS application server, whose responses back to the
            // S-CSCF must keep the IMS headers (`siphon_sip::Telephony::isc_application_server`). The node
            // id comes from the same configuration `serve` reads, so the identity siphon-sip claims to the
            // media engine is the node siphon-pbx registers as. And the same configuration says whether
            // this deployment is a Microsoft Teams SBC, whose listener, certificate and trusted networks are
            // rendered from it.
            let (isc_application_server, node_id, teams, whatsapp, arnacon, cluster_address, redis) =
                match Config::load(
                    std::env::var_os("SIPHON_PBX_CONFIG")
                        .map(PathBuf::from)
                        .as_deref(),
                    |name| std::env::var(name).ok(),
                ) {
                    Ok(loaded) => {
                        let s_cscfs = loaded.isc.trusted_networks();
                        exempt_networks.extend(s_cscfs.iter().map(ToString::to_string));
                        // The other siphon-pbx nodes, for the same reason again: a node's hop carries a
                        // signature, never a digest, so its source could never clear a score.
                        for network in loaded.cluster_networks() {
                            let network = network.to_string();
                            if !exempt_networks.contains(&network) {
                                exempt_networks.push(network);
                            }
                        }
                        (
                            !s_cscfs.is_empty(),
                            loaded.node_id,
                            loaded.teams,
                            loaded.whatsapp,
                            loaded.arnacon,
                            loaded.cluster_address,
                            loaded.redis,
                        )
                    }
                    Err(error) => {
                        eprintln!(
                            "cannot load the configuration to read the S-CSCF sources, the node id, the Teams SBC, WhatsApp and the registrar's Redis: {error}"
                        );
                        return ExitCode::FAILURE;
                    }
                };
            let log_shipping = match telephony::LogShipping::from_environment() {
                Ok(log_shipping) => log_shipping,
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::FAILURE;
                }
            };
            let kernel_firewall = match telephony::kernel_firewall() {
                Ok(kernel_firewall) => kernel_firewall,
                Err(message) => {
                    eprintln!("{message}");
                    return ExitCode::FAILURE;
                }
            };
            match telephony::init(
                &secrets,
                &config,
                &telephony::Namespace::from_environment(),
                &address,
                proxy_cidrs,
                exempt_networks,
                telephony::apiban_api_key(),
                kernel_firewall,
                stored.sip_product,
                isc_application_server,
                &node_id,
                &teams,
                &whatsapp,
                &arnacon,
                cluster_address,
                &redis,
                &log_shipping,
            ) {
                Ok(written) => {
                    let path = config.join(telephony::CONFIG_FILE);
                    match written {
                        telephony::Written::Created => println!("created {}", path.display()),
                        telephony::Written::Replaced => println!(
                            "replaced {}; siphon-sip reads it when it next starts",
                            path.display()
                        ),
                        telephony::Written::Unchanged => {
                            println!("{} is up to date", path.display());
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::ApplyTelephony { config } => {
            let sight = telephony_apply::Sight {
                config_file: config.join(telephony::CONFIG_FILE),
                proc: PathBuf::from("/proc"),
            };
            let file = sight.config_file.display().to_string();
            let reload = || ask_siphon_sip_to_reload(&sight.config_file);
            match telephony_apply::apply(
                &sight,
                reload,
                telephony_apply::terminate,
                telephony_apply::RESTART_DEADLINE,
            ) {
                Ok(telephony_apply::Outcome::NotRunning) => {
                    println!("siphon-sip is not running; it reads {file} when it starts");
                    ExitCode::SUCCESS
                }
                Ok(telephony_apply::Outcome::Current) => {
                    println!("siphon-sip has read {file}; left running");
                    ExitCode::SUCCESS
                }
                Ok(telephony_apply::Outcome::Reloaded { applied, warnings }) => {
                    for warning in warnings {
                        eprintln!("siphon-sip reloaded {file} with a warning: {warning}");
                    }
                    if applied.is_empty() {
                        println!(
                            "siphon-sip started before {file} was written and had applied everything \
                             in it already; reloaded, left running"
                        );
                    } else {
                        println!(
                            "siphon-sip started before {file} was written; reloaded it, applying {}; \
                             left running",
                            applied.join(", ")
                        );
                    }
                    ExitCode::SUCCESS
                }
                Ok(telephony_apply::Outcome::Restarted { reason }) => {
                    println!(
                        "siphon-sip started before {file} was written and could not take it by a \
                         reload ({reason}); restarted onto it"
                    );
                    ExitCode::SUCCESS
                }
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::InitProxy { directory } => print_lines(proxy::run_init(&directory)),
        Command::ProxyApply { directory } => print_lines(proxy::apply(&directory)),
        Command::ProxyReset { operator } => print_lines(proxy::run_reset(&operator)),
        Command::InitDatabase => print_lines(init_database::run()),
        Command::FaxRasteriser { socket } => fax_rasteriser::run(&socket),
        Command::Probe { wait, urls } => match probe::wait(&urls, wait) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => {
                eprintln!("{message}");
                ExitCode::FAILURE
            }
        },
        Command::ResetPassword(account) => {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    eprintln!("cannot start the async runtime: {error}");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(reset::run(&account)) {
                Ok(report) => {
                    println!("{report}");
                    ExitCode::SUCCESS
                }
                Err(message) => {
                    eprintln!("{message}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::ResetSignInMethods(reset) => print_lines(reset_sign_in::run(&reset)),
        Command::BrandApply(apply) => print_lines(brand::run(&apply)),
        Command::VoiceBotApply(apply) => print_lines(voice_bot::run(&apply)),
        Command::AnnouncementEndpointApply(apply) => {
            print_lines(announcement_endpoint::run(&apply))
        }
        Command::RecordingDeliveryApply(apply) => print_lines(recording_delivery::run(&apply)),
        Command::CdrDeliveryApply(apply) => print_lines(cdr_delivery::run(&apply)),
        Command::RetentionApply(apply) => print_lines(retention::run(&apply)),
        Command::OperatorCreate(create) => print_lines(operator_create::run(&create)),
        Command::OperatorResetSecondFactor(reset) => print_lines(reset_second_factor::run(&reset)),
        Command::OperatorTokenIssue(issue) => print_lines(operator_token::run(&issue)),
        Command::GeoClear { operator } => print_lines(geo::run_clear(&operator)),
        Command::Serve { config } => {
            // The ring the operator console's System view reads this process's own log from. Installed
            // BESIDE the formatting layer, never instead of it, so `docker logs` is unchanged: the whole
            // reason this exists is that a container's log file is not readable from inside the container
            // (the daemon chooses its path, under a root-owned directory, and `log_opt` takes no path),
            // while siphon-pbx runs as uid 10001. It sees only what the filter below admits.
            let log_ring = Arc::new(siphon_pbx_core::system::logs::LogRing::default());
            // Read before the subscriber exists, so a value that is no format stops the process here, on
            // stderr, instead of falling back to a format the deployment did not ask for.
            let log_format = match siphon_pbx_core::logging::LogFormat::from_environment() {
                Ok(format) => format,
                Err(error) => {
                    eprintln!("{error}");
                    return ExitCode::FAILURE;
                }
            };
            let subscriber = logging::subscriber(
                log_format,
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
                Arc::clone(&log_ring),
                std::io::stdout,
            );
            if let Err(error) = tracing::subscriber::set_global_default(subscriber) {
                eprintln!("cannot install the log subscriber: {error}");
                return ExitCode::FAILURE;
            }
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    tracing::error!(%error, "cannot start the async runtime");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(serve(config, log_ring)) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => {
                    tracing::error!("{message}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

#[allow(clippy::too_many_lines)] // startup wiring: one linear sequence of listeners, tasks and shutdown, read top to bottom
async fn serve(
    config_file: Option<PathBuf>,
    log_ring: Arc<siphon_pbx_core::system::logs::LogRing>,
) -> Result<(), String> {
    let config_file =
        config_file.or_else(|| std::env::var_os("SIPHON_PBX_CONFIG").map(PathBuf::from));
    let config = Config::load(config_file.as_deref(), |name| std::env::var(name).ok())
        .map_err(|error| error.to_string())?;
    tracing::info!(release = RELEASE, listen = %config.listen, "siphon-pbx starting");
    // Read the control plane token before anything starts, so a missing or empty token file stops
    // the process with a clear error instead of surfacing at the first call.
    let control = match &config.control {
        Some(control) => Some(Settings {
            url: control.url.clone(),
            app: control.app.clone(),
            token: control.token().map_err(|error| error.to_string())?,
        }),
        None => None,
    };
    // The master key likewise: a key file that is configured but unreadable or malformed stops the
    // process now, not when someone first stores a secret.
    let master_key = match config
        .master_key()
        .map_err(|error| format!("cannot load the master key: {error}"))?
    {
        Some(key) => {
            tracing::info!(key_id = %key.id(), "master key loaded");
            Some(Arc::new(key))
        }
        None => {
            tracing::warn!(
                "no master key is configured ({}), so trunk passwords and authenticator-app secrets cannot be stored, and an account with two-step sign-in on cannot finish signing in",
                environment::MASTER_KEY_FILE
            );
            None
        }
    };
    // The shared token siphon-sip's script presents on siphon-pbx's internal routes (subscriptions, IMS
    // registrations) and siphon-sip's provisioning polls present too. A configured but unreadable or
    // malformed file stops the process now, not at the first request. Only the telephony stack sets it;
    // without it the internal routes are not served.
    let registration_token: Option<Arc<str>> = config
        .registration_token()
        .map_err(|error| format!("cannot load the registration token: {error}"))?
        .map(Arc::from);
    // Those routes are served on the internal listener alone (never the main one, which the TLS proxy
    // forwards and the stack publishes), so a token with no internal listener would leave siphon-sip
    // polling a port that answers nothing it needs: refused now, naming the variable.
    match (registration_token.is_some(), config.metrics_listen) {
        (true, Some(address)) => {
            tracing::info!(%address, "siphon-sip's internal routes are served on the internal listener");
        }
        (true, None) => {
            return Err(format!(
                "a registration token is configured but `metrics_listen` ({}) is not: siphon-sip's /internal routes are served \
                 on that listener alone",
                siphon_pbx_core::config::environment::METRICS_LISTEN
            ));
        }
        (false, _) => {}
    }
    // The deployment's own voice runtime, where every voice bot this PBX runs is reached. Set by the voice
    // overlay and by nothing else, so a stack that did not deploy it behaves exactly as it did: no bot of
    // that kind can be created, and one restored from a dump takes its block's unavailable port with a line
    // saying so. A configured but unreadable file, a half-configured pair or an address a caller's voice
    // would cross in clear text stops the process now rather than at the first call.
    let voice_runtime: Option<Arc<siphon_pbx_core::voice_bots::VoiceRuntime>> = config
        .voice_runtime()
        .map_err(|error| format!("cannot use the voice runtime: {error}"))?
        .map(Arc::new);
    match voice_runtime.as_deref() {
        Some(runtime) => tracing::info!(%runtime, "this deployment runs voice bots of its own"),
        None => tracing::info!(
            "no voice runtime is configured ({}), so a voice bot has to be one somebody else runs",
            environment::VOICE_RUNTIME_URL
        ),
    }
    // The TURN relay browsers are given credentials for (the TURN overlay sets it), read now so a bad one stops the process.
    let turn: Option<Arc<siphon_pbx_core::turn_credentials::TurnSettings>> = config
        .turn()
        .map_err(|error| format!("cannot use the TURN relay: {error}"))?
        .map(Arc::new);
    siphon_pbx_core::turn_config::announce(turn.as_deref());
    // The private networks a voice bot may be reached on over plain ws://. Checked when the configuration
    // was loaded, so a public range named by mistake has already stopped the process; said here so an
    // operator reading the log knows the weaker rule is in force, and where.
    let voice_bot_private_networks = Arc::new(
        config
            .voice_bot_private_networks()
            .map_err(|error| format!("cannot use the voice bot private networks: {error}"))?,
    );
    if !voice_bot_private_networks.is_empty() {
        tracing::warn!(
            networks = %voice_bot_private_networks,
            "a voice bot may be reached over plain ws:// at an address written out in these private networks; every caller's voice and the bot's secret cross them in clear text"
        );
    }
    // Where a remote announcement's endpoint may be. Built once, here, so an unreadable trust anchors file
    // stops the process now rather than on the first test of an endpoint; the API's test of an announcement
    // endpoint sends its request under it.
    let announcement_destinations = Arc::new(
        config
            .remote_announcements
            .destinations()
            .map_err(|error| format!("cannot use the remote announcement settings: {error}"))?,
    );
    if config.remote_announcements.allow_private_networks {
        tracing::warn!(
            "a remote announcement's endpoint may be on a private network (remote_announcements.allow_private_networks)"
        );
    }
    // Where an organisation's identity provider may be, built once here for the same reason: an unreadable
    // trust anchors file stops the process now, not at the first sign-in. Every request to a provider is
    // screened by it.
    let identity_providers = Arc::new(siphon_pbx_core::identity_providers::Runtime::new(
        config
            .identity_providers
            .destinations()
            .map_err(|error| format!("cannot use the identity provider settings: {error}"))?,
    ));
    if config.identity_providers.allow_private_networks {
        tracing::warn!(
            "an organisation's identity provider may be on a private network (identity_providers.allow_private_networks)"
        );
    }
    // How a mailbox that changed reaches the phones watching it: the route siphon-sip's script serves to
    // send a NOTIFY, presenting the same shared token. Without the token there is no telephony stack and
    // nothing can have subscribed, so there is nothing to push either. A URL that is not an address and
    // a port stops the process now rather than at the first message left.
    let sip_notifier: Option<Arc<message_waiting::Notifier>> = registration_token
        .as_deref()
        .map(|token| message_waiting::Notifier::new(&config.sip_notify_url, token))
        .transpose()
        .map_err(|error| format!("cannot use {}: {error}", environment::SIP_NOTIFY_URL))?
        .map(Arc::new);
    if sip_notifier.is_some() {
        tracing::info!(
            url = %config.sip_notify_url,
            "a mailbox that changes is pushed to siphon-sip, so a phone's message-waiting light follows it"
        );
    }

    let database = Database::new(&config.database).map_err(|error| error.to_string())?;
    database
        .wait_until_reachable(DATABASE_ATTEMPTS)
        .await
        .map_err(|error| format!("cannot reach the database: {error}"))?;
    // On a Postgres where siphon-pbx's role cannot create roles, say what to run rather than letting a
    // migration fail on "permission denied".
    database_roles::check_before_migrating(&database, &database_roles::Roles::SHIPPED)
        .await
        .map_err(|error| format!("cannot migrate the database: {error}"))?;
    migrate_when_safe(&database).await?;
    // The second factor requirement the environment sets, written where every node reads it from. After
    // the migration (the row is the migration's) and before anything is served, so no request is decided
    // on the policy of an earlier start.
    require_second_factor::apply(&database, &config).await?;
    // The lockout and idle timeout settings, the same way.
    apply_security::apply(&database, &config).await?;

    // The telephony stack's credential backend (siphon-sip authenticating REGISTERs against the
    // sip_credentials view) connects as a least-privilege login role. When its password is configured,
    // ensure the role exists with it. Only the telephony stack sets it. Where siphon-pbx's role may not
    // manage roles, `init-database` has set it up, and sets its password.
    if let Some(password) = config
        .sip_auth_password()
        .map_err(|error| error.to_string())?
    {
        let ready = database_roles::ensure_backend_login(
            &database,
            &database_roles::Roles::SHIPPED,
            &password,
        )
        .await
        .map_err(|error| format!("cannot prepare siphon-sip's credential login role: {error}"))?;
        match ready {
            database_roles::BackendLogin::Set => {
                tracing::info!("siphon-sip's credential login role is ready");
            }
            database_roles::BackendLogin::SetUpByInitDatabase => tracing::info!(
                "siphon-sip's credential login role is ready, set up by init-database: this role may not manage roles, so a rotated SIP auth password takes effect when init-database next runs"
            ),
        }
    }

    // A process serves a siphon-sip exactly when it holds the token siphon-sip polls it with, and only such a
    // process takes part in deciding which node registers each trunk.
    let role = instances::Role {
        registers_trunks: registration_token.is_some(),
        cluster_address: config.cluster_address,
        turn_uris: config.turn.effective_uris(),
        // A node takes part in one node owning each queue when it can reach the others and be reached: it has a
        // cluster address and the master key the requests between nodes are signed under. Until every live
        // member does, each node runs its own engine, guarded by the agent claims, as before.
        queue_owner: config.cluster_address.is_some() && master_key.is_some(),
    };
    let registration =
        instances::register(&database, &config.node_id, &role, RELEASE, latest_version())
            .await
            .map_err(|error| format!("cannot register this instance: {error}"))?;
    tracing::info!(
        node = %registration.node,
        instance = %registration.id,
        cluster_address = ?registration.role.cluster_address,
        "registered this node"
    );
    // The web calls of processes that are no longer running have no actor now: release them before a call is
    // taken. Never a running process's, even one sharing this node id while an upgrade drains.
    web_call_sweep::reconcile(&database).await;
    // Claimed once now rather than at the first beat, so a node alone on its database leads from the
    // start. A lease a predecessor still holds (one that stopped without deregistering) is taken at the
    // first beat after it runs out; the sweeps wait for that rather than skipping a period.
    let leading = claim_lease(&database, &registration, false).await;
    let heartbeat = tokio::spawn(beat(database.clone(), registration.clone(), leading));
    let web_call_sweeping = web_call_sweep::sweep(database.clone(), registration.clone());
    // Asked for by every trunk write and by every ownership beat that changed what this node serves,
    // answered by a task of its own started once the admin API is known (below). A nudge raised before
    // then is kept, so the first beat's is answered when that task starts.
    let provisioning_refresh = Arc::new(system::refresh::ProvisioningRefresh::default());
    // Which trunks this node registers, decided once before the internal routes are served, so siphon-sip's
    // first poll is answered rather than refused, and then on every heartbeat and every trunk write. Only on
    // a node that serves a siphon-sip.
    let trunk_ownership = Arc::new(trunk_ownership::Ownership::default());
    let owning_trunks = if registration_token.is_some() {
        let first = trunk_ownership::turn(
            &database,
            &registration.node,
            &trunk_ownership,
            &provisioning_refresh,
            None,
        )
        .await;
        Some(tokio::spawn(trunk_ownership::keep_owned(
            database.clone(),
            registration.node.clone(),
            Arc::clone(&trunk_ownership),
            Arc::clone(&provisioning_refresh),
            first,
        )))
    } else {
        None
    };
    // Which addresses the trunks whose host is a DNS name are at. A call that nothing can route reads
    // this to tell a carrier from a stranger, so it is resolved here, on a schedule and whenever an
    // operator changes a trunk, and never on a call's path. Until the first sweep finishes nothing is
    // ruled a stranger, so such a call is refused rather than dropped.
    let trunk_hosts = Arc::new(trunk_hosts::TrunkHosts::default());
    let resolving_trunk_hosts = tokio::spawn(trunk_hosts::keep_resolved(
        database.clone(),
        Arc::clone(&trunk_hosts),
    ));
    // A safety net so the registration tables drain even if an expiry is ever missed (a deregister or an
    // expiry siphon-sip reports deletes the bindings on its own), and lose what a node that is gone for
    // good left behind. Only on the telephony stack.
    let pruning = registration_token
        .is_some()
        .then(|| tokio::spawn(prune_registrations(database.clone())));

    let public_address = config.public_address().map_err(|error| error.to_string())?;
    if hostnames::tenant_for(&database, public_address.host())
        .await
        .map_err(|error| error.to_string())?
        .is_some()
    {
        tracing::warn!(
            host = %public_address.host(),
            "the operator address is also an organisation's hostname; requests to it are the operator's, so that organisation cannot be reached there"
        );
    }
    let setup_gate = if operators::exist(&database)
        .await
        .map_err(|error| error.to_string())?
    {
        SetupGate::closed()
    } else {
        let code = password::random_hex(8).map_err(|error| error.to_string())?;
        tracing::warn!(
            "no operator account exists yet. Open {} to create the first one; the code works once",
            public_address.link(public_address.host(), &format!("/setup?code={code}"))
        );
        SetupGate::open(code)
    };
    if !siphon_pbx_api::ui_is_built() {
        tracing::warn!(
            "this binary was built without the web UI (web/dist was missing); the API works, the UI paths explain how to build it"
        );
    }

    // Emails a new voicemail message to the people its mailbox belongs to. A saved message is queued in
    // the database in the statement that stores it, and this worker sends it later, so a mail server that
    // is slow or down never holds a call up; the wake only makes it go now rather than at the next poll.
    let voicemail_email_wake = voicemail_email::Wake::default();
    let emailing_voicemail = tokio::spawn(
        voicemail_email::Outbox::new(
            database.clone(),
            master_key.clone(),
            public_address.clone(),
            voicemail_email::Policy::default(),
        )
        .run(voicemail_email_wake.clone()),
    );

    // Sends each recorded call, with its facts and its audio, to the organisation's receiver. The call's record
    // queues it in the same transaction that writes the record, the end of the audio import makes it due and
    // wakes this worker, and the worker also makes one due after a wait if the import never reported.
    let recording_upload_wake = siphon_pbx_core::outbox::Wake::default();
    let uploading_recordings = tokio::spawn(
        siphon_pbx_core::recording_upload::Worker::new(
            database.clone(),
            master_key.clone(),
            voice_bot_private_networks.clone(),
            siphon_pbx_core::recording_upload::Policy {
                first_retry: std::time::Duration::from_secs(
                    config.recording_delivery_first_retry_seconds,
                ),
                ..siphon_pbx_core::recording_upload::Policy::default()
            },
        )
        .run(recording_upload_wake.clone()),
    );

    // Freezes each ended call's record into the CDR table once its settle window has passed. Every node runs
    // it: a row another node holds is skipped, so the work is shared and a node that dies leaves its row to
    // the others.
    //
    // A freeze that queued a delivery wakes the worker that sends each record to the receivers.
    let cdr_delivery_wake = siphon_pbx_core::outbox::Wake::default();
    let freezing_cdrs = tokio::spawn(
        siphon_pbx_core::cdr_freeze::Worker::new(database.clone())
            .waking(cdr_delivery_wake.clone())
            .run(),
    );
    // Sends each frozen record to the operator's receiver and the organisation's own, with the same retry
    // as the recording upload (and the same first-retry setting).
    let delivering_cdrs = tokio::spawn(
        siphon_pbx_core::cdr_webhook::Worker::new(
            database.clone(),
            master_key.clone(),
            voice_bot_private_networks.clone(),
            siphon_pbx_core::cdr_webhook::Policy {
                first_retry: std::time::Duration::from_secs(
                    config.recording_delivery_first_retry_seconds,
                ),
                ..siphon_pbx_core::cdr_webhook::Policy::default()
            },
        )
        .run(cdr_delivery_wake.clone()),
    );

    let live_calls = Arc::new(LiveCalls::default());
    // Shared with the API, which is where a voice bot's report arrives: a bot is a media peer and
    // reports to siphon-pbx over its own HTTP API, never to siphon-sip's control plane.
    //
    // A node others can reach (one with a cluster address) names itself in every token it mints, so a bot
    // whose request lands on another node of the deployment is handed back here; a node nothing else
    // reaches mints tokens naming no node, exactly as before nodes existed.
    let voice_sessions = Arc::new(siphon_pbx_core::voice_sessions::VoiceSessions::for_node(
        config.cluster_address.map(|_| config.node_id.clone()),
    ));
    // The calls this node carries, registered by each call's actor and read by the API. One per process.
    let live_call_registry = Arc::new(
        siphon_pbx_core::live_call_registry::LiveCallRegistry::for_instance(
            config.node_id.clone(),
            registration.id.clone(),
        ),
    );
    // This node's own web calls, checked against the calls above every minute: a token whose call is gone
    // (its release failed, or its actor died) would otherwise hold its organisation's slot until a restart.
    let web_call_reconciling = web_call_sweep::reconcile_periodically(
        database.clone(),
        registration.clone(),
        Arc::clone(&live_call_registry),
        Arc::clone(&live_calls),
    );
    let voice_forwarding = config.cluster_address.map(|_| {
        Arc::new(siphon_pbx_core::session_forwarding::Forwarding::new(
            config.node_id.clone(),
            config.listen.port(),
            config.cluster_networks(),
        ))
    });
    // Shared with the API for the same reason, in the other direction: the API accepts a phone's
    // subscription to an extension's dialog state, and the live adapter is what pushes to it when
    // siphon-sip reports that state changing.
    let dialog_presence = Arc::new(siphon_pbx_core::dialog_presence::DialogPresence::default());
    let (stop_live_calls, live_calls_stopping) = watch::channel(false);
    // Said once at start, because nothing on a call says it: a Teams SBC that names no authority for
    // Microsoft's certificates rings Teams over TLS that is encrypted and not authenticated, as every
    // release before 1.15.1's verification did. siphon-sip's bundled roots cannot stand in for it (see
    // `TeamsConfig::server_ca`), so this is a setting to make, not a default to rely on.
    if config.teams.is_enabled() && !config.teams.verifies_microsoft() {
        tracing::warn!(
            variable = siphon_pbx_core::config::environment::TEAMS_SERVER_CA,
            "Microsoft Teams proxies' certificates are not verified: name the authority they chain to \
             (DigiCert Global Root CA, when this release was made) to have siphon-sip check them"
        );
    }
    // What places a call an API token asks for, when this process takes calls at all: it needs the
    // control-plane connection the supervisor holds, so the two are built together.
    let mut originate: Option<Arc<dyn siphon_pbx_core::originate::Originate>> = None;
    // What stops two nodes ringing one agent for two callers of the same queue: the claim both reach through
    // the database, and the cluster-wide busy view, which needs the API's state and so is set once that exists.
    let offer_claims: Arc<dyn siphon_pbx_core::offer_claims::OfferClaims> =
        Arc::new(siphon_pbx_core::offer_claims::DatabaseOfferClaims::new(
            database.clone(),
            registration.node.clone(),
        ));
    let cluster_busy = Arc::new(siphon_pbx_core::cluster_busy::ClusterBusySlot::default());
    // What a phone rung through another node asks that node's call actors with when it transfers the call:
    // the call actors are built before the API's state, which is what reaches the other nodes.
    let transfer_relay = Arc::new(siphon_pbx_core::transfer_relay::TransferRelaySlot::default());
    // Whether siphon-sip's script challenges an INVITE that came on no registration's connection: the call
    // resolver's answer, set once it is built below; until then (and on a node without telephony) every INVITE
    // passes.
    let invite_callers = Arc::new(siphon_pbx_core::invite_callers::InviteCallersSlot::default());
    // The queue host's own lines, for the voice bot's destination state. The API's state is built before the
    // host is reachable, so it holds a slot the host is put in.
    let queue_lines = Arc::new(siphon_pbx_core::queue_lines::QueueLinesSlot::default());
    // The same for the messages between a queue's owner and the nodes whose callers wait in it: the queue host
    // is what receives them and the API's state is what reaches the other nodes with, and each is built before
    // the other exists.
    let queue_endpoint = Arc::new(siphon_pbx_core::queue_hop::QueueEndpointSlot::default());
    let queue_transport = Arc::new(siphon_pbx_core::queue_hop::QueueTransportSlot::default());
    // Each organisation's own access rules, one copy for the whole process: the API forgets an
    // organisation's entry when its rules change, and the call resolver reads the same copy, so a rule saved
    // on this node refuses the next call as well as the next request.
    let access_rules: Arc<siphon_pbx_core::access_rules::AccessRules> = Arc::default();
    // The deployment's own country and network rules, one copy for the whole process for the same reason,
    // with the databases they place addresses by: loaded now, and read again whenever a file changes.
    let geo_databases = Arc::new(
        tokio::task::spawn_blocking({
            let directory = config.geoip_dir.clone();
            move || siphon_pbx_core::geo::GeoDatabases::new(directory)
        })
        .await
        .map_err(|error| format!("loading the geo databases panicked: {error}"))?,
    );
    match &config.geoip_dir {
        Some(directory) => {
            tracing::info!(directory = %directory.display(), databases = ?geo_databases, "geo databases are read from this directory")
        }
        None => tracing::info!(
            "no geo directory is configured, so the deployment's country and network rules are unavailable"
        ),
    }
    geo_databases.spawn_reloading(siphon_pbx_core::geo::RELOAD_INTERVAL);
    let geo = Arc::new(siphon_pbx_core::geo::Geo::new(geo_databases));
    let supervising = match control {
        Some(settings) => {
            tracing::info!(url = %settings.url, app = %settings.app, "taking calls from siphon-sip's control plane");
            // The prompt store is a cache of the database on the volume the media engine reads, so what
            // belongs in it is settled here, once, before any call can play anything.
            let prompt_directory = std::env::var_os("SIPHON_PBX_PROMPTS_DIR")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| "/prompts".into());
            match siphon_pbx_control::prompts::sweep(&database, &prompt_directory).await {
                Ok(0) => {}
                Ok(removed) => tracing::info!(
                    removed,
                    directory = %prompt_directory.display(),
                    "removed prompt audio no prompt refers to any more"
                ),
                // Not fatal: a store that cannot be swept still plays, and every prompt is written on
                // demand. Loud, because it means the volume is not what the deployment thinks it is.
                Err(error) => tracing::error!(
                    %error,
                    directory = %prompt_directory.display(),
                    "the prompt store could not be swept"
                ),
            }
            // One set of caps per organisation on the calls this PBX places itself: the API's originated
            // calls and a voice bot's transfer to a number both count against it.
            let call_limits = siphon_pbx_core::originate::Limits::new(
                config.originate_concurrent_calls,
                config.originate_calls_per_minute,
                siphon_pbx_core::originate::RATE_WINDOW,
            );
            // The live call and queue events: every call's actor tells them to this sink without waiting, and one
            // writer on this node appends them to the log every node's stream reads from.
            let (call_events, call_events_writer) =
                siphon_pbx_control::call_events::LiveCallEvents::new(
                    siphon_pbx_control::call_events::CAPACITY,
                );
            tokio::spawn(call_events_writer.run(database.clone()));
            let slot = Arc::new(siphon_pbx_control::originate::ControlSlot::default());
            // Where a call's actor finds the originator, which is built from these services and so set below.
            let originate_slot = Arc::new(siphon_pbx_control::originate::OriginateSlot::default());
            // Built once and shared: the calls resolve through it, and the INVITE check siphon-sip's script asks
            // (`/internal/invite-caller`) reads the same trusted networks.
            let resolver = Arc::new(
                DatabaseResolver::new(
                    database.clone(),
                    Arc::clone(&trunk_hosts),
                    voice_runtime.clone(),
                    siphon_pbx_control::resolve::IscPolicy {
                        trusted: config.isc.trusted_networks(),
                        unknown_served_user: config.isc.unknown_served_user,
                        own_host: config.isc.own_host().to_owned(),
                    },
                )
                .with_teams(siphon_pbx_control::resolve::TeamsPolicy::from_config(
                    &config.teams,
                ))
                // An extension bound to an Arnacon identity rings its app under the listener's domain.
                .with_arnacon(config.arnacon.domain())
                .with_whatsapp(siphon_pbx_control::resolve::WhatsAppPolicy::from_config(
                    &config.whatsapp,
                ))
                .with_access_rules(Arc::clone(&access_rules))
                .with_geo(Arc::clone(&geo))
                // A digest trunk's password is opened per call, into the legs that go to its carrier, and a WhatsApp
                // number's SIP password for the one call that places a call from it.
                .with_master_key(master_key.clone())
                // The same cluster-wide answer the queues read, so an Extension status block sees an
                // extension on a call the other node carries as busy.
                .with_cluster_busy(Arc::clone(&cluster_busy)
                    as Arc<dyn siphon_pbx_core::cluster_busy::ClusterBusy>)
                // This node among the others on its database. The hop key is derived from the
                // master key every node of one deployment shares, so there is no second secret to keep
                // in step; without one no hop is sent or accepted.
                .with_cluster(siphon_pbx_control::resolve::ClusterPolicy::new(
                    registration.node.clone(),
                    config.cluster_address,
                    config.cluster_networks(),
                    master_key
                        .as_deref()
                        .map(siphon_pbx_core::cluster_hop::HopKey::derive),
                )),
            );
            invite_callers
                .set(Arc::clone(&resolver)
                    as Arc<dyn siphon_pbx_core::invite_callers::InviteCallers>);
            let services = Services {
                recordings: Arc::new(siphon_pbx_control::recordings::DatabaseRecordings::new(
                    database.clone(),
                    recordings_directory(),
                    sip_notifier.clone(),
                    voicemail_email_wake.clone(),
                )),
                // The same caches the resolver reads, so a rule saved through this node's console counts for a
                // recording session at once, as it does for a call.
                siprec: Arc::new(siphon_pbx_control::siprec::DatabaseSiprecDecider::new(
                    database.clone(),
                    Arc::clone(&geo),
                    Arc::clone(&access_rules),
                )),
                resolver: Arc::clone(&resolver)
                    as Arc<dyn siphon_pbx_control::resolve::FlowResolver>,
                overrides: Arc::new(siphon_pbx_control::overrides::DatabaseOverrides::new(
                    database.clone(),
                )),
                call_handling: Arc::new(
                    siphon_pbx_control::call_handling::DatabaseCallHandling::new(database.clone()),
                ),
                history: Arc::new(
                    DatabaseHistory::new(database.clone(), registration.node.clone())
                        .waking(recording_upload_wake.clone()),
                ),
                // The same value the API tests an announcement endpoint under, built once above from the
                // operator's configuration: a test that passes is a call that is allowed to.
                announcements: Arc::new(
                    siphon_pbx_control::announcements::DatabaseAnnouncements::new(
                        database.clone(),
                        master_key.clone(),
                        Arc::clone(&announcement_destinations),
                        prompt_directory.clone(),
                    ),
                ),
                prompts: Arc::new(DatabasePrompts::new(database.clone(), prompt_directory)),
                clock: Arc::new(SystemClock),
                unroutable: Arc::new(siphon_pbx_control::unroutable::UnroutableCalls::default()),
                voice_sessions: Arc::clone(&voice_sessions),
                presence: siphon_pbx_control::presence::Presence::new(
                    Arc::clone(&dialog_presence),
                    sip_notifier.clone(),
                ),
                transcription: Arc::new(
                    siphon_pbx_control::transcription::DatabaseTranscription::new(
                        database.clone(),
                        voice_runtime.clone(),
                    ),
                ),
                translation: Arc::new(siphon_pbx_control::translation::DatabaseTranslation::new(
                    database.clone(),
                    Arc::clone(&live_calls),
                )),
                // One per process, shared by every call's actor: a queue is the one piece of flow state
                // several calls are in at once, so it is held here rather than built per call.
                queues: {
                    let queues = Arc::new(
                        siphon_pbx_control::queues::Queues::new(
                            Arc::new(siphon_pbx_control::queues::DatabaseDirectory::new(
                                database.clone(),
                            )),
                            Arc::new(SystemClock),
                        )
                        .with_cluster(
                            Arc::clone(&cluster_busy)
                                as Arc<dyn siphon_pbx_core::cluster_busy::ClusterBusy>,
                            Arc::clone(&offer_claims),
                        )
                        // One node runs each queue's engine, by a lease this process holds as itself.
                        .with_ownership(
                            siphon_pbx_control::queues::OwnershipConfig {
                                leases: Arc::new(
                                    siphon_pbx_core::queue_leases::DatabaseQueueLeases::new(
                                        database.clone(),
                                        registration.id.clone(),
                                        registration.node.clone(),
                                    ),
                                ),
                                transport: Arc::clone(&queue_transport)
                                    as Arc<dyn siphon_pbx_core::queue_hop::QueueTransport>,
                            },
                        ),
                    );
                    queue_lines
                        .set(Arc::clone(&queues)
                            as Arc<dyn siphon_pbx_core::queue_lines::QueueLines>);
                    queue_endpoint
                        .set(Arc::clone(&queues)
                            as Arc<dyn siphon_pbx_core::queue_hop::QueueEndpoint>);
                    queues
                },
                // The same reasoning, one feature along: which of the organisation's calls are ringing
                // is not any one call's own state, and a pickup is one call reaching another.
                ringing: Arc::new(siphon_pbx_control::ringing::RingingCalls::new()),
                call_limits: Arc::clone(&call_limits),
                originate: Arc::clone(&originate_slot),
                // The same control connection every call arrives on, so a warm transfer's consult is one of
                // this application's channels and can be bridged to the caller.
                placer: Arc::new(siphon_pbx_control::originate::LivePlacer::new(Arc::clone(
                    &slot,
                ))),
                // Tells a bot about a call before it is answered. `base_url` is where bots reach this PBX
                // (the public URL, or where it listens): the same address an operator is given, so no
                // second setting says it.
                preparation: Arc::new(siphon_pbx_control::prepare::DatabasePreparation::new(
                    database.clone(),
                    master_key.clone(),
                    Arc::clone(&voice_bot_private_networks),
                    config.base_url(),
                )),
                live_calls: Arc::clone(&live_call_registry),
                // The counters a voice block's pool is chosen from, in the database so they hold across nodes.
                pools: Arc::new(siphon_pbx_core::bot_pools::DatabaseBotPools::new(
                    database.clone(),
                    registration.node.clone(),
                )),
                // The trunks' call limits, in the database so a limit holds across every node.
                trunk_slots: Arc::new(siphon_pbx_control::trunk_slots::DatabaseTrunkSlots::new(
                    database.clone(),
                )),
                call_events: Arc::new(call_events),
                transfer_relay: Arc::clone(&transfer_relay)
                    as Arc<dyn siphon_pbx_core::transfer_relay::TransferRelay>,
            };
            let originator = siphon_pbx_control::originate::Originator::new(
                services.clone(),
                Arc::new(siphon_pbx_control::originate::LivePlacer::new(Arc::clone(
                    &slot,
                ))),
                Arc::new(siphon_pbx_control::originate::Reattachments::default()),
                call_limits,
            );
            originate = Some(Arc::new(originator.clone()));
            // A voice bot's request for a call back reaches this same originator, so the API's limits count it.
            originate_slot.set(Arc::new(originator.clone()));
            Some(tokio::spawn(supervisor::supervise(
                settings,
                services,
                Arc::clone(&live_calls),
                supervisor::Placing { slot, originator },
                // This node's phones and trunk registrations, as its siphon-sip reports them.
                Arc::new(
                    siphon_pbx_control::registration_sync::DatabaseRegistrations::new(
                        database.clone(),
                        registration.node.clone(),
                    ),
                ),
                live_calls_stopping,
            )))
        }
        None => {
            tracing::info!("no control plane is configured, so this process takes no live calls");
            None
        }
    };

    // The three surfaces the System view reads the running stack through. Each is optional, built once
    // here so a misconfigured address is reported at startup rather than on the first page an operator
    // opens, and `None` means the view says that component is not configured rather than that it is down.
    let admin_token = config.admin_token().map_err(|error| error.to_string())?;
    let sip_admin = match (&config.sip_admin_url, admin_token) {
        (Some(url), Some(token)) => {
            let admin = siphon_pbx_core::system::sip_admin::SipAdmin::new(url, &token).map_err(
                |error| format!("cannot reach siphon-sip's admin API at {url}: {error}"),
            )?;
            tracing::info!(url = %url, "reading siphon-sip's own state through its admin API");
            Some(Arc::new(admin))
        }
        // `Config::check` refuses one without the other, so this is genuinely neither.
        _ => {
            tracing::info!(
                "siphon-sip's admin API is not configured, so the System view shows nothing about siphon-sip"
            );
            None
        }
    };
    // The refresh nudges are answered by a task of its own. Without the admin API there is nothing to ask,
    // so no task is started and the nudges are simply counted: siphon-sip's own poll still applies the
    // change, a little later.
    // Fired once the HTTP listener is bound: a refresh makes siphon-sip read siphon-pbx at once, so one sent
    // before then is a failed read, and enough of those make siphon-sip stop registering every trunk.
    let (listening_sender, listening) = tokio::sync::oneshot::channel();
    let refreshing = sip_admin.clone().map(|admin| {
        tracing::info!(
            "a trunk change will be applied at once, by asking siphon-sip to re-read what siphon-pbx serves it"
        );
        tokio::spawn(system::refresh::keep_fresh(
            admin,
            Arc::clone(&provisioning_refresh),
            listening,
        ))
    });
    if refreshing.is_none() {
        tracing::info!(
            "siphon-sip's admin API is not configured, so a trunk change applies on siphon-sip's next poll"
        );
    }
    // Every credential write records what it changed; this node flushes its own siphon-sip of it, at once
    // for a write it took and within a few seconds for one another node took. Without the admin API nothing
    // can be flushed, and siphon-sip's cache length is all that bounds a changed credential.
    let credential_cache = Arc::new(system::credential_cache::CredentialCacheSync::default());
    let flushing_credentials = match sip_admin.clone() {
        Some(admin) => Some(tokio::spawn(system::credential_cache::keep_flushed(
            database.clone(),
            admin,
            Arc::clone(&credential_cache),
        ))),
        None => {
            if registration_token.is_some() {
                tracing::warn!(
                    "siphon-sip's admin API is not configured, so its cached credentials cannot be dropped \
                     when they change: a deleted or replaced SIP password keeps registering until its \
                     cache entry runs out"
                );
            }
            None
        }
    };
    let media_engine = match &config.media_metrics_url {
        Some(url) => {
            let engine = siphon_pbx_core::system::engine::Engine::new(url)
                .map_err(|error| format!("cannot reach the media engine at {url}: {error}"))?;
            Some(Arc::new(engine))
        }
        None => None,
    };
    let prometheus = match &config.prometheus_url {
        Some(url) => {
            let prometheus = siphon_pbx_core::system::prometheus::Prometheus::new(url)
                .map_err(|error| format!("cannot reach Prometheus at {url}: {error}"))?;
            Some(Arc::new(prometheus))
        }
        None => None,
    };

    // The TLS proxy the deployment's address rules are loaded into, when this process shares its volume.
    let proxy = match &config.proxy_dir {
        Some(directory) => {
            let directory = siphon_pbx_core::caddy::ProxyDirectory::new(directory.clone())
                .map_err(|error| error.to_string())?;
            tracing::info!(directory = %directory.path().display(), "the deployment's address rules are loaded into the TLS proxy on this directory");
            Some(Arc::new(siphon_pbx_core::proxy_rules::Proxy {
                directory,
                console: public_address.host().clone(),
                storage: config.caddy_storage,
                issuer: config.certificate_issuer,
                // The wildcard certificate's DNS credentials are opened with it for every render.
                master_key: master_key.clone(),
                turns_on_organisation_hosts: config.turn.tls,
                arnacon_domain: config.arnacon.hostname(),
            }))
        }
        None => {
            tracing::info!(
                "no proxy directory is configured, so the deployment's address rules cannot be changed here"
            );
            None
        }
    };
    // Single-organisation mode serves the organisation with this reference, whatever the host. It is not made
    // here: an organisation needs a real dialling plan, which only the operator API's create-by-reference
    // takes (`PUT /api/v1/operator/organisations/by-ref/{reference}`). Until it exists every request answers as
    // a host that is no site does.
    let single_organisation = match &config.single_organisation {
        Some(reference) => {
            tracing::info!(
                reference,
                "single-organisation mode: every host is the organisation with this external reference; until the operator API creates it, nothing is served"
            );
            Some(Arc::<str>::from(reference.as_str()))
        }
        None => None,
    };
    // Checked when the configuration was loaded, so an entry that is not an origin has already stopped the
    // process; said here so an operator reading the log knows which pages may frame the interface.
    let frame_ancestors = config
        .frame_ancestors()
        .map_err(|error| format!("cannot use the frame ancestors: {error}"))?;
    if !frame_ancestors.is_empty() {
        tracing::info!(
            origins = ?frame_ancestors,
            "the web interface may be framed by pages at these origins"
        );
    }
    // Sign-in by a trusted proxy: the secret is read now, so a missing or short one stops the start here.
    let trusted_proxy = match config
        .trusted_proxy()
        .map_err(|error| format!("cannot use the trusted proxy: {error}"))?
    {
        Some((sources, secret)) => {
            tracing::info!(
                networks = ?config.trusted_proxy_sources,
                "sign-in by a trusted proxy: a request from these networks with the proxy's secret is the user its identity headers name, and nobody signs in any other way"
            );
            Some(Arc::new(siphon_pbx_core::trusted_proxy::TrustedProxy::new(
                sources, &secret,
            )))
        }
        None => None,
    };
    let state = AppState {
        database: database.clone(),
        setup: Arc::new(setup_gate),
        public_address,
        secure_cookies: config.secure_cookies(),
        release: RELEASE,
        metrics: Arc::new(Metrics::default()),
        live_calls,
        // One simulation per core: a simulation holds its core until the call it scripts has ended.
        simulations: Arc::new(tokio::sync::Semaphore::new(
            std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
        )),
        token_limits: Arc::new(siphon_pbx_api::TokenLimits::new(
            siphon_pbx_api::TOKEN_REQUESTS_PER_MINUTE,
            std::time::Duration::from_secs(60),
        )),
        sign_in_throttle: Arc::default(),
        trusted_proxies: config.trusted_proxy_networks().into(),
        access_rules,
        geo,
        proxy,
        master_key,
        invite_email_deadline: siphon_pbx_core::invite_email::SEND_DEADLINE,
        registration_token,
        sip_notifier: sip_notifier.clone(),
        trunk_hosts,
        voice_sessions,
        live_call_registry,
        cluster_busy: Arc::clone(&cluster_busy)
            as Arc<dyn siphon_pbx_core::cluster_busy::ClusterBusy>,
        invite_callers: Arc::clone(&invite_callers)
            as Arc<dyn siphon_pbx_core::invite_callers::InviteCallers>,
        queue_lines: Arc::clone(&queue_lines) as Arc<dyn siphon_pbx_core::queue_lines::QueueLines>,
        queue_endpoint: Arc::clone(&queue_endpoint)
            as Arc<dyn siphon_pbx_core::queue_hop::QueueEndpoint>,
        voice_forwarding,
        dialog_presence,
        voice_runtime,
        turn,
        voice_bot_private_networks,
        announcement_destinations,
        identity_providers,
        recording_upload_wake: recording_upload_wake.clone(),
        cdr_delivery_wake: cdr_delivery_wake.clone(),
        sip_admin,
        provisioning_refresh,
        credential_cache,
        media_engine,
        prometheus,
        log_ring,
        operator_dead_peers: Arc::new(siphon_pbx_api::DeadPeers::new(
            siphon_pbx_api::monotonic_clock(),
        )),
        isc_sources: config.isc.trusted_networks().into(),
        originate,
        teams: Arc::new(config.teams.clone()),
        whatsapp: Arc::new(config.whatsapp.clone()),
        // The one the rendered siphon-sip file binds, from the same function and the same environment.
        teams_listener: telephony::teams_sbc(
            &telephony::Namespace::from_environment(),
            &config.teams,
        )
        .map(|sbc| Arc::from(sbc.listen)),
        arnacon: Arc::new(config.arnacon.clone()),
        // The chain verifier where Arnacon is enabled; no pusher yet, so a wake fails closed.
        arnacon_wrapper: Arc::new(siphon_pbx_core::arnacon_wrapper::Wrapper::for_config(
            &config.arnacon,
        )),
        node: registration.node.clone(),
        trunk_ownership,
        retention_fallbacks: siphon_pbx_core::retention::Fallbacks {
            recording_days: config.recording_retention_days,
            capture_days: config.capture_retention_days,
        },
        single_organisation,
        frame_ancestors: frame_ancestors.into(),
        trusted_proxy,
        // The poller of the call events log starts with the first stream a program opens on this node.
        call_event_streams: Arc::default(),
    };
    // The queues ask the cluster which agents are on a call before ringing them; this is what answers, now
    // that the state it reaches the other nodes with exists.
    cluster_busy.set(Arc::new(ClusterBusyView::new(
        state.clone(),
        Arc::clone(&offer_claims),
    )));
    // And what asks another node's call to carry out a transfer a phone rung through this node asked for.
    transfer_relay.set(Arc::new(siphon_pbx_api::ClusterTransferRelay::new(
        state.clone(),
    )));
    // And what reaches the other nodes with a queue's messages, over the same signed requests.
    queue_transport.set(Arc::new(siphon_pbx_api::ClusterQueueTransport::new(
        state.clone(),
    )));
    let metrics = match config.metrics_listen {
        Some(address) => Some(serve_metrics(address, state.clone()).await?),
        None => None,
    };
    let serving_the_cluster = match siphon_pbx_core::session_forwarding::cluster_http_listen(
        config.listen,
        config.cluster_address,
    ) {
        Some(address) => Some(serve_cluster(address, state.clone()).await?),
        None => None,
    };
    // Every node serves the XCAP listener, so a front-end may reach any of them. A token file that is
    // unreadable or malformed stops the process now, not at the first request.
    let serving_xcap = match config.xcap.listen {
        Some(address) => {
            let token = config
                .xcap
                .token()
                .map_err(|error| format!("cannot load the XCAP token: {error}"))?
                .ok_or_else(|| {
                    format!(
                        "{} must name the file holding the XCAP token",
                        siphon_pbx_core::config::environment::XCAP_TOKEN_FILE
                    )
                })?;
            // Likewise the certificate, its key and the client authorities.
            let tls = config
                .xcap
                .tls_server_config()
                .map_err(|error| format!("cannot set up TLS for XCAP: {error}"))?;
            let state =
                siphon_pbx_api::XcapState::new(database.clone(), &token, config.xcap.networks());
            Some(serve_xcap(address, state, tls).await?)
        }
        None => None,
    };
    let collecting = match config.hep_listen {
        Some(address) => {
            capture::collect(
                database.clone(),
                address,
                config.hep_key.clone(),
                siphon_pbx_core::capture::hop::TlsHop::new(
                    config.sip_tls_listen.as_deref(),
                    config.isc.sip_address.as_deref(),
                ),
                config.capture_retention_days,
                Arc::clone(&state.metrics),
            )
            .await?
        }
        None => Vec::new(),
    };
    // Runs whether or not this process takes calls, and whether or not anything has ever been recorded.
    // A deployment that recorded calls and then stopped still has audio to expire, and the retention
    // promise is the deployment's rather than the call-taking half's.
    let sweeping = recording_retention::sweep(
        database.clone(),
        siphon_pbx_core::retention::Fallbacks {
            recording_days: config.recording_retention_days,
            capture_days: config.capture_retention_days,
        },
        recordings_directory(),
        registration.clone(),
        sip_notifier.clone(),
        Arc::clone(&state.metrics),
    );
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .map_err(|error| format!("cannot listen on {}: {error}", config.listen))?;
    tracing::info!("listening on {}", config.listen);
    // Without the admin API nothing waits on this, and an unanswered send is the expected outcome.
    let _ = listening_sender.send(());
    // With the connecting address, which is what a request's client is told from (`ClientAddress`): the
    // sign-in throttle counts per client, and without it every request would be one address's.
    let served = axum::serve(
        listener,
        siphon_pbx_api::router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
    .map_err(|error| format!("the HTTP server failed: {error}"));

    // Calls first: they get a moment to finish while the database is still there to record them.
    let _ = stop_live_calls.send(true);
    if let Some(supervising) = supervising
        && let Err(error) = supervising.await
    {
        tracing::error!(%error, "the live call supervisor ended abnormally");
    }
    for task in collecting {
        task.abort();
    }
    for task in sweeping {
        task.abort();
    }
    if let Some(metrics) = metrics {
        metrics.abort();
    }
    if let Some(serving_the_cluster) = serving_the_cluster {
        serving_the_cluster.abort();
    }
    if let Some(serving_xcap) = serving_xcap {
        serving_xcap.abort();
    }
    heartbeat.abort();
    web_call_sweeping.abort();
    web_call_reconciling.abort();
    if let Some(owning_trunks) = owning_trunks {
        owning_trunks.abort();
    }
    resolving_trunk_hosts.abort();
    if let Some(flushing) = flushing_credentials {
        flushing.abort();
    }
    // A message it was sending stays in the outbox and is sent by the next process to start.
    emailing_voicemail.abort();
    // An upload it was sending stays in the outbox and is sent by the next process to start.
    uploading_recordings.abort();
    // A record it was freezing is still queued and is frozen by the next process to start.
    freezing_cdrs.abort();
    // A delivery it was making stays in the outbox and is made by the next process to start.
    delivering_cdrs.abort();
    if let Some(pruning) = pruning {
        pruning.abort();
    }
    if let Err(error) = instances::deregister(&database, &registration).await {
        tracing::warn!(%error, "could not remove this instance from the registry");
    }
    tracing::info!("siphon-pbx stopped");
    served
}

/// Serve Prometheus metrics and the health check on their own address.
async fn serve_metrics(
    address: std::net::SocketAddr,
    state: AppState,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen for metrics on {address}: {error}"))?;
    tracing::info!("metrics on {address}/metrics");
    Ok(tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, siphon_pbx_api::metrics_router(state)).await {
            tracing::error!(%error, "the metrics server failed");
        }
    }))
}

/// Serve the voice session routes, and nothing else, at this node's cluster address, where another node
/// hands it a bot's request for a session it holds. Only when the main listener does not already cover that
/// address; see `session_forwarding::cluster_http_listen`.
async fn serve_cluster(
    address: std::net::SocketAddr,
    state: AppState,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen for the other nodes on {address}: {error}"))?;
    tracing::info!("voice sessions for the other nodes on {address}");
    Ok(tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, siphon_pbx_api::cluster_router(state)).await {
            tracing::error!(%error, "the server for the other nodes failed");
        }
    }))
}

/// Serve the XCAP server for IMS lines' supplementary services, and nothing else, on its own address. It
/// needs the connecting address, which is what the trusted sources are checked against. With `tls`, every
/// connection is handshaken first (and, when the settings name client authorities, must present a
/// certificate chaining to one); the source and token checks still apply to what is served.
async fn serve_xcap(
    address: std::net::SocketAddr,
    state: siphon_pbx_api::XcapState,
    tls: Option<siphon_pbx_core::xcap_tls::ServerConfig>,
) -> Result<tokio::task::JoinHandle<()>, String> {
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("cannot listen for XCAP on {address}: {error}"))?;
    if let Some(tls) = tls {
        let local_address = listener
            .local_addr()
            .map_err(|error| format!("cannot read the XCAP listener's address: {error}"))?;
        tracing::info!("XCAP on {address} over TLS");
        let connections = siphon_pbx_core::xcap_tls::accept(listener, std::sync::Arc::new(tls));
        return Ok(tokio::spawn(async move {
            if let Err(error) =
                siphon_pbx_api::serve_xcap_accepted(connections, local_address, state).await
            {
                tracing::error!(%error, "the XCAP server failed");
            }
        }));
    }
    tracing::info!("XCAP on {address}");
    Ok(tokio::spawn(async move {
        if let Err(error) = axum::serve(
            listener,
            siphon_pbx_api::xcap_router(state)
                .into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        {
            tracing::error!(%error, "the XCAP server failed");
        }
    }))
}

/// Apply migrations. When an older release still running next to this one would break under a
/// migration, wait for it to finish rather than breaking it.
async fn migrate_when_safe(database: &Database) -> Result<(), String> {
    loop {
        let mut connection = database
            .get()
            .await
            .map_err(|error| format!("cannot reach the database: {error}"))?;
        match migrate(&mut connection, MIGRATIONS).await {
            Ok(report) => {
                tracing::info!(
                    schema = report.schema_version,
                    applied = ?report.applied,
                    "database schema is current"
                );
                return Ok(());
            }
            Err(error @ MigrationError::OlderInstancesRunning { .. }) => {
                tracing::warn!("{error}; checking again in {} s", MIGRATION_RETRY.as_secs());
                drop(connection);
                tokio::time::sleep(MIGRATION_RETRY).await;
            }
            Err(error) => return Err(format!("cannot migrate the database: {error}")),
        }
    }
}

/// Refresh this process's registration and renew or claim the leader lease, every heartbeat.
///
/// The registration first: the claim can wait up to its lock timeout on a sweep the leader is running,
/// and membership must not lapse behind it.
async fn beat(database: Database, registration: instances::Registration, mut leading: bool) {
    loop {
        tokio::time::sleep(instances::HEARTBEAT_EVERY).await;
        if let Err(error) =
            instances::heartbeat(&database, &registration, RELEASE, latest_version()).await
        {
            tracing::warn!(%error, "could not refresh this instance's registration");
        }
        leading = claim_lease(&database, &registration, leading).await;
    }
}

/// Claim or renew the leader lease, say so when this node starts or stops leading, and return whether it
/// leads now. `leading` is what the previous beat found; a claim that could not be answered keeps it.
///
/// This is only the node's own account, for the log. Whether leader-only work may run is decided by
/// the database each time, inside `leader::hold`, so a node that lost the lease cannot start it whatever
/// this says.
async fn claim_lease(
    database: &Database,
    registration: &instances::Registration,
    leading: bool,
) -> bool {
    let now_leading = match leader::claim(database, registration, leader::LEASE).await {
        Ok(leader::Lease::Held) => true,
        Ok(leader::Lease::HeldElsewhere) => false,
        Ok(leader::Lease::Busy) => return leading,
        Err(error) => {
            tracing::warn!(%error, "could not claim or renew the leader lease");
            return leading;
        }
    };
    if now_leading && !leading {
        tracing::info!(node = %registration.node, "this node leads: it runs the deployment-wide sweeps");
    } else if leading && !now_leading {
        tracing::warn!(node = %registration.node, "this node no longer leads: another node holds the lease");
    }
    now_leading
}

/// How often lapsed extension bindings, IMS registrations and spent trunk call slots are swept, so the tables
/// drain.
const PRUNE_EVERY: std::time::Duration = std::time::Duration::from_secs(300);

async fn prune_registrations(database: Database) {
    loop {
        tokio::time::sleep(PRUNE_EVERY).await;
        match siphon_pbx_core::registrations::prune(&database).await {
            Ok(pruned) if pruned > 0 => {
                tracing::debug!(pruned, "swept lapsed extension registrations");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "could not sweep lapsed registrations"),
        }
        match siphon_pbx_core::ims_registrations::prune(&database).await {
            Ok(pruned) if pruned > 0 => {
                tracing::debug!(pruned, "swept IMS registrations that stopped mattering");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "could not sweep IMS registrations"),
        }
        // A limited trunk sweeps its own spent slots each time it is asked for one; this drains a trunk that
        // stopped taking calls, and the slots of a trunk whose limits were lifted.
        match siphon_pbx_core::trunk_slots::prune(&database, jiff::Timestamp::now()).await {
            Ok(pruned) if pruned > 0 => {
                tracing::debug!(pruned, "swept trunk call slots that stopped counting");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "could not sweep trunk call slots"),
        }
    }
}

async fn shutdown_signal() {
    let interrupt = async {
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::error!(%error, "cannot listen for Ctrl-C");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(error) => {
                tracing::error!(%error, "cannot listen for SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
    tracing::info!("shutting down");
}

/// What init-telephony reads out of the database, each part best-effort.
#[derive(Default)]
struct StoredRenderingInputs {
    /// Every network a trunk is configured at, and every SIPREC recording source that is narrow or approved,
    /// which the rendered abuse controls exempt because a carrier cannot clear its own ban score and a
    /// recording client's sessions would otherwise trip the rate limit. Empty when they could not be read.
    trunk_networks: Vec<String>,
    /// The brand's SIP product as stored, `None` when it could not be read: no database, or no `branding`
    /// table yet. `telephony::sip_product` checks it again and decides what is rendered.
    sip_product: Option<String>,
}

/// Read what init-telephony renders from the database, over one connection.
///
/// Best-effort, and it needs no master key. The trunks siphon-sip registers to are **not** read here
/// any more: they are served to siphon-sip by the running server over `/internal/registrants`, which
/// is what lets a trunk added or deleted in the UI be followed without re-rendering this file and
/// restarting siphon-sip. The brand is read here because siphon-sip has no way to be told its name
/// after it starts.
/// Ask the running siphon-sip to read `config_file` again, through the admin API that file names, and
/// say what to do about its answer. Anything that keeps the question from being asked is a restart,
/// which is what reached a changed file before siphon-sip could reload one.
fn ask_siphon_sip_to_reload(config_file: &Path) -> siphon_sip_reload::Verdict {
    let verdict = match std::fs::read_to_string(config_file)
        .map_err(|error| format!("cannot read {}: {error}", config_file.display()))
        .and_then(|rendered| siphon_sip_reload::admin_access(&rendered))
    {
        Ok(access) => match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => {
                siphon_sip_reload::verdict(runtime.block_on(siphon_sip_reload::reload(&access)))
            }
            Err(error) => siphon_sip_reload::Verdict::Restart {
                reason: format!("cannot start the async runtime to ask for a reload: {error}"),
            },
        },
        Err(reason) => siphon_sip_reload::Verdict::Restart {
            reason: format!("siphon-sip cannot be asked to reload: {reason}"),
        },
    };
    // Said as soon as it is known, because the restart that follows drains before it says anything.
    if let siphon_sip_reload::Verdict::Restart { reason } = &verdict {
        eprintln!("{reason}; restarting siphon-sip instead of reloading it");
    }
    verdict
}

async fn stored_rendering_inputs() -> StoredRenderingInputs {
    let config = match Config::load(
        std::env::var_os("SIPHON_PBX_CONFIG")
            .map(PathBuf::from)
            .as_deref(),
        |name| std::env::var(name).ok(),
    ) {
        Ok(config) => config,
        Err(error) => {
            eprintln!(
                "cannot load the configuration to read the trunk networks and the brand; rendering \
                 none and the stock SIP product: {error}"
            );
            return StoredRenderingInputs::default();
        }
    };
    let database = match Database::new(&config.database) {
        Ok(database) => database,
        Err(error) => {
            eprintln!(
                "cannot reach the database to read the trunk networks and the brand; rendering none \
                 and the stock SIP product: {error}"
            );
            return StoredRenderingInputs::default();
        }
    };
    if database.wait_until_reachable(5).await.is_err() {
        eprintln!(
            "the database was not reachable to read the trunk networks and the brand; rendering none \
             and the stock SIP product"
        );
        return StoredRenderingInputs::default();
    }
    // Without this the carrier can be banned by the abuse controls and inbound calling stops.
    let mut trunk_networks = match trunks::peer_networks(&database).await {
        Ok(networks) => networks,
        Err(error) => {
            eprintln!(
                "cannot read the trunk networks, so the abuse controls will not exempt the \
                 carriers: {error}"
            );
            Vec::new()
        }
    };
    // A recording client that sends sessions and keep-alives from one address would otherwise trip the
    // rate limit and have every recording dropped for the length of the ban. Read apart from the trunks so
    // a schema without SIPREC tables (an older install, before it migrates) loses only these.
    match siprec::exempt_networks(&database).await {
        Ok(networks) => {
            for network in networks {
                if !trunk_networks.contains(&network) {
                    trunk_networks.push(network);
                }
            }
            trunk_networks.sort();
        }
        Err(error) => {
            eprintln!(
                "cannot read the SIPREC source networks, so the abuse controls will not exempt \
                 the recording clients: {error}"
            );
        }
    }
    // An older schema has no branding table, and that is an ordinary reason to send the stock product.
    let sip_product = match branding::get(&database).await {
        Ok(brand) => Some(brand.sip_product),
        Err(error) => {
            eprintln!(
                "cannot read the brand, so siphon-sip is rendered with the stock SIP product: {error}"
            );
            None
        }
    };
    StoredRenderingInputs {
        trunk_networks,
        sip_product,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(text: &[&str]) -> Vec<String> {
        text.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn arguments_select_the_command() {
        assert!(matches!(parse(&[]), Ok(Command::Serve { config: None })));
        assert!(matches!(
            parse(&arguments(&["--config", "/etc/siphon-pbx.yaml"])),
            Ok(Command::Serve { config: Some(_) })
        ));
        assert!(matches!(
            parse(&arguments(&["init-secrets", "/secrets"])),
            Ok(Command::InitSecrets { .. })
        ));
        assert!(matches!(
            parse(&arguments(&["init-telephony", "/secrets", "/siphon-sip"])),
            Ok(Command::InitTelephony { .. })
        ));
        assert!(parse(&arguments(&["init-telephony", "/secrets"])).is_err());
        assert!(matches!(
            parse(&arguments(&["init-database"])),
            Ok(Command::InitDatabase)
        ));
        assert!(parse(&arguments(&["init-database", "--now"])).is_err());
        assert!(matches!(
            parse(&arguments(&["apply-telephony", "/siphon-sip"])),
            Ok(Command::ApplyTelephony { .. })
        ));
        assert!(parse(&arguments(&["apply-telephony"])).is_err());
        assert!(parse(&arguments(&["apply-telephony", "--now"])).is_err());
        assert!(matches!(
            parse(&arguments(&["init-proxy", "/proxy"])),
            Ok(Command::InitProxy { directory }) if directory == Path::new("/proxy")
        ));
        assert!(parse(&arguments(&["init-proxy"])).is_err());
        assert!(matches!(
            parse(&arguments(&["proxy", "apply", "/proxy"])),
            Ok(Command::ProxyApply { directory }) if directory == Path::new("/proxy")
        ));
        assert!(parse(&arguments(&["proxy", "apply"])).is_err());
        // There is nothing for a reset to clear until there are operator rules to clear.
        assert!(parse(&arguments(&["proxy", "reset", "/proxy"])).is_err());
        assert!(matches!(
            parse(&arguments(&["proxy", "reset", "--as", "operator@example.com"])),
            Ok(Command::ProxyReset { operator }) if operator == "operator@example.com"
        ));
        assert!(matches!(
            parse(&arguments(&["--version"])),
            Ok(Command::Version)
        ));
        assert!(parse(&arguments(&["--config"])).is_err());
        assert!(parse(&arguments(&["serve", "now"])).is_err());
    }

    #[test]
    fn init_secrets_gives_the_master_key_to_the_images_user_unless_told_otherwise() {
        match parse(&arguments(&["init-secrets", "/secrets"])) {
            Ok(Command::InitSecrets {
                directory,
                key_owner,
            }) => {
                assert_eq!(directory, PathBuf::from("/secrets"));
                assert_eq!(key_owner, 10001);
            }
            other => panic!("expected init-secrets, got {other:?}"),
        }
        match parse(&arguments(&[
            "init-secrets",
            "--key-owner",
            "1000",
            "/srv/secrets",
        ])) {
            Ok(Command::InitSecrets {
                directory,
                key_owner,
            }) => {
                assert_eq!(directory, PathBuf::from("/srv/secrets"));
                assert_eq!(key_owner, 1000);
            }
            other => panic!("expected init-secrets, got {other:?}"),
        }
        for refused in [
            &["init-secrets", "--key-owner", "siphon-pbx", "/secrets"][..],
            &["init-secrets", "--key-owner", "-1", "/secrets"],
            &["init-secrets", "--key-owner", "1000"],
            &["init-secrets", "--key-owner"],
            &["init-secrets", "--owner", "1000", "/secrets"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn reset_password_names_an_operator_or_an_organisations_user() {
        match parse(&arguments(&[
            "reset-password",
            "--operator",
            "operator@example.com",
        ])) {
            Ok(Command::ResetPassword(reset::Account::Operator { email })) => {
                assert_eq!(email, "operator@example.com");
            }
            other => panic!("expected an operator's reset, got {other:?}"),
        }
        match parse(&arguments(&[
            "reset-password",
            "--organisation",
            "Office.Example.com.",
            "admin@example.com",
        ])) {
            Ok(Command::ResetPassword(reset::Account::User { hostname, email })) => {
                assert_eq!(hostname.to_string(), "office.example.com");
                assert_eq!(email, "admin@example.com");
            }
            other => panic!("expected a user's reset, got {other:?}"),
        }
        for refused in [
            &["reset-password"][..],
            &["reset-password", "admin@example.com"],
            &["reset-password", "--operator"],
            &[
                "reset-password",
                "--operator",
                "operator@example.com",
                "again",
            ],
            &["reset-password", "--organisation"],
            &["reset-password", "--organisation", "office.example.com"],
            &[
                "reset-password",
                "--organisation",
                "not a hostname",
                "admin@example.com",
            ],
            &["reset-password", "--user", "admin@example.com"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn reset_sign_in_methods_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "reset-sign-in-methods",
            "--organisation",
            "office.example.com",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::ResetSignInMethods(reset)) => {
                assert_eq!(reset.hostname.to_string(), "office.example.com");
                assert_eq!(reset.operator, "operator@example.com");
            }
            other => panic!("expected a sign-in methods reset, got {other:?}"),
        }
        assert!(parse(&arguments(&["reset-sign-in-methods", "office.example.com"])).is_err());
    }

    #[test]
    fn operator_reset_second_factor_is_a_subcommand_of_operator_and_needs_an_account_and_an_operator()
     {
        match parse(&arguments(&[
            "operator",
            "reset-second-factor",
            "--organisation",
            "office.example.com",
            "member@example.com",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::OperatorResetSecondFactor(reset)) => {
                assert_eq!(reset.operator, "operator@example.com");
                assert!(matches!(
                    reset.account,
                    reset_second_factor::Account::User { .. }
                ));
            }
            other => panic!("expected a second factor reset, got {other:?}"),
        }
        // Beside `operator create`, which is still its own command.
        assert!(matches!(
            parse(&arguments(&[
                "operator",
                "create",
                "--email",
                "a@example.com"
            ])),
            Ok(Command::OperatorCreate(_))
        ));
        assert!(parse(&arguments(&["operator", "reset-second-factor"])).is_err());
        assert!(
            parse(&arguments(&[
                "operator",
                "reset-second-factor",
                "--operator",
                "lost@example.com"
            ]))
            .is_err()
        );
    }

    #[test]
    fn brand_apply_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "brand",
            "apply",
            "/brand",
            "--as",
            "operator@example.com",
            "--check",
        ])) {
            Ok(Command::BrandApply(apply)) => {
                assert_eq!(apply.directory, PathBuf::from("/brand"));
                assert_eq!(apply.operator, "operator@example.com");
                assert_eq!(apply.mode, siphon_pbx_core::brand_apply::Mode::Check);
            }
            other => panic!("expected brand apply, got {other:?}"),
        }
        let without_operator = parse(&arguments(&["brand", "apply", "/brand"]));
        assert!(
            matches!(&without_operator, Err(message) if message.contains("--as")),
            "{without_operator:?}"
        );
        for refused in [&["brand"][..], &["brand", "show", "/brand"]] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn announcement_endpoint_apply_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "announcement-endpoint",
            "apply",
            "/announcement-endpoint",
            "--check",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::AnnouncementEndpointApply(apply)) => {
                assert_eq!(apply.directory, PathBuf::from("/announcement-endpoint"));
                assert_eq!(apply.operator, "operator@example.com");
                assert_eq!(
                    apply.mode,
                    siphon_pbx_core::announcement_endpoint_apply::Mode::Check
                );
            }
            other => panic!("expected announcement-endpoint apply, got {other:?}"),
        }
        let without_operator = parse(&arguments(&[
            "announcement-endpoint",
            "apply",
            "/announcement-endpoint",
        ]));
        assert!(
            matches!(&without_operator, Err(message) if message.contains("--as")),
            "{without_operator:?}"
        );
        for refused in [
            &["announcement-endpoint"][..],
            &["announcement-endpoint", "show", "/announcement-endpoint"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn voice_bot_apply_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "voice-bot",
            "apply",
            "/voice-bot",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::VoiceBotApply(apply)) => {
                assert_eq!(apply.directory, PathBuf::from("/voice-bot"));
                assert_eq!(apply.operator, "operator@example.com");
                assert_eq!(apply.mode, siphon_pbx_core::voice_bot_apply::Mode::Write);
            }
            other => panic!("expected voice-bot apply, got {other:?}"),
        }
        let without_operator = parse(&arguments(&["voice-bot", "apply", "/voice-bot"]));
        assert!(
            matches!(&without_operator, Err(message) if message.contains("--as")),
            "{without_operator:?}"
        );
        for refused in [&["voice-bot"][..], &["voice-bot", "show", "/voice-bot"]] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn cdr_delivery_apply_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "cdr-delivery",
            "apply",
            "/cdr-delivery",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::CdrDeliveryApply(apply)) => {
                assert_eq!(apply.directory, PathBuf::from("/cdr-delivery"));
                assert_eq!(apply.operator, "operator@example.com");
            }
            other => panic!("expected cdr-delivery apply, got {other:?}"),
        }
        let without_operator = parse(&arguments(&["cdr-delivery", "apply", "/cd"]));
        assert!(
            matches!(&without_operator, Err(message) if message.contains("--as")),
            "{without_operator:?}"
        );
        for refused in [&["cdr-delivery"][..], &["cdr-delivery", "show", "/cd"]] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn recording_delivery_apply_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "recording-delivery",
            "apply",
            "/recording-delivery",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::RecordingDeliveryApply(apply)) => {
                assert_eq!(apply.directory, PathBuf::from("/recording-delivery"));
                assert_eq!(apply.operator, "operator@example.com");
            }
            other => panic!("expected recording-delivery apply, got {other:?}"),
        }
        let without_operator = parse(&arguments(&["recording-delivery", "apply", "/rd"]));
        assert!(
            matches!(&without_operator, Err(message) if message.contains("--as")),
            "{without_operator:?}"
        );
        for refused in [
            &["recording-delivery"][..],
            &["recording-delivery", "show", "/rd"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn retention_apply_is_its_own_command_and_needs_an_operator() {
        match parse(&arguments(&[
            "retention",
            "apply",
            "/retention",
            "--as",
            "operator@example.com",
        ])) {
            Ok(Command::RetentionApply(apply)) => {
                assert_eq!(apply.directory, PathBuf::from("/retention"));
                assert_eq!(apply.operator, "operator@example.com");
            }
            other => panic!("expected retention apply, got {other:?}"),
        }
        let without_operator = parse(&arguments(&["retention", "apply", "/r"]));
        assert!(
            matches!(&without_operator, Err(message) if message.contains("--as")),
            "{without_operator:?}"
        );
        for refused in [&["retention"][..], &["retention", "show", "/r"]] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn operator_create_is_its_own_command() {
        match parse(&arguments(&[
            "operator",
            "create",
            "--email",
            "ops@example.com",
        ])) {
            Ok(Command::OperatorCreate(create)) => assert_eq!(create.email, "ops@example.com"),
            other => panic!("expected operator create, got {other:?}"),
        }
        for refused in [
            &["operator"][..],
            &["operator", "create"],
            &["operator", "list"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn operator_token_issue_is_its_own_command() {
        match parse(&arguments(&[
            "operator-token",
            "issue",
            "--as",
            "operator@example.com",
            "--scope",
            "organisations:write",
            "--out",
            "/out/token",
        ])) {
            Ok(Command::OperatorTokenIssue(issue)) => {
                assert_eq!(issue.operator, "operator@example.com");
                assert_eq!(issue.out, PathBuf::from("/out/token"));
            }
            other => panic!("expected operator-token issue, got {other:?}"),
        }
        for refused in [
            &["operator-token"][..],
            &["operator-token", "list"],
            &["operator-token", "issue"],
        ] {
            assert!(parse(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn probe_takes_urls_and_an_optional_wait() {
        match parse(&arguments(&["probe", "http://127.0.0.1:9091/readyz"])) {
            Ok(Command::Probe { wait, urls }) => {
                assert_eq!(wait, probe::DEFAULT_WAIT);
                assert_eq!(urls, vec!["http://127.0.0.1:9091/readyz"]);
            }
            other => panic!("expected a probe, got {other:?}"),
        }
        match parse(&arguments(&[
            "probe",
            "--wait",
            "90",
            "http://127.0.0.1:9091/readyz",
            "http://127.0.0.1:8888/metrics",
        ])) {
            Ok(Command::Probe { wait, urls }) => {
                assert_eq!(wait, Duration::from_secs(90));
                assert_eq!(urls.len(), 2);
            }
            other => panic!("expected a probe, got {other:?}"),
        }
        assert!(parse(&arguments(&["probe"])).is_err());
        assert!(matches!(
            parse(&arguments(&["fax-rasteriser", "serve", "--socket", "/run/fax/socket"])),
            Ok(Command::FaxRasteriser { socket }) if socket == Path::new("/run/fax/socket")
        ));
        for wrong in [
            &["fax-rasteriser"][..],
            &["fax-rasteriser", "serve"],
            &["fax-rasteriser", "serve", "--socket"],
            &["fax-rasteriser", "start", "--socket", "/run/fax/socket"],
            &["fax-rasteriser", "serve", "--path", "/run/fax/socket"],
        ] {
            assert!(parse(&arguments(wrong)).is_err(), "{wrong:?}");
        }
        assert!(parse(&arguments(&["probe", "--wait", "90"])).is_err());
        assert!(
            parse(&arguments(&[
                "probe",
                "--wait",
                "soon",
                "http://127.0.0.1:1/"
            ]))
            .is_err()
        );
    }
}
