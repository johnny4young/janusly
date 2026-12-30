use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chrono::{DateTime, SecondsFormat, Utc};
use janusly_core::rbac::{Mode, Role, Source};
use janusly_core::trigger_ingest::{
    TRIGGER_DEDUPE_RESOLVED_KEY_MAX_BYTES, WebhookProviderKind, evaluate_trigger_dedupe_key,
    event_matches_allowed, inbound_webhook_dedupe_key, inbound_webhook_trigger_event_id,
    pagerduty_trigger_event_id, parse_pagerduty_routing_event_id, parse_pagerduty_webhook_body,
    precheck_pagerduty_signature, resolve_trigger_dedupe_config,
    resolve_trigger_rate_limit_per_min, resolve_webhook_allowed_events,
    resolve_webhook_endpoint_key, resolve_webhook_provider, resource_dedupe_hash,
    truncate_utf8_bytes, validate_email_received_config, validate_file_dropped_config,
    validate_mcp_server_event_config, validate_pagerduty_incident_config,
    validate_webhook_received_config, verify_pagerduty_signature,
};
use janusly_core::wire::{format_millis_utc, format_rfc3339_nano};
use janusly_core::workflow::{Workflow, parse_workflow};
use janusly_core::workflow_validate::validate_workflow_stored;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::run_lifecycle as db_rl;
use janusly_db::trigger_ingest::{self as db_ti, TriggerEventRow};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::ratelimit::{RateLimitOptions, TriggerRateLimitError};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::authenticate_and_gate;
use crate::routes::credentials::resolve_credential_secret_ref_checked;
use crate::run_engine::{
    RawStartError, RawStartInput, resolve_workflow_rollout_assignment, start_run,
};
use crate::{AppState, RequestId};

const WEBHOOK_INGEST_MAX_BYTES: usize = 1 << 20;
const EMAIL_INGEST_MAX_JSON_BYTES: usize = 4 * 1_048_576;
const EMAIL_BODY_MAX_BYTES: usize = 1_048_576;
const EMAIL_ATTACHMENT_MAX: usize = 20;
const EMAIL_ATTACHMENT_MAX_BYTES: usize = 1_048_576;
const TRIGGER_INGEST_MAX_JSON_BYTES: usize = 1_048_576;
const FILE_METADATA_MAX_BYTES: usize = 65_536;
const MCP_EVENT_PAYLOAD_MAX_BYTES: usize = 65_536;
const INBOUND_WEBHOOK_BODY_MAX_BYTES: usize = 2 * 1024 * 1024;
const PAGERDUTY_WEBHOOK_BODY_MAX_BYTES: usize = 2 * 1024 * 1024;
const WEBHOOK_REJECTION_LOG_FIELD_MAX_BYTES: usize = 128;

static EMAIL_ALIAS_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9._+-]+$").expect("valid email alias regex"));
static ATTACHMENT_NAME_UNSAFE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^a-zA-Z0-9._-]").expect("valid attachment regex"));

const TRIGGER_INGEST_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("triggers.ingest"),
};

fn approval_actor_id(ctx: &AuthContext) -> String {
    if ctx.mode == Mode::ServiceToken {
        format!("service-token:{}", ctx.service_token_suffix)
    } else {
        ctx.user_id.clone()
    }
}

fn header_pairs(headers: &HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|val| (k.as_str().to_owned(), val.to_owned()))
        })
        .collect()
}

pub(crate) async fn read_raw_body_bounded(
    body: Body,
    max_bytes: usize,
) -> Result<Vec<u8>, OpResult> {
    match to_bytes(body, max_bytes).await {
        Ok(b) => Ok(b.to_vec()),
        Err(_) => Err(OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "server_request_failed",
            format!("Request body too large. Limit is {max_bytes} bytes"),
            None,
        )),
    }
}

/* --------------------- Shared Trigger Resolution -------------------------- */

struct ResolvedTriggerNode {
    workflow_id: String,
    node_id: String,
    node_config: Map<String, Value>,
}

async fn resolve_unique_trigger_node<F>(
    pool: &PgPool,
    org_id: &str,
    trigger_type: &str,
    match_fn: F,
) -> Result<(Option<ResolvedTriggerNode>, bool), sqlx::Error>
where
    F: Fn(&Map<String, Value>) -> bool,
{
    let rows = db_ti::list_latest_workflow_version_dags(pool, org_id).await?;
    let mut matches = Vec::new();
    for row in rows {
        let Ok(wf) = parse_workflow(row.dag_json.0.get().as_bytes()) else {
            continue;
        };
        for node in wf.nodes {
            if node.node_type != trigger_type || !match_fn(&node.config) {
                continue;
            }
            matches.push(ResolvedTriggerNode {
                workflow_id: row.workflow_id.clone(),
                node_id: node.id,
                node_config: node.config,
            });
        }
    }
    match matches.len() {
        0 => Ok((None, false)),
        1 => Ok((matches.into_iter().next(), false)),
        _ => Ok((None, true)),
    }
}

fn match_webhook_node(
    wf: &Workflow,
    endpoint_key: &str,
    no_match: OpResult,
) -> Result<String, OpResult> {
    let mut matched = Vec::new();
    for node in &wf.nodes {
        if node.node_type != "webhook_received" {
            continue;
        }
        if resolve_webhook_provider(&node.config).map_or(true, |p| !p.is_empty()) {
            continue;
        }
        let Ok(key) = resolve_webhook_endpoint_key(&node.config) else {
            continue;
        };
        if !key.is_empty() && key.eq_ignore_ascii_case(endpoint_key) {
            matched.push(node.id.clone());
        }
    }
    match matched.len() {
        0 => Err(no_match),
        1 => Ok(matched.into_iter().next().expect("len 1")),
        _ => Err(OpResult::error(
            StatusCode::CONFLICT,
            "trigger_selector_ambiguous",
            "Multiple active workflows use this webhook endpoint key",
            None,
        )),
    }
}

fn match_trigger_node_by_id(
    wf: &Workflow,
    expected_node_id: &str,
    expected_type: &str,
    no_match: OpResult,
) -> Result<String, OpResult> {
    for node in &wf.nodes {
        if node.id == expected_node_id && node.node_type == expected_type {
            return Ok(node.id.clone());
        }
    }
    Err(no_match)
}

/* --------------------- Shared Durable Ingest Pipeline --------------------- */

struct TriggerIngestRequest<'a> {
    org_id: &'a str,
    auth_ctx: &'a AuthContext,
    created_by: &'a str,
    workflow_id: &'a str,
    trigger_type: &'a str,
    event_payload: Map<String, Value>,
    dedupe_key: String,
    event_id: String,
    no_match: OpResult,
}

fn duplicate_result(existing: &TriggerEventRow) -> OpResult {
    OpResult::ok(&json!({
        "ok": true,
        "duplicate": true,
        "triggerEventId": existing.id,
        "runId": existing.run_id,
    }))
}

async fn write_audit(
    pool: &PgPool,
    org_id: &str,
    user_id: &str,
    action: &str,
    target_id: &str,
    metadata: &Value,
) {
    let audit_id = Uuid::new_v4().to_string();
    let actor = (!user_id.is_empty()).then_some(user_id);
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id: actor,
            action,
            target_type: Some("trigger_event"),
            target_id: Some(target_id),
            metadata,
        },
    )
    .await;
}

