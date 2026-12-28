use std::collections::{BTreeMap, HashMap};

use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use janusly_core::orgconfig::json_number;
use janusly_core::rbac::Role;
use janusly_core::secretstore::CredentialMasterKeyRing;
use janusly_core::signature::{normalize_json, SignatureContext};
use janusly_core::workflow::{
    check_workflow_readiness, compute_health_score_value, merge_readiness_issues,
    parse_integer_number, parse_persisted_workflow_slo, parse_workflow, workflow_health_facts,
    HealthSignals, ReadinessIssue, ReadinessOptions, ReadinessResult, Workflow, WorkflowSlo,
    MIN_RUNS_FOR_DELTA,
};
use janusly_db::credentials as db_cred;
use janusly_db::system_ops as db_sys;
use janusly_db::workflow_health as db_wh;
use serde_json::{json, Map, Value};
use sqlx::PgPool;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::credentials::{has_credential_secret_ref, parse_mcp_env_refs};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const DEFAULT_HEALTH_WINDOW_DAYS: i64 = 30;
const CREDENTIAL_REF_CAP: usize = 50;

const WORKFLOWS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("workflows.read"),
};

pub(crate) async fn evaluate_workflow_readiness(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    wf: &Workflow,
) -> Result<ReadinessResult, String> {
    let opts = ReadinessOptions {
        require_eval_coverage: std::env::var("JANUSLY_REQUIRE_EVAL_COVERAGE").as_deref()
            == Ok("true"),
    };
    let base = check_workflow_readiness(wf, &opts);
    let mut extra = Vec::new();

    if !wf.id.is_empty() {
        let count = db_wh::count_workflow_versions(pool, org_id, &wf.id)
            .await
            .map_err(|e| e.to_string())?;
        if count == 1 {
            extra.push(ReadinessIssue {
                code: "workflow_missing_rollback_version".to_owned(),
                severity: "warn".to_owned(),
                message: "Only one workflow version exists. If a future save introduces a regression there is no prior version to roll back to.".to_owned(),
                node_id: None,
                edge_id: None,
                suggestion: Some("Save the workflow at least once more (or duplicate the current version) so the runtime improvement path can roll back if confidence drops.".to_owned()),
            });
        }
    }

    let cred_issues = credential_readiness_issues(pool, master_keys, org_id, wf).await?;
    extra.extend(cred_issues);

    Ok(merge_readiness_issues(base, extra))
}

