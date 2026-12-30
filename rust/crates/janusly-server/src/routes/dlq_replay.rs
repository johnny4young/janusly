use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::hookwire::short_org_hash;
use janusly_core::productsurface::get_solution_pack;
use janusly_core::rbac::{Mode, Role};
use janusly_core::runstart::{
    LoopReplayConfirmationError, REPLAY_LAB_OVERRIDE_MAX_BYTES, dead_letter_signature,
    fix_applies_to_member, workflows_exact_equal,
};
use janusly_core::workflow::{Workflow, parse_workflow};
use janusly_core::workflow_validate::{
    CODE_NODE_TYPE_NOT_EXECUTABLE, validate_workflow, validate_workflow_draft,
};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::run_lifecycle as db_rl;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::ai_runtime::resolve_ai_config;
use crate::auth::{AuthContext, RouteGate};
use crate::ratelimit::RateLimitOptions;
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::authenticate_and_gate;
use crate::run_engine::{
    RecoveryDrillSource, RedriveError, RedriveOptions, ReplayLabError, ValidateFixError,
    check_loop_replay, redrive_dead_letter_with_options, redrive_run_node_with_options,
    replay_dead_letter_as_validation_with_playbook, replay_run_as_validation,
    replay_run_as_validation_fork, run_runtime_failure_drill, run_stalled_node_drill,
    scan_org_for_healing, start_sandbox_run, verify_playbook_replay_claim,
};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 2 << 20;
const CLUSTER_MEMBERS_MAX_LIMIT: usize = 100;

const DLQ_REPLAY_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("dlq.replay"),
};
const RECOVERY_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.write"),
};
const RUNS_START_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("runs.start"),
};
const AUTOHEAL_DECIDE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("autohealing.decide"),
};
const AUTOHEAL_SCAN_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("autohealing.decide"),
};
const PACKS_INSTALL_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("packs.install"),
};

fn approval_actor_id(ctx: &AuthContext) -> String {
    if ctx.mode == Mode::ServiceToken {
        format!("service-token:{}", ctx.service_token_suffix)
    } else {
        ctx.user_id.clone()
    }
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

async fn enforce_ai_rate_limit(state: &AppState, pool: &PgPool, org_id: &str) -> Option<OpResult> {
    let limiter = state.limiter.as_ref()?;
    let (_, settings) = resolve_ai_config(pool, org_id).await;
    if let Err(err) = limiter
        .enforce(
            org_id,
            RateLimitOptions {
                name: "ai",
                max: settings.rate_limit_per_min,
                window: Duration::from_secs(60),
            },
        )
        .await
    {
        return Some(OpResult::error(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            err.to_string(),
            None,
        ));
    }
    None
}

fn loop_replay_confirm_error(err: &LoopReplayConfirmationError) -> OpResult {
    let mut params = Map::new();
    params.insert("reason".to_owned(), json!(err.reason));
    params.insert("loopProgress".to_owned(), json!(err.progress));
    OpResult::error(
        StatusCode::CONFLICT,
        "loop_replay_confirmation_required",
        err.message(),
        Some(params),
    )
}

fn bulk_redrive_error_entry(dead_letter_id: &str, err: RedriveError) -> Value {
    match err {
        RedriveError::LoopConfirmation(confirm) => json!({
            "deadLetterId": dead_letter_id,
            "code": "loop_replay_confirmation_required",
            "error": confirm.message(),
            "params": {
                "reason": confirm.reason,
                "loopProgress": confirm.progress,
            }
        }),
        RedriveError::NotFound => json!({
            "deadLetterId": dead_letter_id,
            "error": "dead letter not found",
        }),
        RedriveError::Conflict(Some(msg)) => json!({
            "deadLetterId": dead_letter_id,
            "error": msg,
        }),
        RedriveError::Conflict(None) => json!({
            "deadLetterId": dead_letter_id,
            "error": "dead letter replay already claimed",
        }),
        RedriveError::Internal => json!({
            "deadLetterId": dead_letter_id,
            "error": "Internal error",
        }),
    }
}

fn read_bulk_dead_letter_ids(raw: Option<&[Value]>) -> Result<Vec<String>, OpResult> {
    let Some(items) = raw else {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_ids_required",
            "deadLetterIds is required and must be a non-empty array",
            None,
        ));
    };
    if items.is_empty() {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_ids_required",
            "deadLetterIds is required and must be a non-empty array",
            None,
        ));
    }
    if items.len() > CLUSTER_MEMBERS_MAX_LIMIT {
        let mut params = Map::new();
        params.insert("cap".to_owned(), json!(CLUSTER_MEMBERS_MAX_LIMIT));
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_ids_cap_exceeded",
            "deadLetterIds exceeds the per-request cap",
            Some(params),
        ));
    }
    let mut ids = Vec::with_capacity(items.len());
    for candidate in items {
        let Some(s) = candidate.as_str().filter(|s| !s.is_empty()) else {
            return Err(OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_ids_invalid_entries",
                "deadLetterIds must contain non-empty strings",
                None,
            ));
        };
        ids.push(s.to_owned());
    }
    Ok(ids)
}

/* --------------------- POST /[v1/]dlq/replay ------------------------------ */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayBody {
    #[serde(default)]
    dead_letter_id: String,
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    suggested_workflow: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    recovery_playbook_id: String,
    #[serde(default)]
    recovery_validation_run_id: String,
    #[serde(default)]
    confirm_changed_inputs: bool,
    #[serde(default)]
    confirm_unknown_items: bool,
}

