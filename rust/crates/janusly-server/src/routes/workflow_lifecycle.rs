use std::collections::{HashMap, HashSet};

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::Utc;
use janusly_core::agentclient::parse_capabilities;
use janusly_core::orgconfig::{
    get_definition, parse_tool_approval_policy, resolve_one, APPROVALS_REQUIRE_SECOND_PERSON_KEY,
    TOOL_APPROVAL_POLICY_KEY,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::tools::{
    builtin_catalog_entries, catalog_digest, primitive_capabilities, project_exposed_mcp_tools,
    sanitize_operator_reason, trigger_capabilities, AuthoringCatalog, CredentialCapability,
    RawExposedMcpRow, SubworkflowCapability, CATALOG_SCHEMA_VERSION, MAX_DYNAMIC_CATALOG_ENTRIES,
    MAX_OPERATOR_REASON_RUNES, WORKFLOW_STATUS_PAUSED_CIRCUIT_BREAKER,
    WORKFLOW_STATUS_PAUSED_MANUAL,
};
use janusly_core::wire::format_rfc3339_nano_go_local;
use janusly_core::workflow::{
    agent_step_opted_in, agent_step_writes, canonical_workflow_document, ceiling_permissions,
    ceiling_tools, extract_workflow_schedules, mcp_write_tools, parse_permission_ceiling,
    parse_workflow, stdio_org, WriteGate, WriteGateResult, AGENT_WRITE_GATE, CLIENT_WRITE_GATE,
    MCP_CEILING_SETTING, MCP_WRITE_GATE,
};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::org_admin as db_org;
use janusly_db::workflow_lifecycle::{
    self as db_wfl, PreparedRollback, ReactivateWorkflowError, RollbackWorkflowError,
    ScheduleSyncEntry,
};
use janusly_db::workflow_meta as db_meta;
use serde::Deserialize;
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
const ADMIN_CONFIG_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};
const MAX_ROLLBACK_BODY_BYTES: usize = 2 << 20;
const WORKFLOW_VERSION_WRITE_ATTEMPTS: i32 = 3;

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

