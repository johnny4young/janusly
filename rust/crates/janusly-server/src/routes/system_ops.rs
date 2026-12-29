use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration as ChronoDuration, Utc};
use flate2::write::GzEncoder;
use flate2::Compression;
use janusly_core::orgconfig::{ai_provider_configured, get_definition, resolve_one};
use janusly_core::rbac::Role;
use janusly_core::signature::{normalize_json, SignatureContext};
use janusly_core::system_ops::{
    classify_worker_fleet_status, etag_matches_if_none_match, negotiate_encoding,
    parse_positive_int_clamped, project_trigger_event_preview,
    resolve_maintenance_queue_lag_warn_seconds, resolve_queue_lag_warn_seconds, strong_etag,
    validate_bulk_dlq_ids, validate_close_reason, BulkDlqIdsError, CLOSE_REASON_MAX_RUNES,
    CLUSTER_MEMBERS_MAX_LIMIT, TRIGGER_EVENTS_DEFAULT_LIMIT, TRIGGER_EVENTS_MAX_LIMIT,
    WORKER_STALE_AFTER_SECS,
};
use janusly_core::wire::format_millis_utc;
use janusly_db::credentials::{insert_audit_log_row, insert_audit_log_row_tx, NewAuditLog};
use janusly_db::recovery as db_rec;
use janusly_db::system_ops as db_sys;
use janusly_db::workflow_meta as db_meta;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sqlx::PgPool;
use tokio::sync::Mutex;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 2 << 20;
const QUEUE_SNAPSHOT_TTL: Duration = Duration::from_secs(5);
const QUEUE_SNAPSHOT_FAILURE_TTL: Duration = Duration::from_secs(1);
const QUEUE_SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

const ADMIN_SYSTEM_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};
const DLQ_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("dlq.read"),
};
const RECOVERY_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("recovery.write"),
};
const TRIGGER_EVENTS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};
const AUTH_ONLY_GATE: RouteGate = RouteGate {
    role: None,
    permission: None,
};

const OPENAPI_BYTES: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../contract/openapi.json"));

static OPENAPI_ETAG: OnceLock<String> = OnceLock::new();
static OPENAPI_GZIP: OnceLock<(Vec<u8>, String)> = OnceLock::new();

fn openapi_etag() -> &'static str {
    OPENAPI_ETAG.get_or_init(|| strong_etag(OPENAPI_BYTES))
}

fn openapi_gzip() -> &'static (Vec<u8>, String) {
    OPENAPI_GZIP.get_or_init(|| {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
        let _ = encoder.write_all(OPENAPI_BYTES);
        let compressed = encoder.finish().unwrap_or_default();
        let etag = strong_etag(&compressed);
        (compressed, etag)
    })
}

#[derive(Debug, Clone)]
pub struct QueueSnapshot {
    pub waiting: i32,
    pub active: i32,
    pub oldest_waiting_seconds: Option<i64>,
    pub warn_seconds: i64,
}

#[derive(Default)]
struct QueueCacheInner {
    snapshot: Option<QueueSnapshot>,
    fetched_at: Option<Instant>,
    failed: bool,
}

// Coalesces queue health reads so one flight queries Postgres at a time,
// caching successes for 5s and failures for 1s under a 2s query timeout.
#[derive(Clone, Default)]
pub struct QueueHealthCache {
    inner: Arc<Mutex<QueueCacheInner>>,
}

impl QueueHealthCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get(&self, pool: &PgPool) -> Option<QueueSnapshot> {
        let mut guard = self.inner.lock().await;
        let ttl = if guard.failed {
            QUEUE_SNAPSHOT_FAILURE_TTL
        } else {
            QUEUE_SNAPSHOT_TTL
        };
        if let Some(fetched) = guard.fetched_at
            && fetched.elapsed() < ttl
        {
            return guard.snapshot.clone();
        }
        let res = tokio::time::timeout(QUEUE_SNAPSHOT_TIMEOUT, read_queue_snapshot(pool)).await;
        guard.fetched_at = Some(Instant::now());
        match res {
            Ok(Ok(snap)) => {
                guard.snapshot = Some(snap.clone());
                guard.failed = false;
                Some(snap)
            }
            _ => {
                guard.snapshot = None;
                guard.failed = true;
                None
            }
        }
    }
}