async fn dlq_replay_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("deadLetterId"),
        );
    };
    let Ok(parsed) = serde_json::from_slice::<ReplayBody>(&raw) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("deadLetterId"),
        );
    };

    if parsed.dead_letter_id.is_empty() {
        if parsed.run_id.is_empty() || parsed.node_id.is_empty() {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_fields_required",
                "runId and nodeId are required",
                None,
            );
        }
        let actor = approval_actor_id(ctx);
        match redrive_run_node_with_options(
            pool,
            &ctx.org_id,
            &parsed.run_id,
            &parsed.node_id,
            &actor,
            RedriveOptions {
                confirm_changed_inputs: parsed.confirm_changed_inputs,
                confirm_unknown_items: parsed.confirm_unknown_items,
                ..Default::default()
            },
        )
        .await
        {
            Ok(()) => {}
            Err(RedriveError::LoopConfirmation(confirm)) => {
                return loop_replay_confirm_error(&confirm);
            }
            Err(RedriveError::NotFound) => {
                return OpResult::error(StatusCode::FORBIDDEN, "dlq_forbidden", "Forbidden", None);
            }
            Err(RedriveError::Conflict(reason)) => {
                let msg = reason.unwrap_or(
                    "This run can no longer be replayed — it was cancelled or already recovered",
                );
                return OpResult::error(StatusCode::CONFLICT, "dlq_replay_conflict", msg, None);
            }
            Err(RedriveError::Internal) => return OpResult::internal_error(),
        }
        write_audit(
            pool,
            ctx,
            "dlq.replayed",
            Some("run"),
            Some(&parsed.run_id),
            &json!({ "nodeId": parsed.node_id }),
        )
        .await;
        return OpResult::ok(&json!({ "ok": true }));
    }

    if parsed.recovery_playbook_id.is_empty() != parsed.recovery_validation_run_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_playbook_invalid_body",
            "recoveryPlaybookId and recoveryValidationRunId must be provided together",
            None,
        );
    }

    let item = match db_rl::get_dead_letter(pool, &ctx.org_id, &parsed.dead_letter_id).await {
        Ok(Some(row)) => row,
        Ok(None) | Err(_) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "dlq_not_found",
                "Dead letter not found",
                None,
            );
        }
    };

    let mut fix: Option<Workflow> = None;
    let mut fix_val: Option<Value> = None;
    if let Some(ref sw) = parsed.suggested_workflow {
        let sw_bytes = sw.get().as_bytes();
        if !sw_bytes.is_empty() && sw_bytes != b"null" {
            let wf = match parse_workflow(sw_bytes) {
                Ok(w) => w,
                Err(issues) => {
                    let reason = issues
                        .first()
                        .map(|i| i.message.as_str())
                        .unwrap_or("unknown");
                    let mut params = Map::new();
                    params.insert("reason".to_owned(), json!(reason));
                    return OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "dlq_workflow_schema_invalid",
                        format!("suggestedWorkflow failed schema validation: {reason}"),
                        Some(params),
                    );
                }
            };
            let validation = validate_workflow(&wf);
            for issue in &validation.issues {
                if issue.code != CODE_NODE_TYPE_NOT_EXECUTABLE {
                    let mut params = Map::new();
                    params.insert("reason".to_owned(), json!(issue.message));
                    return OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "dlq_workflow_schema_invalid",
                        format!(
                            "suggestedWorkflow failed schema validation: {}",
                            issue.message
                        ),
                        Some(params),
                    );
                }
            }
            if !wf.nodes.iter().any(|n| n.id == item.node_id) {
                let mut params = Map::new();
                params.insert("nodeId".to_owned(), json!(item.node_id));
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "dlq_failing_node_missing",
                    format!(
                        "suggestedWorkflow does not contain the failing node id {:?}",
                        item.node_id
                    ),
                    Some(params),
                );
            }
            fix_val = serde_json::to_value(&wf).ok();
            fix = Some(wf);
        }
    }

    if !parsed.recovery_playbook_id.is_empty() {
        let ok = match fix.as_ref() {
            Some(wf) => {
                verify_playbook_replay_claim(
                    pool,
                    &ctx.org_id,
                    &item,
                    wf,
                    &parsed.recovery_playbook_id,
                    &parsed.recovery_validation_run_id,
                )
                .await
            }
            None => false,
        };
        if !ok {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "recovery_playbook_outcome_invalid",
                "Recovery Playbook replay evidence cannot be verified",
                None,
            );
        }
    }

    match redrive_dead_letter_with_options(
        pool,
        state.master_keys.as_ref(),
        &ctx.org_id,
        &parsed.dead_letter_id,
        RedriveOptions {
            playbook_id: parsed.recovery_playbook_id,
            validation_run_id: parsed.recovery_validation_run_id,
            fix_workflow_json: fix_val,
            signature_override: String::new(),
            requested_by: ctx.user_id.clone(),
            actor: approval_actor_id(ctx),
            confirm_changed_inputs: parsed.confirm_changed_inputs,
            confirm_unknown_items: parsed.confirm_unknown_items,
        },
    )
    .await
    {
        Ok(()) => {}
        Err(RedriveError::LoopConfirmation(confirm)) => {
            return loop_replay_confirm_error(&confirm);
        }
        Err(RedriveError::NotFound) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "dlq_not_found",
                "Dead letter not found",
                None,
            );
        }
        Err(RedriveError::Conflict(reason)) => {
            let msg = reason.unwrap_or(
                "This run can no longer be replayed — it was cancelled or already recovered",
            );
            return OpResult::error(StatusCode::CONFLICT, "dlq_replay_conflict", msg, None);
        }
        Err(RedriveError::Internal) => return OpResult::internal_error(),
    }

    write_audit(
        pool,
        ctx,
        "dlq.replayed",
        Some("dlq"),
        Some(&parsed.dead_letter_id),
        &json!({}),
    )
    .await;
    OpResult::ok(&json!({ "ok": true }))
}

pub async fn dlq_replay_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_REPLAY_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(dlq_replay_core(&state, &ctx, body).await)
}

pub async fn dlq_replay_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_REPLAY_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, dlq_replay_core(&state, &ctx, body).await)
}

