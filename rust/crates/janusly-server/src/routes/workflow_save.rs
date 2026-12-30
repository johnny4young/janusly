use axum::body::{Body, to_bytes};
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::Utc;
use janusly_core::rbac::Role;
use janusly_core::workflow::{
    CODE_INVALID_CONTRACT, DomainIssue, ReadinessIssue, canonical_workflow_document,
    extract_workflow_schedules, parse_workflow,
};
use janusly_core::workflow_validate::{
    CODE_NODE_TYPE_NOT_EXECUTABLE, VERSION_SOURCE_EDITOR, contract_field,
    is_valid_version_save_source, unknown_workflow_save_field, validate_upstream_tags,
    validate_workflow,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::workflow_lifecycle::{
    self as db_wl, SaveWorkflowVersionError, SaveWorkflowVersionParams, ScheduleSyncEntry,
    WORKFLOW_VERSION_WRITE_ATTEMPTS,
};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::authenticate_and_gate;
use crate::routes::workflow_health::evaluate_workflow_readiness;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 2 << 20;

const WORKFLOWS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};

fn field_params(field: &str) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    m.insert("field".to_owned(), json!(field));
    Some(m)
}

async fn extract_workflow_candidate(body: Body) -> Result<Vec<u8>, OpResult> {
    let invalid = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        )
    };
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| invalid())?;
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let Some(obj) = parsed.as_object() else {
        return Err(invalid());
    };
    if let Some(wf) = obj.get("workflow") {
        serde_json::to_vec(wf).map_err(|_| invalid())
    } else {
        serde_json::to_vec(&parsed).map_err(|_| invalid())
    }
}

/* ----------------------------- POST /validate ----------------------------- */

async fn validate_core(body: Body) -> OpResult {
    let candidate = match extract_workflow_candidate(body).await {
        Ok(b) => b,
        Err(err) => return err,
    };
    let wf = match parse_workflow(&candidate) {
        Ok(w) => w,
        Err(mut parse_issues) => {
            if parse_issues.is_empty() {
                parse_issues.push(DomainIssue {
                    code: CODE_INVALID_CONTRACT.to_owned(),
                    message: "workflow: invalid document".to_owned(),
                    node_id: None,
                    edge_id: None,
                });
            }
            return OpResult::ok(&json!({ "valid": false, "issues": parse_issues }));
        }
    };
    let result = validate_workflow(&wf);
    OpResult::ok(&json!({ "valid": result.valid, "issues": result.issues }))
}

pub async fn validate_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Err(resp) = authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        return resp;
    }
    write_unversioned(validate_core(body).await)
}

pub async fn validate_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    if let Err(resp) = authenticate_and_gate(
        &state,
        &method,
        &uri,
        &headers,
        &request_id.0,
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        return resp;
    }
    write_versioned(&request_id.0, validate_core(body).await)
}

/* --------------------- POST /workflows/readiness -------------------------- */

async fn readiness_core(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    body: Body,
) -> OpResult {
    let candidate = match extract_workflow_candidate(body).await {
        Ok(b) => b,
        Err(err) => return err,
    };
    let wf = match parse_workflow(&candidate) {
        Ok(w) => w,
        Err(_) => {
            return OpResult::ok(&json!({ "status": "fail", "issues": [] }));
        }
    };
    let validation = validate_workflow(&wf);
    if !validation.valid {
        let issues: Vec<ReadinessIssue> = validation
            .issues
            .into_iter()
            .map(|i| ReadinessIssue {
                code: format!("invalid_workflow_{}", i.code),
                severity: "fail".to_owned(),
                message: i.message,
                node_id: i.node_id,
                edge_id: i.edge_id,
                suggestion: None,
            })
            .collect();
        return OpResult::ok(&json!({ "status": "fail", "issues": issues }));
    }
    let master_keys = state.master_keys.as_ref();
    match evaluate_workflow_readiness(pool, master_keys, &ctx.org_id, &wf).await {
        Ok(readiness) => OpResult::ok(&json!({
            "status": readiness.status,
            "issues": readiness.issues,
        })),
        Err(_) => OpResult::internal_error(),
    }
}

pub async fn readiness_unversioned(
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
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(readiness_core(&state, pool, &ctx, body).await)
}

pub async fn readiness_v1(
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
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(
        &request_id.0,
        readiness_core(&state, pool, &ctx, body).await,
    )
}

/* --------------------- POST /workflows/save ------------------------------- */

