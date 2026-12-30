use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Utc};
use janusly_core::rbac::Role;
use janusly_core::wire::{format_rfc3339_nano_local, raw_or_null};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_extras::{
    self as db_extra, AlertDispatchRow, AlertPolicyRow, NewAlertPolicy, UpdateAlertPolicy,
};
use serde::Deserialize;
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 1024 * 1024;
const ALERT_POLICY_NAME_MAX: usize = 120;
const ALERT_POLICY_CHANNELS_MAX: usize = 5;
const ALERT_COOLDOWN_MIN: i32 = 60;
const ALERT_COOLDOWN_MAX: i32 = 86_400;
const ALERT_COOLDOWN_DEFAULT: i32 = 900;
const RECENT_DISPATCHES_DEFAULT: i32 = 50;
const RECENT_DISPATCHES_MAX: i32 = 200;
const MAX_URL_BYTES: usize = 4_096;

const ALERTS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("alerts.read"),
};
const ALERTS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("alerts.write"),
};

/// Sorted closed trigger catalog matching Go's `engine.AlertTriggers`.
const ALERT_TRIGGERS: &[&str] = &[
    "agent_gate.opened",
    "approval.stalled",
    "dlq.entry_created",
    "publish_request.created",
    "recovery_item.created",
    "tool_approval.requested",
    "workflow.circuit_breaker_tripped",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AlertPolicyBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    trigger: Option<String>,
    #[serde(default)]
    parameters: Option<Map<String, Value>>,
    #[serde(default)]
    channels: Option<Vec<Map<String, Value>>>,
    #[serde(default)]
    cooldown_seconds: Option<i32>,
    #[serde(default)]
    enabled: Option<bool>,
}

pub async fn list_alert_policies(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ALERTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let rows = match db_extra::list_alert_policies(resolver.pool(), &ctx.org_id).await {
        Ok(r) => r,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    let policies: Vec<Value> = rows.into_iter().map(alert_policy_view).collect();
    write_unversioned(OpResult::ok(&serde_json::json!({ "policies": policies })))
}

pub async fn create_alert_policy(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ALERTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(create_alert_policy_core(&state, &ctx, body).await)
}

pub async fn update_alert_policy(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ALERTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(update_alert_policy_core(&state, &ctx, &id, body).await)
}

pub async fn delete_alert_policy(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ALERTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pool = resolver.pool();
    let deleted = match db_extra::delete_alert_policy(pool, &ctx.org_id, &id).await {
        Ok(n) => n,
        Err(_) => return write_unversioned(OpResult::internal_error()),
    };
    if deleted == 0 {
        return write_unversioned(OpResult::error(
            StatusCode::NOT_FOUND,
            "alert_policy_not_found",
            "Alert policy not found",
            None,
        ));
    }
    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let empty_meta = serde_json::json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "alert.policy.deleted",
            target_type: Some("alert-policy"),
            target_id: Some(&id),
            metadata: &empty_meta,
        },
    )
    .await;
    write_unversioned(OpResult::ok(&serde_json::json!({ "ok": true })))
}

pub async fn recent_alert_dispatches(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, ALERTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    let Some(resolver) = state.auth.as_ref() else {
        return write_unversioned(OpResult::internal_error());
    };
    let pairs = query_pairs(&uri);
    let mut limit = RECENT_DISPATCHES_DEFAULT;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && (1..=RECENT_DISPATCHES_MAX).contains(&n)
    {
        limit = n;
    }
    let cursor = query_first(&pairs, "cursor")
        .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
        .map(|dt| dt.with_timezone(&Utc));

    let rows =
        match db_extra::list_recent_alert_dispatches(resolver.pool(), &ctx.org_id, cursor, limit)
            .await
        {
            Ok(r) => r,
            Err(_) => return write_unversioned(OpResult::internal_error()),
        };
    let dispatches: Vec<Value> = rows.into_iter().map(alert_dispatch_view).collect();
    write_unversioned(OpResult::ok(
        &serde_json::json!({ "dispatches": dispatches }),
    ))
}

