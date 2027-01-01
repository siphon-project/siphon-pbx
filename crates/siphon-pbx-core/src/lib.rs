//! Configuration, domain and Postgres storage for siphon-pbx.
//!
//! Every function that touches the PBX's configuration takes the [`TenantId`] it acts for: one
//! siphon-pbx serves several organisations, each on its own hostnames. Documents the flow crate
//! defines (a [`siphon_pbx_flow::model::Flow`], a schedule, queue settings) are stored as the JSON
//! the API exchanges and read back through the same serde definitions, so there is one shape for
//! each.

pub mod access;
pub mod access_rules;
pub mod accounts;
pub mod ai;
pub mod announcement_audio;
pub mod announcement_endpoint_apply;
pub mod announcement_endpoints;
pub mod api_tokens;
pub mod apply_directory;
pub mod arnacon;
pub mod arnacon_abi;
pub mod arnacon_chain;
pub mod arnacon_config;
pub mod arnacon_notifier;
pub mod arnacon_push;
pub mod arnacon_signature;
pub mod arnacon_wrapper;
pub mod audit;
pub mod base64_standard;
pub mod base64url;
pub mod bot_pools;
pub mod bot_prepare;
pub mod brand_apply;
pub mod branding;
pub mod caddy;
pub mod call_context;
pub mod call_events;
pub mod call_history;
pub mod call_join;
pub mod call_recordings;
pub mod calls;
pub mod capture;
pub mod carrier_networks;
pub mod cbor;
pub mod cdr;
pub mod cdr_delivery;
pub mod cdr_delivery_apply;
pub mod cdr_freeze;
pub mod cdr_webhook;
pub mod cluster_busy;
pub mod cluster_hop;
pub mod cluster_request;
pub mod config;
pub mod cose;
pub mod counts;
pub mod credential_changes;
pub mod database_roles;
pub mod db;
pub mod default_flow_template;
pub mod default_outbound_flow;
pub mod default_placed_flow;
pub mod deployment_announcement_endpoint;
pub mod deployment_voice_bot;
pub mod destination_state;
pub mod dialog_info;
pub mod dialog_presence;
pub mod directory;
pub mod error;
pub mod extensions;
pub mod fax;
pub mod feature_codes;
#[cfg(any(test, feature = "postgres-tests"))]
pub mod file_server;
pub mod flow_extras;
pub mod flows;
pub mod frame_ancestors;
pub mod geo;
pub mod hostnames;
pub mod https;
pub mod identity_providers;
pub mod ims_lines;
pub mod ims_registrations;
pub mod instances;
pub mod invite_callers;
pub mod invite_email;
pub mod invites;
pub mod jose;
pub mod leader;
pub mod linphone;
pub mod live_call_registry;
pub mod live_calls;
pub mod locale;
pub mod logging;
pub mod mail;
pub mod mailboxes;
pub mod message_waiting;
pub mod migrate;
pub mod multipart;
pub mod name_addr;
pub mod new_organisation_flow;
pub mod numbers;
pub mod offer_claims;
pub mod ogg_opus;
pub mod oidc;
#[cfg(any(test, feature = "postgres-tests"))]
pub mod oidc_double;
pub mod operator_tokens;
pub mod operators;
pub mod organisation;
pub mod originate;
pub mod outbound_proxy;
pub mod outbox;
pub mod passkeys;
pub mod password;
pub mod password_lockout;
pub mod permissions;
pub mod prompts;
pub mod provisioning;
pub mod proxy_rules;
pub mod queue_agents;
pub mod queue_counts;
pub mod queue_hop;
pub mod queue_leases;
pub mod queue_lines;
pub mod queues;
pub mod recording_delivery;
pub mod recording_delivery_apply;
pub mod recording_upload;
pub mod references;
pub mod registration_user;
pub mod registrations;
pub mod remote_audio;
pub mod retention;
pub mod retention_apply;
pub mod retention_sweep;
pub mod schedules;
pub mod seal;
pub mod second_factor;
pub mod second_factor_policy;
pub mod security_policy;
pub mod session_forwarding;
pub mod sessions;
pub mod setup;
pub mod simservs;
pub mod sip_credentials;
pub mod siphon_sip;
pub mod siphon_sip_reload;
pub mod siprec;
#[cfg(any(test, feature = "postgres-tests"))]
pub mod smtp_sink;
pub mod storage;
pub mod system;
pub mod teams;
pub mod tenants;
#[cfg(feature = "postgres-tests")]
pub mod testing;
pub mod time;
pub mod toggles;
pub mod totp;
pub mod transcribers;
pub mod transcripts;
pub mod transfer_destinations;
pub mod transfer_relay;
pub mod translation_limits;
pub mod translation_sessions;
pub mod translators;
pub mod trunk_hosts;
pub mod trunk_ownership;
pub mod trunk_slots;
pub mod trunks;
pub mod trusted_proxy;
pub mod turn_config;
pub mod turn_credentials;
pub mod users;
pub mod views;
pub mod voice_bot_apply;
pub mod voice_bot_audio;
pub mod voice_bot_instance;
pub mod voice_bot_media;
pub mod voice_bots;
pub mod voice_sessions;
pub mod voicemail;
pub mod voicemail_email;
pub mod wav;
pub mod web_calls;
pub mod webauthn;
pub mod websocket_origins;
pub mod whatsapp;
pub mod wildcard_certificate;
pub mod xcap_tls;

