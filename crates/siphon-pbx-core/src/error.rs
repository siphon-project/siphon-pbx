//! The one error type of the core crate. The API maps each variant to an HTTP status.

/// What went wrong in a core operation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Postgres failed or could not be reached. Said with what Postgres said: the client's own text for a
    /// server error is the bare "db error", which names neither the statement's fault nor the constraint.
    #[error("database error: {}", described(.0))]
    Database(#[from] tokio_postgres::Error),
    /// The thing asked for does not exist (for this tenant).
    #[error("{0} not found")]
    NotFound(&'static str),
    /// The request is well-formed but clashes with what exists: a duplicate name, a stale
    /// revision, a prompt still used by a flow.
    #[error("{0}")]
    Conflict(String),
    /// The request itself is wrong: an empty name, a number out of range, a file that is not a WAV.
    #[error("{0}")]
    Invalid(String),
    /// One of a voice bot's audio settings was refused, by name: what it takes and what was wrong.
    #[error(transparent)]
    AudioSetting(#[from] crate::voice_bot_audio::AudioRefusal),
    /// Something stored could not be read back. Never the caller's fault.
    #[error("stored {what} could not be read: {reason}")]
    Corrupt { what: &'static str, reason: String },
    /// The operating system's random number generator failed.
    #[error("the system random number generator failed")]
    Random,
    /// Something sealed under the master key has to be stored or read, and no master key is configured.
    #[error(
        "the master key is missing: without it an authenticator app's secret can be neither stored nor checked; configure master_key_file (init-secrets creates the key)"
    )]
    MasterKeyMissing,
    /// An operator tried to change a record while it holds a sealed secret: a trunk's password, an AI
    /// provider's key, the voice bot's secret. Only the organisation's own user may change such a record,
    /// because everything about it (the host, the port, the transport, the base URL, the kind) decides
    /// where the secret is sent next.
    #[error(
        "{0} holds a stored secret, so only the organisation can change it: it decides where the secret is sent"
    )]
    HoldsASecret(&'static str),
    /// An operator token without the scope for a secret tried to set, replace or clear one, or to move a
    /// record that holds one, which would send it elsewhere. Carries the scope that would allow it.
    #[error(
        "this change sets, replaces or clears a stored secret, or moves a record that holds one, and the operator token does not have the {0} scope"
    )]
    NeedsSecretScope(&'static str),
    /// A change to a flow's published version was refused because the flow's draft is not that version: an
    /// administrator has unpublished edits, or the flow has never been published, and publishing the change
    /// would publish those with it or replace them. Carries what to tell the caller.
    #[error("{0}")]
    DraftPending(String),
    /// The flow the request would create exists already, so nothing was written. Carries its id, so a retry
    /// of the same request recognises the flow it made.
    #[error("a flow named \u{201c}{name}\u{201d} already exists in this organisation")]
    FlowExists { id: crate::FlowId, name: String },
    /// The deployment has no voice bot, so a flow handing calls to it would have nothing to hand them to.
    #[error(
        "this deployment has no voice bot, so a flow that hands every call to it cannot be applied; the operator sets one first"
    )]
    NoDeploymentVoiceBot,
    /// A change to the bot a flow hands calls to was asked of a flow that has no Voice bot block, so there is
    /// no bot to change.
    #[error(
        "this flow has no Voice bot block, so there is no bot to change: the block was removed, or this is not the flow that hands calls to a bot"
    )]
    NoVoiceBlock,
    /// The operator asked for new organisations' calls to be recorded and no recording notice is stored, so
    /// there would be nothing to tell the caller before recording starts.
    #[error(
        "new organisations cannot be set to record calls while no recording notice is uploaded: upload the notice first"
    )]
    RecordingNoticeMissing,
    /// The operator tried to remove the recording notice while the default-flow template plays it: new
    /// organisations would then fail to be created.
    #[error(
        "the default flow template plays the recording notice: clear the template, or choose one that does not, before removing the notice"
    )]
    NoticeUsedByDefaultFlowTemplate,
    /// A flow cannot be the deployment's default-flow template, each reason by a machine code and in words.
    #[error("this flow cannot be the default flow template: {}", crate::default_flow_template::summary(.0))]
    TemplateRefused(Vec<crate::default_flow_template::Refusal>),
    /// An operator acting as an organisation tried to change what one of its voice bots is told about the
    /// organisation's callers. Who called and on which number is the organisation's to disclose, so only its
    /// own administrator may widen or narrow it.
    #[error(
        "what a voice bot or an announcement endpoint is told about the organisation's calls is the organisation's to decide, so only its own administrator can change it"
    )]
    DisclosureInAView,
    /// An organisation tried to add a voice bot of its own while the deployment's operator lets
    /// organisations use only the bot it provides.
    #[error(
        "the operator lets organisations use only the voice bot it provides (the operator setting \u{201c}organisations may add their own voice bot\u{201d} is off), so this organisation cannot add one"
    )]
    OrganisationBotsNotAllowed,
    /// An organisation tried to set a translator of its own while the deployment's operator lets organisations
    /// use only the translator it provides.
    #[error(
        "the operator lets organisations use only the translator it provides (the operator setting \u{201c}organisations may add their own translator\u{201d} is off), so this organisation cannot set one"
    )]
    OrganisationTranslatorsNotAllowed,
    /// An organisation tried to add an announcement endpoint of its own (or move one it has) while the
    /// deployment's operator lets organisations use only the endpoint it provides.
    #[error(
        "the operator lets organisations use only the announcement endpoint it provides (the operator setting \u{201c}organisations may add their own announcement endpoint\u{201d} is off), so this organisation cannot add one or change an address"
    )]
    OrganisationEndpointsNotAllowed,
    /// An organisation tried to let its voice bot send a caller to any number while the deployment's operator
    /// forbids it for every organisation.
    #[error(
        "the operator does not let organisations allow their voice bot to send a caller to any number, so this organisation cannot turn it on; its named destinations are unaffected"
    )]
    AnyNumberNotAllowed,
    /// A change would leave an account that must have a second factor without one: switching its last factor
    /// off, deleting its last passkey, or lifting a requirement the deployment makes. Carries the reason.
    #[error("{0}")]
    SecondFactorRequired(&'static str),
    /// An administrator tried to require a second factor of their organisation without having one
    /// themselves, which would restrict their own session to enrolling once their grace ran out.
    #[error(
        "set up two-step sign-in or a passkey for your own account first: requiring it of the organisation would otherwise lock you out of everything but enrolling"
    )]
    EnrolFirst,
    /// Too many wrong passwords for one account have locked its password sign-in ([`crate::password_lockout`]).
    /// Nothing was checked, so the reply is the same whether the password sent was right or wrong, and for an
    /// address that is no account. Carries how long until the lock ends.
    #[error("too many wrong passwords have locked password sign-in for this account")]
    AccountLocked { retry_after: std::time::Duration },
    /// A change to an organisation's access rules would refuse the address the change was asked from, so
    /// whoever asked could not reach the organisation to undo it.
    #[error(
        "these access rules would refuse {0}, the address this change was made from, so nobody here could undo it: allow that address first, or make the change from an address the rules still allow"
    )]
    WouldRefuseTheRequester(std::net::IpAddr),
    /// A geo rule was written for a dimension whose database (the file named) is not loaded, so it could not
    /// decide anything.
    #[error(
        "no {0} is loaded from the geo directory, so a rule that needs it would decide nothing; put the database there (it is reloaded within a minute) and try again"
    )]
    GeoDatabaseMissing(&'static str),
    /// The TLS proxy refused the configuration rendered for a change, could not be reached, or its file could
    /// not be written. The change was not kept, and the proxy is still on what it ran.
    #[error("{0}")]
    Proxy(#[from] crate::caddy::ProxyError),
    /// A change to the proxy's address rules or wildcard certificate was asked of a siphon-pbx that has no
    /// proxy directory, so the change could reach no proxy.
    #[error(
        "this siphon-pbx has no proxy directory (SIPHON_PBX_PROXY_DIR), so the change could reach no proxy; it needs the TLS layer, docker-compose.tls.yml"
    )]
    ProxyNotConfigured,
}

