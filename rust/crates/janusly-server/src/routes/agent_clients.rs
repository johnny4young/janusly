use std::collections::{HashMap, HashSet};

use axum::body::{Body, to_bytes};
use axum::extract::{Extension, Path, State};
use axum::http::header::{self, HeaderValue};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, TimeZone, Utc};
use janusly_core::agentclient::{
    ALL_CAPABILITIES, Capability, DEFAULT_ESCALATE_AFTER_SECONDS, DEFAULT_EXPIRY_DAYS,
    DEFAULT_RATE_PER_MINUTE, MAX_ESCALATE_AFTER_SECONDS, MAX_EXPIRY_DAYS, MAX_GATE_TOOLS,
    MAX_RATE_PER_MINUTE, MAX_SCOPE_TAGS, MAX_SCOPE_WORKFLOW_IDS, MIN_ESCALATE_AFTER_SECONDS,
    ceiling_tools_sorted, generate_token, is_valid_gate_pattern, missing_permissions,
    parse_capabilities, write_tools_for_capabilities,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::wire::format_rfc3339_nano;
use janusly_db::agent_clients::{self as db_ac, AgentClientRow, NewAgentClient};
use janusly_db::credentials::{NewAuditLog, insert_audit_log_row};
use janusly_db::org_admin as db_org;
use serde::Deserialize;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::auth::{AuthContext, AuthResolver, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{
    agent_creator_excluded as shared_agent_creator_excluded, authenticate_and_gate, query_first,
    query_pairs,
};
use crate::{AppState, RequestId};

const MAX_BODY_BYTES: usize = 16 << 10;
const MAX_LIST_PAGE: i32 = 200;

const AGENTS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("agents.read"),
};
const AGENTS_WRITE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("agents.write"),
};

pub async fn list_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(list_core(&state, &ctx, &uri).await)
}

pub async fn list_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, list_core(&state, &ctx, &uri).await)
}

pub async fn detail_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(detail_core(&state, &ctx, &id).await)
}

pub async fn detail_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, detail_core(&state, &ctx, &id).await)
}

pub async fn create_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    with_no_store(write_unversioned(create_core(&state, &ctx, body).await))
}

pub async fn create_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    with_no_store(write_versioned(
        &req_id,
        create_core(&state, &ctx, body).await,
    ))
}

pub async fn rotate_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    with_no_store(write_unversioned(
        rotate_core(&state, &ctx, &id, body).await,
    ))
}

pub async fn rotate_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    with_no_store(write_versioned(
        &req_id,
        rotate_core(&state, &ctx, &id, body).await,
    ))
}

pub async fn revoke_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(revoke_core(&state, &ctx, &id).await)
}

pub async fn revoke_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AGENTS_WRITE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, revoke_core(&state, &ctx, &id).await)
}

fn with_no_store(mut res: Response<Body>) -> Response<Body> {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub(crate) fn is_person_mode(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession
    )
}

fn require_person(ctx: &AuthContext) -> Option<OpResult> {
    if !is_person_mode(ctx.mode) {
        return Some(OpResult::error(
            StatusCode::FORBIDDEN,
            "person_required",
            "agent clients are managed by a signed-in person",
            None,
        ));
    }
    None
}

