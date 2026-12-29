use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::header::ACCEPT_LANGUAGE;
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_core::wire::format_rfc3339_nano_go_local;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::authenticate_and_gate;
use crate::routes::ops_rollout::{
    recovery_artifact_view, recovery_case_detail_view, resolve_effective_permissions,
};
use crate::semantic_recovery_engine::{
    approve_recovery_candidate, create_recovery_candidates, diagnose_recovery_case,
    optional_recovery_diagnosis_enrichment, resolve_semantic_outcome_case,
    validate_recovery_case_candidate, ManualReplacementInput, SemanticRecoveryError,
};
use crate::{AppState, RequestId};

const GOVERNED_RECOVERY_BODY_MAX_BYTES: usize = 128_000;

const RECOVERY_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.write"),
};

fn invalid_recovery_request() -> OpResult {
    OpResult::error(
        StatusCode::BAD_REQUEST,
        "recovery_invalid_request",
        "Invalid recovery request",
        None,
    )
}

fn map_recovery_error(err: SemanticRecoveryError) -> OpResult {
    match err {
        SemanticRecoveryError::NotFound => OpResult::error(
            StatusCode::NOT_FOUND,
            "recovery_case_not_found",
            "Recovery case not found",
            None,
        ),
        SemanticRecoveryError::Conflict | SemanticRecoveryError::ReceiptGone => OpResult::error(
            StatusCode::CONFLICT,
            "recovery_case_conflict",
            "The recovery case changed or its approval is no longer valid",
            None,
        ),
        SemanticRecoveryError::ArtifactTooLarge => OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "recovery_artifact_too_large",
            "Recovery evidence exceeds the 64 KB artifact limit",
            None,
        ),
        SemanticRecoveryError::InputInvalid => invalid_recovery_request(),
        SemanticRecoveryError::HumanApprovalRequired => OpResult::error(
            StatusCode::FORBIDDEN,
            "recovery_human_approval_required",
            "Recovery approval requires a human-authenticated session",
            None,
        ),
        SemanticRecoveryError::SelfApproval => OpResult::error(
            StatusCode::FORBIDDEN,
            "recovery_self_approval",
            "Another member must approve a fix your agent prepared",
            None,
        ),
        SemanticRecoveryError::PolicyBlocked(_) => OpResult::error(
            StatusCode::FORBIDDEN,
            "recovery_policy_blocked",
            "The workflow recovery contract does not permit this action",
            None,
        ),
        SemanticRecoveryError::OutputInvalid { reason, violations } => {
            let mut params = Map::new();
            params.insert("reason".to_owned(), json!(reason));
            params.insert(
                "violations".to_owned(),
                serde_json::to_value(violations).unwrap_or(Value::Null),
            );
            OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "recovery_candidate_invalid",
                "The replacement output does not satisfy the business outcome contract",
                Some(params),
            )
        }
        SemanticRecoveryError::Internal => OpResult::internal_error(),
    }
}

fn locale_from_headers(headers: &HeaderMap) -> &'static str {
    let header = headers
        .get(ACCEPT_LANGUAGE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    for entry in header.split(',') {
        let mut tag = entry.trim();
        if let Some((before_semi, _)) = tag.split_once(';') {
            tag = before_semi.trim();
        }
        if tag.is_empty() {
            continue;
        }
        let lower = tag.to_ascii_lowercase();
        let base = lower.split('-').next().unwrap_or("");
        if base == "es" {
            return "es";
        }
        if base == "en" {
            return "en";
        }
    }
    "en"
}

async fn decode_governed_body<T: for<'de> Deserialize<'de>>(body: Body) -> Result<T, ()> {
    let bytes = to_bytes(body, GOVERNED_RECOVERY_BODY_MAX_BYTES)
        .await
        .map_err(|_| ())?;
    serde_json::from_slice::<T>(&bytes).map_err(|_| ())
}

