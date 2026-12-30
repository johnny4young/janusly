use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_core::upstream_feed::{
    DEFAULT_CHECK_INTERVAL_SECONDS, DEFAULT_FAILURE_THRESHOLD, MAX_CHECK_INTERVAL_SECONDS,
    MAX_EXPECTED_COMPONENTS, MAX_FAILURE_THRESHOLD, MIN_CHECK_INTERVAL_SECONDS,
    MIN_FAILURE_THRESHOLD, ParseResult, fail_open, is_valid_kind, parse_feed,
};
use janusly_core::wire::format_rfc3339_nano_local;
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::upstream::{
    self as db_up, NewUpstreamSource, UpdateUpstreamSource, UpstreamHealthSourceRow,
};
use janusly_db::workflow_meta as db_meta;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::outbound_http::{FetchOptions, fetch_http_target};
use crate::response::{OpResult, write_unversioned};
use crate::routes::authenticate_and_gate;
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;
const FEED_MAX_BYTES: usize = 256 * 1024;
const FEED_TIMEOUT_MS: u64 = 10_000;

const UPSTREAM_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("upstream.read"),
};
const UPSTREAM_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("upstream.write"),
};

static SOURCE_NAME_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z0-9][a-zA-Z0-9 ._-]*$").expect("valid source regex"));

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceFields {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    expected_components: Option<Vec<String>>,
    #[serde(default)]
    check_interval_seconds: Option<i32>,
    #[serde(default)]
    failure_threshold: Option<i32>,
    #[serde(default)]
    enabled: Option<bool>,
}

#[derive(Deserialize)]
struct SourceEnvelope {
    source: Option<SourceFields>,
}

struct ParsedSource {
    name: String,
    kind: String,
    url: String,
    expected_components: Vec<String>,
    check_interval_seconds: i32,
    failure_threshold: Option<i32>,
    enabled: bool,
}

pub async fn list_sources(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, UPSTREAM_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_up::list_upstream_health_sources(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let sources: Vec<Value> = rows.into_iter().map(source_view).collect();
    write_unversioned(OpResult::ok(&serde_json::json!({ "sources": sources })))
}

pub async fn create_source(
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
        UPSTREAM_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(create_source_core(&state, &ctx, body).await)
}

pub async fn update_source(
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
        UPSTREAM_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(update_source_core(&state, &ctx, &id, body).await)
}

pub async fn delete_source(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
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
        UPSTREAM_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(delete_source_core(&state, &ctx, &id).await)
}

pub async fn check_source(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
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
        UPSTREAM_WRITE_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(check_source_core(&state, &ctx, &id).await)
}

async fn create_source_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let parsed = match parse_source_body(body).await {
        Ok(p) => p,
        Err(err) => return err,
    };

    let id = Uuid::new_v4().to_string();
    let comps_val = serde_json::json!(parsed.expected_components);
    let threshold = parsed
        .failure_threshold
        .unwrap_or(DEFAULT_FAILURE_THRESHOLD);
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let pool = resolver.pool();
    let row = match db_up::insert_upstream_health_source(
        pool,
        NewUpstreamSource {
            id: &id,
            org_id: &ctx.org_id,
            name: &parsed.name,
            kind: &parsed.kind,
            url: &parsed.url,
            expected_components: &comps_val,
            check_interval_seconds: parsed.check_interval_seconds,
            failure_threshold: threshold,
            enabled: parsed.enabled,
            created_by: actor_id,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(err) => {
            if is_unique_violation(&err) {
                return OpResult::error(
                    StatusCode::CONFLICT,
                    "upstream_source_conflict",
                    "source name already exists",
                    None,
                );
            }
            return OpResult::internal_error();
        }
    };

    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({ "name": row.name, "kind": row.kind });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "upstream_health.source.created",
            target_type: Some("upstream-health-source"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await;

    let payload = serde_json::json!({ "source": source_view(row) });
    OpResult::ok_status(StatusCode::CREATED, &payload)
}

async fn update_source_core(state: &AppState, ctx: &AuthContext, id: &str, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let parsed = match parse_source_body(body).await {
        Ok(p) => p,
        Err(err) => return err,
    };

    let pool = resolver.pool();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let Some(before) = (match db_up::lock_upstream_health_source_tx(&mut tx, &ctx.org_id, id).await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "upstream_source_not_found",
            "source not found",
            None,
        );
    };

    let recheck = before.enabled != parsed.enabled
        || !same_target(
            &before,
            &parsed.kind,
            &parsed.url,
            &parsed.expected_components,
        );
    let comps_val = serde_json::json!(parsed.expected_components);
    let row = match db_up::update_upstream_health_source_tx(
        &mut tx,
        UpdateUpstreamSource {
            org_id: &ctx.org_id,
            id,
            name: &parsed.name,
            kind: &parsed.kind,
            url: &parsed.url,
            expected_components: &comps_val,
            check_interval_seconds: parsed.check_interval_seconds,
            failure_threshold: parsed.failure_threshold,
            enabled: parsed.enabled,
            recheck,
        },
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "upstream_source_not_found",
                "source not found",
                None,
            );
        }
        Err(err) => {
            if is_unique_violation(&err) {
                return OpResult::error(
                    StatusCode::CONFLICT,
                    "upstream_source_conflict",
                    "source name already exists",
                    None,
                );
            }
            return OpResult::internal_error();
        }
    };

    let resumed = match db_meta::resume_upstream_paused_workflows_tx(
        &mut tx,
        &ctx.org_id,
        None,
        None,
    )
    .await
    {
        Ok(ids) => ids,
        Err(_) => return OpResult::internal_error(),
    };
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({ "name": row.name, "kind": row.kind });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "upstream_health.source.updated",
            target_type: Some("upstream-health-source"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await;

    for wf_id in &resumed {
        let res_audit_id = Uuid::new_v4().to_string();
        let res_meta = serde_json::json!({
            "via": "upstream_source_updated",
            "sourceName": row.name,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &res_audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "workflow.resumed.upstream",
                target_type: Some("workflow"),
                target_id: Some(wf_id),
                metadata: &res_meta,
            },
        )
        .await;
    }

    OpResult::ok(&serde_json::json!({ "source": source_view(row) }))
}

