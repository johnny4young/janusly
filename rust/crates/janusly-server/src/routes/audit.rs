use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{DateTime, Duration, SubsecRound, Utc};
use janusly_core::rbac::{JANUSLY_AI_ACTOR_ID, Role};
use janusly_core::wire::{BEFORE_ID_SENTINEL, format_millis_utc, parse_events_cursor, raw_or_null};
use janusly_db::audit::{self as db_audit, QueryAuditLogsParams};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const AUDIT_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Admin),
    permission: Some("org.config.write"),
};
const AUDIT_PAGE_DEFAULT: i32 = 100;
const AUDIT_PAGE_MAX: i32 = 200;
const AUDIT_ACTOR_MAX: usize = 200;
const JANUSLY_AI_ACTION_PREFIX: &str = "ai.";

#[derive(Serialize)]
struct AuditRowView {
    action: String,
    #[serde(rename = "createdAt")]
    created_at: Option<String>,
    id: String,
    metadata: Box<RawValue>,
    #[serde(rename = "orgId")]
    org_id: String,
    #[serde(rename = "targetId")]
    target_id: Option<String>,
    #[serde(rename = "targetType")]
    target_type: Option<String>,
    #[serde(rename = "userId")]
    user_id: Option<String>,
}

#[derive(Serialize)]
struct AuditPageView {
    #[serde(rename = "hasMore")]
    has_more: bool,
    #[serde(rename = "nextCursor")]
    next_cursor: Option<String>,
    rows: Vec<AuditRowView>,
}

#[derive(Serialize)]
struct AuditActivityView {
    actor: String,
    calls: i32,
    refused: i32,
    since: String,
    until: String,
    writes: i32,
}

fn invalid_audit_input(field: &str) -> OpResult {
    let mut params = Map::new();
    params.insert("field".to_owned(), Value::String(field.to_owned()));
    OpResult::error(
        StatusCode::BAD_REQUEST,
        "invalid_input",
        format!("Invalid {field}"),
        Some(params),
    )
}

fn audit_actor_filter<'a>(actor: &'a str, action: &'a str) -> Option<(&'a str, &'a str)> {
    if actor != JANUSLY_AI_ACTOR_ID {
        return Some((actor, action));
    }
    if action.starts_with(JANUSLY_AI_ACTION_PREFIX) {
        Some(("", action))
    } else if JANUSLY_AI_ACTION_PREFIX.starts_with(action) {
        Some(("", JANUSLY_AI_ACTION_PREFIX))
    } else {
        None
    }
}

fn parse_audit_time(raw: &str) -> Result<Option<DateTime<Utc>>, ()> {
    if raw.is_empty() {
        return Ok(None);
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| Some(dt.with_timezone(&Utc)))
        .map_err(|_| ())
}

pub async fn get_audit_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUDIT_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, audit_trail_core(&state, &uri, &ctx).await)
}

pub async fn get_audit_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUDIT_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(audit_trail_core(&state, &uri, &ctx).await)
}

pub async fn get_audit_activity_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, AUDIT_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, audit_activity_core(&state, &uri, &ctx).await)
}

async fn audit_trail_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);

    let mut limit = AUDIT_PAGE_DEFAULT;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && n > 0
    {
        limit = n.min(AUDIT_PAGE_MAX);
    }

    let actor = query_first(&pairs, "actor").unwrap_or("");
    if actor.len() > AUDIT_ACTOR_MAX {
        return invalid_audit_input("actor");
    }

    let since = match parse_audit_time(query_first(&pairs, "since").unwrap_or("")) {
        Ok(v) => v,
        Err(()) => return invalid_audit_input("since"),
    };
    let until = match parse_audit_time(query_first(&pairs, "until").unwrap_or("")) {
        Ok(v) => v,
        Err(()) => return invalid_audit_input("until"),
    };

    let mut before_created_at = Utc::now() + Duration::hours(24);
    let mut before_id = BEFORE_ID_SENTINEL.to_owned();
    if let Some(cursor) = query_first(&pairs, "cursor")
        && !cursor.is_empty()
        && let Some((at, id)) = parse_events_cursor(cursor)
    {
        before_created_at = at;
        before_id = id;
    }

    if let Some(u) = until
        && u <= before_created_at
    {
        before_created_at = u;
        before_id.clear();
    }

    let action = query_first(&pairs, "action").unwrap_or("");
    let Some((user_id, prefix)) = audit_actor_filter(actor, action) else {
        return OpResult::ok(&AuditPageView {
            has_more: false,
            next_cursor: None,
            rows: Vec::new(),
        });
    };

    let mut rows = match db_audit::query_audit_logs(
        resolver.pool(),
        QueryAuditLogsParams {
            org_id: &ctx.org_id,
            action_prefix: (!prefix.is_empty()).then_some(prefix),
            actor: (!user_id.is_empty()).then_some(user_id),
            since,
            before_created_at,
            before_id: &before_id,
            page_limit: limit + 1,
        },
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let has_more = rows.len() > limit as usize;
    if has_more {
        rows.truncate(limit as usize);
    }

    let next_cursor = if has_more {
        rows.last().and_then(|last| {
            last.created_at
                .map(|at| format!("{}|{}", format_millis_utc(at), last.id))
        })
    } else {
        None
    };

    let views: Vec<AuditRowView> = rows
        .into_iter()
        .map(|row| AuditRowView {
            action: row.action,
            created_at: row.created_at.map(format_millis_utc),
            id: row.id,
            metadata: raw_or_null(row.metadata.map(|j| j.0)),
            org_id: row.org_id,
            target_id: row.target_id,
            target_type: row.target_type,
            user_id: row.user_id,
        })
        .collect();

    OpResult::ok(&AuditPageView {
        has_more,
        next_cursor,
        rows: views,
    })
}

async fn audit_activity_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let actor = query_first(&pairs, "actor").unwrap_or("");
    if actor.is_empty() || actor.len() > AUDIT_ACTOR_MAX {
        return invalid_audit_input("actor");
    }

    let until = Utc::now().trunc_subsecs(3);
    let since = until - Duration::hours(24);

    let (calls, writes, refused) = if actor == JANUSLY_AI_ACTOR_ID {
        match db_audit::count_audit_ai_calls(
            resolver.pool(),
            &ctx.org_id,
            JANUSLY_AI_ACTION_PREFIX,
            since,
            until,
        )
        .await
        {
            Ok(c) => (c.calls, 0, c.refused),
            Err(_) => return OpResult::internal_error(),
        }
    } else {
        match db_audit::count_audit_tool_calls(resolver.pool(), &ctx.org_id, actor, since, until)
            .await
        {
            Ok(c) => (c.calls, c.writes, c.refused),
            Err(_) => return OpResult::internal_error(),
        }
    };

    OpResult::ok(&AuditActivityView {
        actor: actor.to_owned(),
        calls,
        refused,
        since: format_millis_utc(since),
        until: format_millis_utc(until),
        writes,
    })
}