async fn ingest_trigger_event_core<M, A>(
    state: &AppState,
    pool: &PgPool,
    req: TriggerIngestRequest<'_>,
    match_node: M,
    accept_event: A,
) -> OpResult
where
    M: Fn(&Workflow, OpResult) -> Result<String, OpResult>,
    A: Fn(&Workflow, &str) -> Option<OpResult>,
{
    let owner_state =
        match db_ti::get_workflow_ingest_state(pool, req.org_id, req.workflow_id).await {
            Ok(Some(row)) if row.deleted_at.is_none() => row,
            Ok(_) => return req.no_match,
            Err(_) => return OpResult::internal_error(),
        };

    let mut trigger_event_id = if req.event_id.is_empty() {
        Uuid::new_v4().to_string()
    } else {
        req.event_id.clone()
    };
    let mut event_payload = req.event_payload.clone();
    let mut wf_opt: Option<Workflow> = None;
    let mut node_id = String::new();
    let mut effective_version_id = String::new();
    let mut rollout_id: Option<String> = None;
    let mut rollout_variant: Option<String> = None;
    let mut created = 0_u64;

    let adopt_existing = |existing: &TriggerEventRow,
                          dag_raw: &str,
                          wf_id: &str|
     -> Result<(Workflow, String, Map<String, Value>), OpResult> {
        if existing.org_id != req.org_id
            || existing.workflow_id.as_deref() != Some(req.workflow_id)
            || existing.trigger_type != req.trigger_type
            || existing.node_id.is_empty()
        {
            return Err(OpResult::error(
                StatusCode::CONFLICT,
                "trigger_event_identity_mismatch",
                "Persisted trigger event does not match this delivery",
                None,
            ));
        }
        if wf_id != req.workflow_id {
            return Err(OpResult::internal_error());
        }
        let Ok(captured_wf) = parse_workflow(dag_raw.as_bytes()) else {
            return Err(OpResult::internal_error());
        };
        let captured_node_id = match_node(
            &captured_wf,
            OpResult::error(
                StatusCode::CONFLICT,
                "trigger_no_matching_node",
                "Persisted workflow version no longer contains the trigger node",
                None,
            ),
        )?;
        if captured_node_id != existing.node_id {
            return Err(OpResult::error(
                StatusCode::CONFLICT,
                "trigger_no_matching_node",
                "Persisted workflow version no longer contains the trigger node",
                None,
            ));
        }
        let parsed: Value = serde_json::from_str(existing.payload_json.0.get())
            .map_err(|_| OpResult::internal_error())?;
        let ev = parsed
            .get("event")
            .and_then(Value::as_object)
            .cloned()
            .ok_or_else(OpResult::internal_error)?;
        Ok((captured_wf, captured_node_id, ev))
    };

    let mut existing_found = false;
    if !req.dedupe_key.is_empty() {
        match db_ti::find_trigger_event_by_dedupe(pool, req.org_id, &req.dedupe_key).await {
            Ok(Some(existing)) => {
                if existing.status != "received" {
                    return duplicate_result(&existing);
                }
                let ver = match db_ti::get_workflow_version_with_workflow_id(
                    pool,
                    &existing.workflow_version_id,
                    req.org_id,
                )
                .await
                {
                    Ok(Some(v)) => v,
                    _ => return OpResult::internal_error(),
                };
                match adopt_existing(&existing, ver.dag_json.0.get(), &ver.workflow_id) {
                    Ok((captured_wf, captured_node_id, ev)) => {
                        trigger_event_id = existing.id;
                        wf_opt = Some(captured_wf);
                        node_id = captured_node_id;
                        effective_version_id = existing.workflow_version_id;
                        rollout_id = existing.workflow_rollout_id;
                        rollout_variant = existing.workflow_rollout_variant;
                        event_payload = ev;
                        existing_found = true;
                    }
                    Err(resp) => return resp,
                }
            }
            Ok(None) => {}
            Err(_) => return OpResult::internal_error(),
        }
    }

    if !existing_found {
        let version =
            match db_rl::get_latest_workflow_version_dag(pool, req.org_id, req.workflow_id).await {
                Ok(Some(v)) => v,
                Ok(None) => return req.no_match,
                Err(_) => return OpResult::internal_error(),
            };
        let Ok(mut wf) = parse_workflow(version.dag_json.0.get().as_bytes()) else {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "trigger_invalid_payload",
                "Resolved workflow failed schema validation",
                None,
            );
        };
        node_id = match match_node(&wf, req.no_match.clone()) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        effective_version_id = version.id;

        match resolve_workflow_rollout_assignment(
            pool,
            req.org_id,
            req.workflow_id,
            &trigger_event_id,
        )
        .await
        {
            Ok(Some(assignment)) => {
                let exact_node = match match_node(
                    &assignment.workflow,
                    OpResult::error(
                        StatusCode::CONFLICT,
                        "trigger_no_matching_node",
                        "Assigned workflow version no longer contains the trigger node",
                        None,
                    ),
                ) {
                    Ok(id) => id,
                    Err(resp) => return resp,
                };
                if exact_node != node_id {
                    return OpResult::error(
                        StatusCode::CONFLICT,
                        "trigger_no_matching_node",
                        "Assigned workflow version no longer contains the trigger node",
                        None,
                    );
                }
                wf = *assignment.workflow;
                effective_version_id = assignment.version_id;
                rollout_id = Some(assignment.rollout.id);
                rollout_variant = Some(assignment.variant);
            }
            Ok(None) => {}
            Err(_) => return OpResult::internal_error(),
        }

        if let Some(filtered) = accept_event(&wf, &node_id) {
            return filtered;
        }

        let payload_json = match serde_json::to_string(&json!({ "event": event_payload })) {
            Ok(s) => s,
            Err(_) => return OpResult::internal_error(),
        };
        let dedupe_opt = (!req.dedupe_key.is_empty()).then_some(req.dedupe_key.as_str());
        created = match db_ti::insert_trigger_event(
            pool,
            &trigger_event_id,
            req.org_id,
            req.trigger_type,
            req.workflow_id,
            &effective_version_id,
            &node_id,
            dedupe_opt,
            &payload_json,
            rollout_id.as_deref(),
            rollout_variant.as_deref(),
        )
        .await
        {
            Ok(n) => n,
            Err(_) => return OpResult::internal_error(),
        };

        if created == 0 && !req.dedupe_key.is_empty() {
            let existing = match db_ti::find_trigger_event_by_dedupe(
                pool,
                req.org_id,
                &req.dedupe_key,
            )
            .await
            {
                Ok(Some(row)) => row,
                _ => return OpResult::internal_error(),
            };
            if existing.status != "received" {
                return duplicate_result(&existing);
            }
            let ver = match db_ti::get_workflow_version_with_workflow_id(
                pool,
                &existing.workflow_version_id,
                req.org_id,
            )
            .await
            {
                Ok(Some(v)) => v,
                _ => return OpResult::internal_error(),
            };
            match adopt_existing(&existing, ver.dag_json.0.get(), &ver.workflow_id) {
                Ok((captured_wf, captured_node_id, ev)) => {
                    trigger_event_id = existing.id;
                    wf = captured_wf;
                    node_id = captured_node_id;
                    effective_version_id = existing.workflow_version_id;
                    rollout_id = existing.workflow_rollout_id;
                    rollout_variant = existing.workflow_rollout_variant;
                    event_payload = ev;
                }
                Err(resp) => return resp,
            }
        }
        wf_opt = Some(wf);
    }

    let wf = wf_opt.expect("workflow resolved");
    if created != 0 {
        write_audit(
            pool,
            req.org_id,
            &req.auth_ctx.user_id,
            "trigger.event.received",
            &trigger_event_id,
            &json!({
                "triggerType": req.trigger_type,
                "workflowId": req.workflow_id,
                "nodeId": node_id,
                "replay": false,
            }),
        )
        .await;
    }

    let node_config = wf
        .nodes
        .iter()
        .find(|n| n.id == node_id)
        .map(|n| n.config.clone())
        .unwrap_or_default();

    let rate_per_min = resolve_trigger_rate_limit_per_min(node_config.get("rateLimitPerMin"));
    if let Some(limiter) = state.limiter.as_ref() {
        let bucket = format!("trigger.{effective_version_id}.{node_id}");
        match limiter
            .enforce_trigger_event(
                req.org_id,
                req.org_id,
                &trigger_event_id,
                RateLimitOptions {
                    name: &bucket,
                    max: rate_per_min,
                    window: Duration::from_secs(60),
                },
            )
            .await
        {
            Ok(()) => {}
            Err(TriggerRateLimitError::Settled { .. }) => {
                return match db_ti::get_trigger_event(pool, req.org_id, &trigger_event_id).await {
                    Ok(Some(existing)) => duplicate_result(&existing),
                    _ => OpResult::internal_error(),
                };
            }
            Err(TriggerRateLimitError::Limit(_)) => {
                write_audit(
                    pool,
                    req.org_id,
                    &req.auth_ctx.user_id,
                    "trigger.event.skipped",
                    &trigger_event_id,
                    &json!({
                        "triggerType": req.trigger_type,
                        "reason": "rate_limited",
                        "ratePerMin": rate_per_min,
                    }),
                )
                .await;
                return OpResult::ok_status(
                    StatusCode::TOO_MANY_REQUESTS,
                    &json!({
                        "ok": false,
                        "skipped": true,
                        "reason": "rate_limited",
                        "triggerEventId": trigger_event_id,
                    }),
                );
            }
            Err(TriggerRateLimitError::Indeterminate) => return OpResult::internal_error(),
        }
    }

    // Optional node-level resource dedupe before buffering.
    let mut resource_key_hash: Option<String> = None;
    if let Ok(dedupe_cfg) = resolve_trigger_dedupe_config(req.trigger_type, &node_config)
        && !dedupe_cfg.key_expr.is_empty()
        && let Some(resolved_key) = evaluate_trigger_dedupe_key(
            &dedupe_cfg.key_expr,
            &event_payload,
            TRIGGER_DEDUPE_RESOLVED_KEY_MAX_BYTES,
        )
    {
        let key_hash = resource_dedupe_hash(req.org_id, req.workflow_id, &node_id, &resolved_key);
        match db_ti::claim_trigger_resource_dedupe(
            pool,
            req.org_id,
            req.workflow_id,
            &node_id,
            &key_hash,
            &trigger_event_id,
            dedupe_cfg.window_seconds,
        )
        .await
        {
            Ok(Some(_)) => {
                resource_key_hash = Some(key_hash);
            }
            Ok(None) => {
                let active = match db_ti::get_trigger_resource_dedupe(
                    pool,
                    req.org_id,
                    req.workflow_id,
                    &node_id,
                    &key_hash,
                )
                .await
                {
                    Ok(Some(row)) => row,
                    Ok(None) => {
                        match db_ti::claim_trigger_resource_dedupe(
                            pool,
                            req.org_id,
                            req.workflow_id,
                            &node_id,
                            &key_hash,
                            &trigger_event_id,
                            dedupe_cfg.window_seconds,
                        )
                        .await
                        {
                            Ok(Some(_)) => {
                                resource_key_hash = Some(key_hash);
                                // Fall through to buffer / start.
                                return continue_after_claim(
                                    pool,
                                    &owner_state.status,
                                    &req,
                                    &wf,
                                    &effective_version_id,
                                    &node_id,
                                    &trigger_event_id,
                                    event_payload,
                                    rollout_id.as_deref(),
                                    rollout_variant.as_deref(),
                                    resource_key_hash.as_deref(),
                                )
                                .await;
                            }
                            _ => return OpResult::internal_error(),
                        }
                    }
                    Err(_) => return OpResult::internal_error(),
                };
                let mut existing_run_id = active.run_id.clone();
                if existing_run_id.is_none()
                    && !active.trigger_event_id.is_empty()
                    && let Ok(Some(owner_ev)) =
                        db_ti::get_trigger_event(pool, req.org_id, &active.trigger_event_id).await
                {
                    existing_run_id = owner_ev.run_id;
                }
                let _ = db_ti::mark_trigger_event_outcome(
                    pool,
                    req.org_id,
                    &trigger_event_id,
                    "skipped",
                    Some("resource_deduplicated"),
                )
                .await;
                write_audit(
                    pool,
                    req.org_id,
                    &req.auth_ctx.user_id,
                    "trigger.deduplicated",
                    &trigger_event_id,
                    &json!({
                        "triggerType": req.trigger_type,
                        "workflowId": req.workflow_id,
                        "nodeId": node_id,
                        "resourceKeyHash": key_hash,
                        "dedupeWindowSeconds": dedupe_cfg.window_seconds,
                        "existingRunId": existing_run_id,
                        "existingTriggerEventId": active.trigger_event_id,
                    }),
                )
                .await;
                return OpResult::ok(&json!({
                    "ok": true,
                    "deduplicated": true,
                    "triggerEventId": trigger_event_id,
                    "existingRunId": existing_run_id,
                }));
            }
            Err(_) => return OpResult::internal_error(),
        }
    }

    continue_after_claim(
        pool,
        &owner_state.status,
        &req,
        &wf,
        &effective_version_id,
        &node_id,
        &trigger_event_id,
        event_payload,
        rollout_id.as_deref(),
        rollout_variant.as_deref(),
        resource_key_hash.as_deref(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn continue_after_claim(
    pool: &PgPool,
    owner_status: &str,
    req: &TriggerIngestRequest<'_>,
    wf: &Workflow,
    effective_version_id: &str,
    node_id: &str,
    trigger_event_id: &str,
    event_payload: Map<String, Value>,
    rollout_id: Option<&str>,
    rollout_variant: Option<&str>,
    resource_key_hash: Option<&str>,
) -> OpResult {
    let release_claim = |pool: PgPool, key_hash: Option<String>| async move {
        if let Some(h) = key_hash {
            let _ = db_ti::release_trigger_resource_dedupe(
                &pool,
                req.org_id,
                req.workflow_id,
                node_id,
                &h,
                trigger_event_id,
            )
            .await;
        }
    };

    if !owner_status.is_empty() && owner_status != "active" {
        if db_ti::mark_trigger_event_outcome(
            pool,
            req.org_id,
            trigger_event_id,
            "buffered",
            Some(owner_status),
        )
        .await
        .is_err()
        {
            release_claim(pool.clone(), resource_key_hash.map(str::to_owned)).await;
            return OpResult::internal_error();
        }
        write_audit(
            pool,
            req.org_id,
            &req.auth_ctx.user_id,
            "trigger.event.buffered",
            trigger_event_id,
            &json!({
                "triggerType": req.trigger_type,
                "reason": owner_status,
                "workflowId": req.workflow_id,
                "nodeId": node_id,
            }),
        )
        .await;
        return OpResult::ok_status(
            StatusCode::ACCEPTED,
            &json!({
                "ok": true,
                "buffered": true,
                "reason": owner_status,
                "triggerEventId": trigger_event_id,
            }),
        );
    }

    let valid = validate_workflow_stored(wf);
    if !valid.valid {
        release_claim(pool.clone(), resource_key_hash.map(str::to_owned)).await;
        let _ = db_ti::mark_trigger_event_outcome(
            pool,
            req.org_id,
            trigger_event_id,
            "failed",
            Some("workflow_parse_failed"),
        )
        .await;
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "trigger_invalid_payload",
            "Resolved workflow failed schema validation",
            None,
        );
    }

    let started_by = approval_actor_id(req.auth_ctx);
    let input_val = json!({
        "triggeredBy": req.trigger_type,
        "triggerEventId": trigger_event_id,
        "event": Value::Object(event_payload),
    });
    match start_run(
        pool,
        RawStartInput {
            org_id: req.org_id,
            workflow: wf,
            workflow_version_id: effective_version_id,
            input: Some(input_val),
            created_by: req.created_by,
            started_by: &started_by,
            service_principal: "",
            replay_mode: "",
            trigger_event_id,
            idempotency_key: "",
            idempotency_request_hash: "",
            idempotency_actor: "",
            workflow_rollout_id: rollout_id.unwrap_or(""),
            workflow_rollout_variant: rollout_variant.unwrap_or(""),
            source_trigger_event_id: "",
            rerun: None,
            draft_test: None,
        },
    )
    .await
    {
        Ok(run_id) => {
            if let Some(h) = resource_key_hash {
                let _ = db_ti::set_trigger_resource_dedupe_run_id(
                    pool,
                    req.org_id,
                    req.workflow_id,
                    node_id,
                    h,
                    &run_id,
                    trigger_event_id,
                )
                .await;
            }
            write_audit(
                pool,
                req.org_id,
                &req.auth_ctx.user_id,
                "trigger.event.started",
                trigger_event_id,
                &json!({
                    "triggerType": req.trigger_type,
                    "runId": run_id,
                    "workflowId": req.workflow_id,
                    "nodeId": node_id,
                }),
            )
            .await;
            OpResult::ok(&json!({
                "ok": true,
                "triggerEventId": trigger_event_id,
                "runId": run_id,
            }))
        }
        Err(RawStartError::TriggerEventConflict) => {
            let claimed = match db_ti::get_trigger_event(pool, req.org_id, trigger_event_id).await {
                Ok(Some(row)) => row,
                _ => return OpResult::internal_error(),
            };
            if let (Some(h), Some(rid)) = (resource_key_hash, claimed.run_id.as_ref()) {
                let _ = db_ti::set_trigger_resource_dedupe_run_id(
                    pool,
                    req.org_id,
                    req.workflow_id,
                    node_id,
                    h,
                    rid,
                    trigger_event_id,
                )
                .await;
            }
            duplicate_result(&claimed)
        }
        Err(_) => {
            release_claim(pool.clone(), resource_key_hash.map(str::to_owned)).await;
            OpResult::internal_error()
        }
    }
}

/* --------------------- 1 & 2. Authenticated Webhook Ingest ---------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WebhookIngestBody {
    #[serde(default)]
    endpoint_key: String,
    #[serde(default)]
    event_id: String,
    #[serde(default)]
    event_type: String,
    #[serde(default)]
    payload: Option<Map<String, Value>>,
    #[serde(default)]
    received_at: String,
}

fn validate_webhook_ingest_body(body: &WebhookIngestBody) -> Option<OpResult> {
    let endpoint_key = body.endpoint_key.trim();
    let event_id = body.event_id.trim();
    let event_type = body.event_type.trim();
    let received_at = body.received_at.trim();
    if endpoint_key.is_empty() || endpoint_key.len() > 128 {
        return Some(OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "endpointKey must be 1..128 characters",
            None,
        ));
    }
    if event_id.is_empty() || event_id.len() > 256 {
        return Some(OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "eventId must be 1..256 characters",
            None,
        ));
    }
    if event_type.len() > 128 {
        return Some(OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "eventType must be at most 128 characters",
            None,
        ));
    }
    if received_at.len() > 64 {
        return Some(OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "receivedAt must be at most 64 characters",
            None,
        ));
    }
    None
}

async fn webhook_ingest_body_core(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    workflow_id: &str,
    body: WebhookIngestBody,
) -> OpResult {
    if let Some(err) = validate_webhook_ingest_body(&body) {
        return err;
    }
    let endpoint_key = body.endpoint_key.trim().to_owned();
    let event_id = body.event_id.trim().to_owned();
    let event_type = body.event_type.trim().to_owned();
    let received_at = if body.received_at.trim().is_empty() {
        format_millis_utc(Utc::now())
    } else {
        body.received_at.trim().to_owned()
    };

    let mut event_payload = Map::new();
    event_payload.insert("endpointKey".to_owned(), json!(endpoint_key));
    event_payload.insert("eventId".to_owned(), json!(event_id));
    event_payload.insert(
        "payload".to_owned(),
        Value::Object(body.payload.unwrap_or_default()),
    );
    event_payload.insert("receivedAt".to_owned(), json!(received_at));
    if !event_type.is_empty() {
        event_payload.insert("eventType".to_owned(), json!(event_type));
    }

    let ep_key_match = endpoint_key.clone();
    ingest_trigger_event_core(
        state,
        pool,
        TriggerIngestRequest {
            org_id: &ctx.org_id,
            auth_ctx: ctx,
            created_by: &ctx.user_id,
            workflow_id,
            trigger_type: "webhook_received",
            event_payload,
            dedupe_key: format!("webhook:{}:{event_id}", endpoint_key.to_ascii_lowercase()),
            event_id: String::new(),
            no_match: OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No webhook_received trigger matches this endpoint key",
                None,
            ),
        },
        move |wf, no_match| match_webhook_node(wf, &ep_key_match, no_match),
        |_, _| None,
    )
    .await
}

pub async fn ingest_webhook_by_selector(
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
        TRIGGER_INGEST_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let Ok(bytes) = to_bytes(body, WEBHOOK_INGEST_MAX_BYTES).await else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid webhook payload",
            None,
        ));
    };
    let Ok(parsed) = serde_json::from_slice::<WebhookIngestBody>(&bytes) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid webhook payload",
            None,
        ));
    };
    if let Some(err) = validate_webhook_ingest_body(&parsed) {
        return write_unversioned(err);
    }
    let endpoint_key = parsed.endpoint_key.trim().to_owned();
    let resolved = match resolve_unique_trigger_node(pool, &ctx.org_id, "webhook_received", |cfg| {
        if validate_webhook_received_config(cfg).is_err() {
            return false;
        }
        if resolve_webhook_provider(cfg).map_or(true, |p| !p.is_empty()) {
            return false;
        }
        resolve_webhook_endpoint_key(cfg)
            .is_ok_and(|configured| configured.eq_ignore_ascii_case(&endpoint_key))
    })
    .await
    {
        Ok((_, true)) => {
            return write_unversioned(OpResult::error(
                StatusCode::CONFLICT,
                "trigger_selector_ambiguous",
                "Multiple active workflows use this webhook endpoint key",
                None,
            ));
        }
        Ok((None, false)) => {
            return write_unversioned(OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No webhook_received trigger matches this endpoint key",
                None,
            ));
        }
        Ok((Some(node), false)) => node,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    write_unversioned(
        webhook_ingest_body_core(&state, pool, &ctx, &resolved.workflow_id, parsed).await,
    )
}

pub async fn ingest_webhook_v1(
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
        TRIGGER_INGEST_GATE,
    )
    .await
    {
        Ok(ctx) => ctx,
        Err(resp) => return resp,
    };
    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_versioned(&request_id.0, OpResult::internal_error());
    };
    let Ok(bytes) = to_bytes(body, WEBHOOK_INGEST_MAX_BYTES).await else {
        return write_versioned(
            &request_id.0,
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "trigger_invalid_payload",
                "Invalid webhook payload",
                None,
            ),
        );
    };
    let Ok(parsed) = serde_json::from_slice::<WebhookIngestBody>(&bytes) else {
        return write_versioned(
            &request_id.0,
            OpResult::error(
                StatusCode::BAD_REQUEST,
                "trigger_invalid_payload",
                "Invalid webhook payload",
                None,
            ),
        );
    };
    write_versioned(
        &request_id.0,
        webhook_ingest_body_core(&state, pool, &ctx, &workflow_id, parsed).await,
    )
}

/* --------------------- 3. Email Trigger Ingest ---------------------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmailAttachmentMeta {
    #[serde(default)]
    filename: String,
    #[serde(default)]
    content_type: String,
    #[serde(default)]
    size_bytes: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EmailIngestBody {
    #[serde(default)]
    alias_key: String,
    #[serde(default)]
    from: String,
    #[serde(default)]
    to: String,
    #[serde(default)]
    subject: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    dkim_pass: bool,
    #[serde(default)]
    message_id: String,
    #[serde(default)]
    attachments: Vec<EmailAttachmentMeta>,
    #[serde(default)]
    received_at: String,
    #[serde(default)]
    attachment_bodies: Option<std::collections::HashMap<String, String>>,
}

fn short_hash(value: &str, length: usize) -> String {
    let hex_str = hex::encode(Sha256::digest(value.as_bytes()));
    hex_str[..length.min(hex_str.len())].to_owned()
}

fn sanitize_object_key(key: &str) -> Option<String> {
    if key.is_empty() || key.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in key.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return None;
    }
    let normalized = parts.join("/");
    (normalized == key).then_some(normalized)
}

fn local_object_store_dir() -> Option<PathBuf> {
    let provider = std::env::var("JANUSLY_OBJECT_STORE_PROVIDER")
        .unwrap_or_default()
        .to_ascii_lowercase();
    if provider != "local" {
        return None;
    }
    let dir = std::env::var("JANUSLY_OBJECT_STORE_LOCAL_DIR").unwrap_or_default();
    (!dir.is_empty()).then(|| PathBuf::from(dir))
}

fn prepare_local_store_location(root: &FsPath) -> Result<String, std::io::Error> {
    let abs_root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    let id_file = abs_root.join(".janusly-object-store-id");
    let id = match std::fs::read_to_string(&id_file) {
        Ok(raw) => {
            let trimmed = raw.trim();
            Uuid::parse_str(trimmed)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad id"))?;
            trimmed.to_owned()
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(&abs_root)?;
            let new_id = Uuid::new_v4().to_string();
            let _ = std::fs::write(&id_file, format!("{new_id}\n"));
            let raw = std::fs::read_to_string(&id_file)?;
            raw.trim().to_owned()
        }
        Err(err) => return Err(err),
    };
    Ok(format!("{}#{id}", abs_root.to_string_lossy()))
}

fn local_put_object(root: &FsPath, safe_key: &str, bytes: &[u8]) -> bool {
    let Ok(abs_root) = (if root.is_absolute() {
        Ok(root.to_path_buf())
    } else {
        std::env::current_dir().map(|d| d.join(root))
    }) else {
        return false;
    };
    let mut rel = PathBuf::new();
    for seg in safe_key.split('/') {
        rel.push(seg);
    }
    if rel.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return false;
    }
    let dest = abs_root.join(rel);
    let Some(parent) = dest.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    let (Ok(res_root), Ok(res_parent)) = (
        std::fs::canonicalize(&abs_root),
        std::fs::canonicalize(parent),
    ) else {
        return false;
    };
    if !res_parent.starts_with(&res_root) {
        return false;
    }
    let Some(file_name) = dest.file_name() else {
        return false;
    };
    let target = res_parent.join(file_name);
    let tmp = res_parent.join(format!(".janusly-object-{}", Uuid::new_v4()));
    if std::fs::write(&tmp, bytes).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

async fn offload_email_attachments(
    pool: &PgPool,
    org_id: &str,
    event_id: &str,
    attachments: &[EmailAttachmentMeta],
    bodies: Option<&std::collections::HashMap<String, String>>,
) -> Result<Vec<Value>, &'static str> {
    let mut out = Vec::with_capacity(attachments.len());
    let delivery_id = Uuid::new_v4().to_string();
    let local_root = local_object_store_dir();

    for (index, meta) in attachments.iter().enumerate() {
        let mut entry = Map::new();
        entry.insert("filename".to_owned(), json!(meta.filename));
        entry.insert("sizeBytes".to_owned(), json!(meta.size_bytes));
        entry.insert("stored".to_owned(), json!(false));
        if !meta.content_type.is_empty() {
            entry.insert("contentType".to_owned(), json!(meta.content_type));
        }

        let raw_b64 = bodies
            .and_then(|map| {
                map.get(&meta.filename)
                    .filter(|s| !s.is_empty())
                    .or_else(|| map.get(&index.to_string()).filter(|s| !s.is_empty()))
            })
            .map(String::as_str)
            .unwrap_or("");
        if raw_b64.is_empty() {
            out.push(Value::Object(entry));
            continue;
        }
        let Ok(decoded) = BASE64_STANDARD.decode(raw_b64) else {
            entry.insert("sizeBytes".to_owned(), json!(0));
            out.push(Value::Object(entry));
            continue;
        };
        entry.insert("sizeBytes".to_owned(), json!(decoded.len()));
        if decoded.len() > EMAIL_ATTACHMENT_MAX_BYTES || decoded.is_empty() {
            out.push(Value::Object(entry));
            continue;
        }

        let mut safe_name = ATTACHMENT_NAME_UNSAFE
            .replace_all(&meta.filename, "_")
            .into_owned();
        while safe_name.contains("..") {
            safe_name = safe_name.replace("..", "");
        }
        if safe_name.len() > 200 {
            safe_name.truncate(200);
        }
        if safe_name.trim_matches(['_', '.']).is_empty() {
            safe_name = "attachment".to_owned();
        }
        let object_key =
            format!("orgs/{org_id}/email/{event_id}/{delivery_id}/{index}-{safe_name}");

        if let Some(ref root) = local_root {
            let location = prepare_local_store_location(root).map_err(|_| "store_location")?;
            if let Some(valid_key) = sanitize_object_key(&object_key) {
                let stored_id = Uuid::new_v4().to_string();
                db_ti::insert_stored_object(
                    pool,
                    &stored_id,
                    org_id,
                    None,
                    Some(event_id),
                    "local",
                    &location,
                    &valid_key,
                )
                .await
                .map_err(|_| "record_stored_object")?;
                if local_put_object(root, &valid_key, &decoded) {
                    entry.insert("stored".to_owned(), json!(true));
                    entry.insert("objectKey".to_owned(), json!(valid_key));
                }
            }
        }
        out.push(Value::Object(entry));
    }
    Ok(out)
}

pub async fn ingest_email_v1(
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
        TRIGGER_INGEST_GATE,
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
        email_ingest_core(&state, pool, &ctx, body).await,
    )
}

async fn email_ingest_core(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    body: Body,
) -> OpResult {
    let Ok(bytes) = to_bytes(body, EMAIL_INGEST_MAX_JSON_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid email payload",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<EmailIngestBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid email payload",
            None,
        );
    };
    let alias_key = parsed.alias_key.trim().to_owned();
    let from = parsed.from.trim().to_owned();
    let message_id = parsed.message_id.trim().to_owned();
    if alias_key.is_empty() || alias_key.len() > 128 || !EMAIL_ALIAS_PATTERN.is_match(&alias_key) {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "aliasKey must be a valid email local-part",
            None,
        );
    }
    if from.is_empty() || from.len() > 512 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "from must be 1..512 characters",
            None,
        );
    }
    if parsed.to.len() > 512
        || parsed.subject.len() > 2048
        || message_id.len() > 998
        || parsed.received_at.len() > 64
    {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "email envelope field exceeds its cap",
            None,
        );
    }
    if parsed.attachments.len() > EMAIL_ATTACHMENT_MAX {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            format!("at most {EMAIL_ATTACHMENT_MAX} attachments"),
            None,
        );
    }
    for meta in &parsed.attachments {
        if meta.filename.trim().is_empty()
            || meta.filename.len() > 512
            || meta.content_type.len() > 256
        {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "trigger_invalid_payload",
                "invalid attachment metadata",
                None,
            );
        }
    }
    if parsed.body.len() > EMAIL_BODY_MAX_BYTES {
        return OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "trigger_payload_too_large",
            "Email body exceeds 1 MiB cap",
            None,
        );
    }

    let resolved = match resolve_unique_trigger_node(pool, &ctx.org_id, "email_received", |cfg| {
        if validate_email_received_config(cfg).is_err() {
            return false;
        }
        cfg.get("aliasKey")
            .and_then(Value::as_str)
            .is_some_and(|configured| configured.eq_ignore_ascii_case(&alias_key))
    })
    .await
    {
        Ok((_, true)) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "trigger_selector_ambiguous",
                "Multiple active workflows use this email alias",
                None,
            );
        }
        Ok((None, false)) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No email_received trigger matches this alias",
                None,
            );
        }
        Ok((Some(node), false)) => node,
        Err(_) => return OpResult::internal_error(),
    };

    let dkim_required = resolved
        .node_config
        .get("dkimRequired")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if dkim_required && !parsed.dkim_pass {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "trigger_dkim_required",
            "Inbound email failed the DKIM check",
            None,
        );
    }
    if let Some(domains) = resolved
        .node_config
        .get("fromDomains")
        .and_then(Value::as_array)
        .filter(|d| !d.is_empty())
    {
        let sender_domain = from
            .rsplit_once('@')
            .map(|(_, after)| after.to_ascii_lowercase())
            .unwrap_or_default();
        let allowed = domains
            .iter()
            .filter_map(Value::as_str)
            .any(|listed| listed.eq_ignore_ascii_case(&sender_domain));
        if !allowed {
            return OpResult::error(
                StatusCode::FORBIDDEN,
                "trigger_dkim_required",
                "Sender domain is not in the allow-list",
                None,
            );
        }
    }

    let mut dedupe_key = String::new();
    let mut event_id = Uuid::new_v4().to_string();
    if !message_id.is_empty() {
        dedupe_key = format!("email:{message_id}");
        event_id = format!(
            "email-{}",
            short_hash(&format!("{}\x00{dedupe_key}", ctx.org_id), 40)
        );
        if let Ok(Some(prior)) =
            db_ti::find_trigger_event_by_dedupe(pool, &ctx.org_id, &dedupe_key).await
            && prior.status != "received"
        {
            return duplicate_result(&prior);
        }
    }

    let received_at = if parsed.received_at.trim().is_empty() {
        Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
    } else {
        parsed.received_at.trim().to_owned()
    };
    let Ok(stored_attachments) = offload_email_attachments(
        pool,
        &ctx.org_id,
        &event_id,
        &parsed.attachments,
        parsed.attachment_bodies.as_ref(),
    )
    .await
    else {
        return OpResult::internal_error();
    };

    let mut event_payload = Map::new();
    event_payload.insert("aliasKey".to_owned(), json!(alias_key));
    event_payload.insert("from".to_owned(), json!(from));
    event_payload.insert("to".to_owned(), json!(parsed.to));
    event_payload.insert("subject".to_owned(), json!(parsed.subject));
    event_payload.insert("body".to_owned(), json!(parsed.body));
    event_payload.insert("dkimPass".to_owned(), json!(parsed.dkim_pass));
    event_payload.insert("messageId".to_owned(), json!(message_id));
    event_payload.insert("attachments".to_owned(), Value::Array(stored_attachments));
    event_payload.insert("receivedAt".to_owned(), json!(received_at));

    let expected_node_id = resolved.node_id.clone();
    ingest_trigger_event_core(
        state,
        pool,
        TriggerIngestRequest {
            org_id: &ctx.org_id,
            auth_ctx: ctx,
            created_by: &ctx.user_id,
            workflow_id: &resolved.workflow_id,
            trigger_type: "email_received",
            event_payload,
            dedupe_key,
            event_id,
            no_match: OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No email_received trigger matches this alias",
                None,
            ),
        },
        move |wf, no_match| {
            match_trigger_node_by_id(wf, &expected_node_id, "email_received", no_match)
        },
        |_, _| None,
    )
    .await
}

/* --------------------- 4. File Dropped Trigger Ingest --------------------- */

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileIngestBody {
    #[serde(default)]
    bucket: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    size_bytes: f64,
    #[serde(default)]
    content_type: String,
    #[serde(default)]
    etag: String,
    #[serde(default)]
    event_name: String,
    #[serde(default)]
    received_at: String,
}

pub async fn ingest_file_v1(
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
        TRIGGER_INGEST_GATE,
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
        file_ingest_core(&state, pool, &ctx, body).await,
    )
}

