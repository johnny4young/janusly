use std::collections::HashSet;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Utc};
use janusly_core::ops_rollout::{
    InvestigationFacts, RECOVERY_QUALIFICATION_DATASET_VERSION, RecoveryFailureClass,
    RolloutEvidence, UpstreamReading, config_has_secret_template, evaluate_investigation,
    have_compatible_workflow_rollout_triggers, investigation_step_window, qualification_required,
    resolve_recovery_autonomy_profile, step_credentials, valid_rollout_bounds,
};
use janusly_core::orgconfig::{json_number, scrub_secret_shapes};
use janusly_core::rbac::Role;
use janusly_core::recovery_ops::{qualify_recovery_candidate, to_receipt_summary};
use janusly_core::signature::{SignatureContext, normalize_json};
use janusly_core::tools::sanitize_operator_reason;
use janusly_core::wire::{format_millis_utc, format_rfc3339_nano_local};
use janusly_core::workflow::{RecoveryContract, Workflow, parse_workflow};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::ops_rollout::{
    self as db_or, CreateRolloutOutcome, CreateRolloutParams, FinishRolloutOutcome,
    RecoveryCaseArtifactRow, RecoveryCaseDetailRow, RecoveryCaseTransitionRow,
    ValidatedRolloutPair, WorkflowRecoveryQualificationRow, WorkflowRolloutRow,
};
use janusly_db::recovery_ops as db_rops;
use janusly_db::runs as db_runs;
use janusly_db::system_ops as db_sys;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1 << 20;
const HISTORY_RUN_LIMIT: i32 = 200;
const SEMANTIC_RECOVERY_CASE_SOURCE: &str = "semantic_violation";

const ROLLOUT_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};
const ROLLOUT_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("workflows.write"),
};
const INVESTIGATION_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};
const RECOVERY_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("recovery.read"),
};

fn reason_params(reason: &str) -> Option<Map<String, Value>> {
    let mut m = Map::new();
    m.insert("reason".to_owned(), json!(reason));
    Some(m)
}

fn raw_or_null(raw: Option<&RawValue>) -> Value {
    raw.and_then(|r| serde_json::from_str::<Value>(r.get()).ok())
        .unwrap_or(Value::Null)
}

fn is_executable_node_type(node_type: &str) -> bool {
    matches!(
        node_type,
        "noop"
            | "transform"
            | "condition"
            | "http"
            | "wait_until"
            | "webhook"
            | "approval"
            | "human_form"
            | "tool"
            | "parallel_fork"
            | "join"
            | "loop"
            | "webhook_received"
            | "router"
            | "router_llm"
            | "ai"
            | "agent"
            | "multi_agent"
            | "mcp_tool"
            | "pagerduty_incident"
            | "email_received"
            | "file_dropped"
            | "mcp_server_event"
            | "subworkflow"
            | "schedule"
    )
}

/* ----------------------------- Rollouts ----------------------------------- */

fn rollout_view(row: &WorkflowRolloutRow) -> Value {
    json!({
        "id": row.id,
        "workflowId": row.workflow_id,
        "baselineVersionId": row.baseline_version_id,
        "canaryVersionId": row.canary_version_id,
        "trafficPercent": row.traffic_percent,
        "minimumSampleSize": row.minimum_sample_size,
        "minimumSuccessRatePercent": row.minimum_success_rate_percent,
        "status": row.status,
        "baselineSucceeded": row.baseline_succeeded,
        "baselineFailed": row.baseline_failed,
        "canarySucceeded": row.canary_succeeded,
        "canaryFailed": row.canary_failed,
        "rolledBackReason": row.rolled_back_reason,
        "decisionReason": row.decision_reason,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
        "endedAt": row.ended_at.map(format_millis_utc),
        "lastOutcomeAt": row.last_outcome_at.map(format_millis_utc),
    })
}

fn qualification_view(row: &WorkflowRecoveryQualificationRow) -> Value {
    json!({
        "id": row.id,
        "workflowId": row.workflow_id,
        "baselineVersionId": row.baseline_version_id,
        "candidateVersionId": row.candidate_version_id,
        "datasetVersion": row.dataset_version,
        "datasetDigest": row.dataset_digest,
        "mode": row.mode,
        "status": row.status,
        "summary": serde_json::from_str::<Value>(row.summary_json.0.get()).unwrap_or(Value::Null),
        "createdAt": format_rfc3339_nano_local(row.created_at),
    })
}

