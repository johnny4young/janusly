use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{header, HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::{Mode, Role};
use janusly_core::runstart::{
    CODE_ADHOC_DISABLED, CODE_CIRCUIT_PAUSED, CODE_IDEMPOTENCY_MISMATCH,
    CODE_NOT_PRODUCTION_READY, CODE_UPSTREAM_DEGRADED, CODE_VALIDATION_FAILED,
    CODE_VERSION_MISMATCH, CODE_WORKFLOW_PAUSED, WORKFLOW_STATUS_PAUSED_MANUAL,
    WORKFLOW_STATUS_PAUSED_UPSTREAM,
};
use janusly_core::system_ops::redact_sensitive_keys;
use janusly_core::workflow::parse_workflow;
use janusly_core::workflow_validate::{
    contract_field, validate_workflow, validate_workflow_stored,
};
use janusly_db::authoring as db_auth;
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use janusly_db::run_lifecycle as db_rl;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::ratelimit::RateLimitOptions;
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::run_engine::{
    admit_and_start_run, cancel_run_with_result, decide_tool_approval, resume_workflow,
    CancelRunError, DraftTestSpec, ResumeWorkflowError, StartAdmissionRequest, StartFailure,
    ToolApprovalError, TOOL_APPROVAL_APPROVED, TOOL_APPROVAL_DENIED,
};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 2 << 20;
const DEFAULT_START_RATE_LIMIT_PER_MIN: i32 = 30_000;

const RUNS_START_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("runs.start"),
};
const RUNS_CANCEL_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("runs.cancel"),
};
const WORKFLOWS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};

fn is_person_mode(mode: Mode) -> bool {
    matches!(mode, Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession)
}

fn approval_actor_id(ctx: &AuthContext) -> String {
    if ctx.mode == Mode::ServiceToken {
        format!("service-token:{}", ctx.service_token_suffix)
    } else {
        ctx.user_id.clone()
    }
}

fn service_principal(ctx: &AuthContext) -> String {
    if ctx.mode == Mode::ServiceToken {
        approval_actor_id(ctx)
    } else {
        String::new()
    }
}

fn start_rate_limit_max() -> i32 {
    std::env::var("JANUSLY_START_RATE_LIMIT_PER_MIN")
        .ok()
        .and_then(|raw| raw.parse::<i32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_START_RATE_LIMIT_PER_MIN)
}

async fn enforce_start_rate_limit(state: &AppState, org_id: &str) -> Result<(), (OpResult, u64)> {
    let Some(ref limiter) = state.limiter else {
        return Ok(());
    };
    if let Err(e) = limiter
        .enforce(
            org_id,
            RateLimitOptions {
                name: "api:start",
                max: start_rate_limit_max(),
                window: Duration::from_secs(60),
            },
        )
        .await
    {
        return Err((
            OpResult::error(
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                e.to_string(),
                None,
            ),
            e.retry_after_sec,
        ));
    }
    Ok(())
}

fn with_retry_after(mut res: Response<Body>, retry_after_sec: u64) -> Response<Body> {
    if retry_after_sec > 0
        && let Ok(val) = retry_after_sec.to_string().parse()
    {
        res.headers_mut().insert(header::RETRY_AFTER, val);
    }
    res
}

fn field_params(field: &str) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    m.insert("field".to_owned(), json!(field));
    Some(m)
}

async fn write_audit(
    pool: &PgPool,
    ctx: &AuthContext,
    action: &str,
    target_type: Option<&str>,
    target_id: Option<&str>,
    metadata: &Value,
) {
    let id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &id,
            org_id: &ctx.org_id,
            user_id: actor,
            action,
            target_type,
            target_id,
            metadata,
        },
    )
    .await;
}

