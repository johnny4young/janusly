use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use chrono::{Duration, Utc};
use janusly_core::rbac::{Role, public_run_event_actor_id, run_event_actor_kind_of};
use janusly_core::wire::{
    BEFORE_ID_SENTINEL, format_millis_utc, format_rfc3339_nano, parse_events_cursor, raw_or_null,
};
use janusly_db::runs::{self as db_runs, RunRow, RunSummaryRow};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::auth::{AuthContext, RouteGate};
use crate::response::{OpResult, write_unversioned, write_versioned};
use crate::routes::{authenticate_and_gate, query_first, query_pairs};
use crate::{AppState, RequestId};

const RUNS_READ_GATE: RouteGate = RouteGate {
    role: Some(Role::Viewer),
    permission: Some("runs.read"),
};
const EVENTS_PAGE_DEFAULT: i32 = 200;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunSnapshotView {
    run: RunView,
    nodes: Vec<RunNodeView>,
    events: Vec<RunEventView>,
    events_cursor: Option<String>,
    events_has_more: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunView {
    id: String,
    org_id: String,
    workflow_version_id: String,
    workflow_rollout_id: Option<String>,
    workflow_rollout_variant: Option<String>,
    status: String,
    outcome_status: Option<String>,
    semantic_violation_count: i32,
    input_json: Box<RawValue>,
    output_json: Box<RawValue>,
    parent_run_id: Option<String>,
    parent_node_id: Option<String>,
    parent_link_kind: Option<String>,
    parent_notification_after: Option<String>,
    recovery_playbook_applied_recorded_at: Option<String>,
    recovery_playbook_validation_recorded_at: Option<String>,
    replay_mode: Option<String>,
    trace_id: Option<String>,
    validation_evidence_level: Option<String>,
    created_by: Option<String>,
    created_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunNodeView {
    id: String,
    run_id: String,
    node_id: String,
    status: String,
    state_json: Box<RawValue>,
    error_json: Box<RawValue>,
    attempts: Option<i32>,
    started_at: Option<String>,
    finished_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunEventView {
    id: String,
    run_id: String,
    node_id: Option<String>,
    r#type: String,
    payload: Box<RawValue>,
    created_at: Option<String>,
    hold_until: Option<String>,
    actor: RunEventActor,
}

#[derive(Serialize)]
struct RunEventActor {
    kind: &'static str,
    id: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RunSummaryView {
    id: String,
    org_id: String,
    workflow_id: String,
    workflow_name: Option<String>,
    workflow_version_id: String,
    status: String,
    has_waiting_nodes: bool,
    outcome_status: Option<String>,
    semantic_violation_count: i32,
    output_json: Box<RawValue>,
    parent_run_id: Option<String>,
    parent_node_id: Option<String>,
    replay_mode: Option<String>,
    trace_id: Option<String>,
    validation_evidence_level: Option<String>,
    created_by: Option<String>,
    created_at: Option<String>,
    cursor: Option<String>,
}

pub async fn get_run_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, get_run_core(&state, &uri, &ctx).await)
}

pub async fn get_run_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(get_run_core(&state, &uri, &ctx).await)
}

pub async fn list_runs_v1(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_versioned(&req_id, list_runs_core(&state, &uri, &ctx).await)
}

pub async fn list_runs_unversioned(
    State(state): State<AppState>,
    Extension(RequestId(req_id)): Extension<RequestId>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    let ctx = match authenticate_and_gate(&state, &method, &uri, &headers, &req_id, RUNS_READ_GATE)
        .await
    {
        Ok(c) => c,
        Err(res) => return res,
    };
    write_unversioned(list_runs_core(&state, &uri, &ctx).await)
}

async fn get_run_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);
    let run_id = query_first(&pairs, "runId").unwrap_or("");

    let run = match db_runs::get_run(resolver.pool(), run_id, &ctx.org_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            // Unknown and cross-org runs stay indistinguishable.
            return OpResult::error(StatusCode::FORBIDDEN, "runs_forbidden", "Forbidden", None);
        }
        Err(_) => return OpResult::internal_error(),
    };

    let nodes = match db_runs::list_run_nodes_for_org(resolver.pool(), run_id, &ctx.org_id).await {
        Ok(n) => n,
        Err(_) => return OpResult::internal_error(),
    };

    let mut before_created_at = Utc::now() + Duration::hours(1);
    let mut before_id = BEFORE_ID_SENTINEL.to_owned();
    if let Some(cursor) = query_first(&pairs, "eventsCursor")
        && !cursor.is_empty()
        && let Some((at, id)) = parse_events_cursor(cursor)
    {
        before_created_at = at;
        before_id = id;
    }

    let mut limit = EVENTS_PAGE_DEFAULT;
    if let Some(raw) = query_first(&pairs, "eventsLimit")
        && let Ok(n) = raw.parse::<i32>()
        && (1..=500).contains(&n)
    {
        limit = n;
    }

    let mut events = match db_runs::list_run_events_for_org(
        resolver.pool(),
        run_id,
        &ctx.org_id,
        before_created_at,
        &before_id,
        limit + 1,
    )
    .await
    {
        Ok(e) => e,
        Err(_) => return OpResult::internal_error(),
    };

    let has_more = events.len() > limit as usize;
    if has_more {
        events.truncate(limit as usize);
    }
    events.reverse();

    let next_cursor = if has_more {
        events.first().and_then(|first| {
            first
                .created_at
                .map(|at| format!("{}|{}", format_millis_utc(at), first.id))
        })
    } else {
        None
    };

    let node_views: Vec<RunNodeView> = nodes
        .into_iter()
        .map(|node| RunNodeView {
            id: node.id,
            run_id: node.run_id,
            node_id: node.node_id,
            status: node.status,
            state_json: raw_or_null(node.state_json.map(|j| j.0)),
            error_json: raw_or_null(node.error_json.map(|j| j.0)),
            attempts: node.attempts,
            started_at: node.started_at.map(format_millis_utc),
            finished_at: node.finished_at.map(format_millis_utc),
        })
        .collect();

    let event_views: Vec<RunEventView> = events
        .into_iter()
        .map(|event| RunEventView {
            id: event.id,
            run_id: event.run_id,
            node_id: event.node_id,
            r#type: event.r#type,
            payload: raw_or_null(event.payload.map(|j| j.0)),
            created_at: event.created_at.map(format_millis_utc),
            hold_until: None,
            actor: RunEventActor {
                kind: run_event_actor_kind_of(&event.actor),
                id: public_run_event_actor_id(&event.actor),
            },
        })
        .collect();

    OpResult::ok(&RunSnapshotView {
        run: run_view(run),
        nodes: node_views,
        events: event_views,
        events_cursor: next_cursor,
        events_has_more: has_more,
    })
}

