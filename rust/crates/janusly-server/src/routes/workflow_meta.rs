use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::orgconfig::matches_forbidden_value;
use janusly_core::rbac::Role;
use janusly_core::wire::{
    BEFORE_ID_SENTINEL, format_millis_utc, format_rfc3339_nano_local, parse_events_cursor,
    raw_or_null,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_extras as db_extra;
use janusly_db::workflow_meta::{self as db_meta, UpsertWorkflowMeta, WorkflowMetadataRow};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;
const INPUT_PRESET_MAX_PER_WORKFLOW: i64 = 20;
const INPUT_PRESET_MAX_BYTES: usize = 64 << 10;
const INPUT_PRESET_NAME_MAX_UTF16: usize = 60;

const WF_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};
const WF_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};
const WF_ADMIN_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("workflows.write"),
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowMetadataBody {
    #[serde(default)]
    owners: Option<Vec<String>>,
    #[serde(default)]
    tags: Option<Vec<String>>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    slack_channel: Option<String>,
    #[serde(default)]
    linear_project: Option<String>,
    #[serde(default)]
    severity_default: Option<String>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    runbook_markdown: Option<String>,
    #[serde(default)]
    ai_guidance_markdown: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkflowSloBody {
    success_rate_percent: Option<f64>,
    mttr_seconds: Option<i64>,
    p95_duration_ms: Option<i64>,
    budget_blocks_per_window: Option<i64>,
    stuck_waiting_nodes_max: Option<i64>,
    window_days: i64,
}

pub async fn list_workflow_trash(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_READ_GATE).await {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pairs = query_pairs(&uri);
    let mut limit: i32 = 100;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && (1..=200).contains(&n)
    {
        limit = n;
    }
    let mut before_deleted_at = Utc::now() + ChronoDuration::hours(1);
    let mut before_id = BEFORE_ID_SENTINEL.to_owned();
    if let Some(cursor) = query_first(&pairs, "before")
        && !cursor.is_empty()
        && let Some((at, id)) = parse_events_cursor(cursor)
    {
        before_deleted_at = at;
        before_id = id;
    }

    let rows = match db_extra::list_deleted_workflow_rows(
        resolver.pool(),
        &ctx.org_id,
        before_deleted_at,
        &before_id,
        limit,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let items: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let last_run_status = if row.last_run_status.is_empty() {
                Value::Null
            } else {
                Value::String(row.last_run_status)
            };
            let tags = match row.tags.0 {
                Value::Array(arr) => Value::Array(arr),
                _ => Value::Array(Vec::new()),
            };
            serde_json::json!({
                "bufferedTriggerCount": row.buffered_trigger_count,
                "createdAt": row.created_at.map(format_millis_utc),
                "createdBy": row.created_by,
                "deletedAt": row.deleted_at.map(format_millis_utc),
                "folder": row.folder,
                "id": row.id,
                "lastRunStatus": last_run_status,
                "name": row.name,
                "orgId": row.org_id,
                "pausedReason": row.paused_reason,
                "runCount": row.run_count,
                "status": row.status,
                "tags": tags,
            })
        })
        .collect();

    write_unversioned(OpResult::ok(&items))
}