async fn delete_source_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return OpResult::internal_error(),
    };
    let Some(row) = (match db_up::delete_upstream_health_source_tx(&mut tx, &ctx.org_id, id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "upstream_source_not_found",
            "source not found",
            None,
        );
    };
    let resumed = match db_meta::resume_upstream_paused_workflows_tx(
        &mut tx,
        &ctx.org_id,
        None,
        None,
    )
    .await
    {
        Ok(ids) => ids,
        Err(_) => return OpResult::internal_error(),
    };
    if tx.commit().await.is_err() {
        return OpResult::internal_error();
    }

    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_id = Uuid::new_v4().to_string();
    let meta = serde_json::json!({ "name": row.name });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "upstream_health.source.deleted",
            target_type: Some("upstream-health-source"),
            target_id: Some(&row.id),
            metadata: &meta,
        },
    )
    .await;

    for wf_id in &resumed {
        let res_audit_id = Uuid::new_v4().to_string();
        let res_meta = serde_json::json!({
            "via": "upstream_source_deleted",
            "sourceName": row.name,
        });
        let _ = insert_audit_log_row(
            pool,
            NewAuditLog {
                id: &res_audit_id,
                org_id: &ctx.org_id,
                user_id: actor_id,
                action: "workflow.resumed.upstream",
                target_type: Some("workflow"),
                target_id: Some(wf_id),
                metadata: &res_meta,
            },
        )
        .await;
    }

    OpResult::ok(&serde_json::json!({ "ok": true }))
}