async fn list_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let mut limit = MAX_LIST_PAGE;
    if let Some(raw) = query_first(&pairs, "limit")
        && !raw.is_empty()
    {
        match raw.parse::<i32>() {
            Ok(n) if (1..=MAX_LIST_PAGE).contains(&n) => limit = n,
            _ => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_limit",
                    "limit must be between 1 and 200",
                    None,
                );
            }
        }
    }

    let mut before_at = Utc
        .with_ymd_and_hms(9999, 1, 1, 0, 0, 0)
        .single()
        .expect("valid sentinel date");
    let mut before_id = String::new();
    if let Some(raw) = query_first(&pairs, "cursor")
        && !raw.is_empty()
    {
        let Some((at, id)) = decode_cursor(raw) else {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_cursor",
                "cursor is not one this list returned",
                None,
            );
        };
        before_at = at;
        before_id = id;
    }

    let pool = resolver.pool();
    let mut rows = match db_ac::list_agent_clients(
        pool,
        &ctx.org_id,
        before_at,
        &before_id,
        limit + 1,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let mut next_cursor: Value = Value::Null;
    if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        if let Some(last) = rows.last() {
            next_cursor = Value::String(encode_cursor(last.created_at, &last.id));
        }
    }

    let mut users = Vec::with_capacity(rows.len() + 1);
    users.push(ctx.user_id.clone());
    for row in &rows {
        users.push(row.created_by.clone());
    }
    let creators = match load_creator_grants(resolver, &ctx.org_id, &users).await {
        Ok(g) => g,
        Err(_) => return OpResult::internal_error(),
    };
    let held = creators.held.get(&ctx.user_id);
    let now = Utc::now();

    let clients: Vec<Value> = rows
        .iter()
        .map(|row| with_access(client_view(row, now), creators.access(row)))
        .collect();

    let capabilities: Vec<Value> = ALL_CAPABILITIES
        .iter()
        .map(|&cap| {
            let missing = missing_permissions(&[cap], held);
            let grantable = held.is_some() && missing.is_empty();
            let writes = !write_tools_for_capabilities(&[cap]).is_empty();
            serde_json::json!({
                "grantable": grantable,
                "missingPermissions": missing,
                "name": cap.as_str(),
                "writes": writes,
            })
        })
        .collect();

    let mut deciders: Vec<Value> = Vec::new();
    if held.is_some_and(|h| h.contains("agents.write") && h.contains("members.read")) {
        let members = match gate_deciders(resolver, &ctx.org_id, &ctx.user_id).await {
            Ok(m) => m,
            Err(_) => return OpResult::internal_error(),
        };
        for m in members {
            let display = m
                .email
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(&m.user_id);
            deciders.push(serde_json::json!({
                "id": m.user_id,
                "name": display,
            }));
        }
    }

    OpResult::ok(&serde_json::json!({
        "capabilities": capabilities,
        "clients": clients,
        "gateDeciders": deciders,
        "limits": {
            "defaultEscalateAfterSeconds": DEFAULT_ESCALATE_AFTER_SECONDS,
            "defaultExpiryDays": DEFAULT_EXPIRY_DAYS,
            "defaultRateLimitPerMinute": DEFAULT_RATE_PER_MINUTE,
            "maxEscalateAfterSeconds": MAX_ESCALATE_AFTER_SECONDS,
            "maxExpiryDays": MAX_EXPIRY_DAYS,
            "maxRateLimitPerMinute": MAX_RATE_PER_MINUTE,
            "minEscalateAfterSeconds": MIN_ESCALATE_AFTER_SECONDS,
        },
        "nextCursor": next_cursor,
    }))
}