pub async fn get_workflow_metadata(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_READ_GATE).await {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, &workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }
    match db_meta::get_workflow_metadata(pool, &ctx.org_id, &workflow_id).await {
        Ok(Some(row)) => write_unversioned(OpResult::ok(
            &serde_json::json!({ "metadata": metadata_view(&row) }),
        )),
        Ok(None) => write_unversioned(OpResult::ok(
            &serde_json::json!({ "metadata": Value::Null }),
        )),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

pub async fn post_workflow_metadata(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(post_workflow_metadata_core(&state, &ctx, &workflow_id, body).await)
}

pub async fn post_workflow_slo(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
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
        &req_id,
        WF_ADMIN_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(post_workflow_slo_core(&state, &ctx, &workflow_id, body).await)
}

pub async fn post_workflow_upstream_sources(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(post_workflow_upstream_sources_core(&state, &ctx, &workflow_id, body).await)
}

pub async fn post_workflow_folder(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(post_workflow_folder_core(&state, &ctx, &workflow_id, body).await)
}

pub async fn post_workflow_tags(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(post_workflow_tags_core(&state, &ctx, &workflow_id, body).await)
}

pub async fn list_workflow_tags(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_READ_GATE).await {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    match db_meta::list_distinct_workflow_tags(resolver.pool(), &ctx.org_id).await {
        Ok(tags) => write_unversioned(OpResult::ok(&serde_json::json!({ "tags": tags }))),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

pub async fn list_workflow_folders(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_READ_GATE).await {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    match db_meta::list_distinct_workflow_folders(resolver.pool(), &ctx.org_id).await {
        Ok(folders) => write_unversioned(OpResult::ok(&serde_json::json!({ "folders": folders }))),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

pub async fn rename_workflow_folder_bulk(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(rename_folder_core(&state, &ctx, body).await)
}

pub async fn delete_workflow_folder_bulk(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(delete_folder_core(&state, &ctx, body).await)
}

pub async fn assign_workflow_folder_bulk(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(assign_folder_core(&state, &ctx, body).await)
}

pub async fn assign_workflow_tags_bulk(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(assign_tags_core(&state, &ctx, body).await)
}

pub async fn rename_workflow_tag_bulk(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(rename_tag_core(&state, &ctx, body).await)
}

pub async fn delete_workflow_tag_bulk(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(delete_tag_core(&state, &ctx, body).await)
}

pub async fn list_input_presets(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_READ_GATE).await {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, &workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }
    let rows = match db_meta::list_workflow_input_presets(pool, &ctx.org_id, &workflow_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let presets: Vec<Value> = rows.into_iter().map(input_preset_view).collect();
    write_unversioned(OpResult::ok(&serde_json::json!({ "presets": presets })))
}

pub async fn put_input_preset(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(put_input_preset_core(&state, &ctx, &workflow_id, body).await)
}

pub async fn delete_input_preset(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path((workflow_id, name)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, WF_WRITE_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, &workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }
    match db_meta::delete_workflow_input_preset(pool, &ctx.org_id, &workflow_id, &name).await {
        Ok(0) => write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "input_preset_not_found",
            "Preset not found",
            None,
        )),
        Ok(_) => write_unversioned(OpResult::ok(&serde_json::json!({ "ok": true }))),
        Err(_) => write_unversioned(OpResult::internal_error()),
    }
}

async fn post_workflow_metadata_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    #[derive(Deserialize)]
    struct Wrapper {
        metadata: Option<WorkflowMetadataBody>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_metadata_invalid",
            "invalid workflow metadata body",
            None,
        );
    };
    let Ok(Wrapper {
        metadata: Some(meta),
    }) = serde_json::from_slice::<Wrapper>(&bytes)
    else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_metadata_invalid",
            "invalid workflow metadata body",
            None,
        );
    };

    if let Some(msg) = validate_metadata_body(&meta) {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_metadata_invalid",
            msg,
            None,
        );
    }

    let id = Uuid::new_v4().to_string();
    let owners_vec = meta.owners.unwrap_or_default();
    let tags_vec = meta.tags.unwrap_or_default();
    let owners_val = serde_json::json!(owners_vec);
    let tags_val = serde_json::json!(tags_vec);
    let description = meta.description.unwrap_or_default();
    let slack_channel = meta.slack_channel.unwrap_or_default();
    let linear_project = meta.linear_project.unwrap_or_default();
    let severity_default = meta.severity_default.unwrap_or_default();
    let folder = meta.folder.unwrap_or_default();
    let runbook_markdown = meta.runbook_markdown.unwrap_or_default();
    let ai_guidance_markdown = meta.ai_guidance_markdown.unwrap_or_default();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let row = match db_meta::upsert_workflow_metadata(
        pool,
        UpsertWorkflowMeta {
            id: &id,
            org_id: &ctx.org_id,
            workflow_id,
            owners: &owners_val,
            tags: &tags_val,
            description: (!description.is_empty()).then_some(description.as_str()),
            slack_channel: (!slack_channel.is_empty()).then_some(slack_channel.as_str()),
            linear_project: (!linear_project.is_empty()).then_some(linear_project.as_str()),
            severity_default: (!severity_default.is_empty()).then_some(severity_default.as_str()),
            folder: (!folder.is_empty()).then_some(folder.as_str()),
            runbook_markdown: (!runbook_markdown.is_empty()).then_some(runbook_markdown.as_str()),
            ai_guidance_markdown: (!ai_guidance_markdown.is_empty())
                .then_some(ai_guidance_markdown.as_str()),
            created_by: actor_id,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let view = metadata_view(&row);
    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({
        "workflowId": workflow_id,
        "after": metadata_for_audit(&view),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.metadata.set",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({ "metadata": view }))
}

async fn post_workflow_slo_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let slo = match decode_workflow_slo_mutation(body).await {
        Ok(s) => s,
        Err(_) => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_slo_invalid",
                "Invalid SLO body",
                None,
            );
        }
    };
    let slo_json = match slo.as_ref() {
        None => Value::Null,
        Some(s) => {
            if !valid_workflow_slo(s) {
                return OpResult::error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "workflow_slo_invalid",
                    "windowDays must be 7, 14 or 30 and every threshold non-negative",
                    None,
                );
            }
            match serde_json::to_value(s) {
                Ok(v) => v,
                Err(_) => return OpResult::internal_error(),
            }
        }
    };

    let pool = resolver.pool();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    match db_meta::lock_workflow_for_rollout_tx(&mut tx, &ctx.org_id, workflow_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }
    let Some(latest) =
        (match db_meta::get_latest_workflow_reliability_tx(&mut tx, &ctx.org_id, workflow_id).await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            "Workflow has no saved version",
            None,
        );
    };
    let Some(version_id) =
        (match db_meta::set_latest_workflow_slo_tx(&mut tx, &ctx.org_id, workflow_id, &slo_json)
            .await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            "Workflow has no saved version",
            None,
        );
    };
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    let prev_slo = raw_or_null(latest.slo_json.map(|j| j.0));
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = serde_json::json!({
        "workflowId": workflow_id,
        "versionId": version_id,
        "cleared": slo.is_none(),
        "slo": slo_json,
        "previousSlo": prev_slo,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.slo.set",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({
        "workflowId": workflow_id,
        "slo": slo_json,
        "versionId": version_id,
    }))
}