async fn get_rollout_core(pool: &PgPool, ctx: &AuthContext, workflow_id: &str) -> OpResult {
    let _ = db_or::repair_workflow_rollout_outcomes(pool, 100, || Uuid::new_v4().to_string()).await;
    match db_or::get_latest_workflow_rollout_row(pool, &ctx.org_id, workflow_id).await {
        Ok(None) => OpResult::ok(&json!({ "rollout": Value::Null })),
        Ok(Some(row)) => OpResult::ok(&json!({ "rollout": rollout_view(&row) })),
        Err(_) => OpResult::internal_error(),
    }
}

pub async fn get_rollout_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(get_rollout_core(pool, &ctx, &workflow_id).await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRolloutBody {
    #[serde(default)]
    baseline_version_id: String,
    #[serde(default)]
    canary_version_id: String,
    #[serde(default)]
    traffic_percent: i32,
    #[serde(default)]
    minimum_sample_size: i32,
    #[serde(default)]
    minimum_success_rate_percent: i32,
}

async fn create_rollout_core(
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_rollout_invalid",
            "Workflow rollout settings are invalid",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<CreateRolloutBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_rollout_invalid",
            "Workflow rollout settings are invalid",
            None,
        );
    };
    if parsed.baseline_version_id.is_empty() || parsed.canary_version_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_rollout_invalid",
            "Workflow rollout settings are invalid",
            None,
        );
    }
    if !valid_rollout_bounds(
        parsed.traffic_percent,
        parsed.minimum_sample_size,
        parsed.minimum_success_rate_percent,
    ) || parsed.baseline_version_id == parsed.canary_version_id
    {
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_rollout_invalid",
            "Workflow versions are not eligible for a rollout",
            reason_params("invalid_versions"),
        );
    }

    let rollout_id = Uuid::new_v4().to_string();
    let outcome = match db_or::create_workflow_rollout(
        pool,
        CreateRolloutParams {
            id: &rollout_id,
            org_id: &ctx.org_id,
            workflow_id,
            baseline_version_id: &parsed.baseline_version_id,
            canary_version_id: &parsed.canary_version_id,
            traffic_percent: parsed.traffic_percent,
            minimum_sample_size: parsed.minimum_sample_size,
            minimum_success_rate_percent: parsed.minimum_success_rate_percent,
            created_by: &ctx.user_id,
            dataset_version: RECOVERY_QUALIFICATION_DATASET_VERSION,
        },
        |baseline_dag, canary_dag| {
            let baseline_wf = parse_workflow(baseline_dag.as_bytes()).ok()?;
            let canary_wf = parse_workflow(canary_dag.as_bytes()).ok()?;
            Some(ValidatedRolloutPair {
                compatible_triggers: have_compatible_workflow_rollout_triggers(
                    &baseline_wf,
                    &canary_wf,
                ),
                needs_qualification: qualification_required(&baseline_wf, &canary_wf),
            })
        },
    )
    .await
    {
        Ok(o) => o,
        Err(_) => return OpResult::internal_error(),
    };

    let rollout = match outcome {
        CreateRolloutOutcome::Created(r) => r,
        CreateRolloutOutcome::NotFound => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            );
        }
        CreateRolloutOutcome::ActiveExists => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_rollout_active",
                "This workflow already has an active rollout",
                None,
            );
        }
        CreateRolloutOutcome::QualificationRequired => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "workflow_recovery_qualification_required",
                "Pass the semantic outcome dataset comparison before starting this rollout",
                None,
            );
        }
        CreateRolloutOutcome::InvalidVersions => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_rollout_invalid",
                "Workflow versions are not eligible for a rollout",
                reason_params("invalid_versions"),
            );
        }
        CreateRolloutOutcome::CanaryNotLatest => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_rollout_invalid",
                "Workflow versions are not eligible for a rollout",
                reason_params("canary_not_latest"),
            );
        }
        CreateRolloutOutcome::IncompatibleTriggers => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflow_rollout_invalid",
                "Workflow versions are not eligible for a rollout",
                reason_params("incompatible_triggers"),
            );
        }
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "workflowId": workflow_id,
        "baselineVersionId": rollout.baseline_version_id,
        "canaryVersionId": rollout.canary_version_id,
        "trafficPercent": rollout.traffic_percent,
        "minimumSampleSize": rollout.minimum_sample_size,
        "minimumSuccessRatePercent": rollout.minimum_success_rate_percent,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.rollout.started",
            target_type: Some("workflow_rollout"),
            target_id: Some(&rollout.id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&json!({ "rollout": rollout_view(&rollout) }))
}