pub(crate) fn map_start_failure(err: StartFailure) -> OpResult {
    match err {
        StartFailure::Rejection {
            code,
            message,
            issues,
            workflow_status,
        } => match code {
            CODE_VALIDATION_FAILED => {
                let mut params = Map::new();
                params.insert("issues".to_owned(), json!(issues));
                OpResult::error(StatusCode::BAD_REQUEST, code, message, Some(params.clone()))
                    .with_unversioned_extras(params)
            }
            CODE_NOT_PRODUCTION_READY => {
                OpResult::error(StatusCode::UNPROCESSABLE_ENTITY, code, message, None)
            }
            CODE_CIRCUIT_PAUSED | CODE_UPSTREAM_DEGRADED | CODE_WORKFLOW_PAUSED => {
                let mut params = Map::new();
                params.insert("status".to_owned(), json!(workflow_status));
                OpResult::error(StatusCode::CONFLICT, code, message, Some(params))
            }
            CODE_VERSION_MISMATCH | CODE_IDEMPOTENCY_MISMATCH => {
                OpResult::error(StatusCode::CONFLICT, code, message, None)
            }
            CODE_ADHOC_DISABLED => OpResult::error(StatusCode::FORBIDDEN, code, message, None),
            _ => OpResult::internal_error(),
        },
        StartFailure::InputInvalid(errs) => {
            let msg = format!("Workflow input validation failed: {}", errs.join("; "));
            let mut params = Map::new();
            params.insert("errors".to_owned(), json!(errs));
            OpResult::error(StatusCode::BAD_REQUEST, "runs_input_invalid", msg, Some(params))
        }
        StartFailure::SourceGone | StartFailure::TriggerEventConflict | StartFailure::Internal => {
            OpResult::internal_error()
        }
    }
}