async fn post_workflow_upstream_sources_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct BodyIn {
        upstream_health_sources: Option<Vec<String>>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_upstream_sources_invalid",
            "upstreamHealthSources must be an array of strings",
            None,
        );
    };
    let Ok(BodyIn {
        upstream_health_sources: Some(raw_sources),
    }) = serde_json::from_slice::<BodyIn>(&bytes)
    else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_upstream_sources_invalid",
            "upstreamHealthSources must be an array of strings",
            None,
        );
    };
    let sources = match validate_upstream_tags(&raw_sources) {
        Ok(s) => s,
        Err(reason) => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_upstream_sources_invalid",
                reason,
                None,
            );
        }
    };
    let sources_val = serde_json::json!(sources);

    let pool = resolver.pool();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    match db_meta::lock_workflow_for_rollout_tx(&mut tx, &ctx.org_id, workflow_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }
    let Some(latest) =
        (match db_meta::get_latest_workflow_reliability_tx(&mut tx, &ctx.org_id, workflow_id).await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        })
    else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            "Workflow has no saved version",
            None,
        );
    };
    let Some(version_id) = (match db_meta::set_latest_workflow_upstream_sources_tx(
        &mut tx,
        &ctx.org_id,
        workflow_id,
        &sources_val,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "workflow_not_found",
            "Workflow has no saved version",
            None,
        );
    };
    let resumed = match db_meta::resume_upstream_paused_workflows_tx(
        &mut tx,
        &ctx.org_id,
        Some(workflow_id),
        None,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let prev_sources = raw_or_null(latest.upstream_health_sources.map(|j| j.0));
    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({
        "workflowId": workflow_id,
        "versionId": version_id,
        "upstreamHealthSources": sources_val,
        "previousUpstreamHealthSources": prev_sources,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.upstream_sources.set",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    for wf_id in &resumed {
        let resume_audit_id = Uuid::new_v4().to_string();
        let meta = serde_json::json!({
            "via": "workflow_upstream_sources_updated",
            "versionId": version_id,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &resume_audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "workflow.resumed.upstream",
                target_type: Some("workflow"),
                target_id: Some(wf_id),
                metadata: &meta,
            },
        )
        .await;
    }

    OpResult::ok(&serde_json::json!({
        "workflowId": workflow_id,
        "versionId": version_id,
        "upstreamHealthSources": sources_val,
        "resumed": !resumed.is_empty(),
    }))
}

async fn post_workflow_folder_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    #[derive(Deserialize)]
    struct FolderBody {
        #[serde(default)]
        folder: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "invalid folder body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<FolderBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "invalid folder body",
            None,
        );
    };
    let folder = parsed.folder.unwrap_or_default();
    if folder.len() > 120 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "invalid folder body",
            None,
        );
    }

    let id = Uuid::new_v4().to_string();
    let folder_opt = (!folder.is_empty()).then_some(folder.as_str());
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let row = match db_meta::set_workflow_folder_only(
        pool,
        &id,
        &ctx.org_id,
        workflow_id,
        folder_opt,
        actor_id,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({
        "workflowId": workflow_id,
        "folder": row.folder,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.metadata.set",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({ "metadata": metadata_view(&row) }))
}

async fn post_workflow_tags_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    #[derive(Deserialize)]
    struct TagsBody {
        tags: Option<Vec<String>>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "body must carry a tags array; this route replaces the whole list",
            None,
        );
    };
    let Ok(TagsBody { tags: Some(tags) }) = serde_json::from_slice::<TagsBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "body must carry a tags array; this route replaces the whole list",
            None,
        );
    };
    if tags.len() > 30 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "body must carry a tags array; this route replaces the whole list",
            None,
        );
    }
    for tag in &tags {
        if tag.trim().is_empty() || tag.len() > 60 {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "workflow_metadata_invalid",
                "tags must be 1..60 characters",
                None,
            );
        }
    }

    let id = Uuid::new_v4().to_string();
    let tags_val = serde_json::json!(tags);
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let row = match db_meta::set_workflow_tags_only(
        pool,
        &id,
        &ctx.org_id,
        workflow_id,
        &tags_val,
        actor_id,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({
        "workflowId": workflow_id,
        "tags": tags,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.tag.set",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({ "metadata": metadata_view(&row) }))
}

async fn rename_folder_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    struct RenameBody {
        #[serde(default)]
        from: String,
        #[serde(default)]
        to: String,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "from and to are required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<RenameBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "from and to are required",
            None,
        );
    };
    if parsed.from.trim().is_empty() || parsed.to.trim().is_empty() || parsed.to.len() > 120 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "from and to are required",
            None,
        );
    }

    let pool = resolver.pool();
    let changed =
        match db_meta::rename_workflow_folder_bulk(pool, &ctx.org_id, &parsed.from, &parsed.to)
            .await
        {
            Ok(n) => n,
            Err(_) => return OpResult::internal_error(),
        };
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({ "from": parsed.from, "to": parsed.to, "affected": changed });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.folder.renamed",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
    OpResult::ok(&serde_json::json!({ "ok": true, "affected": changed }))
}