pub async fn create_rollout_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(create_rollout_core(pool, &ctx, &workflow_id, body).await)
}

pub async fn create_rollout_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_WRITE_GATE,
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
        create_rollout_core(pool, &ctx, &workflow_id, body).await,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DecideRolloutBody {
    #[serde(default)]
    reason: String,
    #[serde(default)]
    force: bool,
}

async fn decide_rollout_core(
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
    rollout_id: &str,
    decision: &str,
    body: Body,
) -> OpResult {
    if decision != "promote" && decision != "rollback" {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_rollout_invalid",
            "Workflow rollout path is invalid",
            None,
        );
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_rollout_invalid",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<DecideRolloutBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_rollout_invalid",
            "Invalid request body",
            None,
        );
    };
    if decision == "promote" && parsed.force && parsed.reason.trim().is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "rollout_reason_required",
            "A reason is required to force-promote a canary",
            None,
        );
    }
    let sanitized = sanitize_operator_reason(&parsed.reason);
    if decision == "promote" && parsed.force && sanitized.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "rollout_reason_required",
            "A reason is required to force-promote a canary",
            None,
        );
    }

    if decision == "promote"
        && !parsed.force
        && db_or::repair_workflow_rollout_outcomes_for_rollout(
            pool,
            &ctx.org_id,
            workflow_id,
            rollout_id,
            || Uuid::new_v4().to_string(),
        )
        .await
        .is_err()
    {
        return OpResult::internal_error();
    }

    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_id = Uuid::new_v4().to_string();
    let forced = parsed.force;
    let outcome = match db_or::finish_workflow_rollout_tx(
        pool,
        &ctx.org_id,
        workflow_id,
        rollout_id,
        decision,
        &sanitized,
        forced,
        actor,
        &audit_id,
        |updated| {
            let ev = RolloutEvidence::evaluate(
                updated.canary_succeeded,
                updated.canary_failed,
                updated.minimum_sample_size,
                updated.minimum_success_rate_percent,
            );
            if decision == "promote" {
                (
                    "workflow.rollout.promoted",
                    json!({
                        "workflowId": updated.workflow_id,
                        "baselineVersionId": updated.baseline_version_id,
                        "canaryVersionId": updated.canary_version_id,
                        "reason": updated.decision_reason,
                        "forced": forced,
                        "gateBypassed": forced && !ev.sufficient(),
                        "sampleSize": ev.sample_size,
                        "minimumSampleSize": ev.minimum_sample_size,
                        "successRatePercent": ev.success_rate_percent.map(json_number),
                        "minimumSuccessRatePercent": ev.minimum_success_rate_percent,
                    }),
                )
            } else {
                (
                    "workflow.rollout.rolled_back",
                    json!({
                        "workflowId": updated.workflow_id,
                        "baselineVersionId": updated.baseline_version_id,
                        "canaryVersionId": updated.canary_version_id,
                        "reason": updated.decision_reason,
                    }),
                )
            }
        },
    )
    .await
    {
        Ok(o) => o,
        Err(_) => return OpResult::internal_error(),
    };

    match outcome {
        FinishRolloutOutcome::NotFound => OpResult::error(
            StatusCode::NOT_FOUND,
            "workflow_rollout_not_found",
            "Workflow rollout not found",
            None,
        ),
        FinishRolloutOutcome::Inactive => OpResult::error(
            StatusCode::CONFLICT,
            "workflow_rollout_not_active",
            "Workflow rollout is no longer active",
            None,
        ),
        FinishRolloutOutcome::InsufficientEvidence(row) => {
            let ev = RolloutEvidence::evaluate(
                row.canary_succeeded,
                row.canary_failed,
                row.minimum_sample_size,
                row.minimum_success_rate_percent,
            );
            let msg = match ev.success_rate_percent {
                Some(rate) => format!(
                    "Canary evidence is below the promotion threshold ({}/{} outcomes, {:.1}% vs >= {}% required)",
                    ev.sample_size, ev.minimum_sample_size, rate, ev.minimum_success_rate_percent
                ),
                None => format!(
                    "Canary evidence is below the promotion threshold ({}/{} outcomes, >= {}% required)",
                    ev.sample_size, ev.minimum_sample_size, ev.minimum_success_rate_percent
                ),
            };
            let mut params = Map::new();
            params.insert("sampleSize".to_owned(), json!(ev.sample_size));
            params.insert(
                "minimumSampleSize".to_owned(),
                json!(ev.minimum_sample_size),
            );
            params.insert(
                "successRatePercent".to_owned(),
                ev.success_rate_percent
                    .map(json_number)
                    .unwrap_or(Value::Null),
            );
            params.insert(
                "minimumSuccessRatePercent".to_owned(),
                json!(ev.minimum_success_rate_percent),
            );
            OpResult::error(
                StatusCode::CONFLICT,
                "rollout_evidence_insufficient",
                msg,
                Some(params),
            )
        }
        FinishRolloutOutcome::Updated(row) => {
            OpResult::ok(&json!({ "rollout": rollout_view(&row) }))
        }
    }
}