async fn read_queue_snapshot(pool: &PgPool) -> Result<QueueSnapshot, sqlx::Error> {
    let row = db_sys::query_queue_health(pool).await?;
    let lookup_env = |k: &str| std::env::var(k).ok();
    let warn_seconds = resolve_queue_lag_warn_seconds(&lookup_env);
    let oldest_waiting_seconds = if row.waiting > 0 {
        row.oldest_eligible_at
            .map(|ts| (Utc::now() - ts).num_seconds().max(0))
    } else {
        None
    };
    Ok(QueueSnapshot {
        waiting: row.waiting,
        active: row.active,
        oldest_waiting_seconds,
        warn_seconds,
    })
}

pub async fn get_system_queue(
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
        ADMIN_SYSTEM_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let Some(snapshot) = state.queue_health.get(resolver.pool()).await else {
        return write_unversioned(OpResult::ok(&json!({ "queue": Value::Null })));
    };
    let lookup_env = |k: &str| std::env::var(k).ok();
    let maint_warn = resolve_maintenance_queue_lag_warn_seconds(&lookup_env);
    write_unversioned(OpResult::ok(&json!({
        "waiting": snapshot.waiting,
        "active": snapshot.active,
        "oldestWaitingSeconds": snapshot.oldest_waiting_seconds,
        "warnSeconds": snapshot.warn_seconds,
        "maintenance": {
            "waiting": 0,
            "active": 0,
            "oldestWaitingSeconds": Value::Null,
            "warnSeconds": maint_warn,
        }
    })))
}

pub async fn get_system_workers(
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
        ADMIN_SYSTEM_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_sys::list_worker_instances(resolver.pool()).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let now = Utc::now();
    let stale_after = ChronoDuration::seconds(WORKER_STALE_AFTER_SECS);
    let mut live = 0usize;
    let mut stale = 0usize;
    for row in rows {
        if now - row.last_seen_at <= stale_after {
            live += 1;
        } else {
            stale += 1;
        }
    }
    let status = classify_worker_fleet_status(live, stale);
    write_unversioned(OpResult::ok(&json!({
        "status": status,
        "staleAfterSeconds": WORKER_STALE_AFTER_SECS,
    })))
}

pub async fn get_public_health(State(state): State<AppState>) -> Response<Body> {
    let rate_limiter = state
        .limiter
        .as_ref()
        .map(|l| l.tracker().public())
        .unwrap_or(crate::ratelimit::PublicHealth {
            healthy: true,
            degraded_buckets: Vec::new(),
        });
    let queue_val = if let Some(resolver) = state.auth.as_ref() {
        match state.queue_health.get(resolver.pool()).await {
            Some(snap) => {
                let degraded = snap
                    .oldest_waiting_seconds
                    .is_some_and(|age| age > snap.warn_seconds);
                json!({ "degraded": degraded })
            }
            None => Value::Null,
        }
    } else {
        Value::Null
    };
    let body = serde_json::to_vec(&json!({
        "ok": true,
        "rateLimiter": rate_limiter,
        "queue": queue_val,
    }))
    .unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .body(Body::from(body))
        .expect("health response")
}

pub async fn get_system_rate_limiter(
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
        ADMIN_SYSTEM_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let admin = state
        .limiter
        .as_ref()
        .map(|l| l.tracker().admin())
        .unwrap_or(crate::ratelimit::AdminHealth {
            healthy: true,
            degraded_buckets: Vec::new(),
        });
    let body = serde_json::to_vec(&admin).unwrap_or_else(|_| b"{}".to_vec());
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .body(Body::from(body))
        .expect("rate limiter response")
}

pub async fn get_dlq_cluster_members(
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
        DLQ_READ_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let params = query_pairs(&uri);
    let sig = query_first(&params, "signature").unwrap_or("");
    if sig.is_empty() {
        let mut details = Map::new();
        details.insert("field".to_owned(), json!("signature"));
        return write_unversioned(OpResult::error(
            StatusCode::BAD_REQUEST,
            "dlq_field_required",
            "signature is required",
            Some(details),
        ));
    }
    let mut window_days: usize = 30;
    if let Some(raw) = query_first(&params, "windowDays")
        && !raw.is_empty()
        && let Some(n) = parse_positive_int_clamped(raw, 90)
    {
        window_days = n;
    }
    let mut limit: usize = CLUSTER_MEMBERS_MAX_LIMIT;
    if let Some(raw) = query_first(&params, "limit")
        && !raw.is_empty()
        && let Some(n) = parse_positive_int_clamped(raw, CLUSTER_MEMBERS_MAX_LIMIT)
    {
        limit = n;
    }
    let since = Utc::now() - ChronoDuration::days(window_days as i64);
    let rows = match db_sys::list_open_dead_letter_cluster_members(
        resolver.pool(),
        &ctx.org_id,
        since,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };

    let mut matched: Vec<String> = Vec::with_capacity(limit);
    let mut total: usize = 0;
    for row in rows {
        let (node_type, tool_name) = extract_node_type_and_tool(row.node_json.as_ref().map(|j| j.0.get()));
        let result = normalize_json(
            row.error_json.as_ref().map(|j| j.0.get()),
            SignatureContext {
                node_type: &node_type,
                node_id: &row.node_id,
                tool_name: &tool_name,
            },
        );
        if result.signature != sig {
            continue;
        }
        total += 1;
        if matched.len() < limit {
            matched.push(row.id);
        }
    }

    write_unversioned(OpResult::ok(&json!({
        "deadLetterIds": matched,
        "total": total,
        "capped": total > limit,
        "windowDays": window_days,
    })))
}

