use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::Utc;
use janusly_core::rbac::Role;
use janusly_core::tools::{
    builtin_catalog_entries, catalog_digest, primitive_capabilities, project_exposed_mcp_tools,
    sanitize_operator_reason, trigger_capabilities, AuthoringCatalog, CredentialCapability,
    RawExposedMcpRow, SubworkflowCapability, CATALOG_SCHEMA_VERSION, MAX_DYNAMIC_CATALOG_ENTRIES,
    MAX_OPERATOR_REASON_RUNES, WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER,
    WORKFLOW_STATUS_PAUSED_MANUAL,
};
use janusly_core::wire::format_rfc3339_nano_go_local;
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::workflow_lifecycle as db_wfl;
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const JSON_RECORD_MAX_BYTES: usize = 1 << 20;

const AUTH_ONLY_GATE: RouteGate = RouteGate {
    role: None,
    permission: None,
};
const WORKFLOWS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};
const AUTHORING_CAPABILITIES_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("ai.write"),
};

/* ----------------------------- /tools & /v1/tools ------------------------- */

pub async fn get_tools_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let _ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AUTH_ONLY_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(OpResult::ok(&builtin_catalog_entries()))
}

pub async fn get_tools_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let _ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AUTH_ONLY_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, OpResult::ok(&builtin_catalog_entries()))
}

/* --------------------- DELETE /workflows/{workflowId} --------------------- */

pub async fn delete_workflow(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    match db_wfl::deactivate_workflow(resolver.pool(), &ctx.org_id, &workflow_id).await {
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
    let actor = if ctx.user_id.is_empty() {
        None
    } else {
        Some(ctx.user_id.as_str())
    };
    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = json!({ "soft": true });
    let _ = insert_audit_log_row(
        resolver.pool(),
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.deleted",
            target_type: Some("workflow"),
            target_id: Some(&workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;
    write_unversioned(OpResult::ok(&json!({
        "workflowId": workflow_id,
        "ok": true,
    })))
}

/* ---------------- POST /[v1/]workflows/{id}/pause ------------------------- */

async fn decode_json_record(body: Body) -> Result<Map<String, Value>, OpResult> {
    let raw = match to_bytes(body, JSON_RECORD_MAX_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return Err(OpResult::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "server_request_failed",
                format!("Request body too large. Limit is {JSON_RECORD_MAX_BYTES} bytes"),
                None,
            ));
        }
    };
    if raw.is_empty() {
        return Ok(Map::new());
    }
    let value: Value = serde_json::from_slice(&raw).map_err(|_| {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "server_request_failed",
            "Invalid JSON body",
            None,
        )
    })?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Ok(Map::new()),
    }
}

async fn pause_workflow_core(
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    if workflow_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_workflow_id_required",
            "workflowId is required",
            None,
        );
    }
    let record = match decode_json_record(body).await {
        Ok(m) => m,
        Err(rejection) => return rejection,
    };
    let reason = match record.get("reason") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "workflows_pause_reason_invalid",
                "reason must be a string",
                None,
            );
        }
    };
    if reason.chars().count() > MAX_OPERATOR_REASON_RUNES {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_pause_reason_invalid",
            "reason must be at most 500 characters",
            None,
        );
    }

    let sanitized = sanitize_operator_reason(reason);
    let outcome = match db_wfl::pause_workflow(
        pool,
        &ctx.org_id,
        workflow_id,
        WORKFLOW_STATUS_PAUSED_MANUAL,
        WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER,
        &sanitized,
    )
    .await
    {
        Ok(Some(o)) => o,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let changed = outcome.previous != outcome.status;
    if changed {
        let actor = if ctx.user_id.is_empty() {
            None
        } else {
            Some(ctx.user_id.as_str())
        };
        let audit_id = Uuid::new_v4().to_string();
        let audit_meta = json!({
            "previousStatus": outcome.previous,
            "hasReason": !outcome.reason.is_empty(),
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor,
                action: "workflow.paused",
                target_type: Some("workflow"),
                target_id: Some(workflow_id),
                metadata: &audit_meta,
            },
        )
        .await;
    }

    OpResult::ok(&json!({
        "ok": true,
        "workflowId": workflow_id,
        "status": outcome.status,
        "changed": changed,
    }))
}

