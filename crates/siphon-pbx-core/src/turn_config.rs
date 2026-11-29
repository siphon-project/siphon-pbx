//! The `turn:` section of the process configuration, and the three variables that set it.

use std::path::PathBuf;

use serde::Deserialize;

use crate::config::ConfigError;
use crate::turn_credentials::{
    DEFAULT_CREDENTIAL_TTL_SECS, MAX_CREDENTIAL_TTL_SECS, MIN_CREDENTIAL_TTL_SECS,
    ORGANISATION_HOST_URI, TurnSecret, TurnSettings, check_uri,
};

pub const TURN_SECRET_FILE: &str = "SIPHON_PBX_TURN_SECRET_FILE";
pub const TURN_URIS: &str = "SIPHON_PBX_TURN_URIS";
pub const TURN_CREDENTIAL_TTL_SECS: &str = "SIPHON_PBX_TURN_CREDENTIAL_TTL_SECS";
pub const TURN_TLS: &str = "SIPHON_PBX_TURN_TLS";

/// The TURN relay browsers are given credentials for: siphon-rtp's built-in TURN server, which authenticates
/// time-limited credentials minted from a secret it shares with siphon-pbx.
///
/// Set by the TURN overlay and by nothing else. Unset, as it is by default, the `ice-servers` route answers
/// an empty list and a browser relies on host and reflexive candidates alone.
///
/// The secret and the URIs come as a pair: a secret with nowhere to use it, or URIs with no secret to
/// mint under, is refused at start rather than half-applied.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnConfig {
    /// A file holding the secret siphon-rtp's `--turn-secret-file` names; `init-secrets` creates it.
    #[serde(default)]
    pub secret_file: Option<PathBuf>,
    /// The URIs this node's relay is reached at, as a browser is told them: `stun:`, `turn:` or `turns:`,
    /// with an optional `?transport=udp` or `?transport=tcp`. Written to this node's row in the instance
    /// registry, so every live node's are known.
    #[serde(default)]
    pub uris: Vec<String>,
    /// Serve `turns:` (TURN over TLS) on every organisation's own host, on the port its WSS address uses (443): a
    /// browser is handed `turns:<the host it opened /sip on>:443?transport=tcp`, and the TLS proxy tells a TURN
    /// stream from HTTP on that port once the TLS is terminated. Added to the URIs this node registers beside
    /// `uris`; with none of those it is the only one, which is how a deployment with no public 3478 runs.
    #[serde(default)]
    pub tls: bool,
    /// How long a credential is good for, in seconds.
    #[serde(default = "default_turn_credential_ttl_secs")]
    pub credential_ttl_secs: u64,
}

fn default_turn_credential_ttl_secs() -> u64 {
    DEFAULT_CREDENTIAL_TTL_SECS
}

impl Default for TurnConfig {
    fn default() -> Self {
        Self {
            secret_file: None,
            uris: Vec::new(),
            tls: false,
            credential_ttl_secs: default_turn_credential_ttl_secs(),
        }
    }
}

/// Say in the log whether browsers are given TURN credentials.
pub fn announce(settings: Option<&TurnSettings>) {
    match settings {
        Some(settings) => tracing::info!(
            uris = ?settings.uris(),
            credential_ttl_secs = settings.credential_ttl_secs(),
            "browsers are given TURN credentials"
        ),
        None => tracing::info!(
            "no TURN relay is configured ({TURN_SECRET_FILE}), so browsers use host and reflexive candidates only"
        ),
    }
}

impl TurnConfig {
    /// Apply the environment on top of the file. Blank is unset: the compose layer passes all three through,
    /// empty without the TURN overlay.
    pub(crate) fn apply_environment(
        &mut self,
        lookup: &impl Fn(&str) -> Option<String>,
    ) -> Result<(), ConfigError> {
        let set = |variable: &str| lookup(variable).filter(|value| !value.trim().is_empty());
        if let Some(path) = set(TURN_SECRET_FILE) {
            self.secret_file = Some(PathBuf::from(path));
        }
        if let Some(uris) = set(TURN_URIS).as_deref().and_then(crate::config::listed) {
            self.uris = uris;
        }
        if let Some(value) = set(TURN_TLS) {
            self.tls = match value.trim() {
                "true" => true,
                "false" => false,
                other => {
                    return Err(ConfigError::Environment {
                        variable: TURN_TLS,
                        reason: format!("{other:?} is not true or false"),
                    });
                }
            };
        }
        if let Some(seconds) = set(TURN_CREDENTIAL_TTL_SECS) {
            self.credential_ttl_secs =
                seconds
                    .trim()
                    .parse()
                    .map_err(|_| ConfigError::Environment {
                        variable: TURN_CREDENTIAL_TTL_SECS,
                        reason: format!("{:?} is not a number of seconds", seconds.trim()),
                    })?;
        }
        Ok(())
    }

    /// Every URI this node's relay is reached at: `uris`, then the organisation-host `turns:` one when [`Self::tls`]
    /// is set (a placeholder, [`ORGANISATION_HOST_URI`], that each answer fills in with the host it is given on).
    /// What is registered with the heartbeat and handed to a browser.
    pub fn effective_uris(&self) -> Vec<String> {
        let mut uris = self.uris.clone();
        if self.tls {
            uris.push(ORGANISATION_HOST_URI.to_owned());
        }
        uris
    }

    /// What this deployment mints TURN credentials with, or `None` where it runs no relay.
    ///
    /// Both halves or neither (the check made when the configuration loads refuses the rest when the configuration loads). A
    /// secret file that cannot be read, or that is empty, stops the process now rather than at the first
    /// browser's request.
    pub fn settings(&self) -> Result<Option<TurnSettings>, ConfigError> {
        self.check()?;
        let Some(path) = &self.secret_file else {
            return Ok(None);
        };
        let secret =
            TurnSecret::from_file(path).map_err(|error| ConfigError::Invalid(error.to_string()))?;
        TurnSettings::new(secret, self.effective_uris(), self.credential_ttl_secs)
            .map(Some)
            .map_err(|error| ConfigError::Invalid(error.to_string()))
    }

    /// Refuse half a setting, a malformed URI and a lifetime out of range, without reading the secret.
    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        match (&self.secret_file, self.effective_uris().is_empty()) {
            (None, true) => {}
            (Some(_), true) => {
                return Err(ConfigError::Invalid(format!(
                    "{} is set without {} or {}: a secret with no URI names nowhere to use it",
                    TURN_SECRET_FILE, TURN_URIS, TURN_TLS
                )));
            }
            (None, false) => {
                return Err(ConfigError::Invalid(format!(
                    "{} or {} is set without {}: nothing could mint a credential for them",
                    TURN_URIS, TURN_TLS, TURN_SECRET_FILE
                )));
            }
            (Some(_), false) => {
                for uri in &self.effective_uris() {
                    check_uri(uri)
                        .map_err(|error| ConfigError::Invalid(format!("{}: {error}", TURN_URIS)))?;
                }
            }
        }
        if !(MIN_CREDENTIAL_TTL_SECS..=MAX_CREDENTIAL_TTL_SECS).contains(&self.credential_ttl_secs)
        {
            return Err(ConfigError::Invalid(format!(
                "{} is {}: it must be between {} and {} seconds",
                TURN_CREDENTIAL_TTL_SECS,
                self.credential_ttl_secs,
                MIN_CREDENTIAL_TTL_SECS,
                MAX_CREDENTIAL_TTL_SECS
            )));
        }
        Ok(())
    }
}