async fn detail_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pool = resolver.pool();
    let Some(row) = (match db_ac::get_agent_client(pool, &ctx.org_id, id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "agent_client_not_found",
            "agent client not found",
            None,
        );
    };

    let creators =
        match load_creator_grants(resolver, &ctx.org_id, std::slice::from_ref(&row.created_by))
            .await
        {
            Ok(g) => g,
            Err(_) => return OpResult::internal_error(),
        };
    let access = creators.access(&row);
    let held = creators.held.get(&row.created_by);

    let parsed = parse_capabilities(&row.capabilities).unwrap_or_default();
    let capabilities: Vec<Value> = parsed
        .into_iter()
        .map(|cap| {
            serde_json::json!({
                "missingPermissions": missing_permissions(&[cap], held),
                "name": cap.as_str(),
                "tools": ceiling_tools_sorted(&[cap]),
                "writeTools": write_tools_for_capabilities(&[cap]),
            })
        })
        .collect();

    let (caller_perms, caller_is_admin) = match caller_grant(resolver, ctx).await {
        Ok(v) => v,
        Err(_) => return OpResult::internal_error(),
    };

    let person = is_person_mode(ctx.mode);
    let actor = format!("agent:{}", row.id);

    let recent_calls: Value = if (person && row.created_by == ctx.user_id)
        || (caller_is_admin && caller_perms.contains("org.config.write"))
    {
        let calls = match db_ac::list_agent_client_tool_calls(pool, &ctx.org_id, &actor).await {
            Ok(c) => c,
            Err(_) => return OpResult::internal_error(),
        };
        let list: Vec<Value> = calls
            .into_iter()
            .map(|c| {
                let allowed = c
                    .metadata
                    .as_ref()
                    .and_then(|m| m.0.get("allowed"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                serde_json::json!({
                    "allowed": allowed,
                    "at": optional_rfc3339(c.created_at),
                    "tool": c.target_id.unwrap_or_default(),
                })
            })
            .collect();
        Value::Array(list)
    } else {
        Value::Null
    };

    let open_requests: Value = if caller_perms.contains("workflows.read") {
        let reqs = match db_ac::list_agent_client_open_requests(pool, &ctx.org_id, &actor).await {
            Ok(r) => r,
            Err(_) => return OpResult::internal_error(),
        };
        let list: Vec<Value> = reqs
            .into_iter()
            .map(|r| {
                serde_json::json!({
                    "createdAt": format_rfc3339_secs(r.created_at),
                    "expiresAt": format_rfc3339_secs(r.expires_at),
                    "id": r.id,
                    "reasons": r.reasons,
                    "workflowId": r.workflow_id,
                })
            })
            .collect();
        Value::Array(list)
    } else {
        Value::Null
    };

    OpResult::ok(&serde_json::json!({
        "capabilities": capabilities,
        "client": with_access(client_view(&row, Utc::now()), access),
        "openRequests": open_requests,
        "recentCalls": recent_calls,
    }))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreateScopeBody {
    #[serde(default)]
    workflow_ids: Option<Vec<String>>,
    #[serde(default)]
    tags: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    scope: Option<CreateScopeBody>,
    #[serde(default)]
    expires_in_days: Option<i32>,
    #[serde(default)]
    rate_limit_per_minute: Option<i32>,
    #[serde(default)]
    gate_tools: Option<Vec<String>>,
    #[serde(default)]
    capture_content: Option<bool>,
    #[serde(default)]
    gate_assignee: Option<String>,
    #[serde(default)]
    gate_escalate_to: Option<String>,
    #[serde(default)]
    escalate_after_seconds: Option<i32>,
}

async fn create_core(state: &AppState, ctx: &AuthContext, body: Body) -> OpResult {
    if let Some(refused) = require_person(ctx) {
        return refused;
    }
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid agent client",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<CreateBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid agent client",
            None,
        );
    };

    let held = match creator_permissions(resolver, &ctx.org_id, &ctx.user_id).await {
        Ok(Some(h)) => h,
        Ok(None) => {
            return OpResult::error(
                StatusCode::FORBIDDEN,
                "membership_required",
                "an agent client acts for a member of this organization",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let name = parsed.name.unwrap_or_default().trim().to_owned();
    if name.is_empty() || name.chars().count() > 120 {
        return input_err(
            "invalid_name",
            "name",
            "name is required and must be at most 120 characters",
            None,
        );
    }

    let raw_caps = parsed.capabilities.unwrap_or_default();
    let capabilities = match parse_capabilities(&raw_caps) {
        Ok(c) => c,
        Err(_) => {
            return input_err(
                "invalid_capabilities",
                "capabilities",
                "capabilities may contain only read, propose, test, publish, operate and report",
                None,
            );
        }
    };
    let missing = missing_permissions(&capabilities, Some(&held));
    if !missing.is_empty() {
        let mut extra = Map::new();
        extra.insert("missingPermissions".to_owned(), serde_json::json!(missing));
        return input_err(
            "capability_exceeds_grant",
            "capabilities",
            "you cannot grant an agent permissions you do not hold",
            Some(extra),
        );
    }

    let scope = parsed.scope.unwrap_or_default();
    let scope_workflow_ids = match sanitize_scope_values(
        &scope.workflow_ids.unwrap_or_default(),
        MAX_SCOPE_WORKFLOW_IDS,
        256,
        "scope.workflowIds",
    ) {
        Ok(v) => v,
        Err(err) => return err,
    };
    let scope_tags = match sanitize_scope_values(
        &scope.tags.unwrap_or_default(),
        MAX_SCOPE_TAGS,
        60,
        "scope.tags",
    ) {
        Ok(v) => v,
        Err(err) => return err,
    };

    let now = Utc::now();
    let expires_at = match compute_expiry(now, parsed.expires_in_days.unwrap_or(0)) {
        Ok(t) => t,
        Err(err) => return err,
    };

    let mut rate = parsed.rate_limit_per_minute.unwrap_or(0);
    if rate == 0 {
        rate = DEFAULT_RATE_PER_MINUTE;
    }
    if !(1..=MAX_RATE_PER_MINUTE).contains(&rate) {
        return input_err(
            "invalid_rate_limit",
            "rateLimitPerMinute",
            "rateLimitPerMinute must be between 1 and 600",
            None,
        );
    }

    let gate_tools = match sanitize_gate_tools(&parsed.gate_tools.unwrap_or_default()) {
        Ok(v) => v,
        Err(err) => return err,
    };
    if !gate_tools.is_empty() && !capabilities.contains(&Capability::Report) {
        return input_err(
            "gate_requires_report",
            "gateTools",
            "gateTools need the report capability",
            None,
        );
    }
    let capture_content = parsed.capture_content.unwrap_or(false);
    if capture_content && gate_tools.is_empty() {
        return input_err(
            "capture_requires_gate",
            "captureContent",
            "captureContent applies only to gateTools; list at least one",
            None,
        );
    }

    let (gate_assignee, gate_escalate_to, escalate_after) = match validate_gate_assignment(
        resolver,
        &ctx.org_id,
        &ctx.user_id,
        !gate_tools.is_empty(),
        parsed.gate_assignee.as_deref().unwrap_or(""),
        parsed.gate_escalate_to.as_deref().unwrap_or(""),
        parsed.escalate_after_seconds.unwrap_or(0),
    )
    .await
    {
        Ok(a) => a,
        Err(err) => return err,
    };

    let generated = generate_token();
    let cap_strings: Vec<String> = capabilities.iter().map(|c| c.as_str().to_owned()).collect();
    let id = Uuid::new_v4().to_string();
    let pool = resolver.pool();
    let row = match db_ac::create_agent_client(
        pool,
        NewAgentClient {
            id: &id,
            org_id: &ctx.org_id,
            name: &name,
            capabilities: &cap_strings,
            scope_workflow_ids: &scope_workflow_ids,
            scope_tags: &scope_tags,
            token_digest: &generated.digest,
            token_last4: &generated.last4,
            rate_limit_per_minute: rate,
            created_by: &ctx.user_id,
            token_issued_at: now,
            expires_at,
            gate_tools: &gate_tools,
            capture_content,
            gate_assignee: gate_assignee.as_deref(),
            gate_escalate_to: gate_escalate_to.as_deref(),
            gate_escalate_after_seconds: escalate_after,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = serde_json::json!({
        "capabilities": row.capabilities,
        "scope": {
            "workflowIds": row.scope_workflow_ids,
            "tags": row.scope_tags,
        },
        "expiresAt": format_rfc3339_secs(row.expires_at),
        "gateTools": row.gate_tools,
        "captureContent": row.capture_content,
        "gateAssignee": row.gate_assignee,
        "gateEscalateTo": row.gate_escalate_to,
        "escalateAfterSeconds": row.gate_escalate_after_seconds,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "agent_client.created",
            target_type: Some("agent_client"),
            target_id: Some(&row.id),
            metadata: &audit_meta,
        },
    )
    .await;

    let mut held_map = HashMap::new();
    held_map.insert(ctx.user_id.clone(), held);
    let grants = CreatorGrants { held: held_map };
    let payload = serde_json::json!({
        "client": with_access(client_view(&row, now), grants.access(&row)),
        "token": generated.token,
    });
    OpResult::ok_status(StatusCode::CREATED, &payload)
}

async fn rotate_core(state: &AppState, ctx: &AuthContext, id: &str, body: Body) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let existing = match load_managed_client(resolver, ctx, id, false).await {
        Ok(row) => row,
        Err(refused) => return refused,
    };

    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase")]
    struct RotateBody {
        #[serde(default)]
        expires_in_days: Option<i32>,
    }
    let Ok(bytes) = to_bytes(body, MAX_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid rotation",
            None,
        );
    };
    let expires_in_days = if bytes.is_empty() {
        0
    } else {
        match serde_json::from_slice::<RotateBody>(&bytes) {
            Ok(b) => b.expires_in_days.unwrap_or(0),
            Err(_) => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_body",
                    "request body is not a valid rotation",
                    None,
                );
            }
        }
    };

    if existing.oauth_client_id.is_some() {
        return OpResult::error(
            StatusCode::CONFLICT,
            "agent_client_oauth",
            "this agent client was connected with OAuth; revoke it and connect again",
            None,
        );
    }

    let now = Utc::now();
    if existing.revoked_at.is_none() && now >= existing.expires_at {
        return OpResult::error(
            StatusCode::CONFLICT,
            "agent_client_expired",
            "agent client has expired; create a new one",
            None,
        );
    }

    let expires_at = match compute_expiry(now, expires_in_days) {
        Ok(t) => t,
        Err(err) => return err,
    };
    let generated = generate_token();
    let pool = resolver.pool();
    let row = match db_ac::rotate_agent_client_token(
        pool,
        &ctx.org_id,
        &existing.id,
        &generated.digest,
        &generated.last4,
        now,
        expires_at,
    )
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "agent_client_revoked",
                "agent client is already revoked",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = serde_json::json!({ "expiresAt": format_rfc3339_secs(row.expires_at) });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "agent_client.rotated",
            target_type: Some("agent_client"),
            target_id: Some(&existing.id),
            metadata: &audit_meta,
        },
    )
    .await;

    let rendered = render_after_mutation(resolver, &row, now).await;
    OpResult::ok(&serde_json::json!({
        "client": rendered,
        "token": generated.token,
    }))
}