/* --------------------- 1. Diagnose ---------------------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoveryRevisionBody {
    #[serde(default)]
    expected_revision: i64,
}

async fn diagnose_core(
    state: &AppState,
    ctx: &AuthContext,
    headers: &HeaderMap,
    case_id: &str,
    body: Body,
) -> OpResult {
    let Ok(parsed) = decode_governed_body::<RecoveryRevisionBody>(body).await else {
        return invalid_recovery_request();
    };
    if parsed.expected_revision < 1 {
        return invalid_recovery_request();
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    let language = locale_from_headers(headers);
    let has_ai_write = resolve_effective_permissions(state, ctx)
        .await
        .map(|perms| perms.contains("ai.write"))
        .unwrap_or(false);
    let enrichment = optional_recovery_diagnosis_enrichment(
        state,
        pool,
        ctx,
        has_ai_write,
        case_id,
        parsed.expected_revision,
        language,
    )
    .await;

    match diagnose_recovery_case(
        pool,
        ctx,
        case_id,
        parsed.expected_revision,
        language,
        enrichment,
    )
    .await
    {
        Ok(res) => OpResult::ok(&json!({
            "case": recovery_case_detail_view(&res.case_row),
            "diagnosis": recovery_artifact_view(&res.diagnosis),
            "mode": res.mode,
        })),
        Err(err) => map_recovery_error(err),
    }
}

pub async fn diagnose_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(diagnose_core(&state, &ctx, &headers, &case_id, body).await)
}

pub async fn diagnose_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        diagnose_core(&state, &ctx, &headers, &case_id, body).await,
    )
}

/* --------------------- 2. Candidates -------------------------------------- */

fn decode_candidates_request(
    bytes: &[u8],
) -> Result<(i64, Option<ManualReplacementInput>, String), ()> {
    let top: Map<String, Value> = serde_json::from_slice(bytes).map_err(|_| ())?;
    for key in top.keys() {
        if !matches!(
            key.as_str(),
            "expectedRevision" | "manualReplacement" | "acceptLossReason"
        ) {
            return Err(());
        }
    }
    let expected_revision = match top.get("expectedRevision") {
        Some(v) => v.as_i64().ok_or(())?,
        None => 0,
    };
    if expected_revision < 1 {
        return Err(());
    }
    let accept_loss_reason = match top.get("acceptLossReason") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(()),
    };
    let manual_replacement = match top.get("manualReplacement") {
        None => None,
        Some(Value::Object(manual)) => {
            for key in manual.keys() {
                if !matches!(key.as_str(), "output" | "reason") {
                    return Err(());
                }
            }
            let output = manual.get("output").ok_or(())?.clone();
            let reason = manual
                .get("reason")
                .and_then(Value::as_str)
                .ok_or(())?
                .to_owned();
            Some(ManualReplacementInput { output, reason })
        }
        Some(_) => return Err(()),
    };
    Ok((expected_revision, manual_replacement, accept_loss_reason))
}

async fn candidates_core(
    state: &AppState,
    ctx: &AuthContext,
    case_id: &str,
    body: Body,
) -> OpResult {
    let Ok(bytes) = to_bytes(body, GOVERNED_RECOVERY_BODY_MAX_BYTES).await else {
        return invalid_recovery_request();
    };
    let Ok((expected_revision, manual_replacement, accept_loss_reason)) =
        decode_candidates_request(&bytes)
    else {
        return invalid_recovery_request();
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };

    match create_recovery_candidates(
        pool,
        ctx,
        case_id,
        expected_revision,
        manual_replacement.as_ref(),
        &accept_loss_reason,
    )
    .await
    {
        Ok(res) => {
            let views: Vec<Value> = res.candidates.iter().map(recovery_artifact_view).collect();
            OpResult::ok(&json!({
                "case": recovery_case_detail_view(&res.case_row),
                "candidates": views,
            }))
        }
        Err(err) => map_recovery_error(err),
    }
}

pub async fn candidates_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(candidates_core(&state, &ctx, &case_id, body).await)
}

pub async fn candidates_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        candidates_core(&state, &ctx, &case_id, body).await,
    )
}