/* --------------------- POST /v1/dlq/redrive ------------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DlqRedriveBody {
    #[serde(default)]
    dead_letter_id: String,
    #[serde(default)]
    confirm_changed_inputs: bool,
    #[serde(default)]
    confirm_unknown_items: bool,
}

pub async fn dlq_redrive_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_REPLAY_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_versioned(
            &req_id,
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                None,
            ),
        );
    };
    let Ok(parsed) = serde_json::from_slice::<DlqRedriveBody>(&raw) else {
        return write_versioned(
            &req_id,
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                None,
            ),
        );
    };
    if parsed.dead_letter_id.is_empty() {
        return write_versioned(
            &req_id,
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                None,
            ),
        );
    }

    match redrive_dead_letter_with_options(
        pool,
        state.master_keys.as_ref(),
        &ctx.org_id,
        &parsed.dead_letter_id,
        RedriveOptions {
            actor: approval_actor_id(&ctx),
            confirm_changed_inputs: parsed.confirm_changed_inputs,
            confirm_unknown_items: parsed.confirm_unknown_items,
            ..Default::default()
        },
    )
    .await
    {
        Ok(()) => {}
        Err(RedriveError::LoopConfirmation(confirm)) => {
            return write_versioned(&req_id, loop_replay_confirm_error(&confirm));
        }
        Err(RedriveError::NotFound) => {
            return write_versioned(
                &req_id,
                OpResult::error(
                    StatusCode::NOT_FOUND,
                    "dlq_not_found",
                    "Dead letter not found",
                    None,
                ),
            );
        }
        Err(RedriveError::Conflict(reason)) => {
            let msg = reason.unwrap_or("Dead letter replay already claimed");
            return write_versioned(
                &req_id,
                OpResult::error(StatusCode::CONFLICT, "dlq_replay_conflict", msg, None),
            );
        }
        Err(RedriveError::Internal) => {
            return write_versioned(&req_id, OpResult::internal_error());
        }
    }

    write_audit(
        pool,
        &ctx,
        "dlq.replayed",
        Some("dlq"),
        Some(&parsed.dead_letter_id),
        &json!({}),
    )
    .await;
    write_versioned(&req_id, OpResult::ok(&json!({ "redriven": true })))
}

/* --------------------- POST /[v1/]runs/redrive ---------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunsRedriveBody {
    #[serde(default)]
    run_id: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    confirm_changed_inputs: bool,
    #[serde(default)]
    confirm_unknown_items: bool,
}

async fn runs_redrive_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("runId"),
        );
    };
    let Ok(parsed) = serde_json::from_slice::<RunsRedriveBody>(&raw) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("runId"),
        );
    };
    if parsed.run_id.is_empty() || parsed.node_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            field_params("runId"),
        );
    }

    let dlq_id = match db_rl::find_open_dead_letter_for_node(
        pool,
        &ctx.org_id,
        &parsed.run_id,
        &parsed.node_id,
    )
    .await
    {
        Ok(Some(id)) => id,
        Ok(None) => {
            return OpResult::error(StatusCode::NOT_FOUND, "dlq_not_found", "Not found", None);
        }
        Err(_) => return OpResult::internal_error(),
    };

    match redrive_dead_letter_with_options(
        pool,
        state.master_keys.as_ref(),
        &ctx.org_id,
        &dlq_id,
        RedriveOptions {
            actor: approval_actor_id(ctx),
            confirm_changed_inputs: parsed.confirm_changed_inputs,
            confirm_unknown_items: parsed.confirm_unknown_items,
            ..Default::default()
        },
    )
    .await
    {
        Ok(()) => {}
        Err(RedriveError::LoopConfirmation(confirm)) => {
            return loop_replay_confirm_error(&confirm);
        }
        Err(RedriveError::NotFound) => {
            return OpResult::error(StatusCode::NOT_FOUND, "dlq_not_found", "Not found", None);
        }
        Err(RedriveError::Conflict(reason)) => {
            let msg = reason.unwrap_or("Dead letter replay already claimed");
            return OpResult::error(StatusCode::CONFLICT, "dlq_replay_conflict", msg, None);
        }
        Err(RedriveError::Internal) => return OpResult::internal_error(),
    }

    write_audit(
        pool,
        ctx,
        "run.redrive",
        Some("run"),
        Some(&parsed.run_id),
        &json!({ "sourceRunId": parsed.run_id, "nodeId": parsed.node_id }),
    )
    .await;
    OpResult::ok(&json!({ "ok": true, "runId": parsed.run_id }))
}

pub async fn runs_redrive_unversioned(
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
    write_unversioned(runs_redrive_core(&state, &ctx, body).await)
}

pub async fn runs_redrive_v1(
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
    write_versioned(&req_id, runs_redrive_core(&state, &ctx, body).await)
}

/* --------------------- POST /[v1/]dlq/validate-fix ------------------------ */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidateFixBody {
    #[serde(default)]
    dead_letter_id: String,
    #[serde(default)]
    suggested_workflow: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    validation_effect_mode: Option<String>,
    #[serde(default)]
    recovery_playbook_id: String,
}

