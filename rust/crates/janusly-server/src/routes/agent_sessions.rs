use axum::body::{to_bytes, Body};
use axum::extract::{Extension, Path, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, TimeZone, Utc};
use janusly_core::agentsession::{
    build_session_draft, convertibility, project, read_status, safe_observed_name,
    workflow_draft_digest, EventRow, SessionDraftError, MAX_STORED_PER_SESSION,
};
use janusly_core::rbac::{Mode, Role};
use janusly_core::wire::format_rfc3339_nano_go;
use janusly_core::workflow::parse_workflow;
use janusly_db::agent_sessions::{self as db_as, AgentSessionRow, NewSessionWorkflowDraft};
use janusly_db::credentials::{insert_audit_log_row, NewAuditLog};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::auth::{AuthContext, AuthResolver, RouteGate};
use crate::response::{write_unversioned, write_versioned, OpResult};
use crate::routes::{
    agent_creator_excluded, authenticate_and_gate, query_first, query_pairs,
};
use crate::{AppState, RequestId};

const DEFAULT_PAGE: i32 = 25;
const MAX_PAGE: i32 = 100;
const MAX_DECIDE_BODY_BYTES: usize = 4 << 10;

const SESSIONS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};

const GATE_DECIDE_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("agents.write"),
};

const SESSION_DRAFT_GATE: RouteGate = RouteGate {
    role: Some(Role::Editor),
    permission: Some("workflows.write"),
};

pub async fn list_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SESSIONS_READ_GATE)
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
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SESSIONS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, list_core(&state, &ctx, &uri).await)
}

pub async fn map_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(session_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SESSIONS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(session_map_core(&state, &ctx, &session_id).await)
}

pub async fn map_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(session_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, SESSIONS_READ_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, session_map_core(&state, &ctx, &session_id).await)
}

pub async fn decide_gate_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(gate_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, GATE_DECIDE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_unversioned(decide_gate_core(&state, &ctx, &gate_id, body).await)
}

pub async fn decide_gate_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(gate_id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Body,
) -> Response<Body> {
    let ctx =
        match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, GATE_DECIDE_GATE)
            .await
        {
            Ok(c) => c,
            Err(res) => return res,
        };
    write_versioned(&req_id, decide_gate_core(&state, &ctx, &gate_id, body).await)
}

fn is_person_mode(mode: Mode) -> bool {
    matches!(mode, Mode::DevHeaders | Mode::Supabase | Mode::JanuslySession)
}

async fn holds(resolver: &AuthResolver, ctx: &AuthContext, permission: &str, rank: Role) -> bool {
    let Ok(Some(role)) = resolver
        .resolve_role_from_membership(&ctx.org_id, &ctx.membership_role, ctx.mode)
        .await
    else {
        return false;
    };
    if role.inherits_from.rank() < rank.rank() {
        return false;
    }
    resolver
        .effective_permissions(&ctx.org_id, Some(&role))
        .await
        .map(|perms| perms.contains(permission))
        .unwrap_or(false)
}

fn forbidden_sessions() -> OpResult {
    OpResult::error(
        StatusCode::FORBIDDEN,
        "server_request_failed",
        "Forbidden: requires permissions runs.read and agents.read",
        None,
    )
}

async fn list_core(state: &AppState, ctx: &AuthContext, uri: &Uri) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    if !holds(resolver, ctx, "agents.read", Role::Viewer).await {
        return forbidden_sessions();
    }

    let pairs = query_pairs(uri);
    let mut limit = DEFAULT_PAGE;
    if let Some(raw) = query_first(&pairs, "limit")
        && !raw.is_empty()
    {
        match raw.parse::<i32>() {
            Ok(n) if (1..=MAX_PAGE).contains(&n) => limit = n,
            _ => {
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_limit",
                    "limit must be between 1 and 100",
                    None,
                );
            }
        }
    }

    let mut before_at = Utc
        .with_ymd_and_hms(9999, 1, 1, 0, 0, 0)
        .single()
        .expect("valid sentinel date");
    let mut before_id = "\u{FFFD}".to_owned();
    if let Some(raw) = query_first(&pairs, "cursor")
        && !raw.is_empty()
    {
        let Some((at, id)) = decode_cursor(raw) else {
            return OpResult::error(
                StatusCode::BAD_REQUEST,
                "invalid_cursor",
                "cursor is not valid",
                None,
            );
        };
        before_at = at;
        before_id = id;
    }

    let mut rows = match db_as::list_agent_sessions(
        resolver.pool(),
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

    let mut next_cursor = Value::Null;
    if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        if let Some(last) = rows.last() {
            next_cursor = Value::String(encode_cursor(last.last_event_at, &last.id));
        }
    }

    let now = Utc::now();
    let sessions: Vec<Value> = rows.iter().map(|row| session_view(row, now)).collect();
    OpResult::ok(&serde_json::json!({
        "nextCursor": next_cursor,
        "sessions": sessions,
    }))
}

