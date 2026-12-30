//! Alert dispatcher (cooldown-deduped webhook & Slack Block Kit interactive card delivery)
//! and post-failure workflow circuit-breaker evaluation.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{Duration as ChronoDuration, Utc};
use http::Method;
use janusly_core::alerts_core::{
    alert_policy_matches, alert_url_usable, build_slack_alert_payload, is_valid_alert_trigger,
};
use janusly_core::orgconfig::{get_definition, resolve_one};
use janusly_core::secretstore::CredentialMasterKeyRing;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row_tx};
use janusly_db::dag_worker as db_dw;
use janusly_db::engine_extras as db_ex;
use janusly_db::trigger_ingest as db_ti;
use janusly_db::workflow_meta as db_meta;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::routes::credentials::resolve_credential_secret_ref;

const MAX_CONCURRENT_ALERT_DELIVERIES: usize = 32;
const ALERT_DELIVERY_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_CIRCUIT_BREAKER_THRESHOLD: i64 = 5;

/// Evaluates every enabled alert policy for `(org_id, trigger)`, claims cooldown-deduped
/// slots under PostgreSQL advisory locks, and delivers channels in parallel.
/// Never returns an error so alerting cannot break primary producers.
pub async fn dispatch_alert(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    trigger: &str,
    payload: Map<String, Value>,
) {
    if !is_valid_alert_trigger(trigger) {
        return;
    }
    let policies = match db_ex::list_enabled_alert_policies(pool, org_id, trigger).await {
        Ok(p) => p,
        Err(err) => {
            tracing::warn!(trigger = %trigger, error = %err, "alert policy scan failed");
            return;
        }
    };
    if policies.is_empty() {
        return;
    }

    let dedupe_key = payload
        .get("dedupeKey")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(trigger)
        .to_owned();
    let payload_val = Value::Object(payload.clone());
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_ALERT_DELIVERIES));
    let mut tasks = Vec::new();

    for policy in policies {
        let params_map = policy.parameters.0.as_object().cloned().unwrap_or_default();
        if !alert_policy_matches(trigger, &params_map, &payload) {
            continue;
        }
        let since = Utc::now() - ChronoDuration::seconds(i64::from(policy.cooldown_seconds));
        let dispatch_id = Uuid::new_v4().to_string();
        if !claim_alert_dispatch(
            pool,
            &dispatch_id,
            org_id,
            &policy.id,
            &dedupe_key,
            since,
            &payload_val,
        )
        .await
        {
            continue;
        }
        let pool_c = pool.clone();
        let keys_c = master_keys.cloned();
        let org_c = org_id.to_owned();
        let trigger_c = trigger.to_owned();
        let payload_c = payload.clone();
        let sem_c = semaphore.clone();
        tasks.push(tokio::spawn(async move {
            deliver_alert(
                &pool_c,
                keys_c.as_ref(),
                &dispatch_id,
                &org_c,
                &trigger_c,
                &policy,
                &payload_c,
                sem_c,
            )
            .await;
        }));
    }

    for task in tasks {
        let _ = task.await;
    }
}

async fn claim_alert_dispatch(
    pool: &PgPool,
    dispatch_id: &str,
    org_id: &str,
    policy_id: &str,
    dedupe_key: &str,
    since: chrono::DateTime<Utc>,
    payload: &Value,
) -> bool {
    let Ok(mut tx) = pool.begin().await else {
        return false;
    };
    let lock_key = format!("{org_id}|{policy_id}|{dedupe_key}");
    if db_ex::acquire_alert_dedupe_lock_tx(&mut tx, &lock_key)
        .await
        .is_err()
    {
        return false;
    }
    let claimed = match db_ex::claim_alert_dispatch_tx(
        &mut tx,
        dispatch_id,
        org_id,
        policy_id,
        dedupe_key,
        payload,
        since,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return false,
    };
    if claimed == 0 {
        return false;
    }
    tx.commit().await.is_ok()
}