async fn file_ingest_core(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    body: Body,
) -> OpResult {
    let Ok(bytes) = to_bytes(body, TRIGGER_INGEST_MAX_JSON_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid file-dropped payload",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<FileIngestBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid file-dropped payload",
            None,
        );
    };
    let bucket = parsed.bucket.trim().to_owned();
    let key = parsed.key.trim().to_owned();
    if bucket.is_empty() || bucket.len() > 256 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "bucket must be 1..256 characters",
            None,
        );
    }
    if key.is_empty() || key.len() > 2048 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "key must be 1..2048 characters",
            None,
        );
    }
    if parsed.size_bytes < 0.0
        || parsed.content_type.len() > 256
        || parsed.etag.len() > 256
        || parsed.event_name.len() > 256
        || parsed.received_at.len() > 64
    {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "file event field exceeds its cap",
            None,
        );
    }
    if serde_json::to_vec(&parsed).map_or(true, |b| b.len() > FILE_METADATA_MAX_BYTES) {
        return OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "trigger_payload_too_large",
            "File event metadata exceeds the cap",
            None,
        );
    }

    let resolved = match resolve_unique_trigger_node(pool, &ctx.org_id, "file_dropped", |cfg| {
        if validate_file_dropped_config(cfg).is_err() {
            return false;
        }
        if cfg.get("bucket").and_then(Value::as_str) != Some(bucket.as_str()) {
            return false;
        }
        if let Some(prefix) = cfg
            .get("prefix")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && !key.starts_with(prefix)
        {
            return false;
        }
        if let Some(exts) = cfg
            .get("extensions")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            let ext = key
                .rsplit_once('.')
                .map(|(_, after)| after.to_ascii_lowercase())
                .unwrap_or_default();
            return exts
                .iter()
                .filter_map(Value::as_str)
                .any(|listed| listed.eq_ignore_ascii_case(&ext));
        }
        true
    })
    .await
    {
        Ok((_, true)) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "trigger_selector_ambiguous",
                "Multiple active workflows match this file selector",
                None,
            );
        }
        Ok((None, false)) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No file_dropped trigger matches this object",
                None,
            );
        }
        Ok((Some(node), false)) => node,
        Err(_) => return OpResult::internal_error(),
    };

    let received_at = if parsed.received_at.trim().is_empty() {
        Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
    } else {
        parsed.received_at.trim().to_owned()
    };
    let mut event_payload = Map::new();
    event_payload.insert("bucket".to_owned(), json!(bucket));
    event_payload.insert("key".to_owned(), json!(key));
    event_payload.insert("sizeBytes".to_owned(), json!(parsed.size_bytes));
    event_payload.insert("contentType".to_owned(), json!(parsed.content_type));
    event_payload.insert("etag".to_owned(), json!(parsed.etag));
    event_payload.insert("eventName".to_owned(), json!(parsed.event_name));
    event_payload.insert("receivedAt".to_owned(), json!(received_at));

    let expected_node_id = resolved.node_id.clone();
    ingest_trigger_event_core(
        state,
        pool,
        TriggerIngestRequest {
            org_id: &ctx.org_id,
            auth_ctx: ctx,
            created_by: &ctx.user_id,
            workflow_id: &resolved.workflow_id,
            trigger_type: "file_dropped",
            event_payload,
            dedupe_key: format!("file:{bucket}:{key}:{}", parsed.etag),
            event_id: String::new(),
            no_match: OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No file_dropped trigger matches this object",
                None,
            ),
        },
        move |wf, no_match| {
            match_trigger_node_by_id(wf, &expected_node_id, "file_dropped", no_match)
        },
        |_, _| None,
    )
    .await
}

