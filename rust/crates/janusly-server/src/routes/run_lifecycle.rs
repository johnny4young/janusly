use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri, header};
use janusly_core::rbac::{Mode, Role};
use janusly_core::runstart::{
    CODE_ADHOC_DISABLED, CODE_CIRCUIT_PAUSED, CODE_IDEMPOTENCY_MISMATCH, CODE_NOT_PRODUCTION_READY,
    CODE_UPSTREAM_DEGRADED, CODE_VALIDATION_FAILED, CODE_VERSION_MISMATCH, CODE_WORKFLOW_PAUSED,
    DRAFT_STAND_INS_MAX_BYTES, REPLAY_LAB_OVERRIDE_MAX_BYTES, RerunNodeSnapshot, RerunPlan,
    RerunRejection, WORKFLOW_STATUS_PAUSED_MANUAL, WORKFLOW_STATUS_PAUSED_UPSTREAM,
    apply_rerun_override, draft_pin_allowed, draft_test_idempotency_key, is_terminal_run_status,
    plan_rerun, rerun_idempotency_key,
};
use janusly_core::system_ops::redact_sensitive_keys;
use janusly_core::workflow::{Workflow, parse_workflow};
use janusly_core::workflow_validate::{
    contract_field, validate_workflow, validate_workflow_stored,
};
use janusly_db::authoring as db_auth;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::run_lifecycle as db_rl;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::authenticate_and_gate;
use crate::run_engine::{
    CancelRunError, DraftTestSpec, ResumeRunError, ResumeWorkflowError, StartAdmissionRequest,
    StartFailure, TOOL_APPROVAL_APPROVED, TOOL_APPROVAL_DENIED, ToolApprovalError,
    UNKNOWN_SUBMITTER_CODE, UNKNOWN_SUBMITTER_MESSAGE, admit_and_start_run, cancel_run_with_result,
    check_rerun_child_decisions, decide_tool_approval, resolve_workflow_version_binding,
    resume_run_as, resume_workflow, run_snapshot_from_input_json,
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
    matches!(
        mode,
        Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession
    )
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
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "runs_input_invalid",
                msg,
                Some(params),
            )
        }
        StartFailure::RerunSourceOpen => OpResult::error(
            StatusCode::CONFLICT,
            "rerun_source_open",
            "The source run changed or has not finished",
            None,
        ),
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
            rerun: None,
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
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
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
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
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
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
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
        Err(ToolApprovalError::UnknownSubmitter) => {
            return write_unversioned(OpResult::error(
                StatusCode::FORBIDDEN,
                UNKNOWN_SUBMITTER_CODE,
                UNKNOWN_SUBMITTER_MESSAGE,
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
        let self_approved =
            status == TOOL_APPROVAL_APPROVED && row.requester_ids.iter().any(|r| r == &ctx.user_id);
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
    let Some(event_row) =
        (match db_rl::get_workflow_trigger_event(pool, &ctx.org_id, workflow_id, trigger_event_id)
            .await
        {
            Ok(r) => r,
            Err(_) => return Ok(OpResult::internal_error()),
        })
    else {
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
            rerun: None,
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
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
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
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    match replay_event_core(&state, &ctx, &workflow_id, body).await {
        Ok(res) => write_versioned(&req_id, res),
        Err((res, retry)) => with_retry_after(write_versioned(&req_id, res), retry),
    }
}

/* ----------------------------- POST /[v1/]resume -------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResumeRunBody {
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    input: Option<Map<String, Value>>,
    #[serde(default)]
    resume_token: String,
}

async fn resume_run_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(auth) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = auth.pool();
    let signing_keys = auth.signing_keys();

    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<ResumeRunBody>(&raw) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    if parsed.run_id.is_empty() || parsed.node_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    }

    match db_rl::get_run_for_org(pool, &ctx.org_id, &parsed.run_id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return OpResult::error(StatusCode::FORBIDDEN, "runs_forbidden", "Forbidden", None);
        }
        Err(_) => return OpResult::internal_error(),
    }

    let actor = approval_actor_id(ctx);
    if let Err(err) = resume_run_as(
        pool,
        signing_keys,
        &parsed.run_id,
        &parsed.node_id,
        parsed.input.as_ref(),
        &parsed.resume_token,
        &actor,
    )
    .await
    {
        return match err {
            ResumeRunError::InputInvalid => OpResult::error(
                StatusCode::BAD_REQUEST,
                "runs_input_validation_failed",
                "Input validation failed",
                None,
            ),
            ResumeRunError::TokenRequired => OpResult::error(
                StatusCode::BAD_REQUEST,
                "runs_resume_token_required",
                "resumeToken is required",
                None,
            ),
            ResumeRunError::InvalidToken => OpResult::error(
                StatusCode::FORBIDDEN,
                "runs_invalid_resume_token",
                "Invalid resume token",
                None,
            ),
            ResumeRunError::Conflict => OpResult::error(
                StatusCode::CONFLICT,
                "runs_resume_conflict",
                "Node is not waiting",
                None,
            ),
            ResumeRunError::NodeNotFound => OpResult::error(
                StatusCode::NOT_FOUND,
                "runs_resume_not_found",
                "Node not found",
                None,
            ),
            ResumeRunError::SnapshotInvalid => OpResult::error(
                StatusCode::CONFLICT,
                "runs_resume_snapshot_invalid",
                "Run workflow snapshot is not supported by this runtime",
                None,
            ),
            ResumeRunError::Internal => OpResult::internal_error(),
        };
    }

    write_audit(
        pool,
        ctx,
        "run.resumed",
        Some("run"),
        Some(&parsed.run_id),
        &json!({ "nodeId": parsed.node_id }),
    )
    .await;
    OpResult::ok(&json!({ "resumed": true }))
}

pub async fn resume_run_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(resume_run_core(&state, &ctx, body).await)
}

pub async fn resume_run_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, resume_run_core(&state, &ctx, body).await)
}

/* --------------------------- POST /runs/draft-test ------------------------ */

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftPinRequest {
    #[serde(default)]
    source_run_id: String,
    #[serde(default)]
    mock: Option<Box<serde_json::value::RawValue>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftTestRequest {
    #[serde(default)]
    workflow: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default)]
    pins: BTreeMap<String, DraftPinRequest>,
    #[serde(default)]
    step_node_id: String,
}

fn draft_test_too_large() -> OpResult {
    let mut params = Map::new();
    params.insert("maxBytes".to_owned(), json!(DRAFT_STAND_INS_MAX_BYTES));
    OpResult::error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "draft_test_data_too_large",
        "Pinned and mocked outputs exceed 256 KiB together",
        Some(params),
    )
}

fn draft_pin_refused(code: &str, message: &str, node_id: &str) -> OpResult {
    let mut params = Map::new();
    params.insert("nodeId".to_owned(), json!(node_id));
    OpResult::error(
        StatusCode::UNPROCESSABLE_ENTITY,
        code,
        message,
        Some(params),
    )
}

async fn resolve_draft_pin(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    node_id: &str,
    pin: &DraftPinRequest,
    budget: &mut isize,
) -> Result<Value, OpResult> {
    if pin.source_run_id.is_empty() {
        let Some(ref raw_mock) = pin.mock else {
            return Err(draft_pin_refused(
                "draft_mock_invalid",
                "A mock needs a JSON value up to 64 KiB",
                node_id,
            ));
        };
        let bytes = raw_mock.get().as_bytes();
        if bytes.is_empty() || bytes.len() > REPLAY_LAB_OVERRIDE_MAX_BYTES {
            return Err(draft_pin_refused(
                "draft_mock_invalid",
                "A mock needs a JSON value up to 64 KiB",
                node_id,
            ));
        }
        let Ok(mock_val) = serde_json::from_slice::<Value>(bytes) else {
            return Err(draft_pin_refused(
                "draft_mock_invalid",
                "A mock needs a JSON value up to 64 KiB",
                node_id,
            ));
        };
        return Ok(json!({
            "kind": "mocked",
            "output": redact_sensitive_keys(&mock_val),
        }));
    }

    let run = match db_rl::get_run_for_org(pool, org_id, &pin.source_run_id).await {
        Ok(Some(r)) => r,
        Ok(None) | Err(_) => {
            return Err(OpResult::error(
                StatusCode::NOT_FOUND,
                "not_found",
                "Source run not found",
                None,
            ));
        }
    };
    if !run.replay_mode.as_deref().unwrap_or("").is_empty() {
        return Err(draft_pin_refused(
            "draft_pin_sandbox_source",
            "Pin outputs from a production run",
            node_id,
        ));
    }
    let source_wf_id = serde_json::from_str::<Value>(run.input_json.0.get())
        .ok()
        .and_then(|v| {
            v.get("workflow")
                .and_then(|w| w.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    if source_wf_id.as_deref() != Some(workflow_id) {
        return Err(draft_pin_refused(
            "draft_pin_other_workflow",
            "The source run belongs to another workflow",
            node_id,
        ));
    }
    let Ok(Some(row)) = db_rl::get_run_node(pool, &run.id, node_id).await else {
        return Err(draft_pin_refused(
            "draft_pin_no_output",
            "This step has no saved output in the source run",
            node_id,
        ));
    };
    if row.status != "succeeded" {
        return Err(draft_pin_refused(
            "draft_pin_no_output",
            "This step has no saved output in the source run",
            node_id,
        ));
    }
    #[derive(Deserialize)]
    struct NodeOutputEnvelope {
        #[serde(default)]
        output: Option<Box<serde_json::value::RawValue>>,
    }
    let Ok(env) = serde_json::from_str::<NodeOutputEnvelope>(row.state_json.0.get()) else {
        return Err(draft_pin_refused(
            "draft_pin_no_output",
            "This step has no saved output in the source run",
            node_id,
        ));
    };
    let Some(raw_out) = env.output else {
        return Err(draft_pin_refused(
            "draft_pin_no_output",
            "This step has no saved output in the source run",
            node_id,
        ));
    };
    let out_bytes = raw_out.get().as_bytes();
    if out_bytes.is_empty() {
        return Err(draft_pin_refused(
            "draft_pin_no_output",
            "This step has no saved output in the source run",
            node_id,
        ));
    }
    *budget -= out_bytes.len() as isize;
    if *budget < 0 {
        return Err(draft_test_too_large());
    }
    let output_val = serde_json::from_slice::<Value>(out_bytes).unwrap_or(Value::Null);
    Ok(json!({
        "kind": "pinned",
        "sourceRunId": run.id,
        "output": redact_sensitive_keys(&output_val),
    }))
}

async fn draft_test_core(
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
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<DraftTestRequest>(&raw) else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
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

    let wf_bytes = parsed
        .workflow
        .as_deref()
        .map(|r| r.get().as_bytes())
        .unwrap_or(&[]);
    let wf = match parse_workflow(wf_bytes) {
        Ok(w) if !w.id.is_empty() => w,
        Ok(_) => {
            let mut params = Map::new();
            params.insert("issues".to_owned(), json!([]));
            return Ok(OpResult::error(
                StatusCode::BAD_REQUEST,
                CODE_VALIDATION_FAILED,
                "Validation failed",
                Some(params),
            ));
        }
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
    let validation = validate_workflow(&wf);
    if !validation.valid {
        return Ok(map_start_failure(StartFailure::Rejection {
            code: CODE_VALIDATION_FAILED,
            message: "Validation failed".to_owned(),
            issues: validation.issues,
            workflow_status: String::new(),
        }));
    }

    match db_rl::get_workflow_breaker_status(pool, &ctx.org_id, &wf.id).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return Ok(OpResult::error(
                StatusCode::NOT_FOUND,
                "draft_test_unsaved",
                "Save the workflow before testing it",
                None,
            ));
        }
        Err(_) => return Ok(OpResult::internal_error()),
    }

    let node_type = |id: &str| -> Option<&str> {
        wf.nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.node_type.as_str())
    };
    if !parsed.step_node_id.is_empty() && node_type(&parsed.step_node_id).is_none() {
        return Ok(draft_pin_refused(
            "fork_node_not_found",
            "Step is not part of this workflow",
            &parsed.step_node_id,
        ));
    }

    let mut budget = DRAFT_STAND_INS_MAX_BYTES as isize;
    for (node_id, pin) in &parsed.pins {
        let Some(kind) = node_type(node_id) else {
            return Ok(draft_pin_refused(
                "fork_node_not_found",
                "Step is not part of this workflow",
                node_id,
            ));
        };
        if !draft_pin_allowed(kind) {
            return Ok(draft_pin_refused(
                "draft_pin_not_allowed",
                "Approvals, forms and routers cannot be pinned or mocked",
                node_id,
            ));
        }
        let mock_len = pin.mock.as_deref().map(|r| r.get().len()).unwrap_or(0);
        budget -= mock_len as isize;
        if budget < 0 {
            return Ok(draft_test_too_large());
        }
    }

    let mut resolved_pins = HashMap::with_capacity(parsed.pins.len());
    for (node_id, pin) in &parsed.pins {
        match resolve_draft_pin(pool, &ctx.org_id, &wf.id, node_id, pin, &mut budget).await {
            Ok(data) => {
                resolved_pins.insert(node_id.clone(), data);
            }
            Err(refused) => return Ok(refused),
        }
    }

    let mut stand_in_steps: Vec<String> = resolved_pins.keys().cloned().collect();
    stand_in_steps.sort();
    let bound_idem = draft_test_idempotency_key(idempotency_key, &parsed);
    let step_node_id = parsed.step_node_id.clone();
    let wf_id = wf.id.clone();

    let started = match admit_and_start_run(
        state,
        pool,
        StartAdmissionRequest {
            org_id: ctx.org_id.clone(),
            created_by: ctx.user_id.clone(),
            service_principal: service_principal(ctx),
            workflow: Box::new(wf),
            requested_version_id: String::new(),
            by_workflow_id: false,
            pin_version: false,
            version_requested: false,
            input: parsed.input,
            idempotency_key: bound_idem,
            rerun: None,
            draft_test: Some(DraftTestSpec {
                pins: resolved_pins,
                step_node_id: step_node_id.clone(),
            }),
            source_trigger_event_id: String::new(),
        },
    )
    .await
    {
        Ok(s) => s,
        Err(err) => return Ok(map_start_failure(err)),
    };

    if !started.replayed {
        write_audit(
            pool,
            ctx,
            "run.draft_test_started",
            Some("run"),
            Some(&started.run_id),
            &json!({
                "workflowId": wf_id,
                "standInSteps": stand_in_steps,
                "stepNodeId": step_node_id,
            }),
        )
        .await;
    }

    Ok(OpResult::ok(&json!({ "runId": started.run_id })))
}

pub async fn post_draft_test(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    match draft_test_core(&state, &ctx, &headers, body).await {
        Ok(res) => write_unversioned(res),
        Err((res, retry)) => with_retry_after(write_unversioned(res), retry),
    }
}

/* --------------------- POST /runs/rerun/preview & /runs/rerun ------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RerunRequest {
    #[serde(default)]
    source_run_id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    input_override: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    acknowledged_side_effects: Vec<String>,
}

struct PreparedRerun {
    run: db_rl::RunLookupRow,
    original: Workflow,
    workflow: Workflow,
    input_edited: bool,
    input: Option<Value>,
    plan: RerunPlan,
}

fn rerun_rejected(rej: RerunRejection) -> OpResult {
    let status = if rej.code == "rerun_source_open" {
        StatusCode::CONFLICT
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    let mut params = Map::new();
    params.insert("nodeId".to_owned(), json!(rej.node_id));
    OpResult::error(status, rej.code, rej.message, Some(params))
}

async fn lab_source(
    pool: &PgPool,
    org_id: &str,
    source_run_id: &str,
    not_found_code: &str,
) -> Result<db_rl::RunLookupRow, OpResult> {
    let run = match db_rl::get_run_for_org(pool, org_id, source_run_id).await {
        Ok(Some(r)) => r,
        Ok(None) | Err(_) => {
            return Err(OpResult::error(
                StatusCode::NOT_FOUND,
                not_found_code,
                "Source run not found",
                None,
            ));
        }
    };
    if !run.replay_mode.as_deref().unwrap_or("").is_empty() {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "nested_replay_lab",
            "Source run is itself a sandbox run; cannot start a nested lab",
            None,
        ));
    }
    Ok(run)
}

async fn prepare_rerun(
    pool: &PgPool,
    org_id: &str,
    body: &RerunRequest,
) -> Result<PreparedRerun, OpResult> {
    if body.source_run_id.is_empty() || body.node_id.is_empty() {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "sourceRunId and nodeId are required",
            None,
        ));
    }
    let override_raw = body
        .input_override
        .as_deref()
        .map(|r| r.get().as_bytes())
        .unwrap_or(&[]);
    if override_raw.len() > REPLAY_LAB_OVERRIDE_MAX_BYTES {
        let mut params = Map::new();
        params.insert("overrideBytes".to_owned(), json!(override_raw.len()));
        return Err(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "override_too_large",
            "inputOverride exceeds 64 KiB cap ({{overrideBytes}} bytes)",
            Some(params),
        ));
    }
    let mut override_map: Option<Map<String, Value>> = None;
    if !override_raw.is_empty() && override_raw != b"null" {
        match serde_json::from_slice::<Value>(override_raw) {
            Ok(Value::Object(map)) => override_map = Some(map),
            _ => {
                return Err(OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "inputOverride must be a JSON object",
                    None,
                ));
            }
        }
    }

    let run = lab_source(pool, org_id, &body.source_run_id, "not_found").await?;
    let Ok(Some(link)) = db_rl::get_run_parent_link(pool, &run.id).await else {
        return Err(OpResult::internal_error());
    };
    if link.parent_run_id.is_some()
        && (link.parent_link_kind.as_deref() == Some("subworkflow")
            || (link.parent_link_kind.is_none() && link.replay_mode.is_none()))
    {
        return Err(OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "rerun_subworkflow_child",
            "Rerun this from its parent run",
            None,
        ));
    }
    if !is_terminal_run_status(&run.status) {
        return Err(OpResult::error(
            StatusCode::CONFLICT,
            "rerun_source_open",
            "The source run has not finished",
            None,
        ));
    }
    match db_rl::run_has_live_subworkflow_child(pool, org_id, &run.id).await {
        Ok(true) => {
            return Err(OpResult::error(
                StatusCode::CONFLICT,
                "rerun_source_open",
                "A subworkflow of the source run is still executing",
                None,
            ));
        }
        Ok(false) => {}
        Err(_) => return Err(OpResult::internal_error()),
    }

    let Ok((original, input)) = run_snapshot_from_input_json(run.input_json.0.get()) else {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_snapshot",
            "Source run snapshot failed schema validation",
            None,
        ));
    };

    let (workflow, input_edited) = if let Some(ref ov) = override_map {
        match apply_rerun_override(&original, &body.node_id, ov) {
            Ok(pair) => pair,
            Err(rej) => return Err(rerun_rejected(rej)),
        }
    } else {
        (original.clone(), false)
    };

    let Ok(rows) = db_rl::list_run_nodes_for_org(pool, org_id, &body.source_run_id).await else {
        return Err(OpResult::internal_error());
    };
    let snapshots: Vec<RerunNodeSnapshot> = rows
        .into_iter()
        .map(|r| RerunNodeSnapshot {
            node_id: r.node_id,
            status: r.status,
            attempts: r.attempts,
            state_json: serde_json::from_str::<Value>(r.state_json.0.get())
                .unwrap_or_else(|_| json!({})),
            finished_at: r.finished_at,
        })
        .collect();

    let plan = match plan_rerun(&body.source_run_id, &workflow, &snapshots, &body.node_id) {
        Ok(p) => p,
        Err(rej) => return Err(rerun_rejected(rej)),
    };
    match check_rerun_child_decisions(pool, org_id, &plan).await {
        Ok(None) => {}
        Ok(Some(rej)) => return Err(rerun_rejected(rej)),
        Err(_) => return Err(OpResult::internal_error()),
    }

    Ok(PreparedRerun {
        run,
        original,
        workflow,
        input_edited,
        input,
        plan,
    })
}

async fn rerun_preview_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<RerunRequest>(&raw) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let prepared = match prepare_rerun(pool, &ctx.org_id, &parsed).await {
        Ok(p) => p,
        Err(res) => return res,
    };

    let mut input = json!({});
    if let Some(node) = prepared
        .original
        .nodes
        .iter()
        .find(|n| n.id == parsed.node_id)
        && !node.config.is_empty()
    {
        input = redact_sensitive_keys(&Value::Object(node.config.clone()));
    }

    OpResult::ok(&json!({
        "input": input,
        "reused": prepared.plan.reused,
        "rerun": prepared.plan.rerun,
        "notRun": prepared.plan.not_run,
        "sideEffects": prepared.plan.side_effects,
    }))
}

pub async fn post_rerun_preview(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(rerun_preview_core(&state, &ctx, body).await)
}

async fn rerun_start_core(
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
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<RerunRequest>(&raw) else {
        return Ok(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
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

    let prepared = match prepare_rerun(pool, &ctx.org_id, &parsed).await {
        Ok(p) => p,
        Err(res) => return Ok(res),
    };

    for effect in &prepared.plan.side_effects {
        if !parsed.acknowledged_side_effects.contains(&effect.node_id) {
            let mut params = Map::new();
            params.insert("sideEffects".to_owned(), json!(prepared.plan.side_effects));
            return Ok(OpResult::error(
                StatusCode::CONFLICT,
                "rerun_side_effects_unconfirmed",
                "Confirm the steps with side effects before rerunning",
                Some(params),
            ));
        }
    }

    let requested_version_id = match resolve_workflow_version_binding(
        pool,
        &ctx.org_id,
        &prepared.workflow,
        &prepared.run.workflow_version_id,
    )
    .await
    {
        Ok(b) if b.bound => b.version_id,
        _ => String::new(),
    };

    let override_raw = parsed
        .input_override
        .as_deref()
        .map(|r| r.get().as_bytes())
        .unwrap_or(&[]);
    let bound_idem = rerun_idempotency_key(
        idempotency_key,
        &parsed.source_run_id,
        &parsed.node_id,
        override_raw,
    );

    let reused = prepared.plan.reused;
    let side_effects = prepared.plan.side_effects;
    let input_edited = prepared.input_edited;

    let started = match admit_and_start_run(
        state,
        pool,
        StartAdmissionRequest {
            org_id: ctx.org_id.clone(),
            created_by: ctx.user_id.clone(),
            service_principal: service_principal(ctx),
            workflow: Box::new(prepared.workflow),
            requested_version_id,
            by_workflow_id: false,
            pin_version: false,
            version_requested: false,
            input: prepared.input,
            idempotency_key: bound_idem,
            rerun: Some(prepared.plan.seed),
            draft_test: None,
            source_trigger_event_id: String::new(),
        },
    )
    .await
    {
        Ok(s) => s,
        Err(StartFailure::RerunSourceOpen) => {
            return Ok(OpResult::error(
                StatusCode::CONFLICT,
                "rerun_source_open",
                "The source run changed or has not finished",
                None,
            ));
        }
        Err(StartFailure::SourceGone) => {
            return Ok(OpResult::error(
                StatusCode::NOT_FOUND,
                "not_found",
                "Source run not found",
                None,
            ));
        }
        Err(err) => return Ok(map_start_failure(err)),
    };

    if !started.replayed {
        write_audit(
            pool,
            ctx,
            "run.rerun_started",
            Some("run"),
            Some(&started.run_id),
            &json!({
                "sourceRunId": parsed.source_run_id,
                "nodeId": parsed.node_id,
                "inputEdited": input_edited,
                "reused": reused,
                "sideEffects": side_effects,
                "workflowVersionId": started.binding.version_id,
            }),
        )
        .await;
    }

    Ok(OpResult::ok(&json!({ "runId": started.run_id })))
}

pub async fn post_rerun(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_START_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    match rerun_start_core(&state, &ctx, &headers, body).await {
        Ok(res) => write_unversioned(res),
        Err((res, retry)) => with_retry_after(write_unversioned(res), retry),
    }
}
