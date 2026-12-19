//! `/directory`: what the flow designer picks from, and nothing else.
//!
//! Every list the designer needs (prompts, queues, schedules, extensions, trunks, voice bots, ...) is behind
//! the section that manages it, so a member granted only `flows` could open the designer and pick nothing.
//! This one read-only route answers with just the ids and names (and the few fields a picker shows) of all
//! of them, gated on `flows`. It carries no setting, address, credential or secret, and none of the
//! per-resource routes is opened to `flows`: to change a prompt, a trunk or a bot, or to read any of their
//! settings, the member needs the section that owns it.

use axum::Json;
use axum::extract::State;
use serde::Serialize;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::{
    announcement_endpoints, deployment_announcement_endpoint, deployment_voice_bot, extensions,
    feature_codes, flows, mailboxes, prompts, queues, schedules, toggles, transfer_destinations,
    trunks, voice_bots,
};
use siphon_pbx_flow::model::FlowDirection;

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::Acting;

#[derive(Serialize)]
pub struct ExtensionChoice {
    number: String,
    name: String,
    mailbox: Option<String>,
}

#[derive(Serialize)]
pub struct PromptChoice {
    id: String,
    name: String,
    duration_ms: u64,
}

#[derive(Serialize)]
pub struct MailboxChoice {
    id: String,
    name: String,
    extension: Option<String>,
    /// Whether it has a greeting of its own: the designer says so on a divert's card.
    has_greeting: bool,
}

/// A schedule as a card shows it: its name, its opening hours in words and how many holidays it lists.
#[derive(Serialize)]
pub struct ScheduleChoice {
    id: String,
    name: String,
    summary: Vec<String>,
    holidays: usize,
}

/// A queue as a card and the simulator show it: its name, who staffs it and how long a caller waits.
#[derive(Serialize)]
pub struct QueueChoice {
    id: String,
    name: String,
    /// The extension numbers of its phone agents.
    members: Vec<String>,
    /// The ids of its voice bot agents.
    bots: Vec<String>,
    max_wait_secs: u32,
}

#[derive(Serialize)]
pub struct Named {
    id: String,
    name: String,
}

#[derive(Serialize)]
pub struct ToggleChoice {
    id: String,
    name: String,
    on: bool,
}

#[derive(Serialize)]
pub struct FeatureCodeChoice {
    code: String,
    name: String,
}

#[derive(Serialize)]
pub struct TransferChoice {
    name: String,
    description: String,
}

#[derive(Serialize)]
pub struct ProvidedBotChoice {
    name: String,
    organisations_may_add_bots: bool,
}

/// A flow as a go-to-flow block's picker shows it: its name, which way its calls go and the version that
/// is live, which a hand-over needs one of.
#[derive(Serialize)]
pub struct FlowChoice {
    id: String,
    name: String,
    direction: FlowDirection,
    live_version: Option<i32>,
    /// Whether it is the organisation's default outbound flow, so the choices say it as the flow list does.
    default_outbound: bool,
}

/// The announcement endpoint the deployment provides, as a block names it: its id and name, and whether
/// the organisation may add endpoints of its own. Nothing about where it is or what it is signed with.
#[derive(Serialize)]
pub struct ProvidedEndpointChoice {
    id: String,
    name: String,
    organisations_may_add_endpoints: bool,
}

/// Everything a flow can name, by id and name.
#[derive(Serialize)]
pub struct Choices {
    extensions: Vec<ExtensionChoice>,
    prompts: Vec<PromptChoice>,
    mailboxes: Vec<MailboxChoice>,
    schedules: Vec<ScheduleChoice>,
    toggles: Vec<ToggleChoice>,
    feature_codes: Vec<FeatureCodeChoice>,
    queues: Vec<QueueChoice>,
    trunks: Vec<Named>,
    voice_bots: Vec<Named>,
    announcement_endpoints: Vec<Named>,
    provided_announcement_endpoint: Option<ProvidedEndpointChoice>,
    provided_voice_bot: Option<ProvidedBotChoice>,
    transfer_destinations: Vec<TransferChoice>,
    flows: Vec<FlowChoice>,
    /// The numbers the organisation owns, which an inbound block may claim and a fixed caller ID is chosen
    /// from. The numbers only: which trunk holds each, and its label, are the Trunks section's.
    numbers: Vec<siphon_pbx_core::numbers::NumberChoice>,
}

pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Flows>,
) -> ApiResult<Json<Choices>> {
    let database = &state.database;
    let tenant = acting.organisation();
    let named = |id: String, name: String| Named { id, name };
    Ok(Json(Choices {
        extensions: extensions::list(database, tenant)
            .await?
            .into_iter()
            .map(|extension| ExtensionChoice {
                number: extension.number.to_string(),
                name: extension.name,
                mailbox: extension.mailbox.map(|mailbox| mailbox.to_string()),
            })
            .collect(),
        prompts: prompts::list(database, tenant)
            .await?
            .into_iter()
            .map(|prompt| PromptChoice {
                id: prompt.id.to_string(),
                name: prompt.name,
                duration_ms: prompt.duration_ms,
            })
            .collect(),
        mailboxes: mailboxes::list(database, &Viewer::Everything(tenant.clone()))
            .await?
            .into_iter()
            .map(|mailbox| MailboxChoice {
                id: mailbox.id.to_string(),
                name: mailbox.name,
                extension: mailbox.extension.map(|extension| extension.to_string()),
                has_greeting: mailbox.greeting.is_some(),
            })
            .collect(),
        schedules: schedules::list(database, tenant, jiff::Timestamp::now())
            .await?
            .into_iter()
            .map(|record| ScheduleChoice {
                id: record.id.to_string(),
                name: record.schedule.name,
                summary: record.summary,
                holidays: record.schedule.holidays.len(),
            })
            .collect(),
        toggles: toggles::list(database, tenant)
            .await?
            .into_iter()
            .map(|toggle| ToggleChoice {
                id: toggle.id.to_string(),
                name: toggle.name,
                on: toggle.on,
            })
            .collect(),
        feature_codes: feature_codes::list(database, tenant)
            .await?
            .into_iter()
            .map(|code| FeatureCodeChoice {
                code: code.code,
                name: code.name,
            })
            .collect(),
        queues: queues::list(database, tenant)
            .await?
            .into_iter()
            .map(|record| QueueChoice {
                id: record.id.to_string(),
                name: record.settings.name,
                max_wait_secs: record.settings.max_wait_secs,
                members: record
                    .settings
                    .members
                    .iter()
                    .filter(|member| member.agent.extension().is_some())
                    .map(|member| member.agent.as_str().to_owned())
                    .collect(),
                bots: record
                    .settings
                    .members
                    .iter()
                    .filter(|member| member.agent.bot().is_some())
                    .map(|member| member.agent.as_str().to_owned())
                    .collect(),
            })
            .collect(),
        trunks: trunks::list(database, tenant)
            .await?
            .into_iter()
            .map(|trunk| named(trunk.id.to_string(), trunk.name))
            .collect(),
        voice_bots: voice_bots::list(database, tenant)
            .await?
            .into_iter()
            .map(|bot| named(bot.id.to_string(), bot.name))
            .collect(),
        announcement_endpoints: announcement_endpoints::list(database, tenant)
            .await?
            .into_iter()
            .map(|endpoint| named(endpoint.id.to_string(), endpoint.name))
            .collect(),
        provided_announcement_endpoint: deployment_announcement_endpoint::provided(database)
            .await?
            .map(|endpoint| ProvidedEndpointChoice {
                id: endpoint.id.to_string(),
                name: endpoint.name,
                organisations_may_add_endpoints: endpoint.organisations_may_add_endpoints,
            }),
        provided_voice_bot: deployment_voice_bot::provided(database).await?.map(|bot| {
            ProvidedBotChoice {
                name: bot.name,
                organisations_may_add_bots: bot.organisations_may_add_bots,
            }
        }),
        transfer_destinations: transfer_destinations::get(database, tenant)
            .await?
            .destinations
            .into_iter()
            .map(|destination| TransferChoice {
                name: destination.name.to_string(),
                description: destination.description,
            })
            .collect(),
        flows: flows::list(database, tenant)
            .await?
            .into_iter()
            .map(|flow| FlowChoice {
                id: flow.id.to_string(),
                name: flow.name,
                direction: flow.direction,
                live_version: flow.live_version,
                default_outbound: flow.default_outbound,
            })
            .collect(),
        numbers: {
            let connection = database.get().await?;
            siphon_pbx_core::numbers::choices(&*connection, tenant).await?
        },
    }))
}