/* --------------------- 5. MCP Server Event Trigger Ingest ----------------- */

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct McpIngestBody {
    #[serde(default)]
    connection_alias: String,
    #[serde(default)]
    resource_uri: String,
    #[serde(default)]
    event_type: String,
    #[serde(default)]
    payload: Option<Map<String, Value>>,
    #[serde(default)]
    received_at: String,
}

pub async fn ingest_mcp_v1(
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
        TRIGGER_INGEST_GATE,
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
        mcp_ingest_core(&state, pool, &ctx, body).await,
    )
}

async fn mcp_ingest_core(
    state: &AppState,
    pool: &PgPool,
    ctx: &AuthContext,
    body: Body,
) -> OpResult {
    let Ok(bytes) = to_bytes(body, TRIGGER_INGEST_MAX_JSON_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid MCP server-event payload",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<McpIngestBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "Invalid MCP server-event payload",
            None,
        );
    };
    let alias = parsed.connection_alias.trim().to_owned();
    let resource_uri = parsed.resource_uri.trim().to_owned();
    let event_type = parsed.event_type.trim().to_owned();
    if alias.is_empty() || alias.len() > 128 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "connectionAlias must be 1..128 characters",
            None,
        );
    }
    if resource_uri.is_empty() || resource_uri.len() > 2048 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "resourceUri must be 1..2048 characters",
            None,
        );
    }
    if event_type.is_empty() || event_type.len() > 128 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "eventType must be 1..128 characters",
            None,
        );
    }
    if parsed.received_at.len() > 64 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "trigger_invalid_payload",
            "receivedAt must be at most 64 characters",
            None,
        );
    }
    if let Some(ref p) = parsed.payload
        && serde_json::to_vec(p).map_or(true, |b| b.len() > MCP_EVENT_PAYLOAD_MAX_BYTES)
    {
        return OpResult::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "trigger_payload_too_large",
            "MCP resource payload exceeds the cap",
            None,
        );
    }

    let resolved = match resolve_unique_trigger_node(pool, &ctx.org_id, "mcp_server_event", |cfg| {
        if validate_mcp_server_event_config(cfg).is_err() {
            return false;
        }
        if cfg.get("connectionAlias").and_then(Value::as_str) != Some(alias.as_str())
            || cfg.get("resourceUri").and_then(Value::as_str) != Some(resource_uri.as_str())
        {
            return false;
        }
        if let Some(types) = cfg
            .get("eventTypes")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            return types
                .iter()
                .filter_map(Value::as_str)
                .any(|listed| listed == event_type);
        }
        true
    })
    .await
    {
        Ok((_, true)) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "trigger_selector_ambiguous",
                "Multiple active workflows match this MCP event selector",
                None,
            );
        }
        Ok((None, false)) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No mcp_server_event trigger matches this notification",
                None,
            );
        }
        Ok((Some(node), false)) => node,
        Err(_) => return OpResult::internal_error(),
    };

    let received_at = if parsed.received_at.trim().is_empty() {
        Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
    } else {
        parsed.received_at.trim().to_owned()
    };
    let mut event_payload = Map::new();
    event_payload.insert("connectionAlias".to_owned(), json!(alias));
    event_payload.insert("resourceUri".to_owned(), json!(resource_uri));
    event_payload.insert("eventType".to_owned(), json!(event_type));
    event_payload.insert(
        "payload".to_owned(),
        Value::Object(parsed.payload.unwrap_or_default()),
    );
    event_payload.insert("receivedAt".to_owned(), json!(received_at));

    let expected_node_id = resolved.node_id.clone();
    ingest_trigger_event_core(
        state,
        pool,
        TriggerIngestRequest {
            org_id: &ctx.org_id,
            auth_ctx: ctx,
            created_by: &ctx.user_id,
            workflow_id: &resolved.workflow_id,
            trigger_type: "mcp_server_event",
            event_payload,
            dedupe_key: String::new(),
            event_id: String::new(),
            no_match: OpResult::error(
                StatusCode::NOT_FOUND,
                "trigger_no_matching_node",
                "No mcp_server_event trigger matches this notification",
                None,
            ),
        },
        move |wf, no_match| {
            match_trigger_node_by_id(wf, &expected_node_id, "mcp_server_event", no_match)
        },
        |_, _| None,
    )
    .await
}