/* ----------------------------- POST /[v1/]start --------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartRunBody {
    #[serde(default)]
    workflow: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    workflow_id: String,
    #[serde(default)]
    workflow_version_id: String,
    #[serde(default)]
    input: Option<Value>,
}

async fn start_run_core(
    state: &AppState,
    ctx: &AuthContext,
    headers: &HeaderMap,
    body: Body,
) -> Result<OpResult, (OpResult, u64)> {
    enforce_start_rate_limit(state, &ctx.org_id).await?;
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return Ok(OpResult::internal_error());
    };

    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("workflow"),
        ));
    };
    let Ok(parsed_body) = serde_json::from_slice::<StartRunBody>(&raw) else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("workflow"),
        ));
    };

    let workflow_id = parsed_body.workflow_id.trim();
    let workflow_version_id = parsed_body.workflow_version_id.trim();
    if workflow_id.len() > 256 {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("workflowId"),
        ));
    }
    if workflow_version_id.len() > 256 {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("workflowVersionId"),
        ));
    }

    let inline_raw = parsed_body
        .workflow
        .as_deref()
        .map(|r| r.get().trim())
        .filter(|s| !s.is_empty() && *s != "null");
    let has_inline = inline_raw.is_some();

    let wf_bytes: Vec<u8> = if let Some(inline) = inline_raw {
        inline.as_bytes().to_vec()
    } else if !workflow_id.is_empty() {
        match db_auth::get_workflow_id_name(pool, &ctx.org_id, workflow_id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Ok(OpResult::error(
                    StatusCode::NOT_FOUND,
                    "workflow_not_found",
                    "Workflow not found",
                    None,
                ));
            }
            Err(_) => return Ok(OpResult::internal_error()),
        }
        if !workflow_version_id.is_empty() {
            match db_rl::get_workflow_version_by_id(
                pool,
                &ctx.org_id,
                workflow_id,
                workflow_version_id,
            )
            .await
            {
                Ok(Some(v)) => v.dag_json.0.get().as_bytes().to_vec(),
                Ok(None) => {
                    return Ok(OpResult::error(
                        StatusCode::NOT_FOUND,
                        "workflow_version_not_found",
                        "Workflow version not found",
                        None,
                    ));
                }
                Err(_) => return Ok(OpResult::internal_error()),
            }
        } else {
            match db_rl::get_latest_workflow_version_dag(pool, &ctx.org_id, workflow_id).await {
                Ok(Some(v)) => v.dag_json.0.get().as_bytes().to_vec(),
                Ok(None) => {
                    return Ok(OpResult::error(
                        StatusCode::NOT_FOUND,
                        "workflow_not_found",
                        "Workflow not found",
                        None,
                    ));
                }
                Err(_) => return Ok(OpResult::internal_error()),
            }
        }
    } else if !raw.is_empty() {
        raw.to_vec()
    } else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("workflow"),
        ));
    };

    let wf = match parse_workflow(&wf_bytes) {
        Ok(w) => w,
        Err(issues) => {
            let field = format!("workflow.{}", contract_field(&issues));
            return Ok(OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                field_params(&field),
            ));
        }
    };
    if has_inline && !workflow_id.is_empty() && wf.id != workflow_id {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "workflowId does not match workflow.id",
            field_params("workflowId"),
        ));
    }

    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if idempotency_key.len() > 256 {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("Idempotency-Key"),
        ));
    }

    let by_workflow_id = !has_inline && !workflow_id.is_empty();
    let pin_version = by_workflow_id && !workflow_version_id.is_empty();
    let started = match admit_and_start_run(
        state,
        pool,
        StartAdmissionRequest {
            org_id: ctx.org_id.clone(),
            created_by: ctx.user_id.clone(),
            service_principal: service_principal(ctx),
            workflow: Box::new(wf),
            requested_version_id: workflow_version_id.to_owned(),
            by_workflow_id,
            pin_version,
            version_requested: false,
            input: parsed_body.input,
            idempotency_key: idempotency_key.to_owned(),
            draft_test: None,
            source_trigger_event_id: String::new(),
        },
    )
    .await
    {
        Ok(s) => s,
        Err(err) => return Ok(map_start_failure(err)),
    };

    if started.replayed {
        return Ok(OpResult::ok(&json!({ "runId": started.run_id })));
    }

    let is_adhoc = !started.binding.bound;
    let action = if is_adhoc {
        "run.started.adhoc"
    } else {
        "run.started"
    };
    write_audit(
        pool,
        ctx,
        action,
        Some("run"),
        Some(&started.run_id),
        &json!({
            "workflowId": started.workflow_id,
            "workflowVersionId": started.binding.version_id,
            "adhoc": is_adhoc,
        }),
    )
    .await;
    Ok(OpResult::ok(&json!({ "runId": started.run_id })))
}

pub async fn start_run_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    match start_run_core(&state, &ctx, &headers, body).await {
        Ok(res) => write_unversioned(res),
        Err((res, retry)) => with_retry_after(write_unversioned(res), retry),
    }
}

pub async fn start_run_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    match start_run_core(&state, &ctx, &headers, body).await {
        Ok(res) => write_versioned(&req_id, res),
        Err((res, retry)) => with_retry_after(write_versioned(&req_id, res), retry),
    }
}

/* ------------------------- POST /[v1/]run/cancel -------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CancelRunBody {
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    reason: Option<Value>,
}

async fn cancel_run_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("runId"),
        );
    };
    let Ok(parsed) = serde_json::from_slice::<CancelRunBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("runId"),
        );
    };
    if parsed.run_id.trim().is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("runId"),
        );
    }

    let reason_val = match parsed.reason {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(Value::String(s)),
        Some(_) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                field_params("reason"),
            );
        }
    };

    let Some(owner) = (match db_rl::get_run_owner(pool, &parsed.run_id).await {
        Ok(o) => o,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "runs_run_not_found",
            "Run not found",
            None,
        );
    };
    if owner.org_id != ctx.org_id {
        return OpResult::error(StatusCode::FORBIDDEN, "runs_forbidden", "Forbidden", None);
    }
    if matches!(
        owner.status.as_str(),
        "succeeded" | "failed" | "cancelled" | "timed_out"
    ) {
        let mut params = Map::new();
        params.insert("status".to_owned(), json!(owner.status));
        return OpResult::error(
            StatusCode::CONFLICT,
            "runs_already_terminal",
            "Run is already {{status}}; cannot cancel",
            Some(params),
        );
    }

    let actor = approval_actor_id(ctx);
    let cancelled_children =
        match cancel_run_with_result(pool, &parsed.run_id, &actor, reason_val.as_ref()).await {
            Ok(n) => n,
            Err(CancelRunError::AlreadyTerminal) => {
                let status = db_rl::get_run_owner(pool, &parsed.run_id)
                    .await
                    .ok()
                    .flatten()
                    .map(|o| o.status)
                    .unwrap_or_else(|| "terminal".to_owned());
                let mut params = Map::new();
                params.insert("status".to_owned(), json!(status));
                return OpResult::error(
                    StatusCode::CONFLICT,
                    "runs_already_terminal",
                    "Run is already {{status}}; cannot cancel",
                    Some(params),
                );
            }
            Err(CancelRunError::Internal) => return OpResult::internal_error(),
        };

    write_audit(
        pool,
        ctx,
        "run.cancelled",
        Some("run"),
        Some(&parsed.run_id),
        &json!({
            "reason": reason_val,
            "cancelledChildren": cancelled_children,
        }),
    )
    .await;

    OpResult::ok(&json!({
        "runId": parsed.run_id,
        "status": "cancelled",
        "cancelledChildren": cancelled_children,
    }))
}

pub async fn cancel_run_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_CANCEL_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(cancel_run_core(&state, &ctx, body).await)
}

pub async fn cancel_run_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_CANCEL_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, cancel_run_core(&state, &ctx, body).await)
}

/* --------------------- POST /runs/tool-approvals/decide ------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecideToolApprovalBody {
    #[serde(default)]
    approval_id: String,
    #[serde(default)]
    params_digest: String,
    #[serde(default)]
    decision: String,
}

pub async fn post_decide_tool_approval(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };

    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<DecideToolApprovalBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let status = match parsed.decision.as_str() {
        "approve" => TOOL_APPROVAL_APPROVED,
        "deny" => TOOL_APPROVAL_DENIED,
        _ => "",
    };
    if parsed.approval_id.is_empty() || parsed.params_digest.is_empty() || status.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    }
    if !is_person_mode(ctx.mode) || ctx.user_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::FORBIDDEN,
            "tool_approval_human_required",
            "Only a person can decide a tool approval",
            None,
        ));
    }

    let (row, replayed) = match decide_tool_approval(
        pool,
        &ctx.org_id,
        &parsed.approval_id,
        &ctx.user_id,
        &parsed.params_digest,
        status,
    )
    .await
    {
        Ok(res) => res,
        Err(ToolApprovalError::NotFound) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "tool_approval_not_found",
                "Tool approval not found",
                None,
            ));
        }
        Err(ToolApprovalError::SelfApproval) => {
            return write_unversioned(OpResult::error(
                StatusCode::FORBIDDEN,
                "tool_approval_self",
                "You cannot decide a tool call from a run you started",
                None,
            ));
        }
        Err(ToolApprovalError::Stale) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "tool_approval_stale",
                "Tool approval does not match the parameters you reviewed",
                None,
            ));
        }
        Err(ToolApprovalError::Conflict) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "tool_approval_conflict",
                "Tool approval is no longer pending",
                None,
            ));
        }
        Err(ToolApprovalError::Internal) => return write_unversioned(OpResult::internal_error()),
    };

    if !replayed {
        let self_approved = status == TOOL_APPROVAL_APPROVED
            && row.requester_ids.iter().any(|r| r == &ctx.user_id);
        let action = format!("tool_approval.{status}");
        write_audit(
            pool,
            &ctx,
            &action,
            Some("run"),
            Some(&row.run_id),
            &json!({
                "approvalId": row.id,
                "nodeId": row.node_id,
                "tool": row.tool,
                "paramsDigest": row.params_digest,
                "selfApproved": self_approved,
            }),
        )
        .await;
    }

    write_unversioned(OpResult::ok(&json!({
        "runId": row.run_id,
        "decision": parsed.decision,
    })))
}

/* --------------------- POST /[v1/]workflows/{id}/resume ------------------- */

