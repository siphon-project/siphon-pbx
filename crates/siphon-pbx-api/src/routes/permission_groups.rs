//! `/permission-groups`: which console sections an administrator lets a member manage, and `/group-mappings`:
//! which group a person is in elsewhere puts them in which permission group.
//!
//! An administrator's alone, and not grantable: a group that could edit groups, or one that could issue
//! tokens or change roles, would be a way for a member to become an administrator.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::identity_providers::{self, GroupMapping};
use siphon_pbx_core::permissions::{self, GroupSettings, PermissionGroup, Section};
use siphon_pbx_core::{PermissionGroupId, UserId};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

/// The sections a group can grant, by name.
pub async fn sections(_acting: Acting<section::AdminOnly>) -> Json<Vec<Section>> {
    Json(Section::ALL.to_vec())
}

pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
) -> ApiResult<Json<Vec<PermissionGroup>>> {
    Ok(Json(
        permissions::list(&state.database, acting.organisation()).await?,
    ))
}

pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
) -> ApiResult<Json<PermissionGroup>> {
    Ok(Json(
        permissions::get(
            &state.database,
            acting.organisation(),
            &PermissionGroupId::new(id),
        )
        .await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    ApiJson(body): ApiJson<GroupSettings>,
) -> ApiResult<(StatusCode, Json<PermissionGroup>)> {
    let created = permissions::create(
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
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<GroupSettings>,
) -> ApiResult<Json<PermissionGroup>> {
    Ok(Json(
        permissions::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &PermissionGroupId::new(id),
            &body,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembersBody {
    members: Vec<UserId>,
}

/// Replace who is in the group.
pub async fn set_members(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<MembersBody>,
) -> ApiResult<Json<PermissionGroup>> {
    Ok(Json(
        permissions::set_members(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &PermissionGroupId::new(id),
            &body.members,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::AdminOnly>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    permissions::delete(
        &state.database,
        siphon_pbx_core::audit::Actor::User(&user),
        &user.tenant_id,
        &PermissionGroupId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The organisation's group mappings, as `GET` answers them and `PUT` takes them.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mappings {
    mappings: Vec<GroupMapping>,
}

/// Which group, named by the identity provider or the trusted proxy, puts a person in which permission group.
pub async fn mappings(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
) -> ApiResult<Json<Mappings>> {
    Ok(Json(Mappings {
        mappings: identity_providers::group_mappings(&state.database, acting.organisation())
            .await?,
    }))
}

/// Replace the organisation's group mappings as a whole, and answer them as stored. Mapping a group to a
/// permission group grants what that group grants, which is why this is an administrator's alone, as the
/// groups themselves are.
pub async fn set_mappings(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    ApiJson(body): ApiJson<Mappings>,
) -> ApiResult<Json<Mappings>> {
    Ok(Json(Mappings {
        mappings: identity_providers::set_group_mappings(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &body.mappings,
        )
        .await?,
    }))
}