async fn check_source_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    let Some(source) = (match db_up::get_upstream_health_source(pool, &ctx.org_id, id).await {
        Ok(r) => r,
        Err(_) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "upstream_source_not_found",
                "source not found",
                None,
            );
        }
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "upstream_source_not_found",
            "source not found",
            None,
        );
    };
    if !source.enabled {
        return OpResult::error(
            StatusCode::CONFLICT,
            "upstream_source_disabled",
            "source is disabled",
            None,
        );
    }

    let fetch_res = fetch_http_target(
        &source.url,
        FetchOptions {
            method: Method::GET,
            timeout_ms: Some(FEED_TIMEOUT_MS),
            max_response_bytes: Some(FEED_MAX_BYTES),
            discard_body: source.kind == "http_probe",
            ..FetchOptions::default()
        },
    )
    .await;

    let expected = decode_expected_components(&source.expected_components.0);
    let is_probe = source.kind == "http_probe";
    let (mut parse, count_failure): (ParseResult, bool) = match fetch_res {
        Err(ref err) if err.is_target_blocked() => (fail_open("target_blocked"), false),
        Err(_) => (fail_open("unreachable"), is_probe),
        Ok(ref res) if is_probe && !res.ok => (fail_open("http_status"), true),
        Ok(res) => {
            let doc = serde_json::from_str::<Value>(&res.body).ok();
            (
                parse_feed(&source.kind, &expected, doc.as_ref(), res.status_code),
                false,
            )
        }
    };

    let failed_open = !parse.ok && !count_failure;
    let mut consecutive_failures = source.consecutive_failures;
    let mut failure_threshold = source.failure_threshold;
    let mut paused_ids: Vec<String> = Vec::new();
    let mut resumed_ids: Vec<String> = Vec::new();

    if let Ok(mut tx) = pool.begin().await
        && let Ok(Some(locked)) =
            db_up::lock_upstream_health_source_tx(&mut tx, &source.org_id, &source.id).await
        && locked.enabled
        && locked.name == source.name
        && same_target(&locked, &source.kind, &source.url, &expected)
    {
        consecutive_failures = locked.consecutive_failures;
        failure_threshold = locked.failure_threshold;
        let error_reason = (!parse.ok).then_some(parse.reason);

        let mut committed_early = false;
        let mut record_status = true;
        if count_failure {
            if let Ok(counts) = db_up::increment_upstream_probe_failure_tx(
                &mut tx,
                &locked.org_id,
                &locked.id,
                error_reason,
            )
            .await
            {
                consecutive_failures = counts.consecutive_failures;
                failure_threshold = counts.failure_threshold;
                if counts.consecutive_failures < counts.failure_threshold {
                    committed_early = true;
                    record_status = false;
                } else {
                    parse = ParseResult {
                        ok: true,
                        status: "major_outage",
                        degraded: true,
                        components: Vec::new(),
                        reason: "",
                    };
                }
            } else {
                record_status = false;
            }
        } else if !parse.ok {
            if db_up::record_upstream_poll_error_tx(
                &mut tx,
                &locked.org_id,
                &locked.id,
                error_reason,
            )
            .await
            .is_ok()
            {
                committed_early = true;
            }
            record_status = false;
        }

        if committed_early {
            let _ = tx.commit().await;
        } else if record_status
            && db_up::record_upstream_status_tx(
                &mut tx,
                &locked.org_id,
                &locked.id,
                parse.status,
                parse.degraded,
            )
            .await
            .is_ok()
        {
            let changed_res = if parse.degraded {
                let reason = format!(r#"Upstream "{}" degraded ({})"#, locked.name, parse.status);
                db_up::pause_workflows_for_upstream_tx(
                    &mut tx,
                    &locked.org_id,
                    &locked.name,
                    &reason,
                )
                .await
            } else {
                db_meta::resume_upstream_paused_workflows_tx(
                    &mut tx,
                    &locked.org_id,
                    None,
                    Some(&locked.name),
                )
                .await
            };
            if let Ok(changed) = changed_res
                && tx.commit().await.is_ok()
            {
                let mut audit_meta = Map::new();
                audit_meta.insert("sourceName".to_owned(), Value::String(locked.name.clone()));
                audit_meta.insert("sourceKind".to_owned(), Value::String(locked.kind.clone()));
                audit_meta.insert("status".to_owned(), Value::String(parse.status.to_owned()));
                let action = if parse.degraded {
                    audit_meta.insert(
                        "components".to_owned(),
                        serde_json::to_value(&parse.components).unwrap_or(Value::Array(Vec::new())),
                    );
                    paused_ids = changed.clone();
                    "workflow.paused.upstream"
                } else {
                    consecutive_failures = 0;
                    resumed_ids = changed.clone();
                    "workflow.resumed.upstream"
                };
                let meta_val = Value::Object(audit_meta);
                for wf_id in &changed {
                    let aid = Uuid::new_v4().to_string();
                    let _ = insert_audit_log_row(
                        pool,
                        NewAuditLog {
                            id: &aid,
                            org_id: &locked.org_id,
                            user_id: Some("system:upstream-health"),
                            action,
                            target_type: Some("workflow"),
                            target_id: Some(wf_id),
                            metadata: &meta_val,
                        },
                    )
                    .await;
                }
            }
        }
    }

    let mut response = Map::new();
    response.insert("failedOpen".to_owned(), Value::Bool(failed_open));
    response.insert(
        "pausedWorkflowIds".to_owned(),
        serde_json::json!(paused_ids),
    );
    response.insert(
        "resumedWorkflowIds".to_owned(),
        serde_json::json!(resumed_ids),
    );
    response.insert(
        "consecutiveFailures".to_owned(),
        serde_json::json!(consecutive_failures),
    );
    response.insert(
        "failureThreshold".to_owned(),
        serde_json::json!(failure_threshold),
    );
    if parse.ok {
        response.insert("status".to_owned(), Value::String(parse.status.to_owned()));
        response.insert("degraded".to_owned(), Value::Bool(parse.degraded));
    } else {
        response.insert("reason".to_owned(), Value::String(parse.reason.to_owned()));
    }
    OpResult::ok(&Value::Object(response))
}