pub async fn decide_rollout_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path((workflow_id, rollout_id, decision)): Path<(String, String, String)>,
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
        ROLLOUT_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(
        decide_rollout_core(pool, &ctx, &workflow_id, &rollout_id, &decision, body).await,
    )
}

pub async fn decide_rollout_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path((workflow_id, rollout_id, decision)): Path<(String, String, String)>,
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
        ROLLOUT_WRITE_GATE,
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
        decide_rollout_core(pool, &ctx, &workflow_id, &rollout_id, &decision, body).await,
    )
}

/* --------------------- Qualification Read --------------------------------- */

async fn get_qualification_core(
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
    uri: &Uri,
) -> OpResult {
    let pairs = query_pairs(uri);
    let baseline_id = query_first(&pairs, "baselineVersionId").unwrap_or("");
    let candidate_id = query_first(&pairs, "candidateVersionId").unwrap_or("");
    if baseline_id.is_empty() || candidate_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_recovery_qualification_invalid",
            "Recovery qualification version pair is invalid",
            None,
        );
    }

    match db_sys::workflow_exists(pool, &ctx.org_id, workflow_id).await {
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

    let Ok(versions) =
        db_or::list_workflow_versions_for_rollout(pool, &ctx.org_id, workflow_id).await
    else {
        return OpResult::internal_error();
    };
    let baseline = versions.iter().find(|v| v.id == baseline_id);
    let candidate = versions.iter().find(|v| v.id == candidate_id);
    let invalid_pair = || {
        OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_recovery_qualification_invalid",
            "Workflow versions are not eligible for qualification",
            reason_params("invalid_versions"),
        )
    };
    let (Some(baseline), Some(candidate)) = (baseline, candidate) else {
        return invalid_pair();
    };
    if baseline.version >= candidate.version {
        return invalid_pair();
    }
    let (Ok(baseline_wf), Ok(candidate_wf)) = (
        parse_workflow(baseline.dag_json.0.get().as_bytes()),
        parse_workflow(candidate.dag_json.0.get().as_bytes()),
    ) else {
        return invalid_pair();
    };

    if !qualification_required(&baseline_wf, &candidate_wf) {
        return OpResult::ok(&json!({ "required": false, "qualification": Value::Null }));
    }

    match db_or::find_workflow_recovery_qualification(
        pool,
        &ctx.org_id,
        workflow_id,
        baseline_id,
        candidate_id,
        RECOVERY_QUALIFICATION_DATASET_VERSION,
    )
    .await
    {
        Ok(None) => OpResult::ok(&json!({ "required": true, "qualification": Value::Null })),
        Ok(Some(row)) => OpResult::ok(&json!({
            "required": true,
            "qualification": qualification_view(&row),
        })),
        Err(_) => OpResult::internal_error(),
    }
}

pub async fn get_qualification_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(get_qualification_core(pool, &ctx, &workflow_id, &uri).await)
}

pub async fn get_qualification_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_READ_GATE,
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
        get_qualification_core(pool, &ctx, &workflow_id, &uri).await,
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordQualificationBody {
    #[serde(default)]
    baseline_version_id: String,
    #[serde(default)]
    candidate_version_id: String,
}