/* --------------------- 6. Public Signed Inbound Webhooks ------------------ */

fn log_webhook_rejection(provider: &str, workflow_id: &str, node_id: &str, reason: &str) {
    let p = truncate_utf8_bytes(provider, WEBHOOK_REJECTION_LOG_FIELD_MAX_BYTES);
    let w = truncate_utf8_bytes(workflow_id, WEBHOOK_REJECTION_LOG_FIELD_MAX_BYTES);
    let n = truncate_utf8_bytes(node_id, WEBHOOK_REJECTION_LOG_FIELD_MAX_BYTES);
    if matches!(
        reason,
        "unknown_provider" | "precheck_failed" | "body_read_failed"
    ) {
        tracing::debug!(
            provider = p,
            workflowId = w,
            nodeId = n,
            reason,
            "inbound webhook rejected"
        );
    } else {
        tracing::warn!(
            provider = p,
            workflowId = w,
            nodeId = n,
            reason,
            "inbound webhook rejected"
        );
    }
}

fn inbound_webhook_node_config(
    wf: &Workflow,
    node_id: &str,
    provider_name: &str,
) -> Option<(String, Vec<String>)> {
    for node in &wf.nodes {
        if node.id != node_id || node.node_type != "webhook_received" {
            continue;
        }
        if validate_webhook_received_config(&node.config).is_err() {
            return None;
        }
        if resolve_webhook_provider(&node.config).ok().as_deref() != Some(provider_name) {
            return None;
        }
        let cred = node
            .config
            .get("webhookCredential")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let allowed = resolve_webhook_allowed_events(&node.config).unwrap_or_default();
        return Some((cred.to_owned(), allowed));
    }
    None
}