#[allow(clippy::too_many_arguments)]
async fn deliver_alert(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    dispatch_id: &str,
    org_id: &str,
    trigger: &str,
    policy: &db_ex::AlertPolicyRow,
    payload: &Map<String, Value>,
    semaphore: Arc<Semaphore>,
) {
    let channels: Vec<Map<String, Value>> = policy
        .channels
        .0
        .as_array()
        .map(|arr| arr.iter().filter_map(|v| v.as_object().cloned()).collect())
        .unwrap_or_default();

    let mut handles = Vec::with_capacity(channels.len());
    for channel in channels {
        let pool_c = pool.clone();
        let keys_c = master_keys.cloned();
        let org_c = org_id.to_owned();
        let trigger_c = trigger.to_owned();
        let policy_name = policy.name.clone();
        let payload_c = payload.clone();
        let sem = semaphore.clone();
        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire_owned().await;
            let channel_type = channel
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            match deliver_alert_channel(
                &pool_c,
                keys_c.as_ref(),
                &org_c,
                &trigger_c,
                &policy_name,
                &channel_type,
                &channel,
                &payload_c,
            )
            .await
            {
                None => json!({ "type": channel_type, "status": "delivered" }),
                Some(code) => json!({
                    "type": channel_type,
                    "status": "failed",
                    "error": code,
                }),
            }
        }));
    }

    let mut results = Vec::with_capacity(handles.len());
    for h in handles {
        match h.await {
            Ok(v) => results.push(v),
            Err(_) => results.push(json!({
                "type": "unknown",
                "status": "failed",
                "error": "delivery_failed",
            })),
        }
    }

    let delivered = results
        .iter()
        .any(|r| r.get("status").and_then(Value::as_str) == Some("delivered"));
    let outcome = if delivered { "delivered" } else { "failed" };
    let results_val = Value::Array(results);
    let _ = tokio::time::timeout(
        Duration::from_secs(1),
        db_ex::settle_alert_dispatch(pool, dispatch_id, outcome, &results_val),
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn deliver_alert_channel(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    trigger: &str,
    policy_name: &str,
    channel_type: &str,
    channel: &Map<String, Value>,
    payload: &Map<String, Value>,
) -> Option<String> {
    let params = channel
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match channel_type {
        "webhook" => {
            let hook_url = params.get("url").and_then(Value::as_str).unwrap_or("");
            if !alert_url_usable(hook_url) {
                return Some("delivery_failed".to_owned());
            }
            let body = json!({
                "trigger": trigger,
                "policy": policy_name,
                "payload": Value::Object(payload.clone()),
            });
            alert_http_post(hook_url, &body).await
        }
        "slack" => {
            let cred_name = params
                .get("credential")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if cred_name.is_empty() {
                return Some("dispatcher_unavailable".to_owned());
            }
            let hook_url =
                match resolve_slack_alert_webhook(pool, master_keys, org_id, cred_name).await {
                    Ok(u) => u,
                    Err(code) => return Some(code.to_owned()),
                };
            let mut card_payload = payload.clone();
            if let Some(uid) = payload
                .get("assigneeUserId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && let Ok(ids) = db_ex::list_slack_user_ids_for_member(pool, org_id, uid).await
                && ids.len() == 1
            {
                card_payload.insert("assigneeSlackId".to_owned(), json!(ids[0]));
            }
            let card = build_slack_alert_payload(trigger, policy_name, &card_payload);
            alert_http_post(&hook_url, &card).await
        }
        _ => Some("dispatcher_unavailable".to_owned()),
    }
}

async fn resolve_slack_alert_webhook(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    cred_name: &str,
) -> Result<String, &'static str> {
    let row =
        db_ti::get_webhook_credential_by_name_and_kind(pool, org_id, "slack_webhook", cred_name)
            .await
            .map_err(|_| "credential_unavailable")?;
    let Some(row) = row else {
        return Err("credential_not_found");
    };
    if row.expires_at.is_some_and(|exp| exp <= Utc::now()) {
        return Err("credential_expired");
    }
    let url = resolve_credential_secret_ref(pool, master_keys, org_id, &row.secret_ref)
        .await
        .ok_or("credential_unavailable")?;
    if !alert_url_usable(&url) {
        return Err("delivery_failed");
    }
    Ok(url)
}

async fn alert_http_post(url: &str, payload: &Value) -> Option<String> {
    let body = serde_json::to_vec(payload).ok()?;
    let res = fetch_http_target(
        url,
        FetchOptions {
            method: Method::POST,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: Some(body),
            timeout_ms: Some(ALERT_DELIVERY_TIMEOUT_MS),
            max_response_bytes: Some(16 * 1024),
            max_redirects: Some(0),
            disable_redirects: true,
            discard_body: true,
            preview_bytes: None,
            extra_sensitive_headers: Vec::new(),
            dispatched: None,
        },
    )
    .await;
    match res {
        Ok(r) if (200..300).contains(&r.status_code) => None,
        Ok(r) => Some(format!("delivery_http_{}", r.status_code)),
        Err(err) => {
            let msg = err.to_string().to_ascii_lowercase();
            if msg.contains("timeout") || msg.contains("timed out") {
                Some("delivery_timeout".to_owned())
            } else if msg.contains("private") || msg.contains("blocked") {
                Some("delivery_failed".to_owned())
            } else {
                Some("delivery_unreachable".to_owned())
            }
        }
    }
}

/* ---------------------------- Circuit Breaker ----------------------------- */

fn is_circuit_breaker_enabled() -> bool {
    !matches!(
        std::env::var("JANUSLY_CIRCUIT_BREAKER_ENABLED")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "false" | "0" | "off"
    )
}

fn parse_workflow_breaker_knob(val: &Value) -> Option<i64> {
    match val {
        Value::Bool(false) => Some(0),
        Value::Bool(true) => None,
        Value::Number(n) => {
            let v = n.as_i64()?;
            if (2..=100).contains(&v) {
                Some(v)
            } else {
                None
            }
        }
        Value::Object(obj) => {
            if obj.get("enabled").and_then(Value::as_bool) == Some(false) {
                return Some(0);
            }
            obj.get("threshold")
                .and_then(Value::as_i64)
                .filter(|v| (2..=100).contains(v))
        }
        _ => None,
    }
}

async fn resolve_breaker_threshold(
    pool: &PgPool,
    org_id: &str,
    workflow_knob: Option<&Value>,
) -> i64 {
    if let Some(knob) = workflow_knob
        && let Some(explicit) = parse_workflow_breaker_knob(knob)
    {
        return explicit;
    }
    let rows = db_meta::list_org_config_rows(pool, org_id)
        .await
        .unwrap_or_default();
    let mut tenant = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    if let Some(def) = get_definition("runs.circuitBreakerThreshold") {
        let (val, _) = resolve_one(def, &tenant, &lookup_env);
        if let Some(n) = val.as_i64()
            && (2..=100).contains(&n)
        {
            return n;
        }
    }
    DEFAULT_CIRCUIT_BREAKER_THRESHOLD
}

/// Evaluates the consecutive failure streak after one terminal run failure and
/// trips `workflows.status = 'paused_circuit_breaker'` with an atomic audit log
/// and post-commit `workflow.circuit_breaker_tripped` alert.
pub async fn maybe_trip_circuit_breaker(
    pool: &PgPool,
    master_keys: Option<&CredentialMasterKeyRing>,
    org_id: &str,
    workflow_id: &str,
    run_id: &str,
) {
    if workflow_id.is_empty() || !is_circuit_breaker_enabled() {
        return;
    }
    let Ok(Some(run)) = db_dw::get_run_execution(pool, run_id).await else {
        return;
    };
    // A rerun is an operator's attempt, not production traffic: its failure must
    // not pause the workflow, even by re-reading an older streak.
    if run.parent_link_kind.as_deref() == Some("rerun") {
        return;
    }
    let Ok(Some(status)) = db_ex::get_workflow_breaker_status(pool, org_id, workflow_id).await
    else {
        return;
    };
    if status != "active" {
        return;
    }

    let workflow_knob = run
        .input_json
        .and_then(|j| serde_json::from_str::<Value>(j.0.get()).ok())
        .and_then(|v| {
            v.get("workflow")?
                .get("recovery")?
                .get("circuitBreaker")
                .cloned()
        });

    let threshold = resolve_breaker_threshold(pool, org_id, workflow_knob.as_ref()).await;
    if threshold <= 0 {
        return;
    }

    let Ok(statuses) =
        db_ex::count_recent_workflow_run_statuses(pool, org_id, workflow_id, threshold).await
    else {
        return;
    };
    let streak = statuses
        .iter()
        .take_while(|s| s.as_str() == "failed")
        .count() as i64;
    if streak < threshold {
        return;
    }

    let reason = format!("Circuit breaker: {streak} consecutive failed runs");
    let Ok(mut tx) = pool.begin().await else {
        return;
    };
    let tripped = match db_ex::trip_workflow_circuit_breaker_tx(
        &mut tx,
        org_id,
        workflow_id,
        &reason,
    )
    .await
    {
        Ok(n) => n,
        Err(_) => return,
    };
    if tripped == 0 {
        return;
    }
    let audit_id = Uuid::new_v4().to_string();
    let meta = json!({
        "reason": reason,
        "consecutiveFailures": streak,
        "threshold": threshold,
        "runId": run_id,
    });
    if insert_audit_log_row_tx(
        &mut tx,
        NewAuditLog {
            id: &audit_id,
            org_id,
            user_id: Some("circuit-breaker"),
            action: "workflow.circuit_breaker.tripped",
            target_type: Some("workflow"),
            target_id: Some(workflow_id),
            metadata: &meta,
        },
    )
    .await
    .is_err()
    {
        return;
    }
    if tx.commit().await.is_err() {
        return;
    }

    let mut alert_payload = Map::new();
    alert_payload.insert("workflowId".to_owned(), json!(workflow_id));
    alert_payload.insert("consecutiveFailures".to_owned(), json!(streak));
    alert_payload.insert("threshold".to_owned(), json!(threshold));
    alert_payload.insert("runId".to_owned(), json!(run_id));
    alert_payload.insert(
        "dedupeKey".to_owned(),
        json!(format!("breaker:{workflow_id}")),
    );
    dispatch_alert(
        pool,
        master_keys,
        org_id,
        "workflow.circuit_breaker_tripped",
        alert_payload,
    )
    .await;
}