async fn resolve_qualification_versions(
    pool: &PgPool,
    org_id: &str,
    workflow_id: &str,
    baseline_id: &str,
    candidate_id: &str,
) -> Result<(Workflow, Workflow), OpResult> {
    match db_sys::workflow_exists(pool, org_id, workflow_id).await {
        Ok(true) => {}
        Ok(false) => {
            return Err(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                "Workflow not found",
                None,
            ));
        }
        Err(_) => return Err(OpResult::internal_error()),
    }
    let Ok(versions) = db_or::list_workflow_versions_for_rollout(pool, org_id, workflow_id).await
    else {
        return Err(OpResult::internal_error());
    };
    let invalid_pair = || {
        OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_recovery_qualification_invalid",
            "Workflow versions are not eligible for qualification",
            reason_params("invalid_versions"),
        )
    };
    let baseline = versions.iter().find(|v| v.id == baseline_id);
    let candidate = versions.iter().find(|v| v.id == candidate_id);
    let (Some(baseline), Some(candidate)) = (baseline, candidate) else {
        return Err(invalid_pair());
    };
    if baseline.version >= candidate.version {
        return Err(invalid_pair());
    }
    let (Ok(baseline_wf), Ok(candidate_wf)) = (
        parse_workflow(baseline.dag_json.0.get().as_bytes()),
        parse_workflow(candidate.dag_json.0.get().as_bytes()),
    ) else {
        return Err(invalid_pair());
    };
    Ok((baseline_wf, candidate_wf))
}

async fn record_qualification_core(
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
    body: Body,
) -> OpResult {
    let invalid = || {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflow_recovery_qualification_invalid",
            "Recovery qualification version pair is invalid",
            None,
        )
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return invalid();
    };
    let Ok(parsed) = serde_json::from_slice::<RecordQualificationBody>(&bytes) else {
        return invalid();
    };
    if parsed.baseline_version_id.is_empty() || parsed.candidate_version_id.is_empty() {
        return invalid();
    }
    let (baseline_wf, candidate_wf) = match resolve_qualification_versions(
        pool,
        &ctx.org_id,
        workflow_id,
        &parsed.baseline_version_id,
        &parsed.candidate_version_id,
    )
    .await
    {
        Ok(pair) => pair,
        Err(err) => return err,
    };

    let summary = qualify_recovery_candidate(&baseline_wf, &candidate_wf);
    if summary.status == "not_required" {
        return OpResult::ok(&json!({
            "required": false,
            "qualification": Value::Null,
            "summary": summary,
        }));
    }
    let receipt = to_receipt_summary(summary.clone());
    let Ok(receipt_json) = serde_json::to_string(&receipt) else {
        return OpResult::internal_error();
    };
    let qual_id = Uuid::new_v4().to_string();
    let Ok(row) = db_rops::upsert_workflow_recovery_qualification(
        pool,
        &qual_id,
        &ctx.org_id,
        workflow_id,
        &parsed.baseline_version_id,
        &parsed.candidate_version_id,
        summary.dataset_version,
        &summary.dataset_digest,
        summary.mode,
        summary.status,
        &receipt_json,
        &ctx.user_id,
    )
    .await
    else {
        return OpResult::internal_error();
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let meta = json!({
        "workflowId": workflow_id,
        "baselineVersionId": parsed.baseline_version_id,
        "candidateVersionId": parsed.candidate_version_id,
        "datasetVersion": summary.dataset_version,
        "datasetDigest": summary.dataset_digest,
        "mode": summary.mode,
        "status": summary.status,
        "candidateAssertionCount": summary.candidate_assertion_count,
        "failedCandidateAssertions": summary.failed_candidate_assertions,
        "regressionCount": summary.regression_count,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "workflow.recovery_qualification.recorded",
            target_type: Some("workflow_recovery_qualification"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await;

    OpResult::ok(&json!({
        "required": true,
        "qualification": qualification_view(&row),
    }))
}

pub async fn record_qualification_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(record_qualification_core(pool, &ctx, &workflow_id, body).await)
}

pub async fn record_qualification_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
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
        &request_id.0,
        ROLLOUT_WRITE_GATE,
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
        record_qualification_core(pool, &ctx, &workflow_id, body).await,
    )
}

/* --------------------- Run Investigation ---------------------------------- */

#[derive(Deserialize)]
struct RunInputWorkflowEnvelope {
    workflow: Option<Box<RawValue>>,
}