async fn create_alert_policy_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<AlertPolicyBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };

    let problems = validate_alert_policy_body(&parsed);
    if !problems.is_empty() {
        let mut params = Map::new();
        params.insert("errors".to_owned(), Value::Array(problems));
        return OpResult::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "alert_policy_invalid",
            "Alert policy failed validation",
            Some(params),
        );
    }

    let name = parsed.name.unwrap_or_default();
    let trigger = parsed.trigger.unwrap_or_default();
    let cooldown = parsed.cooldown_seconds.unwrap_or(ALERT_COOLDOWN_DEFAULT);
    let enabled = parsed.enabled.unwrap_or(true);
    let parameters = Value::Object(parsed.parameters.unwrap_or_default());
    let channels = Value::Array(
        parsed
            .channels
            .unwrap_or_default()
            .into_iter()
            .map(Value::Object)
            .collect(),
    );

    let id = Uuid::new_v4().to_string();
    let pool = resolver.pool();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    if db_extra::insert_alert_policy(
        pool,
        NewAlertPolicy {
            id: &id,
            org_id: &ctx.org_id,
            name: &name,
            trigger: &trigger,
            parameters: &parameters,
            channels: &channels,
            cooldown_seconds: cooldown,
            enabled,
            created_by: actor_id,
        },
    )
    .await
    .is_err()
    {
        return OpResult::error(
            StatusCode::CONFLICT,
            "alert_policy_conflict",
            "An alert policy with this name already exists",
            None,
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let audit_meta = serde_json::json!({ "trigger": trigger, "name": name });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "alert.policy.created",
            target_type: Some("alert-policy"),
            target_id: Some(&id),
            metadata: &audit_meta,
        },
    )
    .await;

    match db_extra::get_alert_policy(pool, &ctx.org_id, &id).await {
        Ok(Some(row)) => OpResult::ok(&serde_json::json!({ "policy": alert_policy_view(row) })),
        _ => OpResult::internal_error(),
    }
}

async fn update_alert_policy_core(
    state: &AppState,
    ctx: &AuthContext,
    id: &str,
    body: Body,
) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<AlertPolicyBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "Invalid request body",
            None,
        );
    };

    let pool = resolver.pool();
    let Some(saved) = (match db_extra::get_alert_policy(pool, &ctx.org_id, id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "alert_policy_not_found",
            "Alert policy not found",
            None,
        );
    };

    let new_name = parsed.name.as_deref().filter(|s| !s.is_empty());
    if let Some(n) = new_name
        && n.len() > ALERT_POLICY_NAME_MAX
    {
        return validation_error(vec![serde_json::json!({
            "path": "name",
            "message": "name must be 1..120 characters",
        })]);
    }
    if let Some(ref channels) = parsed.channels {
        let check = AlertPolicyBody {
            name: Some("placeholder".to_owned()),
            trigger: Some("dlq.entry_created".to_owned()),
            parameters: None,
            channels: Some(channels.clone()),
            cooldown_seconds: parsed.cooldown_seconds,
            enabled: None,
        };
        let problems = validate_alert_policy_body(&check);
        if !problems.is_empty() {
            return validation_error(problems);
        }
    }
    if let Some(cd) = parsed.cooldown_seconds
        && !(ALERT_COOLDOWN_MIN..=ALERT_COOLDOWN_MAX).contains(&cd)
    {
        return validation_error(vec![serde_json::json!({
            "path": "cooldownSeconds",
            "message": "cooldownSeconds must be 60..86400",
        })]);
    }

    let new_params_val = parsed.parameters.map(Value::Object);
    let new_channels_val = parsed
        .channels
        .map(|list| Value::Array(list.into_iter().map(Value::Object).collect()));

    if let Some(true) = parsed.enabled
        && !saved.enabled
    {
        let effective_channels_raw = match new_channels_val.as_ref() {
            Some(v) => v.to_string(),
            None => saved.channels.0.get().to_owned(),
        };
        if !alert_policy_supported(&saved.trigger, &effective_channels_raw) {
            return validation_error(vec![serde_json::json!({
                "path": "enabled",
                "message": "this policy uses a trigger or destination that cannot deliver alerts",
            })]);
        }
    }

    if db_extra::update_alert_policy(
        pool,
        UpdateAlertPolicy {
            org_id: &ctx.org_id,
            id,
            new_name,
            new_parameters: new_params_val.as_ref(),
            new_channels: new_channels_val.as_ref(),
            new_cooldown_seconds: parsed.cooldown_seconds,
            new_enabled: parsed.enabled,
        },
    )
    .await
    .is_err()
    {
        return OpResult::error(
            StatusCode::CONFLICT,
            "alert_policy_conflict",
            "An alert policy with this name already exists",
            None,
        );
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let empty_meta = serde_json::json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "alert.policy.updated",
            target_type: Some("alert-policy"),
            target_id: Some(id),
            metadata: &empty_meta,
        },
    )
    .await;

    match db_extra::get_alert_policy(pool, &ctx.org_id, id).await {
        Ok(Some(row)) => OpResult::ok(&serde_json::json!({ "policy": alert_policy_view(row) })),
        _ => OpResult::internal_error(),
    }
}

fn validation_error(problems: Vec<Value>) -> OpResult {
    let mut params = Map::new();
    params.insert("errors".to_owned(), Value::Array(problems));
    OpResult::error(
        StatusCode::UNPROCESSABLE_ENTITY,
        "alert_policy_invalid",
        "Alert policy failed validation",
        Some(params),
    )
}

fn alert_trigger_problem(trigger: &str) -> Option<String> {
    if ALERT_TRIGGERS.binary_search(&trigger).is_ok() {
        return None;
    }
    Some(format!(
        "trigger must be one of: {}",
        ALERT_TRIGGERS.join(", ")
    ))
}