fn extract_node_type_and_tool(node_json: Option<&str>) -> (String, String) {
    let Some(raw) = node_json else {
        return (String::new(), String::new());
    };
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return (String::new(), String::new());
    };
    let node_type = val
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let tool_name = val
        .get("config")
        .and_then(Value::as_object)
        .and_then(|c| c.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    (node_type, tool_name)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveDeadLetterBody {
    #[serde(default)]
    id: String,
    #[serde(default)]
    reason: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BulkResolveBody {
    #[serde(rename = "deadLetterIds", default)]
    dead_letter_ids: Option<Vec<Value>>,
    #[serde(default)]
    reason: Option<Value>,
}

fn close_audit_metadata(reason: Option<&str>, bulk: bool) -> Value {
    let mut meta = Map::new();
    if let Some(r) = reason
        && !r.is_empty()
    {
        meta.insert("reason".to_owned(), json!(r));
    }
    if bulk {
        meta.insert("bulk".to_owned(), json!(true));
    }
    Value::Object(meta)
}

fn close_reason_error() -> OpResult {
    let mut details = Map::new();
    details.insert("field".to_owned(), json!("reason"));
    details.insert("maxLength".to_owned(), json!(CLOSE_REASON_MAX_RUNES));
    OpResult::error(
        StatusCode::BAD_REQUEST,
        "dlq_reason_invalid",
        "reason is not valid",
        Some(details),
    )
}

async fn dismiss_linked_recovery_item(pool: &PgPool, ctx: &AuthContext, dead_letter_id: &str) {
    let Ok(Some(item)) =
        db_sys::get_recovery_item_for_dead_letter(pool, &ctx.org_id, dead_letter_id).await
    else {
        return;
    };
    if item.status == "resolved" {
        return;
    }
    let actor = if ctx.user_id.is_empty() {
        None
    } else {
        Some(ctx.user_id.as_str())
    };
    let moved = match db_rec::transition_recovery_item(
        pool,
        &ctx.org_id,
        &item.id,
        "resolved",
        None,
        None,
        Some("accepted_loss"),
        actor,
        &[
            "open",
            "acknowledged",
            "in_progress",
            "waiting_external",
            "reopened",
        ],
    )
    .await
    {
        Ok(m) => m,
        Err(_) => return,
    };
    if moved == 0 {
        return;
    }
    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = json!({
        "via": "dlq_resolve",
        "resolutionReason": "accepted_loss",
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor,
            action: "recovery.item.resolved",
            target_type: Some("recovery-item"),
            target_id: Some(&item.id),
            metadata: &audit_meta,
        },
    )
    .await;
}

async fn resolve_dead_letter_core(pool: &PgPool, ctx: &AuthContext, body: Body) -> OpResult {
    let raw = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            let mut details = Map::new();
            details.insert("field".to_owned(), json!("id"));
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_field_required",
                "id is required",
                Some(details),
            );
        }
    };
    let parsed = match serde_json::from_slice::<ResolveDeadLetterBody>(&raw) {
        Ok(b) if !b.id.is_empty() => b,
        _ => {
            let mut details = Map::new();
            details.insert("field".to_owned(), json!("id"));
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_field_required",
                "id is required",
                Some(details),
            );
        }
    };
    let reason = match validate_close_reason(parsed.reason.as_ref()) {
        Ok(r) => r,
        Err(_) => return close_reason_error(),
    };
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let affected = match db_sys::mark_dead_letter_resolved_tx(&mut tx, &ctx.org_id, &parsed.id).await
    {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };
    if affected > 0 {
        let actor = if ctx.user_id.is_empty() {
            None
        } else {
            Some(ctx.user_id.as_str())
        };
        let audit_id = Uuid::new_v4().to_string();
        let audit_meta = close_audit_metadata(reason.as_deref(), false);
        if insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor,
                action: "dlq.resolved",
                target_type: Some("dlq"),
                target_id: Some(&parsed.id),
                metadata: &audit_meta,
            },
        )
        .await
        .is_err()
        {
            return OpResult::internal_error();
        }
    }
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }
    if affected == 0 {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "dlq_not_found",
            "Dead letter not found",
            None,
        );
    }
    dismiss_linked_recovery_item(pool, ctx, &parsed.id).await;
    OpResult::ok(&json!({ "ok": true }))
}