async fn session_map_core(state: &AppState, ctx: &AuthContext, session_id: &str) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    if !holds(resolver, ctx, "agents.read", Role::Viewer).await {
        return forbidden_sessions();
    }
    if Uuid::parse_str(session_id).is_err() {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "agent_session_not_found",
            "agent session not found",
            None,
        );
    }

    let pool = resolver.pool();
    let Some(row) = (match db_as::get_agent_session(pool, &ctx.org_id, session_id).await {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "agent_session_not_found",
            "agent session not found",
            None,
        );
    };

    let raw_events = match db_as::list_agent_session_events(
        pool,
        &ctx.org_id,
        &row.id,
        MAX_STORED_PER_SESSION,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let events: Vec<EventRow> = raw_events
        .into_iter()
        .map(|ev| EventRow {
            seq: ev.seq.unwrap_or(0),
            event_type: ev.event_type,
            agent_id: ev.agent_id.unwrap_or_default(),
            parent_agent_id: ev.parent_agent_id.unwrap_or_default(),
            agent_type: ev.agent_type.unwrap_or_default(),
            tool: ev.tool.unwrap_or_default(),
            tool_kind: ev.tool_kind.unwrap_or_default(),
            mcp_server: ev.mcp_server.unwrap_or_default(),
            status: ev.status.unwrap_or_default(),
            duration_ms: ev.duration_ms,
            refs_json: ev.janusly_refs.map(|j| j.0.to_string()),
            at: ev.occurred_at,
        })
        .collect();

    let mut graph = project(&events);
    let verified = match db_as::verify_agent_session_run_refs(
        pool,
        &ctx.org_id,
        &row.agent_client_id,
        &graph.refs.run_ids,
    )
    .await
    {
        Ok(v) => v,
        Err(_) => return OpResult::internal_error(),
    };
    graph.refs.run_ids = verified;

    let now = Utc::now();
    let gates = match pending_gates(resolver, ctx, &row.id, &row.client_created_by, now).await {
        Ok(g) => g,
        Err(_) => return OpResult::internal_error(),
    };
    let conversion = convertibility(&events);
    let can_convert =
        is_person_mode(ctx.mode) && holds(resolver, ctx, "workflows.write", Role::Editor).await;

    OpResult::ok(&serde_json::json!({
        "canConvert": can_convert,
        "conversion": conversion,
        "gates": gates,
        "lanes": graph.lanes,
        "liveSubagents": graph.live_subagents,
        "refs": graph.refs,
        "session": session_view(&row, now),
        "totals": graph.totals,
    }))
}

async fn pending_gates(
    resolver: &AuthResolver,
    ctx: &AuthContext,
    session_id: &str,
    client_created_by: &str,
    now: DateTime<Utc>,
) -> Result<Vec<Value>, sqlx::Error> {
    let pool = resolver.pool();
    let rows = db_as::list_pending_agent_gates_for_session(pool, &ctx.org_id, session_id, now).await?;
    let decider = !rows.is_empty()
        && is_person_mode(ctx.mode)
        && holds(resolver, ctx, "agents.write", Role::Editor).await;
    let can_decide = decider
        && (client_created_by != ctx.user_id || !agent_creator_excluded(pool, &ctx.org_id).await);

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let content_captured = row.content.is_some();
        let input = if decider {
            row.content
                .as_ref()
                .and_then(|c| c.0.get("input"))
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        out.push(serde_json::json!({
            "agentId": row.agent_id,
            "contentCaptured": content_captured,
            "createdAt": format_rfc3339_nano_go(row.created_at),
            "expiresAt": format_rfc3339_nano_go(row.expires_at),
            "id": row.id,
            "input": input,
            "mcpServer": row.mcp_server,
            "needsYou": can_decide,
            "tool": row.tool,
        }));
    }
    Ok(out)
}