async fn delete_folder_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    struct DeleteBody {
        #[serde(default)]
        folder: String,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "folder is required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<DeleteBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "folder is required",
            None,
        );
    };
    if parsed.folder.trim().is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "folder is required",
            None,
        );
    }

    let pool = resolver.pool();
    let changed =
        match db_meta::delete_workflow_folder_bulk(pool, &ctx.org_id, &parsed.folder).await {
            Ok(n) => n,
            Err(_) => return OpResult::internal_error(),
        };
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({ "folder": parsed.folder, "affected": changed });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.folder.deleted",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
    OpResult::ok(&serde_json::json!({ "ok": true, "affected": changed }))
}

async fn assign_folder_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AssignBody {
        #[serde(default)]
        workflow_ids: Option<Vec<String>>,
        #[serde(default)]
        folder: Option<String>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "workflowIds (1..100) required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<AssignBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "workflowIds (1..100) required",
            None,
        );
    };
    let workflow_ids = parsed.workflow_ids.unwrap_or_default();
    let folder = parsed.folder.unwrap_or_default();
    if workflow_ids.is_empty() || workflow_ids.len() > 100 || folder.len() > 120 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "workflowIds (1..100) required",
            None,
        );
    }

    let pool = resolver.pool();
    let owned =
        match db_meta::list_owned_active_workflow_ids(pool, &ctx.org_id, &workflow_ids).await {
            Ok(ids) => ids,
            Err(_) => return OpResult::internal_error(),
        };
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if !owned.is_empty() {
        let folder_opt = (!folder.is_empty()).then_some(folder.as_str());
        if db_meta::set_workflow_folder_bulk(pool, &ctx.org_id, &owned, folder_opt, actor_id)
            .await
            .is_err()
        {
            return OpResult::internal_error();
        }
    }
    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({
        "folder": folder,
        "workflowIds": owned,
        "affected": owned.len(),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.folder.bulk_assigned",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
    OpResult::ok(&serde_json::json!({ "ok": true, "affected": owned.len() }))
}

async fn assign_tags_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct AssignBody {
        #[serde(default)]
        workflow_ids: Vec<String>,
        #[serde(default)]
        tag: String,
        #[serde(default)]
        remove: bool,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "workflowIds and tag required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<AssignBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "workflowIds and tag required",
            None,
        );
    };
    if parsed.workflow_ids.is_empty()
        || parsed.workflow_ids.len() > 100
        || parsed.tag.trim().is_empty()
        || parsed.tag.len() > 60
    {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "workflowIds and tag required",
            None,
        );
    }

    let pool = resolver.pool();
    let owned = match db_meta::list_owned_active_workflow_ids(
        pool,
        &ctx.org_id,
        &parsed.workflow_ids,
    )
    .await
    {
        Ok(ids) => ids,
        Err(_) => return OpResult::internal_error(),
    };
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if !owned.is_empty() {
        let res = if parsed.remove {
            db_meta::remove_workflow_tag_bulk(pool, &ctx.org_id, &owned, &parsed.tag).await
        } else {
            db_meta::add_workflow_tag_bulk(pool, &ctx.org_id, &owned, &parsed.tag, actor_id).await
        };
        if res.is_err() {
            return OpResult::internal_error();
        }
    }
    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({
        "tag": parsed.tag,
        "remove": parsed.remove,
        "workflowIds": owned,
        "affected": owned.len(),
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.tags.bulk_assigned",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
    OpResult::ok(&serde_json::json!({ "ok": true, "affected": owned.len() }))
}

async fn rename_tag_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    struct RenameBody {
        #[serde(default)]
        from: String,
        #[serde(default)]
        to: String,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "from and to are required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<RenameBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "from and to are required",
            None,
        );
    };
    if parsed.from.trim().is_empty() || parsed.to.trim().is_empty() || parsed.to.len() > 60 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "from and to are required",
            None,
        );
    }

    let pool = resolver.pool();
    let changed = match db_meta::rename_workflow_tag_bulk(
        pool,
        &ctx.org_id,
        &parsed.from,
        &parsed.to,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({ "from": parsed.from, "to": parsed.to, "affected": changed });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.tag.renamed",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
    OpResult::ok(&serde_json::json!({ "ok": true, "affected": changed }))
}