pub async fn post_dlq_resolve_unversioned(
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
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    write_unversioned(resolve_dead_letter_core(resolver.pool(), &ctx, body).await)
}

pub async fn post_dlq_resolve_v1(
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
    let Some(resolver) = state.auth.as_ref() else {
        return write_versioned(&req_id, OpResult::internal_error());
    };
    write_versioned(
        &req_id,
        resolve_dead_letter_core(resolver.pool(), &ctx, body).await,
    )
}

pub async fn post_dlq_bulk_resolve(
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
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let raw = match to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                None,
            ));
        }
    };
    let parsed: BulkResolveBody = match serde_json::from_slice(&raw) {
        Ok(b) => b,
        Err(_) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid request body",
                None,
            ));
        }
    };
    let ids = match validate_bulk_dlq_ids(parsed.dead_letter_ids.as_deref()) {
        Ok(v) => v,
        Err(BulkDlqIdsError::Required) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_ids_required",
                "deadLetterIds is required and must be a non-empty array",
                None,
            ));
        }
        Err(BulkDlqIdsError::CapExceeded) => {
            let mut details = Map::new();
            details.insert("cap".to_owned(), json!(CLUSTER_MEMBERS_MAX_LIMIT));
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_ids_cap_exceeded",
                "deadLetterIds exceeds the per-request cap",
                Some(details),
            ));
        }
        Err(BulkDlqIdsError::InvalidEntries) => {
            return write_unversioned(OpResult::error(
                StatusCode::BAD_REQUEST,
                "dlq_ids_invalid_entries",
                "deadLetterIds must contain non-empty strings",
                None,
            ));
        }
    };
    let reason = match validate_close_reason(parsed.reason.as_ref()) {
        Ok(r) => r,
        Err(_) => return write_unversioned(close_reason_error()),
    };

    let mut tx = match resolver.pool().begin().await {
        Ok(tx) => tx,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let touched = match db_sys::mark_dead_letters_resolved_tx(&mut tx, &ctx.org_id, &ids).await {
        Ok(v) => v,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let actor = if ctx.user_id.is_empty() {
        None
    } else {
        Some(ctx.user_id.as_str())
    };
    let audit_meta = close_audit_metadata(reason.as_deref(), true);
    for id in &touched {
        let audit_id = Uuid::new_v4().to_string();
        if insert_audit_log_row_tx(
            &mut tx,
            NewAuditLog {
                id: &audit_id,
                org_id: &ctx.org_id,
                user_id: actor,
                action: "dlq.resolved",
                target_type: Some("dlq"),
                target_id: Some(id.as_str()),
                metadata: &audit_meta,
            },
        )
        .await
        .is_err()
        {
            return write_unversioned(OpResult::internal_error());
        }
    }
    if tx.commit().await.is_err() {
        return write_unversioned(OpResult::internal_error());
    }

    let resolved_set: HashSet<&str> = touched.iter().map(String::as_str).collect();
    let mut errors_out: Vec<Value> = Vec::new();
    let mut resolved = 0usize;
    for id in &ids {
        if !resolved_set.contains(id.as_str()) {
            errors_out.push(json!({
                "deadLetterId": id,
                "error": "DLQ entry not found",
            }));
            continue;
        }
        dismiss_linked_recovery_item(resolver.pool(), &ctx, id).await;
        resolved += 1;
    }

    write_unversioned(OpResult::ok(&json!({
        "resolved": resolved,
        "failed": errors_out.len(),
        "errors": errors_out,
    })))
}

async fn list_workflow_trigger_events_core(
    pool: &PgPool,
    ctx: &AuthContext,
    uri: &Uri,
    workflow_id: &str,
) -> OpResult {
    let workflow_id = workflow_id.trim();
    if workflow_id.is_empty() || workflow_id.len() > 256 {
        let mut details = Map::new();
        details.insert("field".to_owned(), json!("id"));
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid workflow id",
            Some(details),
        );
    }
    let params = query_pairs(uri);
    let mut limit = TRIGGER_EVENTS_DEFAULT_LIMIT;
    if let Some(raw) = query_first(&params, "limit") {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && let Ok(n) = trimmed.parse::<i32>()
            && (1..=TRIGGER_EVENTS_MAX_LIMIT).contains(&n)
        {
            limit = n;
        }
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
    let rows = match db_sys::list_workflow_trigger_events(pool, &ctx.org_id, workflow_id, limit).await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };
    let events: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let preview = project_trigger_event_preview(
                &row.trigger_type,
                row.payload_json.as_ref().map(|j| j.0.get()),
            );
            json!({
                "id": row.id,
                "nodeId": row.node_id,
                "triggerType": row.trigger_type,
                "provider": preview.provider,
                "eventType": preview.event_type,
                "status": row.status,
                "runId": row.run_id,
                "skippedReason": row.skipped_reason,
                "payloadPreview": preview.payload_preview,
                "createdAt": row.created_at.map(format_millis_utc),
            })
        })
        .collect();

    OpResult::ok(&json!({
        "workflowId": workflow_id,
        "events": events,
    }))
}

