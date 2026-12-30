use std::collections::HashMap;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, SecondsFormat, Utc};
use janusly_core::orgconfig::{get_definition, resolve_one};
use janusly_core::rbac::Role;
use janusly_core::scim::{
    self, SCIM_ACTOR, SCIM_BODY_MAX_BYTES, SCIM_GROUP_STATE_DEFAULT_LIMIT,
    SCIM_GROUP_STATE_MAX_LIMIT, SCIM_RESYNC_MAX_MEMBERS, ScimEvent,
};
use janusly_core::wire::format_rfc3339_nano_local;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_admin as db_org;
use janusly_db::scim::{
    self as db_scim, NamedScimGroupRoleMappingRow, ScimDirectoryRow, ScimGroupRoleMappingRow,
    ScimGroupStateRow,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::RouteGate;
use crate::response::{OpResult, write_unversioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const SCIM_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("members.read"),
};
const SCIM_DIR_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};
const SCIM_ROLE_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("members.role_set"),
};

fn scim_directory_view(row: &ScimDirectoryRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "providerDirectoryId": row.provider_directory_id,
        "directoryType": row.directory_type,
        "defaultRole": row.default_role,
        "status": row.status,
        "lastSyncedAt": row.last_synced_at.map(format_rfc3339_nano_local),
        "createdAt": row.created_at.map(format_rfc3339_nano_local),
    })
}

fn scim_group_view(row: &ScimGroupStateRow) -> Value {
    json!({
        "id": row.id,
        "providerGroupId": row.provider_group_id,
        "name": row.name,
        "lastSyncedAt": row.last_synced_at.map(format_rfc3339_nano_local),
    })
}

fn scim_mapping_view(row: &ScimGroupRoleMappingRow) -> Value {
    json!({
        "id": row.id,
        "providerGroupId": row.provider_group_id,
        "role": row.role,
        "scimDirectoryId": row.scim_directory_id,
        "createdBy": row.created_by,
        "updatedBy": row.updated_by,
        "createdAt": row.created_at.map(format_rfc3339_nano_local),
        "updatedAt": row.updated_at.map(format_rfc3339_nano_local),
    })
}

fn scim_named_mapping_view(row: &NamedScimGroupRoleMappingRow) -> Value {
    json!({
        "id": row.id,
        "providerGroupId": row.provider_group_id,
        "role": row.role,
        "scimDirectoryId": row.scim_directory_id,
        "createdBy": row.created_by,
        "updatedBy": row.updated_by,
        "createdAt": row.created_at.map(format_rfc3339_nano_local),
        "updatedAt": row.updated_at.map(format_rfc3339_nano_local),
        "groupName": row.group_name,
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    matches!(
        err,
        sqlx::Error::Database(db_err) if db_err.code().as_deref() == Some("23505")
    )
}

async fn write_audit(
    pool: &PgPool,
    org_id: &str,
    user_id: Option<&str>,
    action: &str,
    target_type: &str,
    target_id: Option<&str>,
    metadata: &Value,
) {
    let audit_id = Uuid::new_v4().to_string();
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id,
            action,
            target_type: Some(target_type),
            target_id,
            metadata,
        },
    )
    .await;
}

async fn scim_audit(
    pool: &PgPool,
    org_id: &str,
    action: &str,
    target_type: &str,
    target_id: &str,
    metadata: &Value,
) {
    let tid = (!target_id.is_empty()).then_some(target_id);
    write_audit(
        pool,
        org_id,
        Some(SCIM_ACTOR),
        action,
        target_type,
        tid,
        metadata,
    )
    .await;
}

/* ----------------------------- admin routes ----------------------------- */

pub async fn list_directories(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(rows) = db_scim::list_scim_directories(pool, &ctx.org_id).await else {
        return write_unversioned(OpResult::internal_error());
    };
    let views: Vec<Value> = rows.iter().map(scim_directory_view).collect();
    write_unversioned(OpResult::ok(&json!({ "directories": views })))
}