async fn revoke_core(state: &AppState, ctx: &AuthContext, id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let existing = match load_managed_client(resolver, ctx, id, true).await {
        Ok(row) => row,
        Err(refused) => return refused,
    };

    let pool = resolver.pool();
    let row = match db_ac::revoke_agent_client(pool, &ctx.org_id, &existing.id, &ctx.user_id).await
    {
        Ok(Some(r)) => r,
        Ok(None) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "agent_client_revoked",
                "agent client is already revoked",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let empty_meta = serde_json::json!({});
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "agent_client.revoked",
            target_type: Some("agent_client"),
            target_id: Some(&existing.id),
            metadata: &empty_meta,
        },
    )
    .await;

    let rendered = render_after_mutation(resolver, &row, Utc::now()).await;
    OpResult::ok(&serde_json::json!({ "client": rendered }))
}

async fn load_managed_client(
    resolver: &AuthResolver,
    ctx: &AuthContext,
    id: &str,
    admin_may: bool,
) -> Result<AgentClientRow, OpResult> {
    if let Some(refused) = require_person(ctx) {
        return Err(refused);
    }
    let row = match db_ac::get_agent_client(resolver.pool(), &ctx.org_id, id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return Err(OpResult::error(
                StatusCode::NOT_FOUND,
                "agent_client_not_found",
                "agent client not found",
                None,
            ));
        }
        Err(_) => return Err(OpResult::internal_error()),
    };
    if row.created_by == ctx.user_id {
        return Ok(row);
    }
    if !admin_may {
        return Err(OpResult::error(
            StatusCode::FORBIDDEN,
            "agent_client_not_owned",
            "only the creator can rotate this agent client; an admin can revoke it",
            None,
        ));
    }
    let role = resolver
        .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
        .await
        .map_err(|_| OpResult::internal_error())?;
    if role.is_none_or(|r| r.inherits_from != Role::Admin) {
        return Err(OpResult::error(
            StatusCode::FORBIDDEN,
            "agent_client_not_owned",
            "only the creator or an admin can change this agent client",
            None,
        ));
    }
    Ok(row)
}