async fn list_runs_core(state: &AppState, uri: &Uri, ctx: &AuthContext) -> OpResult {
    let Some(resolver) = state.auth.as_ref() else {
        return OpResult::internal_error();
    };
    let pairs = query_pairs(uri);

    let mut limit: i32 = 100;
    if let Some(raw) = query_first(&pairs, "limit")
        && let Ok(n) = raw.parse::<i32>()
        && (1..=200).contains(&n)
    {
        limit = n;
    }

    let mut before_created_at = Utc::now() + Duration::hours(1);
    let mut before_id = BEFORE_ID_SENTINEL.to_owned();
    if let Some(cursor) = query_first(&pairs, "before")
        && !cursor.is_empty()
    {
        match parse_events_cursor(cursor) {
            Some((at, id)) => {
                before_created_at = at;
                before_id = id;
            }
            None => {
                let mut params = Map::new();
                params.insert("field".to_owned(), Value::String("before".to_owned()));
                return OpResult::error(
                    StatusCode::BAD_REQUEST,
                    "invalid_input",
                    "Invalid request body",
                    Some(params),
                );
            }
        }
    }

    let filter_workflow = query_first(&pairs, "workflowId").filter(|s| !s.is_empty());
    let filter_status = query_first(&pairs, "status").filter(|s| !s.is_empty());

    let rows = match db_runs::list_run_summaries(
        resolver.pool(),
        &ctx.org_id,
        before_created_at,
        &before_id,
        filter_workflow,
        filter_status,
        limit,
    )
    .await
    {
        Ok(r) => r,
        Err(_) => return OpResult::internal_error(),
    };

    let items: Vec<RunSummaryView> = rows.into_iter().map(run_summary_view).collect();
    OpResult::ok(&items)
}

fn run_view(run: RunRow) -> RunView {
    RunView {
        id: run.id,
        org_id: run.org_id,
        workflow_version_id: run.workflow_version_id,
        workflow_rollout_id: None,
        workflow_rollout_variant: None,
        status: run.status,
        outcome_status: run.outcome_status,
        semantic_violation_count: run.semantic_violation_count,
        input_json: raw_or_null(run.input_json.map(|j| j.0)),
        output_json: raw_or_null(run.output_json.map(|j| j.0)),
        parent_run_id: run.parent_run_id,
        parent_node_id: run.parent_node_id,
        parent_link_kind: None,
        parent_notification_after: None,
        recovery_playbook_applied_recorded_at: None,
        recovery_playbook_validation_recorded_at: None,
        replay_mode: run.replay_mode,
        trace_id: run.trace_id,
        validation_evidence_level: run.validation_evidence_level,
        created_by: run.created_by,
        created_at: run.created_at.map(format_millis_utc),
    }
}

fn run_summary_view(row: RunSummaryRow) -> RunSummaryView {
    let workflow_name = if row.workflow_name.is_empty() {
        None
    } else {
        Some(row.workflow_name)
    };
    let cursor = row
        .created_at
        .map(|at| format!("{}|{}", format_rfc3339_nano(at), row.id));

    RunSummaryView {
        id: row.id,
        org_id: row.org_id,
        workflow_id: row.workflow_id,
        workflow_name,
        workflow_version_id: row.workflow_version_id,
        status: row.status,
        has_waiting_nodes: row.has_waiting_nodes,
        outcome_status: row.outcome_status,
        semantic_violation_count: row.semantic_violation_count,
        output_json: raw_or_null(row.output_json.map(|j| j.0)),
        parent_run_id: row.parent_run_id,
        parent_node_id: row.parent_node_id,
        replay_mode: row.replay_mode,
        trace_id: row.trace_id,
        validation_evidence_level: row.validation_evidence_level,
        created_by: row.created_by,
        created_at: row.created_at.map(format_millis_utc),
        cursor,
    }
}