async fn delete_tag_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    #[derive(Deserialize)]
    struct DeleteBody {
        #[serde(default)]
        tag: String,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "tag is required",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<DeleteBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "tag is required",
            None,
        );
    };
    if parsed.tag.trim().is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_metadata_invalid",
            "tag is required",
            None,
        );
    }

    let pool = resolver.pool();
    let changed = match db_meta::delete_workflow_tag_bulk(pool, &ctx.org_id, &parsed.tag).await {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = serde_json::json!({ "tag": parsed.tag, "affected": changed });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "workflow.tag.deleted",
            target_type: None,
            target_id: None,
            metadata: &meta,
        },
    )
    .await;
    OpResult::ok(&serde_json::json!({ "ok": true, "affected": changed }))
}

async fn put_input_preset_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    match db_meta::owns_active_workflow(pool, &ctx.org_id, workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    }

    #[derive(Deserialize)]
    struct PresetBody {
        #[serde(default)]
        name: String,
        input: Option<Box<serde_json::value::RawValue>>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "input_preset_invalid",
            "name (1-60 chars) and input are required",
            None,
        );
    };
    let parsed = serde_json::from_slice::<PresetBody>(&bytes).ok();
    let name = parsed
        .as_ref()
        .map(|p| p.name.trim().to_owned())
        .unwrap_or_default();
    let raw_input = parsed.and_then(|p| p.input);
    let Some(raw_input) = raw_input else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "input_preset_invalid",
            "name (1-60 chars) and input are required",
            None,
        );
    };
    let raw_str = raw_input.get();
    if name.is_empty()
        || name.encode_utf16().count() > INPUT_PRESET_NAME_MAX_UTF16
        || raw_str.is_empty()
    {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "input_preset_invalid",
            "name (1-60 chars) and input are required",
            None,
        );
    }
    if raw_str.len() > INPUT_PRESET_MAX_BYTES {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "input_preset_too_large",
            "preset input exceeds 64 KiB",
            None,
        );
    }
    let Ok(decoded_input) = serde_json::from_str::<Value>(raw_str) else {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "input_preset_invalid",
            "input must be valid JSON",
            None,
        );
    };
    if preset_holds_secret_shaped_value(&decoded_input) {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "input_preset_secret_shaped",
            "preset input looks like credential material; reference secrets from credentials instead",
            None,
        );
    }

    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    if db_meta::acquire_workflow_input_preset_lock_tx(&mut tx, &ctx.org_id, workflow_id)
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }
    let count =
        match db_meta::count_workflow_input_presets_tx(&mut tx, &ctx.org_id, workflow_id).await {
            Ok(c) => c,
            Err(_) => return OpResult::internal_error(),
        };
    if count >= INPUT_PRESET_MAX_PER_WORKFLOW {
        let replaces = match db_meta::workflow_input_preset_exists_tx(
            &mut tx,
            &ctx.org_id,
            workflow_id,
            &name,
        )
        .await
        {
            Ok(b) => b,
            Err(_) => return OpResult::internal_error(),
        };
        if !replaces {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "input_preset_limit",
                "a workflow holds at most 20 presets; delete one first",
                None,
            );
        }
    }

    let preset_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let row = match db_meta::upsert_workflow_input_preset_tx(
        &mut tx,
        &preset_id,
        &ctx.org_id,
        workflow_id,
        &name,
        &decoded_input,
        actor_id,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    OpResult::ok(&serde_json::json!({ "preset": input_preset_view(row) }))
}