async fn resume_workflow_core(state: &AppState, ctx: &AuthContext, workflow_id: &str) -> OpResult {
    if workflow_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_workflow_id_required",
            "workflowId is required",
            None,
        );
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let (outcome, lifted) = match resume_workflow(pool, ctx, workflow_id).await {
        Ok(res) => res,
        Err(ResumeWorkflowError::NotFound) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        Err(ResumeWorkflowError::BreakerNeedsPerson) => {
            return OpResult::error(
                StatusCode::FORBIDDEN,
                "workflow_circuit_breaker_resume_requires_person",
                "Only a person can resume a workflow its circuit breaker paused",
                None,
            );
        }
        Err(ResumeWorkflowError::NotResumable(status)) => {
            let mut params = Map::new();
            params.insert("status".to_owned(), json!(status));
            if status == WORKFLOW_STATUS_PAUSED_UPSTREAM {
                return OpResult::error(
                    StatusCode::CONFLICT,
                    "upstream_degraded",
                    "An upstream this workflow depends on is degraded; it resumes when the upstream recovers",
                    Some(params),
                );
            }
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_not_circuit_breaker_paused",
                format!("Workflow pause clears on its own (status: {status})"),
                Some(params),
            );
        }
        Err(ResumeWorkflowError::Internal) => return OpResult::internal_error(),
    };

    if lifted == WORKFLOW_STATUS_PAUSED_MANUAL {
        write_audit(
            pool,
            ctx,
            "workflow.resumed",
            Some("workflow"),
            Some(workflow_id),
            &json!({}),
        )
        .await;
    }
    if outcome.backfilled > 0 || outcome.failed > 0 {
        write_audit(
            pool,
            ctx,
            "workflow.trigger_backfill",
            Some("workflow"),
            Some(workflow_id),
            &json!({
                "backfilled": outcome.backfilled,
                "failed": outcome.failed,
                "discarded": outcome.discarded,
                "remaining": outcome.remaining,
            }),
        )
        .await;
    }

    OpResult::ok(&json!({
        "ok": true,
        "workflowId": workflow_id,
        "status": "active",
        "backfilled": outcome.backfilled,
        "failed": outcome.failed,
        "discarded": outcome.discarded,
        "remaining": outcome.remaining,
    }))
}