struct CreatorGrants {
    held: HashMap<String, HashSet<String>>,
}

impl CreatorGrants {
    fn access(&self, row: &AgentClientRow) -> Value {
        let Some(held) = self.held.get(&row.created_by) else {
            return serde_json::json!({
                "missingPermissions": [],
                "state": "removed",
            });
        };
        let Ok(parsed) = parse_capabilities(&row.capabilities) else {
            return serde_json::json!({
                "missingPermissions": [],
                "state": "reduced",
            });
        };
        let missing = missing_permissions(&parsed, Some(held));
        if !missing.is_empty() {
            return serde_json::json!({
                "missingPermissions": missing,
                "state": "reduced",
            });
        }
        serde_json::json!({
            "missingPermissions": [],
            "state": "member",
        })
    }
}

async fn load_creator_grants(
    resolver: &AuthResolver,
    org_id: &str,
    users: &[String],
) -> Result<CreatorGrants, sqlx::Error> {
    let rows = db_ac::list_member_roles(resolver.pool(), org_id, users).await?;
    let mut literals: HashMap<String, String> = HashMap::with_capacity(rows.len());
    for row in rows {
        literals.insert(row.user_id, row.role);
    }

    let mut by_role: HashMap<String, HashSet<String>> = HashMap::new();
    let mut held: HashMap<String, HashSet<String>> = HashMap::new();
    for user in users {
        let Some(literal) = literals.get(user) else {
            continue;
        };
        if literal.is_empty() {
            continue;
        }
        if let Some(cached) = by_role.get(literal) {
            held.insert(user.clone(), cached.clone());
            continue;
        }
        let role = resolver
            .resolve_role_from_membership(org_id, literal, Mode::Supabase)
            .await?;
        let perms = resolver
            .effective_permissions(org_id, role.as_ref())
            .await?;
        by_role.insert(literal.clone(), perms.clone());
        held.insert(user.clone(), perms);
    }
    Ok(CreatorGrants { held })
}

