//! A voice bot's read of what its destinations are doing right now. Authenticated as every session route in
//! [`super::voice`] is.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::directory;
use siphon_pbx_core::transfer_destinations::{self, TransferTarget};
use siphon_pbx_core::voice_sessions::SessionToken;

use super::voice::{
    SessionRoute, answered_elsewhere, authorised, no_store, nothing, transfer_refused,
};
use crate::AppState;
use crate::cluster_queues;

/// One destination's state as a bot reads it, and whether every node that could be asked was.
#[derive(Debug, Serialize)]
struct DestinationsBody {
    destinations: Vec<siphon_pbx_core::destination_state::DestinationReading>,
    /// `true` when a live node of the cluster did not answer, so a busy extension or a waiting caller on it is
    /// not counted. What is here is what is known, and a bot may say less about it.
    partial: bool,
}

/// What each destination the bot's block allows is doing right now, so a bot can say "they are on another
/// call, shall I take a message?" or "there are four people ahead of you" before it commits a caller.
///
/// Authenticated exactly as a transfer is (the session token, that session's bot's own secret, the same bare
/// `404` for every miss), and **lists only what a transfer could name**: the organisation's destinations
/// narrowed to the voice block's own subset, so it reveals nothing the bot cannot already transfer to. A
/// session that is a consult, is still being prepared or has been narrowed to stopping the recording has no
/// destinations to read and is a miss.
///
/// An extension is `available`, `busy` or `unavailable`, read the way the Extension status block reads it,
/// busy anywhere in the cluster; a ring group is how many of its members are available and how many it has; a
/// number is `unknown`; a queue is its callers waiting, its agents available, the longest wait, and an
/// expected wait that is `null` until the queue can estimate one, each summed across every node that runs the
/// queue. No phone, registration address or caller is in it. `partial` is `true` when a live node of the
/// cluster could not be asked: the answer is then what is known, which for a queue is a count that may be
/// short. Queue order across nodes is still per node.
pub async fn destinations(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token): Path<String>,
) -> Response {
    let token = SessionToken::new(token);
    if let Some(answer) = answered_elsewhere(
        &state,
        &headers,
        &token,
        SessionRoute::Destinations,
        &Bytes::new(),
    )
    .await
    {
        return answer;
    }
    let Some(owner) = authorised(&state, &headers, &token)
        .await
        .map(|authorised| authorised.owner)
    else {
        return nothing();
    };
    let Ok(allowed) = state.voice_sessions.destination_scope(&token, &owner) else {
        return nothing();
    };
    let unavailable = |what: &str, error: &dyn std::fmt::Display| {
        tracing::error!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            %error,
            "{what} could not be read for a voice bot's destinations"
        );
        transfer_refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "not_available",
            "the state of the destinations could not be read just now",
        )
    };
    let connection = match state.database.get().await {
        Ok(connection) => connection,
        Err(error) => return unavailable("the database", &error),
    };
    let listed = match transfer_destinations::destinations(&*connection, &owner.tenant).await {
        Ok(listed) => listed,
        Err(error) => return unavailable("the organisation's destinations", &error),
    };
    drop(connection);
    let extensions = match directory::live_extension_states(
        &state.database,
        &owner.tenant,
        state.cluster_busy.as_ref(),
    )
    .await
    {
        Ok(extensions) => extensions,
        Err(error) => return unavailable("which extensions are registered", &error),
    };
    // Only the queues a destination the block allows names are asked about, so a queue the bot cannot
    // transfer to is not read at all.
    let wanted: Vec<siphon_pbx_flow::ids::QueueId> = listed
        .iter()
        .filter(|destination| {
            allowed
                .as_ref()
                .is_none_or(|names| names.contains(&destination.name))
        })
        .filter_map(|destination| match &destination.target {
            TransferTarget::Queue(queue) => Some(queue.clone()),
            _ => None,
        })
        .collect();
    let mut queues = std::collections::BTreeMap::new();
    let mut unreachable = extensions.unreachable.clone();
    if !wanted.is_empty() {
        let settings = match siphon_pbx_core::queues::list(&state.database, &owner.tenant).await {
            Ok(settings) => settings,
            Err(error) => return unavailable("the organisation's queues", &error),
        };
        let gathered = cluster_queues::gather(&state, &owner.tenant, &wanted).await;
        unreachable.extend(gathered.unreachable);
        // Voice bot agents are counted only when a queue has one, which is when these are worth reading.
        let has_bot_agents = settings.iter().any(|record| {
            record
                .settings
                .members
                .iter()
                .any(|member| member.agent.bot().is_some())
        });
        let (existing, held) = if has_bot_agents {
            let ids = match siphon_pbx_core::voice_bots::ids(&state.database, &owner.tenant).await {
                Ok(ids) => ids,
                Err(error) => return unavailable("the organisation's voice bots", &error),
            };
            let held = match siphon_pbx_core::bot_pools::active_calls(
                &state.database,
                &owner.tenant,
            )
            .await
            {
                Ok(held) => held,
                Err(error) => return unavailable("how many calls the voice bots hold", &error),
            };
            (
                ids.iter()
                    .map(|bot| siphon_pbx_flow::ids::VoiceBotId::from(bot.as_str()))
                    .collect(),
                held,
            )
        } else {
            (
                std::collections::BTreeSet::new(),
                std::collections::BTreeMap::new(),
            )
        };
        for record in settings {
            if let Some(line) = gathered.lines.get(&record.id) {
                let bot_agents_available = siphon_pbx_core::destination_state::bot_agents_with_room(
                    &record.settings,
                    &existing,
                    &held,
                );
                queues.insert(
                    record.id,
                    siphon_pbx_core::destination_state::QueueInput {
                        settings: record.settings,
                        line: *line,
                        bot_agents_available,
                    },
                );
            }
        }
    }
    let destinations =
        siphon_pbx_core::destination_state::read(&listed, allowed.as_deref(), &extensions, &queues);
    if !unreachable.is_empty() {
        tracing::warn!(
            organisation = %owner.tenant,
            bot = %owner.bot,
            ?unreachable,
            "a voice bot's destinations were read without every node of the cluster; telling it they are \
             partial"
        );
    }
    (
        no_store(),
        Json(DestinationsBody {
            destinations,
            partial: !unreachable.is_empty(),
        }),
    )
        .into_response()
}