pub async fn resume_workflow_unversioned(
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
    write_unversioned(resume_workflow_core(&state, &ctx, &workflow_id).await)
}

pub async fn resume_workflow_v1(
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
    write_versioned(
        &req_id,
        resume_workflow_core(&state, &ctx, &workflow_id).await,
    )
}

/* ------------------ POST /[v1/]workflows/{id}/replay-event ---------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayEventBody {
    #[serde(default)]
    trigger_event_id: String,
    #[serde(default)]
    workflow: Option<Box<serde_json::value::RawValue>>,
}

async fn replay_event_core(
    state: &AppState,
    ctx: &AuthContext,
    workflow_id_raw: &str,
    body: Body,
) -> Result<OpResult, (OpResult, u64)> {
    enforce_start_rate_limit(state, &ctx.org_id).await?;
    let workflow_id = workflow_id_raw.trim();
    if workflow_id.is_empty() || workflow_id.len() > 256 {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid workflow id",
            field_params("id"),
        ));
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return Ok(OpResult::internal_error());
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<ReplayEventBody>(&bytes) else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let trigger_event_id = parsed.trigger_event_id.trim();
    if trigger_event_id.is_empty() || trigger_event_id.len() > 256 {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "triggerEventId is required",
            field_params("triggerEventId"),
        ));
    }

    match db_auth::get_workflow_id_name(pool, &ctx.org_id, workflow_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Ok(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return Ok(OpResult::internal_error()),
    }
    let Some(event_row) = (match db_rl::get_workflow_trigger_event(
        pool,
        &ctx.org_id,
        workflow_id,
        trigger_event_id,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return Ok(OpResult::internal_error()),
    }) else {
        return Ok(OpResult::error(
            StatusCode::NOT_FOUND,
            "trigger_event_not_found",
            "Trigger event not found",
            None,
        ));
    };

    let event_val = serde_json::from_str::<Value>(event_row.payload_json.0.get())
        .ok()
        .and_then(|v| v.get("event").cloned())
        .filter(Value::is_object);
    let Some(raw_event_obj) = event_val else {
        return Ok(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "trigger_event_payload_invalid",
            "Persisted trigger event payload is invalid",
            None,
        ));
    };
    let redacted_event = redact_sensitive_keys(&raw_event_obj);

    let draft_raw = parsed
        .workflow
        .as_deref()
        .map(|r| r.get().trim())
        .filter(|s| !s.is_empty() && *s != "null");
    let has_draft = draft_raw.is_some();

    let (wf, wf_version_id) = if let Some(draft_str) = draft_raw {
        let mut parsed_wf = match parse_workflow(draft_str.as_bytes()) {
            Ok(w) => w,
            Err(issues) => {
                let mut params = Map::new();
                params.insert("issues".to_owned(), json!(issues));
                return Ok(OpResult::error(
                    StatusCode::BAD_REQUEST,
                    CODE_VALIDATION_FAILED,
                    "Validation failed",
                    Some(params),
                ));
            }
        };
        if !parsed_wf.id.is_empty() && parsed_wf.id != workflow_id {
            return Ok(OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "workflow.id must match route workflow id",
                field_params("workflow.id"),
            ));
        }
        parsed_wf.id = workflow_id.to_owned();
        let validation = validate_workflow(&parsed_wf);
        if !validation.valid {
            return Ok(map_start_failure(StartFailure::Rejection {
                code: CODE_VALIDATION_FAILED,
                message: "Validation failed".to_owned(),
                issues: validation.issues,
                workflow_status: String::new(),
            }));
        }
        (parsed_wf, String::new())
    } else {
        let Some(latest) =
            (match db_rl::get_latest_workflow_version_dag(pool, &ctx.org_id, workflow_id).await {
                Ok(v) => v,
                Err(_) => return Ok(OpResult::internal_error()),
            })
        else {
            return Ok(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        };
        let Ok(parsed_wf) = parse_workflow(latest.dag_json.0.get().as_bytes()) else {
            return Ok(OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "trigger_invalid_payload",
                "Resolved workflow failed schema validation",
                None,
            ));
        };
        let validation = validate_workflow_stored(&parsed_wf);
        if !validation.valid {
            return Ok(map_start_failure(StartFailure::Rejection {
                code: CODE_VALIDATION_FAILED,
                message: "Validation failed".to_owned(),
                issues: validation.issues,
                workflow_status: String::new(),
            }));
        }
        (parsed_wf, latest.id)
    };

    let started = match admit_and_start_run(
        state,
        pool,
        StartAdmissionRequest {
            org_id: ctx.org_id.clone(),
            created_by: ctx.user_id.clone(),
            service_principal: service_principal(ctx),
            workflow: Box::new(wf),
            requested_version_id: wf_version_id,
            by_workflow_id: false,
            pin_version: false,
            version_requested: false,
            input: Some(json!({
                "triggeredBy": event_row.trigger_type,
                "triggerEventId": event_row.id,
                "sourceTriggerEventId": event_row.id,
                "event": redacted_event,
            })),
            idempotency_key: String::new(),
            draft_test: Some(DraftTestSpec::default()),
            source_trigger_event_id: event_row.id.clone(),
        },
    )
    .await
    {
        Ok(s) => s,
        Err(StartFailure::SourceGone) => {
            return Ok(OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_event_not_found",
                "Trigger event not found",
                None,
            ));
        }
        Err(err) => return Ok(map_start_failure(err)),
    };

    write_audit(
        pool,
        ctx,
        "workflow.trigger_event.replayed",
        Some("trigger_event"),
        Some(&event_row.id),
        &json!({
            "workflowId": workflow_id,
            "runId": started.run_id,
            "replayMode": "validation",
            "sourceTriggerEventId": event_row.id,
            "usingDraft": has_draft,
        }),
    )
    .await;

    Ok(OpResult::ok(&json!({
        "runId": started.run_id,
        "replayMode": "validation",
        "sourceTriggerEventId": event_row.id,
    })))
}

pub async fn replay_event_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    match replay_event_core(&state, &ctx, &workflow_id, body).await {
        Ok(res) => write_unversioned(res),
        Err((res, retry)) => with_retry_after(write_unversioned(res), retry),
    }
}

pub async fn replay_event_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(workflow_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE).await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    match replay_event_core(&state, &ctx, &workflow_id, body).await {
        Ok(res) => write_versioned(&req_id, res),
        Err((res, retry)) => with_retry_after(write_versioned(&req_id, res), retry),
    }
}