pub(crate) async fn creator_permissions(
    resolver: &AuthResolver,
    org_id: &str,
    user_id: &str,
) -> Result<Option<HashSet<String>>, sqlx::Error> {
    let Some(role) = resolver
        .resolve_member_role(org_id, user_id, Mode::Supabase)
        .await?
    else {
        return Ok(None);
    };
    let perms = resolver.effective_permissions(org_id, Some(&role)).await?;
    Ok(Some(perms))
}

async fn caller_grant(
    resolver: &AuthResolver,
    ctx: &AuthContext,
) -> Result<(HashSet<String>, bool), sqlx::Error> {
    if !is_person_mode(ctx.mode) {
        return Ok((HashSet::new(), false));
    }
    let Some(role) = resolver
        .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
        .await?
    else {
        return Ok((HashSet::new(), false));
    };
    let perms = resolver
        .effective_permissions(&ctx.org_id, Some(&role))
        .await?;
    Ok((perms, role.inherits_from == Role::Admin))
}

async fn agent_creator_excluded(resolver: &AuthResolver, org_id: &str) -> bool {
    shared_agent_creator_excluded(resolver.pool(), org_id).await
}

async fn gate_decider_refusal(
    resolver: &AuthResolver,
    org_id: &str,
    excluded_creator: Option<&str>,
    role_cache: &mut HashMap<String, bool>,
    user_id: &str,
    role_literal: &str,
) -> Result<Option<&'static str>, sqlx::Error> {
    if user_id.contains('@') {
        return Ok(Some("gate_person_ineligible"));
    }
    let able = if let Some(&cached) = role_cache.get(role_literal) {
        cached
    } else {
        let resolved = resolver
            .resolve_role_from_membership(org_id, role_literal, Mode::Supabase)
            .await?;
        let ok = if let Some(ref r) = resolved
            && r.inherits_from.rank() >= Role::Editor.rank()
        {
            let perms = resolver.effective_permissions(org_id, Some(r)).await?;
            perms.contains("agents.write")
        } else {
            false
        };
        role_cache.insert(role_literal.to_owned(), ok);
        ok
    };
    if !able {
        return Ok(Some("gate_person_ineligible"));
    }
    if excluded_creator == Some(user_id) {
        return Ok(Some("gate_creator_excluded"));
    }
    Ok(None)
}

async fn gate_deciders(
    resolver: &AuthResolver,
    org_id: &str,
    creator: &str,
) -> Result<Vec<db_org::OrgMemberListRow>, sqlx::Error> {
    let members = db_org::list_org_members(resolver.pool(), org_id).await?;
    let excluded = agent_creator_excluded(resolver, org_id)
        .await
        .then_some(creator);
    let mut cache = HashMap::new();
    let mut able = Vec::with_capacity(members.len());
    for member in members {
        if gate_decider_refusal(
            resolver,
            org_id,
            excluded,
            &mut cache,
            &member.user_id,
            &member.role,
        )
        .await?
        .is_none()
        {
            able.push(member);
        }
    }
    Ok(able)
}