pub async fn create_directory(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_DIR_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BodyIn {
        #[serde(default)]
        provider_directory_id: Option<String>,
        #[serde(default)]
        directory_type: Option<String>,
        #[serde(default)]
        default_role: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, SCIM_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_body",
            "invalid body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<BodyIn>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_body",
            "invalid body",
            None,
        ));
    };

    let provider_directory_id = parsed
        .provider_directory_id
        .unwrap_or_default()
        .trim()
        .to_owned();
    if provider_directory_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_provider_directory_id_required",
            "providerDirectoryId is required (e.g. directory_…)",
            None,
        ));
    }

    let raw_role = parsed.default_role.unwrap_or_default();
    let default_role = if raw_role.is_empty() {
        "viewer"
    } else if !scim::is_scim_builtin_role(&raw_role) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_default_role_invalid",
            "defaultRole must be viewer | editor | admin",
            None,
        ));
    } else {
        raw_role.as_str()
    };

    match db_scim::get_scim_directory_by_org_id(pool, &ctx.org_id).await {
        Ok(Some(_)) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "scim_directory_already_attached",
                "SCIM directory already attached for this org",
                None,
            ));
        }
        Ok(None) => {}
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let id = Uuid::new_v4().to_string();
    let dir_type = parsed.directory_type.filter(|s| !s.is_empty());
    let row = match db_scim::insert_scim_directory(
        pool,
        &id,
        &ctx.org_id,
        &provider_directory_id,
        dir_type.as_deref(),
        default_role,
    )
    .await
    {
        Ok(row) => row,
        Err(err) if is_unique_violation(&err) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "scim_directory_already_attached",
                "SCIM directory already attached",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.directory_attached",
        "scim_directory",
        Some(&row.id),
        &json!({
            "providerDirectoryId": provider_directory_id,
            "directoryType": row.directory_type,
            "defaultRole": default_role,
        }),
    )
    .await;

    write_unversioned(OpResult::ok(
        &json!({ "directory": scim_directory_view(&row) }),
    ))
}

pub async fn update_directory(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_DIR_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BodyIn {
        #[serde(default)]
        default_role: Option<String>,
        #[serde(default)]
        status: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, SCIM_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_body",
            "invalid body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<BodyIn>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_body",
            "invalid body",
            None,
        ));
    };

    if parsed.status.is_some() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_directory_status_immutable",
            "use DELETE /org/scim/directories/{id} to revoke a directory",
            None,
        ));
    }
    let Some(default_role) = parsed.default_role else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_no_updatable_fields",
            "no updatable fields provided",
            None,
        ));
    };
    if !scim::is_scim_builtin_role(&default_role) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_default_role_invalid",
            "defaultRole must be viewer | editor | admin",
            None,
        ));
    }

    let Ok(Some(row)) =
        db_scim::update_scim_directory_default_role(pool, &id, &ctx.org_id, &default_role).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "scim_directory_not_found",
            "SCIM directory not found",
            None,
        ));
    };

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.directory_updated",
        "scim_directory",
        Some(&row.id),
        &json!({ "defaultRole": default_role }),
    )
    .await;

    write_unversioned(OpResult::ok(
        &json!({ "directory": scim_directory_view(&row) }),
    ))
}

pub async fn delete_directory(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_DIR_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let rows = match db_scim::revoke_scim_directory(pool, &id, &ctx.org_id).await {
        Ok(n) => n,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    if rows == 0 {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "scim_directory_not_found",
            "SCIM directory not found",
            None,
        ));
    }

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.directory_revoked",
        "scim_directory",
        Some(&id),
        &json!({}),
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

pub async fn list_groups(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let directory = match db_scim::get_scim_directory_by_org_id(pool, &ctx.org_id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return write_unversioned(OpResult::ok(&json!({ "groups": [], "capped": false })));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let pairs = query_pairs(&uri);
    let mut limit = SCIM_GROUP_STATE_DEFAULT_LIMIT;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(parsed) = raw.parse::<i64>()
        && parsed > 0
    {
        limit = parsed.min(SCIM_GROUP_STATE_MAX_LIMIT);
    }

    let Ok(mut rows) =
        db_scim::list_scim_group_state(pool, &ctx.org_id, &directory.id, limit + 1).await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    let capped = (rows.len() as i64) > limit;
    if capped {
        rows.truncate(limit as usize);
    }
    let views: Vec<Value> = rows.iter().map(scim_group_view).collect();
    write_unversioned(OpResult::ok(&json!({ "groups": views, "capped": capped })))
}

pub async fn list_group_role_mappings(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let directory = match db_scim::get_scim_directory_by_org_id(pool, &ctx.org_id).await {
        Ok(opt) => opt,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let mut views: Vec<Value> = Vec::new();
    if let Some(dir) = directory {
        let Ok(rows) =
            db_scim::list_named_scim_group_role_mappings(pool, &ctx.org_id, &dir.id).await
        else {
            return write_unversioned(OpResult::internal_error());
        };
        views = rows.iter().map(scim_named_mapping_view).collect();
    }
    write_unversioned(OpResult::ok(&json!({ "mappings": views })))
}

pub async fn create_group_role_mapping(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_ROLE_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BodyIn {
        #[serde(default)]
        provider_group_id: Option<String>,
        #[serde(default)]
        role: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, SCIM_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_body",
            "invalid body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<BodyIn>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_body",
            "invalid body",
            None,
        ));
    };

    let directory = match db_scim::get_scim_directory_by_org_id(pool, &ctx.org_id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "scim_directory_required_for_mappings",
                "attach a SCIM directory before configuring group role mappings",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let provider_group_id = parsed
        .provider_group_id
        .unwrap_or_default()
        .trim()
        .to_owned();
    if provider_group_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_provider_group_id_required",
            "providerGroupId is required (e.g. directory_group_…)",
            None,
        ));
    }
    let role = parsed.role.unwrap_or_default();
    if !scim::is_scim_builtin_role(&role) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_role_invalid",
            "role must be viewer | editor | admin",
            None,
        ));
    }

    let Ok(Some(_)) = db_scim::get_scim_group_state(pool, &directory.id, &provider_group_id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "scim_unknown_provider_group_id",
            "unknown providerGroupId for this directory",
            None,
        ));
    };

    if let Ok(Some(_)) = db_scim::find_scim_group_role_mapping_by_group(
        pool,
        &ctx.org_id,
        &directory.id,
        &provider_group_id,
    )
    .await
    {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "scim_group_role_mapping_exists",
            "a mapping for this group already exists; update it instead",
            None,
        ));
    }

    let id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let row = match db_scim::insert_scim_group_role_mapping(
        pool,
        &id,
        &ctx.org_id,
        &directory.id,
        &provider_group_id,
        &role,
        actor_id,
    )
    .await
    {
        Ok(r) => r,
        Err(err) if is_unique_violation(&err) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "scim_group_role_mapping_exists",
                "a mapping for this group already exists; update it instead",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.group_role_mapping_created",
        "scim_group_role_mapping",
        Some(&row.id),
        &json!({
            "providerGroupId": provider_group_id,
            "role": role,
            "scimDirectoryId": directory.id,
        }),
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "mapping": scim_mapping_view(&row) })))
}