async fn save_workflow_core(pool: &PgPool, ctx: &AuthContext, body: Body) -> OpResult {
    let invalid_body = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        )
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return invalid_body();
    };
    let Ok(raw_value) = serde_json::from_slice::<Value>(&bytes) else {
        return invalid_body();
    };

    let mut source = VERSION_SOURCE_EDITOR.to_owned();
    let mut upstream_provided = false;
    let mut upstream_tags: Option<String> = None;

    if let Some(doc) = raw_value.as_object() {
        if let Some(field) = unknown_workflow_save_field(doc) {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                field_params(&field),
            );
        }
        if let Some(source_val) = doc.get("source") {
            match source_val.as_str() {
                Some(s) if is_valid_version_save_source(s) => {
                    source = s.to_owned();
                }
                _ => {
                    return OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "invalid_input",
                        "Invalid request body",
                        field_params("source"),
                    );
                }
            }
        }
        if let Some(up_val) = doc.get("upstreamHealthSources") {
            upstream_provided = true;
            if up_val.is_null() {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "upstreamHealthSources must be an array",
                    None,
                );
            }
            let Some(arr) = up_val.as_array() else {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "upstreamHealthSources must be an array of strings",
                    None,
                );
            };
            let mut list = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "invalid_input",
                        "upstreamHealthSources must be an array of strings",
                        None,
                    );
                };
                list.push(s.to_owned());
            }
            match validate_upstream_tags(Some(&list)) {
                Ok(encoded) => upstream_tags = encoded,
                Err(msg) => {
                    return OpResult::error(StatusCode::BAD_REQUEST, "invalid_input", msg, None);
                }
            }
        }
    }

    let mut wf = match parse_workflow(&bytes) {
        Ok(w) => w,
        Err(issues) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                field_params(&contract_field(&issues)),
            );
        }
    };

    // Save accepts the full platform vocabulary; non-executable node types are
    // a start-time concern rather than a save-time rejection.
    let result = validate_workflow(&wf);
    let blocking: Vec<DomainIssue> = result
        .issues
        .into_iter()
        .filter(|i| i.code != CODE_NODE_TYPE_NOT_EXECUTABLE)
        .collect();
    if !blocking.is_empty() {
        let mut params = Map::new();
        params.insert("issues".to_owned(), json!(blocking));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_validation_failed",
            "Validation failed",
            Some(params.clone()),
        )
        .with_unversioned_extras(params);
    }

    let workflow_id = if wf.id.is_empty() || wf.id.len() > 256 {
        Uuid::new_v4().to_string()
    } else {
        wf.id.clone()
    };
    let name = if wf.name.is_empty() {
        workflow_id.clone()
    } else {
        wf.name.clone()
    };
    wf.id = workflow_id.clone();
    wf.name = name.clone();

    let Ok(canonical_bytes) = canonical_workflow_document(&wf) else {
        return OpResult::internal_error();
    };
    let Ok(canonical_str) = String::from_utf8(canonical_bytes) else {
        return OpResult::internal_error();
    };
    let Ok(extracted_schedules) = extract_workflow_schedules(&wf, Utc::now()) else {
        return OpResult::internal_error();
    };
    let schedules: Vec<ScheduleSyncEntry> = extracted_schedules
        .into_iter()
        .map(|s| ScheduleSyncEntry {
            id: Uuid::new_v4().to_string(),
            node_id: s.node_id,
            cron_expression: s.cron_expression,
            next_fire_at: s.next_fire_at,
        })
        .collect();

    let saved = match db_wl::save_workflow_version(
        pool,
        &SaveWorkflowVersionParams {
            org_id: &ctx.org_id,
            user_id: &ctx.user_id,
            workflow_id: &workflow_id,
            workflow_name: &name,
            canonical_dag_json: &canonical_str,
            upstream_health_sources: upstream_tags.as_deref(),
            upstream_health_sources_provided: upstream_provided,
            expected_base_version_id: None,
            source: &source,
            schedules: &schedules,
        },
        || Uuid::new_v4().to_string(),
    )
    .await
    {
        Ok(res) => res,
        Err(SaveWorkflowVersionError::NotFound) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(SaveWorkflowVersionError::IdTaken) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflows_save_conflict",
                "Workflow id is already taken",
                None,
            );
        }
        Err(SaveWorkflowVersionError::RolloutActive) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_rollout_active",
                "Finish the active workflow rollout before saving a new version",
                None,
            );
        }
        Err(SaveWorkflowVersionError::Conflict) => {
            let mut params = Map::new();
            params.insert(
                "attempts".to_owned(),
                json!(WORKFLOW_VERSION_WRITE_ATTEMPTS),
            );
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflows_save_conflict",
                "Concurrent save conflict — please retry",
                Some(params),
            );
        }
        Err(SaveWorkflowVersionError::BaseMoved | SaveWorkflowVersionError::Other(_)) => {
            return OpResult::internal_error();
        }
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "version": saved.version,
        "attempts": saved.attempts,
        "versionSource": source,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.saved",
            target_type: Some("workflow"),
            target_id: Some(&workflow_id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&json!({
        "workflowId": workflow_id,
        "versionId": saved.version_id,
        "version": saved.version,
    }))
}

pub async fn save_workflow_unversioned(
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
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(save_workflow_core(pool, &ctx, body).await)
}

pub async fn save_workflow_v1(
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
        WORKFLOWS_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    write_versioned(&request_id.0, save_workflow_core(pool, &ctx, body).await)
}