async fn validate_gate_assignment(
    resolver: &AuthResolver,
    org_id: &str,
    creator: &str,
    gated: bool,
    raw_assignee: &str,
    raw_escalate_to: &str,
    raw_after: i32,
) -> Result<(Option<String>, Option<String>, Option<i32>), OpResult> {
    let assignee = raw_assignee.trim();
    let escalate_to = raw_escalate_to.trim();
    let after = if !escalate_to.is_empty() && raw_after == 0 {
        DEFAULT_ESCALATE_AFTER_SECONDS
    } else {
        raw_after
    };

    if !assignee.is_empty() && !gated {
        return Err(input_err(
            "invalid_gate_assignment",
            "gateAssignee",
            "gateAssignee applies only to gateTools; list at least one",
            None,
        ));
    }
    if !escalate_to.is_empty() && (assignee.is_empty() || escalate_to == assignee) {
        return Err(input_err(
            "invalid_gate_assignment",
            "gateEscalateTo",
            "gateEscalateTo needs a different gateAssignee",
            None,
        ));
    }
    if escalate_to.is_empty() && after != 0 {
        return Err(input_err(
            "invalid_gate_assignment",
            "escalateAfterSeconds",
            "escalateAfterSeconds needs gateEscalateTo",
            None,
        ));
    }
    if !escalate_to.is_empty()
        && !(MIN_ESCALATE_AFTER_SECONDS..=MAX_ESCALATE_AFTER_SECONDS).contains(&after)
    {
        return Err(input_err(
            "invalid_gate_assignment",
            "escalateAfterSeconds",
            "escalateAfterSeconds must be between 10 and 270",
            None,
        ));
    }
    if assignee.is_empty() {
        return Ok((None, None, None));
    }

    let excluded = agent_creator_excluded(resolver, org_id)
        .await
        .then_some(creator);
    let mut cache = HashMap::new();
    for (field, uid) in [("gateAssignee", assignee), ("gateEscalateTo", escalate_to)] {
        if uid.is_empty() {
            continue;
        }
        if uid.chars().any(char::is_control) {
            return Err(input_err(
                "gate_person_ineligible",
                field,
                &format!("{field} must be a signed-in member who can decide gates"),
                None,
            ));
        }
        let membership = janusly_db::auth::get_org_membership(resolver.pool(), org_id, uid)
            .await
            .map_err(|_| OpResult::internal_error())?;
        let Some(m) = membership else {
            return Err(input_err(
                "gate_person_ineligible",
                field,
                &format!("{field} must be a signed-in member who can decide gates"),
                None,
            ));
        };
        let refusal = gate_decider_refusal(resolver, org_id, excluded, &mut cache, uid, &m.role)
            .await
            .map_err(|_| OpResult::internal_error())?;
        if let Some(code) = refusal {
            let msg = if code == "gate_creator_excluded" {
                "this organization requires someone other than the agent client's creator to decide"
                    .to_owned()
            } else {
                format!("{field} must be a signed-in member who can decide gates")
            };
            return Err(input_err(code, field, &msg, None));
        }
    }

    Ok((
        Some(assignee.to_owned()),
        (!escalate_to.is_empty()).then(|| escalate_to.to_owned()),
        (!escalate_to.is_empty()).then_some(after),
    ))
}

async fn render_after_mutation(
    resolver: &AuthResolver,
    row: &AgentClientRow,
    now: DateTime<Utc>,
) -> Value {
    match load_creator_grants(resolver, &row.org_id, std::slice::from_ref(&row.created_by)).await {
        Ok(grants) => with_access(client_view(row, now), grants.access(row)),
        Err(_) => with_access(
            client_view(row, now),
            serde_json::json!({
                "missingPermissions": [],
                "state": "unknown",
            }),
        ),
    }
}

