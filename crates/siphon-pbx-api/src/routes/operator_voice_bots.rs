//! An organisation's own voice bots, set by an operator with the `organisations:bots` scope: list, set by name
//! and delete. The write is [`siphon_pbx_core::voice_bots::put_by_name`], the organisation route's own create
//! and update composed.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::Deserialize;
use siphon_pbx_core::VoiceBotId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::call_context;
use siphon_pbx_core::operator_tokens::Scope;
use siphon_pbx_core::tenants;
use siphon_pbx_core::voice_bot_media;
use siphon_pbx_core::voice_bots::{self, VoiceBot, VoiceBotSettings};

use super::operator::organisation_id;
use super::voice::no_store;
use crate::AppState;
use crate::error::ApiResult;
use crate::operator_access;
use crate::session::{ApiJson, CurrentOperator};

/// An organisation's own voice bot as an operator sets it: the whole state, for a bot somebody else runs.
///
/// A hosted bot (this deployment's runtime, an organisation's own AI providers) is not here: it is built from
/// the organisation's own models, which are its administrator's to set up. Everything an endpoint bot takes
/// in the organisation's route is, and is read by the same checks.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorVoiceBotSettings {
    pub name: String,
    pub endpoint: String,
    /// Write-only. Needed the first time; absent or empty on a change keeps the stored one.
    #[serde(default)]
    pub secret: Option<voice_bots::BotSecret>,
    #[serde(default)]
    pub context: Option<call_context::BotContext>,
    #[serde(default)]
    pub media: Option<voice_bot_media::BotMedia>,
    #[serde(default)]
    pub audio: Option<serde_json::Value>,
    #[serde(default)]
    pub prepare_url: Option<String>,
    #[serde(default)]
    pub instance_domain: Option<String>,
    #[serde(default)]
    pub instance_network: Option<Vec<String>>,
}

impl From<OperatorVoiceBotSettings> for VoiceBotSettings {
    fn from(body: OperatorVoiceBotSettings) -> Self {
        Self {
            name: body.name,
            kind: None,
            endpoint: Some(body.endpoint),
            secret: body.secret,
            language_model: None,
            speech_to_text: None,
            local_speech_to_text: None,
            voice: None,
            local_voice: None,
            context: body.context,
            media: body.media,
            audio: body.audio,
            prepare_url: body.prepare_url,
            instance_domain: body.instance_domain,
            instance_network: body.instance_network,
        }
    }
}

/// An organisation's own bots, for the operator, with the `organisations:bots` scope: the organisation's
/// own read, for an organisation that exists (an unknown one is a 404, not an empty list).
pub async fn list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    let bots = voice_bots::list(&state.database, &tenant).await?;
    Ok((no_store(), Json::<Vec<VoiceBot>>(bots)))
}

/// Set the organisation's own bot of this name to exactly the body: created (201) when it has none, set
/// (200) when it has one. The write is [`voice_bots::put_by_name`], which is the organisation route's
/// create and update composed. A token holding the scope may set the secret, the `context` and the prepare
/// address, as the organisation's own administrator may; an operator in a console view may not, as for a trunk.
pub async fn put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<OperatorVoiceBotSettings>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    let authority = operator_access::secret_authority(&operator, Scope::OrganisationsBots);
    let (bot, written) = voice_bots::put_by_name(
        &state.database,
        Actor::Operator(&operator),
        authority,
        &tenant,
        state.master_key.as_deref(),
        state.voice_runtime.is_some(),
        &state.voice_bot_private_networks,
        &name,
        &body.into(),
    )
    .await?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        bot = %bot.id,
        created = written == voice_bots::Written::Created,
        "an organisation's voice bot was set by the operator"
    );
    let status = match written {
        voice_bots::Written::Created => StatusCode::CREATED,
        voice_bots::Written::Updated => StatusCode::OK,
    };
    Ok((status, no_store(), Json(bot)))
}

/// Remove an organisation's own bot, with the organisation route's refusal while a flow names it.
pub async fn delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, bot_id)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    voice_bots::delete(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &VoiceBotId::new(bot_id),
    )
    .await?;
    Ok((StatusCode::NO_CONTENT, no_store()))
}