async fn validate_fix_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    if let Some(limited) = enforce_ai_rate_limit(state, pool, &ctx.org_id).await {
        return limited;
    }

    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<ValidateFixBody>(&raw) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    if parsed.dead_letter_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_field_required",
            "deadLetterId is required",
            field_params("deadLetterId"),
        );
    }
    let Some(ref raw_wf) = parsed.suggested_workflow else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_field_required",
            "suggestedWorkflow is required",
            field_params("suggestedWorkflow"),
        );
    };
    let sw_bytes = raw_wf.get().as_bytes();
    if sw_bytes.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_field_required",
            "suggestedWorkflow is required",
            field_params("suggestedWorkflow"),
        );
    }

    if let Some(ref mode) = parsed.validation_effect_mode {
        if mode != "provider_simulation" {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "recovery_validation_effect_mode_invalid",
                "validationEffectMode must be provider_simulation when provided",
                None,
            );
        }
        return OpResult::error(
            StatusCode::CONFLICT,
            "recovery_provider_simulation_unavailable",
            "Provider simulation is available only in the explicitly enabled local stack",
            None,
        );
    }

    let wf = match parse_workflow(sw_bytes) {
        Ok(w) => w,
        Err(issues) => {
            let reason = issues
                .first()
                .map(|i| i.message.as_str())
                .unwrap_or("unknown");
            let mut params = Map::new();
            params.insert("reason".to_owned(), json!(reason));
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_workflow_schema_invalid",
                format!("suggestedWorkflow failed schema validation: {reason}"),
                Some(params),
            );
        }
    };
    let validation = validate_workflow(&wf);
    if let Some(blocking) = validation
        .issues
        .iter()
        .find(|i| i.code != CODE_NODE_TYPE_NOT_EXECUTABLE)
    {
        let mut params = Map::new();
        params.insert("reason".to_owned(), json!(blocking.message));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_workflow_schema_invalid",
            format!(
                "suggestedWorkflow failed schema validation: {}",
                blocking.message
            ),
            Some(params),
        );
    }

    if !parsed.recovery_playbook_id.is_empty() {
        let item = match db_rl::get_dead_letter(pool, &ctx.org_id, &parsed.dead_letter_id).await {
            Ok(Some(row)) => row,
            Ok(None) | Err(_) => {
                return OpResult::error(
                    StatusCode::NOT_FOUND,
                    "dlq_not_found",
                    "DLQ entry not found",
                    None,
                );
            }
        };
        let sig = dead_letter_signature(
            &item.node_id,
            Some(item.node_json.0.get()),
            Some(item.error_json.0.get()),
        );
        let wf_id_opt = (!wf.id.is_empty()).then_some(wf.id.as_str());
        let matched = db_rl::find_matching_active_playbook(pool, &ctx.org_id, wf_id_opt, &sig)
            .await
            .ok()
            .flatten();
        let Some(playbook) = matched.filter(|p| p.id == parsed.recovery_playbook_id) else {
            return OpResult::error(
                StatusCode::CONFLICT,
                "recovery_playbook_match_changed",
                "This playbook no longer matches the failure",
                None,
            );
        };
        let source_ok = match db_rl::get_workflow_version_any_workflow(
            pool,
            &ctx.org_id,
            &playbook.source_workflow_version_id,
        )
        .await
        {
            Ok(Some(src)) => parse_workflow(src.dag_json.0.get().as_bytes())
                .map(|src_wf| workflows_exact_equal(&src_wf, &wf))
                .unwrap_or(false),
            _ => false,
        };
        if !source_ok {
            return OpResult::error(
                StatusCode::CONFLICT,
                "recovery_playbook_match_changed",
                "This playbook no longer matches the failure",
                None,
            );
        }
    }

    let run_id = match replay_dead_letter_as_validation_with_playbook(
        pool,
        &ctx.org_id,
        &parsed.dead_letter_id,
        &wf,
        &ctx.user_id,
        &parsed.recovery_playbook_id,
    )
    .await
    {
        Ok(id) => id,
        Err(ValidateFixError::NotFound) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "dlq_not_found",
                "DLQ entry not found",
                None,
            );
        }
        Err(ValidateFixError::FailingNodeMissing) => {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_failing_node_missing",
                "suggestedWorkflow does not contain the failing node id",
                None,
            );
        }
        Err(ValidateFixError::Internal) => return OpResult::internal_error(),
    };

    write_audit(
        pool,
        ctx,
        "recovery.validation_started",
        Some("dlq"),
        Some(&parsed.dead_letter_id),
        &json!({ "validationRunId": run_id }),
    )
    .await;
    OpResult::ok(&json!({ "runId": run_id }))
}

pub async fn validate_fix_unversioned(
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(validate_fix_core(&state, &ctx, body).await)
}

pub async fn validate_fix_v1(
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, validate_fix_core(&state, &ctx, body).await)
}

/* --------------------- POST /dlq/bulk-replay ------------------------------ */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkReplayBody {
    #[serde(default)]
    dead_letter_ids: Option<Vec<Value>>,
}

pub async fn post_bulk_replay(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_REPLAY_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<BulkReplayBody>(&raw) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let ids = match read_bulk_dead_letter_ids(parsed.dead_letter_ids.as_deref()) {
        Ok(v) => v,
        Err(res) => return write_unversioned(res),
    };

    let mut errors_out: Vec<Value> = Vec::new();
    let mut replayed = 0usize;
    let total = ids.len();
    let actor = approval_actor_id(&ctx);
    for (index, id) in ids.iter().enumerate() {
        let item = match db_rl::get_dead_letter(pool, &ctx.org_id, id).await {
            Ok(Some(row)) => row,
            Ok(None) | Err(_) => {
                errors_out.push(json!({ "deadLetterId": id, "error": "DLQ entry not found" }));
                continue;
            }
        };
        if item.status != "open" {
            errors_out.push(json!({
                "deadLetterId": id,
                "error": format!("DLQ entry already {}", item.status),
            }));
            continue;
        }
        if let Err(err) = redrive_dead_letter_with_options(
            pool,
            state.master_keys.as_ref(),
            &ctx.org_id,
            id,
            RedriveOptions {
                requested_by: ctx.user_id.clone(),
                actor: actor.clone(),
                ..Default::default()
            },
        )
        .await
        {
            errors_out.push(bulk_redrive_error_entry(id, err));
            continue;
        }
        write_audit(
            pool,
            &ctx,
            "dlq.replayed",
            Some("dlq"),
            Some(id),
            &json!({ "bulk": true, "sequenceIndex": index, "total": total }),
        )
        .await;
        replayed += 1;
    }

    write_unversioned(OpResult::ok(&json!({
        "replayed": replayed,
        "failed": errors_out.len(),
        "errors": errors_out,
    })))
}