#[derive(Deserialize)]
struct DecideGateBody {
    #[serde(default)]
    decision: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

async fn decide_gate_core(
    state: &AppState,
    ctx: &AuthContext,
    gate_id: &str,
    body: Body,
) -> OpResult {
    if !is_person_mode(ctx.mode) {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "person_required",
            "only a signed-in person decides a gate",
            None,
        );
    }
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let Ok(bytes) = to_bytes(body, MAX_DECIDE_BODY_BYTES).await else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid gate decision",
            None,
        );
    };
    let Ok(parsed) = serde_json::from_slice::<DecideGateBody>(&bytes) else {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_body",
            "request body is not a valid gate decision",
            None,
        );
    };

    let decision = parsed.decision.as_deref().unwrap_or("");
    let reason = parsed.reason.as_deref().unwrap_or("");
    decide_gate_by_actor(resolver.pool(), ctx, gate_id, decision, reason, None).await
}

pub(crate) async fn decide_gate_by_actor(
    pool: &sqlx::PgPool,
    ctx: &AuthContext,
    gate_id: &str,
    decision: &str,
    raw_reason: &str,
    extra_audit_metadata: Option<&serde_json::Map<String, Value>>,
) -> OpResult {
    let status = match decision {
        "approve" => "approved",
        "deny" => "denied",
        _ => "",
    };
    let reason = raw_reason.trim();
    if status.is_empty() || reason.len() > 500 {
        return OpResult::error(
            StatusCode::BAD_REQUEST,
            "invalid_decision",
            "decision must be approve or deny, with a reason of at most 500 characters",
            None,
        );
    }
    if Uuid::parse_str(gate_id).is_err() {
        return gate_not_found();
    }

    let Some(gate) = (match db_as::get_agent_gate(pool, &ctx.org_id, gate_id).await {
        Ok(g) => g,
        Err(_) => return OpResult::internal_error(),
    }) else {
        return gate_not_found();
    };

    if gate.client_created_by == ctx.user_id && agent_creator_excluded(pool, &ctx.org_id).await {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "agent_gate_self_decision",
            "this organization requires someone other than the agent client's creator to decide",
            None,
        );
    }

    let now = Utc::now();
    let reason_opt = (!reason.is_empty()).then_some(reason);
    let decided = match db_as::decide_agent_gate(
        pool,
        &ctx.org_id,
        gate_id,
        status,
        &ctx.user_id,
        now,
        reason_opt,
    )
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return OpResult::error(
                StatusCode::CONFLICT,
                "agent_gate_settled",
                "this gate was already decided or has expired",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };

    // Wake long-pollers across Rust and Go processes via Postgres LISTEN/NOTIFY.
    db_as::notify_agent_gate(pool, &decided.id).await;

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let mut meta_map = serde_json::Map::new();
    meta_map.insert(
        "agentClientId".to_owned(),
        Value::String(decided.agent_client_id.clone()),
    );
    meta_map.insert(
        "contentCaptured".to_owned(),
        Value::Bool(gate.content.is_some()),
    );
    meta_map.insert("decision".to_owned(), Value::String(decided.status.clone()));
    meta_map.insert(
        "sessionId".to_owned(),
        Value::String(decided.session_id.clone()),
    );
    meta_map.insert("tool".to_owned(), Value::String(decided.tool.clone()));
    if let Some(extra) = extra_audit_metadata {
        for (k, v) in extra {
            meta_map.insert(k.clone(), v.clone());
        }
    }
    let audit_meta = Value::Object(meta_map);
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "agent_gate.decided",
            target_type: Some("agent_gate"),
            target_id: Some(&decided.id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok(&serde_json::json!({
        "gate": {
            "id": decided.id,
            "status": decided.status,
        }
    }))
}