pub async fn update_group_role_mapping(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_ROLE_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    #[derive(Deserialize)]
    struct BodyIn {
        #[serde(default)]
        role: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, SCIM_BODY_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_role_invalid",
            "role must be viewer | editor | admin",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<BodyIn>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_role_invalid",
            "role must be viewer | editor | admin",
            None,
        ));
    };
    let role = parsed.role.unwrap_or_default();
    if !scim::is_scim_builtin_role(&role) {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_role_invalid",
            "role must be viewer | editor | admin",
            None,
        ));
    }

    let Ok(Some(existing)) =
        db_scim::get_scim_group_role_mapping_by_id(pool, &id, &ctx.org_id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "scim_group_role_mapping_not_found",
            "group role mapping not found",
            None,
        ));
    };

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let Ok(Some(row)) = db_scim::update_scim_group_role_mapping_role(
        pool,
        &existing.id,
        &ctx.org_id,
        &role,
        actor_id,
    )
    .await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "scim_group_role_mapping_not_found",
            "group role mapping not found",
            None,
        ));
    };

    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.group_role_mapping_updated",
        "scim_group_role_mapping",
        Some(&existing.id),
        &json!({
            "providerGroupId": existing.provider_group_id,
            "before": existing.role,
            "after": role,
            "scimDirectoryId": existing.scim_directory_id,
        }),
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "mapping": scim_mapping_view(&row) })))
}

pub async fn delete_group_role_mapping(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_ROLE_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(Some(existing)) =
        db_scim::get_scim_group_role_mapping_by_id(pool, &id, &ctx.org_id).await
    else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "scim_group_role_mapping_not_found",
            "group role mapping not found",
            None,
        ));
    };

    if db_scim::delete_scim_group_role_mapping(pool, &existing.id, &ctx.org_id)
        .await
        .is_err()
    {
        return write_unversioned(OpResult::internal_error());
    }

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.group_role_mapping_deleted",
        "scim_group_role_mapping",
        Some(&existing.id),
        &json!({
            "providerGroupId": existing.provider_group_id,
            "role": existing.role,
            "scimDirectoryId": existing.scim_directory_id,
        }),
    )
    .await;

    write_unversioned(OpResult::ok(&json!({ "ok": true })))
}

pub async fn resync_directory(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        SCIM_ROLE_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let directory = match db_scim::get_scim_directory_by_org_id(pool, &ctx.org_id).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "scim_directory_required_for_resync",
                "attach a SCIM directory before re-syncing roles",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let Ok(result) = resync_scim_member_roles(pool, &directory).await else {
        return write_unversioned(OpResult::internal_error());
    };

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    write_audit(
        pool,
        &ctx.org_id,
        actor_id,
        "org.scim.resynced",
        "scim_directory",
        Some(&directory.id),
        &json!({
            "membersResynced": result["membersResynced"],
            "membersChanged": result["membersChanged"],
            "skipped": result["skipped"],
            "capped": result["capped"],
            "scimDirectoryId": directory.id,
        }),
    )
    .await;

    write_unversioned(OpResult::ok(&result))
}