async fn resolve_webhook_credential_secret(
    state: &AppState,
    pool: &PgPool,
    org_id: &str,
    credential_kind: &str,
    credential_name: &str,
    now: DateTime<Utc>,
) -> Result<Option<String>, &'static str> {
    let cred = db_ti::get_webhook_credential_by_name_and_kind(
        pool,
        org_id,
        credential_kind,
        credential_name.trim(),
    )
    .await
    .map_err(|_| "db_error")?;
    let Some(cred) = cred else {
        return Ok(None);
    };
    if cred.expires_at.is_some_and(|exp| exp <= now) {
        return Ok(None);
    }
    resolve_credential_secret_ref_checked(
        pool,
        state.master_keys.as_ref(),
        org_id,
        &cred.secret_ref,
    )
    .await
}

pub async fn inbound_webhook_callback(
    State(state): State<AppState>,
    Path((provider_name, workflow_id, node_id)): Path<(String, String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let rejected = OpResult::error(
        StatusCode::FORBIDDEN,
        "inbound_webhook_rejected",
        "Webhook request rejected",
        None,
    );
    let Some(adapter) = WebhookProviderKind::parse(provider_name.trim()) else {
        log_webhook_rejection(&provider_name, &workflow_id, &node_id, "unknown_provider");
        return write_unversioned(rejected);
    };
    let hdrs = header_pairs(&headers);
    if !adapter.precheck(&hdrs) {
        log_webhook_rejection(adapter.name(), &workflow_id, &node_id, "precheck_failed");
        return write_unversioned(rejected);
    }

    let raw_bytes = match read_raw_body_bounded(body, INBOUND_WEBHOOK_BODY_MAX_BYTES).await {
        Ok(b) => b,
        Err(resp) => {
            log_webhook_rejection(adapter.name(), &workflow_id, &node_id, "body_read_failed");
            return write_unversioned(resp);
        }
    };
    let raw_body = String::from_utf8_lossy(&raw_bytes).into_owned();

    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let org_id = match db_ti::resolve_public_callback_workflow_org(pool, &workflow_id).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            log_webhook_rejection(adapter.name(), &workflow_id, &node_id, "workflow_not_found");
            return write_unversioned(rejected);
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let now = Utc::now();

    let mut current_credential = String::new();
    let mut current_configured = false;
    let mut current_invalid = false;
    let mut current_resolution_failed = false;

    match db_rl::get_latest_workflow_version_dag(pool, &org_id, &workflow_id).await {
        Ok(Some(ver)) => match parse_workflow(ver.dag_json.0.get().as_bytes()) {
            Ok(wf) => {
                for node in &wf.nodes {
                    if node.id != node_id || node.node_type != "webhook_received" {
                        continue;
                    }
                    if resolve_webhook_provider(&node.config).ok().as_deref()
                        != Some(adapter.name())
                    {
                        continue;
                    }
                    current_configured = true;
                    if validate_webhook_received_config(&node.config).is_err() {
                        current_invalid = true;
                        break;
                    }
                    if let Some((cred, _)) =
                        inbound_webhook_node_config(&wf, &node_id, adapter.name())
                    {
                        current_credential = cred;
                    }
                    break;
                }
            }
            Err(_) => current_resolution_failed = true,
        },
        Ok(None) => {}
        Err(_) => current_resolution_failed = true,
    }

    let mut current_verified = false;
    let mut current_reason = "";
    if !current_credential.is_empty() {
        match resolve_webhook_credential_secret(
            &state,
            pool,
            &org_id,
            adapter.credential_kind(),
            &current_credential,
            now,
        )
        .await
        {
            Ok(Some(secret)) => {
                if adapter.verify(&hdrs, &raw_body, &secret, now) {
                    current_verified = true;
                } else {
                    current_reason = "invalid_signature";
                }
            }
            Ok(None) => current_reason = "credential_unavailable",
            Err(_) => current_resolution_failed = true,
        }
    }

    // Preserve captured logical credential binding for retries of already-accepted deliveries.
    let routing_event_id = adapter.routing_event_id(&hdrs, &raw_body);
    let mut captured_credential = String::new();
    let mut accepted = false;
    if !routing_event_id.is_empty() {
        let dedupe_key =
            inbound_webhook_dedupe_key(adapter.name(), &workflow_id, &node_id, &routing_event_id);
        match db_ti::find_trigger_event_by_dedupe(pool, &org_id, &dedupe_key).await {
            Ok(Some(existing)) => {
                if existing.org_id != org_id
                    || existing.workflow_id.as_deref() != Some(workflow_id.as_str())
                    || existing.trigger_type != "webhook_received"
                    || existing.node_id != node_id
                {
                    return write_unversioned(OpResult::internal_error());
                }
                let Ok(Some(ver)) = db_ti::get_workflow_version_with_workflow_id(
                    pool,
                    &existing.workflow_version_id,
                    &org_id,
                )
                .await
                else {
                    return write_unversioned(OpResult::internal_error());
                };
                if ver.workflow_id != workflow_id {
                    return write_unversioned(OpResult::internal_error());
                }
                let Ok(wf) = parse_workflow(ver.dag_json.0.get().as_bytes()) else {
                    return write_unversioned(OpResult::internal_error());
                };
                let Some((cred, _)) = inbound_webhook_node_config(&wf, &node_id, adapter.name())
                else {
                    return write_unversioned(OpResult::internal_error());
                };
                captured_credential = cred;
                accepted = true;
            }
            Ok(None) => {}
            Err(_) => return write_unversioned(OpResult::internal_error()),
        }
    }

    let verified_credential = if accepted {
        match resolve_webhook_credential_secret(
            &state,
            pool,
            &org_id,
            adapter.credential_kind(),
            &captured_credential,
            now,
        )
        .await
        {
            Ok(Some(secret)) if adapter.verify(&hdrs, &raw_body, &secret, now) => {
                captured_credential
            }
            Ok(Some(_)) => {
                log_webhook_rejection(
                    adapter.name(),
                    &workflow_id,
                    &node_id,
                    "captured_invalid_signature",
                );
                return write_unversioned(rejected);
            }
            Ok(None) => {
                log_webhook_rejection(
                    adapter.name(),
                    &workflow_id,
                    &node_id,
                    "captured_credential_unavailable",
                );
                return write_unversioned(rejected);
            }
            Err(_) => return write_unversioned(OpResult::internal_error()),
        }
    } else if current_resolution_failed {
        return write_unversioned(OpResult::internal_error());
    } else if !current_verified {
        let reason = if current_invalid {
            "invalid_config"
        } else if !current_configured {
            "node_not_found"
        } else if !current_reason.is_empty() {
            current_reason
        } else {
            "invalid_signature"
        };
        log_webhook_rejection(adapter.name(), &workflow_id, &node_id, reason);
        return write_unversioned(rejected);
    } else {
        current_credential
    };

    if verified_credential.is_empty() {
        log_webhook_rejection(adapter.name(), &workflow_id, &node_id, "invalid_signature");
        return write_unversioned(rejected);
    }

    let event = match adapter.parse_event(&hdrs, &raw_body, now) {
        Ok(ev) => ev,
        Err(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "inbound_webhook_invalid_request",
                "invalid webhook payload",
                None,
            ));
        }
    };

    let actor = format!("system:webhook:{}", adapter.name());
    let auth_ctx = AuthContext {
        org_id: org_id.clone(),
        user_id: actor.clone(),
        mode: Mode::ServiceToken,
        source: Source::Service,
        service_token_suffix: String::new(),
        browser_session_id: String::new(),
        membership_role: String::new(),
        email: String::new(),
    };
    let expected_node_id = node_id.clone();
    let expected_cred = verified_credential.clone();
    let ev_type = event.event_type.clone();

    let result = ingest_trigger_event_core(
        &state,
        pool,
        TriggerIngestRequest {
            org_id: &org_id,
            auth_ctx: &auth_ctx,
            created_by: &actor,
            workflow_id: &workflow_id,
            trigger_type: "webhook_received",
            event_payload: event.payload,
            dedupe_key: inbound_webhook_dedupe_key(
                adapter.name(),
                &workflow_id,
                &node_id,
                &event.event_id,
            ),
            event_id: inbound_webhook_trigger_event_id(
                &org_id,
                adapter.name(),
                &workflow_id,
                &node_id,
                &event.event_id,
            ),
            no_match: rejected,
        },
        move |wf, no_match| {
            let Some((cfg_cred, _)) =
                inbound_webhook_node_config(wf, &expected_node_id, adapter.name())
            else {
                return Err(no_match);
            };
            if cfg_cred != expected_cred {
                return Err(no_match);
            }
            Ok(expected_node_id.clone())
        },
        move |wf, matched_node_id| {
            let (_, allowed) = inbound_webhook_node_config(wf, matched_node_id, adapter.name())?;
            let ignored = if allowed.is_empty() {
                adapter.ignored_by_default(&ev_type)
            } else {
                !event_matches_allowed(&ev_type, &allowed)
            };
            if ignored {
                Some(OpResult::ok(&json!({
                    "ok": true,
                    "ignored": true,
                    "eventType": ev_type,
                })))
            } else {
                None
            }
        },
    )
    .await;
    write_unversioned(result)
}