fn gate_not_found() -> OpResult {
    OpResult::error(
        StatusCode::NOT_FOUND,
        "agent_gate_not_found",
        "gate not found",
        None,
    )
}

fn session_view(row: &AgentSessionRow, now: DateTime<Utc>) -> Value {
    let ended_at = row
        .ended_at
        .map(|t| Value::String(format_rfc3339_nano_go(t)))
        .unwrap_or(Value::Null);
    serde_json::json!({
        "agentClientId": row.agent_client_id,
        "agentClientName": row.agent_client_name,
        "endedAt": ended_at,
        "eventCount": row.event_count,
        "id": row.id,
        "lastEventAt": format_rfc3339_nano_go(row.last_event_at),
        "model": row.model,
        "project": row.project,
        "runtime": row.runtime,
        "startedAt": format_rfc3339_nano_go(row.started_at),
        "status": read_status(&row.status, row.last_event_at, now),
        "truncated": row.truncated,
    })
}

fn encode_cursor(at: DateTime<Utc>, id: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("{}|{id}", format_rfc3339_nano_go(at)))
}

fn decode_cursor(raw: &str) -> Option<(DateTime<Utc>, String)> {
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (at_raw, id) = text.split_once('|')?;
    if Uuid::parse_str(id).is_err() {
        return None;
    }
    let parsed = DateTime::parse_from_rfc3339(at_raw)
        .ok()?
        .with_timezone(&Utc);
    Some((parsed, id.to_owned()))
}

pub async fn to_draft_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(session_id): Path<String>,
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
        SESSION_DRAFT_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(to_draft_core(&state, &ctx, &session_id).await)
}

pub async fn to_draft_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    Path(session_id): Path<String>,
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
        SESSION_DRAFT_GATE,
    )
    .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, to_draft_core(&state, &ctx, &session_id).await)
}