fn snapshot_workflow(input_json: Option<&RawValue>) -> Option<Workflow> {
    let raw = input_json?;
    let env: RunInputWorkflowEnvelope = serde_json::from_str(raw.get()).ok()?;
    let wf_raw = env.workflow?;
    parse_workflow(wf_raw.get().as_bytes()).ok()
}

fn earlier(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> bool {
    match (left, right) {
        (Some(_), None) => true,
        (Some(l), Some(r)) => l < r,
        _ => false,
    }
}

pub(crate) async fn resolve_effective_permissions(
    state: &AppState,
    ctx: &AuthContext,
) -> Result<HashSet<String>, OpResult> {
    let Some(resolver) = state.auth.as_ref() else {
        return Err(OpResult::internal_error());
    };
    let resolved = resolver
        .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
        .await
        .map_err(|_| OpResult::internal_error())?;
    resolver
        .effective_permissions(&ctx.org_id, resolved.as_ref())
        .await
        .map_err(|_| OpResult::internal_error())
}

pub async fn get_run_investigation_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(run_id): Path<String>,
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
        INVESTIGATION_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    let permissions = match resolve_effective_permissions(&state, &ctx).await {
        Ok(p) => p,
        Err(err) => return write_versioned(&request_id.0, err),
    };
    write_versioned(
        &request_id.0,
        run_investigation_core(pool, &ctx.org_id, &run_id, &permissions).await,
    )
}