use serde::{Deserialize, Serialize};

pub use error::{Error, Result};

macro_rules! uuid_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wrap an identifier read from the database.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The identifier as text.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}

uuid_id!(
    /// The organisation a piece of configuration belongs to.
    TenantId
);
uuid_id!(
    /// A user of an organisation: an administrator or a member.
    UserId
);
uuid_id!(
    /// A call flow (all its versions share it).
    FlowId
);
// A flow's id is the storage's, and the flow crate has one of its own that a go-to-flow block names, so the
// two are converted at the boundary rather than one being used for the other.
impl From<&FlowId> for siphon_pbx_flow::ids::FlowId {
    fn from(id: &FlowId) -> Self {
        Self::new(id.as_str())
    }
}

impl From<&siphon_pbx_flow::ids::FlowId> for FlowId {
    fn from(id: &siphon_pbx_flow::ids::FlowId) -> Self {
        Self::new(id.as_str())
    }
}

uuid_id!(
    /// An operator account: it runs the system, not one organisation on it.
    OperatorId
);
uuid_id!(
    /// An API token of an organisation.
    ApiTokenId
);
uuid_id!(
    /// An API token an operator issued, which acts as that operator at the operator address.
    OperatorTokenId
);
uuid_id!(
    /// A permission group of an organisation: a named set of console sections its members may manage.
    PermissionGroupId
);
uuid_id!(
    /// A passkey of a user or an operator.
    PasskeyId
);
uuid_id!(
    /// A trunk of an organisation.
    TrunkId
);
uuid_id!(
    /// A number or block of numbers an organisation owns ([`numbers`]).
    OrganisationNumberId
);
uuid_id!(
    /// An AI provider an organisation has configured.
    AiProviderId
);
uuid_id!(
    /// A voice bot of an organisation. An organisation may have several, and a flow's voice block names
    /// the one it wants by this rather than by name, so renaming a bot leaves every published flow
    /// pointing at the same bot.
    VoiceBotId
);
uuid_id!(
    /// An announcement endpoint of an organisation: an HTTPS address a remote announcement asks for the
    /// audio to play, named in a flow by this rather than by name.
    AnnouncementEndpointId
);
uuid_id!(
    /// A voice an organisation has set up on one of its AI providers.
    AiVoiceId
);
uuid_id!(
    /// One of an organisation's own rules about which addresses may use its web interface.
    AccessRuleId
);
uuid_id!(
    /// A model an organisation has set up on one of its AI providers, for recognising speech or for
    /// asking a language model. A voice is [`AiVoiceId`]: it carries a voice identifier beside its model
    /// and the prompt editor reads it by itself.
    AiModelId
);

/// Whether `text` is a UUID in its canonical hyphenated form. Identifiers in URLs are checked with
/// this before they reach a query, so a malformed one is "not found" rather than a database error.
pub fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// A name for something an administrator creates: trimmed, not empty, at most 80 characters.
pub(crate) fn clean_name(what: &str, name: &str) -> Result<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(format!("the {what} needs a name")));
    }
    if trimmed.chars().count() > 80 {
        return Err(Error::Invalid(format!(
            "the {what}'s name may have at most 80 characters"
        )));
    }
    Ok(trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_canonical_uuids_pass() {
        assert!(is_uuid("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b"));
        assert!(is_uuid("0B6C3F5E-2A4D-4E0F-9A4B-1C2D3E4F5A6B"));
        assert!(!is_uuid("0b6c3f5e2a4d4e0f9a4b1c2d3e4f5a6b"));
        assert!(!is_uuid("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6"));
        assert!(!is_uuid("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6g"));
        assert!(!is_uuid("../../etc/passwd"));
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(clean_name("queue", "  Sales ").expect("valid"), "Sales");
        assert!(clean_name("queue", "   ").is_err());
        assert!(clean_name("queue", &"x".repeat(81)).is_err());
    }
}