async fn to_draft_core(state: &AppState, ctx: &AuthContext, session_id: &str) -> OpResult {
    if !is_person_mode(ctx.mode) {
        return OpResult::error(
            StatusCode::FORBIDDEN,
            "person_required",
            "agents convert their own sessions with sessions.to_draft",
            None,
        );
    }
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    if !holds(resolver, ctx, "agents.read", Role::Viewer).await
        || !holds(resolver, ctx, "runs.read", Role::Viewer).await
    {
        return forbidden_sessions();
    }
    if Uuid::parse_str(session_id).is_err() {
        return OpResult::error(
            StatusCode::NOT_FOUND,
            "agent_session_not_found",
            "agent session not found",
            None,
        );
    }
    let pool = resolver.pool();
    let session = match db_as::get_agent_session(pool, &ctx.org_id, session_id).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return OpResult::error(
                StatusCode::NOT_FOUND,
                "agent_session_not_found",
                "agent session not found",
                None,
            );
        }
        Err(_) => return OpResult::internal_error(),
    };
    let event_rows = match db_as::list_agent_session_events(
        pool,
        &ctx.org_id,
        &session.id,
        MAX_STORED_PER_SESSION,
    )
    .await
    {
        Ok(rows) => rows,
        Err(_) => return OpResult::internal_error(),
    };
    let events: Vec<EventRow> = event_rows
        .into_iter()
        .map(|ev| EventRow {
            seq: ev.seq.unwrap_or(0),
            event_type: ev.event_type,
            agent_id: ev.agent_id.unwrap_or_default(),
            parent_agent_id: ev.parent_agent_id.unwrap_or_default(),
            agent_type: ev.agent_type.unwrap_or_default(),
            tool: ev.tool.unwrap_or_default(),
            tool_kind: ev.tool_kind.unwrap_or_default(),
            mcp_server: ev.mcp_server.unwrap_or_default(),
            status: ev.status.unwrap_or_default(),
            duration_ms: ev.duration_ms,
            refs_json: ev.janusly_refs.map(|j| j.0.to_string()),
            at: ev.occurred_at,
        })
        .collect();

    let name = match session.project.as_deref() {
        Some(proj) => {
            let safe = safe_observed_name(proj, "");
            if safe.is_empty() {
                "Observed session".to_owned()
            } else {
                format!("Observed session in {safe}")
            }
        }
        None => "Observed session".to_owned(),
    };

    let existing =
        match db_as::get_workflow_draft_by_origin(pool, &ctx.org_id, &ctx.user_id, &session.id)
            .await
        {
            Ok(opt) => opt,
            Err(_) => return OpResult::internal_error(),
        };
    let workflow_id = existing
        .as_ref()
        .map(|r| r.workflow_id.clone())
        .unwrap_or_else(|| format!("wf_{}", Uuid::new_v4()));

    let built = match build_session_draft(&workflow_id, &name, &events) {
        Ok(b) => b,
        Err(err @ (SessionDraftError::NotConvertible | SessionDraftError::TooManyAgents)) => {
            return OpResult::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "agent_session_not_convertible",
                err.to_string(),
                None,
            );
        }
    };
    let conversion = convertibility(&events);

    if let Some(row) = existing {
        let doc_val: Value =
            serde_json::from_str(row.document.0.get()).unwrap_or(Value::Null);
        return OpResult::ok(&serde_json::json!({
            "draftId": row.id,
            "workflowId": row.workflow_id,
            "digest": row.digest,
            "document": doc_val,
            "conversion": conversion,
            "agents": built.agents,
            "mcpServers": built.mcp_servers,
            "placeholders": built.placeholders,
            "next": "",
        }));
    }

    let Ok(raw_doc) = serde_json::to_vec(&built.document) else {
        return OpResult::internal_error();
    };
    let Ok(wf) = parse_workflow(&raw_doc) else {
        return OpResult::internal_error();
    };
    let Ok(canonical_bytes) = serde_json::to_vec(&wf) else {
        return OpResult::internal_error();
    };
    let Ok(canonical_doc) = serde_json::from_slice::<Value>(&canonical_bytes) else {
        return OpResult::internal_error();
    };
    let digest = workflow_draft_digest("", &canonical_bytes, b"[]");
    let draft_id = format!("draft_{}", Uuid::new_v4());
    let origin = serde_json::json!({
        "kind": "observed_session",
        "sessionId": session.id,
    });
    let empty_fixtures = serde_json::json!([]);

    let inserted = match db_as::insert_session_workflow_draft(
        pool,
        NewSessionWorkflowDraft {
            id: &draft_id,
            org_id: &ctx.org_id,
            workflow_id: &wf.id,
            document: &canonical_doc,
            fixtures: &empty_fixtures,
            digest: &digest,
            created_by: &ctx.user_id,
            origin: &origin,
        },
    )
    .await
    {
        Ok(Some(row)) => (row, built, false),
        Ok(None) => {
            let Ok(Some(row)) = db_as::get_workflow_draft_by_origin(
                pool,
                &ctx.org_id,
                &ctx.user_id,
                &session.id,
            )
            .await
            else {
                return OpResult::internal_error();
            };
            let Ok(existing_built) = build_session_draft(&row.workflow_id, &name, &events) else {
                return OpResult::internal_error();
            };
            (row, existing_built, true)
        }
        Err(_) => return OpResult::internal_error(),
    };

    let (row, final_built, unchanged) = inserted;
    let doc_val: Value = serde_json::from_str(row.document.0.get()).unwrap_or(Value::Null);
    let view = serde_json::json!({
        "draftId": row.id,
        "workflowId": row.workflow_id,
        "digest": row.digest,
        "document": doc_val,
        "conversion": conversion,
        "agents": final_built.agents,
        "mcpServers": final_built.mcp_servers,
        "placeholders": final_built.placeholders,
        "next": "",
    });
    if unchanged {
        return OpResult::ok(&view);
    }

    let audit_id = Uuid::new_v4().to_string();
    let actor_id = (!ctx.user_id.is_empty()).then_some(ctx.user_id.as_str());
    let audit_meta = serde_json::json!({
        "draftId": row.id,
        "workflowId": row.workflow_id,
    });
    let _ = insert_audit_log_row(
        pool,
        NewAuditLog {
            id: &audit_id,
            org_id: &ctx.org_id,
            user_id: actor_id,
            action: "agent_session.converted",
            target_type: Some("agent_session"),
            target_id: Some(session_id),
            metadata: &audit_meta,
        },
    )
    .await;

    OpResult::ok_status(StatusCode::CREATED, &view)
}