async fn parse_source_body(body: Body) -> Result<ParsedSource, OpResult> {
    let fail = |msg: &'static str| {
        OpResult::error(
            StatusCode::BAD_REQUEST,
            "upstream_invalid_source",
            msg,
            None,
        )
    };
    let bytes = to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| fail("invalid body"))?;
    let envelope: SourceEnvelope =
        serde_json::from_slice(&bytes).map_err(|_| fail("invalid body"))?;
    let Some(src) = envelope.source else {
        return Err(fail("invalid upstream health source"));
    };

    let name = src.name.unwrap_or_default().trim().to_owned();
    let kind = src.kind.unwrap_or_default();
    let url = src.url.unwrap_or_default().trim().to_owned();
    let components = src.expected_components.unwrap_or_default();

    if name.is_empty()
        || name.len() > 80
        || !SOURCE_NAME_PATTERN.is_match(&name)
        || !is_valid_kind(&kind)
        || url.is_empty()
        || url.len() > 2048
        || (!url.starts_with("https://") && !url.starts_with("http://"))
        || components.len() > MAX_EXPECTED_COMPONENTS
    {
        return Err(fail("invalid upstream health source"));
    }
    for comp in &components {
        if comp.trim().is_empty() || comp.len() > 120 {
            return Err(fail("invalid expected component"));
        }
    }

    let interval = match src.check_interval_seconds {
        Some(v) => {
            if !(MIN_CHECK_INTERVAL_SECONDS..=MAX_CHECK_INTERVAL_SECONDS).contains(&v) {
                return Err(fail("checkIntervalSeconds out of range"));
            }
            v
        }
        None => DEFAULT_CHECK_INTERVAL_SECONDS,
    };

    if let Some(ft) = src.failure_threshold
        && !(MIN_FAILURE_THRESHOLD..=MAX_FAILURE_THRESHOLD).contains(&ft)
    {
        return Err(fail("failureThreshold out of range"));
    }

    Ok(ParsedSource {
        name,
        kind,
        url,
        expected_components: components,
        check_interval_seconds: interval,
        failure_threshold: src.failure_threshold,
        enabled: src.enabled.unwrap_or(true),
    })
}

fn decode_expected_components(val: &Value) -> Vec<String> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn same_target(row: &UpstreamHealthSourceRow, kind: &str, url: &str, comps: &[String]) -> bool {
    row.kind == kind
        && row.url == url
        && decode_expected_components(&row.expected_components.0) == comps
}

fn source_view(row: UpstreamHealthSourceRow) -> Value {
    let comps = decode_expected_components(&row.expected_components.0);
    serde_json::json!({
        "checkIntervalSeconds": row.check_interval_seconds,
        "consecutiveFailures": row.consecutive_failures,
        "enabled": row.enabled,
        "expectedComponents": comps,
        "failureThreshold": row.failure_threshold,
        "id": row.id,
        "kind": row.kind,
        "lastCheckedAt": row.last_checked_at.map(format_rfc3339_nano_local),
        "lastDegraded": row.last_degraded,
        "lastErrorReason": row.last_error_reason,
        "lastStatus": row.last_status,
        "name": row.name,
        "url": row.url,
    })
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    match err {
        sqlx::Error::Database(db_err) => db_err.code().as_deref() == Some("23505"),
        _ => false,
    }
}