/* --------------------- POST /dlq/cluster-apply ---------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClusterApplyBody {
    #[serde(default)]
    cluster_signature: String,
    #[serde(default)]
    dead_letter_ids: Option<Vec<Value>>,
    #[serde(default)]
    suggested_workflow: Option<Box<serde_json::value::RawValue>>,
    #[serde(default)]
    recovery_playbook_id: String,
    #[serde(default)]
    recovery_validation_run_id: String,
    #[serde(default)]
    recovery_playbook_dead_letter_id: String,
}

pub async fn post_cluster_apply(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, DLQ_REPLAY_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<ClusterApplyBody>(&raw) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    if let Some(limited) = enforce_ai_rate_limit(&state, pool, &ctx.org_id).await {
        return write_unversioned(limited);
    }
    if parsed.cluster_signature.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_field_required",
            "clusterSignature is required",
            field_params("clusterSignature"),
        ));
    }
    let ids = match read_bulk_dead_letter_ids(parsed.dead_letter_ids.as_deref()) {
        Ok(v) => v,
        Err(res) => return write_unversioned(res),
    };

    let mut fix: Option<Workflow> = None;
    let mut fix_val: Option<Value> = None;
    if let Some(ref sw) = parsed.suggested_workflow {
        let sw_bytes = sw.get().as_bytes();
        if !sw_bytes.is_empty() && sw_bytes != b"null" {
            match parse_workflow(sw_bytes) {
                Ok(wf) => {
                    fix_val = serde_json::to_value(&wf).ok();
                    fix = Some(wf);
                }
                Err(issues) => {
                    let reason = issues
                        .first()
                        .map(|i| i.message.as_str())
                        .unwrap_or("unknown");
                    let mut params = Map::new();
                    params.insert("reason".to_owned(), json!(reason));
                    return write_unversioned(OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "dlq_workflow_schema_invalid",
                        "suggestedWorkflow failed schema validation",
                        Some(params),
                    ));
                }
            }
        }
    }

    if parsed.recovery_playbook_id.is_empty() != parsed.recovery_validation_run_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "recovery_playbook_invalid_body",
            "recoveryPlaybookId and recoveryValidationRunId must be provided together",
            None,
        ));
    }

    let has_claim = !parsed.recovery_playbook_id.is_empty();
    if has_claim {
        let mut rep_ok = false;
        if !parsed.recovery_playbook_dead_letter_id.is_empty()
            && let Some(ref wf) = fix
            && ids.contains(&parsed.recovery_playbook_dead_letter_id)
            && let Ok(Some(rep)) =
                db_rl::get_dead_letter(pool, &ctx.org_id, &parsed.recovery_playbook_dead_letter_id)
                    .await
            && rep.status == "open"
        {
            rep_ok = verify_playbook_replay_claim(
                pool,
                &ctx.org_id,
                &rep,
                wf,
                &parsed.recovery_playbook_id,
                &parsed.recovery_validation_run_id,
            )
            .await;
        }
        if !rep_ok {
            return write_unversioned(OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "recovery_playbook_outcome_invalid",
                "Recovery Playbook replay evidence cannot be verified",
                None,
            ));
        }
    }

    let mut errors_out: Vec<Value> = Vec::new();
    let mut replayed = 0usize;
    let total = ids.len();
    let actor = approval_actor_id(&ctx);
    for (index, id) in ids.iter().enumerate() {
        let item = match db_rl::get_dead_letter(pool, &ctx.org_id, id).await {
            Ok(Some(row)) => row,
            Ok(None) | Err(_) => {
                errors_out.push(json!({ "deadLetterId": id, "error": "DLQ entry not found" }));
                continue;
            }
        };
        if item.status != "open" {
            errors_out.push(json!({
                "deadLetterId": id,
                "error": format!("DLQ entry already {}", item.status),
            }));
            continue;
        }
        let current_sig = dead_letter_signature(
            &item.node_id,
            Some(item.node_json.0.get()),
            Some(item.error_json.0.get()),
        );
        if current_sig != parsed.cluster_signature {
            errors_out.push(json!({
                "deadLetterId": id,
                "error": "DLQ entry signature no longer matches the claimed cluster",
            }));
            continue;
        }

        let mut opts = RedriveOptions {
            signature_override: parsed.cluster_signature.clone(),
            requested_by: ctx.user_id.clone(),
            actor: actor.clone(),
            ..Default::default()
        };
        if fix_applies_to_member(
            fix.as_ref(),
            Some(item.workflow_json.0.get()),
            &item.node_id,
        ) {
            opts.fix_workflow_json = fix_val.clone();
            if has_claim && id == &parsed.recovery_playbook_dead_letter_id {
                opts.playbook_id = parsed.recovery_playbook_id.clone();
                opts.validation_run_id = parsed.recovery_validation_run_id.clone();
            }
        }
        if let Err(err) = redrive_dead_letter_with_options(
            pool,
            state.master_keys.as_ref(),
            &ctx.org_id,
            id,
            opts,
        )
        .await
        {
            errors_out.push(bulk_redrive_error_entry(id, err));
            continue;
        }
        write_audit(
            pool,
            &ctx,
            "recovery.cluster_apply",
            Some("dlq"),
            Some(id),
            &json!({
                "clusterSignature": parsed.cluster_signature,
                "sequenceIndex": index,
                "totalInCluster": total,
            }),
        )
        .await;
        replayed += 1;
    }

    write_unversioned(OpResult::ok(&json!({
        "replayed": replayed,
        "failed": errors_out.len(),
        "errors": errors_out,
        "downtimeEndedMs": 0,
    })))
}

/* --------------------- POST /runs/replay-lab & /fork ---------------------- */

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