async fn resync_scim_member_roles(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
) -> Result<Value, sqlx::Error> {
    let mut fetched = db_scim::list_active_scim_user_state(
        pool,
        &directory.org_id,
        &directory.id,
        SCIM_RESYNC_MAX_MEMBERS + 1,
    )
    .await?;
    let mappings = scim_group_role_mappings_map(pool, directory).await?;
    let capped = (fetched.len() as i64) > SCIM_RESYNC_MAX_MEMBERS;
    if capped {
        fetched.truncate(SCIM_RESYNC_MAX_MEMBERS as usize);
    }

    let mut resynced = 0_i64;
    let mut changed = 0_i64;
    let mut skipped = 0_i64;
    let mut changes: Vec<Value> = Vec::new();

    for member in fetched {
        let lower_email = member.email.to_lowercase();
        let Ok(group_ids) = db_scim::list_scim_user_group_ids(
            pool,
            &directory.org_id,
            &directory.id,
            &member.provider_user_id,
        )
        .await
        else {
            skipped += 1;
            continue;
        };
        let new_role = scim::derive_scim_role(&group_ids, &mappings, &directory.default_role);
        let current_role =
            match db_scim::find_scim_member_by_email(pool, &directory.org_id, &lower_email).await {
                Ok(Some(row)) => Some(row.role),
                Ok(None) => None,
                Err(_) => {
                    skipped += 1;
                    continue;
                }
            };
        if upsert_scim_membership(pool, &directory.org_id, &lower_email, &new_role, None)
            .await
            .is_err()
        {
            skipped += 1;
            continue;
        }
        resynced += 1;
        if current_role.as_deref() != Some(new_role.as_str()) {
            changed += 1;
            changes.push(json!({
                "providerUserId": member.provider_user_id,
                "email": lower_email,
                "from": current_role,
                "to": new_role,
            }));
        }
    }

    Ok(json!({
        "membersResynced": resynced,
        "membersChanged": changed,
        "skipped": skipped,
        "capped": capped,
        "changes": changes,
    }))
}

/* ----------------------------- webhook route ----------------------------- */

pub async fn workos_directory_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let raw_bytes = match to_bytes(body, SCIM_BODY_MAX_BYTES + 1).await {
        Ok(b) => b,
        Err(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "server_request_failed",
                "Failed to read request body",
                None,
            ));
        }
    };
    if raw_bytes.len() > SCIM_BODY_MAX_BYTES {
        return write_unversioned(OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "server_request_failed",
            format!("Request body too large. Limit is {SCIM_BODY_MAX_BYTES} bytes"),
            None,
        ));
    }

    let raw_body = String::from_utf8_lossy(&raw_bytes);
    let sig_header = headers
        .get("workos-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let secret = std::env::var("WORKOS_WEBHOOK_SECRET").unwrap_or_default();

    if let Err(reason) = scim::verify_workos_signature(sig_header, &raw_body, &secret, Utc::now()) {
        scim_audit(
            pool,
            "default",
            "scim.webhook.signature_invalid",
            "scim_event",
            "",
            &json!({ "reason": reason }),
        )
        .await;
        return write_unversioned(OpResult::error(
            StatusCode::UNAUTHORIZED,
            "scim_invalid_signature",
            "invalid signature",
            None,
        ));
    }

    let Ok(parsed_val) = serde_json::from_slice::<Value>(&raw_bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_json",
            "invalid JSON",
            None,
        ));
    };
    let Some(event) = parsed_val.as_object().and_then(scim::parse_scim_event) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "scim_invalid_event_payload",
            "invalid event payload",
            None,
        ));
    };

    let directory_id = scim::extract_scim_directory_id(&event);
    if directory_id.is_empty() {
        scim_audit(
            pool,
            "default",
            "scim.webhook.missing_directory_id",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return write_unversioned(OpResult::ok(&json!({
            "ok": true,
            "processed": false,
            "reason": "missing_directory_id",
        })));
    }

    let directory =
        match db_scim::get_scim_directory_by_provider_directory_id(pool, &directory_id).await {
            Ok(Some(d)) => d,
            Ok(None) => {
                scim_audit(
                    pool,
                    "default",
                    "scim.webhook.unknown_directory",
                    "scim_event",
                    &event.id,
                    &json!({ "eventType": event.event, "directoryId": directory_id }),
                )
                .await;
                return write_unversioned(OpResult::ok(&json!({
                    "ok": true,
                    "processed": false,
                    "reason": "unknown_directory",
                })));
            }
            Err(_) => return write_unversioned(OpResult::internal_error()),
        };

    if directory.status == "revoked" {
        scim_audit(
            pool,
            &directory.org_id,
            "scim.webhook.directory_revoked",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event, "scimDirectoryId": directory.id }),
        )
        .await;
        return write_unversioned(OpResult::ok(&json!({
            "ok": true,
            "processed": false,
            "reason": "directory_revoked",
        })));
    }

    match handle_scim_event(pool, &directory, &event).await {
        Ok(result) => {
            let mut resp = Map::new();
            resp.insert("ok".to_owned(), Value::Bool(true));
            resp.insert("processed".to_owned(), Value::Bool(result.processed));
            if let Some(action) = result.action {
                resp.insert("action".to_owned(), Value::String(action.to_owned()));
            }
            if let Some(reason) = result.reason {
                resp.insert("reason".to_owned(), Value::String(reason.to_owned()));
            }
            write_unversioned(OpResult::ok(&Value::Object(resp)))
        }
        Err(err) => {
            tracing::warn!(
                event_id = %event.id,
                event_type = %event.event,
                error = %err,
                "scim webhook event failed"
            );
            write_unversioned(OpResult::internal_error())
        }
    }
}