fn metadata_view(row: &WorkflowMetadataRow) -> Value {
    serde_json::json!({
        "aiGuidanceMarkdown": row.ai_guidance_markdown,
        "createdAt": format_millis_utc(row.created_at),
        "description": row.description,
        "folder": row.folder,
        "linearProject": row.linear_project,
        "owners": row.owners.0,
        "runbookMarkdown": row.runbook_markdown,
        "severityDefault": row.severity_default,
        "slackChannel": row.slack_channel,
        "tags": row.tags.0,
        "updatedAt": format_millis_utc(row.updated_at),
        "workflowId": row.workflow_id,
    })
}

fn metadata_for_audit(view: &Value) -> Value {
    let mut map = view.as_object().cloned().unwrap_or_default();
    let guidance_len = map
        .get("aiGuidanceMarkdown")
        .and_then(Value::as_str)
        .map(str::len)
        .unwrap_or(0);
    map.insert(
        "aiGuidanceMarkdown".to_owned(),
        serde_json::json!({
            "configured": guidance_len > 0,
            "bytes": guidance_len,
        }),
    );
    Value::Object(map)
}

fn validate_metadata_body(body: &WorkflowMetadataBody) -> Option<&'static str> {
    if body.owners.as_ref().is_some_and(|v| v.len() > 20) {
        return Some("at most 20 owners");
    }
    if body.tags.as_ref().is_some_and(|v| v.len() > 30) {
        return Some("at most 30 tags");
    }
    if body.description.as_deref().unwrap_or("").len() > 4000
        || body.runbook_markdown.as_deref().unwrap_or("").len() > 65536
        || body.ai_guidance_markdown.as_deref().unwrap_or("").len() > 16384
        || body.slack_channel.as_deref().unwrap_or("").len() > 200
        || body.linear_project.as_deref().unwrap_or("").len() > 200
        || body.folder.as_deref().unwrap_or("").len() > 120
    {
        return Some("metadata field exceeds its cap");
    }
    let sev = body.severity_default.as_deref().unwrap_or("");
    if !sev.is_empty() && !matches!(sev, "p1" | "p2" | "p3" | "p4") {
        return Some("unknown severityDefault");
    }
    if let Some(tags) = body.tags.as_ref() {
        for tag in tags {
            if tag.trim().is_empty() || tag.len() > 60 {
                return Some("tags must be 1..60 characters");
            }
        }
    }
    None
}