async fn resolve_lab_snapshot(
    pool: &PgPool,
    org_id: &str,
    run: &db_rl::RunLookupRow,
) -> Result<(Workflow, Option<Value>), OpResult> {
    let mut snapshot_bytes: Option<Vec<u8>> = None;
    if !run.workflow_version_id.is_empty()
        && let Ok(Some(ver)) =
            db_rl::get_workflow_version_any_workflow(pool, org_id, &run.workflow_version_id).await
    {
        let raw = ver.dag_json.0.get().as_bytes();
        if !raw.is_empty() {
            snapshot_bytes = Some(raw.to_vec());
        }
    }

    let envelope = serde_json::from_str::<Value>(run.input_json.0.get()).ok();
    let trigger_input = envelope.as_ref().and_then(|e| e.get("input").cloned());
    if snapshot_bytes.is_none()
        && let Some(wf_val) = envelope.as_ref().and_then(|e| e.get("workflow"))
        && !wf_val.is_null()
    {
        snapshot_bytes = serde_json::to_vec(wf_val).ok();
    }

    let Some(bytes) = snapshot_bytes.filter(|b| !b.is_empty() && b.as_slice() != b"null") else {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "no_workflow_snapshot",
            "Source run has no workflow snapshot available",
            None,
        ));
    };

    match parse_workflow(&bytes) {
        Ok(wf) => Ok((wf, trigger_input)),
        Err(issues) => {
            let reason = issues
                .first()
                .map(|i| i.message.as_str())
                .unwrap_or("unknown");
            let mut params = Map::new();
            params.insert("reason".to_owned(), json!(reason));
            Err(OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_snapshot",
                "Source run snapshot failed schema validation: {{reason}}",
                Some(params),
            ))
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayLabBody {
    #[serde(default)]
    source_run_id: String,
    #[serde(default)]
    suggested_workflow: Option<Box<serde_json::value::RawValue>>,
}

pub async fn post_replay_lab(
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
    if let Some(limited) = enforce_ai_rate_limit(&state, pool, &ctx.org_id).await {
        return write_unversioned(limited);
    }

    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "runs_source_run_id_required",
            "sourceRunId is required",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<ReplayLabBody>(&raw) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "runs_source_run_id_required",
            "sourceRunId is required",
            None,
        ));
    };
    if parsed.source_run_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "runs_source_run_id_required",
            "sourceRunId is required",
            None,
        ));
    }

    let run = match lab_source(
        pool,
        &ctx.org_id,
        &parsed.source_run_id,
        "runs_source_run_not_found",
    )
    .await
    {
        Ok(r) => r,
        Err(res) => return write_unversioned(res),
    };

    let sw_bytes = parsed
        .suggested_workflow
        .as_deref()
        .map(|r| r.get().as_bytes())
        .unwrap_or(&[]);
    let has_patch = !sw_bytes.is_empty() && sw_bytes != b"null";

    let (wf, trigger_input) = if has_patch {
        match serde_json::from_slice::<Value>(sw_bytes) {
            Ok(Value::Object(_)) => {}
            _ => {
                return write_unversioned(OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "runs_suggested_workflow_not_object",
                    "suggestedWorkflow must be an object",
                    None,
                ));
            }
        }
        let wf = match parse_workflow(sw_bytes) {
            Ok(w) => w,
            Err(issues) => {
                let reason = issues
                    .first()
                    .map(|i| i.message.as_str())
                    .unwrap_or("unknown");
                let mut params = Map::new();
                params.insert("reason".to_owned(), json!(reason));
                return write_unversioned(OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "runs_suggested_workflow_invalid",
                    "suggestedWorkflow failed schema validation: {{reason}}",
                    Some(params),
                ));
            }
        };
        let draft_res = validate_workflow_draft(&wf);
        if let Some(blocking) = draft_res
            .issues
            .iter()
            .find(|i| i.code != CODE_NODE_TYPE_NOT_EXECUTABLE)
        {
            let mut params = Map::new();
            params.insert("reason".to_owned(), json!(blocking.message));
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "runs_suggested_workflow_sanitize_failed",
                "suggestedWorkflow sanitize failed: {{reason}}",
                Some(params),
            ));
        }
        let inp = serde_json::from_str::<Value>(run.input_json.0.get())
            .ok()
            .and_then(|e| e.get("input").cloned());
        (wf, inp)
    } else {
        match resolve_lab_snapshot(pool, &ctx.org_id, &run).await {
            Ok(pair) => pair,
            Err(res) => return write_unversioned(res),
        }
    };

    let replay_run_id = match replay_run_as_validation(
        pool,
        &ctx.org_id,
        &parsed.source_run_id,
        &wf,
        trigger_input,
        &ctx.user_id,
        has_patch,
    )
    .await
    {
        Ok(id) => id,
        Err(ReplayLabError::SourceGone) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "runs_source_run_not_found",
                "Source run not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    write_audit(
        pool,
        &ctx,
        "replay_lab.started",
        Some("run"),
        Some(&parsed.source_run_id),
        &json!({ "replayRunId": replay_run_id, "hasPatch": has_patch }),
    )
    .await;
    write_unversioned(OpResult::ok(&json!({ "runId": replay_run_id })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayLabForkBody {
    #[serde(default)]
    source_run_id: String,
    #[serde(default)]
    fork_node_id: String,
    #[serde(default)]
    input_override: Option<Box<serde_json::value::RawValue>>,
}

pub async fn post_replay_lab_fork(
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
    if let Some(limited) = enforce_ai_rate_limit(&state, pool, &ctx.org_id).await {
        return write_unversioned(limited);
    }

    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "sourceRunId is required",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<ReplayLabForkBody>(&raw) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "sourceRunId is required",
            None,
        ));
    };
    if parsed.source_run_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "sourceRunId is required",
            None,
        ));
    }
    if parsed.fork_node_id.is_empty() {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "forkNodeId is required",
            None,
        ));
    }

    let mut override_val: Option<Value> = None;
    if let Some(ref ov) = parsed.input_override {
        let ov_bytes = ov.get().as_bytes();
        if !ov_bytes.is_empty() && ov_bytes != b"null" {
            if ov_bytes.len() > REPLAY_LAB_OVERRIDE_MAX_BYTES {
                let mut params = Map::new();
                params.insert("overrideBytes".to_owned(), json!(ov_bytes.len()));
                return write_unversioned(OpResult::error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "override_too_large",
                    "inputOverride exceeds 64 KiB cap ({{overrideBytes}} bytes)",
                    Some(params),
                ));
            }
            match serde_json::from_slice::<Value>(ov_bytes) {
                Ok(v) => override_val = Some(v),
                Err(_) => {
                    return write_unversioned(OpResult::error(
                        StatusCode::BAD_REQUEST,
                        "invalid_input",
                        "inputOverride must be valid JSON",
                        None,
                    ));
                }
            }
        }
    }

    let run = match lab_source(pool, &ctx.org_id, &parsed.source_run_id, "not_found").await {
        Ok(r) => r,
        Err(res) => return write_unversioned(res),
    };
    let (wf, trigger_input) = match resolve_lab_snapshot(pool, &ctx.org_id, &run).await {
        Ok(pair) => pair,
        Err(res) => return write_unversioned(res),
    };

    let (replay_run_id, pred_count) = match replay_run_as_validation_fork(
        pool,
        &ctx.org_id,
        &parsed.source_run_id,
        &wf,
        &parsed.fork_node_id,
        override_val.as_ref(),
        trigger_input,
        &ctx.user_id,
    )
    .await
    {
        Ok(pair) => pair,
        Err(ReplayLabError::SourceGone) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "not_found",
                "Source run not found",
                None,
            ));
        }
        Err(ReplayLabError::Unprocessable { code, message }) => {
            return write_unversioned(OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                code,
                message,
                None,
            ));
        }
        Err(ReplayLabError::Internal) => return write_unversioned(OpResult::internal_error()),
    };

    write_audit(
        pool,
        &ctx,
        "replay_lab.fork_started",
        Some("run"),
        Some(&parsed.source_run_id),
        &json!({
            "replayRunId": replay_run_id,
            "forkNodeId": parsed.fork_node_id,
            "predecessorCount": pred_count,
            "hasOverride": override_val.is_some(),
        }),
    )
    .await;
    write_unversioned(OpResult::ok(&json!({
        "runId": replay_run_id,
        "predecessorCount": pred_count,
    })))
}