struct ScimDispatchResult {
    processed: bool,
    action: Option<&'static str>,
    reason: Option<&'static str>,
}

fn scim_processed(action: &'static str) -> ScimDispatchResult {
    ScimDispatchResult {
        processed: true,
        action: Some(action),
        reason: None,
    }
}

fn scim_skipped(reason: &'static str) -> ScimDispatchResult {
    ScimDispatchResult {
        processed: false,
        action: None,
        reason: Some(reason),
    }
}

async fn handle_scim_event(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let org_id = &directory.org_id;
    let fresh =
        db_scim::record_scim_processed_event(pool, &event.id, org_id, &directory.id, &event.event)
            .await?;
    if fresh == 0 {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.event_replayed",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event, "scimDirectoryId": directory.id }),
        )
        .await;
        return Ok(scim_skipped("event_replayed"));
    }

    let Some(event_ts) = scim::parse_scim_timestamp(&event.created_at) else {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.malformed_timestamp",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_timestamp"));
    };

    let result = match dispatch_scim_event(pool, directory, event, event_ts).await {
        Ok(res) => res,
        Err(err) => {
            let _ = db_scim::delete_scim_processed_event(pool, &event.id, org_id).await;
            return Err(err);
        }
    };

    if result.processed {
        db_scim::record_scim_directory_sync(pool, &directory.id, org_id).await?;
    }
    Ok(result)
}

async fn dispatch_scim_event(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
    event_ts: DateTime<Utc>,
) -> Result<ScimDispatchResult, sqlx::Error> {
    match event.event.as_str() {
        "dsync.user.created" => scim_user_created(pool, directory, event, event_ts).await,
        "dsync.user.updated" => scim_user_updated(pool, directory, event, event_ts).await,
        "dsync.user.deleted" => scim_user_deleted(pool, directory, event, event_ts).await,
        "dsync.group.created" | "dsync.group.updated" => {
            scim_group_upsert(pool, directory, event).await
        }
        "dsync.group.deleted" => scim_group_deleted(pool, directory, event).await,
        "dsync.group.user_added" => scim_group_user_added(pool, directory, event).await,
        "dsync.group.user_removed" => scim_group_user_removed(pool, directory, event).await,
        _ => {
            scim_audit(
                pool,
                &directory.org_id,
                "scim.webhook.unknown_event",
                "scim_event",
                &event.id,
                &json!({ "eventType": event.event }),
            )
            .await;
            Ok(scim_skipped("unknown_event"))
        }
    }
}

async fn scim_user_created(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
    event_ts: DateTime<Utc>,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let org_id = &directory.org_id;
    let provider_user_id = scim::scim_string_field(&event.data, "id");
    let email = scim::scim_primary_email(&event.data);
    if provider_user_id.is_empty() || email.is_empty() {
        let missing = if provider_user_id.is_empty() {
            "id"
        } else {
            "email"
        };
        scim_audit(
            pool,
            org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event, "missingFields": missing }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }

    let existing = db_scim::get_scim_user_state(pool, &directory.id, provider_user_id).await?;
    if let Some(ref state) = existing
        && !state.active
        && let Some(last_ts) = state.last_event_timestamp
        && event_ts <= last_ts
    {
        scim_audit(
            pool,
            org_id,
            "scim.user.resurrection_blocked",
            "scim_user",
            provider_user_id,
            &json!({
                "email": email,
                "scimDirectoryId": directory.id,
                "eventId": event.id,
                "incomingTimestamp": event_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
                "lastEventTimestamp": last_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
            }),
        )
        .await;
        return Ok(scim_skipped("resurrection_blocked"));
    }

    if let Some(ref state) = existing
        && state.active
        && let Some(last_ts) = state.last_event_timestamp
        && event_ts <= last_ts
    {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.out_of_order",
            "scim_event",
            &event.id,
            &json!({
                "eventType": event.event,
                "providerUserId": provider_user_id,
                "incomingTimestamp": event_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
                "lastEventTimestamp": last_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
            }),
        )
        .await;
        return Ok(scim_skipped("out_of_order"));
    }

    let allow = scim_allowed_domains(pool, org_id).await;
    if !allow.is_empty() {
        let domain = email
            .rsplit_once('@')
            .map(|(_, after)| after.to_lowercase())
            .unwrap_or_default();
        if domain.is_empty() || !allow.iter().any(|d| d == &domain) {
            scim_audit(
                pool,
                org_id,
                "scim.user.provision_rejected",
                "scim_user",
                provider_user_id,
                &json!({
                    "email": email,
                    "domain": domain,
                    "scimDirectoryId": directory.id,
                    "reason": "domain_not_allowed",
                    "allowedDomains": allow,
                }),
            )
            .await;
            return Ok(scim_skipped("domain_not_allowed"));
        }
    }

    let was_reactivation = existing.as_ref().is_some_and(|s| !s.active);
    let lower_email = email.trim().to_lowercase();

    if let Some(member) = db_scim::find_scim_member_by_email(pool, org_id, &lower_email).await?
        && member.invited_by.as_deref() != Some(SCIM_ACTOR)
    {
        scim_audit(
            pool,
            org_id,
            "scim.user.provision_collision",
            "scim_user",
            provider_user_id,
            &json!({
                "email": lower_email,
                "conflictingRole": member.role,
                "conflictingInvitedBy": member.invited_by,
                "scimDirectoryId": directory.id,
                "eventId": event.id,
            }),
        )
        .await;
        return Ok(scim_skipped("provision_collision"));
    }

    upsert_scim_user_state(
        pool,
        directory,
        provider_user_id,
        &lower_email,
        event,
        event_ts,
    )
    .await?;
    let role = resolve_derived_scim_role(pool, directory, provider_user_id).await?;
    upsert_scim_membership(pool, org_id, &lower_email, &role, Some(SCIM_ACTOR)).await?;
    scim_audit(
        pool,
        org_id,
        "scim.user.provisioned",
        "scim_user",
        provider_user_id,
        &json!({
            "email": lower_email,
            "role": role,
            "scimDirectoryId": directory.id,
            "eventId": event.id,
            "reactivated": was_reactivation,
        }),
    )
    .await;
    Ok(scim_processed("provisioned"))
}