async fn run_investigation_core(
    pool: &PgPool,
    org_id: &str,
    run_id: &str,
    permissions: &HashSet<String>,
) -> OpResult {
    let now = Utc::now();
    let run = match db_or::get_run_investigation_context(pool, org_id, run_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "investigation_run_not_found",
                "Run not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };
    let Ok(nodes) = db_runs::list_run_nodes_for_org(pool, run_id, org_id).await else {
        return OpResult::internal_error();
    };

    let mut failed: Option<&db_runs::RunNodeRow> = None;
    for node in &nodes {
        if node.status == "failed"
            && (failed.is_none() || earlier(node.finished_at, failed.and_then(|f| f.finished_at)))
        {
            failed = Some(node);
        }
    }
    let Some(failed) = failed else {
        return OpResult::error(
            StatusCode::CONFLICT,
            "investigation_no_failed_step",
            "Run has no failed step",
            None,
        );
    };

    let failed_at = failed.finished_at.or(run.created_at).unwrap_or(now);
    let failed_error_str = failed
        .error_json
        .as_ref()
        .map(|j| j.0.get())
        .filter(|s| !s.is_empty());
    let has_error = failed_error_str.is_some_and(|s| s != "null");

    let workflow = snapshot_workflow(run.input_json.as_ref().map(|j| j.0.as_ref()));
    let mut workflow_name = String::new();
    let mut node_type = String::new();
    let mut tool_name = String::new();
    let mut credential_names: Vec<String> = Vec::new();
    let mut credentials_complete = false;
    let mut uses_credential = false;
    let mut outside_version = false;

    if let Some(ref wf) = workflow {
        workflow_name = scrub_secret_shapes(&wf.name);
        let uses = step_credentials(wf);
        for node in &wf.nodes {
            let empty_use = Default::default();
            let u = uses.get(&node.id).unwrap_or(&empty_use);
            let templated = config_has_secret_template(&node.config);
            if !u.complete || !u.names.is_empty() || templated {
                outside_version = true;
            }
            if node.id == failed.node_id {
                node_type = node.node_type.clone();
                tool_name = node
                    .config
                    .get("tool")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                credential_names = u.names.clone();
                credentials_complete = u.complete;
                uses_credential = !u.names.is_empty() || templated;
            }
        }
    } else {
        outside_version = true;
    }

    let sig_ctx = SignatureContext {
        node_id: &failed.node_id,
        node_type: &node_type,
        tool_name: &tool_name,
    };
    let result = normalize_json(failed_error_str, sig_ctx.clone());

    let mut expired_credential = String::new();
    let mut expired_at: Option<DateTime<Utc>> = None;
    if !credential_names.is_empty() && permissions.contains("credentials.read") {
        let Ok(rows) = db_or::list_credential_expiries(pool, org_id, &credential_names).await
        else {
            return OpResult::internal_error();
        };
        for row in rows {
            if let Some(exp) = row.expires_at
                && exp <= failed_at
                && earlier(Some(exp), expired_at)
            {
                expired_credential = scrub_secret_shapes(&row.name);
                expired_at = Some(exp);
            }
        }
    }

    let mut same_version_success = String::new();
    let mut older_success = String::new();
    let mut older_version = 0_i32;
    if !run.workflow_id.is_empty() && run.version > 0 {
        let Ok(successes) = db_or::list_recent_workflow_successes(
            pool,
            org_id,
            &run.workflow_id,
            run.created_at,
            HISTORY_RUN_LIMIT,
        )
        .await
        else {
            return OpResult::internal_error();
        };
        for s in successes {
            if s.workflow_version_id == run.workflow_version_id {
                same_version_success = s.id;
                break;
            }
            if older_success.is_empty() && s.version > 0 && s.version < run.version {
                older_success = s.id;
                older_version = s.version;
            }
        }
    }

    let mut step_runs = 0usize;
    let mut step_same_failures = 0usize;
    if !run.workflow_id.is_empty() && result.category == "network_timeout" {
        let since = failed_at - investigation_step_window();
        let until = match run.created_at {
            Some(c) if c > failed_at => c,
            _ => failed_at,
        };
        let Ok(outcomes) = db_or::list_recent_step_outcomes(
            pool,
            org_id,
            &run.workflow_id,
            &failed.node_id,
            since,
            until,
            HISTORY_RUN_LIMIT,
        )
        .await
        else {
            return OpResult::internal_error();
        };
        step_runs = outcomes.len();
        for o in outcomes {
            if o.status == "failed" {
                let err_str = o
                    .error_json
                    .as_ref()
                    .map(|j| j.0.get())
                    .filter(|s| !s.is_empty());
                if normalize_json(err_str, sig_ctx.clone()).signature == result.signature {
                    step_same_failures += 1;
                }
            }
        }
    }

    let upstream_visible = permissions.contains("upstream.read");
    let upstream_tags: Vec<String> =
        serde_json::from_str(run.upstream_tags.0.get()).unwrap_or_default();
    let mut upstream = Vec::new();
    if upstream_visible && !upstream_tags.is_empty() {
        let Ok(rows) = db_or::list_watched_upstream_readings(pool, org_id, &upstream_tags).await
        else {
            return OpResult::internal_error();
        };
        for row in rows {
            upstream.push(UpstreamReading {
                name: row.name,
                successful: row.last_status.is_some() && row.last_error_reason.is_none(),
                degraded: row.last_degraded,
                checked_at: row.last_checked_at,
                interval_secs: i64::from(row.check_interval_seconds),
            });
        }
    }

    let mut dead_letter_id = String::new();
    if permissions.contains("dlq.read") {
        match db_or::find_open_dead_letter_for_node(pool, org_id, run_id, &failed.node_id).await {
            Ok(Some(id)) => dead_letter_id = id,
            Ok(None) => {}
            Err(_) => return OpResult::internal_error(),
        }
    }

    let can_fix = permissions.contains("ai.write")
        && permissions.contains("recovery.write")
        && permissions.contains("workflows.write")
        && permissions.contains("dlq.replay")
        && permissions.contains("runs.start");

    let facts = InvestigationFacts {
        run_id: run_id.to_owned(),
        node_id: failed.node_id.clone(),
        workflow_name,
        result,
        has_error,
        uses_credential,
        credentials_complete,
        expired_credential,
        expired_at,
        failed_at,
        now,
        version: run.version,
        same_version_success,
        older_success,
        older_version,
        outside_version,
        upstream_visible,
        upstream_tags,
        upstream,
        step_runs,
        step_same_failures,
        dead_letter_id,
        can_fix,
    };
    let inv = evaluate_investigation(&facts);
    OpResult::ok(&inv)
}

/* --------------------- Recovery Case Detail ------------------------------- */

pub(crate) fn recovery_case_detail_view(row: &RecoveryCaseDetailRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "runId": row.run_id,
        "workflowId": row.workflow_id,
        "workflowVersionId": row.workflow_version_id,
        "source": row.source,
        "detectorId": row.detector_id,
        "sourceNodeId": row.source_node_id,
        "detectorKind": row.detector_kind,
        "action": row.action,
        "message": row.message,
        "detailsJson": raw_or_null(row.details_json.as_ref().map(|j| j.0.as_ref())),
        "state": row.state,
        "revision": row.revision,
        "createdBy": row.created_by,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
        "resolvedAt": row.resolved_at.map(format_rfc3339_nano_local),
    })
}

