//! `/schedules`

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::schedules::{self, OverrideRequest, ScheduleRecord, ScheduleStatus};
use siphon_pbx_flow::ids::ScheduleId;
use siphon_pbx_flow::schedule::Schedule;

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
) -> ApiResult<Json<Vec<ScheduleRecord>>> {
    Ok(Json(
        schedules::list(
            &state.database,
            acting.organisation(),
            jiff::Timestamp::now(),
        )
        .await?,
    ))
}

pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    Path(id): Path<String>,
) -> ApiResult<Json<ScheduleRecord>> {
    Ok(Json(
        schedules::get(
            &state.database,
            acting.organisation(),
            &ScheduleId::from(id),
            jiff::Timestamp::now(),
        )
        .await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    ApiJson(body): ApiJson<Schedule>,
) -> ApiResult<(StatusCode, Json<ScheduleRecord>)> {
    let created = schedules::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Schedule>,
) -> ApiResult<Json<ScheduleRecord>> {
    Ok(Json(
        schedules::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ScheduleId::from(id),
            &body,
            jiff::Timestamp::now(),
        )
        .await?,
    ))
}

pub async fn set_override(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<OverrideRequest>,
) -> ApiResult<Json<ScheduleRecord>> {
    Ok(Json(
        schedules::set_override(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ScheduleId::from(id),
            body,
            jiff::Timestamp::now(),
        )
        .await?,
    ))
}

pub async fn clear_override(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    Path(id): Path<String>,
) -> ApiResult<Json<ScheduleRecord>> {
    Ok(Json(
        schedules::clear_override(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ScheduleId::from(id),
        )
        .await?,
    ))
}

/// What the schedule says right now.
pub async fn status(
    State(state): State<AppState>,
    acting: Acting<section::Schedules>,
    Path(id): Path<String>,
) -> ApiResult<Json<ScheduleStatus>> {
    let now = jiff::Timestamp::now();
    let record = schedules::get(
        &state.database,
        acting.organisation(),
        &ScheduleId::from(id),
        now,
    )
    .await?;
    Ok(Json(schedules::status(&record, now)))
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Schedules>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    schedules::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &ScheduleId::from(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
