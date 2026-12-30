use std::sync::LazyLock;

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use janusly_core::rbac::Role;
use janusly_core::upstream_feed::{
    DEFAULT_CHECK_INTERVAL_SECONDS, DEFAULT_FAILURE_THRESHOLD, MAX_CHECK_INTERVAL_SECONDS,
    MAX_EXPECTED_COMPONENTS, MAX_FAILURE_THRESHOLD, MIN_CHECK_INTERVAL_SECONDS,
    MIN_FAILURE_THRESHOLD, is_valid_kind,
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
use crate::response::{OpResult, write_unversioned};
use crate::routes::authenticate_and_gate;
use crate::upstream_poller::{expected_components, poll_source, same_target};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;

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

    let outcome = poll_source(pool, &source).await;
    let mut response = Map::new();
    response.insert("failedOpen".to_owned(), Value::Bool(outcome.failed_open));
    response.insert(
        "pausedWorkflowIds".to_owned(),
        serde_json::json!(outcome.paused_workflow_ids),
    );
    response.insert(
        "resumedWorkflowIds".to_owned(),
        serde_json::json!(outcome.resumed_workflow_ids),
    );
    response.insert(
        "consecutiveFailures".to_owned(),
        serde_json::json!(outcome.consecutive_failures),
    );
    response.insert(
        "failureThreshold".to_owned(),
        serde_json::json!(outcome.failure_threshold),
    );
    let parse = outcome.parse;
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

fn source_view(row: UpstreamHealthSourceRow) -> Value {
    let comps = expected_components(&row.expected_components.0);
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