fn recovery_transition_view(row: &RecoveryCaseTransitionRow) -> Value {
    json!({
        "id": row.id,
        "orgId": row.org_id,
        "caseId": row.case_id,
        "fromState": row.from_state,
        "toState": row.to_state,
        "actorKind": row.actor_kind,
        "actorId": row.actor_id,
        "evidenceJson": raw_or_null(row.evidence_json.as_ref().map(|j| j.0.as_ref())),
        "reason": row.reason,
        "occurredAt": format_rfc3339_nano_local(row.occurred_at),
    })
}

pub(crate) fn recovery_artifact_view(row: &RecoveryCaseArtifactRow) -> Value {
    json!({
        "id": row.id,
        "caseId": row.case_id,
        "kind": row.kind,
        "payload": raw_or_null(row.payload_json.as_ref().map(|j| j.0.as_ref())),
        "sha256": row.payload_sha256,
        "actorKind": row.actor_kind,
        "actorId": row.actor_id,
        "createdAt": format_rfc3339_nano_local(row.created_at),
    })
}

fn parse_run_workflow_contract(
    input_json: Option<&RawValue>,
) -> Result<Option<RecoveryContract>, ()> {
    let raw = input_json.ok_or(())?;
    let env: RunInputWorkflowEnvelope = serde_json::from_str(raw.get()).map_err(|_| ())?;
    let wf_raw = env.workflow.ok_or(())?;
    let wf = parse_workflow(wf_raw.get().as_bytes()).map_err(|_| ())?;
    if wf
        .nodes
        .iter()
        .any(|n| !is_executable_node_type(&n.node_type))
    {
        return Err(());
    }
    Ok(wf.recovery.and_then(|r| r.contract))
}

async fn recovery_case_detail_core(pool: &PgPool, org_id: &str, case_id: &str) -> OpResult {
    if case_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid recovery case id",
            None,
        );
    }
    let item = match db_or::get_recovery_case(pool, org_id, case_id).await {
        Ok(Some(row)) if row.source == SEMANTIC_RECOVERY_CASE_SOURCE => row,
        Ok(_) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "recovery_case_not_found",
                "Recovery case not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let contract = match db_runs::get_run(pool, &item.run_id, org_id).await {
        Ok(Some(run)) => {
            match parse_run_workflow_contract(run.input_json.as_ref().map(|j| j.0.as_ref())) {
                Ok(c) => c,
                Err(()) => return OpResult::internal_error(),
            }
        }
        Ok(None) => None,
        Err(_) => return OpResult::internal_error(),
    };

    let Ok(transition_rows) = db_or::list_recovery_case_transitions(pool, org_id, case_id).await
    else {
        return OpResult::internal_error();
    };
    let Ok(artifact_rows) = db_or::list_recovery_case_artifacts(pool, org_id, case_id).await else {
        return OpResult::internal_error();
    };
    let active_approval = match db_or::find_active_recovery_approval_grant_for_case(
        pool,
        org_id,
        case_id,
        item.revision,
        Utc::now(),
    )
    .await
    {
        Ok(Some(grant)) => json!({
            "candidateArtifactId": grant.candidate_artifact_id,
            "validationArtifactId": grant.validation_artifact_id,
            "caseRevision": grant.case_revision,
            "expiresAt": format_rfc3339_nano_local(grant.expires_at),
        }),
        Ok(None) => Value::Null,
        Err(_) => return OpResult::internal_error(),
    };

    let transitions: Vec<Value> = transition_rows
        .iter()
        .map(recovery_transition_view)
        .collect();
    let artifacts: Vec<Value> = artifact_rows.iter().map(recovery_artifact_view).collect();
    let autonomy = resolve_recovery_autonomy_profile(
        contract.as_ref(),
        RecoveryFailureClass::Semantic {
            detector_id: &item.detector_id,
        },
    );

    OpResult::ok(&json!({
        "case": recovery_case_detail_view(&item),
        "transitions": transitions,
        "artifacts": artifacts,
        "autonomy": autonomy,
        "activeApproval": active_approval,
    }))
}

pub async fn get_recovery_case_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_READ_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(recovery_case_detail_core(pool, &ctx.org_id, &case_id).await)
}

pub async fn get_recovery_case_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_READ_GATE,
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
        recovery_case_detail_core(pool, &ctx.org_id, &case_id).await,
    )
}