fn alert_url_usable(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty()
        || trimmed != raw_url
        || raw_url.len() > MAX_URL_BYTES
        || raw_url.contains('#')
    {
        return false;
    }
    let Ok(parsed) = Url::parse(raw_url) else {
        return false;
    };
    if (parsed.scheme() != "http" && parsed.scheme() != "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.fragment().is_some()
    {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    if host.trim_end_matches('.').is_empty() {
        return false;
    }
    if let Some(port) = parsed.port()
        && port == 0
    {
        return false;
    }
    true
}

fn alert_channel_problem(channel: &Map<String, Value>) -> Option<String> {
    let channel_type = channel.get("type").and_then(Value::as_str).unwrap_or("");
    let params = channel.get("params").and_then(Value::as_object);
    match channel_type {
        "webhook" => {
            let url = params
                .and_then(|p| p.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !alert_url_usable(url) {
                return Some(
                    "webhook channel requires an absolute http(s) url with a valid host and port, without spaces around it, user info or a fragment"
                        .to_owned(),
                );
            }
            None
        }
        "slack" => {
            let cred = params
                .and_then(|p| p.get("credential"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if cred.trim().is_empty() {
                return Some("slack channel requires a credential".to_owned());
            }
            None
        }
        _ => Some("channel type must be one of: slack, webhook".to_owned()),
    }
}

fn alert_policy_supported(trigger: &str, channels_raw: &str) -> bool {
    if alert_trigger_problem(trigger).is_some() {
        return false;
    }
    let Ok(channels) = serde_json::from_str::<Vec<Map<String, Value>>>(channels_raw) else {
        return false;
    };
    channels
        .iter()
        .any(|ch| alert_channel_problem(ch).is_none())
}

fn validate_alert_policy_body(body: &AlertPolicyBody) -> Vec<Value> {
    let mut problems = Vec::new();
    let name = body.name.as_deref().unwrap_or("");
    if name.is_empty() || name.len() > ALERT_POLICY_NAME_MAX {
        problems.push(serde_json::json!({
            "path": "name",
            "message": "name must be 1..120 characters",
        }));
    }
    let trigger = body.trigger.as_deref().unwrap_or("");
    if let Some(msg) = alert_trigger_problem(trigger) {
        problems.push(serde_json::json!({
            "path": "trigger",
            "message": msg,
        }));
    }
    let channels = body.channels.as_deref().unwrap_or(&[]);
    if channels.is_empty() || channels.len() > ALERT_POLICY_CHANNELS_MAX {
        problems.push(serde_json::json!({
            "path": "channels",
            "message": "channels must have 1..5 entries",
        }));
    }
    for ch in channels {
        if let Some(msg) = alert_channel_problem(ch) {
            problems.push(serde_json::json!({
                "path": "channels",
                "message": msg,
            }));
        }
    }
    if let Some(cd) = body.cooldown_seconds
        && !(ALERT_COOLDOWN_MIN..=ALERT_COOLDOWN_MAX).contains(&cd)
    {
        problems.push(serde_json::json!({
            "path": "cooldownSeconds",
            "message": "cooldownSeconds must be 60..86400",
        }));
    }
    problems
}

fn alert_policy_view(row: AlertPolicyRow) -> Value {
    let supported = alert_policy_supported(&row.trigger, row.channels.0.get());
    let params_val: Value =
        serde_json::from_str(raw_or_null(Some(row.parameters.0)).get()).unwrap_or(Value::Null);
    let channels_val: Value =
        serde_json::from_str(raw_or_null(Some(row.channels.0)).get()).unwrap_or(Value::Null);
    serde_json::json!({
        "channels": channels_val,
        "cooldownSeconds": row.cooldown_seconds,
        "createdAt": format_rfc3339_nano_local(row.created_at),
        "createdBy": row.created_by,
        "enabled": row.enabled,
        "id": row.id,
        "name": row.name,
        "parameters": params_val,
        "supported": supported,
        "trigger": row.trigger,
        "updatedAt": format_rfc3339_nano_local(row.updated_at),
    })
}

fn alert_dispatch_view(row: AlertDispatchRow) -> Value {
    let mut results: Vec<Map<String, Value>> =
        serde_json::from_str(row.channel_results.0.get()).unwrap_or_default();
    for item in &mut results {
        if let Some(err) = item.get("error").and_then(Value::as_str)
            && err.contains("://")
        {
            item.insert(
                "error".to_owned(),
                Value::String("delivery_failed".to_owned()),
            );
        }
    }
    let trigger_payload: Value =
        serde_json::from_str(raw_or_null(Some(row.trigger_payload.0)).get()).unwrap_or(Value::Null);
    serde_json::json!({
        "channelResults": results,
        "dedupeKey": row.dedupe_key,
        "dispatchedAt": format_rfc3339_nano_local(row.dispatched_at),
        "id": row.id,
        "outcome": row.outcome,
        "policyId": row.policy_id,
        "policyName": row.policy_name,
        "trigger": row.trigger,
        "triggerPayload": trigger_payload,
    })
}