/* --------------------- POST /auto-healing/{id}/decide & /scan ------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AutoHealDecideBody {
    accepted: Option<bool>,
    #[serde(default)]
    acknowledge_validation_risk: bool,
    #[serde(default)]
    confirm_changed_inputs: bool,
    #[serde(default)]
    confirm_unknown_items: bool,
    #[serde(default)]
    comment: String,
}

async fn patched_dead_letter_snapshot(
    pool: &PgPool,
    org_id: &str,
    dead_letter_id: &str,
    patch: &Map<String, Value>,
) -> Option<Value> {
    if patch.is_empty() {
        return None;
    }
    let row = db_rl::get_dead_letter(pool, org_id, dead_letter_id)
        .await
        .ok()
        .flatten()?;
    let wf_raw = row.workflow_json.0.get();
    if wf_raw.is_empty() || !wf_raw.contains("\"nodes\"") {
        return None;
    }
    let mut doc = serde_json::from_str::<Value>(wf_raw).ok()?;
    let nodes = doc.get_mut("nodes")?.as_array_mut()?;
    for raw_node in nodes {
        if raw_node.get("id").and_then(Value::as_str) != Some(row.node_id.as_str()) {
            continue;
        }
        let obj = raw_node.as_object_mut()?;
        let cfg_entry = obj
            .entry("config".to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !cfg_entry.is_object() {
            *cfg_entry = Value::Object(Map::new());
        }
        if let Some(cfg) = cfg_entry.as_object_mut() {
            for (k, v) in patch {
                cfg.insert(k.clone(), v.clone());
            }
        }
        return Some(doc);
    }
    None
}

pub async fn post_auto_healing_decide(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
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
        &req_id,
        AUTOHEAL_DECIDE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "autoheal_invalid_body",
            "invalid body",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<AutoHealDecideBody>(&raw) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "autoheal_invalid_body",
            "invalid body",
            None,
        ));
    };
    let Some(accepted) = parsed.accepted else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "autoheal_invalid_body",
            "invalid body",
            None,
        ));
    };
    if parsed.comment.len() > 2000 {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "autoheal_invalid_body",
            "invalid body",
            None,
        ));
    }

    let row = match db_rl::get_auto_healing_run(pool, &ctx.org_id, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "autoheal_not_found",
                "Not found",
                None,
            ));
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    if row.status != "validated" {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "autoheal_not_pending",
            "Auto-healing row is not pending a decision",
            None,
        ));
    }

    if !accepted {
        let declined = db_rl::decide_auto_healing_run(
            pool,
            &ctx.org_id,
            &row.id,
            "declined",
            &ctx.user_id,
            Some("manual_review"),
        )
        .await
        .unwrap_or(0);
        if declined == 0 {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "autoheal_already_resolved",
                "Auto-healing row was already resolved",
                None,
            ));
        }
        write_audit(
            pool,
            &ctx,
            "auto_healing.decline.manual",
            Some("auto_healing_run"),
            Some(&row.id),
            &json!({ "decisionActor": ctx.user_id }),
        )
        .await;
        return write_unversioned(OpResult::ok(&json!({ "ok": true, "accepted": false })));
    }

    let ev = row.validation_evidence_level.as_deref();
    if matches!(ev, None | Some("writes_skipped") | Some("static"))
        && !parsed.acknowledge_validation_risk
    {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "autoheal_validation_risk_ack_required",
            "Validation did not prove external writes; explicit acknowledgement is required",
            None,
        ));
    }

    let patch_map = row
        .proposed_patch_json
        .as_ref()
        .and_then(|raw| serde_json::from_str::<Value>(raw.0.get()).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let fixed =
        patched_dead_letter_snapshot(pool, &ctx.org_id, &row.dead_letter_id, &patch_map).await;
    let redrive_opts = RedriveOptions {
        fix_workflow_json: fixed.clone(),
        validation_run_id: row.validation_run_id.clone().unwrap_or_default(),
        requested_by: ctx.user_id.clone(),
        actor: approval_actor_id(&ctx),
        confirm_changed_inputs: parsed.confirm_changed_inputs,
        confirm_unknown_items: parsed.confirm_unknown_items,
        ..Default::default()
    };
    if fixed.is_some()
        && let Err(RedriveError::LoopConfirmation(confirm)) =
            check_loop_replay(pool, &ctx.org_id, &row.dead_letter_id, &redrive_opts).await
    {
        return write_unversioned(loop_replay_confirm_error(&confirm));
    }

    let updated =
        db_rl::decide_auto_healing_run(pool, &ctx.org_id, &row.id, "applied", &ctx.user_id, None)
            .await
            .unwrap_or(0);
    if updated == 0 {
        return write_unversioned(OpResult::error(
            StatusCode::CONFLICT,
            "autoheal_already_resolved",
            "Auto-healing row was already resolved",
            None,
        ));
    }

    let apply_error = if fixed.is_some() {
        match redrive_dead_letter_with_options(
            pool,
            state.master_keys.as_ref(),
            &ctx.org_id,
            &row.dead_letter_id,
            redrive_opts,
        )
        .await
        {
            Ok(()) => String::new(),
            Err(RedriveError::LoopConfirmation(c)) => c.message().to_owned(),
            Err(RedriveError::NotFound) => "dead letter not found".to_owned(),
            Err(RedriveError::Conflict(Some(msg))) => msg.to_owned(),
            Err(RedriveError::Conflict(None)) => "dead letter replay already claimed".to_owned(),
            Err(RedriveError::Internal) => "Internal error".to_owned(),
        }
    } else {
        "dead letter snapshot unavailable".to_owned()
    };

    write_audit(
        pool,
        &ctx,
        "auto_healing.apply.manual",
        Some("auto_healing_run"),
        Some(&row.id),
        &json!({ "decisionActor": ctx.user_id, "applyError": apply_error }),
    )
    .await;
    write_unversioned(OpResult::ok(&json!({
        "ok": apply_error.is_empty(),
        "accepted": true,
        "applyError": apply_error,
    })))
}

pub async fn post_auto_healing_scan(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUTOHEAL_SCAN_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let proposed = scan_org_for_healing(&state, pool, &ctx.org_id).await;
    write_audit(
        pool,
        &ctx,
        "auto_healing.scan.triggered",
        None,
        None,
        &json!({ "proposed": proposed }),
    )
    .await;
    write_unversioned(OpResult::ok(&json!({ "ok": true, "proposed": proposed })))
}

/* ---------------- POST /solution-packs/{id}/sample-run & inject-failure --- */