async fn scim_user_updated(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
    event_ts: DateTime<Utc>,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let org_id = &directory.org_id;
    let provider_user_id = scim::scim_string_field(&event.data, "id");
    let email = scim::scim_primary_email(&event.data);
    if provider_user_id.is_empty() || email.is_empty() {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }

    let Some(existing) =
        db_scim::get_scim_user_state(pool, &directory.id, provider_user_id).await?
    else {
        return scim_user_created(pool, directory, event, event_ts).await;
    };

    if let Some(last_ts) = existing.last_event_timestamp
        && event_ts <= last_ts
    {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.out_of_order",
            "scim_event",
            &event.id,
            &json!({
                "eventType": event.event,
                "providerUserId": provider_user_id,
                "incomingTimestamp": event_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
                "lastEventTimestamp": last_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
            }),
        )
        .await;
        return Ok(scim_skipped("out_of_order"));
    }

    if !existing.active {
        scim_audit(
            pool,
            org_id,
            "scim.user.resurrection_blocked",
            "scim_user",
            provider_user_id,
            &json!({
                "email": email,
                "scimDirectoryId": directory.id,
                "eventId": event.id,
                "reason": "update_while_inactive",
            }),
        )
        .await;
        return Ok(scim_skipped("resurrection_blocked"));
    }

    let lower_email = email.trim().to_lowercase();
    let old_email = existing.email.to_lowercase();
    if lower_email != old_email {
        if let Some(target) = db_scim::find_scim_member_by_email(pool, org_id, &lower_email).await?
        {
            scim_audit(
                pool,
                org_id,
                "scim.user.rekey_collision",
                "scim_user",
                provider_user_id,
                &json!({
                    "fromEmail": old_email,
                    "toEmail": lower_email,
                    "conflictingRole": target.role,
                    "conflictingInvitedBy": target.invited_by,
                    "scimDirectoryId": directory.id,
                    "eventId": event.id,
                }),
            )
            .await;
            return Ok(scim_skipped("rekey_collision"));
        }
        db_scim::delete_scim_membership_by_email(pool, org_id, &old_email, SCIM_ACTOR).await?;
    }

    upsert_scim_user_state(
        pool,
        directory,
        provider_user_id,
        &lower_email,
        event,
        event_ts,
    )
    .await?;
    let role = resolve_derived_scim_role(pool, directory, provider_user_id).await?;
    upsert_scim_membership(pool, org_id, &lower_email, &role, Some(SCIM_ACTOR)).await?;

    let mut meta = Map::new();
    meta.insert("email".to_owned(), Value::String(lower_email.clone()));
    meta.insert("role".to_owned(), Value::String(role));
    meta.insert(
        "scimDirectoryId".to_owned(),
        Value::String(directory.id.clone()),
    );
    meta.insert("eventId".to_owned(), Value::String(event.id.clone()));
    if old_email != lower_email {
        meta.insert("previousEmail".to_owned(), Value::String(old_email));
    }
    scim_audit(
        pool,
        org_id,
        "scim.user.updated",
        "scim_user",
        provider_user_id,
        &Value::Object(meta),
    )
    .await;
    Ok(scim_processed("updated"))
}