pub(crate) async fn build_authoring_catalog(pool: &PgPool, org_id: &str) -> AuthoringCatalog {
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

    match db_wfl::list_exposed_mcp_tools_for_ai(pool, org_id).await {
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

    match db_wfl::list_authoring_credential_capabilities(pool, org_id).await {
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

    match db_wfl::list_authoring_subworkflow_capabilities(pool, org_id).await {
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
    catalog
}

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
    let catalog = build_authoring_catalog(resolver.pool(), &ctx.org_id).await;
    write_versioned(&req_id, OpResult::ok(&catalog))
}

/* --------------------- POST /workflows/{workflowId}/restore --------------- */

pub async fn restore_workflow(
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
    let actor = if ctx.user_id.is_empty() {
        None
    } else {
        Some(ctx.user_id.as_str())
    };
    let now = Utc::now();
    let res = db_wfl::reactivate_workflow(
        resolver.pool(),
        &ctx.org_id,
        &workflow_id,
        actor,
        |dag_raw| {
            let wf = parse_workflow(dag_raw.as_bytes())
                .map_err(|_| ReactivateWorkflowError::VersionMalformed)?;
            let entries = extract_workflow_schedules(&wf, now)
                .map_err(ReactivateWorkflowError::ScheduleError)?;
            Ok(entries
                .into_iter()
                .map(|e| ScheduleSyncEntry {
                    id: Uuid::new_v4().to_string(),
                    node_id: e.node_id,
                    cron_expression: e.cron_expression,
                    next_fire_at: e.next_fire_at,
                })
                .collect())
        },
    )
    .await;

    match res {
        Ok(()) => {}
        Err(ReactivateWorkflowError::NotFound) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(ReactivateWorkflowError::VersionMalformed) => {
            return write_unversioned(OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflows_version_malformed",
                "Workflow version is malformed",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = json!({});
    let _ = insert_audit_log_row(
        resolver.pool(),
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.restored",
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

/* --------------------- POST /[v1/]workflows/rollback ---------------------- */

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackBody {
    #[serde(rename = "workflowId", default)]
    workflow_id: String,
    #[serde(rename = "sourceVersionId", default)]
    source_version_id: String,
}

async fn rollback_workflow_core(pool: &PgPool, ctx: &AuthContext, body: Body) -> OpResult {
    let raw = match to_bytes(body, MAX_ROLLBACK_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "workflows_rollback_ids_required",
                "workflowId and sourceVersionId are required",
                None,
            );
        }
    };
    let parsed = match serde_json::from_slice::<RollbackBody>(&raw) {
        Ok(b) if !b.workflow_id.is_empty() && !b.source_version_id.is_empty() => b,
        _ => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "workflows_rollback_ids_required",
                "workflowId and sourceVersionId are required",
                None,
            );
        }
    };

    let actor = if ctx.user_id.is_empty() {
        None
    } else {
        Some(ctx.user_id.as_str())
    };
    let now = Utc::now();
    let outcome = match db_wfl::rollback_workflow_version(
        pool,
        &ctx.org_id,
        &parsed.workflow_id,
        &parsed.source_version_id,
        actor,
        || Uuid::new_v4().to_string(),
        |dag_raw| {
            let wf = parse_workflow(dag_raw.as_bytes())
                .map_err(|_| RollbackWorkflowError::VersionMalformed)?;
            let canonical_dag_json = canonical_workflow_document(&wf)
                .map_err(|e| RollbackWorkflowError::Other(e.to_string()))?;
            let schedules = extract_workflow_schedules(&wf, now)
                .map_err(RollbackWorkflowError::Other)?
                .into_iter()
                .map(|e| ScheduleSyncEntry {
                    id: Uuid::new_v4().to_string(),
                    node_id: e.node_id,
                    cron_expression: e.cron_expression,
                    next_fire_at: e.next_fire_at,
                })
                .collect();
            Ok(PreparedRollback {
                canonical_dag_json,
                schedules,
            })
        },
    )
    .await
    {
        Ok(o) => o,
        Err(RollbackWorkflowError::WorkflowNotFound) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(RollbackWorkflowError::RolloutActive) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_rollout_active",
                "Finish the active workflow rollout before creating a rollback version",
                None,
            );
        }
        Err(RollbackWorkflowError::SourceVersionNotFound) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflows_source_version_not_found",
                "Source version not found",
                None,
            );
        }
        Err(RollbackWorkflowError::VersionMalformed) => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflows_version_malformed",
                "Workflow version is malformed",
                None,
            );
        }
        Err(RollbackWorkflowError::Conflict) => {
            let mut details = Map::new();
            details.insert("attempts".to_owned(), json!(WORKFLOW_VERSION_WRITE_ATTEMPTS));
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflows_rollback_conflict",
                "Concurrent rollback conflict — please retry",
                Some(details),
            );
        }
        Err(RollbackWorkflowError::Other(_)) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = json!({
        "sourceVersionId": parsed.source_version_id,
        "sourceVersion": outcome.source_version,
        "newVersion": outcome.version,
        "attempts": outcome.attempts,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.rolled_back",
            target_type: Some("workflow"),
            target_id: Some(&parsed.workflow_id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&json!({
        "workflowId": parsed.workflow_id,
        "versionId": outcome.version_id,
        "version": outcome.version,
        "sourceVersion": outcome.source_version,
    }))
}

pub async fn rollback_workflow_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
    write_unversioned(rollback_workflow_core(resolver.pool(), &ctx, body).await)
}

pub async fn rollback_workflow_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        rollback_workflow_core(resolver.pool(), &ctx, body).await,
    )
}

/* --------------------- GET /v1/write-keys --------------------------------- */