async fn decode_json_record(body: Body) -> Result<Map<String, Value>, OpResult> {
    let Ok(raw) = to_bytes(body, MAX_BODY_BYTES).await else {
        return Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        ));
    };
    let trimmed = raw.iter().position(|b| !b.is_ascii_whitespace());
    if trimmed.is_none() {
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&raw) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        )),
    }
}

pub async fn post_solution_pack_sample_run(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(pack_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PACKS_INSTALL_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Some(pack) = get_solution_pack(&pack_id) else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "pack_not_found",
            "Solution pack not found",
            None,
        ));
    };
    let record = match decode_json_record(body).await {
        Ok(r) => r,
        Err(res) => return write_unversioned(res),
    };
    let mut sample_payload_id = String::new();
    if let Some(raw_val) = record.get("samplePayloadId") {
        match raw_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => sample_payload_id = s.to_owned(),
            None => {
                return write_unversioned(OpResult::ok_status(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &json!({
                        "error": "invalid sample-run body",
                        "issues": [{
                            "path": ["samplePayloadId"],
                            "message": "Expected a non-empty string",
                        }]
                    }),
                ));
            }
        }
    }
    let sample = pack
        .sample_payloads
        .iter()
        .find(|s| sample_payload_id.is_empty() || s.id == sample_payload_id);
    let Some(sample) = sample else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "pack_missing_sample_payload",
            "No matching sample payload for this pack",
            None,
        ));
    };
    let Ok(wf_bytes) = serde_json::to_vec(&pack.workflow_json) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(wf) = parse_workflow(&wf_bytes) else {
        return write_unversioned(OpResult::internal_error());
    };
    let source = format!("pack:{}", pack.id);
    let Ok(run_id) = start_sandbox_run(
        pool,
        &ctx.org_id,
        &wf,
        Some(sample.input.clone()),
        &ctx.user_id,
        &source,
    )
    .await
    else {
        return write_unversioned(OpResult::internal_error());
    };
    write_audit(
        pool,
        &ctx,
        "solution_pack.sample_run_started",
        Some("solution_pack"),
        Some(&pack.id),
        &json!({
            "packId": pack.id,
            "samplePayloadId": sample.id,
            "runId": run_id,
        }),
    )
    .await;
    write_unversioned(OpResult::ok(&json!({
        "runId": run_id,
        "samplePayloadId": sample.id,
    })))
}

pub async fn post_solution_pack_inject_failure(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(pack_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, PACKS_INSTALL_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Some(pack) = get_solution_pack(&pack_id) else {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "pack_not_found",
            "Solution pack not found",
            None,
        ));
    };
    let record = match decode_json_record(body).await {
        Ok(r) => r,
        Err(res) => return write_unversioned(res),
    };
    let mut fixture_id = String::new();
    if let Some(raw_val) = record.get("fixtureId") {
        match raw_val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => fixture_id = s.to_owned(),
            None => {
                return write_unversioned(OpResult::ok_status(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    &json!({
                        "error": "invalid inject-failure body",
                        "issues": [{
                            "path": ["fixtureId"],
                            "message": "Expected a non-empty string",
                        }]
                    }),
                ));
            }
        }
    }
    let fixture = pack
        .failure_fixtures
        .iter()
        .find(|f| fixture_id.is_empty() || f.id == fixture_id);
    let Some(fixture) = fixture else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "pack_no_failure_fixture",
            "No matching failure fixture for this pack",
            None,
        ));
    };
    let Ok(wf_bytes) = serde_json::to_vec(&pack.workflow_json) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(mut wf) = parse_workflow(&wf_bytes) else {
        return write_unversioned(OpResult::internal_error());
    };

    let installed_wf_id = format!("{}-{}", wf.id, short_org_hash(&ctx.org_id, 8));
    match db_rl::get_latest_workflow_version_dag(pool, &ctx.org_id, &installed_wf_id).await {
        Ok(Some(latest)) => {
            let Ok(parsed_latest) = parse_workflow(latest.dag_json.0.get().as_bytes()) else {
                return write_unversioned(OpResult::internal_error());
            };
            wf = parsed_latest;
        }
        Ok(None) => {}
        Err(_) => return write_unversioned(OpResult::internal_error()),
    }

    let source = RecoveryDrillSource {
        kind: "solution_pack_drill".to_owned(),
        pack_id: pack.id.clone(),
        fixture_id: fixture.id.clone(),
        failure_mode: fixture.failure_mode.clone(),
        recovery_path: fixture.recovery_path.clone(),
    };
    let sample_input = pack.sample_payloads.first().map(|s| s.input.clone());

    let (run_id, dlq_id, evidence) = match fixture.recovery_path.as_str() {
        "runtime_failure" => {
            match run_runtime_failure_drill(
                pool,
                &ctx.org_id,
                &ctx.user_id,
                &wf,
                &fixture.failed_node_id,
                sample_input,
                &source,
            )
            .await
            {
                Ok((r, d, ev)) => (r, d, json!(ev)),
                Err(_) => return write_unversioned(OpResult::internal_error()),
            }
        }
        "stalled_node_reaper" => {
            match run_stalled_node_drill(
                pool,
                &ctx.org_id,
                &ctx.user_id,
                &wf,
                &fixture.failed_node_id,
                &source,
            )
            .await
            {
                Ok((r, d, ev)) => (r, d, json!(ev)),
                Err(_) => return write_unversioned(OpResult::internal_error()),
            }
        }
        _ => return write_unversioned(OpResult::internal_error()),
    };

    write_audit(
        pool,
        &ctx,
        "solution_pack.failure_injected",
        Some("solution_pack"),
        Some(&pack.id),
        &json!({
            "packId": pack.id,
            "fixtureId": fixture.id,
            "failureMode": fixture.failure_mode,
            "recoveryPath": fixture.recovery_path,
            "failedNodeId": fixture.failed_node_id,
            "runId": run_id,
            "deadLetterId": dlq_id,
            "evidence": evidence,
        }),
    )
    .await;
    write_unversioned(OpResult::ok(&json!({
        "runId": run_id,
        "deadLetterId": dlq_id,
        "fixtureId": fixture.id,
        "failureMode": fixture.failure_mode,
        "recoveryPath": fixture.recovery_path,
        "evidence": evidence,
    })))
}