fn client_view(row: &AgentClientRow, now: DateTime<Utc>) -> Value {
    let status = if row.revoked_at.is_some() {
        "revoked"
    } else if now >= row.expires_at {
        "expired"
    } else {
        "active"
    };
    let origin = if row.oauth_client_id.is_some() {
        "oauth"
    } else {
        "static"
    };
    serde_json::json!({
        "capabilities": row.capabilities,
        "captureContent": row.capture_content,
        "createdAt": format_rfc3339_secs(row.created_at),
        "createdBy": row.created_by,
        "escalateAfterSeconds": row.gate_escalate_after_seconds,
        "expiresAt": format_rfc3339_secs(row.expires_at),
        "gateAssignee": row.gate_assignee,
        "gateEscalateTo": row.gate_escalate_to,
        "gateTools": row.gate_tools,
        "id": row.id,
        "lastUsedAt": optional_rfc3339(row.last_used_at),
        "name": row.name,
        "origin": origin,
        "rateLimitPerMinute": row.rate_limit_per_minute,
        "revokedAt": optional_rfc3339(row.revoked_at),
        "scope": {
            "tags": row.scope_tags,
            "workflowIds": row.scope_workflow_ids,
        },
        "status": status,
        "tokenIssuedAt": format_rfc3339_secs(row.token_issued_at),
        "tokenLast4": row.token_last4,
    })
}

fn with_access(mut client: Value, access: Value) -> Value {
    if let Some(obj) = client.as_object_mut() {
        obj.insert("creatorAccess".to_owned(), access);
    }
    client
}

fn format_rfc3339_secs(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn optional_rfc3339(dt: Option<DateTime<Utc>>) -> Value {
    dt.map(|t| Value::String(format_rfc3339_secs(t)))
        .unwrap_or(Value::Null)
}

fn encode_cursor(created_at: DateTime<Utc>, id: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("{}|{id}", format_rfc3339_nano(created_at)))
}

fn decode_cursor(raw: &str) -> Option<(DateTime<Utc>, String)> {
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (at_raw, id) = text.split_once('|')?;
    if id.is_empty() {
        return None;
    }
    let parsed = DateTime::parse_from_rfc3339(at_raw)
        .ok()?
        .with_timezone(&Utc);
    Some((parsed, id.to_owned()))
}

pub(crate) fn compute_expiry(now: DateTime<Utc>, raw_days: i32) -> Result<DateTime<Utc>, OpResult> {
    let days = if raw_days == 0 {
        DEFAULT_EXPIRY_DAYS
    } else {
        raw_days
    };
    if !(1..=MAX_EXPIRY_DAYS).contains(&days) {
        return Err(input_err(
            "invalid_expiry",
            "expiresInDays",
            "expiresInDays must be between 1 and 90",
            None,
        ));
    }
    Ok(now + ChronoDuration::days(i64::from(days)))
}

pub(crate) fn sanitize_scope_values(
    values: &[String],
    limit: usize,
    max_len: usize,
    field: &str,
) -> Result<Vec<String>, OpResult> {
    let mut out: Vec<String> = Vec::with_capacity(values.len());
    for raw in values {
        let v = raw.trim();
        if v.is_empty() || v.len() > max_len || v.chars().any(char::is_control) {
            return Err(input_err(
                "invalid_scope",
                field,
                &format!(
                    "{field} entries must be 1-{max_len} characters without control characters"
                ),
                None,
            ));
        }
        if !out.iter().any(|existing| existing == v) {
            out.push(v.to_owned());
        }
    }
    if out.len() > limit {
        return Err(input_err(
            "invalid_scope",
            field,
            &format!("{field} has too many entries"),
            None,
        ));
    }
    out.sort();
    Ok(out)
}

fn sanitize_gate_tools(values: &[String]) -> Result<Vec<String>, OpResult> {
    let mut out: Vec<String> = Vec::new();
    for raw in values {
        let v = raw.trim();
        if !is_valid_gate_pattern(v) {
            return Err(input_err(
                "invalid_gate_tools",
                "gateTools",
                "each gate tool is a tool name, or a prefix ending in *",
                None,
            ));
        }
        if !out.iter().any(|existing| existing == v) {
            out.push(v.to_owned());
        }
    }
    if out.len() > MAX_GATE_TOOLS {
        return Err(input_err(
            "invalid_gate_tools",
            "gateTools",
            "at most 20 gate tools",
            None,
        ));
    }
    Ok(out)
}

pub(crate) fn input_err(
    code: &str,
    field: &str,
    message: &str,
    extra: Option<Map<String, Value>>,
) -> OpResult {
    let mut params = Map::new();
    params.insert("field".to_owned(), Value::String(field.to_owned()));
    if let Some(map) = extra {
        for (k, v) in map {
            params.insert(k, v);
        }
    }
    OpResult::error(StatusCode::BAD_REQUEST, code, message, Some(params))
}