/* --------------------- 3. Validate ---------------------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CandidateBindingBody {
    #[serde(default)]
    expected_revision: i64,
    #[serde(default)]
    candidate_artifact_id: String,
}

async fn validate_core(
    state: &AppState,
    ctx: &AuthContext,
    case_id: &str,
    body: Body,
) -> OpResult {
    let Ok(parsed) = decode_governed_body::<CandidateBindingBody>(body).await else {
        return invalid_recovery_request();
    };
    if parsed.expected_revision < 1 || parsed.candidate_artifact_id.is_empty() {
        return invalid_recovery_request();
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    match validate_recovery_case_candidate(
        pool,
        ctx,
        case_id,
        parsed.expected_revision,
        &parsed.candidate_artifact_id,
    )
    .await
    {
        Ok(res) => OpResult::ok(&json!({
            "case": recovery_case_detail_view(&res.case_row),
            "validation": recovery_artifact_view(&res.validation),
            "passed": res.passed,
        })),
        Err(err) => map_recovery_error(err),
    }
}

pub async fn validate_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(validate_core(&state, &ctx, &case_id, body).await)
}

pub async fn validate_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        validate_core(&state, &ctx, &case_id, body).await,
    )
}

/* --------------------- 4. Approve ----------------------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoveryApprovalBody {
    #[serde(default)]
    expected_revision: i64,
    #[serde(default)]
    candidate_artifact_id: String,
    #[serde(default)]
    validation_artifact_id: String,
}

async fn approve_core(
    state: &AppState,
    ctx: &AuthContext,
    case_id: &str,
    body: Body,
) -> OpResult {
    let Ok(parsed) = decode_governed_body::<RecoveryApprovalBody>(body).await else {
        return invalid_recovery_request();
    };
    if parsed.expected_revision < 1
        || parsed.candidate_artifact_id.is_empty()
        || parsed.validation_artifact_id.is_empty()
    {
        return invalid_recovery_request();
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    match approve_recovery_candidate(
        pool,
        ctx,
        case_id,
        parsed.expected_revision,
        &parsed.candidate_artifact_id,
        &parsed.validation_artifact_id,
    )
    .await
    {
        Ok(grant) => OpResult::ok(&json!({
            "approval": {
                "id": grant.id,
                "caseId": grant.case_id,
                "caseRevision": grant.case_revision,
                "candidateArtifactId": grant.candidate_artifact_id,
                "validationArtifactId": grant.validation_artifact_id,
                "expiresAt": format_rfc3339_nano_go_local(grant.expires_at),
            }
        })),
        Err(err) => map_recovery_error(err),
    }
}

pub async fn approve_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(approve_core(&state, &ctx, &case_id, body).await)
}

pub async fn approve_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        approve_core(&state, &ctx, &case_id, body).await,
    )
}

/* --------------------- 5. Apply ------------------------------------------- */

async fn apply_core(state: &AppState, ctx: &AuthContext, case_id: &str, body: Body) -> OpResult {
    let Ok(parsed) = decode_governed_body::<RecoveryApprovalBody>(body).await else {
        return invalid_recovery_request();
    };
    if parsed.expected_revision < 1
        || parsed.candidate_artifact_id.is_empty()
        || parsed.validation_artifact_id.is_empty()
    {
        return invalid_recovery_request();
    }
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return OpResult::internal_error();
    };
    match resolve_semantic_outcome_case(
        pool,
        ctx,
        case_id,
        parsed.expected_revision,
        &parsed.candidate_artifact_id,
        &parsed.validation_artifact_id,
    )
    .await
    {
        Ok(res) => OpResult::ok(&json!({
            "runId": res.run_id,
            "sourceNodeId": res.source_node_id,
            "decision": res.decision,
            "resumed": res.resumed,
            "resolvedCaseIds": res.resolved_case_ids,
        })),
        Err(err) => map_recovery_error(err),
    }
}

pub async fn apply_unversioned(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_unversioned(apply_core(&state, &ctx, &case_id, body).await)
}

pub async fn apply_v1(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    Path(case_id): Path<String>,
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
        RECOVERY_WRITE_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    write_versioned(
        &request_id.0,
        apply_core(&state, &ctx, &case_id, body).await,
    )
}