fn write_kind_view(
    gate: WriteGate,
    checked: WriteGateResult,
    consent_on: bool,
    in_ceiling: bool,
) -> Map<String, Value> {
    let mut server = Map::new();
    server.insert("on".to_owned(), json!(checked != WriteGateResult::BlockedByServer));
    if checked == WriteGateResult::BlockedByServer {
        server.insert("setting".to_owned(), json!(gate.setting));
    }
    let mut out = Map::new();
    out.insert("server".to_owned(), Value::Object(server));
    out.insert(
        "consent".to_owned(),
        json!({ "key": gate.consent, "on": consent_on }),
    );
    out.insert(
        "result".to_owned(),
        json!(checked.with_ceiling(in_ceiling).as_str()),
    );
    out
}

pub async fn get_write_keys_v1(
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
        ADMIN_CONFIG_GATE,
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
    let lookup_env = |k: &str| std::env::var(k).ok();

    let cfg_rows = db_meta::list_org_config_rows(pool, &ctx.org_id)
        .await
        .unwrap_or_default();
    let mut tenant_rows: HashMap<String, Value> = HashMap::with_capacity(cfg_rows.len());
    for row in cfg_rows {
        tenant_rows.insert(row.key, row.value_json.0);
    }
    let consent = |key: &str| -> bool {
        get_definition(key)
            .and_then(|def| resolve_one(def, &tenant_rows, &lookup_env).0.as_bool())
            .unwrap_or(false)
    };

    let clients = match db_wfl::list_live_agent_client_ceilings(pool, &ctx.org_id).await {
        Ok(c) => c,
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    let mcp_gate = MCP_WRITE_GATE.check(&lookup_env, &consent);
    let mut agents: Vec<Value> = Vec::with_capacity(clients.len());
    let mut any_mcp_writer = false;
    let mut creators: HashMap<String, Option<HashSet<String>>> = HashMap::new();
    for client in clients {
        let held = if let Some(cached) = creators.get(&client.created_by) {
            cached.clone()
        } else {
            let role = match resolver
                .resolve_member_role(&ctx.org_id, &client.created_by, Mode::Supabase)
                .await
            {
                Ok(r) => r,
                Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
            };
            let perms = match role {
                Some(r) => match resolver.effective_permissions(&ctx.org_id, Some(&r)).await {
                    Ok(p) => Some(p),
                    Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
                },
                None => None,
            };
            creators.insert(client.created_by.clone(), perms.clone());
            perms
        };

        let mut tools: Vec<String> = Vec::new();
        if let (Ok(caps), Some(held_perms)) = (parse_capabilities(&client.capabilities), &held) {
            let mut intersected: HashSet<String> = HashSet::new();
            for perm in ceiling_permissions(&caps) {
                if held_perms.contains(perm) {
                    intersected.insert(perm.to_owned());
                }
            }
            let allowed_tools = ceiling_tools(&caps);
            tools = mcp_write_tools(&intersected, Some(&allowed_tools));
        }
        any_mcp_writer = any_mcp_writer || !tools.is_empty();
        agents.push(json!({
            "id": client.id,
            "name": client.name,
            "writeTools": tools,
            "result": mcp_gate.with_ceiling(!tools.is_empty()).as_str(),
        }));
    }

    let mut operator_val = Value::Null;
    let mut operator_tools: Vec<String> = Vec::new();
    if ctx.org_id == stdio_org(&lookup_env)
        && lookup_env("JANUSLY_AGENT_TOKEN").unwrap_or_default().is_empty()
    {
        if let Ok(perms) =
            parse_permission_ceiling(&lookup_env(MCP_CEILING_SETTING).unwrap_or_default())
        {
            operator_tools = mcp_write_tools(&perms, None);
        }
        let mut op_map = Map::new();
        op_map.insert("writeTools".to_owned(), json!(operator_tools));
        op_map.insert(
            "result".to_owned(),
            json!(mcp_gate.with_ceiling(!operator_tools.is_empty()).as_str()),
        );
        if operator_tools.is_empty() {
            op_map.insert("setting".to_owned(), json!(MCP_CEILING_SETTING));
        }
        operator_val = Value::Object(op_map);
    }

    let mut mcp_kind = write_kind_view(
        MCP_WRITE_GATE,
        mcp_gate,
        consent(MCP_WRITE_GATE.consent),
        !operator_tools.is_empty() || any_mcp_writer,
    );
    mcp_kind.insert("agents".to_owned(), Value::Array(agents));
    mcp_kind.insert("operator".to_owned(), operator_val);

    let wf_rows = match db_wfl::list_latest_agent_write_workflows(pool, &ctx.org_id).await {
        Ok(w) => w,
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    let agent_gate = AGENT_WRITE_GATE.check(&lookup_env, &consent);
    let mut steps: Vec<Value> = Vec::new();
    let mut any_step_writes = false;
    for row in wf_rows {
        let Ok(wf) = parse_workflow(row.dag_json.0.get().as_bytes()) else {
            continue;
        };
        for node in &wf.nodes {
            if !agent_step_opted_in(node) {
                continue;
            }
            let writes = agent_step_writes(&wf, node);
            any_step_writes = any_step_writes || writes;
            steps.push(json!({
                "workflowId": row.workflow_id,
                "workflowName": row.name,
                "nodeId": node.id,
                "label": node.label,
                "approvalOnEveryPath": writes,
                "result": agent_gate.with_ceiling(writes).as_str(),
            }));
        }
    }
    let mut agent_kind = write_kind_view(
        AGENT_WRITE_GATE,
        agent_gate,
        consent(AGENT_WRITE_GATE.consent),
        any_step_writes,
    );
    agent_kind.insert("steps".to_owned(), Value::Array(steps));

    let mcp_tools_rows = match db_wfl::list_callable_write_side_mcp_tools(pool, &ctx.org_id).await {
        Ok(t) => t,
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };
    let outbound: Vec<Value> = mcp_tools_rows
        .into_iter()
        .map(|t| json!({ "connection": t.alias, "tool": t.name }))
        .collect();
    let client_gate = CLIENT_WRITE_GATE.check(&lookup_env, &consent);
    let mut client_kind = write_kind_view(
        CLIENT_WRITE_GATE,
        client_gate,
        consent(CLIENT_WRITE_GATE.consent),
        !outbound.is_empty(),
    );
    client_kind.insert("tools".to_owned(), Value::Array(outbound));

    let approval_required: Vec<String> = match db_org::get_org_config_value(
        pool,
        &ctx.org_id,
        TOOL_APPROVAL_POLICY_KEY,
    )
    .await
    {
        Ok(None) => Vec::new(),
        Ok(Some(raw)) => {
            let Ok(text) = serde_json::from_str::<String>(raw.0.get()) else {
                return write_versioned(&req_id, OpResult::internal_error());
            };
            match parse_tool_approval_policy(&text) {
                Ok(set) => {
                    let mut list: Vec<String> = set.into_iter().collect();
                    list.sort();
                    list
                }
                Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
            }
        }
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };

    let approvals_require_second_person = match db_org::get_org_config_value(
        pool,
        &ctx.org_id,
        APPROVALS_REQUIRE_SECOND_PERSON_KEY,
    )
    .await
    {
        Ok(None) => false,
        Ok(Some(raw)) => serde_json::from_str::<bool>(raw.0.get()).unwrap_or(true),
        Err(_) => return write_versioned(&req_id, OpResult::internal_error()),
    };

    write_versioned(
        &req_id,
        OpResult::ok(&json!({
            "mcp": Value::Object(mcp_kind),
            "agent": Value::Object(agent_kind),
            "client": Value::Object(client_kind),
            "approvalRequired": approval_required,
            "approvalsRequireSecondPerson": approvals_require_second_person,
        })),
    )
}