/// A core result.
pub type Result<T> = std::result::Result<T, Error>;

/// The SQLSTATE Postgres reports for a unique constraint violation.
const UNIQUE_VIOLATION: &str = "23505";
/// The SQLSTATE Postgres reports for a foreign key violation.
const FOREIGN_KEY_VIOLATION: &str = "23503";
/// The SQLSTATE Postgres reports for an exclusion constraint violation.
const EXCLUSION_VIOLATION: &str = "23P01";

/// Whether `error` is a unique constraint violation.
pub(crate) fn is_unique_violation(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| code.code() == UNIQUE_VIOLATION)
}

/// Whether `error` is a foreign key violation.
pub(crate) fn is_foreign_key_violation(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| code.code() == FOREIGN_KEY_VIOLATION)
}

/// Whether `error` is an exclusion constraint violation.
pub(crate) fn is_exclusion_violation(error: &tokio_postgres::Error) -> bool {
    error
        .code()
        .is_some_and(|code| code.code() == EXCLUSION_VIOLATION)
}

/// A Postgres error as a line for a log: the server's message, detail and constraint where it gave them.
fn described(error: &tokio_postgres::Error) -> String {
    match error.as_db_error() {
        Some(database) => {
            let mut text = format!("{} ({})", database.message(), database.code().code());
            if let Some(detail) = database.detail() {
                text.push_str(": ");
                text.push_str(detail);
            }
            text
        }
        None => error.to_string(),
    }
}

/// Turn a unique violation into a [`Error::Conflict`] with `message`; pass anything else through.
pub(crate) fn conflict_on_duplicate(
    message: impl FnOnce() -> String,
) -> impl FnOnce(tokio_postgres::Error) -> Error {
    move |error| {
        if is_unique_violation(&error) {
            Error::Conflict(message())
        } else {
            Error::Database(error)
        }
    }
}

/// Read a JSON document stored by this crate.
pub(crate) fn parse_stored<T: serde::de::DeserializeOwned>(
    what: &'static str,
    json: &str,
) -> Result<T> {
    serde_json::from_str(json).map_err(|error| Error::Corrupt {
        what,
        reason: error.to_string(),
    })
}

/// Write a document for storage. Serializing the crate's own types cannot fail; if it ever did,
/// the error says so rather than storing something partial.
pub(crate) fn to_stored<T: serde::Serialize>(what: &'static str, value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|error| Error::Corrupt {
        what,
        reason: error.to_string(),
    })
}