async fn scim_user_deleted(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
    event_ts: DateTime<Utc>,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let org_id = &directory.org_id;
    let provider_user_id = scim::scim_string_field(&event.data, "id");
    if provider_user_id.is_empty() {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }

    let Some(existing) =
        db_scim::get_scim_user_state(pool, &directory.id, provider_user_id).await?
    else {
        db_scim::delete_scim_user_groups_for_user(pool, org_id, &directory.id, provider_user_id)
            .await?;
        scim_audit(
            pool,
            org_id,
            "scim.webhook.unknown_user",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event, "providerUserId": provider_user_id }),
        )
        .await;
        return Ok(scim_skipped("unknown_user"));
    };

    if let Some(last_ts) = existing.last_event_timestamp
        && event_ts <= last_ts
    {
        scim_audit(
            pool,
            org_id,
            "scim.webhook.out_of_order",
            "scim_event",
            &event.id,
            &json!({
                "eventType": event.event,
                "providerUserId": provider_user_id,
                "incomingTimestamp": event_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
                "lastEventTimestamp": last_ts.to_rfc3339_opts(SecondsFormat::Secs, true),
            }),
        )
        .await;
        return Ok(scim_skipped("out_of_order"));
    }

    db_scim::delete_scim_membership_by_email(
        pool,
        org_id,
        &existing.email.to_lowercase(),
        SCIM_ACTOR,
    )
    .await?;
    db_scim::delete_scim_user_groups_for_user(pool, org_id, &directory.id, provider_user_id)
        .await?;
    db_scim::mark_scim_user_inactive(pool, &existing.id, &event.id, event_ts).await?;
    scim_audit(
        pool,
        org_id,
        "scim.user.deprovisioned",
        "scim_user",
        provider_user_id,
        &json!({
            "email": existing.email,
            "scimDirectoryId": directory.id,
            "eventId": event.id,
        }),
    )
    .await;
    Ok(scim_processed("deprovisioned"))
}