pub async fn get_workflow_trigger_events_unversioned(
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
        TRIGGER_EVENTS_READ_GATE,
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
        list_workflow_trigger_events_core(resolver.pool(), &ctx, &uri, &workflow_id).await,
    )
}

pub async fn get_workflow_trigger_events_v1(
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
        TRIGGER_EVENTS_READ_GATE,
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
        list_workflow_trigger_events_core(resolver.pool(), &ctx, &uri, &workflow_id).await,
    )
}

pub async fn serve_openapi(method: Method, headers: HeaderMap) -> Response<Body> {
    let has_range = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| !s.is_empty());
    let accept_encoding = headers
        .get(header::ACCEPT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let use_gzip = !has_range && negotiate_encoding(accept_encoding, &["gzip"]) == Some("gzip");

    let (body_bytes, etag): (&'static [u8], &'static str) = if use_gzip {
        let (gz, tag) = openapi_gzip();
        (gz.as_slice(), tag.as_str())
    } else {
        (OPENAPI_BYTES, openapi_etag())
    };

    if let Some(inm) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        && etag_matches_if_none_match(inm, etag)
    {
        let mut res = Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::VARY, HeaderValue::from_static("Accept-Encoding"))
            .body(Body::empty())
            .expect("304 openapi response must build");
        if let Ok(hv) = HeaderValue::from_str(etag) {
            res.headers_mut().insert(header::ETAG, hv);
        }
        return res;
    }

    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))
        .header(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Ok(hv) = HeaderValue::from_str(etag) {
        builder = builder.header(header::ETAG, hv);
    }
    if use_gzip {
        builder = builder.header(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    } else {
        builder = builder.header(header::CONTENT_LENGTH, body_bytes.len().to_string());
    }
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(body_bytes)
    };
    builder
        .body(body)
        .expect("200 openapi response must build")
}

pub async fn get_ai_health(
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
        AUTH_ONLY_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = db_meta::list_org_config_rows(resolver.pool(), &ctx.org_id)
        .await
        .unwrap_or_default();
    let mut tenant_rows: HashMap<String, Value> = HashMap::with_capacity(rows.len());
    for row in rows {
        tenant_rows.insert(row.key, row.value_json.0);
    }
    let lookup_env = |k: &str| std::env::var(k).ok();
    let resolve_key = |key: &str| -> Value {
        get_definition(key)
            .map(|def| resolve_one(def, &tenant_rows, &lookup_env).0)
            .unwrap_or(Value::Null)
    };

    let model = resolve_key("ai.anthropic.model")
        .as_str()
        .unwrap_or("")
        .to_owned();
    let prompt_max_chars = resolve_key("ai.promptMaxChars").as_f64().unwrap_or(0.0) as i64;
    let rate_limit_per_min = resolve_key("ai.rateLimitPerMin").as_f64().unwrap_or(0.0) as i64;
    let enabled = ai_provider_configured(&lookup_env);

    write_unversioned(OpResult::ok(&json!({
        "enabled": enabled,
        "provider": "anthropic",
        "model": model,
        "promptMaxChars": prompt_max_chars,
        "rateLimitPerMin": rate_limit_per_min,
        "generationMode": "free_json",
    })))
}