fn credential_name_from_config(config: &Map<String, Value>) -> Option<&str> {
    if let Some(direct) = config.get("credential").and_then(Value::as_str)
        && !direct.is_empty()
    {
        return Some(direct);
    }
    config
        .get("input")
        .and_then(Value::as_object)
        .and_then(|inp| inp.get("credential"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

async fn credential_readiness_issues(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    wf: &Workflow,
) -> Result<Vec<ReadinessIssue>, String> {
    let mut credential_refs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut alias_refs: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for node in &wf.nodes {
        if credential_refs.len() + alias_refs.len() >= CREDENTIAL_REF_CAP {
            break;
        }
        if let Some(name) = credential_name_from_config(&node.config)
            && (credential_refs.contains_key(name)
                || credential_refs.len() + alias_refs.len() < CREDENTIAL_REF_CAP)
        {
            credential_refs
                .entry(name.to_owned())
                .or_default()
                .push(node.id.clone());
        }
        if let Some(alias) = node
            .config
            .get("connectionAlias")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && (alias_refs.contains_key(alias)
                || credential_refs.len() + alias_refs.len() < CREDENTIAL_REF_CAP)
        {
            alias_refs
                .entry(alias.to_owned())
                .or_default()
                .push(node.id.clone());
        }
    }

    if credential_refs.is_empty() && alias_refs.is_empty() {
        return Ok(Vec::new());
    }

    let mut issues = Vec::new();
    let push_issue = |issues: &mut Vec<ReadinessIssue>,
                      node_ids: &[String],
                      message: &str,
                      suggestion: &str| {
        for node_id in node_ids {
            issues.push(ReadinessIssue {
                code: "credential_missing".to_owned(),
                severity: "warn".to_owned(),
                message: message.to_owned(),
                node_id: Some(node_id.clone()),
                edge_id: None,
                suggestion: Some(suggestion.to_owned()),
            });
        }
    };

    if !credential_refs.is_empty() {
        let rows = db_cred::list_credentials(pool, org_id)
            .await
            .map_err(|e| e.to_string())?;
        let by_name: HashMap<String, String> = rows
            .into_iter()
            .map(|r| (r.name, r.secret_ref))
            .collect();
        for (name, node_ids) in &credential_refs {
            let Some(secret_ref) = by_name.get(name) else {
                push_issue(
                    &mut issues,
                    node_ids,
                    &format!(
                        "Credential \"{name}\" is referenced by this workflow but no matching credential exists for this organization."
                    ),
                    "Register the credential in the admin UI before this workflow runs in production.",
                );
                continue;
            };
            if !has_credential_secret_ref(pool, master_keys, org_id, secret_ref).await {
                push_issue(
                    &mut issues,
                    node_ids,
                    &format!(
                        "Credential \"{name}\" has no resolvable secret in this environment."
                    ),
                    "Verify the credential has an active managed value or a resolvable legacy environment reference before the run starts.",
                );
            }
        }
    }

    if !alias_refs.is_empty() {
        let connections = db_cred::list_mcp_connections_for_health(pool, org_id)
            .await
            .map_err(|e| e.to_string())?;
        let by_alias: HashMap<String, db_cred::McpConnectionHealthRow> = connections
            .into_iter()
            .map(|c| (c.alias.clone(), c))
            .collect();
        for (alias, node_ids) in &alias_refs {
            let Some(conn) = by_alias.get(alias) else {
                push_issue(
                    &mut issues,
                    node_ids,
                    &format!(
                        "MCP connection \"{alias}\" is referenced by this workflow but no matching connection exists for this organization."
                    ),
                    "Register the MCP connection in the admin UI before this workflow runs in production.",
                );
                continue;
            };
            let raw_refs = conn.env_refs.as_ref().map(|j| j.0.get()).unwrap_or("");
            let refs = parse_mcp_env_refs(raw_refs).map_err(|_| "parse MCP env refs".to_owned())?;
            let total = refs.len();
            let mut missing = 0usize;
            for r in &refs {
                if !has_credential_secret_ref(pool, master_keys, org_id, r).await {
                    missing += 1;
                }
            }
            if missing > 0 {
                push_issue(
                    &mut issues,
                    node_ids,
                    &format!(
                        "MCP connection {alias:?} has env references whose secrets don't resolve in this environment ({missing} of {total})."
                    ),
                    "Verify the legacy environment references listed in the MCP connection settings are set before this workflow runs in production.",
                );
            }
        }
    }

    Ok(issues)
}

fn health_signals_from_row(row: db_wh::WorkflowHealthSignalsRow) -> HealthSignals {
    let total_runs = i64::from(row.total_runs);
    let p95_latency_ms = if row.p95_latency_ms >= 0.0 && total_runs >= 5 {
        Some(row.p95_latency_ms)
    } else {
        None
    };
    HealthSignals {
        total_runs,
        success_count: i64::from(row.success_count),
        failure_count: i64::from(row.failure_count),
        retry_count: i64::from(row.retry_count),
        dlq_open_count: i64::from(row.dlq_open_count),
        p95_latency_ms,
        total_cost_usd: row.total_cost_usd,
        total_tokens: row.total_tokens,
        version_count: i64::from(row.version_count),
    }
}

async fn resolve_workflow_health_context(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    workflow_id: &str,
) -> Result<(Workflow, Vec<ReadinessIssue>, Option<WorkflowSlo>), OpResult> {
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

    let snapshot = match db_wh::get_latest_workflow_health_snapshot(pool, org_id, workflow_id).await
    {
        Ok(Some(s)) => s,
        Ok(None) => {
            return Err(OpResult::error(
                StatusCode::NOT_FOUND,
                "workflows_no_versions",
                "Workflow has no versions",
                None,
            ));
        }
        Err(_) => return Err(OpResult::internal_error()),
    };

    let wf = match parse_workflow(snapshot.dag_json.0.get().as_bytes()) {
        Ok(wf) => wf,
        Err(_) => {
            return Err(OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "workflows_version_malformed",
                "Workflow version is malformed",
                None,
            ));
        }
    };

    let readiness = match evaluate_workflow_readiness(pool, master_keys, org_id, &wf).await {
        Ok(r) => r,
        Err(_) => return Err(OpResult::internal_error()),
    };

    let slo = match parse_persisted_workflow_slo(snapshot.slo_json.as_ref().map(|j| j.0.get())) {
        Ok(s) => s,
        Err(_) => return Err(OpResult::internal_error()),
    };

    Ok((wf, readiness.issues, slo))
}

async fn workflow_health_core(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    ctx: &AuthContext,
    uri: &Uri,
) -> OpResult {
    let pairs = query_pairs(uri);
    let workflow_id = query_first(&pairs, "workflowId").unwrap_or("");
    if workflow_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_workflow_id_required",
            "workflowId is required",
            None,
        );
    }
    let (wf, issues, slo) =
        match resolve_workflow_health_context(pool, master_keys, &ctx.org_id, workflow_id).await {
            Ok(v) => v,
            Err(res) => return res,
        };
    let since = Utc::now() - ChronoDuration::days(DEFAULT_HEALTH_WINDOW_DAYS);
    let row = match db_wh::query_workflow_health_signals(
        pool,
        &ctx.org_id,
        workflow_id,
        since,
        None,
        None,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let signals = health_signals_from_row(row);
    let facts = workflow_health_facts(&wf);
    let (_, score_val) = compute_health_score_value(&facts, &issues, &signals, slo.as_ref());
    OpResult::ok(&score_val)
}

async fn workflow_health_delta_core(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    ctx: &AuthContext,
    uri: &Uri,
) -> OpResult {
    let pairs = query_pairs(uri);
    let workflow_id = query_first(&pairs, "workflowId").unwrap_or("");
    if workflow_id.is_empty() {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_workflow_id_required",
            "workflowId is required",
            None,
        );
    }
    let raw_after = query_first(&pairs, "afterVersion").unwrap_or("");
    let Some(after_version) = parse_integer_number(raw_after).filter(|&v| v >= 1) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "workflows_after_version_invalid",
            "afterVersion must be a positive integer",
            None,
        );
    };
    let mut window_days = DEFAULT_HEALTH_WINDOW_DAYS;
    if let Some(raw) = query_first(&pairs, "windowDays")
        && !raw.is_empty()
        && let Some(parsed) = parse_integer_number(raw)
    {
        window_days = i64::from(parsed.clamp(1, 30));
    }
    let prior_signature = query_first(&pairs, "priorFailureSignature")
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .unwrap_or("");

    let (wf, issues, slo) =
        match resolve_workflow_health_context(pool, master_keys, &ctx.org_id, workflow_id).await {
            Ok(v) => v,
            Err(res) => return res,
        };

    let since = Utc::now() - ChronoDuration::days(window_days);
    let (before_res, after_res) = tokio::join!(
        db_wh::query_workflow_health_signals(
            pool,
            &ctx.org_id,
            workflow_id,
            since,
            Some(after_version),
            None,
        ),
        db_wh::query_workflow_health_signals(
            pool,
            &ctx.org_id,
            workflow_id,
            since,
            None,
            Some(after_version),
        ),
    );
    let (Ok(before_row), Ok(after_row)) = (before_res, after_res) else {
        return OpResult::internal_error();
    };
    let facts = workflow_health_facts(&wf);
    let before_signals = health_signals_from_row(before_row);
    let after_signals = health_signals_from_row(after_row);
    let (before_score, before_val) =
        compute_health_score_value(&facts, &issues, &before_signals, slo.as_ref());
    let (after_score, after_val) =
        compute_health_score_value(&facts, &issues, &after_signals, slo.as_ref());

    let recent_row = match db_wh::query_recent_runs_against_workflow_version(
        pool,
        &ctx.org_id,
        workflow_id,
        since,
        after_version,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let delta = if after_signals.total_runs < MIN_RUNS_FOR_DELTA {
        Value::Null
    } else {
        let p95_delta = match (before_signals.p95_latency_ms, after_signals.p95_latency_ms) {
            (Some(b), Some(a)) => Some(json_number(a - b)),
            _ => None,
        };
        let cost_delta = if before_signals.total_runs > 0 && after_signals.total_runs > 0 {
            let b_cost = before_signals.total_cost_usd / (before_signals.total_runs as f64);
            let a_cost = after_signals.total_cost_usd / (after_signals.total_runs as f64);
            Some(json_number(a_cost - b_cost))
        } else {
            None
        };
        json!({
            "score": after_score - before_score,
            "p95LatencyMs": p95_delta,
            "costPerRunUsd": cost_delta,
        })
    };

    let same_failure = if prior_signature.is_empty() {
        Value::Null
    } else {
        let rows = match db_wh::list_recent_dead_letters_for_workflow_delta(
            pool,
            &ctx.org_id,
            workflow_id,
            since,
            Some(after_version),
        )
        .await
        {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        };
        let mut count = 0usize;
        let mut sample_ids: Vec<String> = Vec::with_capacity(rows.len().min(5));
        for row in rows {
            let node_type = row
                .node_json
                .as_ref()
                .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok())
                .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_default();
            let norm = normalize_json(
                row.error_json.as_ref().map(|j| j.0.get()),
                SignatureContext {
                    node_type: &node_type,
                    node_id: &row.node_id,
                    tool_name: "",
                },
            );
            if norm.signature != prior_signature {
                continue;
            }
            count += 1;
            if sample_ids.len() < 5 {
                sample_ids.push(row.id);
            }
        }
        json!({
            "count": count,
            "sampleDeadLetterIds": sample_ids,
            "priorSignature": prior_signature,
        })
    };

    let prior_version = if after_version > 1 {
        match db_wh::get_workflow_version_by_number(
            pool,
            &ctx.org_id,
            workflow_id,
            after_version - 1,
        )
        .await
        {
            Ok(Some(row)) => json!({
                "version": row.version,
                "versionId": row.id,
            }),
            Ok(None) => Value::Null,
            Err(_) => return OpResult::internal_error(),
        }
    } else {
        Value::Null
    };

    OpResult::ok(&json!({
        "workflowId": workflow_id,
        "afterVersion": after_version,
        "windowDays": window_days,
        "hasEnoughData": after_signals.total_runs >= MIN_RUNS_FOR_DELTA,
        "minRunsForDelta": MIN_RUNS_FOR_DELTA,
        "before": before_val,
        "after": after_val,
        "delta": delta,
        "recentRunsAgainstAfter": {
            "totalRuns": recent_row.total_runs,
            "succeeded": recent_row.succeeded,
            "failed": recent_row.failed,
            "running": recent_row.running,
        },
        "sameFailureSinceApply": same_failure,
        "priorVersion": prior_version,
    }))
}

pub async fn get_workflow_health_unversioned(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(
        workflow_health_core(resolver.pool(), state.master_keys.as_ref(), &ctx, &uri).await,
    )
}

pub async fn get_workflow_health_v1(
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
        WORKFLOWS_READ_GATE,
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
        workflow_health_core(resolver.pool(), state.master_keys.as_ref(), &ctx, &uri).await,
    )
}

pub async fn get_workflow_health_delta_unversioned(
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
        WORKFLOWS_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(
        workflow_health_delta_core(resolver.pool(), state.master_keys.as_ref(), &ctx, &uri).await,
    )
}

pub async fn get_workflow_health_delta_v1(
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
        WORKFLOWS_READ_GATE,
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
        workflow_health_delta_core(resolver.pool(), state.master_keys.as_ref(), &ctx, &uri).await,
    )
}