async fn scim_group_upsert(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let provider_group_id = scim::scim_string_field(&event.data, "id");
    let name = scim::scim_string_field(&event.data, "name");
    if provider_group_id.is_empty() || name.is_empty() {
        scim_audit(
            pool,
            &directory.org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }
    let id = Uuid::new_v4().to_string();
    db_scim::upsert_scim_group_state(
        pool,
        &id,
        &directory.org_id,
        &directory.id,
        provider_group_id,
        name,
    )
    .await?;
    scim_audit(
        pool,
        &directory.org_id,
        "scim.group.synced",
        "scim_group",
        provider_group_id,
        &json!({
            "eventType": event.event,
            "name": name,
            "scimDirectoryId": directory.id,
        }),
    )
    .await;
    Ok(scim_processed("group_synced"))
}

async fn scim_group_deleted(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let provider_group_id = scim::scim_string_field(&event.data, "id");
    if provider_group_id.is_empty() {
        scim_audit(
            pool,
            &directory.org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }
    if let Some(existing) =
        db_scim::get_scim_group_state(pool, &directory.id, provider_group_id).await?
    {
        db_scim::delete_scim_group_state(pool, &existing.id).await?;
    }
    let affected = db_scim::list_scim_user_ids_for_group(
        pool,
        &directory.org_id,
        &directory.id,
        provider_group_id,
    )
    .await?;
    db_scim::delete_scim_user_groups_for_group(
        pool,
        &directory.org_id,
        &directory.id,
        provider_group_id,
    )
    .await?;
    for provider_user_id in affected {
        recompute_scim_member_role(
            pool,
            directory,
            event,
            &provider_user_id,
            provider_group_id,
            "removed",
        )
        .await?;
    }
    scim_audit(
        pool,
        &directory.org_id,
        "scim.group.synced",
        "scim_group",
        provider_group_id,
        &json!({
            "eventType": event.event,
            "deleted": true,
            "scimDirectoryId": directory.id,
        }),
    )
    .await;
    Ok(scim_processed("group_deleted"))
}

async fn scim_group_user_added(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let provider_user_id = scim::scim_string_field(&event.data, "user_id");
    let provider_group_id = scim::scim_string_field(&event.data, "directory_group_id");
    if provider_user_id.is_empty() || provider_group_id.is_empty() {
        scim_audit(
            pool,
            &directory.org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }
    let id = Uuid::new_v4().to_string();
    db_scim::add_scim_user_group(
        pool,
        &id,
        &directory.org_id,
        &directory.id,
        provider_user_id,
        provider_group_id,
    )
    .await?;
    recompute_scim_member_role(
        pool,
        directory,
        event,
        provider_user_id,
        provider_group_id,
        "added",
    )
    .await?;
    Ok(scim_processed("group_membership_added"))
}

async fn scim_group_user_removed(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
) -> Result<ScimDispatchResult, sqlx::Error> {
    let provider_user_id = scim::scim_string_field(&event.data, "user_id");
    let provider_group_id = scim::scim_string_field(&event.data, "directory_group_id");
    if provider_user_id.is_empty() || provider_group_id.is_empty() {
        scim_audit(
            pool,
            &directory.org_id,
            "scim.webhook.malformed_payload",
            "scim_event",
            &event.id,
            &json!({ "eventType": event.event }),
        )
        .await;
        return Ok(scim_skipped("malformed_payload"));
    }
    db_scim::remove_scim_user_group(
        pool,
        &directory.org_id,
        &directory.id,
        provider_user_id,
        provider_group_id,
    )
    .await?;
    recompute_scim_member_role(
        pool,
        directory,
        event,
        provider_user_id,
        provider_group_id,
        "removed",
    )
    .await?;
    Ok(scim_processed("group_membership_removed"))
}

async fn upsert_scim_user_state(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    provider_user_id: &str,
    lower_email: &str,
    event: &ScimEvent,
    event_ts: DateTime<Utc>,
) -> Result<(), sqlx::Error> {
    let first_name = scim::scim_string_field(&event.data, "first_name");
    let last_name = scim::scim_string_field(&event.data, "last_name");
    let id = Uuid::new_v4().to_string();
    db_scim::upsert_scim_user_state(
        pool,
        &id,
        &directory.org_id,
        &directory.id,
        provider_user_id,
        lower_email,
        (!first_name.is_empty()).then_some(first_name),
        (!last_name.is_empty()).then_some(last_name),
        &event.id,
        event_ts,
    )
    .await
}

async fn scim_group_role_mappings_map(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
) -> Result<HashMap<String, String>, sqlx::Error> {
    let rows =
        db_scim::list_scim_group_role_mappings(pool, &directory.org_id, &directory.id).await?;
    let mut map = HashMap::with_capacity(rows.len());
    for row in rows {
        map.insert(row.provider_group_id, row.role);
    }
    Ok(map)
}

async fn resolve_derived_scim_role(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    provider_user_id: &str,
) -> Result<String, sqlx::Error> {
    let group_ids =
        db_scim::list_scim_user_group_ids(pool, &directory.org_id, &directory.id, provider_user_id)
            .await?;
    let mappings = scim_group_role_mappings_map(pool, directory).await?;
    Ok(scim::derive_scim_role(
        &group_ids,
        &mappings,
        &directory.default_role,
    ))
}

async fn recompute_scim_member_role(
    pool: &PgPool,
    directory: &ScimDirectoryRow,
    event: &ScimEvent,
    provider_user_id: &str,
    provider_group_id: &str,
    change: &str,
) -> Result<(), sqlx::Error> {
    let user_state = db_scim::get_scim_user_state(pool, &directory.id, provider_user_id).await?;
    let Some(state) = user_state.filter(|s| s.active) else {
        scim_audit(
            pool,
            &directory.org_id,
            "scim.group.membership_changed",
            "scim_user",
            provider_user_id,
            &json!({
                "eventType": event.event,
                "change": change,
                "providerGroupId": provider_group_id,
                "scimDirectoryId": directory.id,
                "roleRecomputed": false,
            }),
        )
        .await;
        return Ok(());
    };

    let derived_role = resolve_derived_scim_role(pool, directory, provider_user_id).await?;
    let lower_email = state.email.to_lowercase();
    upsert_scim_membership(
        pool,
        &directory.org_id,
        &lower_email,
        &derived_role,
        Some(SCIM_ACTOR),
    )
    .await?;
    scim_audit(
        pool,
        &directory.org_id,
        "scim.group.membership_changed",
        "scim_user",
        provider_user_id,
        &json!({
            "eventType": event.event,
            "change": change,
            "providerGroupId": provider_group_id,
            "scimDirectoryId": directory.id,
            "email": lower_email,
            "derivedRole": derived_role,
            "roleRecomputed": true,
        }),
    )
    .await;
    Ok(())
}

async fn upsert_scim_membership(
    pool: &PgPool,
    org_id: &str,
    lower_email: &str,
    role: &str,
    invited_by: Option<&str>,
) -> Result<(), sqlx::Error> {
    if let Some(existing) = db_scim::find_scim_member_by_email(pool, org_id, lower_email).await? {
        db_scim::update_scim_membership_by_email(
            pool,
            &existing.id,
            org_id,
            lower_email,
            role,
            invited_by,
        )
        .await?;
        return Ok(());
    }
    let id = Uuid::new_v4().to_string();
    db_scim::insert_scim_membership(pool, &id, org_id, lower_email, role, invited_by).await
}

async fn scim_allowed_domains(pool: &PgPool, org_id: &str) -> Vec<String> {
    let Some(def) = get_definition("auth.allowedEmailDomains") else {
        return Vec::new();
    };
    let mut tenant_rows = HashMap::new();
    if let Ok(Some(raw)) =
        db_org::get_org_config_value(pool, org_id, "auth.allowedEmailDomains").await
        && let Ok(v) = serde_json::from_str::<Value>(raw.0.get())
    {
        tenant_rows.insert("auth.allowedEmailDomains".to_owned(), v);
    }
    let lookup_env = |name: &str| std::env::var(name).ok();
    let val = resolve_one(def, &tenant_rows, &lookup_env).0;
    let raw = val.as_str().unwrap_or("");
    raw.split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect()
}