/* --------------------- 7. Public Signed PagerDuty Webhook ----------------- */

fn pagerduty_node_credential(wf: &Workflow, node_id: &str) -> Option<String> {
    for node in &wf.nodes {
        if node.id != node_id
            || node.node_type != "pagerduty_incident"
            || validate_pagerduty_incident_config(&node.config).is_err()
        {
            continue;
        }
        return node
            .config
            .get("webhookCredential")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    None
}

pub async fn pagerduty_callback(
    State(state): State<AppState>,
    Path((workflow_id, node_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let rejected = OpResult::error(
        StatusCode::FORBIDDEN,
        "pagerduty_webhook_rejected",
        "Webhook request rejected",
        None,
    );
    let hdrs = header_pairs(&headers);
    if !precheck_pagerduty_signature(&hdrs) {
        log_webhook_rejection("pagerduty", &workflow_id, &node_id, "precheck_failed");
        return write_unversioned(rejected);
    }

    let raw_bytes = match read_raw_body_bounded(body, PAGERDUTY_WEBHOOK_BODY_MAX_BYTES).await {
        Ok(b) => b,
        Err(resp) => {
            log_webhook_rejection("pagerduty", &workflow_id, &node_id, "body_read_failed");
            return write_unversioned(resp);
        }
    };
    let raw_body = String::from_utf8_lossy(&raw_bytes).into_owned();

    let Some(pool) = state.auth.as_ref().map(|a| a.pool()) else {
        return write_unversioned(OpResult::internal_error());
    };
    let org_id = match db_ti::resolve_public_callback_workflow_org(pool, &workflow_id).await {
        Ok(Some(id)) => id,
        Ok(None) => {
            log_webhook_rejection("pagerduty", &workflow_id, &node_id, "workflow_not_found");
            return write_unversioned(rejected);
        }
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let sig_header = headers
        .get("x-pagerduty-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let now = Utc::now();

    let mut current_credential = String::new();
    let mut current_configured = false;
    let mut current_invalid = false;
    let mut current_resolution_failed = false;

    match db_rl::get_latest_workflow_version_dag(pool, &org_id, &workflow_id).await {
        Ok(Some(ver)) => match parse_workflow(ver.dag_json.0.get().as_bytes()) {
            Ok(wf) => {
                for node in &wf.nodes {
                    if node.id == node_id && node.node_type == "pagerduty_incident" {
                        current_configured = true;
                        if validate_pagerduty_incident_config(&node.config).is_err() {
                            current_invalid = true;
                            break;
                        }
                        if let Some(c) = node
                            .config
                            .get("webhookCredential")
                            .and_then(Value::as_str)
                            .map(str::trim)
                        {
                            current_credential = c.to_owned();
                        }
                        break;
                    }
                }
            }
            Err(_) => current_resolution_failed = true,
        },
        Ok(None) => {}
        Err(_) => current_resolution_failed = true,
    }

    let mut current_verified = false;
    let mut current_reason = "";
    if !current_credential.is_empty() {
        match resolve_webhook_credential_secret(
            &state,
            pool,
            &org_id,
            "pagerduty_webhook_secret",
            &current_credential,
            now,
        )
        .await
        {
            Ok(Some(secret)) => {
                if verify_pagerduty_signature(&raw_body, sig_header, &secret) {
                    current_verified = true;
                } else {
                    current_reason = "invalid_signature";
                }
            }
            Ok(None) => current_reason = "credential_unavailable",
            Err(_) => current_resolution_failed = true,
        }
    }

    let routing_id = parse_pagerduty_routing_event_id(&raw_body);
    let mut captured_credential = String::new();
    let mut accepted = false;
    if !routing_id.is_empty() {
        let dedupe_key = format!("pagerduty:{workflow_id}:{node_id}:{routing_id}");
        match db_ti::find_trigger_event_by_dedupe(pool, &org_id, &dedupe_key).await {
            Ok(Some(existing)) => {
                if existing.org_id != org_id
                    || existing.workflow_id.as_deref() != Some(workflow_id.as_str())
                    || existing.trigger_type != "pagerduty_incident"
                    || existing.node_id != node_id
                {
                    return write_unversioned(OpResult::internal_error());
                }
                let Ok(Some(ver)) = db_ti::get_workflow_version_with_workflow_id(
                    pool,
                    &existing.workflow_version_id,
                    &org_id,
                )
                .await
                else {
                    return write_unversioned(OpResult::internal_error());
                };
                if ver.workflow_id != workflow_id {
                    return write_unversioned(OpResult::internal_error());
                }
                let Ok(wf) = parse_workflow(ver.dag_json.0.get().as_bytes()) else {
                    return write_unversioned(OpResult::internal_error());
                };
                let Some(cred) = pagerduty_node_credential(&wf, &node_id) else {
                    return write_unversioned(OpResult::internal_error());
                };
                captured_credential = cred;
                accepted = true;
            }
            Ok(None) => {}
            Err(_) => return write_unversioned(OpResult::internal_error()),
        }
    }

    let verified_credential = if accepted {
        match resolve_webhook_credential_secret(
            &state,
            pool,
            &org_id,
            "pagerduty_webhook_secret",
            &captured_credential,
            now,
        )
        .await
        {
            Ok(Some(secret)) if verify_pagerduty_signature(&raw_body, sig_header, &secret) => {
                captured_credential
            }
            Ok(Some(_)) => {
                log_webhook_rejection(
                    "pagerduty",
                    &workflow_id,
                    &node_id,
                    "captured_invalid_signature",
                );
                return write_unversioned(rejected);
            }
            Ok(None) => {
                log_webhook_rejection(
                    "pagerduty",
                    &workflow_id,
                    &node_id,
                    "captured_credential_unavailable",
                );
                return write_unversioned(rejected);
            }
            Err(_) => return write_unversioned(OpResult::internal_error()),
        }
    } else if current_resolution_failed {
        return write_unversioned(OpResult::internal_error());
    } else if !current_verified {
        let reason = if current_invalid {
            "invalid_config"
        } else if !current_configured {
            "node_not_found"
        } else if !current_reason.is_empty() {
            current_reason
        } else {
            "invalid_signature"
        };
        log_webhook_rejection("pagerduty", &workflow_id, &node_id, reason);
        return write_unversioned(rejected);
    } else {
        current_credential
    };

    if verified_credential.is_empty() {
        log_webhook_rejection("pagerduty", &workflow_id, &node_id, "invalid_signature");
        return write_unversioned(rejected);
    }

    let Some(event) = parse_pagerduty_webhook_body(&raw_body) else {
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "pagerduty_invalid_request",
            "invalid PagerDuty webhook payload",
            None,
        ));
    };

    let received_at = format_rfc3339_nano(now);
    let mut event_payload = Map::new();
    event_payload.insert("eventId".to_owned(), json!(event.event_id));
    event_payload.insert("eventType".to_owned(), json!(event.event_type));
    event_payload.insert("incidentId".to_owned(), json!(event.incident_id));
    event_payload.insert("incidentTitle".to_owned(), json!(event.incident_title));
    event_payload.insert("serviceId".to_owned(), json!(event.service_id));
    event_payload.insert("urgency".to_owned(), json!(event.urgency));
    event_payload.insert("occurredAt".to_owned(), json!(event.occurred_at));
    event_payload.insert("receivedAt".to_owned(), json!(received_at));

    let auth_ctx = AuthContext {
        org_id: org_id.clone(),
        user_id: "system:pagerduty".to_owned(),
        mode: Mode::ServiceToken,
        source: Source::Service,
        service_token_suffix: String::new(),
        browser_session_id: String::new(),
        membership_role: String::new(),
        email: String::new(),
    };
    let expected_node_id = node_id.clone();
    let expected_cred = verified_credential.clone();

    let result = ingest_trigger_event_core(
        &state,
        pool,
        TriggerIngestRequest {
            org_id: &org_id,
            auth_ctx: &auth_ctx,
            created_by: "system:pagerduty",
            workflow_id: &workflow_id,
            trigger_type: "pagerduty_incident",
            event_payload,
            dedupe_key: format!("pagerduty:{workflow_id}:{node_id}:{}", event.event_id),
            event_id: pagerduty_trigger_event_id(&org_id, &workflow_id, &node_id, &event.event_id),
            no_match: rejected,
        },
        move |wf, no_match| match pagerduty_node_credential(wf, &expected_node_id) {
            Some(c) if c == expected_cred => Ok(expected_node_id.clone()),
            _ => Err(no_match),
        },
        |_, _| None,
    )
    .await;
    write_unversioned(result)
}