async fn decode_workflow_slo_mutation(body: Body) -> Result<Option<WorkflowSloBody>, ()> {
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.map_err(|_| ())?;
    let val: Value = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let obj = val.as_object().ok_or(())?;
    let slo_val = obj.get("slo").ok_or(())?;
    if slo_val.is_null() {
        return Ok(None);
    }
    let slo_obj = slo_val.as_object().ok_or(())?;
    for required in [
        "successRatePercent",
        "mttrSeconds",
        "p95DurationMs",
        "budgetBlocksPerWindow",
        "stuckWaitingNodesMax",
        "windowDays",
    ] {
        if !slo_obj.contains_key(required) {
            return Err(());
        }
    }
    let parsed: WorkflowSloBody = serde_json::from_value(slo_val.clone()).map_err(|_| ())?;
    Ok(Some(parsed))
}

fn valid_workflow_slo(slo: &WorkflowSloBody) -> bool {
    if !matches!(slo.window_days, 7 | 14 | 30) {
        return false;
    }
    if let Some(rate) = slo.success_rate_percent
        && !(0.0..=100.0).contains(&rate)
    {
        return false;
    }
    for opt in [
        slo.mttr_seconds,
        slo.p95_duration_ms,
        slo.budget_blocks_per_window,
        slo.stuck_waiting_nodes_max,
    ] {
        if let Some(v) = opt
            && v < 0
        {
            return false;
        }
    }
    true
}

fn validate_upstream_tags(tags: &[String]) -> Result<Vec<String>, &'static str> {
    if tags.len() > 50 {
        return Err("upstreamHealthSources allows at most 50 names");
    }
    let mut normalized = Vec::with_capacity(tags.len());
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.len() > 80 {
            return Err("upstreamHealthSources entries must be 1..80 characters");
        }
        normalized.push(trimmed.to_owned());
    }
    Ok(normalized)
}

fn input_preset_view(row: db_meta::WorkflowInputPresetRow) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(row.id));
    map.insert("name".to_owned(), Value::String(row.name));
    let input_raw = raw_or_null(Some(row.input_json.0));
    let input_val: Value = serde_json::from_str(input_raw.get()).unwrap_or(Value::Null);
    map.insert("input".to_owned(), input_val);
    map.insert(
        "updatedAt".to_owned(),
        Value::String(format_rfc3339_nano_local(row.updated_at)),
    );
    if let Some(cb) = row.created_by {
        map.insert("createdBy".to_owned(), Value::String(cb));
    }
    Value::Object(map)
}

fn preset_holds_secret_shaped_value(value: &Value) -> bool {
    match value {
        Value::String(s) => matches_forbidden_value(s),
        Value::Object(map) => map.values().any(preset_holds_secret_shaped_value),
        Value::Array(arr) => arr.iter().any(preset_holds_secret_shaped_value),
        _ => false,
    }
}