pub async fn pause_workflow_unversioned(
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
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(pause_workflow_core(resolver.pool(), &ctx, &workflow_id, body).await)
}

pub async fn pause_workflow_v1(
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
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    write_versioned(
        &req_id,
        pause_workflow_core(resolver.pool(), &ctx, &workflow_id, body).await,
    )
}

/* --------------------- GET /v1/authoring/capabilities --------------------- */

pub async fn get_authoring_capabilities_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &req_id,
        AUTHORING_CAPABILITIES_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    let pool = resolver.pool();
    let now = Utc::now();

    let mut catalog = AuthoringCatalog {
        schema_version: CATALOG_SCHEMA_VERSION.to_owned(),
        version: String::new(),
        builtin_tools: builtin_catalog_entries().to_vec(),
        mcp_tools: Vec::new(),
        triggers: trigger_capabilities(),
        credentials: Vec::new(),
        subworkflows: Vec::new(),
        primitives: primitive_capabilities(),
        warnings: Vec::new(),
    };

    match db_wfl::list_exposed_mcp_tools_for_ai(pool, &ctx.org_id).await {
        Ok(rows) => {
            let raw_rows: Vec<RawExposedMcpRow<'_>> = rows
                .iter()
                .map(|r| RawExposedMcpRow {
                    alias: &r.alias,
                    name: &r.name,
                    description: r.description.as_deref(),
                    input_schema: r.input_schema.as_ref().map(|j| j.0.get()),
                    write_side: r.write_side,
                })
                .collect();
            let (projected, truncated) = project_exposed_mcp_tools(&raw_rows);
            catalog.mcp_tools = projected;
            if truncated {
                catalog.warnings.push("mcp_tools_truncated".to_owned());
            }
        }
        Err(_) => {
            catalog.warnings.push("mcp_tools_unavailable".to_owned());
        }
    }

    match db_wfl::list_authoring_credential_capabilities(pool, &ctx.org_id).await {
        Ok(mut rows) => {
            if rows.len() > MAX_DYNAMIC_CATALOG_ENTRIES {
                catalog.warnings.push("credentials_truncated".to_owned());
                rows.truncate(MAX_DYNAMIC_CATALOG_ENTRIES);
            }
            catalog.credentials = rows
                .into_iter()
                .map(|r| {
                    let expired = r.expires_at.is_some_and(|exp| exp <= now);
                    CredentialCapability {
                        id: r.id,
                        name: r.name,
                        kind: r.kind,
                        configured: r.configured,
                        expires_at: r.expires_at.map(format_rfc3339_nano_go_local),
                        expired,
                        updated_at: format_rfc3339_nano_go_local(r.updated_at),
                    }
                })
                .collect();
        }
        Err(_) => {
            catalog.warnings.push("credentials_unavailable".to_owned());
        }
    }

    match db_wfl::list_authoring_subworkflow_capabilities(pool, &ctx.org_id).await {
        Ok(mut rows) => {
            if rows.len() > MAX_DYNAMIC_CATALOG_ENTRIES {
                catalog.warnings.push("subworkflows_truncated".to_owned());
                rows.truncate(MAX_DYNAMIC_CATALOG_ENTRIES);
            }
            catalog.subworkflows = rows
                .into_iter()
                .map(|r| SubworkflowCapability {
                    workflow_id: r.id,
                    name: r.name,
                    status: r.status,
                    latest_version: r.latest_version,
                })
                .collect();
        }
        Err(_) => {
            catalog.warnings.push("subworkflows_unavailable".to_owned());
        }
    }

    catalog.version = catalog_digest(&catalog);
    write_versioned(&req_id, OpResult::ok(&catalog))
}
